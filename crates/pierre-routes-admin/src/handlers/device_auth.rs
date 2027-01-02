// ABOUTME: RFC 8628 Device Authorization Grant endpoints backing `pierre-cli auth login`
// ABOUTME: authorization + token are public (the CLI isn't authenticated yet); approve is super-admin-gated and mints the admin token
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Device Authorization Grant (RFC 8628) for the authenticated admin CLI.
//!
//! Flow:
//! 1. `POST /admin/device/authorization` (public) — the CLI gets a `device_code`
//!    + short `user_code` and starts polling. Who started it is recorded for
//!    the admin who decides.
//! 2. An admin opens `GET /admin/device` in a browser, types the `user_code`
//!    and approves with a passkey: that page is the authorization server's
//!    (`pierre_routes_identity::oauth2::DeviceApprovalRoutes`). Break glass,
//!    when no admin holds a usable passkey: `POST /admin/device/approve`, whose
//!    authority is a super-admin token, read by `admin_auth_middleware`. The
//!    token a device login minted is not one of them: it approves no other
//!    login.
//! 3. `POST /admin/device/token` (public) — once approved, the CLI's next poll
//!    mints a fresh super-admin token (the same [`create_token`] path
//!    `pierre-cli token generate --super-admin` uses) and the row is deleted
//!    (single-use). The unguessable `device_code` is the bearer secret, and
//!    the token lasts [`DEVICE_CLI_TOKEN_DAYS`].
//!
//! The two public endpoints are metered per client address. A CLI polling at
//! the interval it is given stays far inside the poll's allowance; one past it
//! is told to slow down, as RFC 8628 §3.5 spells it.
//!
//! [`create_token`]: pierre_database::repositories::AdminRepository::create_token

use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::Arc;

use axum::{
    extract::State,
    http::{
        header::{RETRY_AFTER, USER_AGENT},
        HeaderMap, StatusCode,
    },
    response::{IntoResponse, Response},
    Extension, Json,
};
use dravr_tronc::dates::Timestamp;
use rand::RngCore;
use secrecy::SecretString;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use uuid::Uuid;

use pierre_auth::oauth2_server::first_party::DEVICE_APPROVAL_PATH;
use pierre_auth::oauth2_server::DeviceLoginEndpoint;
use pierre_core::admin::models::{
    CreateAdminTokenRequest, ValidatedAdminToken, DEVICE_CLI_SERVICE_PREFIX, DEVICE_CLI_TOKEN_DAYS,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{DeviceAuthorization, User};
use pierre_middleware::PeerAddress;

use super::api_keys::json_response;
use super::strava_pool::deny_if_not_super_admin;
use super::types::AdminResponse;
use crate::context::AdminApiContext;

/// Lifetime of a pending device authorization before it expires.
const DEVICE_CODE_TTL_SECS: i64 = 600;
/// Minimum seconds the CLI should wait between token polls (RFC 8628 `interval`).
const DEVICE_POLL_INTERVAL_SECS: i64 = 5;
/// The RFC 8628 grant type the token endpoint requires.
const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

const STATUS_PENDING: &str = "pending";
const STATUS_APPROVED: &str = "approved";
const STATUS_DENIED: &str = "denied";

/// Unambiguous `user_code` alphabet — no vowels (avoids words) and no
/// look-alikes (0/O, 1/I), so the admin can read and type it reliably.
const USER_CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ23456789";

/// RFC 8628 §3.2 device-authorization response.
#[derive(Serialize)]
struct DeviceAuthorizationResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: i64,
    interval: i64,
}

/// RFC 8628 §3.5 successful token response (an admin bearer token).
#[derive(Serialize)]
struct DeviceTokenResponse {
    #[serde(serialize_with = "pierre_core::secret::serialize_exposed")]
    access_token: SecretString,
    token_type: String,
    /// Seconds until the token expires (RFC 6749 §5.1)
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
}

/// RFC 8628 §3.5 error response (`authorization_pending`, `access_denied`, …).
#[derive(Serialize)]
struct DeviceErrorResponse {
    error: String,
    error_description: String,
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 256-bit random `device_code`, hex-encoded — the bearer secret the CLI keeps.
fn generate_device_code() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    to_hex(&bytes)
}

/// Short human-typeable `user_code`, e.g. `WDJB-MJHT`, from [`USER_CODE_ALPHABET`].
fn generate_user_code() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(9);
    for (i, b) in bytes.iter().enumerate() {
        if i == 4 {
            out.push('-');
        }
        let idx = usize::from(*b) % USER_CODE_ALPHABET.len();
        out.push(USER_CODE_ALPHABET[idx] as char);
    }
    out
}

/// SHA-256 of the raw `device_code`, hex-encoded — only the hash is stored.
fn hash_device_code(device_code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(device_code.as_bytes());
    to_hex(&hasher.finalize())
}

/// Build an [`AdminResponse`] JSON body as a concrete [`Response`] (so approval
/// branches unify with the `Response` returned by [`deny_if_not_super_admin`]).
fn admin_json(response: AdminResponse, status: StatusCode) -> Response {
    json_response(response, status).into_response()
}

fn device_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        Json(DeviceErrorResponse {
            error: error.to_owned(),
            error_description: description.to_owned(),
        }),
    )
        .into_response()
}

/// The address a request came from, as the sign-in limiter reads it.
fn client_of(context: &AdminApiContext, peer: PeerAddress, headers: &HeaderMap) -> Option<IpAddr> {
    peer.0
        .map(|peer| context.sign_in_limiter.client_address(peer, headers))
}

/// The seconds `client` must wait before `endpoint` admits it again, or
/// `None` when this request is admitted. A request whose connection names no
/// peer has no window to count in.
async fn device_login_wait(
    context: &AdminApiContext,
    endpoint: DeviceLoginEndpoint,
    client: Option<IpAddr>,
) -> AppResult<Option<u32>> {
    let Some(client) = client else {
        return Ok(None);
    };
    let status = context
        .sign_in_limiter
        .check_device_login(endpoint, client)
        .await?;
    Ok(status
        .is_limited
        .then(|| status.retry_after_seconds.unwrap_or(1)))
}

/// Longest program name kept from a user agent.
const AGENT_NAME_MAX: usize = 32;

/// The program and system a `User-Agent` names, e.g. `pierre-cli on macOS`:
/// enough for an admin to recognise their own login, without the versions
/// that would make it a fingerprint.
///
/// The header is whatever the caller wrote, so the name keeps only the
/// characters of a product token, and the system is one of a fixed list.
fn coarse_user_agent(header: &str) -> Option<String> {
    let name: String = header
        .split(['/', ' '])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(AGENT_NAME_MAX)
        .collect();
    let lower = header.to_ascii_lowercase();
    // Android names Linux and iOS names Mac OS X, so each comes first.
    let system = [
        ("android", "Android"),
        ("iphone", "iOS"),
        ("ipad", "iOS"),
        ("windows", "Windows"),
        ("mac", "macOS"),
        ("darwin", "macOS"),
        ("linux", "Linux"),
    ]
    .into_iter()
    .find_map(|(mark, system)| lower.contains(mark).then_some(system));
    match (name.is_empty(), system) {
        (true, system) => system.map(str::to_owned),
        (false, Some(system)) => Some(format!("{name} on {system}")),
        (false, None) => Some(name),
    }
}

/// `POST /admin/device/authorization` — begin a device login (public).
///
/// Creates a pending authorization and returns the `device_code`, the short
/// `user_code` an admin approves, and the polling `interval`. The client's
/// address and a coarse reading of its user agent go with the login, for the
/// admin who decides. Past the address's allowance the answer is 429 with
/// `Retry-After`, and nothing is stored.
///
/// # Errors
/// Returns an error if the authorization cannot be persisted.
pub async fn handle_device_authorization(
    State(context): State<Arc<AdminApiContext>>,
    peer: PeerAddress,
    headers: HeaderMap,
) -> AppResult<Response> {
    let client = client_of(&context, peer, &headers);
    if let Some(wait) =
        device_login_wait(&context, DeviceLoginEndpoint::Authorization, client).await?
    {
        warn!(
            retry_after = wait,
            "Device login not started: too many from one address"
        );
        let refused = device_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_requests",
            "Too many logins were started from this address; try again in a minute",
        );
        return Ok(([(RETRY_AFTER, wait.to_string())], refused).into_response());
    }

    let device_code = generate_device_code();
    let user_code = generate_user_code();
    let now = Timestamp::now().epoch_seconds();

    let record = DeviceAuthorization {
        device_code_hash: hash_device_code(&device_code),
        user_code: user_code.clone(),
        status: STATUS_PENDING.to_owned(),
        approved_by: None,
        created_at: now,
        expires_at: now + DEVICE_CODE_TTL_SECS,
        client_address: client.map(|client| client.to_string()),
        client_agent: headers
            .get(USER_AGENT)
            .and_then(|agent| agent.to_str().ok())
            .and_then(coarse_user_agent),
    };
    context
        .repos
        .oauth2_server
        .create_device_authorization(&record)
        .await?;

    // RFC 8628 §3.3.1's `verification_uri_complete` is left out on purpose:
    // the admin types the code, so a link cannot carry it.
    let verification_uri = format!(
        "{}{DEVICE_APPROVAL_PATH}",
        context.base_url.trim_end_matches('/')
    );

    info!("Device authorization started");

    Ok((
        StatusCode::OK,
        Json(DeviceAuthorizationResponse {
            device_code,
            user_code,
            verification_uri,
            expires_in: DEVICE_CODE_TTL_SECS,
            interval: DEVICE_POLL_INTERVAL_SECS,
        }),
    )
        .into_response())
}

/// `POST /admin/device/token` — poll for the minted admin token (public).
///
/// Body: `{ grant_type, device_code }`. Returns `authorization_pending` until a
/// super-admin approves, then a fresh super-admin token (single-use: the
/// row is deleted so a duplicate poll can never mint twice). Past the
/// address's allowance the answer is `slow_down`, and the code is not read.
///
/// # Errors
/// Returns an error only on a repository or token-minting failure; RFC 8628
/// protocol conditions are returned as `400` bodies, not `Err`.
pub async fn handle_device_token(
    State(context): State<Arc<AdminApiContext>>,
    peer: PeerAddress,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> AppResult<Response> {
    let client = client_of(&context, peer, &headers);
    if device_login_wait(&context, DeviceLoginEndpoint::TokenPoll, client)
        .await?
        .is_some()
    {
        return Ok(device_error(
            StatusCode::BAD_REQUEST,
            "slow_down",
            "Polling too often; wait longer between polls",
        ));
    }

    let grant_type = request.get("grant_type").and_then(Value::as_str);
    if grant_type != Some(DEVICE_GRANT_TYPE) {
        return Ok(device_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "grant_type must be urn:ietf:params:oauth:grant-type:device_code",
        ));
    }
    let device_code = request
        .get("device_code")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::invalid_input("device_code is required"))?;

    let hash = hash_device_code(device_code);
    let now = Timestamp::now().epoch_seconds();

    let Some(record) = context
        .repos
        .oauth2_server
        .get_device_authorization_by_code_hash(&hash)
        .await?
    else {
        return Ok(device_error(
            StatusCode::BAD_REQUEST,
            "expired_token",
            "Unknown or already-consumed device_code",
        ));
    };

    if record.expires_at <= now {
        context
            .repos
            .oauth2_server
            .delete_device_authorization(&hash)
            .await?;
        return Ok(device_error(
            StatusCode::BAD_REQUEST,
            "expired_token",
            "The device_code has expired; start a new login",
        ));
    }

    match record.status.as_str() {
        STATUS_PENDING => Ok(device_error(
            StatusCode::BAD_REQUEST,
            "authorization_pending",
            "Waiting for an admin to approve this login",
        )),
        STATUS_DENIED => {
            context
                .repos
                .oauth2_server
                .delete_device_authorization(&hash)
                .await?;
            Ok(device_error(
                StatusCode::BAD_REQUEST,
                "access_denied",
                "The login request was denied",
            ))
        }
        STATUS_APPROVED => mint_approved_token(&context, &hash, record.approved_by).await,
        other => Err(AppError::internal(format!(
            "device authorization in unexpected state: {other}"
        ))),
    }
}

/// Single-use consume: delete the approved row, and only mint if we won the
/// delete (so concurrent polls can never mint two tokens), then mint a fresh
/// super-admin token that acts as the approver.
///
/// `approved_by` is the approving admin's user id, recorded by the
/// approval; the minted token stores it as its `operator_user_id`, the one
/// identity the config routes and the pre-approval audit read. An approval
/// made through a service token names no person, so its token has no admin.
async fn mint_approved_token(
    context: &Arc<AdminApiContext>,
    hash: &str,
    approved_by: Option<String>,
) -> AppResult<Response> {
    let won = context
        .repos
        .oauth2_server
        .delete_device_authorization(hash)
        .await?;
    if !won {
        return Ok(device_error(
            StatusCode::BAD_REQUEST,
            "expired_token",
            "Unknown or already-consumed device_code",
        ));
    }

    let admin = approved_by
        .as_deref()
        .and_then(|id| Uuid::parse_str(id).ok());
    let mut request = admin.map_or_else(
        || CreateAdminTokenRequest::super_admin(format!("{DEVICE_CLI_SERVICE_PREFIX}service")),
        |admin| {
            CreateAdminTokenRequest::super_admin(format!("{DEVICE_CLI_SERVICE_PREFIX}{admin}"))
                .operated_by(admin)
        },
    );
    request.expires_in_days = Some(DEVICE_CLI_TOKEN_DAYS);
    // The approver's address goes back to the CLI that asked ("approved by"),
    // never into a log. An approval outlives neither its admin's standing nor
    // the account: the token would act as someone who is no longer an admin.
    let subject = match admin {
        Some(admin) => {
            // SECURITY: Global lookup — the approver is an admin, not a tenant member
            let approver = context
                .repos
                .users
                .get_global(admin)
                .await?
                .filter(User::is_active_admin);
            let Some(approver) = approver else {
                warn!(
                    admin_user_id = %admin,
                    "Device login not minted: its approver is no longer an active admin"
                );
                return Ok(device_error(
                    StatusCode::BAD_REQUEST,
                    "access_denied",
                    "The admin who approved this login is no longer an active admin; start a new login",
                ));
            };
            Some(approver.email)
        }
        None => None,
    };
    let minted = context
        .repos
        .admin
        .create_token(
            &request,
            &context.admin_jwt_secret,
            context.jwks_manager.as_ref(),
        )
        .await?;

    info!(
        admin_user_id = ?admin,
        token_id = %minted.token_id,
        "Device login approved; minted super-admin token"
    );

    Ok((
        StatusCode::OK,
        Json(DeviceTokenResponse {
            access_token: minted.jwt_token,
            token_type: "Bearer".to_owned(),
            expires_in: minted
                .expires_at
                .map(|at| at.epoch_seconds() - Timestamp::now().epoch_seconds()),
            subject,
        }),
    )
        .into_response())
}

/// Log a refused approval. `abuse_signal` is what the alert policy counts;
/// the line names no address, account or code.
fn log_refused_approval(reason: &'static str) {
    warn!(
        abuse_signal = "admin_device_refused",
        reason, "Admin device approval refused"
    );
}

/// Refuse a caller that may not decide a login: one below super-admin, and,
/// unless it is `denying`, one holding the token of a device login. One
/// approved login must not open the next, so an approval takes a passkey or a
/// super-admin token minted outside the device grant.
fn refuse_caller(admin_token: &ValidatedAdminToken, denying: bool) -> Option<Response> {
    if let Some(denied) = deny_if_not_super_admin(admin_token) {
        log_refused_approval("not a super-admin token");
        return Some(denied);
    }
    if denying || !admin_token.is_device_login() {
        return None;
    }
    log_refused_approval("a device login's token");
    Some(admin_json(
        AdminResponse {
            success: false,
            message: "Permission denied: a device login cannot approve another one. Approve it \
                      in the browser with a passkey, or with a super-admin token minted by \
                      `pierre-cli token generate --super-admin` on the server's database"
                .to_owned(),
            data: None,
        },
        StatusCode::FORBIDDEN,
    ))
}

/// `POST /admin/device/approve` — approve or deny a device login (super-admin).
///
/// Body: `{ user_code, action? }` where `action` is `approve` (default) or
/// `deny`. Gated on a super-admin token; the admin that token acts as
/// is recorded, so the minted token acts as the same person. A service token
/// names no one, and the token its approval mints has no admin. The token of
/// a device login may deny, and is refused an approval whatever the code is.
///
/// An expired login answers 410 only until the next login starts: starting
/// one deletes the expired rows, and the code then answers 404, as a code
/// that was never issued does. The 404 says "unknown or expired" for that
/// reason.
///
/// # Errors
/// Returns an error if the lookup or status update fails.
pub async fn handle_device_approve(
    State(context): State<Arc<AdminApiContext>>,
    Extension(admin_token): Extension<ValidatedAdminToken>,
    Json(request): Json<Value>,
) -> AppResult<Response> {
    let denying = request
        .get("action")
        .and_then(Value::as_str)
        .is_some_and(|action| action.eq_ignore_ascii_case("deny"));
    if let Some(refused) = refuse_caller(&admin_token, denying) {
        return Ok(refused);
    }

    let user_code = request
        .get("user_code")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::invalid_input("user_code is required"))?;

    let Some(record) = context
        .repos
        .oauth2_server
        .get_device_authorization_by_user_code(user_code)
        .await?
    else {
        log_refused_approval("no such login");
        return Ok(admin_json(
            AdminResponse {
                success: false,
                message: format!(
                    "Unknown or expired user_code: {user_code}. Start a new login for a new code."
                ),
                data: None,
            },
            StatusCode::NOT_FOUND,
        ));
    };

    if record.expires_at <= Timestamp::now().epoch_seconds() {
        log_refused_approval("code expired");
        return Ok(admin_json(
            AdminResponse {
                success: false,
                message: "This device code has expired; ask the admin to start a new login"
                    .to_owned(),
                data: None,
            },
            StatusCode::GONE,
        ));
    }
    if record.status != STATUS_PENDING {
        log_refused_approval("already decided");
        return Ok(admin_json(
            AdminResponse {
                success: false,
                message: format!("Device login is already {}", record.status),
                data: None,
            },
            StatusCode::CONFLICT,
        ));
    }

    if denying {
        context
            .repos
            .oauth2_server
            .deny_device_authorization(user_code)
            .await?;
        info!(token_id = %admin_token.token_id, "Device login denied");
        return Ok(admin_json(
            AdminResponse {
                success: true,
                message: format!("Device login {user_code} denied"),
                data: None,
            },
            StatusCode::OK,
        ));
    }

    let approver = admin_token
        .operator_user_id
        .map_or_default(|id| id.to_string());
    context
        .repos
        .oauth2_server
        .approve_device_authorization(user_code, &approver)
        .await?;
    info!(token_id = %admin_token.token_id, "Device login approved");

    Ok(admin_json(
        AdminResponse {
            success: true,
            message: format!("Device login {user_code} approved"),
            data: None,
        },
        StatusCode::OK,
    ))
}

#[cfg(test)]
mod tests {
    use super::coarse_user_agent;

    /// The admin sees which program on which system asked, never a version,
    /// and never a character the caller could mark a page up with.
    #[test]
    fn a_user_agent_is_read_as_a_program_and_a_system() {
        for (header, read) in [
            ("pierre-cli/0.3.0 (macos)", Some("pierre-cli on macOS")),
            ("pierre-cli/0.3.0", Some("pierre-cli")),
            (
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36",
                Some("Mozilla on Linux"),
            ),
            (
                "Mozilla/5.0 (Linux; Android 16) Mobile",
                Some("Mozilla on Android"),
            ),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 20_0 like Mac OS X)",
                Some("Mozilla on iOS"),
            ),
            ("<script>alert(1)</script>", Some("scriptalert1")),
            ("", None),
            ("()", None),
        ] {
            assert_eq!(coarse_user_agent(header).as_deref(), read, "{header:?}");
        }
        let long = "a".repeat(500);
        assert_eq!(
            coarse_user_agent(&long).map(|read| read.len()),
            Some(32),
            "the name is cut short"
        );
    }
}
