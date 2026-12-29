// ABOUTME: An in-app chat turn as a durable row, so a turn whose athlete hung up runs inside a request
// ABOUTME: Records and claims the live turn, hands it to Cloud Tasks on hang-up, and runs the delivery that resumes it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The in-app turn that outlives its stream (carnet#1352).
//!
//! An in-app turn streams over the athlete's request. When they hang up —
//! the app backgrounded, the tab closed — the request ends and, under Cloud
//! Run's `cpu_idle`, an instance with no request in flight gets no CPU: the
//! turn left running there is throttled, and lost if the instance is reaped.
//! So on the Cloud Tasks runner a first-party turn is recorded in the table
//! messaging turns already run from, and claimed inside the live request
//! before it starts:
//!
//! - **While the athlete holds the stream** nothing changes: the turn runs in
//!   the request and its frames reach them as before. A watch delivery is
//!   queued at once ([`CloudTasksRunner::enqueue_watch`]), due after the
//!   lease could have lapsed: whatever becomes of the instance, the row is
//!   on file and the watch reaches it.
//! - **On hang-up before the reply is committed**, the run is dropped, the
//!   row released and enqueued again: the delivery re-runs the turn inside a
//!   request, answering the question the first run stored
//!   ([`pierre_chat_pipeline::hooks::RecordedTurn`]); the athlete finds the
//!   reply in the thread, and nothing notifies them of it. A run that already
//!   sent a write to the dispatch gate is not run again — the re-run would
//!   make the same call twice — and is closed with the interrupted notice.
//!   The gate marks the row before the tool runs
//!   (`ResumableTurnRow::write_dispatched_at_ms`), so a delivery on any
//!   instance — the hand-off, the watch, the sweep — reads it and closes the
//!   turn rather than running it, even when the run that wrote stalled past
//!   its lease or died with its instance. Only a mark the database refused
//!   (logged at the gate) leaves a re-run elsewhere free to repeat the call.
//! - **On hang-up after commit**, the run is left to store its reply; if it
//!   never does, the delivery finds the row still on file once the lease
//!   lapsed. The reply is written behind the row's lease, renewed in the
//!   reply's own transaction ([`pierre_database::repositories::ReplyFence`]):
//!   an original that stalled past its lease, even one already committed,
//!   stores nothing once a delivery has claimed the row, so the athlete never
//!   gets two replies. The fence is by process (`crate::services::turn_lease`):
//!   a delivery that lands on the very instance whose run stalled is not told
//!   apart from it.
//!
//! The reply is stored under an id the turn fixes
//! ([`ConversationTurnId::reply_id`]), so whoever settles a cut turn finds it
//! there, and makes the copies in the group's room and connected chat that the
//! cut run did not get to ([`carry_stored_reply`], carnet#2140). A question asked
//! privately has its answer sent where its asker asked it, by the one run that
//! takes the row off file: the run that stored the answer, or the one that
//! settles it (carnet#2141). A run that dies between the two leaves the answer
//! in the thread, unsent: an answer sent twice is worse. What follows
//! the copies — claim verdicts, the session's closing state, memory and
//! playbook extraction — is not replayed: a cut loses it, as it loses the
//! extraction of a turn that never ends.
//!
//! The claim also orders the turn behind a messaging turn of the same thread
//! on another instance (carnet#840), which the per-process lock cannot see.
//! A caller outside Dravr's apps, an admin's support session, a slash command
//! and a tapped suggestion are not recorded, and their turns run to their end
//! on the tracker whoever hangs up: a re-run must not repeat what the first
//! run's command did, and an outside caller reads its reply in its own
//! response or not at all.

use std::sync::Arc;
use std::time::Instant;

use pierre_chat_pipeline::room_copy::copy_stored_reply;
use pierre_chat_pipeline::suggestions::is_postback;
use pierre_chat_pipeline::SurfaceId;
use pierre_commands::plain_words;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{ConversationTurnId, TenantId};
use pierre_core::permissions::impersonation::CredentialKind;
use pierre_core::transport::Transport;
use pierre_database::repositories::{ResumableTurnRow, TurnClaim};
use pierre_services::lease_guard::LeaseGuard;
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn, Instrument};
use uuid::Uuid;

use super::dto::SendMessageRequest;
use super::turn_egress::TurnEgress;
use crate::mcp::resources::ServerContext;
use crate::services::turn_lease::{
    keep_row_lease, now_ms, run_lease, LeasedTurn, CLAIM_RETRY, LEASE_HEARTBEAT, MAX_TURN_ATTEMPTS,
    TURN_LEASE,
};
use crate::services::turn_runner::{schedule_after, CloudTasksRunner};

#[cfg(feature = "client-messaging")]
pub(crate) use delivery::run_recorded_chat_turn;

/// Whether a caller's turn may be recorded and handed off: an athlete in one
/// of Dravr's apps, in their own session, asking a question.
///
/// A slash command or a tapped suggestion may act on the athlete's account,
/// and a re-run would act twice; an API key, an MCP token or a third-party
/// OAuth client reads its reply in its own response; an admin's support
/// session ends with the admin.
fn recordable_caller(
    transport: Transport,
    kind: CredentialKind,
    support_session: bool,
    content: &str,
) -> bool {
    transport.is_app_session()
        && kind == CredentialKind::FirstPartySession
        && !support_session
        && !content.trim_start().starts_with('/')
        && !is_postback(content)
}

/// Whether `content` is a command asked for in plain words, which only an
/// athlete alone with their agent may do: in a room it is a question like any
/// other, and its turn is recorded.
fn plain_command(is_direct_message: bool, content: &str) -> bool {
    is_direct_message && plain_words::command_for(content).is_some()
}

/// The Cloud Tasks runner a live turn is recorded on, when it is recorded.
///
/// Only where Cloud Tasks delivers turns, and only in a build that mounts
/// the route they are delivered to: in-process, the tracker carries a turn
/// whose athlete hung up to its end, as it always has.
pub(super) fn recording_runner<'a>(
    egress: &'a TurnEgress,
    request: &SendMessageRequest,
) -> Option<&'a Arc<CloudTasksRunner>> {
    let runner = egress.resources.common.turn_runner.cloud_tasks()?;
    (cfg!(feature = "client-messaging")
        && recordable_caller(
            egress.transport,
            egress.caller.kind,
            egress.support_session.is_some(),
            &request.content,
        )
        && !plain_command(egress.is_direct_message, &request.content))
    .then_some(runner)
}

/// The row a live in-app turn is recorded as.
///
/// The messaging columns are filled as the migration documents: the
/// conversation stands in for the session, the athlete for the sender and
/// their tenant for all three tenants, the turn id for the inbound message id
/// the unique index keys on.
fn row_for(egress: &TurnEgress, request: &SendMessageRequest, locale: &str) -> ResumableTurnRow {
    let tenant = egress.tenant_id.to_string();
    let user = egress.user_id.to_string();
    let turn = egress.turn_id.to_string();
    ResumableTurnRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant.clone(),
        channel_tenant_id: tenant.clone(),
        user_tenant_id: tenant,
        session_id: egress.conversation.id.clone(),
        conversation: egress.conversation.id.clone(),
        user_id: user.clone(),
        channel: egress.channel_type.clone(),
        sender_id: user,
        conversation_id: None,
        channel_message_id: turn.clone(),
        thread_id: None,
        text_content: request.content.clone(),
        is_group_chat: !egress.is_direct_message,
        locale: locale.to_owned(),
        turn_id: turn,
        placeholder_message_id: None,
        attempts: 0,
        enqueue_seq: 0,
        created_at_ms: now_ms(),
        surface: Some(egress.channel_type.clone()),
        input_source: serde_json::to_value(request.origin)
            .ok()
            .and_then(|origin| origin.as_str().map(str::to_owned)),
        question_message_id: None,
        quote_entry_id: request.quote_entry_id.clone(),
        write_dispatched_at_ms: None,
    }
}

/// A recorded turn's row, as the run holding it knows it.
#[derive(Debug, Clone)]
pub(super) struct HeldRow {
    tenant_id: TenantId,
    row_id: String,
    /// Runs started so far, this one included.
    attempts: i64,
}

impl HeldRow {
    /// Whether another run may be given the turn after this one.
    pub(super) const fn has_attempts_left(&self) -> bool {
        self.attempts < MAX_TURN_ATTEMPTS
    }

    /// The pipeline's view of this hold on turn `turn_id`, answering
    /// `question` when an earlier run stored it.
    pub(super) fn leased(
        &self,
        resources: &Arc<ServerContext>,
        turn_id: ConversationTurnId,
        question: Option<String>,
    ) -> LeasedTurn {
        LeasedTurn::new(
            Arc::clone(resources),
            self.tenant_id,
            self.row_id.clone(),
            question,
            Some(turn_id.reply_id()),
        )
    }

    /// The renewals that keep this hold while the run works.
    pub(super) fn heartbeat(&self, resources: &Arc<ServerContext>) -> LeaseGuard {
        keep_row_lease(resources, self.tenant_id, &self.row_id)
    }

    /// The turn reached an end the athlete has been served: the row goes.
    ///
    /// Returns whether this call is the one that took it off file: `false`
    /// when another run already had, or it could not be (logged).
    pub(super) async fn finish(&self, resources: &ServerContext) -> bool {
        resources
            .common
            .repos
            .resumable_turns
            .finish_resumable_turn(self.tenant_id, &self.row_id)
            .await
            .unwrap_or_else(|e| {
                warn!(error = %e, row_id = %self.row_id, "in-app turn ended but its row could not be finished; the lease expires it");
                false
            })
    }

    /// Give the row back, claimable at once.
    pub(super) async fn release(&self, resources: &ServerContext) {
        if let Err(e) = resources
            .common
            .repos
            .resumable_turns
            .release_resumable_turn(self.tenant_id, &self.row_id, now_ms())
            .await
        {
            warn!(error = %e, row_id = %self.row_id, "in-app turn could not release its row; the lease expires it");
        }
    }

    /// Hand the turn to a delivery: release the row and enqueue it under its
    /// next sequence.
    ///
    /// Runs after the athlete hung up, so it may itself be throttled; the
    /// watch queued while the stream was live and the lapsing lease are what
    /// guarantee the turn, and this only makes the answer arrive sooner.
    pub(super) async fn hand_off(&self, resources: &ServerContext, runner: &CloudTasksRunner) {
        self.release(resources).await;
        let Some(seq) = self.next_enqueue(resources).await else {
            return;
        };
        if let Err(e) = runner.enqueue(self.tenant_id, &self.row_id, seq).await {
            warn!(error = %e, row_id = %self.row_id, "in-app turn could not be handed off; its watch delivers it");
        } else {
            info!(row_id = %self.row_id, seq, "in-app turn handed to Cloud Tasks after its client hung up");
        }
    }

    /// Count one more enqueue of the row; `None` when it is gone or the count
    /// could not be written, and the watch delivers it instead.
    async fn next_enqueue(&self, resources: &ServerContext) -> Option<i64> {
        resources
            .common
            .repos
            .resumable_turns
            .bump_resumable_turn_enqueue(self.tenant_id, &self.row_id)
            .await
            .inspect_err(|e| {
                warn!(error = %e, row_id = %self.row_id, "in-app turn's hand-off could not be counted; its watch delivers it");
            })
            .ok()
            .flatten()
    }
}

/// Copy the reply a cut run of this turn stored, when one did, into its
/// group's room and connected chat, unless that run already had (carnet#2140).
/// Returns whether the turn has its reply.
///
/// Its own task, so a dropped request cannot part the room entry from the
/// post, and a drain waits for both.
///
/// # Errors
///
/// Returns database errors from the reads and the room entry's write.
async fn carry_stored_reply(egress: &TurnEgress, surface: SurfaceId) -> AppResult<bool> {
    let resources = Arc::clone(&egress.resources);
    let conversation = egress.conversation.clone();
    let (tenant_id, user_id) = (egress.tenant_id, egress.user_id.to_string());
    let reply_id = egress.turn_id.reply_id();
    let copies = async move {
        copy_stored_reply(
            &resources.chat_pipeline_context(),
            surface,
            &conversation,
            (tenant_id, &user_id),
            &reply_id,
        )
        .await
    };
    egress
        .resources
        .common
        .turns
        .run_awaited(copies.in_current_span())
        .await
        .unwrap_or_else(|| Err(AppError::internal("the stored reply's copies never ended")))
}

/// [`carry_stored_reply`] for a cut run that no other run follows: whether the
/// turn has its reply, so that only a turn without one is closed with a
/// notice. The copies may wait on the chat, and the athlete's next question
/// may land meanwhile: the thread's latest row no longer tells.
///
/// A copy that failed is logged, and the turn still closes on the reply it has.
pub(super) async fn closed_on_its_reply(egress: &TurnEgress, surface: SurfaceId) -> bool {
    match carry_stored_reply(egress, surface).await {
        Ok(stored) => stored,
        Err(e) => {
            warn!(error = %e, turn_id = %egress.turn_id, "cut in-app turn's stored reply could not be carried to its room");
            reply_is_stored(egress).await
        }
    }
}

/// Whether a run of this turn stored its reply, whatever became of the
/// reply's copies. A failed read is logged and reads as no reply.
async fn reply_is_stored(egress: &TurnEgress) -> bool {
    egress
        .resources
        .common
        .repos
        .chat
        .get_message(
            &egress.conversation.id,
            &egress.user_id.to_string(),
            egress.tenant_id,
            &egress.turn_id.reply_id(),
        )
        .await
        .unwrap_or_else(|e| {
            warn!(error = %e, turn_id = %egress.turn_id, "cut in-app turn's stored reply could not be read");
            None
        })
        .is_some()
}

/// What recording a live turn came to.
pub(super) enum Recording {
    /// The row is recorded and leased to this request.
    Held(HeldRow),
    /// The row is recorded, but an older turn of the thread still holds the
    /// conversation past the claim wait, or the drain or a hang-up ended the
    /// wait: the watch delivery answers it.
    Queued,
    /// Nothing is on file: the turn runs as an unrecorded one.
    Unrecorded,
}

/// Record the live turn and queue its watch; the row's id, or `None` when
/// nothing was written and the turn runs unrecorded.
///
/// Both land before anything can cut the request short: from here on,
/// whatever becomes of the stream or the instance, the turn is on file and a
/// delivery reaches it.
pub(super) async fn record_live(
    egress: &TurnEgress,
    request: &SendMessageRequest,
    locale: &str,
    runner: &CloudTasksRunner,
) -> Option<String> {
    let row = row_for(egress, request, locale);
    if !record(egress, &row).await {
        return None;
    }
    queue_watch(egress, &row.id, runner).await;
    Some(row.id)
}

/// Write the live turn's row; `false` when nothing was written and the turn
/// runs unrecorded.
async fn record(egress: &TurnEgress, row: &ResumableTurnRow) -> bool {
    let recorded = egress
        .resources
        .common
        .repos
        .resumable_turns
        .record_resumable_turn(row)
        .await;
    match recorded {
        Ok(true) => true,
        Ok(false) => {
            warn!(turn_id = %egress.turn_id, "in-app turn id already on file; serving the turn unrecorded");
            false
        }
        Err(e) => {
            warn!(error = %e, turn_id = %egress.turn_id, "in-app turn could not be recorded; serving it unrecorded");
            false
        }
    }
}

/// Queue the watch over the row, due once its lease could have lapsed. A
/// watch the queue refuses leaves the row to the sweep.
async fn queue_watch(egress: &TurnEgress, row_id: &str, runner: &CloudTasksRunner) {
    let Some(at) = schedule_after(TURN_LEASE + LEASE_HEARTBEAT) else {
        warn!(
            row_id,
            "in-app turn's watch has no schedule time; the sweep covers it"
        );
        return;
    };
    if let Err(e) = runner.enqueue_watch(egress.tenant_id, row_id, at).await {
        warn!(error = %e, row_id, "in-app turn's watch could not be queued; the sweep covers it");
    }
}

/// Claim the recorded row, waiting, inside the live request, while an older
/// turn of the same thread — a messaging turn on another instance — is still
/// on file.
///
/// Either of `cut` — the drain, the athlete hanging up — ends the wait, but
/// never a claim in flight: a claim dropped mid-statement could leave the
/// row leased to a run that never starts, nor renews it, and the watch
/// would wait out the whole lease before answering it.
pub(super) async fn claim(
    egress: &TurnEgress,
    row_id: String,
    runner: &CloudTasksRunner,
    cut: [&CancellationToken; 2],
) -> Recording {
    let repo = egress.resources.common.repos.resumable_turns.as_ref();
    let held = HeldRow {
        tenant_id: egress.tenant_id,
        row_id,
        attempts: 0,
    };
    let deadline = Instant::now() + runner.claim_wait();
    loop {
        let claimed = repo
            .claim_resumable_turn(held.tenant_id, &held.row_id, &run_lease())
            .await;
        match claimed {
            Ok(TurnClaim::Claimed(row)) => {
                return Recording::Held(HeldRow {
                    attempts: row.attempts,
                    ..held
                });
            }
            Ok(TurnClaim::Blocked) if Instant::now() < deadline => {
                let [drain, hung_up] = cut;
                tokio::select! {
                    () = time::sleep(CLAIM_RETRY) => {}
                    () = drain.cancelled() => return Recording::Queued,
                    () = hung_up.cancelled() => return Recording::Queued,
                }
            }
            Ok(TurnClaim::Blocked) => {
                info!(row_id = %held.row_id, "in-app turn still behind an older turn of its thread; its watch answers it");
                return Recording::Queued;
            }
            Ok(TurnClaim::Missing | TurnClaim::Exhausted) | Err(_) => {
                // Nothing may run the row but this request now: take it off
                // file so no delivery answers the turn a second time.
                warn!(row_id = %held.row_id, "in-app turn could not be claimed; serving it unrecorded");
                held.finish(&egress.resources).await;
                return Recording::Unrecorded;
            }
        }
    }
}

/// The delivery that resumes an in-app turn: Cloud Tasks posts it to the turn
/// run route, which claimed the row before handing it here.
#[cfg(feature = "client-messaging")]
mod delivery {
    use std::slice;
    use std::sync::Arc;

    use pierre_chat_pipeline::language::resolve_turn_locale;
    use pierre_chat_pipeline::stages::persistence::asked_privately;
    use pierre_chat_pipeline::turn_stop::TurnStop;
    use pierre_chat_pipeline::{self as pipeline, SurfaceId};
    use pierre_core::errors::{AppError, AppResult};
    use pierre_core::models::{ConversationTurnId, RoomQuote, TenantId};
    use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
    use pierre_core::transport::Transport;
    use pierre_database::database::ConversationRecord;
    use pierre_database::repositories::ResumableTurnRow;
    use pierre_services::call_room::CallRoom;
    use pierre_services::locale::resolve_user_locale;
    use serde_json::Value;
    use tracing::{info, warn, Instrument};
    use uuid::Uuid;

    use super::super::dto::{ClientInputSource, SendMessageRequest};
    use super::super::messages::answering_agent_titles;
    use super::super::room_quote::verify_room_quote;
    use super::super::turn_egress::TurnEgress;
    use super::{carry_stored_reply, closed_on_its_reply, reply_is_stored, HeldRow};
    use crate::mcp::resources::ServerContext;
    use crate::services::ask_privately::{deliver_private_answer, StoredAnswer};
    use crate::services::conversation_turn_lock::{acquire_turn_lock, evict_idle_turn_lock};
    use crate::services::failed_turn_notice::{
        close_failed_turn, close_unanswered_turn, turn_already_answered, FailedTurn,
    };
    use crate::services::messaging_ingress::block_render::WRITTEN_BY_PLATFORM;
    use crate::services::messaging_ingress::TurnClose;

    /// A recorded turn rebuilt into what its first run was served as.
    struct Rebuilt {
        egress: TurnEgress,
        profile: pipeline::SurfaceProfile,
        request: SendMessageRequest,
    }

    /// What rebuilding a row came to.
    enum Rebuild {
        Ready(Box<Rebuilt>),
        /// The row can never run: its conversation is gone, its ids are
        /// malformed, or its quote no longer passes.
        Gone,
        /// A read failed; the next delivery tries again.
        Unavailable,
    }

    /// Run a claimed in-app turn inside this request and report how it
    /// closed.
    ///
    /// The turn is spawned through the in-flight tracker so a drain sees it
    /// and the request's own future, whose connection may drop, cannot
    /// cancel it; the caller awaits its close. `None` when the row could
    /// never run, which is then finished.
    pub(crate) async fn run_recorded_chat_turn(
        resources: &Arc<ServerContext>,
        row: ResumableTurnRow,
    ) -> Option<TurnClose> {
        let Ok(tenant_id) = TenantId::parse_str(&row.tenant_id) else {
            warn!(row_id = %row.id, "recorded in-app turn carries a malformed tenant id; leaving it for an admin");
            return None;
        };
        let held = HeldRow {
            tenant_id,
            row_id: row.id.clone(),
            attempts: row.attempts,
        };
        let rebuilt = match rebuild(resources, tenant_id, &row).await {
            Rebuild::Ready(rebuilt) => *rebuilt,
            Rebuild::Gone => {
                held.finish(resources).await;
                return None;
            }
            Rebuild::Unavailable => {
                held.release(resources).await;
                return Some(TurnClose::HandedOff);
            }
        };
        if let Some(close) = settled_without_running(&rebuilt, &held, &row).await {
            return Some(close);
        }
        info!(
            row_id = %row.id,
            conversation_id = %row.conversation,
            turn_id = %row.turn_id,
            attempts = row.attempts,
            "running a delivered in-app turn"
        );
        let question = row.question_message_id;
        resources
            .common
            .turns
            .run_awaited(Box::pin(serve(rebuilt, held, question)).in_current_span())
            .await
    }

    /// Settle a row that must not run again: one whose reply an earlier run
    /// stored is finished, once the copies that run did not get to are made;
    /// one past its attempt cap, whose closing run died too, is closed with
    /// the interrupted notice; one otherwise answered already is finished; one
    /// whose earlier run sent a write to the dispatch gate is closed with the
    /// interrupted notice, because running it again would make the same call
    /// twice. How it closed when it was settled here.
    async fn settled_without_running(
        rebuilt: &Rebuilt,
        held: &HeldRow,
        row: &ResumableTurnRow,
    ) -> Option<TurnClose> {
        let resources = &rebuilt.egress.resources;
        let thread = rebuilt.egress.thread();
        let question = row.question_message_id.as_deref();
        if let Some(close) = settled_on_its_reply(rebuilt, held, row).await {
            return Some(close);
        }
        if row.attempts > super::MAX_TURN_ATTEMPTS {
            close_unanswered_turn(&thread, question, &rebuilt.profile.locale).await;
            held.finish(resources).await;
            return Some(TurnClose::Finished);
        }
        if settled_as_answered(rebuilt, held, row).await {
            return Some(TurnClose::Finished);
        }
        if row.write_dispatched_at_ms.is_some() {
            info!(row_id = %row.id, "in-app turn sent a write before it was cut; closed, never run again");
            close_unanswered_turn(&thread, question, &rebuilt.profile.locale).await;
            held.finish(resources).await;
            return Some(TurnClose::Finished);
        }
        None
    }

    /// Finish a row whose reply an earlier run stored, once the copies that
    /// run did not get to are made, and send the reply when it answers a
    /// question asked privately. `None` when the turn has no reply.
    ///
    /// Handed back when the reply could not be read or copied, up to the run
    /// that only closes it: a turn that may have its reply is never run again,
    /// since the second run would answer, and act, a second time. The closing
    /// run finishes a turn whose reply is stored without its copies, never
    /// with a notice.
    async fn settled_on_its_reply(
        rebuilt: &Rebuilt,
        held: &HeldRow,
        row: &ResumableTurnRow,
    ) -> Option<TurnClose> {
        let resources = &rebuilt.egress.resources;
        let question = row.question_message_id.as_deref();
        let settled = match carry_stored_reply(&rebuilt.egress, rebuilt.profile.surface).await {
            Ok(false) => return None,
            Ok(true) => {
                info!(row_id = %row.id, "in-app turn's reply was stored by an earlier run; finishing it");
                finish_and_deliver(&rebuilt.egress, &rebuilt.profile, held, question).await
            }
            Err(e) => Err(e),
        };
        let Err(e) = settled else {
            return Some(TurnClose::Finished);
        };
        let handed_back = row.attempts <= super::MAX_TURN_ATTEMPTS;
        warn!(error = %e, row_id = %row.id, handed_back, "in-app turn's stored reply could not be carried to its room or its asker");
        if handed_back {
            held.release(resources).await;
            return Some(TurnClose::HandedOff);
        }
        if !reply_is_stored(&rebuilt.egress).await {
            return None;
        }
        close_on_its_reply(&rebuilt.egress, &rebuilt.profile, held, question).await;
        Some(TurnClose::Finished)
    }

    /// Finish the row of a turn whose reply is stored, then send that reply
    /// when it answers `question`, asked privately, and no other run took
    /// the row off file first (carnet#2141).
    ///
    /// The answer is read before the row goes: one that could not be read is
    /// an error, and the row is left for the next run. Finished and sent on
    /// a task of its own, so a dropped request cannot part the two and a
    /// drain waits for both.
    async fn finish_and_deliver(
        egress: &TurnEgress,
        profile: &pipeline::SurfaceProfile,
        held: &HeldRow,
        question: Option<&str>,
    ) -> AppResult<()> {
        let answer = stored_private_answer(egress, profile, question).await?;
        let resources = Arc::clone(&egress.resources);
        let held = held.clone();
        let (user_id, tenant_id) = (egress.user_id, egress.tenant_id);
        let settle = async move {
            let finished = held.finish(&resources).await;
            if let (true, Some(answer)) = (finished, answer) {
                info!(row_id = %held.row_id, "a cut run's private answer is sent by the run that settles its turn");
                Box::pin(answer.deliver(&resources, user_id, tenant_id)).await;
            }
        };
        egress
            .resources
            .common
            .turns
            .run_awaited(settle.in_current_span())
            .await
            .ok_or_else(|| AppError::internal("the stored reply's turn never settled"))
    }

    /// [`finish_and_deliver`] for a turn no other run follows: an answer that
    /// could not be read stays in its thread (logged), and the row goes.
    async fn close_on_its_reply(
        egress: &TurnEgress,
        profile: &pipeline::SurfaceProfile,
        held: &HeldRow,
        question: Option<&str>,
    ) {
        if let Err(e) = finish_and_deliver(egress, profile, held, question).await {
            warn!(error = %e, row_id = %held.row_id, "cut in-app turn is closed on its reply, which could not be sent to its asker");
            held.finish(&egress.resources).await;
        }
    }

    /// The reply this turn stored, when it answers `question` and `question`
    /// was asked privately.
    async fn stored_private_answer(
        egress: &TurnEgress,
        profile: &pipeline::SurfaceProfile,
        question: Option<&str>,
    ) -> AppResult<Option<StoredAnswer>> {
        let Some(question) = question else {
            return Ok(None);
        };
        let repos = &egress.resources.common.repos;
        let conversation = &egress.conversation;
        let user = egress.user_id.to_string();
        let read = |id: String| {
            let user = user.as_str();
            async move {
                repos
                    .chat
                    .get_message(&conversation.id, user, egress.tenant_id, &id)
                    .await
            }
        };
        let Some(question) = read(question.to_owned()).await? else {
            return Ok(None);
        };
        if asked_privately(&question).is_none() {
            return Ok(None);
        }
        let Some(reply) = read(egress.turn_id.reply_id()).await? else {
            return Ok(None);
        };
        // As the live turn had them: the agent's title in its athlete's stored
        // language, the platform's lines in the question's. That one is read
        // locally alone; a question too short or unclear to tell keeps the
        // row's locale.
        let titles = answering_agent_titles(
            repos,
            egress.tenant_id,
            conversation,
            &resolve_user_locale(repos.users.as_ref(), egress.user_id).await,
            slice::from_ref(&reply),
        )
        .await;
        // An agent whose title cannot be read still wrote: with no name at all
        // the asker would not be pushed that the answer landed.
        let answered_by = reply.answered_by.is_some().then(|| {
            titles
                .into_values()
                .next()
                .unwrap_or_else(|| WRITTEN_BY_PLATFORM.to_owned())
        });
        let locale = resolve_turn_locale(None, &question.content, &profile.locale).await;
        Ok(StoredAnswer::of(
            (profile, locale),
            egress.turn_id,
            conversation,
            (&question, reply),
            answered_by,
        ))
    }

    /// Finish a row already answered by a row other than its own reply: a
    /// notice, or a reply stored under an id of its own. Nothing is copied
    /// into the room: the row may be a post the room never asked for.
    /// `false` when the turn has no answer on file. A question asked
    /// privately is answered only by the reply naming it (carnet#2048), so a
    /// post that landed in its thread first is not taken for it.
    async fn settled_as_answered(
        rebuilt: &Rebuilt,
        held: &HeldRow,
        row: &ResumableTurnRow,
    ) -> bool {
        let Some(question) = row.question_message_id.as_deref() else {
            return false;
        };
        if !turn_already_answered(&rebuilt.egress.thread(), Some(question)).await {
            return false;
        }
        info!(row_id = %row.id, "in-app turn already answered in its thread");
        held.finish(&rebuilt.egress.resources).await;
        true
    }

    /// Serve a rebuilt turn under its row's lease, and settle the row.
    async fn serve(rebuilt: Rebuilt, held: HeldRow, question: Option<String>) -> TurnClose {
        let Rebuilt {
            egress,
            profile,
            request,
        } = rebuilt;
        let resources = Arc::clone(&egress.resources);
        let stop = TurnStop::armed();
        // The question an earlier write put on file: a run refused before it
        // reached it still closes it.
        let stored = question.clone();
        let leased = held.leased(&resources, egress.turn_id, question);
        let hooks = pipeline::PipelineHooks {
            // The athlete can still stop it: `POST …/stop` is filed in the
            // database, so it reaches this run on whichever instance.
            stop: Some(Arc::clone(&stop)),
            recorded: Some(leased.hook()),
            ..pipeline::PipelineHooks::none()
        };
        let ctx = resources.chat_pipeline_context();
        let heartbeat = held.heartbeat(&resources);
        let conversation_id = egress.conversation.id.clone();
        let lock = acquire_turn_lock(&conversation_id);
        let drain = resources.common.turns.drain_token();
        let run = Box::pin(async {
            let held_lock = lock.lock().await;
            let served =
                pipeline::execute(&ctx, egress.turn_request(&request, hooks), &profile).await;
            if let Err(error) = &served {
                if !leased.superseded() {
                    close_failed_turn(
                        &egress.thread(),
                        &stop,
                        stored.as_deref(),
                        FailedTurn::of(error),
                        &profile.locale,
                    )
                    .await;
                }
            }
            drop(held_lock);
            served
        });
        let outcome = tokio::select! {
            biased;
            served = run => Some(served),
            () = drain.cancelled() => None,
        };
        drop(heartbeat);
        evict_idle_turn_lock(&conversation_id, &lock);
        // A run the drain cut after it sent a write is not run again.
        let wrote = outcome.is_none()
            && TurnStop::dispatched_a_write(&ctx, egress.tenant_id, egress.turn_id);
        match outcome {
            Some(Ok(served)) => {
                // A question asked privately is delivered where its asker
                // asked it from, once its reply is stored (carnet#2048), by
                // the run that takes the row off file: while the row stands,
                // another run settles the turn and delivers it.
                if held.finish(&resources).await {
                    Box::pin(deliver_private_answer(
                        &resources,
                        egress.user_id,
                        egress.tenant_id,
                        &served,
                    ))
                    .await;
                }
                TurnClose::Finished
            }
            // Another run holds the row and answers; this one settles nothing.
            Some(Err(_)) if leased.superseded() => TurnClose::HandedOff,
            Some(Err(e)) => {
                warn!(error = %e, row_id = %held.row_id, "delivered in-app turn failed; its question is closed");
                // It may have failed after its reply was stored: the reply is
                // then owed what a cut run's is, its room copies and its asker.
                if closed_on_its_reply(&egress, profile.surface).await {
                    close_on_its_reply(&egress, &profile, &held, stored.as_deref()).await;
                } else {
                    held.finish(&resources).await;
                }
                TurnClose::Finished
            }
            None if held.has_attempts_left() && !wrote => {
                held.release(&resources).await;
                TurnClose::HandedOff
            }
            None => {
                close_cut_turn(&egress, &profile, &held, stored.as_deref()).await;
                TurnClose::Finished
            }
        }
    }

    /// Close a turn the drain cut for good and finish its row: on its reply
    /// when it is stored, else with the interrupted notice.
    async fn close_cut_turn(
        egress: &TurnEgress,
        profile: &pipeline::SurfaceProfile,
        held: &HeldRow,
        question: Option<&str>,
    ) {
        if closed_on_its_reply(egress, profile.surface).await {
            close_on_its_reply(egress, profile, held, question).await;
            return;
        }
        close_unanswered_turn(&egress.thread(), question, &profile.locale).await;
        held.finish(&egress.resources).await;
    }

    /// Rebuild what the turn's first run was served as from its row.
    ///
    /// The row carries only what the request said; everything the request
    /// read — the conversation, whether it is a direct message, the quote's
    /// gates — is read again now, as a fresh request would.
    async fn rebuild(
        resources: &Arc<ServerContext>,
        tenant_id: TenantId,
        row: &ResumableTurnRow,
    ) -> Rebuild {
        let (Ok(user_id), Ok(turn_id)) =
            (Uuid::parse_str(&row.user_id), Uuid::parse_str(&row.turn_id))
        else {
            warn!(row_id = %row.id, "recorded in-app turn carries malformed ids; finishing it");
            return Rebuild::Gone;
        };
        let conversation = match load_conversation(resources, tenant_id, row).await {
            Ok(conversation) => conversation,
            Err(rebuild) => return rebuild,
        };
        let request = request_of(row);
        let quote = match requote(resources, &conversation, user_id, &request).await {
            Ok(quote) => quote,
            Err(e) => {
                warn!(error = %e, row_id = %row.id, "recorded in-app turn's quote no longer passes; finishing it");
                return Rebuild::Gone;
            }
        };
        let is_direct_message =
            CallRoom::of_conversation(&resources.common.repos, &conversation, true)
                .await
                .is_private();
        let (surface, transport) = match row.surface.as_deref() {
            Some("mobile") => (SurfaceId::Mobile, Transport::MobileApp),
            _ => (SurfaceId::Web, Transport::WebApp),
        };
        let profile = pipeline::SurfaceProfile::resolve(&pipeline::SurfaceRequest {
            surface,
            locale: row.locale.clone(),
            transport: None,
            prose_contract: None,
        });
        Rebuild::Ready(Box::new(Rebuilt {
            egress: TurnEgress {
                resources: Arc::clone(resources),
                conversation,
                is_direct_message,
                user_id,
                tenant_id,
                turn_id: ConversationTurnId::from_uuid(turn_id),
                channel_type: row.channel.clone(),
                transport,
                quote,
                // Only an athlete's own session is recorded, never an admin's
                // support session nor an outside caller's credential.
                support_session: None,
                caller: CallerCredential {
                    kind: CredentialKind::FirstPartySession,
                    client_id: None,
                    binding: None,
                    package_grant_id: None,
                },
            },
            profile,
            request,
        }))
    }

    /// The row's conversation, read for its participant as a request would.
    async fn load_conversation(
        resources: &ServerContext,
        tenant_id: TenantId,
        row: &ResumableTurnRow,
    ) -> Result<ConversationRecord, Rebuild> {
        let read = resources
            .common
            .repos
            .chat
            .get_conversation(&row.conversation, &row.user_id, tenant_id)
            .await;
        match read {
            Ok(Some(conversation)) => Ok(conversation),
            Ok(None) => {
                info!(row_id = %row.id, "recorded in-app turn's conversation is gone; finishing it");
                Err(Rebuild::Gone)
            }
            Err(e) => {
                warn!(error = %e, row_id = %row.id, "recorded in-app turn's conversation could not be read; handing it back");
                Err(Rebuild::Unavailable)
            }
        }
    }

    /// The request the row recorded, as the send route received it.
    fn request_of(row: &ResumableTurnRow) -> SendMessageRequest {
        let origin = row
            .input_source
            .clone()
            .and_then(|source| {
                serde_json::from_value::<ClientInputSource>(Value::String(source)).ok()
            })
            .unwrap_or_default();
        SendMessageRequest {
            content: row.text_content.clone(),
            origin,
            quote_entry_id: row.quote_entry_id.clone(),
        }
    }

    /// The room words the request quotes, verified again under the thread's
    /// coaching gates as they stand now.
    async fn requote(
        resources: &ServerContext,
        conversation: &ConversationRecord,
        user_id: Uuid,
        request: &SendMessageRequest,
    ) -> Result<Option<RoomQuote>, AppError> {
        let Some(entry_id) = request.quote_entry_id.as_deref() else {
            return Ok(None);
        };
        verify_room_quote(
            &resources.common.repos,
            conversation,
            user_id,
            entry_id,
            &request.content,
        )
        .await
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_words_are_a_command_only_outside_a_room() {
        assert!(
            plain_command(true, "Help!"),
            "bug: a card asked for in plain words is recorded as a question"
        );
        assert!(
            !plain_command(false, "Help!"),
            "bug: a room's question is not recorded, so a lost instance loses its answer"
        );
        assert!(!plain_command(true, "how was my week?"));
    }

    #[test]
    fn only_an_athletes_own_question_in_an_app_is_recorded() {
        let ask = "how was my week?";
        assert!(
            recordable_caller(
                Transport::WebApp,
                CredentialKind::FirstPartySession,
                false,
                ask
            ),
            "an athlete's own web-app question is recorded"
        );
        assert!(
            recordable_caller(
                Transport::MobileApp,
                CredentialKind::FirstPartySession,
                false,
                ask
            ),
            "an athlete's own mobile-app question is recorded"
        );
        for (transport, kind) in [
            (Transport::ApiKey, CredentialKind::ApiKey),
            (Transport::McpHttp, CredentialKind::McpToken),
            (Transport::WebApp, CredentialKind::OAuthGrant),
        ] {
            assert!(
                !recordable_caller(transport, kind, false, ask),
                "bug: an outside caller's turn ({kind:?}) is recorded and re-run after it hung up"
            );
        }
        assert!(
            !recordable_caller(
                Transport::WebApp,
                CredentialKind::FirstPartySession,
                true,
                ask
            ),
            "bug: an admin's support session is recorded and outlives the admin"
        );
        assert!(
            !recordable_caller(
                Transport::WebApp,
                CredentialKind::FirstPartySession,
                false,
                "/group invite"
            ),
            "bug: a slash command is recorded, so a re-run would run it twice"
        );
        assert!(
            !recordable_caller(
                Transport::MobileApp,
                CredentialKind::FirstPartySession,
                false,
                "ex:0:0"
            ),
            "bug: a tapped suggestion is recorded, so a re-run would act on it twice"
        );
    }
}
