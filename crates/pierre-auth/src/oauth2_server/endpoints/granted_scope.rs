// ABOUTME: The scope an authorization or client-credentials request is granted, inside the client's registration
// ABOUTME: A request naming no scope gets the read-and-write default, narrowed to what the client registered

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::permissions::scopes::{OAuthScope, OFFLINE_ACCESS};

use super::OAuth2AuthorizationServer;
use crate::oauth2_server::models::{OAuth2Client, OAuth2Error};

impl OAuth2AuthorizationServer {
    /// Resolve the scope an authorization request is granted, or refuse it.
    ///
    /// The requested scope, or the default grant when the client named none —
    /// the same default the consent screen shows, so what the athlete approves
    /// is what the code carries. Every name must be in the vocabulary and
    /// delegable, and the whole grant must sit inside what the client
    /// registered.
    pub(super) fn authorized_scope(
        client: &OAuth2Client,
        requested: Option<&str>,
    ) -> Result<String, OAuth2Error> {
        let granted = OAuthScope::requested_grant(requested)
            .map_err(|e| OAuth2Error::invalid_scope(&e.message))?;
        let registered = Self::registered_scope(client);
        // A request that names no scope asks for the default (RFC 6749 §3.3),
        // and the default is narrowed to what the client registered: a client
        // registered read-only keeps signing in, read-only. A scope the client
        // named itself is never narrowed, only refused.
        let named = requested
            .is_some_and(|scope| scope.split_whitespace().any(|name| name != OFFLINE_ACCESS));
        let granted: Vec<OAuthScope> = if named {
            granted
        } else {
            granted
                .into_iter()
                .filter(|scope| registered.contains(scope))
                .collect()
        };
        if let Some(outside) = granted.iter().find(|scope| !registered.contains(scope)) {
            return Err(OAuth2Error::invalid_scope(&format!(
                "Client is not authorized for scope '{outside}'"
            )));
        }
        Ok(OAuthScope::render_granted(&granted))
    }

    /// The scope a client registered.
    ///
    /// Registration persists the default grant when a client asks for none. A
    /// row that holds NULL reads as that same default — the grant the
    /// registration response told the client it had — and never as "no
    /// restriction": an anonymously registered client is not authorized
    /// beyond what it was told.
    pub(super) fn registered_scope(client: &OAuth2Client) -> Vec<OAuthScope> {
        client
            .scope
            .as_deref()
            .map_or_else(OAuthScope::default_grant, OAuthScope::parse_granted)
    }
}
