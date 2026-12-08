// ABOUTME: MCP authentication middleware for request authentication and authorization
// ABOUTME: Handles JWT tokens and API keys with rate limiting and user context extraction
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::future::BoxFuture;
use pierre_auth::admin::jwks::JwksManager;
use pierre_auth::api_keys::ApiKeyManager;
use pierre_auth::auth::{AuthManager, AuthMethod, AuthResult, Claims, AGENT_WRITE_TOKEN_KIND};
use pierre_auth::dpop::{DpopContext, DpopProofs};
use pierre_auth::oauth2_server::grant_standing::GrantStandings;
use pierre_auth::rate_limiting::{
    api_key_window_start, calculate_api_key_rate_limit, calculate_jwt_rate_limit,
};
use pierre_auth::security::cookies::{auth_cookie_name, get_cookie_value};
use pierre_auth::user_status::{Credential, LegalGate};
use pierre_core::auth_header::{is_api_key_format, is_user_mcp_token_format};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::usage::JwtUsage;
use pierre_core::models::{ApiKey, LegalRequirement, TenantId, User, ValidatedUserMcpToken};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::uuid_utils::parse_uuid;
// Trait methods dispatched through repos.api_keys / repos.messaging / repos.tenants / repos.usage / repos.users
use pierre_database::RepositoryRegistry;
use pierre_logging::record_identity;
use std::sync::Arc;
use tracing::field::Empty;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::rate_limiting::{enforce_request_budget, log_budget_refusal, report_api_key_request};

/// Admission at the agent-write endpoint (owl PDPP §5.3)
mod agent_write;
/// The `DPoP` binding rules a JWT meets before it is admitted (RFC 9449 §7)
mod dpop_binding;
/// The consent grant a delegated token is admitted under, and its ceiling
mod grant;
mod impersonation;
/// The account admission gate a request's owner passes, by credential
mod legal;
/// One credential's outcome, and how it becomes the request's answer.
mod outcome;

pub use agent_write::AgentWriteAdmission;
use dpop_binding::{jwt_credential, Presented};
pub use legal::ScopedDoor;
pub use outcome::AuthRefusal;
use outcome::{settle, Admitted, Checked, Refused};

/// How stale `users.last_active` may grow before an authenticated request
/// writes it again, in minutes.
///
/// The seat-reclaim sweeper counts idle time in days and the admin views show
/// "last seen", so five minutes is fine-grained for both while an athlete
/// whose client calls every second costs one write per window rather than one
/// per request.
const LAST_ACTIVE_REFRESH_MINUTES: i64 = 5;

/// What a request path does with the scopes of the credential it accepts.
///
/// A delegated OAuth grant — an access token the authorization server minted
/// for a third-party application, as narrow as the athlete consented to — is
/// only a limit where something reads it. The MCP and A2A tool dispatch read
/// it; a REST handler does not, and acts with the athlete's whole authority.
/// Accepted there, a `fitness:read` consent would become everything the
/// athlete can do: minting a full-grant API key that outlives the grant,
/// driving a chat turn that runs under the self grant, reaching the admin
/// console when the athlete is an admin.
///
/// The path that takes a delegated grant is a protected resource with an
/// identifier, and an OAuth access token can be audience-bound to one (RFC
/// 8707). Such a token is accepted only by the resource it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GrantPolicy<'a> {
    /// The athlete's own credential only: a session, an API key. A delegated
    /// grant is refused with 403.
    DirectOnly,
    /// A delegated grant, because the caller enforces its scopes — and never
    /// a first-party session token, which is the app's credential, not an
    /// integration's (carnet#768).
    ScopesEnforced {
        /// Identifiers of the protected resource the request is addressed to;
        /// a token audience-bound to any other resource is refused.
        resources: &'a [&'a str],
        /// Which delegated-access endpoint that resource is.
        door: ScopedDoor,
    },
}

/// The refusal a delegated grant meets on a path that reads no scope.
///
/// `PermissionDenied`, so it answers 403 and its sentence reaches the client:
/// the credential is genuine and the application holding it is told where it
/// is accepted, rather than being sent back to re-authenticate by a 401.
fn delegated_grant_refused() -> AppError {
    AppError::new(
        ErrorCode::PermissionDenied,
        "This access token was delegated to an application and is accepted only by the MCP and A2A endpoints",
    )
}

/// The refusal a first-party session token meets on a path that takes
/// delegated grants: the MCP transport and A2A.
///
/// A session — a token naming one of Dravr's own apps or no client, holding
/// the self grant ([`Claims::is_session`]) — is how Dravr's own web and mobile
/// apps are signed in. It is not an integration's credential, so
/// it is refused as one: `AuthInvalid`, which `/mcp` answers with a 401
/// `invalid_token` challenge, sending a spec-following client into the OAuth
/// flow that mints the delegated grant it should hold. The athlete's API key
/// stays accepted, because it is their own credential handed out on purpose.
fn session_token_refused() -> AppError {
    AppError::auth_invalid(
        "A Dravr sign-in session is not accepted by the MCP and A2A endpoints; \
         authorize this client with OAuth or use an API key",
    )
}

/// The refusal a personal MCP token (`pmcp_`) meets anywhere but `/mcp`.
///
/// `PermissionDenied`, as for a delegated grant: the token is genuine, it is
/// an MCP client's credential, and the caller is told where it is accepted
/// rather than being sent back to re-authenticate by a 401.
fn mcp_token_refused() -> AppError {
    AppError::new(
        ErrorCode::PermissionDenied,
        "A personal MCP token is accepted only by the MCP endpoint",
    )
}

/// Refuse a JWT the path's `policy` does not take: a delegation on a path
/// that reads no scope, a first-party session on a delegated-access path,
/// an agent-write token anywhere but its own endpoint.
fn policy_admits(
    claims: &Claims,
    user_id: Uuid,
    scopes: &[OAuthScope],
    policy: GrantPolicy<'_>,
) -> Result<(), Refused> {
    let is_session = claims.is_session();
    match policy {
        GrantPolicy::DirectOnly if !is_session => {
            warn!(
                user_id = %user_id,
                granted = %OAuthScope::render_granted(scopes),
                "Delegated OAuth grant refused on a path that does not enforce scopes"
            );
            return Err(Refused::from(delegated_grant_refused()));
        }
        // The mirror image (carnet#768): a first-party session token is
        // Dravr's own app signed in, never an integration's credential.
        // An MCP or A2A client authorizes through OAuth, or presents the
        // athlete's API key, so a session token arriving here was lifted
        // from the app — refused before it reads or writes anything.
        GrantPolicy::ScopesEnforced { .. } if is_session => {
            warn!(
                user_id = %user_id,
                "First-party session token refused on a delegated-access endpoint"
            );
            return Err(Refused::from(session_token_refused()));
        }
        // An agent-write token proposes records at its own endpoint and
        // reads nothing (owl PDPP §5.1): refused on every scoped path,
        // whatever its audience.
        GrantPolicy::ScopesEnforced { .. }
            if claims.pdpp_token_kind() == Some(AGENT_WRITE_TOKEN_KIND) =>
        {
            warn!(
                user_id = %user_id,
                "An agent_write token refused on a delegated-access endpoint"
            );
            return Err(Refused::from(AppError::new(
                ErrorCode::PermissionDenied,
                "token_kind_unauthorized: an agent_write token is accepted only by the agent-write endpoint",
            )));
        }
        GrantPolicy::DirectOnly | GrantPolicy::ScopesEnforced { .. } => {}
    }
    Ok(())
}

/// The user a JWT acts for: its `sub`, read as the user's UUID.
///
/// A client-credentials token acts for its client, not for a user: its
/// subject is the client (RFC 9068 §2.2). It is refused on the claims' own
/// shape before `sub` is parsed, so whatever form a client id takes, it is
/// never looked up as a user.
fn token_user_id(claims: &Claims) -> AppResult<Uuid> {
    if let Some(client_id) = claims.client_credentials_client() {
        warn!(
            client_id = %client_id,
            "Client-credentials token refused: it names no user"
        );
        return Err(AppError::auth_invalid(
            "A client-credentials token does not act for a user",
        ));
    }
    parse_uuid(&claims.sub).map_err(|_| AppError::auth_invalid("Invalid user ID in token"))
}

/// Record who an admitted request is for on every enclosing span that
/// declares `user_id` / `tenant_id` — the HTTP root span included — so the
/// identity outlives this function's own span for every log line and trace
/// that follows authentication.
fn record_authenticated(auth: &AuthResult) {
    record_identity(auth.user_id, auth.active_tenant_id);
}

/// Middleware for `MCP` protocol authentication
///
/// Holds the full `RepositoryRegistry` because authentication and rate-
/// limiting cross-cut `AuthRepos` (`users`, `api_keys`, `oauth_tokens`)
/// and `UsageRepos` (`api-key` + JWT usage counters). Narrowing here
/// would require two stored views and two separate constructor params
/// with no material benefit — the middleware is a long-lived singleton.
///
/// Every credential it admits is gated on its request budget. The JWT and
/// API-key paths report the budget that decided the request to the
/// response's `X-RateLimit-*` headers (the admitting credential's, or the one
/// whose own 429 refused it, never one another credential superseded); the
/// API-key path also reports the admitted key, whose usage row the
/// request-budget layer writes with the request's outcome (see
/// [`crate::rate_limiting`]).
#[derive(Clone, Debug)]
pub struct McpAuthMiddleware {
    auth_manager: AuthManager,
    api_key_manager: ApiKeyManager,
    repos: Arc<RepositoryRegistry>,
    jwks_manager: Arc<JwksManager>,
    /// Bounds the grant read each delegated call asks for; `None` until
    /// [`Self::with_grant_standings`] names them, which reads the grant on
    /// every call
    grant_standings: Option<GrantStandings>,
    /// Verifies the `DPoP` proof a bound token is presented with; `None`
    /// refuses every bound token
    dpop: Option<Arc<DpopProofs>>,
    /// Refuses a gated credential whose account has no legal acceptance in
    /// force (carnet#1081)
    legal_gate: LegalGate,
    /// Where the person accepts, which a legal refusal names: the web app
    legal_accept_url: String,
}

impl McpAuthMiddleware {
    /// Create new `MCP` auth middleware. `legal_accept_url` is where a
    /// person whose credential the legal gate refuses accepts: the web app.
    #[must_use]
    pub fn new(
        auth_manager: AuthManager,
        repos: Arc<RepositoryRegistry>,
        jwks_manager: Arc<JwksManager>,
        legal_accept_url: impl Into<String>,
    ) -> Self {
        let legal_gate = LegalGate::new(repos.legal_acceptances.clone());
        Self {
            auth_manager,
            api_key_manager: ApiKeyManager::new(),
            repos,
            jwks_manager,
            grant_standings: None,
            dpop: None,
            legal_gate,
            legal_accept_url: legal_accept_url.into(),
        }
    }

    /// Hold accounts to `required` instead of the current requirement: a
    /// bump and its notice window, for a test that cannot wait for one.
    #[must_use]
    pub fn with_legal_requirement(mut self, required: LegalRequirement) -> Self {
        self.legal_gate = self.legal_gate.with_requirement(required);
        self
    }

    /// Verify the `DPoP` proofs bound tokens are presented with through
    /// `proofs`, whose replay memory every replica shares.
    #[must_use]
    pub fn with_dpop_proofs(mut self, proofs: Arc<DpopProofs>) -> Self {
        self.dpop = Some(proofs);
        self
    }

    /// Read where a delegated token's consent stands through `standings`.
    #[must_use]
    pub fn with_grant_standings(mut self, standings: GrantStandings) -> Self {
        self.grant_standings = Some(standings);
        self
    }

    /// Authenticate request using headers (supports cookies and Authorization header)
    ///
    /// Only the athlete's own credential authenticates here; a delegated OAuth
    /// grant is refused, as on [`Self::authenticate_request`].
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Authentication credentials missing (no cookie or header)
    /// - The credential is a delegated OAuth grant (403 `PermissionDenied`)
    /// - JWT token validation fails
    /// - API key validation fails
    /// - Database queries fail
    /// - Rate limit calculations fail
    /// - User lookup fails
    #[tracing::instrument(
        skip(self, headers),
        fields(
            auth_method = Empty,
            user_id = Empty,
            tenant_id = Empty,
            impersonator_id = Empty,
            success = Empty,
        )
    )]
    pub async fn authenticate_request_with_headers(
        &self,
        headers: &HeaderMap,
    ) -> AppResult<AuthResult> {
        debug!("=== AUTH MIDDLEWARE AUTHENTICATE_REQUEST_WITH_HEADERS START ===");

        // Try cookie authentication first (preferred for web clients)
        if let Some(jwt_token) = get_cookie_value(headers, &auth_cookie_name()) {
            debug!("Found JWT in httpOnly cookie, attempting authentication");
            tracing::Span::current().record("auth_method", "JWT_COOKIE");
            match self
                .authenticate_jwt_token(&jwt_token, GrantPolicy::DirectOnly, Presented::BEARER)
                .await
            {
                Ok(admitted) => {
                    tracing::Span::current().record("success", true);
                    record_authenticated(&admitted.auth);
                    info!(
                        "JWT cookie authentication successful for user: {}",
                        admitted.auth.user_id
                    );
                    return settle(Ok(admitted)).map_err(|refusal| refusal.error);
                }
                // A spent budget on the only credential presented is the
                // answer: falling through would turn it into "missing
                // authorization header", a 401 that signs the client out.
                Err(refused @ Refused::OverBudget { .. })
                    if !headers.contains_key(AUTHORIZATION) =>
                {
                    return settle(Err(refused)).map_err(|refusal| refusal.error);
                }
                Err(refused) => {
                    // Cookie auth failed — fall through to Authorization header
                    // instead of returning immediately. This handles cases where a
                    // stale/invalid cookie is present alongside a valid header.
                    // The cookie is superseded and never settled: whatever the
                    // header's outcome, it is not answered with the cookie's
                    // budget.
                    debug!(
                        "JWT cookie authentication failed ({}), trying Authorization header",
                        refused.error()
                    );
                }
            }
        }

        // Fall back to Authorization header for API clients
        let auth_header = headers.get("authorization").and_then(|h| h.to_str().ok());

        self.authenticate_request(auth_header).await
    }

    /// Authenticate a request on a path that reads no scope — every REST route
    /// — and extract user context with rate limiting.
    ///
    /// Only the athlete's own credential authenticates: a session JWT, an API
    /// key. A delegated OAuth grant is refused, because the handler behind this
    /// acts with the athlete's whole authority and would ignore how narrow the
    /// grant is. The MCP transport, which enforces the grant at tool dispatch,
    /// uses [`Self::authenticate_scoped_request`] instead.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Authentication header is missing or malformed
    /// - JWT token validation fails
    /// - The token is a delegated OAuth grant (403 `PermissionDenied`)
    /// - API key validation fails
    /// - Database queries fail
    /// - Rate limit calculations fail
    /// - User lookup fails
    pub async fn authenticate_request(&self, auth_header: Option<&str>) -> AppResult<AuthResult> {
        self.authenticate_header(auth_header, GrantPolicy::DirectOnly, None)
            .await
            .map_err(|refusal| refusal.error)
    }

    /// Authenticate a request on a path that enforces the credential's scopes
    /// itself — the MCP transport and A2A, whose tool dispatch refuses any
    /// tool the grant does not cover.
    ///
    /// Accepts a delegated OAuth grant, whose narrowed scopes ride out on
    /// [`AuthResult::scopes`], and the athlete's API key. A caller that does
    /// not read those scopes must not use this. A first-party session token is
    /// refused: it is Dravr's own app signed in, not an integration's
    /// credential (carnet#768).
    ///
    /// `resources` are the identifiers of the protected resource the request is
    /// addressed to. An access token audience-bound to one of them (RFC 8707)
    /// is accepted; one bound to any other resource is refused as invalid.
    ///
    /// # Errors
    ///
    /// As [`Self::authenticate_request`], less the delegated-grant refusal,
    /// plus a token audience-bound to another resource and a first-party
    /// session token (`AuthInvalid`).
    pub async fn authenticate_scoped_request(
        &self,
        auth_header: Option<&str>,
        resources: &[&str],
        door: ScopedDoor,
    ) -> AppResult<AuthResult> {
        self.authenticate_scoped_request_naming_caller(auth_header, resources, door, None)
            .await
            .map_err(|refusal| refusal.error)
    }

    /// [`Self::authenticate_scoped_request`], whose refusal names the caller
    /// when the credential was checked far enough to name one, so a door
    /// that audits admin-only calls writes the refused attempt (EFVP
    /// 2026-11-17, decision 9.4d): an API key over its request budget, an
    /// owner the account-status gate turns away, a delegated grant whose
    /// consent was withdrawn.
    ///
    /// `auth_header` is the `Authorization` value as presented, `Bearer` or
    /// `DPoP`; `dpop` is the request's proofs, method and dialed URI, which a
    /// `DPoP`-bound token needs (RFC 9449 §7) and an unbound Bearer token
    /// ignores.
    ///
    /// # Errors
    ///
    /// As [`Self::authenticate_scoped_request`], with the caller beside it,
    /// plus a refusal of the `DPoP` binding rules, which names its code.
    pub async fn authenticate_scoped_request_naming_caller(
        &self,
        auth_header: Option<&str>,
        resources: &[&str],
        door: ScopedDoor,
        dpop: Option<&DpopContext<'_>>,
    ) -> Result<AuthResult, AuthRefusal> {
        let policy = GrantPolicy::ScopesEnforced { resources, door };
        self.authenticate_header(auth_header, policy, dpop).await
    }

    /// Authenticate an `Authorization` header value under `policy`.
    ///
    /// Boxed rather than `async fn` so its body is compiled once, not again in
    /// every codegen unit that awaits it (binary size).
    #[tracing::instrument(
        skip(self, auth_header),
        fields(
            auth_method = Empty,
            user_id = Empty,
            tenant_id = Empty,
            impersonator_id = Empty,
            success = Empty,
        )
    )]
    fn authenticate_header<'a>(
        &'a self,
        auth_header: Option<&'a str>,
        policy: GrantPolicy<'a>,
        dpop: Option<&'a DpopContext<'a>>,
    ) -> BoxFuture<'a, Result<AuthResult, AuthRefusal>> {
        Box::pin(async move {
            debug!("=== AUTH MIDDLEWARE AUTHENTICATE_REQUEST START ===");
            debug!("Auth header provided: {}", auth_header.is_some());

            let auth_str = if let Some(header) = auth_header {
                // Security: Do not log auth header content to prevent token leakage
                debug!(
                    "Authentication attempt with header type: {}",
                    if is_api_key_format(header) {
                        "API_KEY"
                    } else if header.starts_with("Bearer ") {
                        "JWT_TOKEN"
                    } else {
                        "UNKNOWN"
                    }
                );
                header
            } else {
                warn!("Authentication failed: Missing authorization header");
                return Err(AuthRefusal::from(AppError::auth_invalid(
                    "Authentication failed: Missing authorization header - Request authentication requires Authorization header with Bearer token or API key",
                )));
            };

            // Try API key authentication first (starts with pk_live_ or pk_trial_)
            if is_api_key_format(auth_str) {
                tracing::Span::current().record("auth_method", "API_KEY");
                debug!("Attempting API key authentication");
                match settle(self.authenticate_api_key(auth_str).await) {
                    Ok(result) => {
                        tracing::Span::current().record("success", true);
                        record_authenticated(&result);
                        info!(
                            "API key authentication successful for user: {}",
                            result.user_id
                        );
                        Ok(result)
                    }
                    Err(e) => {
                        tracing::Span::current().record("success", false);
                        warn!("API key authentication failed: {}", e.error);
                        Err(e)
                    }
                }
            }
            // Then a personal MCP token, which an MCP client sends as a bearer
            // token but which is no JWT: it resolves through its own table
            else if let Some(token) = auth_str
                .strip_prefix("Bearer ")
                .filter(|token| is_user_mcp_token_format(token))
            {
                tracing::Span::current().record("auth_method", "MCP_TOKEN");
                debug!("Attempting personal MCP token authentication");
                match settle(self.authenticate_user_mcp_token(token, policy).await) {
                    Ok(result) => {
                        tracing::Span::current().record("success", true);
                        record_authenticated(&result);
                        info!(
                            "MCP token authentication successful for user: {}",
                            result.user_id
                        );
                        Ok(result)
                    }
                    Err(e) => {
                        tracing::Span::current().record("success", false);
                        warn!("MCP token authentication failed: {}", e.error);
                        Err(e)
                    }
                }
            }
            // Then a JWT, presented as Bearer or, bound to a key, as DPoP
            else if let Some((token, scheme)) = jwt_credential(auth_str) {
                tracing::Span::current().record("auth_method", "JWT_TOKEN");
                debug!("Attempting JWT token authentication");
                let presented = Presented { scheme, dpop };
                match settle(self.authenticate_jwt_token(token, policy, presented).await) {
                    Ok(result) => {
                        tracing::Span::current().record("success", true);
                        record_authenticated(&result);
                        info!("JWT authentication successful for user: {}", result.user_id);
                        Ok(result)
                    }
                    Err(e) => {
                        tracing::Span::current().record("success", false);
                        warn!("JWT authentication failed: {}", e.error);
                        Err(e)
                    }
                }
            } else {
                tracing::Span::current()
                    .record("auth_method", "INVALID")
                    .record("success", false);
                warn!(
                    "Authentication failed: Invalid authorization header format (expected 'Bearer ...', 'pk_live_...' or 'pk_trial_...')"
                );
                Err(AuthRefusal::from(AppError::auth_invalid(
                    "Invalid authorization header format - must be 'Bearer <token>' or an API key ('pk_live_<key>' or 'pk_trial_<key>')",
                )))
            }
        })
    }

    /// Authenticate using `API` key
    async fn authenticate_api_key(&self, api_key: &str) -> Checked {
        // Validate key format
        self.api_key_manager.validate_key_format(api_key)?;

        // Extract prefix and hash the key
        let key_prefix = self.api_key_manager.extract_key_prefix(api_key);
        let key_hash = self.api_key_manager.hash_key(api_key);

        // Look up the API key in database
        let db_key = self
            .repos
            .api_keys
            .get_by_prefix(&key_prefix, &key_hash)
            .await?
            .ok_or_else(|| {
                AppError::auth_invalid(format!("API key not found or invalid: {key_prefix}"))
            })?;
        let caller = db_key.user_id;
        self.admit_api_key(db_key)
            .await
            .map_err(|refused| refused.of_caller(caller))
    }

    /// Admit a stored API key's request: the key valid, its owner in good
    /// standing, its window's budget unspent.
    async fn admit_api_key(&self, db_key: ApiKey) -> Checked {
        // Validate key status
        self.api_key_manager.is_key_valid(&db_key)?;

        // SECURITY: A Pending or Suspended user's API key must not
        // authenticate, same as their JWT cookie / channel link cannot, nor
        // one whose account has no legal acceptance in force.
        let user = self
            .repos
            .users
            .get_global(db_key.user_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("User {} for API key", db_key.user_id)))?;
        self.admit_owner(&user, Credential::ApiKey).await?;

        // The key's calls inside its own sliding window. A breach is a 429
        // with a retry window, and carries the budget that refused it so the
        // refusal renders its numbers too — it used to surface as
        // `ExternalServiceError` (HTTP 502), which read as "server broken" to
        // clients and misfired their backoff (registre#10).
        let now = Timestamp::now();
        let window_usage = self
            .repos
            .usage
            .get_api_key_window_usage(&db_key.id, api_key_window_start(&db_key, now))
            .await?;
        let budget = calculate_api_key_rate_limit(&db_key, &window_usage, now);
        enforce_request_budget(budget, now).map_err(|error| {
            log_budget_refusal(
                budget,
                &db_key.user_id.to_string(),
                "api_key_window",
                "api_key",
            );
            Refused::OverBudget {
                budget,
                error,
                caller: db_key.user_id,
            }
        })?;

        // Update last used timestamp. The call is counted against the window
        // the next request reads by the request-budget layer, which writes
        // the key's usage row once this request has a real outcome.
        self.repos.api_keys.update_last_used(&db_key.id).await?;
        report_api_key_request(&db_key.id);
        self.note_activity(&user).await;

        // Resolve user's default tenant — API keys are single-tenant by design
        let active_tenant_id = self
            .repos
            .tenants
            .first_for_user(db_key.user_id)
            .await
            .map_err(|e| {
                AppError::database(format!(
                    "Failed to resolve tenant for API key user {}: {e}",
                    db_key.user_id
                ))
            })?
            .map(|tenant_id| tenant_id.as_uuid());

        Ok(Admitted {
            auth: AuthResult {
                user_id: db_key.user_id,
                auth_method: AuthMethod::ApiKey {
                    key_id: db_key.id,
                    tier: format!("{:?}", db_key.tier).to_lowercase(),
                },
                active_tenant_id,
                // The athlete acting directly, not a narrowed delegation; the
                // role gate still decides admin independently.
                scopes: OAuthScope::self_grant(),
                // Issued to the athlete, not a registered client: names none.
                client_id: None,
                grant_id: None,
                client_grant_id: None,
                session_family: None,
                ceiling: None,
            },
            budget,
        })
    }

    /// Authenticate a personal MCP token (`pmcp_`, carnet#788).
    ///
    /// The token an athlete mints in Settings for an MCP client. It is that
    /// client's credential, so it carries [`OAuthScope::delegable_grant`] —
    /// everything but `admin` — and is accepted only where the caller enforces
    /// scopes. Under [`GrantPolicy::DirectOnly`] it is refused before anything
    /// is read or written for it, as a delegated OAuth grant is. It spends the
    /// owner's monthly request budget, as their sessions do, and passes the
    /// same account-status gate.
    ///
    /// A2A never reaches here with one: it checks a JWT's signature before
    /// calling the scoped entry point, and a personal MCP token is no JWT.
    async fn authenticate_user_mcp_token(&self, token: &str, policy: GrantPolicy<'_>) -> Checked {
        if policy == GrantPolicy::DirectOnly {
            warn!("Personal MCP token refused on a path that does not enforce scopes");
            return Err(Refused::from(mcp_token_refused()));
        }

        // Unknown, revoked and expired tokens are refused as invalid here.
        let validated = self.repos.user_mcp_tokens.validate_token(token).await?;
        let caller = validated.user_id;
        self.admit_user_mcp_token(validated)
            .await
            .map_err(|refused| refused.of_caller(caller))
    }

    /// Admit a valid personal MCP token's request: its owner in good
    /// standing, their monthly budget unspent.
    async fn admit_user_mcp_token(&self, validated: ValidatedUserMcpToken) -> Checked {
        let user_id = validated.user_id;

        // SECURITY: Global lookup — token validation, no tenant context yet.
        let user = self
            .repos
            .users
            .get_global(user_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("User {user_id} for MCP token")))?;
        self.admit_owner(&user, Credential::McpToken).await?;

        let now = Timestamp::now();
        let usage = self.repos.usage.get_jwt_current_usage(user_id).await?;
        let budget = calculate_jwt_rate_limit(&user, usage, now);
        enforce_request_budget(budget, now).map_err(|error| {
            log_budget_refusal(budget, &user_id.to_string(), "monthly_requests", "mcp");
            Refused::OverBudget {
                budget,
                error,
                caller: user_id,
            }
        })?;
        record_jwt_usage_for_request(&self.repos, user_id, None, "mcp:token", "AUTH").await;
        self.note_activity(&user).await;

        // Like an API key, the token names no tenant: the owner's first one.
        let active_tenant_id = self
            .repos
            .tenants
            .first_for_user(user_id)
            .await
            .map_err(|e| {
                AppError::database(format!(
                    "Failed to resolve tenant for MCP token user {user_id}: {e}"
                ))
            })?
            .map(|tenant_id| tenant_id.as_uuid());

        Ok(Admitted {
            auth: AuthResult {
                user_id,
                auth_method: AuthMethod::McpToken {
                    token_id: validated.token_id,
                    tier: format!("{:?}", user.tier).to_lowercase(),
                },
                active_tenant_id,
                scopes: OAuthScope::delegable_grant(),
                // Minted in Settings and pasted into a client, not issued to
                // a registered one: no client was verified.
                client_id: None,
                grant_id: None,
                client_grant_id: None,
                session_family: None,
                ceiling: None,
            },
            budget,
        })
    }

    /// Authenticate an inbound messaging webhook turn via the channel link.
    ///
    /// Messaging counterpart to [`Self::authenticate_jwt_token`] — same shape
    /// (`AuthResult`), same gates (user existence, status, rate limit, active
    /// tenant), same single source of truth. `services::messaging_ingress`
    /// calls this for every inbound `Telegram` / `WhatsApp` / `Discord` /
    /// `Slack` / `Messenger` message so the chat pipeline, command
    /// dispatcher, and tool execution layer downstream cannot distinguish
    /// messaging callers from web/mobile callers.
    ///
    /// `tenant_id` is the bot's tenant (resolved from the channel config at
    /// the webhook boundary); `active_tenant_id` in the returned
    /// [`AuthResult`] is the user's own first-membership tenant so tool
    /// execution (`OAuth`, activities) stays inside the user's data scope
    /// even when the bot lives in a different tenant.
    ///
    /// # Errors
    ///
    /// - [`AppError::auth_invalid`] — channel link missing or malformed
    ///   (sender not linked, or DB row corrupted).
    /// - [`AppError::not_found`] — link references a deleted user.
    /// - [`AppError::account_pending`] / [`AppError::account_suspended`] —
    ///   linked user is not active (callers map this to the localized
    ///   `KEY_ACCOUNT_PENDING` / `KEY_ACCOUNT_SUSPENDED` reply).
    /// - [`AppError::rate_limit_exceeded`] — the user's request budget is
    ///   breached (callers map this to the localized `KEY_RATE_LIMITED` reply).
    /// - [`AppError::database`] — DB lookup failures.
    pub async fn authenticate_channel(
        &self,
        tenant_id: TenantId,
        channel: &str,
        channel_user_id: &str,
    ) -> AppResult<AuthResult> {
        let link = self
            .repos
            .messaging
            .get_channel_link(tenant_id, channel, channel_user_id)
            .await?
            .ok_or_else(|| {
                AppError::auth_invalid(format!(
                    "No channel link for {channel}:{channel_user_id} under tenant {tenant_id}"
                ))
            })?;

        let user_id_str = link["user_id"]
            .as_str()
            .ok_or_else(|| AppError::internal("Channel link missing user_id"))?;
        let user_id = parse_uuid(user_id_str).map_err(|_| {
            AppError::internal(format!("Channel link user_id not a UUID: {user_id_str}"))
        })?;

        // SECURITY: Global lookup — channel-link validation, no tenant context yet.
        let user = self
            .repos
            .users
            .get_global(user_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("User {user_id}")))?;

        // Single source of truth for the approval policy — same call as the
        // JWT path so an admin flipping Pending → Active takes effect on every
        // transport simultaneously.
        self.admit_owner(&user, Credential::ChannelLink).await?;

        // Resolve the user's own tenant for tool execution (OAuth, activities).
        // Webhook tenant is the bot's tenant; the user may belong to a
        // different one. Falling back to the bot's tenant keeps the request
        // routable when the user has zero memberships (defensive — the OTP
        // link flow already rejects users with empty membership lists).
        let active_tenant_id = Some(
            self.repos
                .tenants
                .first_for_user(user_id)
                .await
                .map_err(|e| {
                    AppError::database(format!(
                        "Failed to resolve tenant for messaging user {user_id}: {e}"
                    ))
                })?
                .unwrap_or(tenant_id)
                .as_uuid(),
        );

        // Rate limit on the user's monthly budget (the JWT calculator, so an
        // admin's override applies here as on a session token — channel links
        // are long-lived user credentials, same authority as a session token).
        // Deliberately NOT reported to the response headers: this response
        // goes to Meta, Telegram or Slack, and the headers would hand the
        // vendor the athlete's quota.
        //
        // A breach is a rate-limit error, not an external-service fault: the
        // messaging denial arm matches `ErrorCode::RateLimitExceeded` to send
        // the localized "slow down" reply, and the old `ExternalServiceError`
        // shape fell through to the admin-error catch-all instead — the
        // rate-limited user got silence and on-call got paged (registre#8).
        let now = Timestamp::now();
        let usage = self.repos.usage.get_jwt_current_usage(user_id).await?;
        let budget = calculate_jwt_rate_limit(&user, usage, now);
        enforce_request_budget(budget, now).inspect_err(|e| {
            log_budget_refusal(
                budget,
                &user_id.to_string(),
                "monthly_requests",
                "messaging",
            );
            warn!(
                user_id = %user_id,
                channel = %channel,
                budget = ?budget,
                error = %e,
                "Channel rate limit exceeded; refusing the turn"
            );
        })?;

        Ok(AuthResult {
            user_id,
            auth_method: AuthMethod::ChannelLink {
                channel: channel.to_owned(),
                channel_user_id: channel_user_id.to_owned(),
                tier: format!("{:?}", user.tier).to_lowercase(),
            },
            active_tenant_id,
            // The athlete acting directly, not a narrowed delegation; the
            // role gate still decides admin independently.
            scopes: OAuthScope::self_grant(),
            client_id: None,
            grant_id: None,
            client_grant_id: None,
            session_family: None,
            ceiling: None,
        })
    }

    /// Authenticate using RS256 JWT token
    ///
    /// Under [`GrantPolicy::DirectOnly`] a token that is not a session
    /// ([`Claims::is_session`]: one an application holds, or one whose grant is
    /// narrower than the self grant) is refused before anything is read or
    /// written for it — no usage row, no activity, no budget — since the
    /// request it carries is not served.
    ///
    /// Boxed rather than `async fn` so its body is compiled once, not again in
    /// every codegen unit that awaits it (binary size).
    fn authenticate_jwt_token<'a>(
        &'a self,
        token: &'a str,
        policy: GrantPolicy<'a>,
        presented: Presented<'a>,
    ) -> BoxFuture<'a, Checked> {
        Box::pin(async move {
            // The audience check: every path takes the platform audience, and the
            // protected resource also takes a token bound to itself — never one
            // bound to another resource.
            let claims = match policy {
                GrantPolicy::DirectOnly => self
                    .auth_manager
                    .validate_token_detailed(token, &self.jwks_manager),
                GrantPolicy::ScopesEnforced { resources, .. } => self
                    .auth_manager
                    .validate_resource_token_detailed(token, &self.jwks_manager, resources),
            }
            .map_err(|e| AppError::auth_invalid(format!("JWT validation failed: {e}")))?;

            // A client-credentials token names no user, and is refused here.
            let user_id = token_user_id(&claims)?;
            // A key-bound token proves possession before it spends anything.
            self.require_dpop_binding(&claims, token, presented).await?;
            self.admit_jwt(claims, user_id, policy)
                .await
                .map_err(|refused| refused.of_caller(user_id))
        })
    }

    /// Admit a valid JWT's request for `user_id`: a live impersonation, a
    /// grant the path takes, an account in good standing, consent not
    /// withdrawn, a monthly budget unspent.
    async fn admit_jwt(&self, claims: Claims, user_id: Uuid, policy: GrantPolicy<'_>) -> Checked {
        // The impersonation rides on the credential, so a handler minting a
        // token from it can keep it an impersonation.
        let impersonation = self.live_impersonation(&claims, user_id).await?;

        // Whatever the token was minted with. A first-party session was minted
        // with the full self grant; a delegated OAuth token stays as narrow as
        // the athlete consented to. A token minted before the `scope` claim
        // existed parses to the empty grant and is refused every tool that
        // reads or writes — deliberate, and the reason this shipped with a
        // re-authentication rather than a compatibility path.
        let scopes = OAuthScope::parse_granted(&claims.scope);
        // A session by the client the token names, then by its grant: a token
        // an application holds is its delegation however wide the grant.
        policy_admits(&claims, user_id, &scopes, policy)?;

        // Extract active_tenant_id from JWT claims (multi-tenant user tenant selection)
        let active_tenant_id = claims.active_tenant_id.as_deref().and_then(|tid| {
            parse_uuid(tid)
                .inspect_err(|e| {
                    warn!(
                        tenant_id = %tid,
                        error = %e,
                        "Invalid active_tenant_id format in JWT claims, will use default tenant"
                    );
                })
                .ok()
        });

        let user = self
            .standing_account(user_id, legal::credential_of(&claims, policy))
            .await?;

        // A delegated token speaks for the athlete only while they let it. It
        // is refused before it spends anything of theirs, as any bad credential.
        // Under a detailed grant it carries that grant's ceiling from here on.
        let ceiling = self
            .require_unwithdrawn_grant(&claims, &user, policy)
            .await?;

        // The user's month-to-date requests against its monthly limit (an
        // admin's override, else the tier's), both read in one statement. A
        // breach is a 429 with a retry window, not a 401: "slow down" and
        // "bad credentials" demand opposite client reactions, and the old
        // auth_invalid shape sent rate-limited clients into re-login loops
        // (registre#10). It carries the budget that refused it, so the
        // refusal renders its numbers too.
        let now = Timestamp::now();
        let usage = self.repos.usage.get_jwt_current_usage(user_id).await?;
        let budget = calculate_jwt_rate_limit(&user, usage, now);
        enforce_request_budget(budget, now).map_err(|error| {
            log_budget_refusal(budget, &user_id.to_string(), "monthly_requests", "http");
            Refused::OverBudget {
                budget,
                error,
                caller: user_id,
            }
        })?;
        // Then the grant's own hour, and the headers report the tighter.
        let budget = match &ceiling {
            Some(ceiling) => {
                budget.tighter(self.enforce_grant_budget(user_id, ceiling, now).await?)
            }
            None => budget,
        };

        // Record JWT usage so the *next* request sees an accurate
        // `get_jwt_current_usage` and the rate-limit gate actually fires.
        // Without this write the counter stays at zero across all users and
        // every transport that goes through the JWT calculator (HTTP cookie,
        // Bearer header, `MCP`, and — via `authenticate_channel` — every
        // messaging webhook). Same posture as
        // `services::messaging_ingress::record_channel_usage`.
        // Counted against the grant the ceiling names, which a token without
        // the claim is held to as well.
        let counted_grant = ceiling.as_ref().map(|c| c.client_grant_id.as_str());
        record_jwt_usage_for_request(&self.repos, user_id, counted_grant, "http:jwt", "AUTH").await;
        self.note_activity(&user).await;

        Ok(Admitted {
            auth: AuthResult {
                user_id,
                auth_method: AuthMethod::JwtToken {
                    tier: format!("{:?}", user.tier).to_lowercase(),
                    impersonation,
                },
                active_tenant_id,
                scopes,
                client_id: claims.client_id,
                grant_id: claims.grant_id,
                client_grant_id: claims.client_grant_id,
                session_family: claims.session_family,
                ceiling,
            },
            budget,
        })
    }

    /// The account a JWT presented as `credential` acts for, when it exists
    /// and may be served.
    ///
    /// # Errors
    /// `NotFound` for a deleted account, the admission gate's refusal for one
    /// that is pending, suspended or, for a gated credential, has no legal
    /// acceptance in force; a database error when it cannot be read.
    async fn standing_account(&self, user_id: Uuid, credential: Credential) -> AppResult<User> {
        // SECURITY: Global lookup — JWT validation, no tenant context yet
        let user = self
            .repos
            .users
            .get_global(user_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("User {user_id}")))?;

        // SECURITY: Enforce account status on every API request.
        // Login endpoints let pending users authenticate (so the frontend can show
        // the "pending approval" page), but API routes must not serve data.
        // Same gate runs in services::messaging_ingress so Telegram / WhatsApp /
        // Discord / Slack / Messenger channel traffic can't bypass approval.
        self.admit_owner(&user, credential).await?;
        Ok(user)
    }

    /// Get reference to the auth manager for testing purposes
    #[must_use]
    pub const fn auth_manager(&self) -> &AuthManager {
        &self.auth_manager
    }

    /// Record that `user` is using Dravr.
    ///
    /// `users.last_active` is how the admin "last seen" views and the Strava
    /// seat reclaimer tell an athlete who uses Dravr from one who left, and an
    /// athlete who only reaches it through an MCP client (a Claude or
    /// `ChatGPT` connector's `OAuth2` token, or an API key) never logs in again, so
    /// every request authenticated here is activity. The row is written only
    /// once the value this authentication already read is older than
    /// [`LAST_ACTIVE_REFRESH_MINUTES`]. Best-effort, like the usage row: a
    /// failed write is logged and the request proceeds.
    async fn note_activity(&self, user: &User) {
        if Timestamp::now() - user.last_active < Elapsed::minutes(LAST_ACTIVE_REFRESH_MINUTES) {
            return;
        }
        if let Err(e) = self.repos.users.update_last_active(user.id).await {
            warn!(
                user_id = %user.id,
                error = %e,
                "Failed to update last_active on an authenticated request (activity tracking impacted)"
            );
        }
    }
}

/// Record a `JwtUsage` row for a successful JWT/cookie authentication.
///
/// [`calculate_jwt_rate_limit`] is fed by
/// `repos.usage.get_jwt_current_usage`; without a paired write the counter
/// stays at zero and the rate-limit gate never fires across any transport
/// that uses this calculator (HTTP cookie, Bearer header, `MCP`, and — via
/// [`McpAuthMiddleware::authenticate_channel`] — every messaging webhook).
///
/// `client_grant_id` names the consent grant a delegated token was admitted
/// under, whose hourly budget counts the row; `None` for every other request.
///
/// `endpoint` is rendered like `http:jwt` / `messaging:telegram` so admin
/// usage reports can disaggregate by transport. `status_code = 200`
/// reflects the auth result, not the eventual handler outcome — the rate-
/// limit policy intentionally counts all authenticated requests, including
/// those that go on to fail downstream.
///
/// Best-effort: a write failure is logged but does not block the request.
/// The symmetry partner on the messaging side is
/// `services::messaging_ingress::record_channel_usage`.
pub async fn record_jwt_usage_for_request(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    client_grant_id: Option<&str>,
    endpoint: &str,
    method: &str,
) {
    let usage = JwtUsage {
        id: None,
        user_id,
        timestamp: Timestamp::now(),
        endpoint: endpoint.to_owned(),
        method: method.to_owned(),
        status_code: 200,
        response_time_ms: None,
        request_size_bytes: None,
        response_size_bytes: None,
        ip_address: None,
        user_agent: None,
        client_grant_id: client_grant_id.map(str::to_owned),
    };

    if let Err(e) = repos.usage.record_jwt_usage(&usage).await {
        warn!(
            user_id = %user_id,
            endpoint = %endpoint,
            error = %e,
            "Failed to record jwt_usage (rate limiting counter impacted)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::constants::service_names::{MCP, PIERRE_MCP_SERVER};

    /// Claims naming `sub` and, when given, `client_id`; the rest is inert.
    fn claims(sub: &str, client_id: Option<&str>) -> Claims {
        Claims {
            sub: sub.to_owned(),
            email: "athlete@example.com".to_owned(),
            iat: 0,
            exp: 0,
            iss: PIERRE_MCP_SERVER.to_owned(),
            jti: "jti-1".to_owned(),
            aud: MCP.to_owned(),
            active_tenant_id: None,
            impersonator_id: None,
            impersonation_session_id: None,
            scope: String::new(),
            client_id: client_id.map(str::to_owned),
            grant_id: None,
            client_grant_id: None,
            session_family: None,
            cnf: None,
        }
    }

    #[test]
    fn a_user_token_acts_for_its_subject_whichever_client_holds_it() {
        let user = Uuid::new_v4();
        let subject = user.to_string();

        assert_eq!(token_user_id(&claims(&subject, None)).unwrap(), user);
        assert_eq!(
            token_user_id(&claims(&subject, Some("dravr-mobile"))).unwrap(),
            user
        );
    }

    #[test]
    fn a_client_credentials_token_is_never_read_as_a_user() {
        assert!(token_user_id(&claims("a2a_client_1", Some("a2a_client_1"))).is_err());

        // The claims' shape decides, not the id's form: a client id that
        // would parse as a UUID is still refused rather than looked up.
        let uuid_shaped = Uuid::new_v4().to_string();
        assert!(token_user_id(&claims(&uuid_shaped, Some(&uuid_shaped))).is_err());
    }
}
