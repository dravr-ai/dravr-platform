// ABOUTME: The recorded turn a question asked privately runs as — an in-app row answering it, started as a live turn's is
// ABOUTME: Spawned in this process once claimable, or enqueued for the turn-run route on Cloud Tasks; the asking call never waits on it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The private turn (carnet#2048).
//!
//! The question is the asker's, so the turn is theirs: an in-app
//! [`ResumableTurnRow`] for the app surface they asked from (the web for a
//! messaging asker), answering the row just written — the recorded turn every
//! in-app turn a delivery resumes runs as
//! (`crate::routes::chat::run_recorded_chat_turn`), charged, gated and
//! stopped as the asker's own. Not a platform post: a platform turn stores no
//! question, is not charged as a message and skips the guardrails.
//!
//! It starts as a recorded turn does on the runner in use: in-process it is
//! claimed and spawned through the in-flight tracker at once; on Cloud Tasks
//! it is enqueued for `/internal/turns/{id}/run`, which claims it inside the
//! delivery. Either way the tool call that asked returns at once, and never
//! holds the private thread's lock. A row that cannot be recorded leaves the
//! question closed with the interrupted notice, never waiting on a turn that
//! will not run.

use std::sync::Arc;

use pierre_core::models::{MessageRecord, TenantId};
use pierre_database::repositories::{ResumableTurnRow, TurnClaim};
use pierre_services::locale::resolve_user_locale;
use tokio::time::{sleep, Instant};
use tracing::{info, warn, Instrument};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::chat::run_recorded_chat_turn;
use crate::services::failed_turn_notice::{close_unanswered_turn, TurnThread};
use crate::services::messaging_ingress::resume::IN_PROCESS_CLAIM_WAIT;
use crate::services::turn_lease::{now_ms, run_lease, CLAIM_RETRY};
use crate::services::turn_runner::TurnRunner;

/// The private turn to start.
pub(super) struct PrivateTurn<'turn> {
    /// The asker the turn runs as.
    pub(super) asker: Uuid,
    /// Their own tenant, which the private place lives under.
    pub(super) tenant_id: TenantId,
    /// The private place: their Home or the lane.
    pub(super) conversation_id: &'turn str,
    /// The question written there, which the turn answers.
    pub(super) question: &'turn MessageRecord,
    /// The app surface the turn is served as: `web` or `mobile`.
    pub(super) surface: &'static str,
}

/// Record the private turn and hand it to the runner.
pub(super) async fn start(resources: &Arc<ServerContext>, turn: &PrivateTurn<'_>) {
    let locale = resolve_user_locale(resources.common.repos.users.as_ref(), turn.asker).await;
    let row = row_for(turn, &locale);
    if !recorded(resources, &row).await {
        close_question(resources, turn, &locale).await;
        return;
    }
    hand_to_runner(resources, turn.tenant_id, row.id).await;
}

/// Write the turn's row; `false` (logged) when nothing was written, and the
/// question is then closed.
async fn recorded(resources: &ServerContext, row: &ResumableTurnRow) -> bool {
    match resources
        .common
        .repos
        .resumable_turns
        .record_resumable_turn(row)
        .await
    {
        Ok(true) => true,
        Ok(false) => {
            warn!(row_id = %row.id, "answer privately: the turn id is already on file; closing the question");
            false
        }
        Err(e) => {
            warn!(error = %e, "answer privately: the turn could not be recorded; closing the question");
            false
        }
    }
}

/// Hand the recorded row `row_id` to the runner in use: claimed and spawned
/// here in-process, or enqueued on Cloud Tasks.
async fn hand_to_runner(resources: &Arc<ServerContext>, tenant_id: TenantId, row_id: String) {
    match resources.common.turn_runner.as_ref() {
        TurnRunner::InProcess => spawn_when_claimable(resources, tenant_id, row_id),
        TurnRunner::CloudTasks(runner) => {
            // A refusal is logged by the runner and leaves the row on file
            // for the sweep, which enqueues it again.
            if runner.enqueue(tenant_id, &row_id, 0).await.is_ok() {
                info!(row_id = %row_id, "answer privately: the turn is enqueued");
            }
        }
    }
}

/// The row the private turn is recorded as.
///
/// The messaging columns are filled as an in-app turn's are: the private
/// place stands in for the session, the asker for the sender, and their
/// tenant for all three tenants; the turn id for the inbound message id the
/// unique index keys on. Nothing is quoted: the question carries the asker's
/// words alone.
fn row_for(turn: &PrivateTurn<'_>, locale: &str) -> ResumableTurnRow {
    let tenant = turn.tenant_id.to_string();
    let user = turn.asker.to_string();
    let turn_id = Uuid::new_v4().to_string();
    ResumableTurnRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant.clone(),
        channel_tenant_id: tenant.clone(),
        user_tenant_id: tenant,
        session_id: turn.conversation_id.to_owned(),
        conversation: turn.conversation_id.to_owned(),
        user_id: user.clone(),
        channel: turn.surface.to_owned(),
        sender_id: user,
        conversation_id: None,
        channel_message_id: turn_id.clone(),
        thread_id: None,
        text_content: turn.question.content.clone(),
        is_group_chat: false,
        locale: locale.to_owned(),
        turn_id,
        placeholder_message_id: None,
        attempts: 0,
        enqueue_seq: 0,
        created_at_ms: now_ms(),
        surface: Some(turn.surface.to_owned()),
        input_source: None,
        question_message_id: Some(turn.question.id.clone()),
        quote_entry_id: None,
        write_dispatched_at_ms: None,
    }
}

/// Close the question no turn will answer with the interrupted notice.
async fn close_question(resources: &ServerContext, turn: &PrivateTurn<'_>, locale: &str) {
    let thread = TurnThread {
        resources,
        conversation_id: turn.conversation_id,
        user_id: turn.asker.to_string(),
        tenant_id: turn.tenant_id,
    };
    close_unanswered_turn(&thread, Some(&turn.question.id), locale).await;
}

/// In-process: claim the row, then run the turn; while an older turn of the
/// private thread is still answering, wait for it. The wait lives on the
/// tracker, so a drain sees it; one that runs out leaves the row to the
/// sweep, which claims it once the older turn is gone.
fn spawn_when_claimable(resources: &Arc<ServerContext>, tenant_id: TenantId, row_id: String) {
    let resources = Arc::clone(resources);
    resources.common.turns.clone().spawn(
        async move {
            let deadline = Instant::now() + IN_PROCESS_CLAIM_WAIT;
            loop {
                let claim = resources
                    .common
                    .repos
                    .resumable_turns
                    .claim_resumable_turn(tenant_id, &row_id, &run_lease())
                    .await;
                match claim {
                    Ok(TurnClaim::Claimed(row)) => {
                        // Boxed: the turn's state machine lives on the heap,
                        // not on the spawned task's stack.
                        Box::pin(run_recorded_chat_turn(&resources, *row)).await;
                        return;
                    }
                    Ok(TurnClaim::Blocked) if Instant::now() < deadline => {
                        sleep(CLAIM_RETRY).await;
                    }
                    Ok(TurnClaim::Blocked) => {
                        info!(row_id = %row_id, "answer privately: the turn is still behind an older one; the sweep runs it");
                        return;
                    }
                    Ok(TurnClaim::Missing | TurnClaim::Exhausted) => return,
                    Err(e) => {
                        warn!(error = %e, row_id = %row_id, "answer privately: the turn could not be claimed; the sweep runs it");
                        return;
                    }
                }
            }
        }
        .in_current_span(),
    );
}
