// ABOUTME: The athlete's review of what outside clients proposed: list by state, confirm or reject pending records
// ABOUTME: First-party only, as health records are: a delegated token, an MCP token or an API key is refused (carnet#1544)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Agent proposals.
//!
//! Owl Data Model §2.5, §10; carnet#1544, plan revision 21 §21.8.
//!
//! - `GET /api/me/agent-proposals?state=pending|confirmed|rejected&limit` —
//!   the athlete's agent-written records in one state, newest first, each
//!   naming the client by its registered name, never one it sent;
//! - `POST /api/me/agent-proposals/review {ids[], decision}` — owl's review
//!   payload: each id that is the athlete's and still pending is decided
//!   once, `confirm` or `reject`; the answer names the ids decided.
//!
//! Confirming needs no fresh sign-in: the fresh sign-in guards approving the
//! grant, not the athlete deciding on their own records.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::Timestamp;
use pierre_auth::oauth2_server::authorization_details::STREAM_NAME_PREFIX;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::TenantId;
use pierre_database::repositories::{AgentReviewState, MAX_AGENT_RECORDS_PAGE};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::{resolve_tenant_in, tenant::require, TenantMode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcp::resources::ServerContext;
use crate::routes::own_screens::served_to_outside_client;

/// The most ids one review decides.
const MAX_REVIEW_IDS: usize = 200;

/// The page a list returns when none is asked for.
const DEFAULT_PAGE: u32 = 100;

/// The query of `GET /api/me/agent-proposals`.
#[derive(Debug, Deserialize)]
pub struct ProposalsQuery {
    /// `pending` (the default), `confirmed` or `rejected`, as `?state=`.
    #[serde(rename = "state")]
    pub review_state: Option<String>,
    /// At most this many records, 1 to 200.
    pub limit: Option<u32>,
}

/// One proposed record, as the athlete reviews it.
#[derive(Debug, Serialize)]
pub struct ProposalView {
    /// The record's keyed id.
    pub id: String,
    /// owl's stream name, with its `health.vault.` prefix.
    pub stream: String,
    /// The proposed row.
    pub fields: Value,
    /// The row's time.
    pub effective_at: Option<Timestamp>,
    /// The stream's tier.
    pub tier: String,
    /// `pending`, `confirmed` or `rejected`.
    pub review_state: String,
    /// When it was proposed.
    pub created_at: Timestamp,
    /// When the athlete decided it.
    pub decided_at: Option<Timestamp>,
    /// The client that proposed it.
    pub client_id: String,
    /// The client's registered name; `None` once the client is deleted.
    pub proposed_by: Option<String>,
    /// Whether the grant it was proposed under is still live.
    pub grant_live: bool,
}

/// The body of `GET /api/me/agent-proposals`.
#[derive(Debug, Serialize)]
pub struct ProposalList {
    /// The records, newest first.
    pub records: Vec<ProposalView>,
}

/// The body of `POST /api/me/agent-proposals/review`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewBody {
    /// The records to decide.
    pub ids: Vec<String>,
    /// `confirm` or `reject`.
    pub decision: String,
}

/// The answer of `POST /api/me/agent-proposals/review`.
#[derive(Debug, Serialize)]
pub struct ReviewAnswer {
    /// The ids decided now; one already decided, or not the athlete's, is
    /// left out.
    pub decided: Vec<String>,
    /// The state they moved to.
    pub review_state: &'static str,
}

/// The agent-proposal routes.
pub fn agent_proposal_routes() -> Router<Arc<ServerContext>> {
    Router::new()
        .route("/api/me/agent-proposals", get(get_proposals))
        .route("/api/me/agent-proposals/review", post(post_review))
}

/// The caller's tenant, refusing an outside credential.
async fn own_tenant(resources: &ServerContext, auth: &AuthenticatedUser) -> AppResult<TenantId> {
    if served_to_outside_client(auth) {
        return Err(AppError::new(
            ErrorCode::PermissionDenied,
            "Agent proposals are reviewed by the athlete in Dravr, never by an outside app.",
        ));
    }
    let tenants = resources.common.repos.tenants.as_ref();
    require(resolve_tenant_in(tenants, auth, TenantMode::Required).await?)
}

async fn get_proposals(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Query(query): Query<ProposalsQuery>,
) -> AppResult<Json<ProposalList>> {
    let tenant_id = own_tenant(&resources, &auth).await?.to_string();
    let state = match query.review_state.as_deref() {
        None => AgentReviewState::Pending,
        Some(state) => AgentReviewState::parse(state).ok_or_else(|| {
            AppError::invalid_input("state must be pending, confirmed or rejected")
        })?,
    };
    let limit = query
        .limit
        .unwrap_or(DEFAULT_PAGE)
        .clamp(1, MAX_AGENT_RECORDS_PAGE);
    let repos = &resources.common.repos;
    let stored = repos
        .agent_written_records
        .list_agent_records(&tenant_id, auth.user_id, state, limit)
        .await?;
    let user = auth.user_id.to_string();
    let now = Timestamp::now();
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    let mut live: HashMap<String, bool> = HashMap::new();
    let mut records = Vec::with_capacity(stored.len());
    for record in stored {
        if !names.contains_key(&record.client_id) {
            let name = repos
                .oauth2_server
                .get_client(&record.client_id)
                .await?
                .and_then(|client| client.client_name);
            names.insert(record.client_id.clone(), name);
        }
        if !live.contains_key(&record.client_grant_id) {
            let grant = repos
                .oauth2_server
                .get_client_grant(&record.client_grant_id, &user, &tenant_id)
                .await?;
            let is_live = grant.is_some_and(|grant| {
                grant.revoked_at.is_none()
                    && grant.expires_at.is_none_or(|expires_at| now < expires_at)
            });
            live.insert(record.client_grant_id.clone(), is_live);
        }
        records.push(ProposalView {
            fields: serde_json::from_str(&record.fields)
                .map_err(|e| AppError::internal(format!("agent record {}: {e}", record.id)))?,
            stream: format!("{}{}", STREAM_NAME_PREFIX, record.stream),
            proposed_by: names.get(&record.client_id).cloned().flatten(),
            grant_live: live.get(&record.client_grant_id).copied().unwrap_or(false),
            id: record.id,
            effective_at: record.effective_at,
            tier: record.tier,
            review_state: record.review_state,
            created_at: record.created_at,
            decided_at: record.decided_at,
            client_id: record.client_id,
        });
    }
    Ok(Json(ProposalList { records }))
}

async fn post_review(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(body): Json<ReviewBody>,
) -> AppResult<Json<ReviewAnswer>> {
    let tenant_id = own_tenant(&resources, &auth).await?.to_string();
    let decision = match body.decision.as_str() {
        "confirm" => AgentReviewState::Confirmed,
        "reject" => AgentReviewState::Rejected,
        _ => {
            return Err(AppError::invalid_input(
                "decision must be confirm or reject",
            ))
        }
    };
    if body.ids.is_empty() || body.ids.len() > MAX_REVIEW_IDS {
        return Err(AppError::invalid_input(format!(
            "ids must name 1 to {MAX_REVIEW_IDS} records"
        )));
    }
    let decided = resources
        .common
        .repos
        .agent_written_records
        .decide_agent_records(
            &tenant_id,
            auth.user_id,
            &body.ids,
            decision,
            Timestamp::now(),
        )
        .await?;
    Ok(Json(ReviewAnswer {
        decided,
        review_state: decision.as_str(),
    }))
}
