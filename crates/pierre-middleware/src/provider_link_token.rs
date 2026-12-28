// ABOUTME: Short-lived signed link-tokens for channel-initiated provider connection flows
// ABOUTME: Scoped JWT (HS256) that lets a channel bot hand a user a hosted-login URL
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Short-lived provider link-tokens for channel-initiated hosted login.
//!
//! A link-token is a JWT that authorizes a user's browser to call a specific
//! provider's hosted-login endpoints (e.g. a session sign-in) without an
//! existing Pierre session cookie.
//!
//! ## Flow
//!
//! 1. The platform decides a user must (re)connect a provider — the chat
//!    pipeline's auth recovery, the backfill notifier, or the messaging
//!    connect command — for a `user_id` + `tenant_id` it already resolved.
//! 2. Pierre mints, in-process, an HS256-signed JWT (claims: sub=user_id, tid=tenant_id, tgt=target,
//!    scope=`provider:{provider}:login`, exp=now+TTL, jti=nonce).
//! 3. The hosted-login URL (with `?token=...`) is posted to the user in their channel.
//! 4. User's browser opens the URL. Server validates the token, burns its `jti`,
//!    and embeds a *sign-in session* token ([`mint_signin_session_token`]) in the page.
//! 5. The page's JS calls `/api/providers/{provider}/*` with `Authorization: Bearer <session>`.
//! 6. The session sign-in's login, 2FA, OTP and cancel handlers accept the session
//!    token (via [`verify_signin_session_token`]) as an alternative to normal
//!    cookie/JWT auth and extract user_id + tenant_id from the claims. No route
//!    accepts the burned link-token itself.
//!
//! ## Security
//!
//! - **Scope-clamped**: the `scope` claim restricts the token to a single provider's
//!   login endpoints; any other endpoint must reject it. A provider-specific
//!   token logs in only to the platform its `tgt` names.
//! - **Bounded lifetime, tiered by scope**: provider-specific tokens get a
//!   24-hour TTL (`PROVIDER_LINK_TOKEN_TTL_MINUTES`) so a reconnect nudge the
//!   user reads hours later still resolves. Generic connect tokens get a
//!   1-hour TTL (`CONNECT_LINK_TOKEN_TTL_MINUTES`). Both are nonce-burned on
//!   their first open.
//! - **Signed with `admin_jwt_secret`**: the same server-wide HMAC secret used for
//!   admin-token hashing, so no new secret material is introduced.
//! - **One-time page load**: each token's `jti` is burned on the first
//!   `GET` of the hosted sign-in page ([`HOSTED_SIGNIN_PATH`]) (see [`NonceStore`]);
//!   subsequent page loads receive an error. The burned link-token signs in to
//!   nothing: the page's sign-in calls carry the session token that load minted,
//!   which never appears in a URL and lives the sign-in flow's window
//!   ([`SIGNIN_SESSION_TOKEN_TTL_MINUTES`]), never longer than the link (carnet#1874).
//!   The connect picker burns its connect token the same way, on the first
//!   open of the picker or of a chat-sent OAuth start, and keeps working
//!   across refreshes and OAuth round trips on the *connect session* that
//!   open minted ([`mint_connect_session_token`]), which no URL carries
//!   (carnet#1881).
//! - **Minted in-process only**: no HTTP route mints a provider or connect
//!   token, so there is no caller to rate-limit; every mint follows a platform
//!   decision about the user. The exchanges only narrow a token the platform
//!   minted: the hosted pages trade a burned link for a session, and the
//!   hosted import page narrows a connect session into an *import* token
//!   ([`mint_import_link_token`]) that reaches only the hosted import
//!   endpoints of one source and never outlives the connect token.
//! - **Replica-safe**: [`NonceStore`] is backed by
//!   the server's [`Cache`] layer (in-memory or Redis), so state is shared across
//!   Cloud Run replicas when Redis is configured.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use dravr_tronc::dates::{Elapsed, Timestamp};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use pierre_cache::{CacheKey, CacheProvider, CacheResource};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::models::TenantId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use pierre_core::errors::{AppError, AppResult};

mod chat_link;
mod connect_session;
mod legal_accept;

pub use chat_link::{mint_chat_link_confirm_token, verify_chat_link_confirm_token};
pub use connect_session::{mint_connect_session_token, verify_connect_session_token};
pub use legal_accept::{
    mint_legal_accept_link_token, verify_legal_accept_link_token, LEGAL_ACCEPT_PATH,
    LEGAL_REFUSAL_LINK_LIFETIME,
};

/// Default TTL for provider-specific link-tokens (24 hours).
///
/// These tokens back the channel reconnect nudges a user reads whenever they
/// next open their chat app — often hours after the nudge was sent — so the
/// validity window must outlast a single sitting. The earlier 20-minute value
/// (sized to the session sign-in's hosted-login completion timeout) expired stale clicks
/// and served the "Link error" page instead of the reconnect form. The
/// hosted-login page burns the token's nonce on first load and the token is
/// scoped to one (user, tenant, provider) in the user's own DM, so the longer
/// window does not widen the blast radius for this scope.
/// `MAX_LINK_TOKEN_LIFETIME_SECS` (the nonce-store TTL) derives from this so the
/// single-use guard stays armed for the token's whole life.
pub const PROVIDER_LINK_TOKEN_TTL_MINUTES: i64 = 24 * 60;

/// TTL for *generic connect* link-tokens (1 hour) — deliberately much shorter
/// than [`PROVIDER_LINK_TOKEN_TTL_MINUTES`].
///
/// The connect scope is a superset: the picker it opens reaches every
/// provider's connect. A 24-hour superset credential sitting in chat
/// transcripts is too wide a window, even burned on its first open (the
/// picker exchanges it for a session, [`mint_connect_session_token`]); one
/// hour still covers the in-chat flow (the connect Card is a direct reply to
/// an active conversation, unlike the reauth nudge that must survive being
/// read the next morning). An expired link degrades gracefully: the user asks
/// again and gets a fresh Card.
pub const CONNECT_LINK_TOKEN_TTL_MINUTES: i64 = 60;

/// JWT issuer claim for provider link-tokens
const PROVIDER_LINK_TOKEN_ISSUER: &str = "pierre-provider-link";

/// JWT audience claim for provider link-tokens
const PROVIDER_LINK_TOKEN_AUDIENCE: &str = "pierre-hosted-login";

/// Scope prefix for provider link-token scope claims (e.g. `provider:sciotte:login`)
const PROVIDER_LINK_TOKEN_SCOPE_PREFIX: &str = "provider:";

/// Path of the hosted credential sign-in page a provider link-token opens
/// (`?token=...`): the athlete's own username and password, through Dravr.
///
/// The path names no backend, because the athlete reads it in the browser's
/// address bar and, when a short link cannot be stored, in the chat message
/// itself. Every link this platform mints uses it; the earlier
/// `/providers/sciotte/*` paths stay routed to the same pages so links
/// already sent keep opening.
pub const HOSTED_SIGNIN_PATH: &str = "/providers/signin";

/// Path prefix of the link-token-authed OAuth start.
///
/// `<prefix>/{provider}?token=...`: a connect-scoped token opens the
/// provider's own authorization, with no session cookie, and the browser
/// returns to the hosted connect picker.
pub const CONNECT_OAUTH_INIT_PATH: &str = "/api/providers/connect/oauth-init";

/// Sentinel provider name for a *generic connect* link-token.
///
/// A token minted with this provider carries the scope `provider:connect:login`
/// and authorizes the whole hosted connect picker — both the credential
/// (session sign-in) endpoints and the OAuth-init endpoint — rather than a single
/// provider's login. The concrete provider is chosen by the user on the hosted
/// page. [`verify_link_token`] accepts a connect-scoped token wherever a
/// provider-specific token is accepted (the connect scope is a superset), while
/// a provider-specific token is NOT accepted at the connect/OAuth endpoints.
pub const CONNECT_PROVIDER: &str = "connect";

/// Claims carried in a provider link-token JWT
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderLinkTokenClaims {
    /// Subject — the `user_id` the token authorizes actions for
    pub sub: String,
    /// Active `tenant_id` for the session
    pub tid: String,
    /// Target platform (e.g. "strava", "garmin")
    pub tgt: String,
    /// Originating channel (e.g. "slack", "discord") — for audit + phishing defense
    pub channel: String,
    /// Optional channel thread/DM id — for the bot to post a confirmation back
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_thread: Option<String>,
    /// Scope clamp — only handlers matching this scope accept the token
    pub scope: String,
    /// Unique token id (nonce)
    pub jti: String,
    /// Issuer
    pub iss: String,
    /// Audience
    pub aud: String,
    /// Issued-at (unix seconds)
    pub iat: i64,
    /// Expiry (unix seconds)
    pub exp: i64,
}

/// Arguments for minting a provider link-token
#[derive(Debug)]
pub struct MintProviderLinkTokenArgs<'a> {
    /// Target user
    pub user_id: Uuid,
    /// Active tenant for the session
    pub tenant_id: Uuid,
    /// Provider name (e.g. "sciotte")
    pub provider: &'a str,
    /// Target platform ("strava", "garmin" or "trainingpeaks")
    pub target: &'a str,
    /// Originating channel slug ("slack", "discord", "telegram", ...)
    pub channel: &'a str,
    /// Optional channel thread/DM id for follow-up confirmation
    pub channel_thread: Option<&'a str>,
}

/// The HS256 signing key for a link-token, refused when the admin secret is empty
fn encoding_key(admin_jwt_secret: &str) -> AppResult<EncodingKey> {
    EncodingKey::from_secret(admin_jwt_secret.as_bytes())
        .map_err(|e| AppError::internal(format!("Invalid link-token signing secret: {e}")))
}

/// The HS256 verification key for a link-token, refused when the admin secret is empty
fn decoding_key(admin_jwt_secret: &str) -> AppResult<DecodingKey> {
    DecodingKey::from_secret(admin_jwt_secret.as_bytes())
        .map_err(|e| AppError::internal(format!("Invalid link-token verification secret: {e}")))
}

/// Build the scope claim string for a given provider
#[must_use]
pub fn provider_scope(provider: &str) -> String {
    format!("{PROVIDER_LINK_TOKEN_SCOPE_PREFIX}{provider}:login")
}

/// Mint a new HS256 provider link-token signed with the server's admin JWT secret
///
/// # Errors
///
/// Returns an error if JWT encoding fails (invalid claims or HMAC key).
pub fn mint_link_token(
    args: &MintProviderLinkTokenArgs<'_>,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    mint_link_token_with_ttl(args, admin_jwt_secret, PROVIDER_LINK_TOKEN_TTL_MINUTES)
}

/// Mint the hosted sign-in URL that reconnects or connects `target` for one
/// athlete: [`HOSTED_SIGNIN_PATH`] under `base_url`, carrying a one-time
/// link-token ([`mint_link_token`]) minted for `channel`.
///
/// `target` is the name the athlete knows the provider by (`strava`,
/// `garmin`, `trainingpeaks`, `coros`). The one builder every reconnect
/// surface mints through: the chat reply, the linked-chat notice and the
/// OAuth start a dead grant is turned back from (carnet#1494).
///
/// # Errors
///
/// Returns an error if the link-token cannot be encoded.
pub fn mint_hosted_signin_url(
    base_url: &str,
    user_id: Uuid,
    tenant_id: Uuid,
    target: &str,
    channel: &str,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    let token = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id,
            provider: oauth_providers::SCIOTTE,
            target,
            channel,
            channel_thread: None,
        },
        admin_jwt_secret,
    )?;
    Ok(format!(
        "{}{HOSTED_SIGNIN_PATH}?token={}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(&token)
    ))
}

/// Mint a link-token with an explicit TTL — the scope-appropriate TTL is chosen
/// by the public mint fns ([`mint_link_token`] = 24h nonce-burned reauth,
/// [`mint_connect_link_token`] = 1h reusable connect).
fn mint_link_token_with_ttl(
    args: &MintProviderLinkTokenArgs<'_>,
    admin_jwt_secret: &str,
    ttl_minutes: i64,
) -> AppResult<String> {
    let now = Timestamp::now();
    let expiry = now + Elapsed::minutes(ttl_minutes);

    let claims = ProviderLinkTokenClaims {
        sub: args.user_id.to_string(),
        tid: args.tenant_id.to_string(),
        tgt: args.target.to_owned(),
        channel: args.channel.to_owned(),
        channel_thread: args.channel_thread.map(ToOwned::to_owned),
        scope: provider_scope(args.provider),
        jti: Uuid::new_v4().to_string(),
        iss: PROVIDER_LINK_TOKEN_ISSUER.to_owned(),
        aud: PROVIDER_LINK_TOKEN_AUDIENCE.to_owned(),
        iat: now.epoch_seconds(),
        exp: expiry.epoch_seconds(),
    };

    let header = Header::new(Algorithm::HS256);
    let key = encoding_key(admin_jwt_secret)?;
    encode(&header, &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode provider link-token: {e}")))
}

/// Mint a *generic connect* link-token for the hosted connect picker.
///
/// Unlike [`mint_link_token`], this is called **in-process** by the platform's
/// own messaging pipeline (which already resolved `user_id` + `tenant_id` for
/// the turn) — there is no admin-authed HTTP round-trip. The resulting token
/// carries the [`CONNECT_PROVIDER`] scope, so the hosted page can route the user
/// to either the credential (session sign-in) flow or the OAuth flow for whichever
/// provider they pick.
///
/// `tgt` is set to [`CONNECT_PROVIDER`] (the concrete platform is decided on the
/// page); `channel` + `channel_thread` are carried through so the
/// connection-complete push can land in the originating conversation.
///
/// # Errors
///
/// Returns an error if JWT encoding fails.
pub fn mint_connect_link_token(
    user_id: Uuid,
    tenant_id: Uuid,
    channel: &str,
    channel_thread: Option<&str>,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    mint_link_token_with_ttl(
        &MintProviderLinkTokenArgs {
            user_id,
            tenant_id,
            provider: CONNECT_PROVIDER,
            target: CONNECT_PROVIDER,
            channel,
            channel_thread,
        },
        admin_jwt_secret,
        CONNECT_LINK_TOKEN_TTL_MINUTES,
    )
}

/// A link that starts `provider`'s own OAuth authorization, and its expiry.
///
/// Minted for `user_id` in `tenant_id` on `channel`; the instant returned is
/// when its token expires.
///
/// The token is the connect-scoped one ([`mint_connect_link_token`], valid
/// [`CONNECT_LINK_TOKEN_TTL_MINUTES`]); the path is
/// [`CONNECT_OAUTH_INIT_PATH`]. The authorization URL itself is minted when
/// the link is opened, so its short-lived state row is never what expires
/// first: a notice that carries this link stays usable for the token's life.
///
/// # Errors
///
/// Returns an error if the link-token cannot be encoded.
pub fn mint_connect_oauth_init_url(
    base_url: &str,
    user_id: Uuid,
    tenant_id: Uuid,
    provider: &str,
    channel: &str,
    admin_jwt_secret: &str,
) -> AppResult<(String, Timestamp)> {
    let expires_at = Timestamp::now() + Elapsed::minutes(CONNECT_LINK_TOKEN_TTL_MINUTES);
    let token = mint_connect_link_token(user_id, tenant_id, channel, None, admin_jwt_secret)?;
    Ok((
        format!(
            "{}{CONNECT_OAUTH_INIT_PATH}/{}?token={}",
            base_url.trim_end_matches('/'),
            urlencoding::encode(provider),
            urlencoding::encode(&token)
        ),
        expires_at,
    ))
}

/// Verify an HS256 provider link-token and check scope matches the expected provider.
///
/// A token carrying the generic [`CONNECT_PROVIDER`] scope (`provider:connect:login`)
/// is accepted for **any** `expected_provider` — the connect scope is a superset
/// granted by the hosted connect picker. Conversely, asking for
/// `expected_provider == CONNECT_PROVIDER` accepts ONLY a connect-scoped token,
/// so a narrow per-provider token (e.g. the Canot-minted `provider:sciotte:login`)
/// can never reach the connect/OAuth-init endpoints.
///
/// # Errors
///
/// Returns [`AppError::auth_invalid`] if the token is malformed, expired, signature-invalid,
/// or scoped to a different provider.
pub fn verify_link_token(
    token: &str,
    admin_jwt_secret: &str,
    expected_provider: &str,
) -> AppResult<ProviderLinkTokenClaims> {
    let key = decoding_key(admin_jwt_secret)?;

    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[PROVIDER_LINK_TOKEN_AUDIENCE]);

    let data = decode::<ProviderLinkTokenClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid provider link-token: {e}")))?;

    let expected_scope = provider_scope(expected_provider);
    let connect_scope = provider_scope(CONNECT_PROVIDER);
    if data.claims.scope != expected_scope && data.claims.scope != connect_scope {
        return Err(AppError::auth_invalid(format!(
            "Link-token scope '{}' does not match expected '{expected_scope}'",
            data.claims.scope
        )));
    }

    Ok(data.claims)
}

/// Ceiling on a *sign-in session* token's lifetime (30 minutes).
///
/// It is the life of the provider sign-in flow the hosted page drives, which
/// no step of the sign-in outlives (`REMOTE_FLOW_TTL_SECS` in `pierre-routes-auth`).
pub const SIGNIN_SESSION_TOKEN_TTL_MINUTES: i64 = 30;

/// Audience of a sign-in session token.
///
/// It differs from the hosted-login audience, so [`verify_link_token`] refuses
/// a session token (it never opens the hosted page) and
/// [`verify_signin_session_token`] refuses a link-token.
const SIGNIN_SESSION_TOKEN_AUDIENCE: &str = "pierre-hosted-signin-session";

/// Exchange a burned provider link-token for the hosted page's sign-in session.
///
/// The link-token travels in a URL — a chat message, a browser history, a
/// forwarded link — so once the page has burned it, it signs in to nothing.
/// The session token is minted only here, at the page load that burned the
/// link, and reaches the page in its body, never in a URL. It keeps the
/// link-token's user, tenant, target, channel and scope, takes a fresh `jti`,
/// and expires after [`SIGNIN_SESSION_TOKEN_TTL_MINUTES`], or with the
/// link-token if that comes first, so the exchange never extends a link's
/// life (carnet#1874).
///
/// # Errors
///
/// [`AppError::auth_invalid`] when `link` is a connect token's claims: the
/// connect picker exchanges its own for a connect session
/// ([`mint_connect_session_token`]); an internal error when JWT encoding
/// fails.
pub fn mint_signin_session_token(
    link: &ProviderLinkTokenClaims,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    if link.scope == provider_scope(CONNECT_PROVIDER) {
        return Err(AppError::auth_invalid(
            "A connect link-token is not exchanged for a sign-in session",
        ));
    }
    let now = Timestamp::now();
    let expiry = (now + Elapsed::minutes(SIGNIN_SESSION_TOKEN_TTL_MINUTES))
        .epoch_seconds()
        .min(link.exp);
    let claims = ProviderLinkTokenClaims {
        jti: Uuid::new_v4().to_string(),
        aud: SIGNIN_SESSION_TOKEN_AUDIENCE.to_owned(),
        iat: now.epoch_seconds(),
        exp: expiry,
        ..link.clone()
    };
    let key = encoding_key(admin_jwt_secret)?;
    encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode sign-in session token: {e}")))
}

/// Verify a sign-in session token for `expected_provider`.
///
/// Only a token [`mint_signin_session_token`] minted for that provider's
/// scope passes: a link-token of any scope, an import or a takeover token is
/// refused by its audience, before its scope is read.
///
/// # Errors
///
/// [`AppError::auth_invalid`] if the token is malformed, expired,
/// signature-invalid, or not a session token for `expected_provider`.
pub fn verify_signin_session_token(
    token: &str,
    admin_jwt_secret: &str,
    expected_provider: &str,
) -> AppResult<ProviderLinkTokenClaims> {
    let key = decoding_key(admin_jwt_secret)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[SIGNIN_SESSION_TOKEN_AUDIENCE]);
    let data = decode::<ProviderLinkTokenClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid sign-in session token: {e}")))?;
    let expected_scope = provider_scope(expected_provider);
    if data.claims.scope != expected_scope {
        return Err(AppError::auth_invalid(format!(
            "Sign-in session token scope '{}' does not match '{expected_scope}'",
            data.claims.scope
        )));
    }
    Ok(data.claims)
}

/// Ceiling on an *import* link-token's lifetime (1 hour).
///
/// An import token is minted from a connect token
/// ([`mint_import_link_token`]) and never outlives it: its expiry is the
/// earlier of this ceiling and the connect token's own.
pub const IMPORT_LINK_TOKEN_TTL_MINUTES: i64 = 60;

/// Audience of an import link-token. It differs from the hosted-login
/// audience, so [`verify_link_token`] refuses an import token before it reads
/// the scope, and [`verify_import_link_token`] refuses every other token.
const IMPORT_LINK_TOKEN_AUDIENCE: &str = "pierre-hosted-import";

/// Scope prefix of an import link-token (`import:strava_archive`).
const IMPORT_LINK_TOKEN_SCOPE_PREFIX: &str = "import:";

/// The scope claim of an import link-token for `source`.
#[must_use]
pub fn import_scope(source: &str) -> String {
    format!("{IMPORT_LINK_TOKEN_SCOPE_PREFIX}{source}")
}

/// Mint an *import* link-token for the hosted import page, from the verified
/// claims of the connect session that opened it (a connect token's claims,
/// carried over by [`mint_connect_session_token`]).
///
/// The import token is narrower than the connect token in every way:
///
/// - **single purpose**: its scope `import:{source}` and its own audience
///   reach only the hosted import endpoints for that one source — starting,
///   following and cancelling an import — and no provider login, OAuth start,
///   import report or history delete;
/// - **single user**: it names the connect token's user and tenant, and the
///   endpoints act in that scope only;
/// - **short-lived**: it expires after [`IMPORT_LINK_TOKEN_TTL_MINUTES`], or
///   with the connect token if that comes first, so an exchange never extends
///   a link's life.
///
/// The hosted import page mints it when a valid connect session opens the
/// page: an HTTP path that mints a link-token only by narrowing one the
/// platform already minted.
///
/// # Errors
///
/// [`AppError::auth_invalid`] when `connect` is not a connect token's claims;
/// an internal error when JWT encoding fails.
pub fn mint_import_link_token(
    connect: &ProviderLinkTokenClaims,
    source: &str,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    if connect.scope != provider_scope(CONNECT_PROVIDER) {
        return Err(AppError::auth_invalid(
            "Only a connect link-token opens the hosted import page",
        ));
    }
    let now = Timestamp::now();
    let expiry = (now + Elapsed::minutes(IMPORT_LINK_TOKEN_TTL_MINUTES))
        .epoch_seconds()
        .min(connect.exp);
    let claims = ProviderLinkTokenClaims {
        sub: connect.sub.clone(),
        tid: connect.tid.clone(),
        tgt: source.to_owned(),
        channel: connect.channel.clone(),
        channel_thread: connect.channel_thread.clone(),
        scope: import_scope(source),
        jti: Uuid::new_v4().to_string(),
        iss: PROVIDER_LINK_TOKEN_ISSUER.to_owned(),
        aud: IMPORT_LINK_TOKEN_AUDIENCE.to_owned(),
        iat: now.epoch_seconds(),
        exp: expiry,
    };
    let key = encoding_key(admin_jwt_secret)?;
    encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode import link-token: {e}")))
}

/// Verify an import link-token for `source`.
///
/// Only a token [`mint_import_link_token`] minted for this very source
/// passes: a connect token, a provider token, or an import token for another
/// source is refused. Unlike [`verify_link_token`], no wider scope stands in
/// for this one.
///
/// # Errors
///
/// [`AppError::auth_invalid`] if the token is malformed, expired,
/// signature-invalid, or not an import token for `source`.
pub fn verify_import_link_token(
    token: &str,
    admin_jwt_secret: &str,
    source: &str,
) -> AppResult<ProviderLinkTokenClaims> {
    let key = decoding_key(admin_jwt_secret)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[IMPORT_LINK_TOKEN_AUDIENCE]);

    let data = decode::<ProviderLinkTokenClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid import link-token: {e}")))?;
    if data.claims.scope != import_scope(source) {
        return Err(AppError::auth_invalid(format!(
            "Import link-token scope '{}' does not match '{}'",
            data.claims.scope,
            import_scope(source)
        )));
    }
    Ok(data.claims)
}

/// Lifetime of a *takeover* link-token (10 minutes): long enough to answer a
/// provider's robot check, short enough that a leaked one names a login that
/// is already over.
pub const TAKEOVER_LINK_TOKEN_TTL_MINUTES: i64 = 10;

/// Audience of a takeover link-token. It differs from the hosted-login and the
/// import audiences, so neither verifier accepts a takeover token and
/// [`verify_takeover_link_token`] accepts nothing else.
const TAKEOVER_LINK_TOKEN_AUDIENCE: &str = "pierre-login-takeover";

/// Scope claim of a takeover link-token.
pub const TAKEOVER_SCOPE: &str = "provider:sciotte:takeover";

/// The channel a sign-in came from, carried through a takeover so its
/// success still posts back to the conversation that asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverLink {
    /// Channel slug of the link the sign-in opened from (e.g. "slack")
    pub channel: String,
    /// Optional channel thread/DM id the confirmation goes to
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_thread: Option<String>,
    /// Target platform the link was minted for
    pub target: String,
}

/// Claims of a takeover link-token: one athlete's sign-in parked at a
/// provider's robot check, which only the takeover socket accepts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakeoverTokenClaims {
    /// Subject — the `user_id` the sign-in is for
    pub sub: String,
    /// The sign-in's `tenant_id`
    pub tid: String,
    /// Backend provider the parked login signs in to (e.g. "garmin")
    pub tgt: String,
    /// The sign-in window's attempt id, which a close of the takeover cancels
    pub att: String,
    /// The channel the sign-in came from, when it came from one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<TakeoverLink>,
    /// Always [`TAKEOVER_SCOPE`]
    pub scope: String,
    /// Unique token id
    pub jti: String,
    /// Issuer
    pub iss: String,
    /// Audience
    pub aud: String,
    /// Issued-at (unix seconds)
    pub iat: i64,
    /// Expiry (unix seconds)
    pub exp: i64,
}

/// Arguments for minting a takeover link-token.
#[derive(Debug)]
pub struct MintTakeoverTokenArgs<'a> {
    /// The athlete signing in
    pub user_id: Uuid,
    /// The sign-in's tenant
    pub tenant_id: Uuid,
    /// Backend provider the parked login signs in to
    pub provider: &'a str,
    /// The sign-in window's attempt id
    pub attempt_id: &'a str,
    /// The channel the sign-in came from, when it came from one
    pub link: Option<TakeoverLink>,
}

/// Mint a *takeover* link-token for the sign-in a provider's robot check
/// parked.
///
/// Minted in-process by the login step that parked the sign-in, never over
/// HTTP. It is narrower than every other link-token: its own audience and
/// [`TAKEOVER_SCOPE`] reach only the takeover socket, it names one attempt of
/// one athlete's sign-in, and it lives [`TAKEOVER_LINK_TOKEN_TTL_MINUTES`]. It
/// is not nonce-burned: the flow it names is what makes it single-use. The
/// first socket takes that flow, closing it ends the sign-in, and nothing
/// answers for the flow after.
///
/// # Errors
///
/// An internal error when JWT encoding fails.
pub fn mint_takeover_link_token(
    args: &MintTakeoverTokenArgs<'_>,
    admin_jwt_secret: &str,
) -> AppResult<String> {
    let now = Timestamp::now();
    let claims = TakeoverTokenClaims {
        sub: args.user_id.to_string(),
        tid: args.tenant_id.to_string(),
        tgt: args.provider.to_owned(),
        att: args.attempt_id.to_owned(),
        link: args.link.clone(),
        scope: TAKEOVER_SCOPE.to_owned(),
        jti: Uuid::new_v4().to_string(),
        iss: PROVIDER_LINK_TOKEN_ISSUER.to_owned(),
        aud: TAKEOVER_LINK_TOKEN_AUDIENCE.to_owned(),
        iat: now.epoch_seconds(),
        exp: (now + Elapsed::minutes(TAKEOVER_LINK_TOKEN_TTL_MINUTES)).epoch_seconds(),
    };
    let key = encoding_key(admin_jwt_secret)?;
    encode(&Header::new(Algorithm::HS256), &claims, &key)
        .map_err(|e| AppError::internal(format!("Failed to encode takeover link-token: {e}")))
}

/// Verify a takeover link-token.
///
/// Only a token [`mint_takeover_link_token`] minted passes: a hosted-login,
/// connect or import token is refused by its audience, before its scope is
/// read.
///
/// # Errors
///
/// [`AppError::auth_invalid`] if the token is malformed, expired,
/// signature-invalid, or not a takeover token.
pub fn verify_takeover_link_token(
    token: &str,
    admin_jwt_secret: &str,
) -> AppResult<TakeoverTokenClaims> {
    let key = decoding_key(admin_jwt_secret)?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.set_issuer(&[PROVIDER_LINK_TOKEN_ISSUER]);
    validation.set_audience(&[TAKEOVER_LINK_TOKEN_AUDIENCE]);
    let data = decode::<TakeoverTokenClaims>(token, &key, &validation)
        .map_err(|e| AppError::auth_invalid(format!("Invalid takeover link-token: {e}")))?;
    if data.claims.scope != TAKEOVER_SCOPE {
        return Err(AppError::auth_invalid(format!(
            "Takeover link-token scope '{}' is not '{TAKEOVER_SCOPE}'",
            data.claims.scope
        )));
    }
    Ok(data.claims)
}

/// Extract a Bearer link-token from an `Authorization` header value, if present
#[must_use]
pub fn extract_bearer_link_token(authorization_header: Option<&str>) -> Option<&str> {
    authorization_header.and_then(|h| h.strip_prefix("Bearer "))
}

/// Max link-token TTL in seconds — used as the nonce store's retention window.
const MAX_LINK_TOKEN_LIFETIME_SECS: u64 = (PROVIDER_LINK_TOKEN_TTL_MINUTES as u64) * 60;

/// Cache key provider prefix for nonce entries
const NONCE_PROVIDER_KEY: &str = "_nonce";

/// Cache-backed one-time-use store for link-token `jti` values.
///
/// Records a `jti` the first time [`NonceStore::burn`] is called for it, and
/// returns an error on subsequent calls. Entries auto-expire via the cache TTL
/// after [`MAX_LINK_TOKEN_LIFETIME_SECS`].
///
/// Backed by any [`CacheProvider`] implementation so nonce burns are visible
/// across all Cloud Run replicas when Redis is configured.
#[derive(Debug)]
pub struct NonceStore<C: CacheProvider> {
    cache: Arc<C>,
}

impl<C: CacheProvider> NonceStore<C> {
    /// Create a new nonce store backed by the given cache.
    #[must_use]
    pub fn new(cache: Arc<C>) -> Self {
        Self { cache }
    }

    /// Mark a `jti` as used. Returns `Ok(())` if it was unused, or an error if
    /// it was already recorded (within its TTL window).
    ///
    /// One atomic `set_if_absent` on the cache, so of two concurrent loads of
    /// the same link (on one replica or two sharing Redis) exactly one burns
    /// it. The sentinel lives as long as a link-token can.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::auth_invalid`] if the jti has already been burned.
    pub async fn burn(&self, jti: &str) -> AppResult<()> {
        let key = Self::cache_key(jti);
        let ttl = StdDuration::from_secs(MAX_LINK_TOKEN_LIFETIME_SECS);

        if self.cache.set_if_absent(&key, &true, ttl).await? {
            Ok(())
        } else {
            Err(AppError::auth_invalid(
                "Link-token has already been used — request a fresh link",
            ))
        }
    }

    fn cache_key(jti: &str) -> CacheKey {
        CacheKey::new(
            TenantId::nil(),
            Uuid::nil(),
            NONCE_PROVIDER_KEY.to_owned(),
            CacheResource::Custom(format!("jti:{jti}")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "import-link-token-test-secret";
    const SOURCE: &str = "strava_archive";

    fn connect_claims() -> ProviderLinkTokenClaims {
        let token = mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "slack", None, SECRET)
            .expect("mint connect token");
        verify_link_token(&token, SECRET, CONNECT_PROVIDER).expect("verify connect token")
    }

    fn sciotte_link_claims() -> ProviderLinkTokenClaims {
        let token = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id: Uuid::new_v4(),
                tenant_id: Uuid::new_v4(),
                provider: "sciotte",
                target: "garmin",
                channel: "telegram",
                channel_thread: Some("thread-1"),
            },
            SECRET,
        )
        .expect("mint sciotte link token");
        verify_link_token(&token, SECRET, "sciotte").expect("verify sciotte link token")
    }

    #[test]
    fn a_signin_session_token_keeps_the_link_and_lives_the_flow_window() {
        let link = sciotte_link_claims();
        let token = mint_signin_session_token(&link, SECRET).expect("mint session");
        let session = verify_signin_session_token(&token, SECRET, "sciotte").expect("verify");

        assert_eq!(
            (&session.sub, &session.tid, &session.tgt, &session.scope),
            (&link.sub, &link.tid, &link.tgt, &link.scope),
            "the session names the link's athlete, tenant, target and scope"
        );
        assert_eq!(
            (&session.channel, &session.channel_thread),
            (&link.channel, &link.channel_thread),
            "the session posts back to the link's conversation"
        );
        assert_ne!(session.jti, link.jti, "a fresh jti, not the burned one");
        assert_eq!(
            session.exp - session.iat,
            SIGNIN_SESSION_TOKEN_TTL_MINUTES * 60,
            "the session lives the sign-in flow's window, not the link's 24 h"
        );
    }

    #[test]
    fn a_signin_session_never_outlives_its_link() {
        let mut link = sciotte_link_claims();
        link.exp = Timestamp::now().epoch_seconds() + 120;
        let token = mint_signin_session_token(&link, SECRET).expect("mint session");
        let session = verify_signin_session_token(&token, SECRET, "sciotte").expect("verify");
        assert_eq!(
            session.exp, link.exp,
            "a link expiring before the flow window ends takes its session with it"
        );
    }

    #[test]
    fn link_and_session_tokens_never_stand_in_for_each_other() {
        let link_claims = sciotte_link_claims();
        let session = mint_signin_session_token(&link_claims, SECRET).expect("mint session");
        assert!(
            verify_link_token(&session, SECRET, "sciotte").is_err(),
            "a session token never opens the hosted page"
        );

        let link = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id: Uuid::new_v4(),
                tenant_id: Uuid::new_v4(),
                provider: "sciotte",
                target: "strava",
                channel: "slack",
                channel_thread: None,
            },
            SECRET,
        )
        .expect("mint link");
        assert!(
            verify_signin_session_token(&link, SECRET, "sciotte").is_err(),
            "a link-token never signs in as a session"
        );
        assert!(
            verify_signin_session_token(&session, SECRET, "intervals_icu").is_err(),
            "a session is scoped to its provider"
        );
    }

    #[test]
    fn a_connect_token_is_not_exchanged_for_a_signin_session() {
        assert!(
            mint_signin_session_token(&connect_claims(), SECRET).is_err(),
            "the connect picker keeps its own token: no sign-in session is minted from it"
        );
    }

    #[test]
    fn an_import_token_names_the_connect_tokens_athlete_and_one_source() {
        let connect = connect_claims();
        let token = mint_import_link_token(&connect, SOURCE, SECRET).expect("mint");
        let claims = verify_import_link_token(&token, SECRET, SOURCE).expect("verify");

        assert_eq!(
            claims.sub, connect.sub,
            "the import token names the connect token's user"
        );
        assert_eq!(
            claims.tid, connect.tid,
            "the import token names the connect token's tenant"
        );
        assert_eq!(
            claims.scope,
            import_scope(SOURCE),
            "the import token is scoped to its source"
        );
        assert_ne!(
            claims.jti, connect.jti,
            "the import token is a token of its own"
        );
        assert!(
            claims.exp <= connect.exp,
            "never outlives the connect token"
        );
    }

    #[test]
    fn an_import_token_never_outlives_its_connect_token() {
        let mut connect = connect_claims();
        let soon = Timestamp::now().epoch_seconds() + 120;
        connect.exp = soon;
        let token = mint_import_link_token(&connect, SOURCE, SECRET).expect("mint");
        let claims = verify_import_link_token(&token, SECRET, SOURCE).expect("verify");
        assert_eq!(
            claims.exp, soon,
            "the import token expires with its connect token"
        );
    }

    #[test]
    fn an_import_token_reaches_no_provider_or_connect_endpoint() {
        let token = mint_import_link_token(&connect_claims(), SOURCE, SECRET).expect("mint");
        for provider in [CONNECT_PROVIDER, "sciotte", "strava", SOURCE] {
            assert!(
                verify_link_token(&token, SECRET, provider).is_err(),
                "an import token passed verify_link_token for {provider}"
            );
        }
    }

    #[test]
    fn only_an_import_token_for_the_same_source_passes() {
        let connect = connect_claims();
        let connect_token =
            mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "slack", None, SECRET)
                .expect("mint connect");
        let provider_token = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id: Uuid::new_v4(),
                tenant_id: Uuid::new_v4(),
                provider: "sciotte",
                target: "strava",
                channel: "slack",
                channel_thread: None,
            },
            SECRET,
        )
        .expect("mint provider");
        let other_source =
            mint_import_link_token(&connect, "garmin_archive", SECRET).expect("mint other");
        let forged = mint_import_link_token(&connect, SOURCE, "another-secret").expect("mint");

        for (what, token) in [
            ("connect", connect_token),
            ("provider", provider_token),
            ("other source", other_source),
            ("other secret", forged),
        ] {
            assert!(
                verify_import_link_token(&token, SECRET, SOURCE).is_err(),
                "a {what} token passed as an import token"
            );
        }
    }

    #[test]
    fn only_a_connect_token_is_narrowed_into_an_import_token() {
        let token = mint_link_token(
            &MintProviderLinkTokenArgs {
                user_id: Uuid::new_v4(),
                tenant_id: Uuid::new_v4(),
                provider: "sciotte",
                target: "strava",
                channel: "slack",
                channel_thread: None,
            },
            SECRET,
        )
        .expect("mint provider");
        let claims = verify_link_token(&token, SECRET, "sciotte").expect("verify");
        assert!(
            mint_import_link_token(&claims, SOURCE, SECRET).is_err(),
            "a provider token was narrowed into an import token"
        );
    }

    fn takeover_args() -> MintTakeoverTokenArgs<'static> {
        MintTakeoverTokenArgs {
            user_id: Uuid::nil(),
            tenant_id: Uuid::max(),
            provider: "garmin",
            attempt_id: "attempt-0001",
            link: Some(TakeoverLink {
                channel: "slack".to_owned(),
                channel_thread: Some("T1".to_owned()),
                target: "garmin".to_owned(),
            }),
        }
    }

    #[test]
    fn a_takeover_token_carries_the_attempt_and_its_channel() {
        let token = mint_takeover_link_token(&takeover_args(), "secret").unwrap();
        let claims = verify_takeover_link_token(&token, "secret").unwrap();
        assert_eq!(
            claims.sub,
            Uuid::nil().to_string(),
            "the token names its athlete"
        );
        assert_eq!(
            claims.tid,
            Uuid::max().to_string(),
            "the token names its tenant"
        );
        assert_eq!(claims.tgt, "garmin", "the token names its provider");
        assert_eq!(claims.att, "attempt-0001", "the token names its attempt");
        assert_eq!(claims.scope, TAKEOVER_SCOPE, "the token is takeover-scoped");
        assert_eq!(
            claims.link.as_ref().map(|link| link.channel.as_str()),
            Some("slack"),
            "the token carries the channel its sign-in came from"
        );
        assert_eq!(
            claims.exp - claims.iat,
            TAKEOVER_LINK_TOKEN_TTL_MINUTES * 60,
            "the token lives the takeover TTL"
        );
    }

    #[test]
    fn a_takeover_token_opens_nothing_else_and_nothing_else_opens_a_takeover() {
        let takeover = mint_takeover_link_token(&takeover_args(), "secret").unwrap();
        assert!(
            verify_link_token(&takeover, "secret", "sciotte").is_err(),
            "a takeover token opened a hosted sign-in"
        );
        assert!(
            verify_link_token(&takeover, "secret", CONNECT_PROVIDER).is_err(),
            "a takeover token opened a connect link"
        );
        assert!(
            verify_import_link_token(&takeover, "secret", "strava_archive").is_err(),
            "a takeover token opened an import"
        );

        let connect =
            mint_connect_link_token(Uuid::nil(), Uuid::nil(), "slack", None, "secret").unwrap();
        assert!(
            verify_takeover_link_token(&connect, "secret").is_err(),
            "a connect token opened a takeover"
        );
        assert!(
            verify_takeover_link_token(&takeover, "another-secret").is_err(),
            "a takeover token passed under another secret"
        );
    }

    #[test]
    fn an_expired_takeover_token_is_refused() {
        let now = Timestamp::now();
        let claims = TakeoverTokenClaims {
            sub: Uuid::nil().to_string(),
            tid: Uuid::nil().to_string(),
            tgt: "garmin".to_owned(),
            att: "attempt-0001".to_owned(),
            link: None,
            scope: TAKEOVER_SCOPE.to_owned(),
            jti: Uuid::new_v4().to_string(),
            iss: PROVIDER_LINK_TOKEN_ISSUER.to_owned(),
            aud: TAKEOVER_LINK_TOKEN_AUDIENCE.to_owned(),
            iat: (now - Elapsed::minutes(20)).epoch_seconds(),
            exp: (now - Elapsed::minutes(10)).epoch_seconds(),
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"secret").unwrap(),
        )
        .unwrap();
        assert!(
            verify_takeover_link_token(&token, "secret").is_err(),
            "an expired takeover token was accepted"
        );
    }

    #[test]
    fn an_empty_admin_secret_neither_mints_nor_verifies_a_link_token() {
        let minted = mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "slack", None, "");
        assert!(
            minted.is_err(),
            "a link-token was signed with an empty admin secret"
        );

        let token = mint_connect_link_token(Uuid::new_v4(), Uuid::new_v4(), "slack", None, SECRET)
            .expect("mint connect token");
        let verified = verify_link_token(&token, "", CONNECT_PROVIDER);
        assert!(
            verified.is_err(),
            "a link-token was verified against an empty admin secret"
        );
        assert!(
            verify_link_token(&token, SECRET, CONNECT_PROVIDER).is_ok(),
            "the same token failed against the secret it was signed with"
        );
    }
}
