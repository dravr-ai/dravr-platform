// ABOUTME: The Dravr app's approval of an outside app's refused step-up (carnet#1833): list the asks, review one, approve it with a passkey, decline it
// ABOUTME: The review's plain lines and version are built here; the child is stored under the ask's own parent as the hosted screen stores it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # In-app step-up approval (carnet#1833)
//!
//! An app refused a one-off T2 read or an agent write the athlete could
//! allow leaves an ask (`pending_step_ups`). The athlete answers it in the
//! Dravr app's Connected apps:
//!
//! | Route | Does |
//! |---|---|
//! | `GET /api/me/step-ups` | the live asks of the session's tenant |
//! | `POST /api/me/step-ups/{id}/approval/options` | the review's plain lines, labels and streams, and a passkey ceremony bound to `approve-app:{digest}:{id}` |
//! | `POST /api/me/step-ups/{id}/approval` | `{ ceremony_id, response, streams? }`: checks, finishes the ceremony, stores the child, deletes the ask |
//! | `POST /api/me/step-ups/{id}/decline` | deletes the ask |
//!
//! Only the athlete's own web or mobile session calls them
//! ([`AuthResult::is_own_first_party_session`](pierre_auth::auth::AuthResult::is_own_first_party_session)):
//! an API key, an outside app's token or an admin's support session is
//! refused. The review has its own consent version ([`app_screen_version`]),
//! a digest of what the app shows, and the passkey signs the review digest of
//! the terms under it.
//!
//! Approval checks, in order: the account (suspended, pending, awaiting its
//! email proof), the legal acceptance, the ask, its parent (live, the same
//! client), the kind's own conditions (a read: a preset parent, the step-up
//! wording, a live Host Profile T2 basis; a write: the agent-write wording,
//! and streams the live write child does not already cover), a passkey past
//! its hold, then the proof. The child is stored first and the ask deleted
//! after; a parent gone in between deletes the ask and answers `410`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_server::authorization_details::{
    agent_write_review_digest, athlete_zone, review_digest, GrantDocument, ResolvedAgentWrite,
    ResolvedDetails, StepUpResult, Stream, AGENT_WRITE_SCOPE,
};
use pierre_auth::oauth2_server::client_registration::{client_display_host, redirects_to_loopback};
use pierre_auth::oauth2_server::models::OAuth2Error;
use pierre_auth::passkeys::PasskeyError;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::{
    OAuthClientGrant, PendingStepUpKind, User, UserStatus, OWNER_VERIFIED_ACR,
};
use pierre_database::repositories::PendingStepUp;
use pierre_middleware::extract_auth_from_headers;
use pierre_runtime_context::{require_tenant, MiddlewareCtx};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::agent_write::{write_grant_row, write_until, WriteGrantTerms};
use super::consent::{AWAITS_APPROVAL, AWAITS_EMAIL_PROOF, SUSPENDED};
use super::consent_copy::{client_label, ClientTrust};
use super::consent_lines::{
    app_review, app_screen_version, stream_labels, AppClient, AppReview, Form, StepUpWording,
    WriteWording,
};
use super::consent_text::ConsentText;
use super::federated_login::no_store;
use super::passkey_approval::{app_approval_binding, confirm_passkey_proof, PasskeyApprovals};
use super::picker::{agent_write_offered, narrowed_to_streams, step_up_offered};
use super::step_up::StepUpApproval;
use super::{OAuth2Context, OAuth2Routes};
use crate::oauth2_rate_limited::page_refusal;

/// `details.reason` of a `403` the account's state answers, beside the
/// `AccountSuspended` and `AccountPending` codes: the web app reads it as
/// "the account may not approve anything now".
const ACCOUNT_BLOCKED: &str = "account_blocked";

/// `details.reason` of the `403` of a passkey proof that did not verify: the
/// web app reads it as "try the passkey again", and every other approval
/// `403` (a passkey still on hold, an app whose grant no longer allows the
/// ask) as the server words it.
const PROOF_NOT_CONFIRMED: &str = "passkey_not_confirmed";

/// The refusal while passkeys are off: nothing can be approved.
const PASSKEYS_OFF: &str =
    "passkeys are not available on this server, so no request can be approved";

/// The answer about an ask that is no longer waiting.
const ASK_GONE: &str =
    "this request is no longer waiting: its app's grant ended, or it was answered";

/// The answer about an ask already covered by a live grant.
const ASK_ANSWERED: &str = "this request is already approved";

/// The refusal of a proof made for other terms or another request.
const REVIEW_CHANGED: &str = "what this request asks changed since it was shown; review it again";

/// The refusal while the catalogue does not word the review.
const NOT_WORDED: &str = "this kind of request cannot be approved here yet";

/// The routes the Dravr app answers an app's refused step-up through
/// (carnet#1833).
#[derive(Debug)]
pub struct AppApprovalRoutes;

/// What the routes hold: the consent flow's context, and the server's,
/// which authenticates the athlete's session.
struct AppApprovalState<C> {
    oauth2: OAuth2Context,
    ctx: Arc<C>,
}

impl<C> Clone for AppApprovalState<C> {
    fn clone(&self) -> Self {
        Self {
            oauth2: self.oauth2.clone(),
            ctx: Arc::clone(&self.ctx),
        }
    }
}

impl AppApprovalRoutes {
    /// The four `/api/me/step-ups` routes, over `oauth2` (the consent flow's
    /// context) and `ctx` (the server's, which authenticates the session and
    /// resolves its tenant).
    pub fn routes<C: MiddlewareCtx>(oauth2: OAuth2Context, ctx: Arc<C>) -> Router {
        Router::new()
            .route("/api/me/step-ups", get(handle_list::<C>))
            .route(
                "/api/me/step-ups/{id}/approval/options",
                post(handle_options::<C>),
            )
            .route("/api/me/step-ups/{id}/approval", post(handle_approve::<C>))
            .route("/api/me/step-ups/{id}/decline", post(handle_decline::<C>))
            .with_state(AppApprovalState { oauth2, ctx })
    }
}

/// One ask, as `GET /api/me/step-ups` lists it.
#[derive(Debug, Serialize)]
struct StepUpView {
    /// The ask's id, which its approval and decline name
    id: String,
    /// The app's OAuth client id
    client_id: String,
    /// The name the app registered; `None` when it gave none
    client_name: Option<String>,
    /// Where the app is, as Connected apps shows it
    client_host: Option<String>,
    /// What the approval stores
    kind: PendingStepUpKind,
    /// owl's names of the streams the app asked for
    streams: Vec<String>,
    /// The tool the app was refused while calling
    tool_name: String,
    /// When the ask lapses unless the app asks again (RFC 3339)
    expires_at: String,
}

/// The review of one ask and the ceremony an Allow answers.
#[derive(Debug, Serialize)]
struct ReviewChallenge<T> {
    /// The ceremony: its id and the browser's options
    #[serde(flatten)]
    challenge: T,
    /// The consent sentences, in order, plain text
    lines: Vec<String>,
    /// owl's names of the streams offered
    streams: Vec<String>,
    /// The approve button's words
    allow_label: String,
    /// The decline button's words
    deny_label: String,
}

/// Body of `POST /api/me/step-ups/{id}/approval`.
#[derive(Debug, Deserialize)]
struct ApprovalBody {
    /// The ceremony the options answered with
    ceremony_id: String,
    /// The browser's `PublicKeyCredential`, as JSON
    response: serde_json::Value,
    /// The read streams left ticked (owl's names); all offered when absent.
    /// A write is approved whole and sends none.
    #[serde(default)]
    streams: Option<Vec<String>>,
}

/// What an ask asks, rebuilt from the stored ask and the live grants.
enum Terms {
    /// A one-off question over these details
    Read(Box<ResolvedDetails>),
    /// An agent-write grant of these terms
    Write(ResolvedAgentWrite),
}

/// An ask as the review shows it and the passkey signs it.
struct Review {
    ask: PendingStepUp,
    parent: OAuthClientGrant,
    user: User,
    terms: Terms,
    shown: AppReview,
    /// owl's names of the streams offered
    offered: Vec<String>,
    /// The review's consent version ([`app_screen_version`])
    version: String,
    /// The review digest of the terms under that version
    digest: String,
}

/// The signed-in athlete and their session's tenant.
struct Caller {
    user_id: Uuid,
    tenant_id: String,
}

/// An answer with `error`'s code and message.
fn refused(error: AppError) -> Response {
    no_store(error.into_response())
}

/// The `403` of an account whose owed legal acceptance blocks it: the
/// account's state answers it, so it carries [`ACCOUNT_BLOCKED`].
fn terms_blocking() -> Response {
    let mut error = AppError::new(
        ErrorCode::PermissionDenied,
        "accept the Terms and the Privacy Policy in the Dravr app before approving an app's request",
    );
    error.details = Some(Box::new(json!({ "reason": ACCOUNT_BLOCKED })));
    refused(error)
}

/// A `410`: the ask is no longer waiting.
fn gone(message: &str) -> Response {
    let mut response = refused(AppError::new(ErrorCode::ResourceNotFound, message));
    *response.status_mut() = StatusCode::GONE;
    response
}

/// The answer of an `OAuth2Error` the consent flow's own steps refused with.
///
/// A refusal (`access_denied`, `invalid_scope`) means the app's grant no
/// longer covers what the ask asks: a client-visible `403` carries one
/// reviewed sentence, and the flow's own reason goes to the log.
fn oauth_refused(error: &OAuth2Error) -> Response {
    let message = oauth_message(error);
    match error.error.as_str() {
        "access_denied" | "invalid_scope" => {
            info!(reason = %message, "The consent flow refused an in-app approval");
            refused(AppError::new(
                ErrorCode::PermissionDenied,
                "this app's connection no longer allows what this request asks; the app has to connect again",
            ))
        }
        "invalid_request" | "invalid_authorization_details" => {
            refused(AppError::new(ErrorCode::InvalidInput, message))
        }
        "temporarily_unavailable" => {
            refused(AppError::new(ErrorCode::ResourceUnavailable, message))
        }
        _ => refused(AppError::new(ErrorCode::InternalError, message)),
    }
}

/// The answer to a body whose ticked streams the ask cannot take: none
/// ticked, or one it never asked for.
fn bad_ticks(error: &OAuth2Error) -> Response {
    refused(AppError::new(ErrorCode::InvalidInput, oauth_message(error)))
}

/// What `error` says: its description, else its code.
fn oauth_message(error: &OAuth2Error) -> String {
    error
        .error_description
        .clone()
        .unwrap_or_else(|| error.error.clone())
}

/// The throttle's answer, as JSON: `429` past the allowance, `503` while
/// the limiter cannot count.
fn throttled(error: &OAuth2Error) -> Response {
    let status = if error.error == "temporarily_unavailable" {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::TOO_MANY_REQUESTS
    };
    no_store((status, Json(error)).into_response())
}

/// The athlete whose own Dravr session this is, and its tenant.
async fn caller<C: MiddlewareCtx>(
    state: &AppApprovalState<C>,
    headers: &HeaderMap,
) -> Result<Caller, Box<Response>> {
    let auth = extract_auth_from_headers(headers, &state.ctx)
        .await
        .map_err(refused)?;
    if !auth.is_own_first_party_session() {
        warn!(user_id = %auth.user_id, "A step-up ask was reached by another credential than the athlete's own session");
        return Err(refused(AppError::new(
            ErrorCode::PermissionDenied,
            "only your own Dravr session can answer an app's request; sign in to the Dravr app",
        ))
        .into());
    }
    let tenant_id = require_tenant(&state.ctx, &auth)
        .await
        .map_err(refused)?
        .to_string();
    Ok(Caller {
        user_id: auth.user_id,
        tenant_id,
    })
}

/// The passkey approvals, or the `503` of a server where passkeys are off.
fn passkeys(context: &OAuth2Context) -> Result<&PasskeyApprovals, Box<Response>> {
    context
        .passkeys
        .as_ref()
        .ok_or_else(|| Box::new(refused(AppError::resource_unavailable(PASSKEYS_OFF))))
}

/// `GET /api/me/step-ups`: the asks still waiting in the session's tenant,
/// most recently refused first.
async fn handle_list<C: MiddlewareCtx>(
    State(state): State<AppApprovalState<C>>,
    headers: HeaderMap,
) -> Response {
    list(&state, &headers)
        .await
        .unwrap_or_else(|refusal| *refusal)
}

async fn list<C: MiddlewareCtx>(
    state: &AppApprovalState<C>,
    headers: &HeaderMap,
) -> Result<Response, Box<Response>> {
    let caller = caller(state, headers).await?;
    let context = &state.oauth2;
    passkeys(context)?;
    let asks = context
        .pending_step_ups
        .list_live_pending_step_ups(
            &caller.user_id.to_string(),
            &caller.tenant_id,
            Timestamp::now(),
        )
        .await
        .map_err(refused)?;
    let mut views = Vec::with_capacity(asks.len());
    for ask in asks {
        let client = context
            .oauth2_server
            .get_client(&ask.client_id)
            .await
            .map_err(refused)?;
        let redirect_uris = client.as_ref().map_or(&[][..], |c| &c.redirect_uris[..]);
        views.push(StepUpView {
            client_host: client_display_host(&ask.client_id, redirect_uris),
            client_name: client.and_then(|client| client.client_name),
            id: ask.id,
            client_id: ask.client_id,
            kind: ask.kind,
            streams: ask.streams,
            tool_name: ask.tool_name,
            expires_at: ask.expires_at.to_rfc3339(),
        });
    }
    Ok(no_store(Json(json!({ "step_ups": views })).into_response()))
}

/// `POST /api/me/step-ups/{id}/approval/options`: the review of ask `id`
/// and the passkey ceremony bound to it.
async fn handle_options<C: MiddlewareCtx>(
    State(state): State<AppApprovalState<C>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let limiter = &state.oauth2.rate_limiter;
    if let Some(refusal) = page_refusal(limiter, addr, &headers, throttled).await {
        return refusal;
    }
    options(&state, &headers, &id)
        .await
        .unwrap_or_else(|refusal| *refusal)
}

async fn options<C: MiddlewareCtx>(
    state: &AppApprovalState<C>,
    headers: &HeaderMap,
    id: &str,
) -> Result<Response, Box<Response>> {
    let caller = caller(state, headers).await?;
    let context = &state.oauth2;
    let approvals = passkeys(context)?;
    let review = review(context, &caller, id).await?;
    let challenge = approvals
        .service
        .start_approval(
            caller.user_id,
            &app_approval_binding(&review.digest, &review.ask.id),
            Timestamp::now(),
        )
        .await
        .map_err(|e| not_ready(&e, approvals, caller.user_id))?;
    let Review { shown, offered, .. } = review;
    Ok(no_store(
        Json(ReviewChallenge {
            challenge,
            lines: shown.lines,
            streams: offered,
            allow_label: shown.allow_label,
            deny_label: shown.deny_label,
        })
        .into_response(),
    ))
}

/// The answer to an athlete whose passkeys cannot confirm yet, `error` as
/// the passkey service answered it.
fn not_ready(error: &PasskeyError, approvals: &PasskeyApprovals, user_id: Uuid) -> Response {
    match error {
        PasskeyError::NoPasskey => refused(AppError::new(
            ErrorCode::PermissionDenied,
            format!(
                "passkey_required: your account has no passkey; add one in Settings ({}), then approve this request again",
                approvals.settings_url
            ),
        )),
        PasskeyError::OnlyHeldPasskeys { approves_after } => refused(AppError::new(
            ErrorCode::PermissionDenied,
            format!(
                "passkey_required: your new passkey can approve this from {}; approve this request again then",
                approves_after.to_rfc3339()
            ),
        )),
        _ => {
            error!(user_id = %user_id, error = %error, "The athlete's passkeys could not be read for a step-up ask");
            refused(AppError::internal("The passkeys could not be read"))
        }
    }
}

/// `POST /api/me/step-ups/{id}/approval`: approve ask `id` with the passkey
/// proof the body carries.
async fn handle_approve<C: MiddlewareCtx>(
    State(state): State<AppApprovalState<C>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ApprovalBody>,
) -> Response {
    let limiter = &state.oauth2.rate_limiter;
    if let Some(refusal) = page_refusal(limiter, addr, &headers, throttled).await {
        return refusal;
    }
    approve(&state, &headers, &id, &body)
        .await
        .unwrap_or_else(|refusal| *refusal)
}

async fn approve<C: MiddlewareCtx>(
    state: &AppApprovalState<C>,
    headers: &HeaderMap,
    id: &str,
    body: &ApprovalBody,
) -> Result<Response, Box<Response>> {
    let caller = caller(state, headers).await?;
    let context = &state.oauth2;
    let approvals = passkeys(context)?;
    let review = review(context, &caller, id).await?;
    approvals
        .service
        .approval_ready(caller.user_id, Timestamp::now())
        .await
        .map_err(|e| not_ready(&e, approvals, caller.user_id))?;
    // The selection is read before the proof: a malformed one spends no
    // ceremony.
    let selected = selection(&review, body)?;
    let confirmed_at = confirm_passkey_proof(
        approvals,
        &app_approval_binding(&review.digest, &review.ask.id),
        &body.ceremony_id,
        &body.response.to_string(),
        caller.user_id,
    )
    .await
    .map_err(proof_refused)?;
    let stored = store(context, &caller, &review, selected, confirmed_at).await?;
    let ask = &review.ask;
    delete_ask(context, &caller, &ask.id).await;
    let Some(child_id) = stored else {
        info!(user_id = %caller.user_id, client_id = %ask.client_id, "A step-up ask's parent ended before its approval was stored");
        return Err(gone(ASK_GONE).into());
    };
    info!(user_id = %caller.user_id, client_id = %ask.client_id, kind = ask.kind.as_str(), child_grant_id = %child_id, "A step-up ask was approved in the Dravr app");
    Ok(no_store(StatusCode::NO_CONTENT.into_response()))
}

/// The streams a read ask's approval keeps: those the body left ticked,
/// or every offered one when it names none. `None` for a write ask.
fn selection(
    review: &Review,
    body: &ApprovalBody,
) -> Result<Option<ResolvedDetails>, Box<Response>> {
    let Terms::Read(details) = &review.terms else {
        return Ok(None);
    };
    let selected = match &body.streams {
        Some(ticked) => narrowed_to_streams(details, ticked.iter().map(String::as_str))
            .map_err(|e| Box::new(bad_ticks(&e)))?,
        None => ResolvedDetails::clone(details),
    };
    Ok(Some(selected))
}

/// Store the child the athlete approved, of the review's kind. Returns its
/// id; `None` when the parent ended in between.
async fn store(
    context: &OAuth2Context,
    caller: &Caller,
    review: &Review,
    selected: Option<ResolvedDetails>,
    confirmed_at: Timestamp,
) -> Result<Option<String>, Box<Response>> {
    match (&review.terms, selected) {
        (Terms::Read(_), Some(selected)) => {
            store_read(context, caller, review, selected, confirmed_at).await
        }
        (Terms::Write(terms), _) => store_write(context, caller, review, terms, confirmed_at).await,
        (Terms::Read(_), None) => {
            error!(ask_id = %review.ask.id, "A read ask's selection was not read");
            Err(refused(AppError::internal("The selection was not read")).into())
        }
    }
}

/// The answer to a passkey proof that did not verify.
fn proof_refused(error: PasskeyError) -> Response {
    match error {
        // Bound to another ask, or to terms the ask no longer asks.
        PasskeyError::BindingMismatch => {
            refused(AppError::new(ErrorCode::ResourceLocked, REVIEW_CHANGED))
        }
        PasskeyError::Store(e) => refused(e),
        PasskeyError::CeremonyNotFound => refused(AppError::not_found("passkey ceremony")),
        _ => {
            let mut error = AppError::new(
                ErrorCode::PermissionDenied,
                "the passkey confirmation did not verify for this request; approve it again",
            );
            error.details = Some(Box::new(json!({ "reason": PROOF_NOT_CONFIRMED })));
            refused(error)
        }
    }
}

/// Store the read child the athlete approved, `selected` the streams left
/// ticked, under the ask's parent. Returns the child's id; `None` when the
/// parent ended in between.
async fn store_read(
    context: &OAuth2Context,
    caller: &Caller,
    review: &Review,
    selected: ResolvedDetails,
    confirmed_at: Timestamp,
) -> Result<Option<String>, Box<Response>> {
    // The child records the digest of what the athlete left ticked, under
    // the review's version, as the hosted screen records its selection.
    let selection = review_digest(&review.version, Some(&selected)).map_err(refused)?;
    let text = ConsentText::new(&context.strings, &review.user.locale);
    let approval = StepUpApproval {
        client_id: &review.ask.client_id,
        // The parent's own scope: a step-up never widens it.
        scope: &review.parent.scope,
        details: selected,
        review_digest: selection,
        consent_locale: text.lang().to_owned(),
        zone: athlete_zone(review.user.timezone.as_deref()),
    };
    OAuth2Routes::record_step_up_under(
        context,
        approval,
        &review.parent,
        confirmed_at,
        caller.user_id,
        &caller.tenant_id,
    )
    .await
    .map_err(|e| Box::new(oauth_refused(&e)))
}

/// Store the write child the athlete approved, of `terms`, under the ask's
/// parent. Returns the child's id; `None` when the parent ended in between.
async fn store_write(
    context: &OAuth2Context,
    caller: &Caller,
    review: &Review,
    terms: &ResolvedAgentWrite,
    confirmed_at: Timestamp,
) -> Result<Option<String>, Box<Response>> {
    let now = Timestamp::now();
    let (approved, expires_at) = terms
        .approve(
            now,
            StepUpResult {
                satisfied_at: confirmed_at,
                acr: OWNER_VERIFIED_ACR.to_owned(),
            },
        )
        .map_err(refused)?;
    let text = ConsentText::new(&context.strings, &review.user.locale);
    let grant = write_grant_row(
        WriteGrantTerms {
            user_id: caller.user_id,
            tenant_id: &caller.tenant_id,
            client_id: &review.ask.client_id,
            consent_version: review.digest.clone(),
            consent_locale: text.lang(),
        },
        &approved,
        expires_at,
        now,
    )
    .map_err(refused)?;
    let stored = OAuth2Routes::store_write_child_under(context, grant, &review.parent.id)
        .await
        .map_err(|e| Box::new(oauth_refused(&e)))?;
    if stored.is_some() {
        // The app's next call reads the parent's standing: drop the cached
        // one so the child is in it.
        context
            .accounts
            .grant_standings()
            .forget(caller.user_id, &caller.tenant_id, &review.ask.client_id)
            .await;
    }
    Ok(stored)
}

/// `POST /api/me/step-ups/{id}/decline`: forget ask `id`.
async fn handle_decline<C: MiddlewareCtx>(
    State(state): State<AppApprovalState<C>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    decline(&state, &headers, &id)
        .await
        .unwrap_or_else(|refusal| *refusal)
}

async fn decline<C: MiddlewareCtx>(
    state: &AppApprovalState<C>,
    headers: &HeaderMap,
    id: &str,
) -> Result<Response, Box<Response>> {
    let caller = caller(state, headers).await?;
    let deleted = state
        .oauth2
        .pending_step_ups
        .delete_pending_step_up(id, &caller.user_id.to_string(), &caller.tenant_id)
        .await
        .map_err(refused)?;
    if !deleted {
        return Err(refused(AppError::not_found("step-up request")).into());
    }
    info!(user_id = %caller.user_id, ask_id = id, "A step-up ask was declined in the Dravr app");
    Ok(no_store(StatusCode::NO_CONTENT.into_response()))
}

/// Delete ask `id`, answered or moot. A failure is logged: the ask then
/// lapses on its own, and approving it again is refused as answered.
async fn delete_ask(context: &OAuth2Context, caller: &Caller, id: &str) {
    if let Err(e) = context
        .pending_step_ups
        .delete_pending_step_up(id, &caller.user_id.to_string(), &caller.tenant_id)
        .await
    {
        warn!(user_id = %caller.user_id, ask_id = id, error = %e, "A step-up ask was not deleted");
    }
}

/// Ask `id` of the caller as the review shows it, after the checks every
/// answer to it runs, in order: the account, the legal acceptance, the
/// ask, its parent, then the kind's own (see the module documentation).
async fn review(
    context: &OAuth2Context,
    caller: &Caller,
    id: &str,
) -> Result<Review, Box<Response>> {
    let user = account(context, caller.user_id).await?;
    let user_key = caller.user_id.to_string();
    let now = Timestamp::now();
    let ask = context
        .pending_step_ups
        .get_pending_step_up(id, &user_key, &caller.tenant_id, now)
        .await
        .map_err(refused)?
        .ok_or_else(|| Box::new(refused(AppError::not_found("step-up request"))))?;
    let parent = live_parent(context, caller, &ask, now).await?;
    let terms = match ask.kind {
        PendingStepUpKind::OneOffRead => read_terms(context, caller, &ask, &parent, now).await?,
        PendingStepUpKind::AgentWrite => write_terms(context, caller, &ask, &parent, now).await?,
    };
    let (shown, offered) = screen(context, &user, &ask, &terms).await?;
    let version = app_screen_version(ask.kind, &ask.client_id, &shown, &offered);
    let digest = match &terms {
        Terms::Read(details) => review_digest(&version, Some(details.as_ref())),
        Terms::Write(detail) => agent_write_review_digest(&version, detail),
    }
    .map_err(refused)?;
    Ok(Review {
        ask,
        parent,
        user,
        terms,
        shown,
        offered,
        version,
        digest,
    })
}

/// The parent grant ask `id` was refused under, while it still stands for
/// the same app and is not itself a write child; otherwise the ask is
/// deleted and `410` answered.
async fn live_parent(
    context: &OAuth2Context,
    caller: &Caller,
    ask: &PendingStepUp,
    now: Timestamp,
) -> Result<OAuthClientGrant, Box<Response>> {
    let parent = context
        .oauth2_server
        .get_client_grant(
            &ask.parent_grant_id,
            &caller.user_id.to_string(),
            &caller.tenant_id,
        )
        .await
        .map_err(refused)?
        .filter(|parent| {
            parent.is_live_at(now)
                && parent.client_id == ask.client_id
                && parent.scope != AGENT_WRITE_SCOPE
        });
    let Some(parent) = parent else {
        delete_ask(context, caller, &ask.id).await;
        return Err(gone(ASK_GONE).into());
    };
    Ok(parent)
}

/// The lines the review shows for `terms`, and the streams it offers.
async fn screen(
    context: &OAuth2Context,
    user: &User,
    ask: &PendingStepUp,
    terms: &Terms,
) -> Result<(AppReview, Vec<String>), Box<Response>> {
    let text = ConsentText::new(&context.strings, &user.locale);
    let client = context
        .oauth2_server
        .get_client(&ask.client_id)
        .await
        .map_err(refused)?;
    let redirect_uris = client.as_ref().map_or(&[][..], |c| &c.redirect_uris[..]);
    // A loopback app is told what that means whenever it could apply: any
    // redirect it registered returns to the athlete's own device.
    let redirect = redirect_uris
        .iter()
        .find(|uri| redirects_to_loopback(uri.as_str()))
        .or_else(|| redirect_uris.first())
        .map_or("", String::as_str);
    let trust = ClientTrust::of(&ask.client_id, redirect);
    let label = client_label(
        client.as_ref().and_then(|c| c.client_name.as_deref()),
        &ask.client_id,
    );
    let who = AppClient {
        label,
        trust: &trust,
    };
    let (shown, offered) = match terms {
        Terms::Read(details) => {
            let wording = StepUpWording::new(details, label, Form::Plain);
            let streams = stream_labels(details, &text, Form::Plain);
            let shown = app_review(&text, who, wording.lines(&text), Some(streams.as_slice()));
            let offered: Vec<String> = details
                .picked_streams()
                .into_iter()
                .map(|stream| stream.name().to_owned())
                .collect();
            (shown, offered)
        }
        Terms::Write(detail) => {
            let until = write_until(detail, &athlete_zone(user.timezone.as_deref()));
            let wording = WriteWording::new(detail, &until, label, Form::Plain);
            let shown = app_review(&text, who, wording.lines(&text), None);
            let offered: Vec<String> = detail
                .targets()
                .iter()
                .map(|target| target.stream.name().to_owned())
                .collect();
            (shown, offered)
        }
    };
    Ok((shown, offered))
}

/// The account a session names, when it may approve: active, its email
/// proven, no owed legal acceptance past its notice window.
async fn account(context: &OAuth2Context, user_id: Uuid) -> Result<User, Box<Response>> {
    let user = context
        .users
        .get_global(user_id)
        .await
        .map_err(refused)?
        .ok_or_else(|| {
            Box::new(refused(AppError::auth_invalid(
                "The session names no account",
            )))
        })?;
    match user.user_status {
        UserStatus::Active => {}
        UserStatus::Pending => {
            return Err(refused(AppError::account_pending(AWAITS_APPROVAL)).into())
        }
        UserStatus::Suspended => return Err(refused(AppError::account_suspended(SUSPENDED)).into()),
    }
    if context.accounts.awaits_email_proof(&user).await {
        return Err(refused(AppError::account_pending(AWAITS_EMAIL_PROOF)).into());
    }
    let legal = context
        .database
        .repositories()
        .legal_acceptances
        .legal_status(user_id)
        .await
        .map_err(refused)?;
    if legal.blocking {
        return Err(terms_blocking().into());
    }
    Ok(user)
}

/// The one-off question a read ask asks under `parent`: its streams, read
/// from the parent's source. A parent no ceiling governs, or a host whose
/// Host Profile T2 no longer stands, can never be approved: the ask is
/// deleted and `410` answered.
async fn read_terms(
    context: &OAuth2Context,
    caller: &Caller,
    ask: &PendingStepUp,
    parent: &OAuthClientGrant,
    now: Timestamp,
) -> Result<Terms, Box<Response>> {
    let document = parent
        .authorization_details
        .as_deref()
        .map(GrantDocument::from_document)
        .transpose()
        .map_err(refused)?;
    let Some(GrantDocument::DataAccess(parent_details)) = document else {
        delete_ask(context, caller, &ask.id).await;
        return Err(gone(ASK_GONE).into());
    };
    if !step_up_offered(&context.strings) {
        return Err(refused(AppError::resource_unavailable(NOT_WORDED)).into());
    }
    let basis = OAuth2Routes::step_up_host_basis(
        context,
        &ask.client_id,
        &caller.tenant_id,
        &caller.user_id.to_string(),
        &parent.id,
        now,
    )
    .await
    .map_err(refused)?;
    if basis.is_none() {
        warn!(
            client_id = %ask.client_id,
            "A step-up ask's host no longer declares Host Profile T2"
        );
        delete_ask(context, caller, &ask.id).await;
        return Err(gone(ASK_GONE).into());
    }
    let Some(streams) = ask_streams(ask) else {
        delete_ask(context, caller, &ask.id).await;
        return Err(gone(ASK_GONE).into());
    };
    OAuth2Routes::authorization_server(context)
        .one_off_request(&streams, parent_details.source_id())
        .map(|details| Terms::Read(Box::new(details)))
        .map_err(|e| Box::new(oauth_refused(&e)))
}

/// The agent-write terms a write ask asks under `parent`: the streams the
/// parent's live write child does not already cover, over that child's
/// terms. None left: the ask is answered, deleted, and `410` answered.
async fn write_terms(
    context: &OAuth2Context,
    caller: &Caller,
    ask: &PendingStepUp,
    parent: &OAuthClientGrant,
    now: Timestamp,
) -> Result<Terms, Box<Response>> {
    if !agent_write_offered(&context.strings) {
        return Err(refused(AppError::resource_unavailable(NOT_WORDED)).into());
    }
    let server = OAuth2Routes::authorization_server(context);
    let live = server
        .live_write_child_of(
            &caller.user_id.to_string(),
            &caller.tenant_id,
            &parent.id,
            now,
        )
        .await
        .map_err(refused)?;
    let Some(asked) = ask_streams(ask) else {
        delete_ask(context, caller, &ask.id).await;
        return Err(gone(ASK_GONE).into());
    };
    let missing: Vec<Stream> = asked
        .into_iter()
        .filter(|stream| {
            live.as_ref()
                .is_none_or(|live| live.target(*stream).is_none())
        })
        .collect();
    if missing.is_empty() {
        delete_ask(context, caller, &ask.id).await;
        return Err(gone(ASK_ANSWERED).into());
    }
    ResolvedAgentWrite::for_write_scope(&missing, live.as_ref())
        .map(Terms::Write)
        .map_err(|e| Box::new(oauth_refused(&e)))
}

/// The streams `ask` names; `None` when one is not a stream this server
/// knows, or it names none.
fn ask_streams(ask: &PendingStepUp) -> Option<Vec<Stream>> {
    let streams = ask
        .streams
        .iter()
        .map(|name| Stream::from_name(name.as_str()))
        .collect::<Option<Vec<_>>>()?;
    if streams.is_empty() {
        warn!(ask_id = %ask.id, "A step-up ask names no stream");
        return None;
    }
    Some(streams)
}
