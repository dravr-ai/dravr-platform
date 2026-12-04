// ABOUTME: Queues the agent's proposal after a check-in answer: a Cloud Tasks delivery named after the answer, or a local turn
// ABOUTME: The delivery re-reads the answer and proposes only while it still says what was queued (carnet#1352)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent's proposal after a check-in answer, as work the API owns
//! (carnet#1352).
//!
//! The proposal is a model turn of several seconds, run after the athlete
//! has their answer back. The API has CPU only while a request is in flight,
//! so a turn spawned past the response stalls, and dies with a reaped
//! instance. Where turns run on Cloud Tasks, the answer route queues a
//! delivery to [`PROPOSAL_PATH`] instead, named after the answer and the
//! version of it that asked ([`ProposalDelivery::task_id`]), and the turn runs
//! inside that request. Elsewhere the process runs it on the in-flight turn
//! tracker, as before.
//!
//! The delivery re-reads the answer: one changed since it was queued, or
//! gone, is superseded, since the change queued its own proposal.

use std::sync::Arc;

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::check_in_answer::{propose_for_answer, Answered};
use crate::services::cloud_tasks::TaskCreated;
use crate::services::post_delivery::PostAthlete;
use crate::services::turn_runner::CloudTasksRunner;

/// The path a queued proposal is delivered to.
pub(crate) const PROPOSAL_PATH: &str = "/internal/check-in/proposal";

/// The proposal one version of an answer asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProposalDelivery {
    /// The tenant whose thread the answer's card is in.
    pub tenant_id: Uuid,
    /// The athlete.
    pub user_id: Uuid,
    /// The answer.
    pub answer_id: Uuid,
    /// The answer's `updated_at` when the proposal was queued, epoch
    /// milliseconds: the delivery proposes only while the answer still
    /// carries it.
    pub updated_at_ms: i64,
    /// Whether the proposal speaks to an athlete whose human coach decides
    /// it, as it stood when they answered ([`Answered::coached`]).
    pub coached: bool,
}

impl ProposalDelivery {
    /// The delivery `answered` asks for.
    pub(crate) fn of(athlete: PostAthlete, answered: &Answered) -> Self {
        Self {
            tenant_id: athlete.tenant_id.as_uuid(),
            user_id: athlete.user_id,
            answer_id: answered.stored.id,
            updated_at_ms: answered.stored.updated_at.epoch_millis(),
            coached: answered.coached,
        }
    }

    /// The task id: the answer, and the version of it that asked, so a
    /// change within the edit window queues a proposal of its own while a
    /// retried enqueue of the same version is one task.
    pub(crate) fn task_id(&self) -> String {
        format!(
            "check-in-proposal-{}-{}",
            self.answer_id, self.updated_at_ms
        )
    }
}

/// What a delivered proposal did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProposalOutcome {
    /// The turn ran and posted.
    Proposed,
    /// The turn ran and posted nothing (no card, no instruction, a withheld
    /// reply); logged where it was decided.
    NothingPosted,
    /// The answer changed or is gone since the proposal was queued.
    Superseded,
}

impl ProposalOutcome {
    /// The label the delivery route answers with.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::NothingPosted => "nothing_posted",
            Self::Superseded => "superseded",
        }
    }
}

/// Start the agent's proposal for `answered`, after the athlete has their
/// answer back: queued on Cloud Tasks where turns run there, on the in-flight
/// turn tracker the shutdown drain awaits otherwise. Without the platform post
/// installed no proposal can run, which is logged; a refused enqueue is
/// logged and costs the proposal, never the answer.
pub(crate) async fn queue_proposal(
    resources: &Arc<ServerContext>,
    athlete: PostAthlete,
    answered: Answered,
) {
    if resources.mcp.platform_post.get().is_none() {
        warn!("Check-in answer: no platform post is installed; no proposal follows");
        return;
    }
    let Some(runner) = resources.common.turn_runner.cloud_tasks() else {
        spawn_in_process(resources, athlete, answered);
        return;
    };
    enqueue(runner, &ProposalDelivery::of(athlete, &answered)).await;
}

/// Queue `delivery` on the turn runner's Cloud Tasks queue, logging the
/// outcome: a refusal costs the proposal, never the answer.
async fn enqueue(runner: &CloudTasksRunner, delivery: &ProposalDelivery) {
    let task = delivery.task_id();
    let body = match serde_json::to_value(delivery) {
        Ok(body) => body,
        Err(e) => {
            warn!(error = %e, "Check-in answer: the proposal did not serialize; none follows");
            return;
        }
    };
    match runner
        .enqueue_internal(&task, PROPOSAL_PATH, body, None)
        .await
    {
        Ok(TaskCreated::Created) => info!(task = %task, "check-in proposal queued"),
        Ok(TaskCreated::AlreadyQueued) => {}
        Err(e) => {
            warn!(task = %task, error = %e, "Cloud Tasks refused a check-in proposal; none follows");
        }
    }
}

/// The in-process proposal: the turn on the in-flight tracker.
fn spawn_in_process(resources: &Arc<ServerContext>, athlete: PostAthlete, answered: Answered) {
    let Some(post) = resources.mcp.platform_post.get().map(Arc::clone) else {
        return;
    };
    let task_resources = Arc::clone(resources);
    resources.common.turns.clone().spawn(Box::pin(async move {
        propose_for_answer(&task_resources, post.as_ref(), athlete, &answered).await;
    }));
}

/// Run the proposal `delivery` names, inside the delivering request.
///
/// # Errors
///
/// Returns the repository's error when the answer cannot be read, which
/// Cloud Tasks retries, and an internal error when no platform post is
/// installed to run it.
pub(crate) async fn deliver_proposal(
    resources: &ServerContext,
    delivery: &ProposalDelivery,
) -> AppResult<ProposalOutcome> {
    let tenant_id = TenantId::from_uuid(delivery.tenant_id);
    let stored = resources
        .common
        .repos
        .check_in_answers
        .answer(tenant_id, delivery.user_id, delivery.answer_id)
        .await?;
    let Some(stored) = stored else {
        return Ok(ProposalOutcome::Superseded);
    };
    if stored.updated_at.epoch_millis() != delivery.updated_at_ms {
        return Ok(ProposalOutcome::Superseded);
    }
    let post = resources
        .mcp
        .platform_post
        .get()
        .map(Arc::clone)
        .ok_or_else(|| AppError::internal("no platform post is installed"))?;
    let athlete = PostAthlete {
        user_id: delivery.user_id,
        tenant_id,
    };
    let answered = Answered {
        stored,
        coached: delivery.coached,
        changed: true,
    };
    let proposed = propose_for_answer(resources, post.as_ref(), athlete, &answered).await;
    Ok(if proposed {
        ProposalOutcome::Proposed
    } else {
        ProposalOutcome::NothingPosted
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(updated_at_ms: i64) -> ProposalDelivery {
        ProposalDelivery {
            tenant_id: Uuid::nil(),
            user_id: Uuid::nil(),
            answer_id: Uuid::from_u128(7),
            updated_at_ms,
            coached: false,
        }
    }

    /// A change within the edit window names a task of its own: under one
    /// name per answer, Cloud Tasks would refuse the change's proposal as a
    /// duplicate of the first one's.
    #[test]
    fn each_version_of_an_answer_names_its_own_task() {
        let first = delivery(1_764_000_000_000).task_id();
        let changed = delivery(1_764_000_060_000).task_id();
        assert_ne!(
            first, changed,
            "bug: a changed answer reuses the first version's task name"
        );
        assert_eq!(
            first,
            delivery(1_764_000_000_000).task_id(),
            "bug: one version of an answer names two tasks"
        );
        assert!(
            first
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "Cloud Tasks ids take letters, digits, - and _: {first}"
        );
    }

    /// The body round-trips: what the route receives is what was queued.
    #[test]
    fn a_delivery_round_trips_through_its_body() {
        let queued = delivery(42);
        let body = serde_json::to_value(&queued).unwrap();
        let received: ProposalDelivery = serde_json::from_value(body).unwrap();
        assert_eq!(
            received, queued,
            "bug: the proposal delivery body does not round-trip"
        );
    }
}
