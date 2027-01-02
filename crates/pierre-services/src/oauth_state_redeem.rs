// ABOUTME: Redeeming an OAuth callback's state — verified server-side, marked used, redirect read from the row
// ABOUTME: Split out of oauth_flow; the only path to a flow's return URL

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The state a callback carries, redeemed once against server-side storage.
//!
//! Kept out of `oauth_flow` so that orchestrator stays within its size budget,
//! and so the one rule of this module sits in one place: a flow's return URL
//! comes from the server-side row its state redeems, never from the state
//! string. The state is opaque (carnet#1873): the URL of a hosted connect
//! start carries the athlete's connect link token, and the state travels in
//! the provider's authorize URL and our callback's request logs. Reading the
//! row only once it redeems also keeps the public callback from being an
//! open redirect (carnet#556).

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use std::fmt;
use tracing::{error, warn};

use crate::oauth_flow::OAuthService;
use crate::oauth_redirects::is_allowed_redirect_url;

/// `scope` when it names a permission: a blank one says as little as none.
pub(crate) fn named_scope(scope: Option<&str>) -> Option<&str> {
    scope.map(str::trim).filter(|scope| !scope.is_empty())
}

/// A callback `state` that [`OAuthService::redeem_state`] verified against
/// server-side storage and marked used.
pub struct ParsedOAuthState {
    pub(crate) user_id: uuid::Uuid,
    /// The flow's return URL, read from its state row and allowlisted
    pub(crate) mobile_redirect_url: Option<String>,
    /// PKCE code verifier recovered from server-side state storage
    pub(crate) pkce_code_verifier: Option<String>,
    /// Tenant ID from the OAuth state, used for tenant-specific credential lookup
    pub(crate) tenant_id: Option<uuid::Uuid>,
    /// Strava shared-app pool member pinned at authorize (`None` = env-default).
    pub(crate) oauth_app_client_id: Option<String>,
    /// The permissions the provider said the athlete left ticked
    /// ([`Self::with_granted_scope`]).
    pub(crate) granted_scope: Option<String>,
}

impl fmt::Debug for ParsedOAuthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedOAuthState")
            .field("user_id", &self.user_id)
            .field("mobile_redirect_url", &self.mobile_redirect_url)
            .field(
                "pkce_code_verifier",
                &self.pkce_code_verifier.as_ref().map(|_| "[REDACTED]"),
            )
            .field("tenant_id", &self.tenant_id)
            .field("oauth_app_client_id", &self.oauth_app_client_id)
            .field("granted_scope", &self.granted_scope)
            .finish()
    }
}

impl ParsedOAuthState {
    /// This flow, with the `scope` its callback carried. Strava names what the
    /// athlete granted there and nowhere else: its token answer has no scope.
    #[must_use]
    pub fn with_granted_scope(mut self, scope: Option<&str>) -> Self {
        self.granted_scope = named_scope(scope).map(str::to_owned);
        self
    }

    /// The mobile redirect URL the flow was started with, already checked
    /// against the redirect allowlist.
    #[must_use]
    pub fn mobile_redirect_url(&self) -> Option<&str> {
        self.mobile_redirect_url.as_deref()
    }

    /// The user the flow was started for.
    #[must_use]
    pub const fn user_id(&self) -> uuid::Uuid {
        self.user_id
    }

    /// The tenant the flow was started in, when the state named one.
    #[must_use]
    pub const fn tenant_id(&self) -> Option<uuid::Uuid> {
        self.tenant_id
    }
}

impl OAuthService {
    /// Redeem a callback's `state`: verify it was issued by this server for
    /// `provider`, is unexpired and unused, and mark it used.
    ///
    /// This is the only way to learn a flow's return URL: it is stored with
    /// the state's row and read back only from a row this call redeemed, so
    /// nobody who builds a state of their own chooses where the callback
    /// redirects (carnet#556).
    ///
    /// # Errors
    /// Returns an error when the provider is unsupported or the state is
    /// unknown, expired, already used, or issued for another provider.
    pub async fn redeem_state(&self, state: &str, provider: &str) -> AppResult<ParsedOAuthState> {
        // Validate provider is supported before consuming state
        self.validate_provider(provider)?;

        // Consume state atomically from database (verifies it was server-issued,
        // not expired, not reused, and matches the expected provider)
        self.consume_and_validate_state(state, provider).await
    }

    /// Consume and validate OAuth state from server-side storage
    ///
    /// Atomically verifies the state was issued by this server, has not expired,
    /// and has not been used before (one-time use). Uses the provider name as the
    /// `client_id` for additional validation that the callback matches the initiated flow.
    ///
    /// The state is an opaque key: the user, tenant, PKCE verifier and return
    /// URL all come from the row it names.
    pub(crate) async fn consume_and_validate_state(
        &self,
        state: &str,
        provider: &str,
    ) -> AppResult<ParsedOAuthState> {
        // Atomically consume the state from database (marks as used, checks expiry)
        let consumed = self
            .data
            .repos()
            .oauth_client_state
            .consume_oauth_client_state(state, provider, Timestamp::now())
            .await
            .map_err(|e| {
                // The lookup failing is an outage, not a bad state: keep the
                // database error so the callback reports it as the server's.
                AppError::database(format!("Failed to consume OAuth state: {e}"))
            })?;

        let client_state = consumed.ok_or_else(|| {
            warn!(
                "OAuth state not found, expired, or already used for provider {}",
                provider
            );
            AppError::auth_invalid("Invalid, expired, or already used OAuth state parameter")
        })?;

        let user_id = client_state.user_id.ok_or_else(|| {
            error!("OAuth state missing user_id for provider {}", provider);
            AppError::auth_invalid("OAuth state missing user identity")
        })?;

        // The return URL the flow was started with, still checked against
        // the allowlist: the configured origins may have changed since.
        let mobile_redirect_url = client_state
            .return_redirect
            .filter(|url| self.is_allowed_return_url(url));

        // PKCE code verifier stored server-side during authorization URL generation
        let pkce_code_verifier = client_state.pkce_code_verifier;

        // Parse tenant_id from the stored OAuth client state for credential lookup
        let tenant_id = client_state
            .tenant_id
            .as_deref()
            .and_then(|tid| uuid::Uuid::parse_str(tid).ok());

        Ok(ParsedOAuthState {
            user_id,
            mobile_redirect_url,
            pkce_code_verifier,
            tenant_id,
            oauth_app_client_id: client_state.oauth_app_client_id,
            granted_scope: None,
        })
    }

    /// Whether a stored return URL is still on the redirect allowlist.
    fn is_allowed_return_url(&self, url: &str) -> bool {
        is_allowed_redirect_url(
            url,
            &self.config().base_url,
            &self.config().security.allowed_mobile_redirect_origins,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::ParsedOAuthState;

    #[test]
    fn a_parsed_oauth_state_never_prints_its_pkce_verifier() {
        let state = ParsedOAuthState {
            user_id: uuid::Uuid::new_v4(),
            mobile_redirect_url: Some("pierre://oauth".to_owned()),
            pkce_code_verifier: Some("sentinel-verifier-7f3a".to_owned()),
            tenant_id: Some(uuid::Uuid::new_v4()),
            oauth_app_client_id: Some("client-1".to_owned()),
            granted_scope: None,
        };
        for printed in [format!("{state:?}"), format!("{state:#?}")] {
            assert!(!printed.contains("sentinel-verifier-7f3a"), "{printed}");
            assert!(printed.contains("[REDACTED]"), "{printed}");
        }
    }
}
