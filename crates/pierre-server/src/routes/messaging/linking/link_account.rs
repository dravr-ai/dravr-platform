// ABOUTME: The account behind a messaging link page submission — sign in, or sign up through the one signup path
// ABOUTME: Returns the account id and status, or the words the link page shows when it refuses; records the Terms the box gives
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::net::IpAddr;

use pierre_auth::dto::auth::RegisterRequest;
use pierre_auth::oauth2_server::rate_limiting::{
    outlasts_a_minute, OAuth2RateLimiter, SignInAttempt, KEY_TOO_MANY_ATTEMPTS_TODAY,
};
use pierre_auth::password::verify_password_at_constant_cost;
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::constants::error_messages;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::{
    AccountOrigin, LegalAcceptanceInput, LegalAcceptanceSource, LegalAcceptanceSurface, UserStatus,
};
use pierre_database::backends::UserRepository;
use pierre_services::legal_acceptance::record_legal_acceptance;
use pierre_services::product_update_contacts::sync_reader_contact;
use pierre_services::signup_domains::EMAIL_DOMAIN_REFUSED;
use pierre_services::signup_guards::meter_sign_up;
use pierre_services::signup_policy::{is_signup_paused, SIGNUP_PAUSED};
use secrecy::SecretString;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::ChannelLinkAuthForm;
use crate::mcp::resources::ServerContext;
use crate::routes::messaging::templates::LINK_PAGE_LOCALE;

/// What the link page says to an unknown address or a wrong password, alike.
const INVALID_CREDENTIALS: &str = "Invalid email or password.";

/// What the link page says to a sign-up, or a sign-in whose account owes the
/// acceptance, whose legal box was not ticked.
const LEGAL_BOX_REQUIRED: &str =
    "Tick the box to agree to the Terms and the Privacy Policy and confirm you are 16 or older.";

/// What the link page says to a sign-up whose page showed versions of the
/// Terms or the Privacy Policy that are no longer current; the page shown
/// again names the current ones.
const LEGAL_VERSIONS_CHANGED: &str =
    "The Terms or the Privacy Policy changed. Read them and tick the box again.";

/// What the link page says when the sign-in could not be checked at all.
const SIGN_IN_FAULT: &str = "An error occurred. Please try again.";

/// What the link page says to a sign-in past a window that opens again within
/// a minute; a longer wait is told so by [`too_many_attempts`].
const TOO_MANY_ATTEMPTS: &str = "Too many sign-in attempts. Wait, then try again.";

/// Why [`verify_credentials`] refused a sign-in.
enum CredentialRefusal {
    /// An unknown address or a wrong password: the caller's guess
    Invalid,
    /// The lookup or the verifier failed: not the caller's guess
    Fault,
}

impl CredentialRefusal {
    /// The words the link page shows for this refusal.
    fn message(&self) -> String {
        match self {
            Self::Invalid => INVALID_CREDENTIALS,
            Self::Fault => SIGN_IN_FAULT,
        }
        .to_owned()
    }
}

/// Resolve user identity from form data (login or register)
///
/// `client` is the address the sign-in came from, `None` only on a router
/// served without `ConnectInfo`.
pub(super) async fn resolve_user_from_form(
    resources: &ServerContext,
    form: &ChannelLinkAuthForm,
    client: Option<IpAddr>,
) -> Result<(Uuid, UserStatus), String> {
    match form.action.as_str() {
        "register" => register_user(resources, form, client).await,
        _ => authenticate_user(resources, &form.email, &form.password, client).await,
    }
}

/// Authenticate a user by email and password
///
/// Returns the user ID on success, or an error message string on failure.
/// The attempt is counted in the sign-in windows before the password is
/// checked, and only a refused password keeps its hit (carnet#804,
/// carnet#908), so this page is no faster a guessing oracle than the app's
/// own sign-in.
async fn authenticate_user(
    resources: &ServerContext,
    email: &str,
    password: &SecretString,
    client: Option<IpAddr>,
) -> Result<(Uuid, UserStatus), String> {
    let limiter = &resources.auth.oauth2_rate_limiter;
    let strings = &resources.mcp.messaging_strings_registry;
    let attempt = admitted_sign_in(limiter, strings, client, email).await?;
    let verified = verify_credentials(resources, email, password).await;
    if !matches!(verified, Err(CredentialRefusal::Invalid)) {
        limiter.refund_sign_in(attempt).await;
    }
    verified.map_err(|refusal| refusal.message())
}

/// The attempt counted in the sign-in windows of `client` and `email`, or the
/// words the page shows when they refuse it before its password is checked.
async fn admitted_sign_in(
    limiter: &OAuth2RateLimiter,
    strings: &MessagingStringsRegistry,
    client: Option<IpAddr>,
    email: &str,
) -> Result<SignInAttempt, String> {
    // This page issues no known-device cookie, so it has none to present:
    // its sign-in is metered in the account window (carnet#1088)
    let attempt = limiter
        .begin_sign_in(client, email, None)
        .await
        .map_err(|e| {
            error!(error = %e, "Link page sign-in limiter could not count the attempt");
            SIGN_IN_FAULT.to_owned()
        })?;
    let Some(retry_after) = attempt.retry_after() else {
        return Ok(attempt);
    };
    warn!(retry_after, "Link page sign-in refused: too many attempts");
    Err(too_many_attempts(strings, retry_after))
}

/// What the page says to a sign-in refused for `retry_after` seconds.
fn too_many_attempts(strings: &MessagingStringsRegistry, retry_after: u32) -> String {
    if outlasts_a_minute(retry_after) {
        strings.get(KEY_TOO_MANY_ATTEMPTS_TODAY, LINK_PAGE_LOCALE)
    } else {
        TOO_MANY_ATTEMPTS.to_owned()
    }
}

/// The account `email` and `password` sign in, or why they were refused.
///
/// An address no account holds costs the same bcrypt work as a wrong
/// password, so how long a refusal takes does not say which it was.
async fn verify_credentials(
    resources: &ServerContext,
    email: &str,
    password: &SecretString,
) -> Result<(Uuid, UserStatus), CredentialRefusal> {
    let user_repo: &dyn UserRepository = resources.common.repos.users.as_ref();

    let user = user_repo.get_by_email(email).await.map_err(|e| {
        error!(error = %e, "Database error during link auth");
        CredentialRefusal::Fault
    })?;

    let stored = user.as_ref().map(|user| user.password_hash.clone());
    let is_valid = verify_password_at_constant_cost(password.clone(), stored)
        .await
        .map_err(|_| CredentialRefusal::Fault)?;

    user.filter(|_| is_valid)
        .map(|user| (user.id, user.user_status))
        .ok_or(CredentialRefusal::Invalid)
}

/// Register a new user through the link page and return their id and status.
///
/// The account is created by
/// [`pierre_services::auth::AuthService::self_register`], the same rules every
/// other self-serve signup follows — the admin's sign-up bounds, email and
/// password validation, the approval posture (pre-approved address,
/// auto-approved domain, or pending admin approval) and the personal tenant —
/// so a code the bot handed out is not a way around them. It is counted in
/// `client`'s sign-up window first, as the app's register form is.
/// The form's required box (the Terms, the Privacy Policy and the 16+
/// confirmation) must be ticked, and is recorded from the link page
/// (carnet#1081). Returns a user-facing error on failure.
async fn register_user(
    resources: &ServerContext,
    form: &ChannelLinkAuthForm,
    client: Option<IpAddr>,
) -> Result<(Uuid, UserStatus), String> {
    let legal = ticked_legal_box(form)?;
    meter_sign_up(&resources.auth.oauth2_rate_limiter, client)
        .await
        .map_err(|e| registration_refusal(&e))?;
    let auth_service = resources.account_service();
    let display_name = form
        .display_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(String::from);

    let registered = auth_service
        .self_register_on_link_page(RegisterRequest {
            email: form.email.clone(),
            password: form.password.clone(),
            display_name,
            // The link page does not ask; the chat asks once linked.
            analytics_consent: None,
            product_updates_email: None,
            legal_acceptance: Some(legal),
        })
        .await
        .map_err(|e| registration_refusal(&e))?;

    let user_id = Uuid::parse_str(&registered.user_id).map_err(|e| {
        error!(error = %e, "Registration returned an unreadable user id");
        "An error occurred. Please try again.".to_owned()
    })?;
    info!(user_id = %user_id, "User registered via channel link auth");
    Ok((user_id, registered.user_status))
}

/// The acceptance the form's legal box gives, or the words the page shows
/// when it cannot be recorded: the box left unticked, or a page that showed
/// versions no longer current.
fn ticked_legal_box(form: &ChannelLinkAuthForm) -> Result<LegalAcceptanceInput, String> {
    if !legal_box_ticked(form) {
        return Err(LEGAL_BOX_REQUIRED.to_owned());
    }
    // The versions the page showed, in its one language: a page rendered
    // before a version moved is never recorded as accepting the new text.
    let legal = LegalAcceptanceInput {
        terms_version: form.terms_version.clone().unwrap_or_default(),
        privacy_version: form.privacy_version.clone().unwrap_or_default(),
        age_16_plus: true,
        locale: Some(LINK_PAGE_LOCALE.to_owned()),
    };
    if !legal.names_current_versions() {
        return Err(LEGAL_VERSIONS_CHANGED.to_owned());
    }
    Ok(legal)
}

/// Whether the form's legal box was ticked.
fn legal_box_ticked(form: &ChannelLinkAuthForm) -> bool {
    form.legal_accept.as_deref() == Some("yes")
}

/// Record the acceptance a signed-in account owes from the link page's box,
/// before its link is made (carnet#1081), or the words the page shows when it
/// cannot.
///
/// Required only of an active account that owes one and was created since
/// the gate: a link made without it would carry a chat whose every turn is
/// refused for the Terms. An account that existed before the gate
/// ([`AccountOrigin::Existing`]) is never refused, so the box only asks it:
/// ticked, the acceptance is recorded; left unticked, it signs in and
/// nothing is recorded. An account that owes nothing signs in as before, the
/// box ticked or not, and nothing is recorded. A pending or suspended
/// account is linked and told its status as before, never asked here: its
/// chat answers its status first, as every admission reads it before the
/// Terms, and the Terms card follows once it is served.
///
/// The acceptance is recorded as a sign-up on this page records it: from
/// `link_page`, in `messaging`. The account's What's New contact is then
/// synced, since the Terms held it (carnet#1081).
pub(super) async fn accept_owed_terms(
    resources: &ServerContext,
    form: &ChannelLinkAuthForm,
    user_id: Uuid,
    status: UserStatus,
) -> Result<(), String> {
    if status != UserStatus::Active {
        return Ok(());
    }
    let repos = &resources.common.repos;
    let owed = repos
        .legal_acceptances
        .legal_status(user_id)
        .await
        .map_err(|e| {
            error!(user_id = %user_id, error = %e, "Link page could not read the account's legal status");
            SIGN_IN_FAULT.to_owned()
        })?;
    if !owed.outstanding {
        return Ok(());
    }
    // An account that existed before the gate is asked by the box, never
    // held by it (ChefFamille, 2026-12-14): left unticked, it signs in and
    // nothing is recorded.
    if owed.origin == AccountOrigin::Existing && !legal_box_ticked(form) {
        return Ok(());
    }
    let legal = ticked_legal_box(form)?;
    record_legal_acceptance(
        repos,
        user_id,
        &legal,
        LegalAcceptanceSource::LinkPage,
        LegalAcceptanceSurface::Messaging,
    )
    .await
    .map_err(|e| {
        error!(user_id = %user_id, error = %e, "Link page sign-in: the legal acceptance was not recorded");
        SIGN_IN_FAULT.to_owned()
    })?;
    info!(user_id = %user_id, "Legal acceptance recorded on the link page's sign-in");
    sync_reader_contact(&resources.common.config, repos, user_id).await;
    Ok(())
}

/// The link page's words for a refused registration: the reason when it is
/// the caller's to fix, a generic retry otherwise.
fn registration_refusal(error: &AppError) -> String {
    let message = error.message.as_str();
    if message.ends_with(error_messages::USER_ALREADY_EXISTS) {
        "An account with this email already exists. Please log in instead.".to_owned()
    } else if message.ends_with(error_messages::INVALID_EMAIL_FORMAT) {
        "Please enter a valid email address.".to_owned()
    } else if message.ends_with(EMAIL_DOMAIN_REFUSED) {
        EMAIL_DOMAIN_REFUSED.to_owned()
    } else if message.ends_with(error_messages::PASSWORD_TOO_WEAK) {
        format!("{}.", error_messages::PASSWORD_TOO_WEAK)
    } else if is_signup_paused(error) {
        SIGNUP_PAUSED.to_owned()
    } else if error.code == ErrorCode::RateLimitExceeded {
        // The sign-up window's own sentence, written for the person refused.
        message.to_owned()
    } else {
        error!(error = %error, "Failed to register user during link auth");
        "An error occurred. Please try again.".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use pierre_auth::config::rate_limit::RateLimitConfig;

    use super::*;

    /// What the page says to the second sign-in of a window that admits one
    /// and lasts `window_secs`.
    async fn said_past_a_window_of(window_secs: u64) -> String {
        let config = RateLimitConfig {
            password_login_account_rpm: 1,
            rate_limit_window_secs: window_secs,
            ..RateLimitConfig::default()
        };
        let limiter =
            OAuth2RateLimiter::new(None, OAuth2RateLimiter::local_window_store(), &config);
        let strings = MessagingStringsRegistry::new();
        let first = admitted_sign_in(&limiter, &strings, None, "athlete@example.com").await;
        assert!(first.is_ok(), "the window admits one");
        admitted_sign_in(&limiter, &strings, None, "athlete@example.com")
            .await
            .expect_err("the window is full")
    }

    #[tokio::test]
    async fn only_a_wait_past_a_minute_is_told_to_come_back_later() {
        assert_eq!(said_past_a_window_of(60).await, TOO_MANY_ATTEMPTS);
        assert_eq!(
            said_past_a_window_of(3_600).await,
            "Too many password attempts today. Try again later, or reset your password to sign in now."
        );
    }
}
