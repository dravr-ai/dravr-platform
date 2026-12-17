// ABOUTME: Passkey enrolment by emailed link: request it, open it, run the registration it allows, list, cancel and remove passkeys
// ABOUTME: A link is checked without spending it until the registration finishes; a passkey added this way is held 24 h (carnet#1849)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Passkey enrolment (carnet#1849, plan version 3 §2).
//!
//! 1. **Request.** A signed-in athlete asks for a link ([`PasskeyEnrolment::request`]):
//!    a single-use `<selector>.<verifier>` token, valid [`LINK_LIFETIME`], is
//!    stored as its selector and the hash of its verifier, and emailed to the
//!    account address in the athlete's language. At most
//!    [`MAX_LINKS_PER_HOUR`] are sent an hour.
//! 2. **Open.** The link opens the hosted page, which reads what it allows
//!    ([`PasskeyEnrolment::open`]) and starts the registration
//!    ([`PasskeyEnrolment::start`]) without spending it, so a reload or a mail
//!    scanner does not burn it. A wrong verifier still costs an attempt.
//! 3. **Finish.** [`PasskeyEnrolment::finish`] redeems the link (one
//!    redemption, the shared attempt cap, a constant-time compare), then
//!    stores the passkey, held [`HOLD`]: it signs in at once but approves
//!    outside access only once the hold ends. A recovery link replaces the
//!    account's other passkeys in the same transaction. The athlete is told
//!    by email and in the app.
//! 4. **Cancel and remove.** A held passkey is cancelled by deleting it
//!    ([`PasskeyEnrolment::remove`]); one past its hold is removed only with
//!    a passkey proof bound to it ([`PasskeyEnrolment::start_removal`],
//!    [`PasskeyEnrolment::finish_removal`]).
//!
//! The token appears only in the email and in the page it opens: it is
//! never logged, and never returned by an API.

use std::fmt;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::passkeys::{
    passkey_name, CreationChallengeResponse, PasskeyChallenge, PasskeyError, PasskeyService,
    RequestChallengeResponse,
};
use pierre_config::environment::ServerConfig;
use pierre_contremaitre::passkey_strings::{
    KEY_PASSKEY_EMAIL_ADDED_BODY, KEY_PASSKEY_EMAIL_ADDED_BUTTON, KEY_PASSKEY_EMAIL_ADDED_HOLD,
    KEY_PASSKEY_EMAIL_ADDED_NOT_YOU, KEY_PASSKEY_EMAIL_ADDED_SUBJECT,
    KEY_PASSKEY_EMAIL_REQUEST_BODY, KEY_PASSKEY_EMAIL_REQUEST_BODY_RECOVER,
    KEY_PASSKEY_EMAIL_REQUEST_BUTTON, KEY_PASSKEY_EMAIL_REQUEST_EXPIRY,
    KEY_PASSKEY_EMAIL_REQUEST_NOT_YOU, KEY_PASSKEY_EMAIL_REQUEST_SUBJECT,
    KEY_PASSKEY_EMAIL_REQUEST_SUBJECT_RECOVER, KEY_PASSKEY_ENROL_TITLE,
};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::User;
use pierre_database::repositories::{NewPasskeyEnrolmentLink, PasskeyLinkPurpose, UserPasskey};
use pierre_database::RepositoryRegistry;
use pierre_email::security_notice::SecurityNoticeEmail;
use pierre_email::ResendEmailService;
use pierre_notifications::triggers::security::trigger_passkey_added;
use pierre_notifications::{NotificationService, TenantId as CommereTenantId};
use serde::Serialize;
use tracing::{info, warn};
use uuid::Uuid;

use crate::link_token::{generate_link_token, split_link_token};

/// How long an emailed link opens the registration.
pub const LINK_LIFETIME: Elapsed = Elapsed::hours(1);

/// How long a passkey added through a link signs in but does not approve
/// outside access: the window the athlete has to cancel one they did not add.
pub const HOLD: Elapsed = Elapsed::hours(24);

/// Links sent per account in any hour, as the verification email caps its
/// resends: enough for a lost email and a retry, never a mail bomb.
pub const MAX_LINKS_PER_HOUR: i64 = 3;

/// The hosted page a link opens, on the issuer.
pub const ENROL_PAGE_PATH: &str = "/oauth2/passkey/enrol";

/// The POST the page checks its link with, without spending it.
pub const ENROL_CHECK_PATH: &str = "/oauth2/passkey/enrol/check";

/// The web app's Account pane, whose Security section lists and cancels
/// passkeys and whose Connected apps section lists an app's waiting asks
/// (carnet#1833): the hash names a pane, never a section inside one.
const SETTINGS_SECTION: &str = "/#settings/account";

/// The web app's Usage tab: the athlete's plan, and the plans they can take.
const PLANS_TAB: &str = "/#usage";

/// The web app's origin, where every link to it starts: the configured
/// `frontend_url`, or the server's own `base_url` when none is set (one
/// origin serving both), without a trailing slash.
#[must_use]
pub fn app_url(config: &ServerConfig) -> String {
    config
        .frontend_url
        .as_deref()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or(&config.base_url)
        .trim_end_matches('/')
        .to_owned()
}

/// The web app's Account pane under `app` ([`app_url`]): where the athlete
/// lists and cancels passkeys and approves an app's waiting asks.
#[must_use]
pub fn account_settings_url(app: &str) -> String {
    format!("{}{SETTINGS_SECTION}", app.trim_end_matches('/'))
}

/// The web app's plans under `app` ([`app_url`]): where an athlete sees what
/// each plan includes and changes theirs.
#[must_use]
pub fn plans_url(app: &str) -> String {
    format!("{}{PLANS_TAB}", app.trim_end_matches('/'))
}

/// What a binding of a removal proof starts with: the proof removes the
/// passkey named after it, and nothing else.
const REMOVAL_BINDING_PREFIX: &str = "remove:";

/// What a passkey link opens, read before it is redeemed.
#[derive(Debug, Clone)]
pub struct OpenedLink {
    /// The account the link was sent for
    pub user: User,
    /// Enrolment or recovery
    pub purpose: PasskeyLinkPurpose,
}

/// A passkey added through a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrolledPasskey {
    /// The account it was added to
    pub user_id: Uuid,
    /// Its id, the credential id in base64url
    pub passkey_id: String,
    /// The name it is stored under
    pub name: String,
    /// Enrolment or recovery
    pub purpose: PasskeyLinkPurpose,
    /// When its hold ends
    pub approves_after: Timestamp,
}

/// A passkey as Settings lists it: never the stored credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PasskeySummary {
    /// Its id, the credential id in base64url
    pub id: String,
    /// The name the athlete gave it
    pub name: String,
    /// When it was added (RFC 3339)
    pub created_at: String,
    /// Its last approval (RFC 3339); `None` until the first
    pub last_used_at: Option<String>,
    /// When its hold ends (RFC 3339): before then it approves no outside
    /// access, and removing it cancels it
    pub approves_after: String,
}

impl From<&UserPasskey> for PasskeySummary {
    fn from(passkey: &UserPasskey) -> Self {
        Self {
            id: passkey.id.clone(),
            name: passkey.name.clone(),
            created_at: passkey.created_at.to_rfc3339(),
            last_used_at: passkey.last_used_at.map(Timestamp::to_rfc3339),
            approves_after: passkey.approves_after.to_rfc3339(),
        }
    }
}

/// Passkey enrolment by emailed link, over the passkey ceremonies.
#[derive(Clone)]
pub struct PasskeyEnrolment {
    passkeys: PasskeyService,
    /// Shared with the server's resources, which every request handler reads
    repos: Arc<RepositoryRegistry>,
    /// Shared with every other sender of the server's email
    email: Option<Arc<ResendEmailService>>,
    /// Shared with every surface worded from the catalogue, which hot-reloads it
    strings: Arc<MessagingStringsRegistry>,
    /// Shared with every other trigger of the server's in-app notices
    notifications: Option<Arc<NotificationService>>,
    issuer_url: String,
    settings_url: String,
}

impl fmt::Debug for PasskeyEnrolment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyEnrolment")
            .field("passkeys", &self.passkeys)
            .field("email", &self.email.is_some())
            .field("notifications", &self.notifications.is_some())
            .field("issuer_url", &self.issuer_url)
            .field("settings_url", &self.settings_url)
            .finish_non_exhaustive()
    }
}

/// Where the parts of [`PasskeyEnrolment`] come from.
#[derive(Debug)]
pub struct PasskeyEnrolmentParts {
    /// The ceremonies, under the configured relying party
    pub passkeys: PasskeyService,
    /// The stores the links, passkeys and accounts live in, shared with the
    /// server's resources
    pub repos: Arc<RepositoryRegistry>,
    /// The mailer, shared with every other sender; `None` refuses a
    /// request, since no link could be sent
    pub email: Option<Arc<ResendEmailService>>,
    /// The catalogue the emails are worded from, shared with every surface
    /// worded from it
    pub strings: Arc<MessagingStringsRegistry>,
    /// The in-app notices, shared with every other trigger; `None` sends
    /// the email alone
    pub notifications: Option<Arc<NotificationService>>,
    /// The issuer the hosted page lives on
    pub issuer_url: String,
    /// The web app's origin, where Settings lives
    pub app_url: String,
}

impl PasskeyEnrolment {
    /// Enrolment over `parts`.
    #[must_use]
    pub fn new(parts: PasskeyEnrolmentParts) -> Self {
        Self {
            passkeys: parts.passkeys,
            repos: parts.repos,
            email: parts.email,
            strings: parts.strings,
            notifications: parts.notifications,
            issuer_url: parts.issuer_url.trim_end_matches('/').to_owned(),
            settings_url: account_settings_url(&parts.app_url),
        }
    }

    /// The web app's section where passkeys are listed and cancelled.
    #[must_use]
    pub fn settings_url(&self) -> &str {
        &self.settings_url
    }

    /// Email `user` a single-use link to add a passkey (`purpose` enrol) or
    /// to recover with a new one, valid [`LINK_LIFETIME`] from `now`.
    ///
    /// # Errors
    /// Rate-limited past [`MAX_LINKS_PER_HOUR`]; unavailable when no mailer
    /// is configured or the email could not be sent; a store error.
    pub async fn request(
        &self,
        user: &User,
        purpose: PasskeyLinkPurpose,
        now: Timestamp,
    ) -> AppResult<()> {
        let Some(email) = &self.email else {
            warn!(user_id = %user.id, "Passkey link not sent: no mailer is configured");
            return Err(AppError::resource_unavailable(
                "Passkey links cannot be emailed from this server",
            ));
        };
        let sent = self
            .repos
            .passkey_enrolment_links
            .count_recent_passkey_enrolment_links(user.id, now - Elapsed::hours(1))
            .await?;
        if sent >= MAX_LINKS_PER_HOUR {
            info!(user_id = %user.id, sent, "Passkey link refused: the hourly budget is spent");
            return Err(AppError::new(
                ErrorCode::RateLimitExceeded,
                "Too many passkey links were requested; try again in an hour",
            )
            .with_retry_after(3600));
        }

        let generated = generate_link_token();
        self.repos
            .passkey_enrolment_links
            .insert_passkey_enrolment_link(&NewPasskeyEnrolmentLink {
                user_id: user.id,
                purpose,
                selector: &generated.selector,
                verifier_hash: &generated.verifier_hash,
                expires_at: now + LINK_LIFETIME,
            })
            .await?;
        // In the fragment, as the verification email's link: a fragment
        // never reaches a server, so the token is in no request log.
        let link = format!(
            "{}{ENROL_PAGE_PATH}#token={}",
            self.issuer_url,
            urlencoding::encode(&generated.token)
        );
        email
            .send_security_notice(&user.email, &self.request_email(user, purpose, link))
            .await?;
        info!(user_id = %user.id, purpose = purpose.as_str(), "Passkey link emailed");
        Ok(())
    }

    /// What the link `token` opens, without redeeming it.
    ///
    /// # Errors
    /// One not-found error for a malformed, unknown, expired, used or locked
    /// link and for a wrong verifier (which costs an attempt).
    pub async fn open(&self, token: &str) -> AppResult<OpenedLink> {
        let (selector, verifier_hash) = split_link_token(token).ok_or_else(invalid_link)?;
        let link = self
            .repos
            .passkey_enrolment_links
            .check_passkey_enrolment_link(&selector, &verifier_hash)
            .await?;
        let user = self
            .repos
            .users
            .get_global(link.user_id)
            .await?
            .ok_or_else(invalid_link)?;
        Ok(OpenedLink {
            user,
            purpose: link.purpose,
        })
    }

    /// Start the registration a link [`Self::open`] read allows, without
    /// redeeming it.
    ///
    /// # Errors
    /// A ceremony store error.
    pub async fn start(
        &self,
        opened: &OpenedLink,
        now: Timestamp,
    ) -> AppResult<PasskeyChallenge<CreationChallengeResponse>> {
        let user = &opened.user;
        let display_name = user.display_name.as_deref().unwrap_or(&user.email);
        Ok(self
            .passkeys
            .start_registration(user.id, &user.email, display_name, now)
            .await?)
    }

    /// Finish the registration the link `token` allows: redeem the link,
    /// verify the browser's `response` to ceremony `ceremony_id`, and store
    /// the passkey as `name`, held [`HOLD`] from `now`. A recovery link
    /// replaces the account's other passkeys. The athlete is then emailed
    /// and notified in the app; a failure to tell them is logged, never
    /// returned, since the passkey is already stored.
    ///
    /// The name is checked before the link is redeemed, so a blank name
    /// spends nothing. Once redeemed, the link is spent whatever the
    /// ceremony's outcome: a refused ceremony needs a new link.
    ///
    /// # Errors
    /// [`PasskeyError::InvalidName`]; the link's not-found error; or the
    /// ceremony's refusal.
    pub async fn finish(
        &self,
        token: &str,
        ceremony_id: &str,
        response: &str,
        name: &str,
        now: Timestamp,
    ) -> AppResult<EnrolledPasskey> {
        let name = passkey_name(name).ok_or(PasskeyError::InvalidName)?;
        let (selector, verifier_hash) = split_link_token(token).ok_or_else(invalid_link)?;
        let link = self
            .repos
            .passkey_enrolment_links
            .redeem_passkey_enrolment_link(&selector, &verifier_hash)
            .await?;
        let approves_after = now + HOLD;
        let passkey_id = match link.purpose {
            PasskeyLinkPurpose::Enrol => {
                self.passkeys
                    .finish_registration(
                        link.user_id,
                        ceremony_id,
                        response,
                        name,
                        approves_after,
                        now,
                    )
                    .await?
            }
            PasskeyLinkPurpose::Recover => {
                self.passkeys
                    .finish_recovery(
                        link.user_id,
                        ceremony_id,
                        response,
                        name,
                        approves_after,
                        now,
                    )
                    .await?
            }
        };
        let enrolled = EnrolledPasskey {
            user_id: link.user_id,
            passkey_id,
            name: name.to_owned(),
            purpose: link.purpose,
            approves_after,
        };
        self.tell_added(&enrolled, now).await;
        Ok(enrolled)
    }

    /// The athlete's passkeys, oldest first, as Settings lists them.
    ///
    /// # Errors
    /// A store error.
    pub async fn list(&self, user_id: Uuid) -> AppResult<Vec<PasskeySummary>> {
        Ok(self
            .repos
            .user_passkeys
            .list_passkeys(user_id)
            .await?
            .iter()
            .map(PasskeySummary::from)
            .collect())
    }

    /// Remove the athlete's passkey `id` while it is still on hold at `now`:
    /// that is the cancel. A passkey past its hold is refused here and
    /// removed only through [`Self::finish_removal`].
    ///
    /// # Errors
    /// Not found for a passkey the athlete does not hold; permission denied,
    /// naming the passkey confirmation it needs, for one past its hold.
    pub async fn remove(&self, user_id: Uuid, id: &str, now: Timestamp) -> AppResult<()> {
        let passkey = self.held_passkey(user_id, id).await?;
        if passkey.approves_after <= now {
            return Err(AppError::new(
                ErrorCode::PermissionDenied,
                "Removing an active passkey needs a confirmation with one of your passkeys",
            ));
        }
        self.delete(user_id, id).await?;
        info!(user_id = %user_id, "Held passkey cancelled");
        Ok(())
    }

    /// Start the passkey proof that removes passkey `id`: an assertion by
    /// one of the athlete's passkeys past their hold, bound to this removal.
    ///
    /// # Errors
    /// Not found for a passkey the athlete does not hold; the ceremony's
    /// refusal (no passkey past its hold).
    pub async fn start_removal(
        &self,
        user_id: Uuid,
        id: &str,
        now: Timestamp,
    ) -> AppResult<PasskeyChallenge<RequestChallengeResponse>> {
        self.held_passkey(user_id, id).await?;
        Ok(self
            .passkeys
            .start_approval(user_id, &removal_binding(id), now)
            .await?)
    }

    /// Finish the proof that removes passkey `id`, then remove it.
    ///
    /// # Errors
    /// The ceremony's refusal (another binding, a response that does not
    /// verify, a passkey on hold); not found once the passkey is gone.
    pub async fn finish_removal(
        &self,
        user_id: Uuid,
        id: &str,
        ceremony_id: &str,
        response: &str,
        now: Timestamp,
    ) -> AppResult<()> {
        self.passkeys
            .finish_approval(user_id, ceremony_id, &removal_binding(id), response, now)
            .await?;
        self.delete(user_id, id).await?;
        info!(user_id = %user_id, "Passkey removed with a passkey confirmation");
        Ok(())
    }

    /// The athlete's passkey `id`; not found when they hold none by it.
    async fn held_passkey(&self, user_id: Uuid, id: &str) -> AppResult<UserPasskey> {
        self.repos
            .user_passkeys
            .get_passkey(id, user_id)
            .await?
            .ok_or_else(|| AppError::not_found("Passkey"))
    }

    /// Delete the athlete's passkey `id`; not found when it is already gone.
    async fn delete(&self, user_id: Uuid, id: &str) -> AppResult<()> {
        if self.repos.user_passkeys.delete_passkey(id, user_id).await? {
            Ok(())
        } else {
            Err(AppError::not_found("Passkey"))
        }
    }

    /// The confirmation email `user` gets for a link of `purpose`.
    fn request_email(
        &self,
        user: &User,
        purpose: PasskeyLinkPurpose,
        link: String,
    ) -> SecurityNoticeEmail {
        let locale = user.locale.as_str();
        let text = |key: &str| self.strings.get(key, locale);
        let (subject, body) = match purpose {
            PasskeyLinkPurpose::Enrol => (
                KEY_PASSKEY_EMAIL_REQUEST_SUBJECT,
                KEY_PASSKEY_EMAIL_REQUEST_BODY,
            ),
            PasskeyLinkPurpose::Recover => (
                KEY_PASSKEY_EMAIL_REQUEST_SUBJECT_RECOVER,
                KEY_PASSKEY_EMAIL_REQUEST_BODY_RECOVER,
            ),
        };
        SecurityNoticeEmail {
            lang: locale.to_owned(),
            subject: text(subject),
            heading: text(KEY_PASSKEY_ENROL_TITLE),
            paragraphs: vec![text(body)],
            button_label: text(KEY_PASSKEY_EMAIL_REQUEST_BUTTON),
            button_url: link,
            footnotes: vec![
                text(KEY_PASSKEY_EMAIL_REQUEST_EXPIRY),
                text(KEY_PASSKEY_EMAIL_REQUEST_NOT_YOU),
            ],
        }
    }

    /// Tell the athlete `enrolled` was added: by email, and in the app.
    /// Best-effort: each failure is logged.
    async fn tell_added(&self, enrolled: &EnrolledPasskey, now: Timestamp) {
        let user = match self.repos.users.get_global(enrolled.user_id).await {
            Ok(Some(user)) => user,
            Ok(None) => return,
            Err(e) => {
                warn!(user_id = %enrolled.user_id, error = %e, "Passkey added: the account could not be read to tell it");
                return;
            }
        };
        if let Some(email) = &self.email {
            if let Err(e) = email
                .send_security_notice(&user.email, &self.added_email(&user, enrolled, now))
                .await
            {
                warn!(user_id = %user.id, error = %e, "Passkey added: the email was not sent");
            }
        }
        self.notify_added(&user, &enrolled.name).await;
    }

    /// The email saying `enrolled` was added at `now`.
    fn added_email(
        &self,
        user: &User,
        enrolled: &EnrolledPasskey,
        now: Timestamp,
    ) -> SecurityNoticeEmail {
        let locale = user.locale.as_str();
        let text = |key: &str| self.strings.get(key, locale);
        let when = now
            .utc_datetime()
            .format("%Y-%m-%d %H:%M UTC")
            .unwrap_or_else(|_| now.to_rfc3339());
        SecurityNoticeEmail {
            lang: locale.to_owned(),
            subject: text(KEY_PASSKEY_EMAIL_ADDED_SUBJECT),
            heading: text(KEY_PASSKEY_EMAIL_ADDED_SUBJECT),
            paragraphs: vec![
                self.strings.render(
                    KEY_PASSKEY_EMAIL_ADDED_BODY,
                    locale,
                    &[&enrolled.name, &when],
                ),
                text(KEY_PASSKEY_EMAIL_ADDED_HOLD),
            ],
            button_label: text(KEY_PASSKEY_EMAIL_ADDED_BUTTON),
            button_url: self.settings_url.clone(),
            footnotes: vec![text(KEY_PASSKEY_EMAIL_ADDED_NOT_YOU)],
        }
    }

    /// The in-app notice, in the account's first tenant; none when the
    /// server sends no notices or the account belongs to no tenant.
    async fn notify_added(&self, user: &User, name: &str) {
        let Some(notifications) = &self.notifications else {
            return;
        };
        let tenant = match self.repos.tenants.first_for_user(user.id).await {
            Ok(tenant) => tenant,
            Err(e) => {
                warn!(user_id = %user.id, error = %e, "Passkey added: the account's tenant could not be read for the notice");
                return;
            }
        };
        let Some(tenant) = tenant else {
            warn!(user_id = %user.id, "Passkey added: the account belongs to no tenant, so no in-app notice");
            return;
        };
        trigger_passkey_added(
            notifications,
            user.id,
            CommereTenantId(tenant.as_uuid()),
            name,
        )
        .await;
    }
}

/// The binding of the proof that removes passkey `id`.
fn removal_binding(id: &str) -> String {
    format!("{REMOVAL_BINDING_PREFIX}{id}")
}

/// The one error a link that opens nothing answers.
fn invalid_link() -> AppError {
    AppError::not_found("Passkey link is invalid, expired, or already used")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_url_is_the_frontend_else_the_server_without_a_trailing_slash() {
        let mut config = ServerConfig {
            base_url: "https://api.dravr.test/".to_owned(),
            ..ServerConfig::default()
        };
        assert_eq!(
            app_url(&config),
            "https://api.dravr.test",
            "bug: a server with no web app origin links nowhere, or keeps its slash"
        );
        config.frontend_url = Some("  ".to_owned());
        assert_eq!(
            app_url(&config),
            "https://api.dravr.test",
            "bug: a blank frontend URL was taken for the web app"
        );
        config.frontend_url = Some("https://app.dravr.test/".to_owned());
        assert_eq!(
            app_url(&config),
            "https://app.dravr.test",
            "bug: the web app's own origin was not preferred"
        );
    }

    #[test]
    fn the_account_pane_is_one_hash_under_the_app() {
        assert_eq!(
            account_settings_url("https://app.dravr.test"),
            "https://app.dravr.test/#settings/account",
            "bug: the Account pane is not one hash under the app"
        );
        assert_eq!(
            account_settings_url("https://app.dravr.test/"),
            "https://app.dravr.test/#settings/account",
            "bug: a trailing slash doubles in the link"
        );
    }

    #[test]
    fn a_removal_proof_is_bound_to_the_passkey_it_removes() {
        assert_eq!(removal_binding("abc"), "remove:abc");
        assert_ne!(removal_binding("abc"), removal_binding("abd"));
    }

    #[test]
    fn a_summary_never_carries_the_stored_credential() {
        let at = Timestamp::now();
        let summary = PasskeySummary::from(&UserPasskey {
            id: "cred".to_owned(),
            user_id: Uuid::new_v4(),
            passkey: "{\"secret-ish\":true}".to_owned(),
            name: "Phone".to_owned(),
            approves_after: at,
            created_at: at,
            last_used_at: None,
        });
        let json = serde_json::to_value(&summary).unwrap_or_default();
        assert!(json.get("passkey").is_none(), "{json}");
        assert_eq!(json["name"], "Phone");
    }
}
