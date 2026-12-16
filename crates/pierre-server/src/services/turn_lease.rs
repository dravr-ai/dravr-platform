// ABOUTME: The lease a run holds on a recorded turn's row — its length, its heartbeat, its holder, its attempt cap
// ABOUTME: LeasedTurn hands the row to the chat pipeline: the stored question to answer, and the look before the reply

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One run's hold on a row of `messaging_resumable_turns`.
//!
//! Every messaging turn, and every in-app chat turn served on the Cloud Tasks
//! runner, runs from a row a run leases (registre#126, carnet#1352). The lease
//! is short and renewed while the run works ([`keep_row_lease`]), so a run that
//! died without a word frees its row within a couple of minutes, and the claim
//! that takes it is the one concurrency primitive: two runs never hold one
//! row. What the lease cannot do alone is stop a run that stalled past it —
//! a throttled instance under Cloud Run's `cpu_idle` — from waking up and
//! replying after another run took the turn over. [`LeasedTurn`] closes that:
//! the pipeline writes the reply behind its lease ([`ReplyFence`]), renewed in
//! the reply's own transaction, so a run that lost the row stores nothing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_chat_pipeline::hooks::{QuestionRelay, RecordedTurn, ReplyCopies};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_database::repositories::{ReplyFence, TurnLease};
use pierre_services::lease_guard::{keep_lease, LeaseGuard};
use tracing::{info, warn, Instrument};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;

/// How many runs a turn is given before the athlete is told it is not coming.
///
/// The run that started it plus one resume. A turn drained twice has met two
/// scaledowns in a row, and a third attempt would keep the athlete waiting on
/// a placeholder that has already outlived two instances.
pub const MAX_TURN_ATTEMPTS: i64 = 2;

/// How long a run's lease lasts between renewals.
///
/// Short, so a run that died without a word frees its row quickly; renewed
/// every [`LEASE_HEARTBEAT`] while the run is alive, so a long turn is never
/// stolen mid-answer.
pub const TURN_LEASE: Duration = Duration::from_secs(90);

/// How often a running turn renews its lease.
pub const LEASE_HEARTBEAT: Duration = Duration::from_secs(30);

/// How often a blocked claim is retried while a predecessor turn in the same
/// conversation is still answering.
pub(crate) const CLAIM_RETRY: Duration = Duration::from_secs(2);

/// This process's identity on the leases it takes.
///
/// The Cloud Run revision (or hostname) says which deploy took the lease;
/// the suffix separates the instances of one revision, which share it.
static LEASE_HOLDER: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}/{}",
        pierre_logging::host_identity().unwrap_or("unknown"),
        Uuid::new_v4().simple()
    )
});

/// Now, in the unix milliseconds every timestamp on the table is kept in.
pub(crate) fn now_ms() -> i64 {
    Timestamp::now().epoch_millis()
}

/// The lease this process takes on a turn it is about to run.
pub(crate) fn run_lease() -> TurnLease<'static> {
    let now = now_ms();
    // Safe cast: a lease is seconds, not centuries.
    #[allow(clippy::cast_possible_truncation)]
    let lease_ms = TURN_LEASE.as_millis() as i64;
    TurnLease {
        leased_by: &LEASE_HOLDER,
        now_ms: now,
        lease_until_ms: now + lease_ms,
        max_attempts: MAX_TURN_ATTEMPTS,
    }
}

/// Renew this process's lease on row `row_id` every [`LEASE_HEARTBEAT`] until
/// the guard drops.
///
/// A renewal that finds the lease gone or held by someone else logs it: the
/// row was finished or reclaimed under this run, which happens only if this
/// run stalled past [`TURN_LEASE`] without renewing — a stalled runtime, not
/// a stalled turn.
pub(crate) fn keep_row_lease(
    resources: &Arc<ServerContext>,
    tenant_id: TenantId,
    row_id: &str,
) -> LeaseGuard {
    let resources = Arc::clone(resources);
    let owned_row = row_id.to_owned();
    let renew = move || {
        let resources = Arc::clone(&resources);
        let row_id = owned_row.clone();
        async move {
            let lease = run_lease();
            resources
                .common
                .repos
                .resumable_turns
                .renew_resumable_turn_lease(
                    tenant_id,
                    &row_id,
                    lease.leased_by,
                    lease.lease_until_ms,
                )
                .await
        }
    };
    keep_lease("resumable turn", row_id, LEASE_HEARTBEAT, renew)
}

/// Record `message_id` as the question of row `row_id`, and return whether
/// this call is the one that did.
///
/// `false` on a failure too: the write may have landed, and a question posted
/// into a chat twice is worse than one kept in the app.
async fn claim_question(
    resources: Arc<ServerContext>,
    tenant_id: TenantId,
    row_id: String,
    message_id: String,
) -> bool {
    let claimed = resources
        .common
        .repos
        .resumable_turns
        .claim_resumable_turn_question(tenant_id, &row_id, &message_id)
        .await;
    match claimed {
        Ok(true) => true,
        Ok(false) => {
            info!(%row_id, "turn's question is already recorded, or its row is gone; this run does not post it");
            false
        }
        Err(e) => {
            warn!(error = %e, %row_id, "turn's stored question could not be recorded; it is not posted into a connected chat");
            false
        }
    }
}

/// One run's hold on a recorded turn, as the pipeline reads it
/// ([`RecordedTurn`]).
///
/// It tells a resumed run which stored question to answer, records the
/// question the first run to get that far stored, with its post into a
/// connected chat (carnet#2136), carries a stored reply's copies to their end
/// (carnet#2140), and fences the reply's write: the write lands
/// only while the row is still leased here, checked in its own transaction, so
/// a run stalled past its lease that wakes after another run took the row
/// stores nothing and the athlete never gets two replies (carnet#1352).
///
/// The fence is by holder, and the holder is this process: two runs of one
/// turn in the same process — possible only when the first stalled past its
/// lease without its runtime dying — are not told apart.
pub(crate) struct LeasedTurn {
    /// The server context the row is written through, shared with the run
    /// that installed this hold as its pipeline hook.
    resources: Arc<ServerContext>,
    /// The tenant every statement on the row filters on.
    tenant_id: TenantId,
    row_id: String,
    /// The question an earlier run recorded, when one did.
    question: Option<String>,
    /// The id the reply is stored under, for a later run to find it there;
    /// `None` leaves it a fresh one.
    reply_id: Option<String>,
    /// Set when the fenced reply found the row in another run's hands.
    superseded: AtomicBool,
}

impl LeasedTurn {
    /// The hold on row `row_id` under `tenant_id`, whose earlier run recorded
    /// `question` (`None` when no run did). `reply_id` is the id its reply is
    /// stored under, when a later run looks for it there.
    pub(crate) const fn new(
        resources: Arc<ServerContext>,
        tenant_id: TenantId,
        row_id: String,
        question: Option<String>,
        reply_id: Option<String>,
    ) -> Self {
        Self {
            resources,
            tenant_id,
            row_id,
            question,
            reply_id,
            superseded: AtomicBool::new(false),
        }
    }

    /// Whether this run found its row taken over and stored no reply: the
    /// run holding the row now answers, so this one settles nothing.
    pub(crate) fn superseded(&self) -> bool {
        self.superseded.load(Ordering::SeqCst)
    }

    /// This hold as the pipeline hook it is installed as.
    pub(crate) fn hook(&self) -> &dyn RecordedTurn {
        self
    }
}

#[async_trait]
impl RecordedTurn for LeasedTurn {
    fn stored_question(&self) -> Option<&str> {
        self.question.as_deref()
    }

    async fn question_stored(&self, message_id: &str, relay: Option<QuestionRelay>) {
        let claim = claim_question(
            Arc::clone(&self.resources),
            self.tenant_id,
            self.row_id.clone(),
            message_id.to_owned(),
        );
        let Some(relay) = relay else {
            claim.await;
            return;
        };
        // Its own task: a turn dropped here neither parts the claim from the
        // post nor cuts the post, and the drain waits for both.
        let post = async move {
            if claim.await {
                relay.await;
            }
        };
        self.resources
            .common
            .turns
            .run_awaited(post.in_current_span())
            .await;
    }

    fn reply_fence(&self) -> ReplyFence<'_> {
        let lease = run_lease();
        ReplyFence {
            tenant_id: self.tenant_id,
            row_id: &self.row_id,
            leased_by: lease.leased_by,
            lease_until_ms: lease.lease_until_ms,
            reply_id: self.reply_id.as_deref(),
        }
    }

    async fn reply_stored(&self, copies: ReplyCopies) -> AppResult<()> {
        // Its own task, for the reason the question's post has one.
        self.resources
            .common
            .turns
            .run_awaited(copies.in_current_span())
            .await
            .unwrap_or_else(|| Err(AppError::internal("the reply's room copies never ended")))
    }

    fn lost_the_turn(&self) {
        warn!(row_id = %self.row_id, "another run holds this turn's row; this run stored no reply");
        self.superseded.store(true, Ordering::SeqCst);
    }
}
