// ABOUTME: Hook traits for channel-specific side effects in the unified chat pipeline
// ABOUTME: ResponsePostProcess and ScenePublisher plug channel adapters into the pipeline edges
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Hook traits for channel-specific side effects.
//!
//! Per-surface behavior that involves side effects plugs into the pipeline
//! through these traits rather than appearing as conditional branches inside
//! [`super::run`]. This keeps the pipeline body linear and channel-agnostic.
//!
//! Two extension points:
//!
//! - [`ResponsePostProcess`] — transforms the final reply content before
//!   persistence. Every conversational surface installs the identity
//!   transform; the seam exists so a surface with a structured reply shape
//!   can parse it here rather than as a branch inside the pipeline body.
//! - [`ScenePublisher`] — turns a reply's chart specs into fetchable images.
//!   Wired by surfaces whose [`crate::BlockSupport::scene_raster`] is set;
//!   absent everywhere else, because a surface that draws a spec inline has
//!   nothing to publish.
//! - [`ClosingCard`] — a card the platform ends a post of its own on, parked
//!   by the routine engine and drawn by the turn (carnet#1793).
//! - [`RecordedTurn`] — the durable row a turn runs from, wired by a surface
//!   whose turn another run may take over (carnet#1352).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use pierre_database::repositories::ReplyFence;

use super::envelope::SceneImage;
pub use super::routine_card::report_change_declined;
pub use super::routine_card::{ClosingCard, CHANGE_OFFER_DAYS, UNANSWERED_BEFORE_OFFER};
use super::turn_stop::TurnStop;
use pierre_agui::AgUiSink;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use pierre_providers::ai_scope::Provenance;
pub use pierre_services::chat_stream::{
    ProgressKind, TurnEvent, TurnEventSink, TurnFailure, TurnProgress, TurnQueued,
    STAGE_STATUS_FINISHED, STAGE_STATUS_STARTED,
};

/// Synchronous, pure post-processing of the assistant reply content.
///
/// The pipeline calls [`ResponsePostProcess::transform`] after guardrails
/// and claim verification but before persistence. Conversational flows
/// return the content unchanged.
pub trait ResponsePostProcess: Send + Sync {
    /// Transform the raw reply content into its persisted form.
    fn transform(&self, raw: &str) -> String;
}

/// One reply's chart specs, addressed well enough to mint a signed URL per
/// block.
#[derive(Debug)]
pub struct ScenePublishRequest<'a> {
    /// JSON array of block specs as stored on the assistant message row.
    pub specs: &'a str,
    /// Conversation the message belongs to.
    pub conversation_id: &'a str,
    /// Author of the turn.
    pub user_id: &'a str,
    /// Tenant the conversation was written under — the same one the render
    /// route re-reads the message with, not the surface's owning tenant.
    pub tenant_id: TenantId,
    /// Assistant message row the specs are stored on.
    pub message_id: &'a str,
    /// Locale the axis labels must resolve in.
    pub locale: &'a str,
}

/// Publishes a reply's chart specs as fetchable images.
///
/// Implemented by the surfaces that cannot draw a spec inline and instead hand
/// their transport a URL to fetch. The pipeline calls it once per turn, after
/// the assistant message is durable — the specs are addressed by message id,
/// so there is nothing to publish before the row exists.
pub trait ScenePublisher: Send + Sync {
    /// Publish every spec in the request, in order. An empty result means the
    /// reply keeps the sentences the agent wrote around the chart.
    fn publish(&self, request: &ScenePublishRequest<'_>) -> Vec<SceneImage>;
}

/// The post of an athlete's question into their group's connected chat, owned,
/// so it can outlive the turn that stored the question.
pub type QuestionRelay = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A stored reply's copies into its group's room history and connected chat,
/// owned, so they can outlive the turn that stored the reply.
pub type ReplyCopies = Pin<Box<dyn Future<Output = AppResult<()>> + Send>>;

/// The durable row a turn runs from, which another run may take over.
///
/// A turn that outlives its request — an in-app turn whose athlete hung up, a
/// messaging turn a drain handed back — is recorded so a later run, on any
/// instance, answers it (carnet#1352). Two runs of one turn share its
/// question and must not both reply, and this is how the pipeline learns
/// both: stage 2 stores the question once and answers the stored row on every
/// later run, and the reply is written behind the row's lease
/// ([`Self::reply_fence`]), in the same transaction, so a run that lost the
/// row stores nothing.
#[async_trait]
pub trait RecordedTurn: Send + Sync {
    /// The athlete's question an earlier run of this turn stored and recorded,
    /// by message id: this run answers that row instead of storing it again.
    ///
    /// `None` when no run recorded one: on the turn's first run, or after a
    /// run cut before it did.
    fn stored_question(&self) -> Option<&str>;

    /// The question this run just stored, its room copy with it, for a later
    /// run to answer. A failure to record it is the implementation's to log:
    /// the turn goes on.
    ///
    /// `relay` runs only when this call is the one that recorded the question,
    /// so no run posts it into the chat twice. With a `relay`, the record and
    /// the post are carried to their end once started, even when the turn is
    /// dropped; without one, a turn dropped here may leave the question
    /// unrecorded, and the next run stores it again, which writes nothing twice
    /// (carnet#2136).
    async fn question_stored(&self, message_id: &str, relay: Option<QuestionRelay>);

    /// The lease the reply is written under: the write renews it first, in
    /// its own transaction, and stores nothing when the row is no longer
    /// this run's.
    fn reply_fence(&self) -> ReplyFence<'_>;

    /// The reply is stored; `copies` carries it into the group's room and
    /// connected chat. Once started they are carried to their end, even when
    /// the turn is dropped (carnet#2140).
    ///
    /// # Errors
    ///
    /// Returns what `copies` failed on.
    async fn reply_stored(&self, copies: ReplyCopies) -> AppResult<()>;

    /// The fenced write found the row in another run's hands: this run was
    /// stalled past its lease and stored no reply, and that run answers.
    fn lost_the_turn(&self);
}

/// AG-UI feedback wiring for a single turn.
///
/// The messaging surfaces' progress rail. A channel adapter constructs an
/// [`AgUiRun`] bound to a fresh `run_id` plus an [`AgUiSink`] (a
/// [`pierre_agui::BroadcastSink`] connected to the server-wide
/// [`pierre_agui::RunRegistry`]) and passes it through [`PipelineHooks`];
/// the pipeline emits lifecycle, step, and error events against that sink,
/// and `pierre_services::messaging_status_bridge` subscribes to the same
/// registry **in process** to drive Telegram/Slack/Discord placeholder edits.
/// Nothing subscribes over HTTP.
///
/// In-app surfaces do not use this: their progress rides the turn's own
/// stream as [`TurnEvent::Progress`], on the one body the reply arrives on.
pub struct AgUiRun<'a> {
    /// Stable identifier for this run. Shared with clients so they can
    /// subscribe to the matching SSE stream.
    pub run_id: String,
    /// Optional conversation/thread id, propagated verbatim into
    /// `RUN_STARTED`'s `thread_id` field.
    pub thread_id: Option<String>,
    /// Sink the pipeline emits events through. Implementations must
    /// filter and drop events they do not want forwarded.
    pub sink: &'a dyn AgUiSink,
}

impl fmt::Debug for AgUiRun<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgUiRun")
            .field("run_id", &self.run_id)
            .field("thread_id", &self.thread_id)
            .finish_non_exhaustive()
    }
}

/// What a reply the platform composed must have done to be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReplyAdmission {
    /// It grounded in data the turn put in front of the model: the rule of
    /// every post nobody asked for.
    #[default]
    Grounded,
    /// It may instead ask its owner a question: the turn runs a routine its
    /// owner built to be asked something ("how did you sleep?"), which reads
    /// no data to ask it.
    OwnersQuestion,
}

/// Whether a turn is offered tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolOffer {
    /// The tools its seat offers: every turn a person sent, and a platform
    /// post that reads its recipient's own data.
    #[default]
    Offered,
    /// None, and any call is refused: the platform read everything the turn
    /// may know and put it in the prompt (a routine about a roster), so no
    /// tool can put anything else in front of the model.
    None,
}

/// How the rows a turn stores are kept in its thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoredAs {
    /// As a turn of the conversation, replayed into the turns after it: every
    /// turn a person sent, and every platform post but one.
    #[default]
    Turn,
    /// As a notice, shown but never replayed: its reply and tool rounds are
    /// stamped [`pierre_core::models::NOTICE_FINISH_REASON`], so no later
    /// prompt reads them and none of their reads carries forward. A coach's
    /// morning brief, posted into their personal thread (carnet#1937).
    Notice,
}

/// Bundle of hooks a channel adapter passes to [`super::run`].
///
/// Each hook is optional; when absent, the corresponding stage runs a
/// no-op default.
pub struct PipelineHooks<'a> {
    /// Optional post-processor for the assistant reply content.
    pub response_post_process: Option<&'a dyn ResponsePostProcess>,
    /// Optional AG-UI progress feedback wiring. When present, the
    /// pipeline emits lifecycle, step, and error events against
    /// `agui.sink`.
    pub agui: Option<AgUiRun<'a>>,
    /// Optional sink for the turn's live event stream, set by a surface that
    /// reads frames. When present the pipeline reports each stage it enters
    /// and leaves, the tool loop reports each tool it runs whatever the
    /// provider, the reply text streams through it where the serving
    /// provider streams one, and every observation is forwarded as a
    /// [`TurnEvent`] so the route layer can wrap the stream in an SSE response.
    pub stream_sink: Option<TurnEventSink>,
    /// Optional chart publisher. Wired by surfaces whose
    /// [`crate::BlockSupport::scene_raster`] is set; the pipeline emits
    /// [`crate::ReplyBlock::SceneImage`] from what it returns.
    pub scene_publisher: Option<&'a dyn ScenePublisher>,
    /// Optional stop handle. Wired by the surfaces that give the athlete a
    /// stop control; with an armed one the turn watches its own question for
    /// a stopped notice and ends on it. A recording one only keeps the stored
    /// question, for the surface to close a failed turn with. Absent, the
    /// turn never reads for a stop.
    pub stop: Option<Arc<TurnStop>>,
    /// The platform put facts it computed into the prompt — a routine's
    /// findings — read under this provenance. The turn starts from it, so
    /// every row the turn writes is stamped with what the facts were drawn
    /// from (carnet#769), and a reply composed from them is grounded by
    /// construction
    /// ([`crate::stages::platform_grounding::Grounding::findings_supplied`]).
    pub supplied_findings: Option<Provenance>,
    /// What a platform-composed reply must have done to be stored
    /// ([`crate::stages::platform_grounding::admits_platform_reply`]). Read
    /// on no turn its user sent.
    pub admission: ReplyAdmission,
    /// Whether the turn is offered tools. [`ToolOffer::None`] seats its
    /// tools on [`pierre_tool_runtime::coach_seat::TurnSeat::NoTools`], so
    /// the declared list, the prompt's index and the executor all answer
    /// alike.
    pub tools: ToolOffer,
    /// The durable row the turn runs from, when another run may take it
    /// over ([`RecordedTurn`]). Absent, the turn stores its question and its
    /// reply unconditionally.
    pub recorded: Option<&'a dyn RecordedTurn>,
    /// How the rows the turn stores are kept: a turn of the conversation, or
    /// a notice no later turn replays ([`StoredAs`]).
    pub stored_as: StoredAs,
    /// A card the platform ends the reply on, when the turn is a post it
    /// composed itself: the offer to change the routine that is posting
    /// ([`ClosingCard`], carnet#1793). The platform words and draws it; no
    /// model is told of it. Read on no turn its user sent.
    pub closing_card: Option<&'a ClosingCard>,
}

impl fmt::Debug for PipelineHooks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipelineHooks")
            .field("agui", &self.agui)
            .field("stream_sink", &self.stream_sink)
            .field("stop", &self.stop)
            .field(
                "recorded",
                &self.recorded.map(|turn| turn.stored_question()),
            )
            .finish_non_exhaustive()
    }
}

impl PipelineHooks<'_> {
    /// Construct an empty hook set (all no-ops). Useful for tests.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            response_post_process: None,
            agui: None,
            stream_sink: None,
            scene_publisher: None,
            stop: None,
            supplied_findings: None,
            admission: ReplyAdmission::Grounded,
            tools: ToolOffer::Offered,
            recorded: None,
            stored_as: StoredAs::Turn,
            closing_card: None,
        }
    }
}

impl Default for PipelineHooks<'_> {
    fn default() -> Self {
        Self::none()
    }
}

/// Identity post-processor — returns the reply content unchanged.
///
/// The default for conversational flows (messaging and in-app chat).
#[derive(Debug)]
pub struct IdentityPostProcess;

impl ResponsePostProcess for IdentityPostProcess {
    fn transform(&self, raw: &str) -> String {
        raw.to_owned()
    }
}
