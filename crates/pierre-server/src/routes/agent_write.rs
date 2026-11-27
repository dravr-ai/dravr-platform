// ABOUTME: Binding A's endpoint, POST /api/agent-write/v0/records: an outside client proposes records for the athlete's review
// ABOUTME: Only an agent_write token proven by DPoP is admitted; 202 {pending_ids}, 400 schema violation, 403, 429

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `POST {health_agent_write_base}/records`.
//!
//! Owl PDPP §5.3; carnet#1544, plan revision 21 §21.6.
//!
//! The body is `{target_stream, records[]}`. The request is admitted by
//! [`McpAuthMiddleware::authenticate_agent_write_request`]: an `agent_write`
//! token bound to this resource, under `DPoP`, naming a live grant. The
//! records are checked, counted and stored by
//! [`pierre_services::agent_writes::propose`]; nothing is stored on any
//! refusal, and nothing stored is read by anyone until the athlete confirms
//! it.
//!
//! - `202 {pending_ids}`: each record's keyed id, a resend's the stored one;
//! - `400 health_write_schema_violation {index, field, reason}`;
//! - `403 stream_not_granted` for a stream the grant does not target;
//! - `429` with `Retry-After` when the grant's day or hour is spent;
//! - `401` (with a `DPoP` challenge) or `403 token_kind_unauthorized` for a
//!   credential the endpoint does not take.
//!
//! [`McpAuthMiddleware::authenticate_agent_write_request`]: pierre_middleware::McpAuthMiddleware::authenticate_agent_write_request

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::header::{AUTHORIZATION, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use dravr_tronc::mcp::protocol::JsonRpcRequest;
use pierre_auth::dpop::dpop_challenge;
use pierre_middleware::dpop_request::{dialed_uri, dpop_context, PresentedCall};
use pierre_middleware::AgentWriteAdmission;
use pierre_services::agent_writes::{propose, Proposal, ProposalGrant, ProposalRefusal};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::mcp::resources::ServerContext;

/// The body of a proposal.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalBody {
    target_stream: String,
    records: Vec<Value>,
}

/// The agent-write routes.
pub fn agent_write_routes() -> Router<Arc<ServerContext>> {
    // AGENT_WRITE_RESOURCE_PATH + "/records", spelled out for the route scan.
    Router::new().route("/api/agent-write/v0/records", post(post_records))
}

/// A JSON error body with `status`.
fn refusal(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// A 400 schema violation.
fn schema_violation(index: Option<usize>, field: &str, reason: &str) -> Response {
    refusal(
        StatusCode::BAD_REQUEST,
        json!({
            "error": "health_write_schema_violation",
            "index": index,
            "field": field,
            "reason": reason,
        }),
    )
}

/// Admit the request: the agent-write resource's door, with its proof.
async fn admit(
    resources: &ServerContext,
    headers: &HeaderMap,
    path: &str,
) -> Result<AgentWriteAdmission, Box<Response>> {
    let config = &resources.common.config.oauth2_server;
    let mut request = JsonRpcRequest::notification("agent_write", None);
    PresentedCall::from_http(headers, "POST", path).attach(&mut request);
    let htu = dialed_uri(&request, config, path);
    let dpop = dpop_context(&request, htu.as_deref());
    let identifiers = config.agent_write_resources();
    let audiences: Vec<&str> = identifiers.iter().map(String::as_str).collect();
    let auth_header = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok());
    resources
        .auth
        .auth_middleware
        .authenticate_agent_write_request(auth_header, &audiences, Some(&dpop))
        .await
        .map_err(|refused| {
            let challenge = refused.dpop_error.map(|code| dpop_challenge(Some(code)));
            let mut response = refused.error.into_response();
            if let Some(value) = challenge.and_then(|c| HeaderValue::from_str(&c).ok()) {
                response.headers_mut().insert(WWW_AUTHENTICATE, value);
            }
            Box::new(response)
        })
}

async fn post_records(
    State(resources): State<Arc<ServerContext>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let admitted = match admit(&resources, &headers, uri.path()).await {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    let body: ProposalBody = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return schema_violation(None, "", "type"),
    };
    let now = Timestamp::now();
    let grant = ProposalGrant {
        tenant_id: &admitted.tenant_id,
        user_id: admitted.user_id,
        client_id: &admitted.client_id,
        client_grant_id: &admitted.client_grant_id,
        detail: &admitted.detail,
    };
    let proposal = Proposal {
        target_stream: &body.target_stream,
        records: &body.records,
        today: admitted.today(now),
        now,
    };
    let repos = &resources.common.repos;
    match propose(
        repos.agent_written_records.as_ref(),
        repos.usage_counters.as_ref(),
        resources.common.originals.keyed(),
        grant,
        &proposal,
    )
    .await
    {
        Ok(pending_ids) => (
            StatusCode::ACCEPTED,
            Json(json!({ "pending_ids": pending_ids })),
        )
            .into_response(),
        Err(ProposalRefusal::StreamNotGranted(stream)) => refusal(
            StatusCode::FORBIDDEN,
            json!({ "error": "stream_not_granted", "target_stream": stream }),
        ),
        Err(ProposalRefusal::Schema {
            index,
            field,
            reason,
        }) => schema_violation(index, &field, reason),
        Err(ProposalRefusal::OverDailyCap { retry_after_secs }) => {
            let mut response = refusal(
                StatusCode::TOO_MANY_REQUESTS,
                json!({ "error": "records_per_day_exceeded" }),
            );
            if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                response.headers_mut().insert(RETRY_AFTER, value);
            }
            response
        }
        Err(ProposalRefusal::Server(error)) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use pierre_auth::oauth2_server::authorization_details::AGENT_WRITE_RESOURCE_PATH;

    #[test]
    fn the_route_sits_under_the_agent_write_resource() {
        assert_eq!(
            format!("{AGENT_WRITE_RESOURCE_PATH}/records"),
            "/api/agent-write/v0/records",
            "bug: the route left the resource the PRM publishes"
        );
    }
}
