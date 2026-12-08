// ABOUTME: Mints the self-grant session tokens: the first-party apps' sessions and the hosted login's sign-in
// ABOUTME: Each names the app it was signed in to and, for a device holding a refresh token, its sign-in family
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Self-grant session tokens, split from [`super`] for its size.

use dravr_tronc::dates::{Elapsed, Timestamp};
use jsonwebtoken::{encode, Algorithm, Header};
use pierre_core::constants::service_names::{MCP, OAUTH2_AUTHORIZE, PIERRE_MCP_SERVER};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::User;
use uuid::Uuid;

use super::{AuthManager, Claims};
use crate::admin::jwks::JwksManager;
use crate::oauth2_server::first_party::names_third_party;

/// What one self-grant session token is minted for, beside its user and
/// tenant.
#[derive(Clone, Copy)]
struct SessionOf<'mint> {
    /// The audience it is addressed to.
    audience: &'mint str,
    /// The first-party app it was signed in to, if any.
    client_id: Option<&'mint str>,
    /// The refresh-token family its device holds, if any
    /// ([`Claims::session_family`]).
    family: Option<&'mint str>,
    /// When the athlete signed in, recorded on the hosted login's audience
    /// only.
    auth_time: Option<i64>,
}

impl AuthManager {
    /// Generate a `JWT` token for a user with RS256 asymmetric signing
    ///
    /// # Arguments
    /// * `user` - The user to generate a token for
    /// * `jwks_manager` - JWKS manager for signing
    /// * `active_tenant_id` - Optional active tenant ID for this session
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - JWT encoding fails due to invalid claims
    /// - System time is unavailable for timestamp generation
    /// - JWKS manager has no active key
    pub fn generate_token(&self, user: &User, jwks_manager: &JwksManager) -> AppResult<String> {
        self.generate_token_with_tenant(user, jwks_manager, None)
    }

    /// Generate a `JWT` token for a user with a specific active tenant
    ///
    /// # Arguments
    /// * `user` - The user to generate a token for
    /// * `jwks_manager` - JWKS manager for signing
    /// * `active_tenant_id` - The tenant ID to set as active for this session
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - JWT encoding fails due to invalid claims
    /// - System time is unavailable for timestamp generation
    /// - JWKS manager has no active key
    pub fn generate_token_with_tenant(
        &self,
        user: &User,
        jwks_manager: &JwksManager,
        active_tenant_id: Option<String>,
    ) -> AppResult<String> {
        self.generate_session_for(
            user,
            jwks_manager,
            active_tenant_id,
            SessionOf {
                audience: MCP,
                client_id: None,
                family: None,
                auth_time: None,
            },
        )
    }

    /// [`Self::generate_token_with_tenant`] for a session a client signed in
    /// to: `client_id` is the first-party app that redeemed the code, or, on
    /// a refresh or restore, the client the session named; `session_family`
    /// the refresh-token family the session's device holds, carried as
    /// [`Claims::session_family`].
    ///
    /// # Errors
    ///
    /// As [`Self::generate_token_with_tenant`], and when `client_id` names a
    /// client that is not one of Dravr's own apps: a session holds every
    /// scope, and a token naming a third party is that party's delegation.
    pub fn generate_client_session_token(
        &self,
        user: &User,
        jwks_manager: &JwksManager,
        active_tenant_id: Option<String>,
        client_id: Option<&str>,
        session_family: Option<&str>,
    ) -> AppResult<String> {
        self.generate_session_for(
            user,
            jwks_manager,
            active_tenant_id,
            SessionOf {
                audience: MCP,
                client_id,
                family: session_family,
                auth_time: None,
            },
        )
    }

    /// Generate the authorization server's own sign-in token: the one the
    /// `/oauth2/login` form and its Google sign-in set in the
    /// `pierre_session` cookie (carnet#787).
    ///
    /// It carries the self grant, because the consent screen it signs in
    /// approves new grants, but its audience is [`OAUTH2_AUTHORIZE`], which
    /// only [`Self::validate_authorization_session_token`] accepts. A script
    /// that signs in through the hosted login form and lifts the cookie
    /// holds a token chat, REST, MCP and A2A all refuse, rather than a
    /// first-party session.
    ///
    /// # Errors
    ///
    /// As [`Self::generate_token_with_tenant`].
    pub fn generate_authorization_session_token(
        &self,
        user: &User,
        jwks_manager: &JwksManager,
        active_tenant_id: Option<String>,
    ) -> AppResult<String> {
        self.generate_authorization_session_token_at(
            user,
            jwks_manager,
            active_tenant_id,
            Some(Timestamp::now().epoch_seconds()),
        )
    }

    /// [`Self::generate_authorization_session_token`] recording `auth_time`
    /// (Unix seconds) as when the athlete authenticated, or no sign-in time
    /// when `None`.
    ///
    /// A federated sign-in passes the upstream provider's own authentication
    /// time, never the time its callback ran: a step-up reads `auth_time` as
    /// proof of a fresh sign-in, and an upstream session of any age would
    /// otherwise pass for one.
    ///
    /// # Errors
    ///
    /// As [`Self::generate_token_with_tenant`].
    pub fn generate_authorization_session_token_at(
        &self,
        user: &User,
        jwks_manager: &JwksManager,
        active_tenant_id: Option<String>,
        auth_time: Option<i64>,
    ) -> AppResult<String> {
        self.generate_session_for(
            user,
            jwks_manager,
            active_tenant_id,
            SessionOf {
                audience: OAUTH2_AUTHORIZE,
                client_id: None,
                family: None,
                auth_time,
            },
        )
    }

    /// Mint a self-grant session token for `user` addressed to `audience`,
    /// naming the client it was signed in to, if any, and recording
    /// `auth_time` on the hosted login's audience only.
    ///
    /// Refuses a third-party `client_id` by the rule [`Claims::is_delegated`]
    /// reads a token with, so no token this signs is a delegation holding
    /// the `admin` scope.
    fn generate_session_for(
        &self,
        user: &User,
        jwks_manager: &JwksManager,
        active_tenant_id: Option<String>,
        session: SessionOf<'_>,
    ) -> AppResult<String> {
        let SessionOf {
            audience,
            client_id,
            family,
            auth_time,
        } = session;
        if names_third_party(client_id) {
            return Err(AppError::internal(
                "A session names one of Dravr's own apps or no client",
            ));
        }

        let now = Timestamp::now();
        let expiry = now + Elapsed::hours(self.token_expiry_hours);

        let claims = Claims {
            sub: user.id.to_string(),
            email: user.email.clone(),
            iat: now.epoch_seconds(),
            exp: expiry.epoch_seconds(),
            iss: PIERRE_MCP_SERVER.to_owned(),
            jti: Uuid::new_v4().to_string(),
            scope: Self::session_scope(),
            aud: audience.to_owned(),
            active_tenant_id,
            impersonator_id: None,
            impersonation_session_id: None,
            client_id: client_id.map(str::to_owned),
            grant_id: None,
            client_grant_id: None,
            session_family: family.map(str::to_owned),
            cnf: None,
            // Only the hosted login's sign-in records when it happened: a
            // step-up reads it, and no other session may satisfy one.
            auth_time: auth_time.filter(|_| audience == OAUTH2_AUTHORIZE),
        };

        // Get active RSA key from JWKS manager
        let active_key = jwks_manager.get_active_key()?;
        let encoding_key = active_key.encoding_key()?;

        // Create RS256 header with kid
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(active_key.kid.clone());

        let token = encode(&header, &claims, &encoding_key)
            .map_err(|e| AppError::internal(format!("Failed to encode JWT token: {e}")))?;

        Ok(token)
    }
}
