// ABOUTME: The clean-room writer: a write a turn's reads of other members hold is composed where none of their data was read
// ABOUTME: The writer a chat pipeline implements, the turn's one use of it, and the chokepoint's pending answer and target slot
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The clean-room writer (carnet#2041)
//!
//! A chat turn that read another member's data holds the writes that would
//! carry it onto an account: a free-text write onto the caller's own account
//! (`coach_seat::after_member_read_refusal`), one onto an athlete the call
//! names while the topic drew on someone else too
//! (`coach_seat::after_member_read_athlete_refusal`), and in a coach's
//! thread about one athlete, every write onto the coach's own account
//! ([`TurnSeat::AthleteThread`](crate::coach_seat::TurnSeat::AthleteThread)).
//!
//! On a turn that answers a stored question, such a write is not refused. The
//! turn's [`TurnWriter`] hands it to a [`CleanRoomWriter`], which composes it
//! afresh from the person's own words and the rows that drew on nothing but
//! the write's target and them: the write lands where it was asked, made from
//! nothing of anyone else's. Pass 1 hands over only the tool's name and whose
//! account it lands on ([`HeldWrite`]), never its arguments or its text.
//!
//! - **In-process tier.** The dispatch chokepoint answers the held call with
//!   a pending answer ([`pending_answer`]); the tool loop runs the clean room
//!   once the round's calls are dispatched, on the same task, and puts its
//!   answer in the pending one's place before the round's rows are written
//!   (`function_dispatch`).
//! - **Loopback tiers.** A call an agent makes over MCP runs on the tool
//!   host's own task: the clean room runs inside the call, bounded by
//!   [`LOOPBACK_DEADLINE`].
//!
//! A turn runs one clean room at most: a second held write is refused
//! ([`second_write_refusal`]). Where no writer is present — a turn the
//! platform composed, a one-shot `/mcp` or A2A call, a clean room itself —
//! the listing and dispatch hold these writes as they always did
//! ([`HeldWrites::Withheld`]), so a turn never lists a write it would refuse
//! (carnet#1511 I7).
//!
//! Inside the clean room, its executor carries a [`CleanRoomCall`]: the held
//! write runs once, onto its target alone, and not after the clean room's
//! deadline; its answer is what pass 1 reads. Its tool loop runs under the
//! turn's key and settles none of the turn's signals: what pass 1 and the
//! clean room left there (a reconnect offer, a consent switch, a Guardian
//! block) is settled once, by the turn's own loop.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use pierre_providers::ai_scope::{self, Provenance};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio::task::futures::TaskLocalFuture;
use tokio::time::Instant;
use uuid::Uuid;

use crate::coach_seat;
use crate::guardian::{GuardianTurns, TurnKey};
use crate::protocol::types::{failed_dispatch, stamped_state_block, UniversalResponse};
use crate::protocols::ProtocolError;

/// How long a clean room run inside a loopback call may take before it
/// writes nothing.
///
/// Shorter than the loopback's own bound on one call, so a clean room that
/// runs out of time answers the agent rather than being cut.
pub const LOOPBACK_DEADLINE: Duration = Duration::from_secs(75);

/// The `metadata` key of an answer the chokepoint gave about a held write.
const CLEAN_ROOM_KEY: &str = "clean_room";

/// [`CLEAN_ROOM_KEY`]'s value on a held call's pending answer.
const PENDING: &str = "pending";

/// [`CLEAN_ROOM_KEY`]'s value on a clean room's answer that wrote nothing.
const NOTHING_WRITTEN: &str = "nothing_written";

/// Why a write was held, and so whose account it lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldOn {
    /// The caller's own account, on a turn that read another member.
    OwnAccount,
    /// An athlete the call names, on a turn that drew on another member too.
    NamedAthlete,
    /// The coach's own account, from their thread about one athlete.
    CoachInAthleteThread,
}

/// A write a turn held, as its clean room receives it: the tool, and whose
/// account it lands on. Never pass 1's arguments or text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldWrite {
    /// The held write's tool.
    pub tool_name: String,
    /// Whose account it lands on: the caller's own, or the athlete it named.
    pub target: Uuid,
    /// Why it was held.
    pub on: HeldOn,
}

/// What a clean room made of a held write.
#[derive(Debug, Clone)]
pub enum CleanRoomOutcome {
    /// The write ran: its answer, whatever it was.
    Written(UniversalResponse),
    /// Nothing was written, and why, in one line for the agent that asked.
    NothingWritten(String),
}

impl CleanRoomOutcome {
    /// The answer pass 1 reads: the write's own, or a non-error "nothing
    /// written: <why>".
    #[must_use]
    pub(crate) fn into_answer(self) -> UniversalResponse {
        match self {
            Self::Written(answer) => answer,
            Self::NothingWritten(why) => UniversalResponse {
                success: true,
                result: Some(json!({
                    "written": false,
                    "status": format!("nothing written: {why}"),
                })),
                error: None,
                metadata: Some(marked(NOTHING_WRITTEN)),
            },
        }
    }
}

/// Composes a held write in a clean room (carnet#2041).
///
/// Implemented by the chat pipeline, where the history and the model are.
/// [`TurnWriter`] calls it inside a fresh provenance scope: everything the
/// clean room reads, its history included, is recorded there and passed up
/// to the turn when it ends.
#[async_trait]
pub trait CleanRoomWriter: Send + Sync {
    /// Compose `held` from the person's own words and the rows that drew on
    /// nothing but them and its target, and run it, by `deadline` when one
    /// bounds the call it runs inside.
    async fn write(&self, held: HeldWrite, deadline: Option<Instant>) -> CleanRoomOutcome;
}

/// How a turn treats a write its member reads, or its seat, would hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HeldWrites {
    /// Withheld from the listing and refused at dispatch: a turn with no
    /// clean-room writer.
    #[default]
    Withheld,
    /// Listed, and composed by the turn's clean-room writer when called.
    Composed,
}

/// One chat turn's clean-room writer, and its one use.
///
/// Cloned onto every executor of the turn — the pipeline's own and a
/// loopback session's — so a turn runs one clean room whichever of them
/// takes a held write first.
#[derive(Clone)]
pub struct TurnWriter {
    /// The writer.
    writer: Arc<dyn CleanRoomWriter>,
    /// Whether the turn's clean room was taken.
    taken: Arc<AtomicBool>,
}

/// What dispatch does with a held write.
#[derive(Debug)]
pub(crate) enum Hold {
    /// The turn's clean room is spent: refuse the write.
    Spent,
    /// The write waits for its round's end ([`settling_round`]).
    Pending,
    /// Compose the write now.
    Now(HeldWrite),
}

impl fmt::Debug for TurnWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnWriter")
            .field("taken", &self.taken)
            .finish_non_exhaustive()
    }
}

impl TurnWriter {
    /// The writer of one turn, not yet used.
    #[must_use]
    pub fn new(writer: Arc<dyn CleanRoomWriter>) -> Self {
        Self {
            writer,
            taken: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Take the turn's clean room for `held`: to wait for the round's end
    /// when the call is dispatched in a round the in-process loop settles,
    /// else to compose now. Spent once taken.
    pub(crate) fn hold(&self, held: HeldWrite) -> Hold {
        if self.taken.swap(true, Ordering::AcqRel) {
            return Hold::Spent;
        }
        match SETTLES_ROUND.try_with(Arc::clone) {
            Ok(round) => {
                *round.lock().unwrap_or_else(PoisonError::into_inner) = Some(held);
                Hold::Pending
            }
            Err(_) => Hold::Now(held),
        }
    }

    /// Compose `held` in a clean room under the turn `key`, by `deadline`.
    ///
    /// The clean room asks again what pass 1 read, so the turn forgets the
    /// reads it served first: a repeat would be answered with a pointer to a
    /// result the clean room never saw. It runs in a fresh provenance scope,
    /// which passes what it read up to the turn when it ends; its reads join
    /// the round it answers too.
    pub(crate) async fn compose(
        &self,
        held: HeldWrite,
        deadline: Option<Instant>,
        (turns, key): (&GuardianTurns, &TurnKey),
    ) -> UniversalResponse {
        turns.forget_served_reads(key);
        let fresh = Provenance::new();
        let outcome = Box::pin(ai_scope::tracking(
            fresh.clone(),
            self.writer.write(held, deadline),
        ))
        .await;
        for read in fresh.carried_reads() {
            ai_scope::note_round_read(read);
        }
        outcome.into_answer()
    }
}

tokio::task_local! {
    /// Set while the in-process tool loop dispatches one round: a held write
    /// waits here for the round's end rather than run inside dispatch.
    static SETTLES_ROUND: Arc<Mutex<Option<HeldWrite>>>;
    /// The held-write slot of the in-flight tool call, scoped by the dispatch
    /// chokepoint around each tool body.
    static HELD_SLOT: Option<HeldSlot>;
}

/// Run one round of the in-process tool loop's calls, answering the write a
/// pending answer among them waits on ([`pending_answer`]), if one does.
#[cfg(feature = "client-chat")]
pub(crate) async fn settling_round<F: Future>(round: F) -> (F::Output, Option<HeldWrite>) {
    let held = Arc::new(Mutex::new(None));
    let output = SETTLES_ROUND.scope(Arc::clone(&held), round).await;
    let held = held.lock().unwrap_or_else(PoisonError::into_inner).take();
    (output, held)
}

/// What a tool body hands its chokepoint about a held write, or is held to.
#[derive(Debug, Clone)]
pub(crate) enum HeldSlot {
    /// A call on a turn with a writer: a body that holds its write onto a
    /// named athlete names them here.
    Holds(Arc<Mutex<Option<Uuid>>>),
    /// The clean room's held write: it lands onto this account alone.
    WritesOnto(Uuid),
}

impl HeldSlot {
    /// A fresh slot for a call on a turn with a writer.
    pub(crate) fn holding() -> Self {
        Self::Holds(Arc::new(Mutex::new(None)))
    }

    /// The athlete the body held its write onto, if it did.
    pub(crate) fn held_onto(&self) -> Option<Uuid> {
        match self {
            Self::Holds(target) => *target.lock().unwrap_or_else(PoisonError::into_inner),
            Self::WritesOnto(_) => None,
        }
    }
}

/// Run a tool body with `slot` as its held-write slot: `None` for a call that
/// has none, which also hides the slot of any call around it.
///
/// The scope itself, not an `async fn` around it, for the reason
/// [`crate::turn_end::with_handoff`] gives.
pub(crate) fn with_held_slot<F: Future>(
    slot: Option<HeldSlot>,
    body: F,
) -> TaskLocalFuture<Option<HeldSlot>, F> {
    HELD_SLOT.scope(slot, body)
}

/// For a body whose write onto `athlete` the topic's reads hold: hand it to
/// the turn's clean room, answering whether one takes it. The body still
/// returns its refusal; the chokepoint answers in its place.
pub(crate) fn hold_named_write(athlete: Uuid) -> bool {
    HELD_SLOT
        .try_with(|slot| match slot {
            Some(HeldSlot::Holds(target)) => {
                *target.lock().unwrap_or_else(PoisonError::into_inner) = Some(athlete);
                true
            }
            Some(HeldSlot::WritesOnto(_)) | None => false,
        })
        .unwrap_or(false)
}

/// For a body about to write onto `athlete`: the account the clean room's
/// write lands onto, when it is another.
pub(crate) fn writes_onto_another(athlete: Uuid) -> Option<Uuid> {
    HELD_SLOT
        .try_with(|slot| match slot {
            Some(HeldSlot::WritesOnto(target)) if *target != athlete => Some(*target),
            _ => None,
        })
        .ok()
        .flatten()
}

/// What a clean room's write lands onto someone other than its target is
/// answered with.
#[must_use]
pub(crate) fn off_target_message(tool_name: &str) -> String {
    format!(
        "'{tool_name}' was not run: here it writes onto the account the person asked about \
         alone. Call it once more onto that account, or write nothing and say why."
    )
}

/// A metadata map marking an answer the chokepoint gave about a held write.
fn marked(value: &str) -> HashMap<String, Value> {
    HashMap::from([(CLEAN_ROOM_KEY.to_owned(), Value::String(value.to_owned()))])
}

/// The answer a held call gets while its write waits for the round's end.
#[must_use]
pub(crate) fn pending_answer() -> UniversalResponse {
    UniversalResponse {
        success: true,
        result: Some(json!({ "status": "composing" })),
        error: None,
        metadata: Some(marked(PENDING)),
    }
}

/// Whether `answer` is a held call's pending answer.
#[cfg(feature = "client-chat")]
#[must_use]
pub(crate) fn is_pending(answer: &UniversalResponse) -> bool {
    marked_as(answer, PENDING)
}

/// Whether `answer` is a clean room's answer that wrote nothing: no tool ran
/// for the turn.
#[cfg(feature = "client-chat")]
#[must_use]
pub(crate) fn wrote_nothing(answer: &UniversalResponse) -> bool {
    marked_as(answer, NOTHING_WRITTEN)
}

/// Whether `answer` carries the chokepoint's held-write mark `value`.
#[cfg(feature = "client-chat")]
fn marked_as(answer: &UniversalResponse, value: &str) -> bool {
    answer
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get(CLEAN_ROOM_KEY))
        .and_then(Value::as_str)
        == Some(value)
}

/// The refusal of a held write once the turn's clean room is spent: the
/// reads hold it as they always did, without a way out elsewhere.
///
/// True of this turn alone, so it is stamped as a refusal the conversation's
/// state caused: its row never replays as a fact (carnet#2041).
#[must_use]
pub(crate) fn second_write_refusal(held: &HeldWrite) -> UniversalResponse {
    let error_code = match held.on {
        HeldOn::CoachInAthleteThread => coach_seat::ATHLETE_THREAD_ERROR_CODE,
        HeldOn::OwnAccount | HeldOn::NamedAthlete => coach_seat::MEMBER_READ_ERROR_CODE,
    };
    stamped_state_block(UniversalResponse {
        success: false,
        result: Some(json!({
            "error_code": error_code,
            "reason": "clean_room_spent",
        })),
        error: Some(format!(
            "'{}' was not run: this conversation read other members' data, and this message \
             already had its one write composed apart from it. Say it can be written on the \
             person's next message.",
            held.tool_name
        )),
        metadata: None,
    })
}

/// The clean room one executor runs: the held write it may make, onto its
/// target alone, once, by its deadline, and the answer that write got.
#[derive(Debug, Clone)]
pub struct CleanRoomCall(Arc<CallState>);

#[derive(Debug)]
struct CallState {
    /// The held write and its target.
    held: HeldWrite,
    /// Whose turn it is.
    caller: Uuid,
    /// When a loopback call it runs inside needs its answer.
    deadline: Option<Instant>,
    /// Where the write stands.
    write: Mutex<WriteState>,
    /// Woken once the write is answered.
    answered: Notify,
}

#[derive(Debug, Clone)]
enum WriteState {
    /// Not dispatched yet.
    Waiting,
    /// Dispatched, not answered yet.
    Started,
    /// Answered.
    Answered(UniversalResponse),
}

impl CleanRoomCall {
    /// The clean room `caller`'s turn runs for `held`, by `deadline`.
    #[must_use]
    pub fn new(held: HeldWrite, caller: Uuid, deadline: Option<Instant>) -> Self {
        Self(Arc::new(CallState {
            held,
            caller,
            deadline,
            write: Mutex::new(WriteState::Waiting),
            answered: Notify::new(),
        }))
    }

    /// The write this clean room composes.
    #[must_use]
    pub fn held(&self) -> &HeldWrite {
        &self.0.held
    }

    /// Whether the write was dispatched: it is then awaited, never dropped.
    #[must_use]
    pub fn started(&self) -> bool {
        let state = self.state();
        !matches!(*state, WriteState::Waiting)
    }

    /// The write's answer, once it has one.
    #[must_use]
    pub fn answer(&self) -> Option<UniversalResponse> {
        let state = self.state();
        match &*state {
            WriteState::Answered(answer) => Some(answer.clone()),
            WriteState::Waiting | WriteState::Started => None,
        }
    }

    /// Wait for the write's answer.
    pub async fn answered(&self) -> UniversalResponse {
        loop {
            // Registered before the state is read, so an answer captured in
            // between still wakes it.
            let woken = self.0.answered.notified();
            if let Some(answer) = self.answer() {
                return answer;
            }
            woken.await;
        }
    }

    fn state(&self) -> MutexGuard<'_, WriteState> {
        self.0.write.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The refusal of a call to `tool_name` with `args` before it runs: the
    /// held write a second time, after the deadline, or onto someone other
    /// than its target. `None` lets it run; the held write is then started.
    ///
    /// `thread_names_target` is whether the clean room runs in a coach's
    /// thread about one athlete, whose plan tools act on that athlete with
    /// `athlete` left out: the target, for a write held onto them.
    pub(crate) fn gate(
        &self,
        tool_name: &str,
        args: &Value,
        thread_names_target: bool,
    ) -> Option<UniversalResponse> {
        let held = &self.0.held;
        if tool_name != held.tool_name {
            return None;
        }
        let mut state = self.state();
        if !matches!(*state, WriteState::Waiting) {
            return Some(refusal(format!(
                "'{tool_name}' was already called once here; it is not called again."
            )));
        }
        if self
            .0
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Some(refusal(format!(
                "'{tool_name}' was not run: the time for it ran out."
            )));
        }
        let names = coach_seat::names_an_athlete(args);
        let off_target = if held.target == self.0.caller {
            names
        } else {
            !names && !thread_names_target
        };
        if off_target {
            return Some(refusal(off_target_message(tool_name)));
        }
        *state = WriteState::Started;
        None
    }

    /// Keep what the held write answered, once it ran; whether this was
    /// that answer.
    pub(crate) fn capture(
        &self,
        tool_name: &str,
        answered: &Result<UniversalResponse, ProtocolError>,
    ) -> bool {
        if tool_name != self.0.held.tool_name {
            return false;
        }
        let mut state = self.state();
        if !matches!(*state, WriteState::Started) {
            return false;
        }
        *state = WriteState::Answered(match answered {
            Ok(answer) => answer.clone(),
            Err(error) => failed_dispatch(error),
        });
        drop(state);
        self.0.answered.notify_waiters();
        true
    }
}

/// A refusal inside a clean room, read by its own model.
fn refusal(message: String) -> UniversalResponse {
    UniversalResponse {
        success: false,
        result: Some(json!({ "error_code": "clean_room_refused" })),
        error: Some(message),
        metadata: None,
    }
}

/// Which role a turn's clean room gives an executor.
#[derive(Debug, Clone, Default)]
pub(crate) enum CleanRoomRole {
    /// None: a held write is refused (a turn the platform composed, a
    /// one-shot `/mcp` or A2A call, a nested dispatch).
    #[default]
    Absent,
    /// The turn's writer: a held write is composed in a clean room.
    Writer(TurnWriter),
    /// The executor of a clean room itself.
    Inside(CleanRoomCall),
}

impl CleanRoomRole {
    /// How a write this executor's turn would hold is treated.
    pub(crate) const fn held_writes(&self) -> HeldWrites {
        match self {
            Self::Writer(_) => HeldWrites::Composed,
            Self::Absent | Self::Inside(_) => HeldWrites::Withheld,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::types::state_block;

    #[derive(Debug)]
    struct Writes;

    #[async_trait]
    impl CleanRoomWriter for Writes {
        async fn write(&self, held: HeldWrite, _deadline: Option<Instant>) -> CleanRoomOutcome {
            CleanRoomOutcome::NothingWritten(held.tool_name)
        }
    }

    fn held(target: Uuid) -> HeldWrite {
        HeldWrite {
            tool_name: "save_training_plan".to_owned(),
            target,
            on: HeldOn::OwnAccount,
        }
    }

    #[cfg(feature = "client-chat")]
    #[tokio::test]
    async fn a_turn_takes_one_clean_room_and_a_round_waits_for_it() {
        let writer = TurnWriter::new(Arc::new(Writes));
        let caller = Uuid::new_v4();

        let (first, pending) = settling_round(async { writer.hold(held(caller)) }).await;
        assert!(
            matches!(first, Hold::Pending),
            "bug: a round the loop settles did not wait for its held write: {first:?}"
        );
        assert_eq!(
            pending,
            Some(held(caller)),
            "bug: the round's pending write is not the held one"
        );
        let second = writer.hold(held(caller));
        assert!(
            matches!(second, Hold::Spent),
            "bug: a second held write took the turn's clean room again: {second:?}"
        );
    }

    #[test]
    fn a_held_write_outside_a_round_is_composed_now() {
        let writer = TurnWriter::new(Arc::new(Writes));
        let caller = Uuid::new_v4();
        assert!(
            matches!(writer.hold(held(caller)), Hold::Now(_)),
            "bug: a loopback call's held write waited for a round no one settles"
        );
        assert!(
            matches!(writer.hold(held(caller)), Hold::Spent),
            "bug: a turn composed two held writes"
        );
    }

    #[test]
    fn the_clean_room_writes_once_onto_its_target_alone() {
        let caller = Uuid::new_v4();
        let call = CleanRoomCall::new(held(caller), caller, None);
        assert!(
            call.gate("get_activities", &json!({}), false).is_none(),
            "bug: a read was refused by the write's gate"
        );
        assert!(
            call.gate("save_training_plan", &json!({ "athlete": "Bea" }), false)
                .is_some(),
            "bug: a write held onto the caller's own account landed on a named athlete"
        );
        assert!(!call.started(), "bug: a refused write counts as started");
        assert!(
            call.gate("save_training_plan", &json!({}), false).is_none(),
            "bug: the held write onto its target was refused"
        );
        let kept = call.capture(
            "save_training_plan",
            &Ok(UniversalResponse {
                success: true,
                result: Some(json!({ "saved": true })),
                error: None,
                metadata: None,
            }),
        );
        assert_eq!(
            call.answer().and_then(|answer| answer.result),
            Some(json!({ "saved": true })),
            "bug: the write's own answer was not kept"
        );
        assert!(kept, "bug: the write's own answer was not reported kept");
        assert!(
            !call.capture(
                "save_training_plan",
                &Ok(UniversalResponse {
                    success: true,
                    result: Some(json!({ "saved": "again" })),
                    error: None,
                    metadata: None,
                }),
            ),
            "bug: a second answer was reported kept"
        );
        assert_eq!(
            call.answer().and_then(|answer| answer.result),
            Some(json!({ "saved": true })),
            "bug: a second answer replaced the write's own"
        );
        assert!(
            call.gate("save_training_plan", &json!({}), false).is_some(),
            "bug: the held write ran twice"
        );
    }

    #[test]
    fn a_write_onto_a_named_athlete_names_them_or_runs_in_their_thread() {
        let (caller, alex) = (Uuid::new_v4(), Uuid::new_v4());
        let onto_alex = HeldWrite {
            on: HeldOn::NamedAthlete,
            ..held(alex)
        };
        let call = CleanRoomCall::new(onto_alex.clone(), caller, None);
        assert!(
            call.gate("save_training_plan", &json!({}), false).is_some(),
            "bug: a write held onto Alex landed on the caller's own plan"
        );
        let in_thread = CleanRoomCall::new(onto_alex, caller, None);
        assert!(
            in_thread
                .gate("save_training_plan", &json!({}), true)
                .is_none(),
            "bug: Alex's thread names her, and the write onto her was refused"
        );
    }

    #[test]
    fn a_clean_room_past_its_deadline_starts_no_write() {
        let caller = Uuid::new_v4();
        let call = CleanRoomCall::new(held(caller), caller, Some(Instant::now()));
        assert!(
            call.gate("save_training_plan", &json!({}), false).is_some(),
            "bug: a write started after the clean room's deadline"
        );
        assert!(!call.started(), "bug: a refused write counts as started");
    }

    #[test]
    fn a_second_held_write_is_refused_on_the_turns_state() {
        let refused = second_write_refusal(&held(Uuid::new_v4()));
        assert!(
            state_block(&refused),
            "bug: a spent clean room's refusal is not stamped, so it replays as a fact"
        );
        assert!(
            !state_block(&pending_answer()),
            "bug: a held write's pending answer reads as a refusal"
        );
    }

    #[test]
    fn nothing_written_is_no_error_and_says_why() {
        let answer =
            CleanRoomOutcome::NothingWritten("the question quotes another member".to_owned())
                .into_answer();
        assert!(answer.success, "bug: writing nothing reads as a failure");
        assert_eq!(
            answer
                .result
                .and_then(|result| result.get("status").cloned()),
            Some(json!("nothing written: the question quotes another member")),
            "bug: the answer does not say why nothing was written"
        );
    }

    #[cfg(feature = "client-chat")]
    #[test]
    fn nothing_written_is_marked_apart_from_the_pending_answer() {
        let answer =
            CleanRoomOutcome::NothingWritten("the question quotes another member".to_owned())
                .into_answer();
        assert!(
            wrote_nothing(&answer),
            "bug: an answer that wrote nothing is not marked"
        );
        assert!(
            !wrote_nothing(&pending_answer()),
            "bug: the pending answer reads as one that wrote nothing"
        );
    }

    #[tokio::test]
    async fn a_body_hands_its_named_target_to_the_slot_of_its_own_call_only() {
        let athlete = Uuid::new_v4();
        let slot = HeldSlot::holding();
        let held = with_held_slot(Some(slot.clone()), async { hold_named_write(athlete) }).await;
        assert!(
            held,
            "bug: a body on a turn with a writer could not hold its write"
        );
        assert_eq!(
            slot.held_onto(),
            Some(athlete),
            "bug: the chokepoint reads no target"
        );

        let outer = HeldSlot::holding();
        let nested = with_held_slot(
            Some(outer.clone()),
            with_held_slot(None, async { hold_named_write(athlete) }),
        )
        .await;
        assert!(
            !nested,
            "bug: a nested call held its write into the outer call's slot"
        );
        assert_eq!(
            outer.held_onto(),
            None,
            "bug: the outer call reads a nested call's target"
        );

        let onto = Uuid::new_v4();
        let other = with_held_slot(Some(HeldSlot::WritesOnto(onto)), async {
            writes_onto_another(athlete)
        })
        .await;
        assert_eq!(
            other,
            Some(onto),
            "bug: a clean room wrote onto another account"
        );
    }
}
