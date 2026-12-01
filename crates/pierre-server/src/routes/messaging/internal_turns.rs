// ABOUTME: POST /internal/turns/{id}/run — the request Cloud Tasks delivers to run one recorded messaging turn
// ABOUTME: Verifies the task's OIDC token, claims the row in conversation order, runs the turn inside the request
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The turn as a request Cloud Run can see.
//!
//! On GCP a messaging turn is not run by the webhook that received it; the
//! webhook records the turn and enqueues its id, and Cloud Tasks delivers
//! this request. The turn runs inside it, so the instance is processing a
//! request for the turn's whole duration and an idle scaledown never picks
//! it (registre#126). The route is mounted only when the Cloud Tasks runner
//! is in use; everywhere else it does not exist.
//!
//! An in-app chat turn whose athlete hung up is delivered here too
//! (carnet#1352): its row names the surface it was sent from, and it runs
//! through [`crate::routes::chat::run_recorded_chat_turn`]. The watch queued
//! while its stream was live carries `watch: true` and is answered at once
//! while the live run still holds the row, rather than holding one of the
//! queue's dispatch slots for the length of a turn.
//!
//! The answer tells Cloud Tasks what to do next: `200` closes the task —
//! the turn was answered, apologised for, or is already gone; `409` asks for
//! a retry — the row is leased to a run that is still going, an older turn
//! of the same conversation is still on file, or this instance drained
//! mid-turn and handed the row back. Never `429` or `503`: Cloud Tasks
//! throttles the whole queue on those, every tenant included.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::{Extension, Json};
use pierre_core::errors::AppError;
use pierre_core::models::TenantId;
use pierre_database::repositories::{ResumableTurnRepository, ResumableTurnRow, TurnClaim};
use pierre_logging::record_identity;
use serde::Deserialize;
use serde_json::json;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
#[cfg(not(feature = "client-chat"))]
use tracing::warn;
use tracing::{error, info};

use crate::mcp::resources::ServerContext;
#[cfg(feature = "client-chat")]
use crate::routes::chat::run_recorded_chat_turn;
use crate::routes::internal_delivery::verified_runner;
use crate::services::messaging_ingress::resume::run_recorded_turn;
use crate::services::messaging_ingress::TurnClose;
use crate::services::turn_lease::{run_lease, CLAIM_RETRY, MAX_TURN_ATTEMPTS};
use pierre_services::channel_adapters::ChannelAdapterFactory;

/// The body a task carries: the session tenant the row lives under, so the
/// claim runs under the per-tenant filter every statement on the table has.
#[derive(Debug, Deserialize)]
pub struct RunTurnBody {
    /// Session tenant of the recorded turn.
    pub tenant_id: String,
    /// The watch over a live in-app turn: a claim the live run blocks is
    /// answered at once instead of being waited for.
    #[serde(default)]
    pub watch: bool,
}

/// Run one recorded turn inside this request.
///
/// # Errors
///
/// `401` when the bearer token is missing or is not a Google ID token minted
/// for this service's audience on behalf of the turn runner's service
/// account; `404` when the Cloud Tasks runner is not in use.
pub async fn run_turn(
    State(resources): State<Arc<ServerContext>>,
    Extension(adapters): Extension<Arc<dyn ChannelAdapterFactory>>,
    Path(turn_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RunTurnBody>,
) -> Result<impl IntoResponse, AppError> {
    let runner = verified_runner(&resources, &headers, "turn runner").await?;

    let tenant_id = TenantId::parse_str(&body.tenant_id)
        .map_err(|_| AppError::invalid_input("tenant_id is not a tenant id"))?;
    let repo = resources.common.repos.resumable_turns.as_ref();
    let deadline = Instant::now() + runner.claim_wait();
    let drain = resources.common.turns.drain_token();

    let claim = Claim {
        deadline,
        drain: &drain,
        watch: body.watch,
    };
    let row = match claim_for_delivery(repo, tenant_id, &turn_id, &claim).await? {
        Delivery::Run(row) => row,
        Delivery::Answer(status, outcome) => return Ok(answer(status, outcome)),
    };
    // Cloud Tasks authenticates as the runner's service account, not as the
    // athlete, so no auth layer named who this request is for. The claimed row
    // does: the request span, and everything the turn logs beneath it, carry
    // the athlete and the session tenant the conversation lives under.
    record_identity(&row.user_id, Some(tenant_id));
    let close = if row.surface.is_some() {
        run_in_app_turn(&resources, *row).await
    } else {
        run_recorded_turn(&resources, adapters.as_ref(), *row).await
    };
    Ok(match close {
        Some(TurnClose::HandedOff) => {
            info!(turn_id = %turn_id, "turn drained mid-run; asking Cloud Tasks to deliver it again");
            answer(StatusCode::CONFLICT, "drained")
        }
        Some(TurnClose::Finished) => answer(StatusCode::OK, "finished"),
        None => answer(StatusCode::OK, "unrunnable"),
    })
}

/// An in-app chat turn's row, run through the chat surface's own runner.
#[cfg(feature = "client-chat")]
async fn run_in_app_turn(
    resources: &Arc<ServerContext>,
    row: ResumableTurnRow,
) -> Option<TurnClose> {
    run_recorded_chat_turn(resources, row).await
}

/// Without the chat surface no in-app turn is ever recorded; a row naming
/// one cannot be run here and is finished.
#[cfg(not(feature = "client-chat"))]
async fn run_in_app_turn(
    resources: &Arc<ServerContext>,
    row: ResumableTurnRow,
) -> Option<TurnClose> {
    warn!(row_id = %row.id, "in-app turn delivered to a build without the chat surface; finishing it");
    if let Ok(tenant_id) = TenantId::parse_str(&row.tenant_id) {
        if let Err(e) = resources
            .common
            .repos
            .resumable_turns
            .finish_resumable_turn(tenant_id, &row.id)
            .await
        {
            warn!(error = %e, row_id = %row.id, "unrunnable in-app turn could not be finished");
        }
    }
    None
}

/// How long and how a delivery waits for its claim.
struct Claim<'a> {
    /// When a blocked claim stops being waited for.
    deadline: Instant,
    /// This instance's drain: a draining instance stops waiting at once.
    drain: &'a CancellationToken,
    /// The watch over a live in-app turn, which never waits.
    watch: bool,
}

/// What a delivery does once the claim has been settled.
enum Delivery {
    /// The row is leased to this request; run it.
    Run(Box<ResumableTurnRow>),
    /// Nothing to run; this is the answer Cloud Tasks gets.
    Answer(StatusCode, &'static str),
}

/// Claim the delivered turn, waiting in the request while an older turn of
/// the same conversation is still answering, and stop waiting when the wait
/// runs out or this instance starts draining. A watch never waits: a blocked
/// claim is the live run still answering, and Cloud Tasks asks again later.
async fn claim_for_delivery(
    repo: &dyn ResumableTurnRepository,
    tenant_id: TenantId,
    turn_id: &str,
    claim: &Claim<'_>,
) -> Result<Delivery, AppError> {
    loop {
        match repo
            .claim_resumable_turn(tenant_id, turn_id, &run_lease())
            .await?
        {
            TurnClaim::Claimed(row) => return Ok(Delivery::Run(row)),
            TurnClaim::Blocked
                if !claim.watch
                    && Instant::now() < claim.deadline
                    && !claim.drain.is_cancelled() =>
            {
                sleep(CLAIM_RETRY).await;
            }
            TurnClaim::Blocked => {
                info!(turn_id, "turn still blocked after the claim wait; asking Cloud Tasks to deliver it again");
                return Ok(Delivery::Answer(StatusCode::CONFLICT, "blocked"));
            }
            TurnClaim::Missing => {
                info!(turn_id, "turn already finished; nothing to run");
                return Ok(Delivery::Answer(StatusCode::OK, "finished"));
            }
            TurnClaim::Exhausted => {
                error!(
                    turn_id,
                    max_attempts = MAX_TURN_ATTEMPTS,
                    "turn delivered past its attempt cap; the sweep reaps it and the athlete was not told"
                );
                return Ok(Delivery::Answer(StatusCode::OK, "exhausted"));
            }
        }
    }
}

/// The status Cloud Tasks reads and the word an admin reads.
fn answer(status: StatusCode, outcome: &str) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(json!({ "status": outcome })))
}
