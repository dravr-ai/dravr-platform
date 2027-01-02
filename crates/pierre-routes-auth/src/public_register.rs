// ABOUTME: The public register form: its guards, the account it opens, and one answer whether or not the address had one
// ABOUTME: Split from login.rs; what the answer leaves out is mailed to the address, after the answer has left

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Creating an account from the public form (carnet#1063, carnet#2224).
//!
//! The form never says an address already has an account. A registration for
//! one answers as a new one would: the same status, words and time
//! ([`ANSWER_STEP`]), with the same password hashed and no `user_id` in
//! either. What differs goes to the inbox alone: a new account's confirmation
//! link, or a note to the owner of an existing one.
//!
//! A server that activates registrations at once (`AUTO_APPROVE_USERS`, the
//! local development and test posture) signs the person straight in, so
//! there the answer carries the account, and an address already taken is
//! refused by name.

use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pierre_auth::dto::auth::{RegisterRequest, RegisterResponse, RegistrationActivation};
use pierre_cache::{CacheKey, CacheResource};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{normalize_email, TenantId, UserStatus};
use pierre_email::ResendEmailService;
use pierre_middleware::PeerAddress;
use pierre_services::auth::{is_address_taken, AuthService, RedeemedSignupCode};
use pierre_services::signup_guards::{meter_sign_up, pass_human_check};
use secrecy::ExposeSecret;
use tokio::time::{sleep_until, Instant};
use tracing::{error, field::Empty, info, warn, Instrument};
use uuid::Uuid;

use crate::email_verification::issue_verification_email;
use crate::login::record_new_account;
use crate::registering_browser::RegisteringBrowser;
use crate::registration_sign_in::{registration_sign_in_code, PublicRegisterResponse};
use crate::signup_code::{hold_link_invite, join_coach_group, meter_signup_code};
use crate::signup_guards::{client_address, PublicRegisterRequest};
use crate::AuthRoutesContext;

/// A registration that waits on something answers on a whole multiple of this
/// after it arrived. An existing account is found before a new one is
/// written, so the time alone would otherwise tell the two apart; the step is
/// above what writing an account takes, and a slower write answers on the
/// next one.
const ANSWER_STEP: Duration = Duration::from_secs(1);

/// How often the owner of an address is told someone signed up with it again.
const OWNER_NOTICE_EVERY: Duration = Duration::from_hours(24);

/// The cache key namespace that spaces the owner's notices.
const OWNER_NOTICE_NAMESPACE: &str = "signup_owner_notice";

/// Post-registration email dispatch
///
/// Sends a "pending review" email for new accounts an admin reviews, or a
/// "welcome / account approved" email for accounts that were auto-approved at
/// registration time. An account that waits on its address is under no review,
/// so it gets no mail here: the confirmation link that follows is what
/// activates it. Never fails its caller: missing Resend config or transient
/// delivery errors are logged as warnings only.
async fn send_post_registration_email(
    resources: &AuthRoutesContext,
    email: &str,
    response: &RegisterResponse,
) {
    if response.activation == RegistrationActivation::ConfirmEmail {
        return;
    }
    let Some(email_svc) = resources.email_service.as_ref() else {
        warn!(
            user_id = %response.user_id,
            "Email service not configured — skipping registration confirmation email"
        );
        return;
    };

    let sign_in_url = resources.config.frontend_url.as_deref();
    match send_registration_email(email_svc, email, response, sign_in_url).await {
        Ok(()) => info!(
            user_id = %response.user_id,
            status = ?response.user_status,
            "Registration confirmation email sent"
        ),
        Err(e) => warn!(
            user_id = %response.user_id,
            error = %e,
            "Failed to send registration confirmation email — user not notified"
        ),
    }
}

/// Send the email matching the new account's status: "account approved" for
/// one auto-approved at registration, "pending review" otherwise.
async fn send_registration_email(
    email_svc: &ResendEmailService,
    email: &str,
    response: &RegisterResponse,
    sign_in_url: Option<&str>,
) -> AppResult<()> {
    let display_name = response.display_name.as_deref();
    if response.user_status == UserStatus::Active {
        email_svc
            .send_registration_approved(email, display_name, sign_in_url)
            .await
    } else {
        email_svc
            .send_registration_pending(email, display_name)
            .await
    }
}

/// Mail a new account what it waits on, then the link that proves its
/// address.
///
/// Public self-registration only. An admin-created account is vouched for by
/// the admin who created it, and CLI/service accounts have no inbox to
/// confirm from. Best-effort: the account exists, and the waiting screen
/// offers a resend.
async fn mail_new_account(resources: &AuthRoutesContext, response: &RegisterResponse) {
    send_post_registration_email(resources, &response.email, response).await;
    if let Ok(user_id) = Uuid::parse_str(&response.user_id) {
        issue_verification_email(
            resources,
            user_id,
            &response.email,
            response.display_name.as_deref(),
        )
        .await;
    }
}

/// Tell the owner of `email` that someone signed up with it again: a note
/// that the account exists, at most once a day.
///
/// An account still waiting on its address gets the same note and no new
/// confirmation link. The password just typed is not the account's, so the
/// person signs in, or resets the password, first; the waiting screen then
/// sends the link to whoever holds the account.
async fn mail_existing_account(resources: &AuthRoutesContext, email: &str) -> AppResult<()> {
    let Some(user) = resources.repos.users.get_by_email(email).await? else {
        return Ok(());
    };
    if user.user_status == UserStatus::Suspended {
        return Ok(());
    }
    let Some(email_svc) = resources.email_service.as_ref() else {
        warn!(user_id = %user.id, "Email service not configured — the owner is not told of the sign-up");
        return Ok(());
    };
    let notice = CacheKey::new(
        TenantId::nil(),
        user.id,
        OWNER_NOTICE_NAMESPACE.to_owned(),
        CacheResource::Custom("account_exists".to_owned()),
    );
    if !resources
        .cache
        .set_if_absent(&notice, &true, OWNER_NOTICE_EVERY)
        .await?
    {
        return Ok(());
    }
    email_svc
        .send_account_exists(
            &user.email,
            user.display_name.as_deref(),
            resources.config.frontend_url.as_deref(),
        )
        .await?;
    info!(user_id = %user.id, "Owner told of a sign-up with their address");
    Ok(())
}

/// What a new account gets besides its row: the coach's group its code
/// joins, and the group a link invited it to.
async fn settle_invites(
    resources: &AuthRoutesContext,
    body: &PublicRegisterRequest,
    response: &RegisterResponse,
    redeemed: Option<&RedeemedSignupCode>,
) {
    let Ok(user_id) = Uuid::parse_str(&response.user_id) else {
        return;
    };
    if let Some(redeemed) = redeemed {
        join_coach_group(resources, redeemed, user_id).await;
    }
    if let Some(code) = body.group_invite_code.as_ref() {
        hold_link_invite(resources, user_id, code).await;
    }
}

/// How long after it arrived a registration that took `worked` answers: the
/// next whole [`ANSWER_STEP`], one at least.
fn answer_after(worked: Duration) -> Duration {
    let steps = worked.as_millis() / ANSWER_STEP.as_millis() + 1;
    ANSWER_STEP * u32::try_from(steps).unwrap_or(u32::MAX)
}

/// The answer to a registration that waits on something, the same for a new
/// account and an address that had one, on the first whole [`ANSWER_STEP`]
/// after it `started` ([`answer_after`]). `browser` keeps its secret either
/// way.
async fn answer_waiting(
    request: RegisterRequest,
    email: String,
    activation: RegistrationActivation,
    browser: &RegisteringBrowser,
    started: Instant,
) -> Response {
    sleep_until(started + answer_after(started.elapsed())).await;
    created(
        PublicRegisterResponse::waiting(email, request.display_name, activation),
        browser,
    )
}

/// The `201` a registration answers, leaving `browser` its secret.
fn created(answer: PublicRegisterResponse, browser: &RegisteringBrowser) -> Response {
    let mut response = (StatusCode::CREATED, Json(answer)).into_response();
    browser.remember(response.headers_mut());
    response
}

/// Record that the account `response` answers for was registered in
/// `browser`, before its confirmation link is mailed. Failing that, the link
/// asks for a new password.
async fn bind_to_browser(
    service: &AuthService,
    response: &RegisterResponse,
    browser: &RegisteringBrowser,
) {
    let Ok(user_id) = Uuid::parse_str(&response.user_id) else {
        return;
    };
    if let Err(e) = service
        .bind_password_to_browser(user_id, browser.hash())
        .await
    {
        error!(user_id = %user_id, error = %e, "Account created but its browser not recorded");
    }
}

/// Handle public user self-registration
///
/// This endpoint allows users to register themselves without admin authentication.
/// New users are created in "Pending" status: an admin approves them, or the
/// confirmation link activates them when a rule admits their address (an allowed
/// address or domain, sign-up open to verified addresses, a signup code). Only
/// `AUTO_APPROVE_USERS` creates them active.
///
/// The sign-up guards apply first, cheapest first (carnet#1063): the client
/// address's window, then the bot check, then the admin's bounds and the
/// address's domain inside [`pierre_services::auth::AuthService::self_register`].
///
/// An address that already has an account is answered as a new one (the module
/// documentation says how).
#[tracing::instrument(
    skip(resources, peer, headers, body),
    fields(
        route = "public_register",
        user_id = Empty,
        tenant_id = Empty,
        source = Empty,
        success = Empty,
        utm_source = Empty,
        utm_medium = Empty,
        utm_campaign = Empty,
        utm_term = Empty,
        utm_content = Empty,
        ref = Empty,
        placement = Empty,
        lang = Empty
    )
)]
pub(crate) async fn handle_public_register(
    State(resources): State<AuthRoutesContext>,
    peer: PeerAddress,
    headers: HeaderMap,
    Json(body): Json<PublicRegisterRequest>,
) -> Result<Response, AppError> {
    let started = Instant::now();
    info!("Public self-registration attempt");
    body.attribution.record_on_current_span();

    let client = client_address(&resources.rate_limiter, peer, &headers);
    meter_sign_up(&resources.rate_limiter, client).await?;
    pass_human_check(
        resources.human_check.as_deref(),
        body.turnstile_token
            .as_ref()
            .map(ExposeSecret::expose_secret),
        client,
    )
    .await?;
    // A group invite is a bearer code too, so carrying one is metered as
    // entering one is; one attempt however many codes the form carried.
    if body.signup_code.is_some() || body.group_invite_code.is_some() {
        meter_signup_code(&resources.rate_limiter, client).await?;
    }

    let browser = RegisteringBrowser::recognize_or_mint(&headers);
    let auth_service = resources.account_service();
    let email = normalize_email(&body.account.email);
    let announced = auth_service
        .announced_activation(&email, body.signup_code.is_some())
        .await?;
    let registered = match body.signup_code.as_ref() {
        Some(code) => {
            auth_service
                .self_register_with_code(body.account.clone(), code)
                .await
        }
        None => auth_service
            .self_register(body.account.clone())
            .await
            .map(|response| (response, None)),
    };

    match registered {
        Ok((response, redeemed)) => {
            // notify: record the new user and their personal tenant on the
            // current span so the NotifyLayer attributes user.signed_up without
            // re-passing them. The operational tier keys on the tenant, so
            // without it the event lands on the shared `service` identity.
            // A sign-up left Pending also raises `user.pending_approval` from
            // inside self_register(), which is what reaches the admins.
            record_new_account(&response);
            info!(
                target: "notify",
                event = "user.signed_up",
                source = "web",
                "user account created"
            );
            bind_to_browser(&auth_service, &response, &browser).await;
            settle_invites(&resources, &body, &response, redeemed.as_ref()).await;

            if response.activation == RegistrationActivation::Active {
                // Sign the athlete straight in when the account came out active
                // and the app asked (carnet#1147): a code the app redeems at
                // /oauth/token, never a session set here.
                let sign_in_code =
                    registration_sign_in_code(&resources, &response, body.sign_in.as_ref()).await;
                let answer = PublicRegisterResponse::active(&response, sign_in_code);
                spawn_new_account_mail(resources, response);
                return Ok(created(answer, &browser));
            }
            // Auto-approval held back (a deleted account's address) leaves the
            // account in review, which the announcement cannot know.
            let activation = if announced == RegistrationActivation::Active {
                response.activation
            } else {
                announced
            };
            spawn_new_account_mail(resources, response);
            Ok(answer_waiting(body.account, email, activation, &browser, started).await)
        }
        Err(e) if is_address_taken(&e) && announced != RegistrationActivation::Active => {
            info!("Registration for an address that has an account; its owner is told by email");
            let background = resources.background.clone();
            let owner = email.clone();
            background.spawn(
                async move {
                    if let Err(e) = mail_existing_account(&resources, &owner).await {
                        warn!(error = %e, "The owner of an address could not be told of a sign-up with it");
                    }
                }
                .in_current_span(),
            );
            Ok(answer_waiting(body.account, email, announced, &browser, started).await)
        }
        Err(e) => {
            if e.is_server_fault() {
                error!("Public registration failed: {}", e);
            } else {
                warn!("Public registration refused: {}", e);
            }
            Err(e)
        }
    }
}

/// Mail the new account after the answer, tracked so a shutdown waits for it:
/// the time the mails take would otherwise tell a new account from an
/// existing one, and their failure must not read as a failed sign-up.
fn spawn_new_account_mail(resources: AuthRoutesContext, response: RegisterResponse) {
    let background = resources.background.clone();
    background
        .spawn(async move { mail_new_account(&resources, &response).await }.in_current_span());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_leaves_on_a_whole_step_whatever_the_work_took() {
        let answered = |worked| answer_after(Duration::from_millis(worked));
        assert_eq!(answered(0), ANSWER_STEP);
        assert_eq!(answered(250), answered(950), "the same answer time");
        assert_eq!(answered(1_050), ANSWER_STEP * 2);
        assert_eq!(answered(1_050), answered(1_900));
    }
}
