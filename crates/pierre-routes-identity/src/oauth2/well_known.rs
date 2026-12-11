// ABOUTME: The OAuth 2.0 discovery documents — authorization server metadata (RFC 8414) and protected resource metadata (RFC 9728)
// ABOUTME: Names the issuer's endpoints, and the MCP or A2A resource identifier of the origin the client dialed
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pierre_auth::auth::PDPP_TOKEN_KINDS;
use pierre_auth::config;
use pierre_auth::dpop;
use pierre_auth::oauth2_server::authorization_details::{
    AGENT_WRITE_TYPE, AUTHORIZATION_DETAILS_TYPES,
};
use pierre_core::permissions::scopes::OAuthScope;
use tokio::task::spawn_blocking;

use super::{OAuth2Context, OAuth2Routes};

/// The dialed authority a request carries, read by [`config::dialed_host`].
fn dialed_host(headers: &HeaderMap) -> Option<&str> {
    config::dialed_host(|name| headers.get(name).and_then(|value| value.to_str().ok()))
}

impl OAuth2Routes {
    /// `OpenAI`'s domain verification for the `ChatGPT` app: the token its
    /// portal issued, as plain text, or 404 while none is configured
    /// (`OPENAI_APPS_CHALLENGE_TOKEN`). It does no async work, so the route
    /// wraps it in [`std::future::ready`].
    pub(super) fn openai_apps_challenge(context: &OAuth2Context) -> Response {
        context.config.openai_apps_challenge.as_ref().map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |token| {
                (
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    token.clone(),
                )
                    .into_response()
            },
        )
    }

    /// Handle OAuth 2.0 discovery (RFC 8414)
    pub(super) async fn handle_discovery(
        State(context): State<OAuth2Context>,
    ) -> Json<serde_json::Value> {
        let issuer_url = context.config.issuer_url.clone();
        // An agent-write detail is listed only while it is offered: until
        // the catalogue words its consent, it is refused.
        let agent_write_offered = super::picker::agent_write_offered(&context.strings);
        let detail_types: Vec<&str> = AUTHORIZATION_DETAILS_TYPES
            .into_iter()
            .filter(|kind| agent_write_offered || *kind != AGENT_WRITE_TYPE)
            .collect();

        // Use spawn_blocking for JSON serialization (CPU-bound operation)
        let discovery_json = spawn_blocking(move || {
            serde_json::json!({
                "issuer": issuer_url,
                "authorization_endpoint": format!("{issuer_url}/oauth2/authorize"),
                "token_endpoint": format!("{issuer_url}/oauth2/token"),
                "registration_endpoint": format!("{issuer_url}/oauth2/register"),
                "jwks_uri": format!("{issuer_url}/.well-known/jwks.json"),
                "grant_types_supported": ["authorization_code", "client_credentials", "refresh_token"],
                "response_types_supported": ["code"],
                "revocation_endpoint": format!("{issuer_url}/oauth2/revoke"),
                // RFC 9126: a client may push its request first; none has to.
                "pushed_authorization_request_endpoint": format!("{issuer_url}/oauth2/par"),
                "require_pushed_authorization_requests": false,
                // RFC 7662: for the resource servers named in
                // OAUTH2_INTROSPECTION_CLIENTS, which authenticate with a secret.
                "introspection_endpoint": format!("{issuer_url}/oauth2/introspect"),
                "introspection_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
                "token_endpoint_auth_methods_supported": ["none", "client_secret_basic", "client_secret_post"],
                "scopes_supported": OAuthScope::advertised_as_str(),
                "response_modes_supported": ["query"],
                "code_challenge_methods_supported": ["S256"],
                // RFC 9207: every authorization response carries `iss`.
                "authorization_response_iss_parameter_supported": true,
                // OAuth Client ID Metadata Documents: an https URL `client_id`
                // is fetched and validated instead of registered.
                "client_id_metadata_document_supported": true,
                // RFC 9396: the detail types this server resolves.
                "authorization_details_types_supported": detail_types,
                // RFC 9449 §5.1: the token endpoint binds to a DPoP proof.
                "dpop_signing_alg_values_supported": dpop::signing_algorithms()
            })
        })
        .await
        .unwrap_or_else(|_| {
            serde_json::json!({
                "error": "internal_error",
                "error_description": "Failed to generate discovery document"
            })
        });

        Json(discovery_json)
    }

    /// Handle OAuth 2.0 Protected Resource Metadata discovery (RFC 9728) at the
    /// root well-known path.
    ///
    /// The MCP authorization spec requires a protected MCP server to act as an OAuth 2.1 resource
    /// server publishing this document, so a client can find the authorization server after a 401.
    /// This is the document a client connected before the resource carried a path fetched, so its
    /// `resource` stays the bare origin of the host the client dialed
    /// (`OAuth2ServerConfig::mcp_root_resource_for_host`), an identifier whose tokens are still
    /// accepted. `/mcp` 401s point at the path-suffixed document instead
    /// ([`Self::handle_protected_resource_metadata_at`]). `authorization_servers` names the
    /// issuer, which may be another host. The identifier is a `resource` parameter the authorize
    /// and token endpoints accept (RFC 8707), and the audience of the tokens they bind to it.
    pub(super) async fn handle_protected_resource_metadata(
        State(context): State<OAuth2Context>,
        headers: HeaderMap,
    ) -> Json<serde_json::Value> {
        let resource_url = context
            .config
            .mcp_root_resource_for_host(dialed_host(&headers))
            .to_owned();
        Self::protected_resource_document(&context, resource_url).await
    }

    /// Handle the path-suffixed Protected Resource Metadata (RFC 9728 §3.1):
    /// `/.well-known/oauth-protected-resource/mcp` describes the resource
    /// `https://<dialed host>/mcp`, the identifier a client given the URL
    /// `https://<dialed host>/mcp` compares `resource` to, and
    /// `/.well-known/oauth-protected-resource/a2a` the resource an A2A 401
    /// points at. A path this server publishes no resource under is a 404.
    pub(super) async fn handle_protected_resource_metadata_at(
        State(context): State<OAuth2Context>,
        Path(path): Path<String>,
        headers: HeaderMap,
    ) -> Response {
        let Some(resource_url) = context
            .config
            .protected_resource_at(dialed_host(&headers), &path)
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        Self::protected_resource_document(&context, resource_url)
            .await
            .into_response()
    }

    /// The RFC 9728 document of the resource `resource_url`, served by the
    /// authorization server `context` names.
    async fn protected_resource_document(
        context: &OAuth2Context,
        resource_url: String,
    ) -> Json<serde_json::Value> {
        let issuer_url = context.config.issuer_url.clone();
        let agent_write_base = context.config.agent_write_resource_url();

        // Use spawn_blocking for JSON serialization (CPU-bound operation)
        let metadata_json = spawn_blocking(move || {
            serde_json::json!({
                "resource": resource_url,
                "authorization_servers": [issuer_url],
                "jwks_uri": format!("{issuer_url}/.well-known/jwks.json"),
                "scopes_supported": OAuthScope::advertised_as_str(),
                "bearer_methods_supported": ["header"],
                // RFC 9728 §2 / RFC 9449: a key-bound token is presented with
                // a DPoP proof; unbound Bearer tokens are still accepted.
                "dpop_signing_alg_values_supported": dpop::signing_algorithms(),
                "dpop_bound_access_tokens_required": false,
                // Owl PDPP §5.1: the kinds of token this resource serves.
                "pdpp_token_kinds_supported": PDPP_TOKEN_KINDS,
                // Owl PDPP §5.3: where an agent-write token proposes records.
                "health_agent_write_base": agent_write_base
            })
        })
        .await
        .unwrap_or_else(|_| {
            serde_json::json!({
                "error": "internal_error",
                "error_description": "Failed to generate protected resource metadata"
            })
        });

        Json(metadata_json)
    }
}
