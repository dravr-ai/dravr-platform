// ABOUTME: The REST doors over a request's headers: the web session cookie first, then the Authorization header
// ABOUTME: An account refused for its state on the cookie is answered as such; owing-terms routes pass the legal gate, plan routes a pending account
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use pierre_auth::auth::AuthResult;
use pierre_auth::security::cookies::{auth_cookie_name, get_cookie_value};
use pierre_core::errors::AppResult;
use tracing::field::Empty;
use tracing::{debug, info};

use super::dpop_binding::Presented;
use super::outcome::settle;
use super::{record_authenticated, GrantPolicy, McpAuthMiddleware};

impl McpAuthMiddleware {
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
    /// - The account is pending, suspended or owes the legal acceptance (403
    ///   `AccountPending`, `AccountSuspended`, `LegalAcceptanceRequired`)
    /// - JWT token validation fails
    /// - API key validation fails
    /// - Database queries fail
    /// - Rate limit calculations fail
    /// - User lookup fails
    pub async fn authenticate_request_with_headers(
        &self,
        headers: &HeaderMap,
    ) -> AppResult<AuthResult> {
        self.authenticate_headers(headers, GrantPolicy::DirectOnly)
            .await
    }

    /// [`Self::authenticate_request_with_headers`] on a route an owing account
    /// must still reach.
    ///
    /// An account that owes the legal acceptance reaches it with its session:
    /// reading the session, which carries `legal`, its data rights (export,
    /// deletion, access requests), its language, what it takes back (its
    /// analytics consent, an application's access, a chat channel, a
    /// provider consent or connection), and leaving.
    /// Its status is still enforced, and an API key is still gated: only a
    /// first-party session is exempt.
    ///
    /// # Errors
    ///
    /// As [`Self::authenticate_request_with_headers`], less the legal refusal
    /// of a session.
    pub async fn authenticate_request_owing_terms(
        &self,
        headers: &HeaderMap,
    ) -> AppResult<AuthResult> {
        self.authenticate_headers(headers, GrantPolicy::DirectOwingTerms)
            .await
    }

    /// [`Self::authenticate_request`] on a route an owing account must still
    /// reach, as [`Self::authenticate_request_owing_terms`].
    ///
    /// # Errors
    ///
    /// As [`Self::authenticate_request`], less the legal refusal of a session.
    pub async fn authenticate_request_value_owing_terms(
        &self,
        auth_header: Option<&str>,
    ) -> AppResult<AuthResult> {
        self.authenticate_header(auth_header, GrantPolicy::DirectOwingTerms, None)
            .await
            .map_err(|refusal| refusal.error)
    }

    /// [`Self::authenticate_request`] on a route an account still awaiting
    /// approval must reach: choosing its plan, paying for one, reading the
    /// subscription it paid for.
    ///
    /// An active account is admitted as on [`Self::authenticate_request`], its
    /// API key included. A pending one only with its own session, once the
    /// legal gate in force passes it, or under an admin's support session; its
    /// API key is still refused. A suspended account is refused as everywhere.
    ///
    /// # Errors
    ///
    /// As [`Self::authenticate_request`], less the pending refusal of a
    /// session.
    pub async fn authenticate_request_value_any_approval(
        &self,
        auth_header: Option<&str>,
    ) -> AppResult<AuthResult> {
        self.authenticate_header(auth_header, GrantPolicy::DirectAwaitingApproval, None)
            .await
            .map_err(|refusal| refusal.error)
    }

    /// The web session cookie under `policy`, then the `Authorization` header.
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
    async fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        policy: GrantPolicy<'_>,
    ) -> AppResult<AuthResult> {
        if let Some(jwt_token) = get_cookie_value(headers, &auth_cookie_name()) {
            debug!("Found JWT in httpOnly cookie, attempting authentication");
            tracing::Span::current().record("auth_method", "JWT_COOKIE");
            match self
                .authenticate_jwt_token(&jwt_token, policy, Presented::BEARER)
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
                // A spent budget, an account refused for its state or a
                // server fault, on the only credential presented, is the
                // answer: falling through
                // would turn it into "missing authorization header", a 401
                // that signs the web app out of a good session.
                Err(refused) if refused.answers_alone() && !headers.contains_key(AUTHORIZATION) => {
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

        let auth_header = headers.get(AUTHORIZATION).and_then(|h| h.to_str().ok());
        self.authenticate_header(auth_header, policy, None)
            .await
            .map_err(|refusal| refusal.error)
    }
}
