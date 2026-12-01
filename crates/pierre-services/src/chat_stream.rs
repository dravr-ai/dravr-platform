// ABOUTME: The one live vocabulary of a chat turn — progress, prose deltas, blocks, and the terminal frame
// ABOUTME: Shared by the pipeline that produces the events and the route that serializes them as SSE frames
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The turn event stream.
//!
//! One rail carries everything a client learns while a turn runs and when it
//! ends: the stages and tool calls the pipeline is working through, the
//! assistant text as the model produces it, each renderable block the reply
//! resolved to, and exactly one terminal event. There is no second stream to
//! correlate against and no per-turn handshake to open one.
//!
//! [`TurnEvent::frame`] owns the wire naming, so the event a producer emits
//! and the SSE frame a client reads cannot drift apart: adding a variant
//! forces its frame name to be decided in the same place.
//!
//! The type is deliberately decoupled from `embacle::HeadlessStreamEvent` and
//! from the HTTP crate's response DTOs — the terminal payloads arrive
//! pre-serialized — so neither the tool-loop crates nor the pipeline take a
//! dependency on the other's types through this hop.

use pierre_core::errors::{AppError, ErrorCode};
use serde_json::{json, Value};
use tokio::sync::mpsc;

/// Where a piece of progress came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressKind {
    /// A pipeline stage — prompt assembly, dispatch, and the rest of the
    /// turn's fixed sequence.
    Stage,
    /// A tool the model asked for during the turn's tool loop.
    Tool,
}

impl ProgressKind {
    /// The wire word for this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Tool => "tool",
        }
    }
}

/// One thing the turn is doing right now.
///
/// A snapshot of the activity's latest known state rather than a delta, so a
/// consumer can either accumulate by `id` or simply render the most recent
/// one it received.
#[derive(Debug, Clone)]
pub struct TurnProgress {
    /// Whether this is a pipeline stage or a tool call.
    pub kind: ProgressKind,
    /// Stable identifier: the stage's name, or the tool call's protocol id.
    pub id: String,
    /// What to name in a status line — the stage name, or the tool's title.
    pub title: String,
    /// Latest state, in the producer's own vocabulary: `"started"` /
    /// `"finished"` for a stage, and the ACP call state (`"Pending"`,
    /// `"InProgress"`, `"Completed"`, `"Failed"`) for a tool — plus
    /// [`TOOL_STATUS_NOT_RUN`], which the platform's own tool loops add.
    pub status: String,
    /// For a tool call, what the step does for the athlete, as a catalogue
    /// key (`chat.turn.step.*`) the server chose from the tool
    /// (`pierre_tool_runtime::turn_step::for_tool`); `None` for a stage. A client
    /// translates it and never maps the tool name itself (carnet#1887).
    pub step: Option<&'static str>,
}

impl TurnProgress {
    /// A pipeline stage entering `status`.
    #[must_use]
    pub fn stage(name: &str, status: &str) -> Self {
        Self {
            kind: ProgressKind::Stage,
            id: name.to_owned(),
            title: name.to_owned(),
            status: status.to_owned(),
            step: None,
        }
    }

    /// A tool call observed by the tool loop, as step `step` (its catalogue
    /// key).
    #[must_use]
    pub const fn tool(id: String, title: String, status: String, step: &'static str) -> Self {
        Self {
            kind: ProgressKind::Tool,
            id,
            title,
            status,
            step: Some(step),
        }
    }
}

/// Status a stage reports as it is entered.
pub const STAGE_STATUS_STARTED: &str = "started";
/// Status a stage reports as it is left.
pub const STAGE_STATUS_FINISHED: &str = "finished";

/// Status a tool call reports as it starts running — the ACP word, so a
/// client reads a call from either tool loop the same way.
pub const TOOL_STATUS_IN_PROGRESS: &str = "InProgress";
/// Status a tool call reports when it ran and succeeded (ACP's word).
pub const TOOL_STATUS_COMPLETED: &str = "Completed";
/// Status a tool call reports when it ran and failed (ACP's word).
pub const TOOL_STATUS_FAILED: &str = "Failed";
/// Status a started tool call reports when it never ran after all: the
/// runtime Guardian blocked it.
///
/// Not an ACP state — ACP has none for a call withdrawn before it ran — so
/// the platform names its own, and a client takes the step off the trail
/// rather than checking it off.
pub const TOOL_STATUS_NOT_RUN: &str = "NotRun";

/// One event on a turn's stream.
///
/// A turn emits any number of [`Self::Progress`], [`Self::ProseDelta`],
/// [`Self::ProseRetract`] and [`Self::Block`] events, then exactly one of
/// [`Self::Done`], [`Self::Failed`] or [`Self::Queued`]. Nothing follows the
/// terminal event.
#[derive(Debug, Clone)]
pub enum TurnEvent {
    /// A stage or tool call reported its latest state.
    Progress(TurnProgress),
    /// The next slice of assistant text to append to the in-flight bubble.
    ProseDelta(String),
    /// Every slice of text sent so far will not be the reply: the in-flight
    /// bubble is emptied, and any delta after this one starts it afresh.
    ///
    /// Sent when streamed text turns out to be something other than the
    /// answer — words before a tool call, a stream the provider broke off
    /// before the turn re-runs on another tier, a refusal, a reply a later
    /// check replaces. The `done` frame still carries the reply itself.
    ProseRetract,
    /// One renderable piece of the reply, in the order the server decided it.
    ///
    /// Pre-serialized because the block shape is owned by the HTTP layer's
    /// response DTOs, which sit above this crate.
    Block(Value),
    /// The turn finished. Carries the whole turn envelope — the same document
    /// a non-streaming caller receives as the response body.
    Done(Value),
    /// The turn did not finish. Carries the sanitized, client-safe refusal
    /// and the stable code a client words it by; raw internals never reach
    /// this variant.
    Failed(TurnFailure),
    /// The turn is on file but will not be answered on this stream: an older
    /// turn of the thread still holds it, and a later delivery answers it in
    /// the thread (carnet#1352). Carries the server-rendered sentence that
    /// tells the athlete so, in their language, and the catalogue key it was
    /// rendered from. Not a failure: sending the question again would ask it
    /// twice.
    Queued(TurnQueued),
}

/// A turn that will be answered in the thread rather than on its stream, as
/// a client may read it.
#[derive(Debug, Clone)]
pub struct TurnQueued {
    /// The catalogue key [`Self::message`] was rendered from.
    pub key: &'static str,
    /// The sentence the athlete reads, in their language.
    pub message: String,
}

/// Why a turn did not finish, as a client may read it.
///
/// The same facts a refused non-streaming request answers with — the status
/// it maps to, the stable error code, the sanitized message and the
/// structured `details` — so a client reads a failure identically whichever
/// side of the stream it fell. The `code` is the contract: a client maps it to
/// a sentence from its own catalogue, in the athlete's language, and a quota
/// refusal names the limit it hit and why (`details.limit_type`,
/// `details.reason`). The message is the server's English description, kept
/// for API callers and logs.
#[derive(Debug, Clone)]
pub struct TurnFailure {
    status: u16,
    code: ErrorCode,
    message: String,
    details: Option<Value>,
}

impl From<AppError> for TurnFailure {
    fn from(error: AppError) -> Self {
        Self {
            status: error.code.http_status(),
            code: error.code,
            message: error.sanitized_message(),
            details: error.details.map(|details| *details),
        }
    }
}

impl TurnEvent {
    /// Whether this event ends the stream.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(_) | Self::Queued(_))
    }

    /// Serialize this event as an SSE `(event name, data)` pair.
    ///
    /// The single place the wire names live. A client reads exactly these
    /// seven frame names off a turn body.
    #[must_use]
    pub fn frame(self) -> (&'static str, String) {
        match self {
            Self::Progress(progress) => {
                let mut frame = json!({
                    "kind": progress.kind.as_str(),
                    "id": progress.id,
                    "title": progress.title,
                    "status": progress.status,
                });
                if let (Some(step), Value::Object(fields)) = (progress.step, &mut frame) {
                    fields.insert("step".to_owned(), Value::from(step));
                }
                ("progress", frame.to_string())
            }
            Self::ProseDelta(delta) => ("delta", json!({ "delta": delta }).to_string()),
            Self::ProseRetract => ("retract", json!({}).to_string()),
            Self::Block(block) => ("block", block.to_string()),
            Self::Done(turn) => ("done", turn.to_string()),
            Self::Failed(failure) => {
                let mut frame = json!({
                    "error": failure.message,
                    "status": failure.status,
                    "code": failure.code,
                });
                if let (Some(details), Value::Object(fields)) = (failure.details, &mut frame) {
                    fields.insert("details".to_owned(), details);
                }
                ("failed", frame.to_string())
            }
            Self::Queued(queued) => (
                "queued",
                json!({ "key": queued.key, "message": queued.message }).to_string(),
            ),
        }
    }
}

/// Sink the pipeline and the tool loop forward [`TurnEvent`]s into.
///
/// A plain `tokio::sync::mpsc::UnboundedSender` rather than a trait so the
/// route layer can drop the receiver to abort the stream (the closed channel
/// surfaces as a benign send error upstream), and so the terminal event rides
/// the same ordered channel as everything before it.
pub type TurnEventSink = mpsc::UnboundedSender<TurnEvent>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_turn_ends_on_its_own_frame_and_not_on_a_failure() {
        let event = TurnEvent::Queued(TurnQueued {
            key: "messaging.turn_queued",
            message: "Ta question est enregistrée.".to_owned(),
        });
        assert!(
            event.is_terminal(),
            "bug: a queued turn leaves the stream open"
        );
        let (name, data) = event.frame();
        assert_eq!(
            name, "queued",
            "bug: a queued turn reads as a failure and invites a resend"
        );
        let frame: Value = serde_json::from_str(&data).expect("queued frame is JSON");
        assert_eq!(
            frame,
            json!({"key": "messaging.turn_queued", "message": "Ta question est enregistrée."}),
            "the queued frame carries its key and its sentence"
        );
    }

    fn progress_frame(progress: TurnProgress) -> Value {
        let (name, data) = TurnEvent::Progress(progress).frame();
        assert_eq!(
            name, "progress",
            "a bug: progress rides the `progress` frame"
        );
        serde_json::from_str(&data).expect("progress frame is JSON")
    }

    #[test]
    fn a_tool_frame_carries_its_step_key_beside_the_tool_name() {
        let frame = progress_frame(TurnProgress::tool(
            "call-1".to_owned(),
            "get_training_plan".to_owned(),
            TOOL_STATUS_IN_PROGRESS.to_owned(),
            "chat.turn.step.readPlan",
        ));
        assert_eq!(
            frame,
            json!({
                "kind": "tool",
                "id": "call-1",
                "title": "get_training_plan",
                "status": "InProgress",
                "step": "chat.turn.step.readPlan",
            }),
            "a bug: the tool frame carries its step beside the tool id"
        );
    }

    #[test]
    fn a_stage_frame_carries_no_step() {
        let frame = progress_frame(TurnProgress::stage("prompt_assembly", STAGE_STATUS_STARTED));
        assert_eq!(
            frame,
            json!({
                "kind": "stage",
                "id": "prompt_assembly",
                "title": "prompt_assembly",
                "status": "started",
            }),
            "a bug: a stage frame names no step"
        );
    }
}
