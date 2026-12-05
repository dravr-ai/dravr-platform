// ABOUTME: Chat conversation and message record types for database persistence
// ABOUTME: DTOs for multi-tenant chat conversations with LLM model tracking
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::models::agents::AgentCategory;
use crate::models::check_in_answer::CheckInCard;
use crate::models::room_quote::RoomQuote;
use crate::models::tenant::TenantId;
use crate::transport::TransportPolicy;

/// Who authored the message a turn answers.
///
/// The pipeline's second stage writes the turn's prompt to `chat_messages` as
/// a `user` row before it answers, and every later turn reads that row back as
/// history. That is right for a message an athlete typed and wrong for one the
/// platform composed on their behalf: the row is attributed to them, appears
/// in their own thread as something they said, advances their read marker and
/// fans out to a group room they never posted in.
///
/// A proactive turn therefore declares itself here, and the prompt reaches the
/// model through the in-memory history instead of through a row.
///
/// The same answer decides whether the message may take an archived thread's
/// `max_active_conversations` slot back: only one the athlete sent does,
/// whether it is a coaching turn or a slash command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOrigin {
    /// The athlete sent this message. It is persisted as their turn.
    Athlete,
    /// The platform composed this prompt — a completed backfill re-asking the
    /// athlete's own earlier question, say. Nothing is written as the
    /// athlete's; only the reply is persisted, because the reply is real.
    Platform,
}

impl TurnOrigin {
    /// Whether this turn's prompt is written to the transcript as an athlete
    /// message.
    #[must_use]
    pub const fn persists_user_row(self) -> bool {
        matches!(self, Self::Athlete)
    }
}

/// How the athlete produced the message an [`TurnOrigin::Athlete`] turn answers
/// (carnet#828).
///
/// A tapped suggestion and a typed question arrive as the same text, so
/// nothing downstream could tell whether suggestions are used at all. The
/// surface that saw the gesture says which it was, and analytics reads it as
/// the `origin` of `chat.question_asked` and `chat.answer_delivered`.
///
/// Only the server ever produces [`Self::UseCase`] and [`Self::NextStep`]:
/// each is the outcome of resolving a postback the server itself posted,
/// never a claim a client may make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSource {
    /// Written in the composer from scratch.
    Typed,
    /// Sent from a composer a draft affordance pre-filled (Home Today, the
    /// route draft, backing up a claim), edited or not.
    Draft,
    /// Sent in one tap from a chip beside the athlete's data (the activity
    /// view's prompts).
    Chip,
    /// A suggestion the server posted and then resolved from its postback.
    UseCase,
    /// A next step the server offered as a reply ended — a guided walk's
    /// wrap-up, a command's answer — and then resolved from its postback
    /// (carnet#830). Counted apart from [`Self::UseCase`] because a step the
    /// reply handed over is a different signal from a starter the athlete
    /// picked unprompted.
    NextStep,
}

impl InputSource {
    /// The analytics value for this source.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::Draft => "draft",
            Self::Chip => "chip",
            Self::UseCase => "use_case",
            Self::NextStep => "next_step",
        }
    }
}

mod turn_id;
pub use turn_id::ConversationTurnId;

/// `channel_type` of a conversation opened from the web client.
///
/// Also the `chat_conversations.channel_type` column default, so a row whose
/// INSERT never named the column reads back as this.
pub const CHANNEL_TYPE_WEB: &str = "web";

/// `channel_type` of a conversation opened from the native iOS app.
pub const CHANNEL_TYPE_MOBILE: &str = "mobile";

/// `channel_type` of a conversation an outside credential (an API key) opened
/// over the chat REST routes.
///
/// The one thread class it may read or post on, as an A2A agent its `a2a`
/// threads (carnet#1966): any other holds replies an in-app turn built from
/// the agent's memory (T3). The athlete's own app reads it but never posts on
/// it. Not an in-app channel ([`is_in_app_channel`]): no notice is persisted
/// into one, and Home never adopts one as personal.
pub const CHANNEL_TYPE_API: &str = "api";

/// Whether a conversation's `channel_type` names one of the two first-party
/// clients rather than a messaging app.
///
/// The distinction is a delivery one, not cosmetic: an in-app thread is read
/// by fetching the conversation, so a proactive notice reaches the athlete by
/// being persisted into it. Every other `channel_type` is delivered by handing
/// the message to that channel's adapter, which needs a `messaging_sessions`
/// row the in-app clients never create.
#[must_use]
pub fn is_in_app_channel(channel_type: &str) -> bool {
    matches!(channel_type, CHANNEL_TYPE_WEB | CHANNEL_TYPE_MOBILE)
}

/// Database representation of a chat conversation
#[derive(Clone, Serialize, Deserialize)]
pub struct ConversationRecord {
    /// Unique conversation ID
    pub id: String,
    /// User ID who owns the conversation
    pub user_id: String,
    /// Tenant ID for multi-tenant isolation
    pub tenant_id: String,
    /// Conversation title (auto-generated or user-defined)
    pub title: String,
    /// LLM model used for this conversation
    pub model: String,
    /// Agent that owns this conversation's persona, if any. The agent's
    /// `system_prompt` is resolved at runtime from the `agents` table.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Long-lived agent session this conversation participates in
    /// (Tier 4 cross-channel continuity). Resolved on first turn for
    /// conversations that have a `agent_id`.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Total tokens used in this conversation
    pub total_tokens: i64,
    /// When the conversation was created (ISO 8601)
    pub created_at: String,
    /// When the conversation was last updated (ISO 8601)
    pub updated_at: String,
    /// Optional coaching group context for group-scoped conversations
    #[serde(default)]
    pub group_id: Option<String>,
    /// Channel of origin from `chat_conversations.channel_type`: `web`/`mobile`
    /// for an in-app chat, or a messaging channel (`telegram`/`whatsapp`/…).
    ///
    /// The same column [`ConversationSummary::channel_type`] carries for the
    /// list badge, read here so a background job holding only a conversation id
    /// can tell how to deliver into it — see [`is_in_app_channel`]. `NOT NULL`
    /// in the schema, so absence is not a state.
    pub channel_type: String,
    /// Active pillar-onboarding flow state (JSON). When set, prompt assembly
    /// runs this conversation in guided onboarding mode and the extraction
    /// worker stamps captured facts with `source=onboarding`. `None` for
    /// normal coaching conversations.
    #[serde(default)]
    pub onboarding_state: Option<String>,
    /// When `/reset` archived the thread (RFC 3339); `None` while it is
    /// active. An archived thread holds none of its owner's
    /// `max_active_conversations` slots until a turn reactivates it.
    #[serde(default)]
    pub archived_at: Option<String>,
    /// Whether this is the owner's personal thread in its tenant — the one
    /// continuous conversation Home opens, the coach posts into, and "+" or
    /// `/reset` divide instead of replacing (carnet#840). At most one per
    /// athlete per tenant.
    #[serde(default)]
    pub personal: bool,
    /// The athlete a human coach's thread works on, when the owner opened it
    /// from a group's roster (carnet#1070). Set together with
    /// [`Self::subject_group_id`]; a thread carrying one is the coach's own,
    /// never a room and never their personal thread. One per coach per
    /// athlete per tenant.
    #[serde(default)]
    pub subject_user_id: Option<Uuid>,
    /// The coached group whose membership and consent let the owner act for
    /// [`Self::subject_user_id`]. Every act in the thread re-checks them
    /// against this group.
    #[serde(default)]
    pub subject_group_id: Option<Uuid>,
}

// The title is athlete-authored or drawn from the athlete's words: only its
// length is printed.
impl fmt::Debug for ConversationRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConversationRecord")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("title_len", &self.title.len())
            .field("model", &self.model)
            .field("agent_id", &self.agent_id)
            .field("session_id", &self.session_id)
            .field("total_tokens", &self.total_tokens)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("group_id", &self.group_id)
            .field("channel_type", &self.channel_type)
            .field("onboarding_state", &self.onboarding_state)
            .field("archived_at", &self.archived_at)
            .field("personal", &self.personal)
            .field("subject_user_id", &self.subject_user_id)
            .field("subject_group_id", &self.subject_group_id)
            .finish()
    }
}

/// The athlete a human coach's thread is bound to, and the group that lets
/// the coach act for them (see [`ConversationRecord::subject`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationSubject {
    /// The athlete.
    pub athlete_user_id: Uuid,
    /// The group the owner coaches the athlete in.
    pub group_id: Uuid,
}

impl ConversationRecord {
    /// The athlete this thread works on, when it is bound to one. `None` for
    /// every other thread, and for a row carrying only one of the two
    /// columns, which the schema never writes.
    #[must_use]
    pub const fn subject(&self) -> Option<ConversationSubject> {
        match (self.subject_user_id, self.subject_group_id) {
            (Some(athlete_user_id), Some(group_id)) => Some(ConversationSubject {
                athlete_user_id,
                group_id,
            }),
            _ => None,
        }
    }
}

/// Runtime context for an agent attached to a conversation.
///
/// Consolidates the handful of agent fields the chat pipeline needs on every
/// turn (system prompt, startup context, tool-iteration override) into a
/// single tenant-scoped lookup.
#[derive(Clone, Serialize, Deserialize)]
pub struct AgentRuntimeContext {
    /// Stable slug identifier for the agent (matches the contremaitre
    /// markdown filename without `.md`). Used to look up the live agent
    /// prompt in `PromptRegistry` when `source == "contremaitre"`.
    pub slug: String,
    /// The agent's display title from `agents.title` — the canonical,
    /// untranslated one. The title an athlete reads in their locale is the
    /// `agent_translations` overlay the store applies; this column is what an
    /// agent without one is called, and what names the agent when the overlay
    /// cannot be read.
    pub title: String,
    /// Origin of this agent: `"contremaitre"` (git-managed, hot-reloaded
    /// from the dravr-contremaitre repo), `"seed"` (legacy seeded rows
    /// from before the contremaitre migration), or `"custom"` (user/admin
    /// authored — DB-only, no registry overlay). The prompt-assembly
    /// stage consults [`crate::contremaitre::PromptRegistry`] for
    /// `"contremaitre"` rows so a contremaitre prompt edit appears in the
    /// next chat turn without a seeder re-run.
    pub source: String,
    /// The agent's system prompt text from the database column. Acts as
    /// the cold-start fallback when the registry has no entry for
    /// `(slug, locale)`.
    pub system_prompt: String,
    /// Optional startup query the agent wants injected on the first turn
    pub startup_query: Option<String>,
    /// Optional JSON-encoded data requirements for deterministic pre-fetch
    pub data_requirements: Option<String>,
    /// Inline visuals this agent may embed, as stored wire names
    /// (`"chart"`, `"table"`). Empty means the visual contract is never added
    /// to the prompt, so the agent never emits a block. A reply may carry
    /// several. Intent only — whether a visual reaches a given athlete is
    /// decided per-channel at render time.
    #[serde(default)]
    pub visuals: Vec<String>,
    /// Optional per-agent override for max tool-call iterations per turn
    pub max_tool_iterations: Option<i32>,
    /// Optional per-agent LLM sampling temperature override. `None` → use
    /// provider/server default.
    pub temperature: Option<f32>,
    /// Agent category — drives category-specific scope carve-outs injected
    /// into the system prompt (e.g. Nutrition agents bypass the generic
    /// "food/meal finders" out-of-scope refusal for meal-planning questions).
    pub category: AgentCategory,
}

// A custom agent's prompt and startup query are user-authored free text: only
// their lengths are printed.
impl fmt::Debug for AgentRuntimeContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentRuntimeContext")
            .field("slug", &self.slug)
            .field("title", &self.title)
            .field("source", &self.source)
            .field("system_prompt_len", &self.system_prompt.len())
            .field(
                "startup_query_len",
                &self.startup_query.as_deref().map(str::len),
            )
            .field("data_requirements", &self.data_requirements)
            .field("visuals", &self.visuals)
            .field("max_tool_iterations", &self.max_tool_iterations)
            .field("temperature", &self.temperature)
            .field("category", &self.category)
            .finish()
    }
}

/// Split the stored `agents.visuals` column into wire names.
///
/// The column is a comma-separated list ("chart,table"); `NULL` or empty means
/// no grant. Unknown names are kept as-is here — the storage layer is not the
/// place to police vocabulary. The extraction stage treats the list as a
/// permission set and only lifts block kinds whose name appears in it, so an
/// unknown name grants nothing.
#[must_use]
pub fn split_visuals(raw: Option<&str>) -> Vec<String> {
    raw.map_or_else(Vec::new, |joined| {
        joined
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
}

/// `finish_reason` stamped on an assistant row whose reply was withheld at the
/// response boundary.
///
/// A withheld turn persists a localized apology ("my reply didn't go through —
/// resend your last message") in place of the model's output. That string is
/// real conversation history the athlete saw, so it must stay in the database
/// and in the UI — but it is *first-person narration about the platform
/// failing*, and replaying it into later prompts teaches the agent that its own
/// output gets blocked. That is the same self-referential-failure class the
/// replay scrub exists to delete (2026-07-23 learned-helplessness incident,
/// b57e0dee9), and the withhold string matched none of its pattern tables
/// because the string is authored remotely in five locales.
///
/// Stamping the row is what makes it identifiable without pattern-matching
/// prose: `build_llm_messages` drops rows carrying this marker, so a withheld
/// turn is excluded from the agent turn's replayed history. The column already
/// holds platform-synthesized values (`guardian_denied`, `max_iterations`,
/// `provider_auth_required`), so this is not a new use of it.
///
/// The one other reader of persisted rows that builds a prompt — the
/// agent-generation excerpt behind `/agent create` — drops rows carrying this
/// marker by the same stamp, so a withheld reply seeds no persona either.
pub const WITHHELD_REPLY_FINISH_REASON: &str = "reply_withheld";

/// `finish_reason` stamped on an assistant row whose data-access claim the
/// platform tried to verify and could not stand behind — the reply reached
/// the athlete, but it must never re-enter a later prompt.
///
/// The replay scrub drops such claims by *phrase*, which means it only ever
/// catches wordings someone has already catalogued: «je ne peux pas» (fixed
/// 2026-07-23) mutated to «je ne suis pas capable» (07-24, unscrubbed for 18
/// days) then to «je n'ai toujours pas accès» (08-11). Each escape replayed
/// into every later prompt and taught the model its own tools were broken.
/// A stamp set at write time by the verification stage cannot be mutated
/// around: the row is dropped by [`build_llm_messages`] on its marker, in any
/// language, whatever the sentence says.
pub const UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON: &str = "capability_claim_unverified";

/// `finish_reason` stamped on an assistant row the provider cut off at its
/// token budget, which the athlete saw with a localized caveat appended.
///
/// Unlike the stamps above, the row is NOT dropped at replay: its partial
/// answer is exactly what a "continue" needs in front of the model. Only the
/// caveat is platform text — first-person narration about the reply failing,
/// the class the replay scrub exists to remove — so replay cuts the row at
/// the caveat's separator and keeps what the model wrote. The raw vendor
/// value (`"length"`, `"MAX_TOKENS"`) could not say that a caveat is there.
pub const TRUNCATED_REPLY_FINISH_REASON: &str = "reply_truncated";

/// `finish_reason` stamped on an assistant row a content filter trimmed.
///
/// Shown with a localized caveat appended, and replayed like
/// [`TRUNCATED_REPLY_FINISH_REASON`]: the model's words stay, the caveat goes.
pub const FILTERED_REPLY_FINISH_REASON: &str = "reply_filtered";

/// What sets a provider-stop caveat off from the model's words.
///
/// Found in rows stamped [`TRUNCATED_REPLY_FINISH_REASON`] or
/// [`FILTERED_REPLY_FINISH_REASON`] — the same rule the claim-verification
/// banner is set off with.
pub const STOP_CAVEAT_SEPARATOR: &str = "\n\n---\n";

/// `finish_reason` stamped on the assistant row that closes a turn the athlete
/// stopped.
///
/// The row holds the localized `messaging.turn_stopped` notice in place of a
/// reply, and it is the stop signal itself: the stop request writes it from
/// whichever instance it reaches, naming the question it closes in a
/// [`PersistedReplyBlock::TurnStop`] entry, and the running turn — on that
/// instance or another — ends once it reads the notice naming its own
/// question. The row is platform text, so it never re-enters a prompt. The
/// same string rides the wire as the stopped turn's `finish_reason`.
pub const STOPPED_TURN_FINISH_REASON: &str = "stopped";

/// `finish_reason` stamped on both rows of a persisted slash-command turn: the
/// athlete's `/…` line and the platform's answer to it.
///
/// A command reply is real conversation history — Telegram keeps a bot's
/// answer in the thread, and so does the in-app transcript from the moment it
/// reloads — but it is *account state*, not coaching: a provider list, a group
/// count, an agent picker. Replaying it into a later prompt would hand the model
/// the platform's own output as if the agent had said it. The stamp is what
/// keeps the row in the database and the UI while `push_history_row` drops it
/// from every prompt, the same mechanism that keeps a withheld reply out.
///
/// The same string rides the wire as the turn's `finish_reason`, so a client
/// tells a command turn from an LLM turn by the field it already reads for
/// every other outcome.
pub const COMMAND_FINISH_REASON: &str = "command";

/// `finish_reason` stamped on the assistant row saying the Guardian blocked a call.
///
/// Platform text, not a word of the agent's. Replayed as written, the model would
/// read the platform's refusal as something it said itself (carnet#1398), so the
/// prompt builder replays a platform note in its place.
pub const GUARDIAN_DENIED_FINISH_REASON: &str = "guardian_denied";

/// `finish_reason` stamped on an agent's welcome row (carnet#735).
///
/// The welcome is the opening an agent posts when it is bound into a thread:
/// its title, its one-line role and a few starter questions, written by the
/// platform without an LLM call.
///
/// The row is the agent speaking — it replays into later prompts like any
/// assistant row — but it is not a coaching turn the athlete asked for, so the
/// first-turn prefetch, group adoption and agent generation count around it.
/// Rows are recognised by this stamp, never by their wording.
pub const AGENT_WELCOME_FINISH_REASON: &str = "agent_welcome";

/// `finish_reason` stamped on the `system` row that opens a new topic inside
/// the athlete's personal thread (carnet#840).
///
/// On the personal thread "+" and `/reset` write this row rather than forge a
/// new conversation, so the thread stays one while the model starts over:
/// prompt history is read from the newest divider on, which also leaves
/// the compaction summaries of earlier topics out of the window. The row has
/// no content — a client draws it as a rule with its date — and it is neither
/// a turn nor a preview, since every count and preview reads `user` and
/// `assistant` rows only.
pub const DIVIDER_FINISH_REASON: &str = "divider";

/// `finish_reason` stamped on every row a coach's morning brief stores in
/// their personal thread: its reply and its tool rounds (carnet#1937).
///
/// The brief is shown, never replayed. It lists the coach's athletes, so its
/// rows carry coach reads of them. Replayed into the thread's later turns,
/// those reads would make every turn after it about the athletes: each reply
/// would carry them on, and the coach's own free-text writes
/// (`save_training_plan`, `remember_fact`) would stay withheld until a
/// divider. A notice therefore reaches no later prompt and none of its reads
/// carries forward, while it stays in the transcript, protected by its own
/// reads, the same way a command row stays shown but out of every prompt. The
/// coach follows an athlete up through the brief's links to their thread.
pub const NOTICE_FINISH_REASON: &str = "notice";

/// The `type` discriminator a persisted command reply's controls carry inside
/// `chat_messages.content_blocks`, beside the visual specs (`chart`, `table`).
pub const ACTIONS_BLOCK_TYPE: &str = "actions";

/// The `type` discriminator of a reply's stored envelope notice.
///
/// The entry sits in `chat_messages.content_blocks` beside the visual specs:
/// the platform's own text about what the envelope check found on the turn's
/// sessions, never a chart (carnet#1495).
pub const ENVELOPE_NOTICE_BLOCK_TYPE: &str = "envelope_notice";

/// The `type` discriminator of a reply's stored AI consent switches.
///
/// The entry sits in `chat_messages.content_blocks` beside the visual specs:
/// the consents this turn's reads held data back for, drawn as switches under
/// the reply, never a chart (carnet#1968). See [`PersistedReplyBlock::AiConsent`].
pub const AI_CONSENT_BLOCK_TYPE: &str = "ai_consent";

/// One AI consent a reply offers as a switch under it (carnet#1968).
///
/// The athlete's reads held data back because this consent is not given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConsentOffer {
    /// The consent's key, e.g. `garmin`.
    pub provider: String,
    /// The services that relayed the held recordings, as the consent's notice
    /// names them (`intervals_icu`, `strava`, `trainingpeaks`); empty when
    /// none did.
    pub relayed_through: Vec<String>,
}

/// One control persisted with a command reply.
///
/// Same wire vocabulary as a messaging card action and the in-app
/// `ChatMessageAction`: `action_type` is `"postback"` (send `value` as the next
/// message) or `"url"` (open `value`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedAction {
    /// User-visible button label.
    pub label: String,
    /// `"postback"` or `"url"`.
    pub action_type: String,
    /// The text to send, or the URL to open.
    pub value: String,
}

/// The `type` discriminator of the entry a `user` row carries naming who
/// wrote it — see [`PersistedReplyBlock::TurnAuthor`].
pub const TURN_AUTHOR_BLOCK_TYPE: &str = "turn_author";

/// The `type` discriminator of the entry a stopped notice carries naming the
/// question it closed — see [`PersistedReplyBlock::TurnStop`].
pub const TURN_STOP_BLOCK_TYPE: &str = "turn_stop";

/// A non-visual entry of `chat_messages.content_blocks`.
///
/// The column holds one JSON array. Visual specs (`{"type":"chart",…}`,
/// `{"type":"table",…}`) are resolved by photograveur on every read; these
/// entries are the shapes in that array photograveur must never see, so the
/// read path partitions on [`ACTIONS_BLOCK_TYPE`] and drops what
/// [`is_turn_marker_block`] recognises before resolving the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PersistedReplyBlock {
    /// The controls a command reply carried, so a reload shows the same
    /// buttons the live turn did.
    Actions {
        /// Label for the group, e.g. a picker's card title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// The controls, in order.
        actions: Vec<PersistedAction>,
    },
    /// Who wrote a `user` row.
    ///
    /// `chat_messages` has no author column: a row records which conversation
    /// it belongs to, and a conversation can have several participants. The
    /// turn that stores an athlete's question stamps it with this entry, which
    /// is what lets a stop request be matched to the caller's own question and
    /// to nobody else's.
    TurnAuthor {
        /// The athlete whose message the row is.
        user_id: String,
    },
    /// Which question a stopped notice closed.
    ///
    /// Carried by the assistant row stamped [`STOPPED_TURN_FINISH_REASON`]. A
    /// running turn ends on the notice naming its own question and on no
    /// other, whatever rows landed in the conversation since.
    TurnStop {
        /// Id of the `user` row whose turn was stopped.
        question_id: String,
        /// Whether the stopped turn has written what it owes the notice.
        /// Omitted while pending, so a notice stored before the field existed
        /// reads as pending.
        #[serde(default, skip_serializing_if = "StopState::is_pending")]
        state: StopState,
    },
    /// The athlete's room words a coach's question quotes — see
    /// [`RoomQuote`]. Carried by a `user` row beside its
    /// [`Self::TurnAuthor`] entry.
    RoomQuote(RoomQuote),
    /// The athlete's tap answer to the day's check-in, drawn as a card —
    /// see [`CheckInCard`]. Carried by the answer's `user` row beside its
    /// [`Self::TurnAuthor`] entry (carnet#1855).
    CheckInAnswer(CheckInCard),
    /// The AI consents the reply offered as switches, so a reload draws them
    /// again ([`AI_CONSENT_BLOCK_TYPE`], carnet#1968).
    AiConsent {
        /// One switch per consent, in key order.
        consents: Vec<AiConsentOffer>,
    },
}

/// Where a stopped notice stands with the turn it stopped (carnet#1519).
///
/// The stop request writes the notice pending. The stopped turn settles it
/// once it has written what it owes the notice — the envelope notice for the
/// writes it made before the stop, when they earned one — and the stop
/// request answers only then, so a re-read right after the stop reads the
/// notice whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopState {
    /// Written by the stop request; the stopped turn has not settled it yet.
    #[default]
    Pending,
    /// The stopped turn wrote what it owes the notice.
    Settled,
}

impl StopState {
    /// Whether the stopped turn has yet to settle the notice.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }
}

/// Whether a stored `content_blocks` entry of this `type` is a turn marker —
/// bookkeeping about the row, never something a client renders.
#[must_use]
pub fn is_turn_marker_block(block_type: &str) -> bool {
    matches!(block_type, TURN_AUTHOR_BLOCK_TYPE | TURN_STOP_BLOCK_TYPE)
}

/// Database representation of a chat message
#[derive(Clone, Serialize, Deserialize)]
pub struct MessageRecord {
    /// Unique message ID
    pub id: String,
    /// Conversation ID this message belongs to
    pub conversation_id: String,
    /// Role of the message sender (system, user, assistant)
    pub role: String,
    /// Message content
    pub content: String,
    /// Token count for this message (completion tokens for assistant messages)
    pub token_count: Option<i64>,
    /// Prompt tokens used to generate this message
    pub prompt_tokens: Option<i64>,
    /// LLM model used to generate this message
    pub model: Option<String>,
    /// Finish reason for assistant messages
    pub finish_reason: Option<String>,
    /// Ordered visual blocks (chart/table) lifted out of this reply's prose,
    /// JSON-encoded array. The text keeps a positional marker where each block
    /// sat, so clients interleave prose and rendering.
    ///
    /// Separate from the prose because the two are different content
    /// models: that field holds one payload that replaces the whole reply,
    /// this holds several embedded in it.
    pub content_blocks: Option<String>,
    /// When the message was created (ISO 8601)
    pub created_at: String,
    /// Where this row may be served: [`TransportPolicy::FirstPartyOnly`] when
    /// the turn that wrote it served data whose terms keep it on Dravr's own
    /// surfaces (carnet#769). An external caller never reads such a row.
    #[serde(default, skip_serializing)]
    pub transport_policy: TransportPolicy,
    /// The channel the turn that wrote this row came over, as its wire word
    /// (`web`, `mobile`, `telegram`, …). The personal thread is shared by the
    /// app and the athlete's messaging DM (carnet#840), so a client tags the
    /// turns that came from a messaging app. `None` for a row no turn wrote —
    /// a divider, a platform post — and for rows written before it existed.
    #[serde(default)]
    pub channel_type: Option<String>,
    /// The group member whose data this row carries, when it carries one
    /// member's (carnet#1174): a tool round that read them, a coach's question
    /// quoting their room words (carnet#1249), or the reply drawn from either.
    /// A turn replays it only while the reader may still read that member, and
    /// it goes with the member's account. `None` for every other row.
    #[serde(default, skip_serializing)]
    pub about_user_id: Option<Uuid>,
    /// Whether the turn that wrote this assistant row was blocked by the
    /// Guardian, or called a tool that writes, is irreversible or cannot be
    /// classified, whether or not the call succeeded. Sending the question
    /// again is a new turn on a fresh budget, so clients offer Regenerate only
    /// on `Some(false)`. `None` means nobody knows: a row from before the
    /// column, or one no model turn wrote.
    #[serde(default)]
    pub turn_attempted_write: Option<bool>,
    /// The `agents.id` of the agent that answered, stored with the reply
    /// (carnet#1836): a thread where an `@mention` hands one turn to another
    /// agent heads each reply with the agent that spoke, not with the
    /// thread's own. The title is resolved at read time, in the reader's
    /// locale, so a rename or a translation reaches old replies. `None` for a
    /// row no agent spoke, and for rows written before the column existed.
    #[serde(default)]
    pub answered_by: Option<String>,
    /// The AI-consent keys of the data this row was drawn from (carnet#1157):
    /// a withdrawn one keeps it out of every prompt. Empty for rows before it.
    #[serde(default, skip_serializing)]
    pub ai_consent_sources: Vec<String>,
}

// The content is the athlete's message or the reply, and the blocks are lifted
// from the reply: only lengths are printed.
impl fmt::Debug for MessageRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageRecord")
            .field("id", &self.id)
            .field("conversation_id", &self.conversation_id)
            .field("role", &self.role)
            .field("content_len", &self.content.len())
            .field("token_count", &self.token_count)
            .field("prompt_tokens", &self.prompt_tokens)
            .field("model", &self.model)
            .field("finish_reason", &self.finish_reason)
            .field(
                "content_blocks_len",
                &self.content_blocks.as_deref().map(str::len),
            )
            .field("created_at", &self.created_at)
            .field("transport_policy", &self.transport_policy)
            .field("channel_type", &self.channel_type)
            .field("about_user_id", &self.about_user_id)
            .field("turn_attempted_write", &self.turn_attempted_write)
            .field("answered_by", &self.answered_by)
            .field("ai_consent_sources", &self.ai_consent_sources)
            .finish()
    }
}

impl MessageRecord {
    /// `true` when this row belongs to a slash-command turn — the athlete's
    /// `/…` line or the platform's answer — which stays in the transcript but
    /// never re-enters a prompt. See [`COMMAND_FINISH_REASON`].
    #[must_use]
    pub fn is_command_turn(&self) -> bool {
        self.finish_reason.as_deref() == Some(COMMAND_FINISH_REASON)
    }

    /// `true` when this row is the Guardian's own reply to a tool call it blocked:
    /// platform text in the assistant role. See [`GUARDIAN_DENIED_FINISH_REASON`].
    #[must_use]
    pub fn is_guardian_reply(&self) -> bool {
        self.finish_reason.as_deref() == Some(GUARDIAN_DENIED_FINISH_REASON)
    }

    /// `true` when this row is the opening an agent posted on being bound
    /// into the thread. See [`AGENT_WELCOME_FINISH_REASON`].
    #[must_use]
    pub fn is_agent_welcome(&self) -> bool {
        self.finish_reason.as_deref() == Some(AGENT_WELCOME_FINISH_REASON)
    }

    /// `true` when this row opens a new topic in a personal thread. See
    /// [`DIVIDER_FINISH_REASON`].
    #[must_use]
    pub fn is_divider(&self) -> bool {
        self.finish_reason.as_deref() == Some(DIVIDER_FINISH_REASON)
    }

    /// `true` when this row is a platform notice shown in the thread but
    /// never replayed into a later turn. See [`NOTICE_FINISH_REASON`].
    #[must_use]
    pub fn is_notice(&self) -> bool {
        self.finish_reason.as_deref() == Some(NOTICE_FINISH_REASON)
    }

    /// The athlete's room words this `user` row quotes, when it carries a
    /// [`PersistedReplyBlock::RoomQuote`] entry. A row of any other role, or
    /// whose blocks do not decode, quotes nothing.
    #[must_use]
    pub fn room_quote(&self) -> Option<RoomQuote> {
        if self.role != "user" {
            return None;
        }
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(self.content_blocks.as_deref()?).ok()?;
        entries.into_iter().find_map(|entry| {
            match serde_json::from_value::<PersistedReplyBlock>(entry).ok()? {
                PersistedReplyBlock::RoomQuote(quote) => Some(quote),
                _ => None,
            }
        })
    }

    /// The check-in card this `user` row carries, when it is the athlete's
    /// tap answer to the day's check-in. A row of any other role, or whose
    /// blocks do not decode, carries none.
    #[must_use]
    pub fn check_in_card(&self) -> Option<CheckInCard> {
        if self.role != "user" {
            return None;
        }
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(self.content_blocks.as_deref()?).ok()?;
        entries.into_iter().find_map(|entry| {
            match serde_json::from_value::<PersistedReplyBlock>(entry).ok()? {
                PersistedReplyBlock::CheckInAnswer(card) => Some(card),
                _ => None,
            }
        })
    }

    /// The row's content as it may re-enter a prompt.
    ///
    /// A row stamped [`TRUNCATED_REPLY_FINISH_REASON`] or
    /// [`FILTERED_REPLY_FINISH_REASON`] ends in a platform caveat the athlete
    /// saw; the model's words before it replay, the caveat does not. The
    /// caveat is always the last thing written into the reply, so the last
    /// separator is where it starts. Every other row is returned whole.
    #[must_use]
    pub fn replayable_content(&self) -> &str {
        let stamped = matches!(
            self.finish_reason.as_deref(),
            Some(TRUNCATED_REPLY_FINISH_REASON | FILTERED_REPLY_FINISH_REASON)
        );
        if !stamped {
            return &self.content;
        }
        self.content
            .rsplit_once(STOP_CAVEAT_SEPARATOR)
            .map_or(self.content.as_str(), |(reply, _caveat)| reply)
    }
}

/// The newest `user`/`assistant` row of a conversation, as the list row shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationLastMessage {
    /// The row's id: what decides, per reader, whether its preview is
    /// served (carnet#1422).
    #[serde(default, skip_serializing)]
    pub id: String,
    /// The opening characters of the row's content, unshaped: the route strips
    /// visual markers and collapses whitespace before it reaches a client.
    pub content_head: String,
    /// `user` or `assistant`.
    pub role: String,
    /// When the row was written (ISO 8601).
    pub created_at: String,
    /// The row's stamp (carnet#769): an external caller sees no preview of a
    /// first-party-only row.
    #[serde(default, skip_serializing)]
    pub transport_policy: TransportPolicy,
}

// The head is the opening of a message or a reply: only its length is printed.
impl fmt::Debug for ConversationLastMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConversationLastMessage")
            .field("id", &self.id)
            .field("content_head_len", &self.content_head.len())
            .field("role", &self.role)
            .field("created_at", &self.created_at)
            .field("transport_policy", &self.transport_policy)
            .finish()
    }
}

/// One page of a participant's conversation list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationPage {
    /// The page, newest activity first.
    pub items: Vec<ConversationSummary>,
    /// How many conversations the participant is in altogether — the number
    /// the client pages against, not the page length.
    pub total: i64,
}

/// One window of a conversation's transcript, as a participant reads it.
///
/// The personal thread never rotates (carnet#840), so it is read in windows
/// from the newest back rather than whole.
#[derive(Debug, Clone)]
pub struct MessagePage {
    /// The window, oldest first — the order a chat view paints.
    pub messages: Vec<MessageRecord>,
    /// Whether older rows remain before the window's first row.
    pub has_more: bool,
}

/// One topic of a thread: the stretch a divider opens, or the thread's own
/// opening before its first divider.
#[derive(Clone, PartialEq, Eq)]
pub struct ThreadTopic {
    /// The divider row that opens the topic; `None` for the thread's opening.
    pub divider_id: Option<String>,
    /// When the topic opened (RFC 3339): its divider, or the opening's first
    /// row.
    pub started_at: String,
    /// The athlete's first words in the topic — its title (the plan's D3) —
    /// or `None` while nobody has spoken in it.
    pub first_words: Option<String>,
}

// The first words are the athlete's own: only their length is printed.
impl fmt::Debug for ThreadTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadTopic")
            .field("divider_id", &self.divider_id)
            .field("started_at", &self.started_at)
            .field(
                "first_words_len",
                &self.first_words.as_deref().map(str::len),
            )
            .finish()
    }
}

/// Summary of a conversation for listing
#[derive(Clone, Serialize, Deserialize)]
pub struct ConversationSummary {
    /// Conversation ID
    pub id: String,
    /// The user who owns the conversation (`chat_conversations.user_id`).
    ///
    /// Not always the reader: an outside credential is previewed only a
    /// thread its own holder opened (carnet#1966). Never sent on the wire.
    #[serde(skip)]
    pub user_id: String,
    /// Conversation title
    pub title: String,
    /// LLM model used
    pub model: String,
    /// Number of `user` and `assistant` rows in the conversation. Tool rows are
    /// machine scaffolding and are not counted: a list row says how many turns
    /// the thread holds, not how many database rows.
    pub message_count: i64,
    /// Total tokens used
    pub total_tokens: i64,
    /// Agent attached to the conversation, if any. Lets the listing label the
    /// row with the agent's name and handle.
    pub agent_id: Option<String>,
    /// The catalogue `@handle` of the agent that answers the reader there,
    /// when one does and it has a handle: in a room bound to none, its group's.
    pub agent_handle: Option<String>,
    /// That agent's title.
    pub agent_title: Option<String>,
    /// Coaching group the conversation is scoped to, if any.
    pub group_id: Option<String>,
    /// That group's name, when the group still exists.
    pub group_name: Option<String>,
    /// Channel of origin from `chat_conversations.channel_type`: `web`/`mobile`
    /// for an in-app chat, or a messaging channel (`telegram`/`whatsapp`/…) for
    /// a conversation that came in over a messaging app. Durable badge signal
    /// that survives a title rename (unlike parsing the title prefix).
    pub channel_type: Option<String>,
    /// When `/reset` archived the thread (RFC 3339); `None` while it is
    /// active. An archived thread stays listed and readable but holds none of
    /// its owner's `max_active_conversations` slots, so deleting it frees
    /// nothing — the client marks it so the quota advice stays actionable.
    pub archived_at: Option<String>,
    /// Whether this is the caller's personal thread — see
    /// [`ConversationRecord::personal`]. A personal thread is never shared,
    /// so a list row carrying it is always the caller's own.
    pub personal: bool,
    /// Whether this is the caller's own plan thread, their Plan tab's Dravr
    /// tab (carnet#1841): never their personal thread, so a client lists it
    /// apart from Home's.
    pub plan_thread: bool,
    /// The athlete a human coach's thread works on — see
    /// [`ConversationRecord::subject_user_id`].
    pub subject_user_id: Option<Uuid>,
    /// The coached group that thread acts under — see
    /// [`ConversationRecord::subject_group_id`].
    pub subject_group_id: Option<Uuid>,
    /// That athlete's display name, by the rule every roster names a member
    /// by ([`roster_display_name`](crate::models::roster_display_name)); set
    /// exactly when `subject_user_id` is and the athlete's account exists.
    pub subject_display_name: Option<String>,
    /// The newest `user`/`assistant` row, for the row preview; `None` for an
    /// empty conversation.
    pub last_message: Option<ConversationLastMessage>,
    /// `user`/`assistant` rows written after the participant's read marker —
    /// every row when they have never opened the thread.
    pub unread_count: i64,
    /// When the conversation was created
    pub created_at: String,
    /// When the conversation was last updated
    pub updated_at: String,
}

// The title is athlete-authored or drawn from the athlete's words: only its
// length is printed. `last_message` prints through its own redacting impl.
impl fmt::Debug for ConversationSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConversationSummary")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("title_len", &self.title.len())
            .field("model", &self.model)
            .field("message_count", &self.message_count)
            .field("total_tokens", &self.total_tokens)
            .field("agent_id", &self.agent_id)
            .field("agent_handle", &self.agent_handle)
            .field("agent_title", &self.agent_title)
            .field("group_id", &self.group_id)
            .field("group_name", &self.group_name)
            .field("channel_type", &self.channel_type)
            .field("archived_at", &self.archived_at)
            .field("personal", &self.personal)
            .field("plan_thread", &self.plan_thread)
            .field("subject_user_id", &self.subject_user_id)
            .field("subject_group_id", &self.subject_group_id)
            .field("subject_display_name", &self.subject_display_name)
            .field("last_message", &self.last_message)
            .field("unread_count", &self.unread_count)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// Parameters for adding a message to a conversation
pub struct AddMessageParams<'a> {
    /// Tenant that owns the conversation — every message write is tenant-scoped
    /// so the `chat_conversations` ownership check matches the conversation CRUD path.
    pub tenant_id: TenantId,
    /// Conversation to add the message to
    pub conversation_id: &'a str,
    /// User who owns the conversation
    pub user_id: &'a str,
    /// Role of the message sender (`user`, `assistant`, `system`)
    pub role: &'a str,
    /// Message content
    pub content: &'a str,
    /// Completion token count (for assistant messages)
    pub token_count: Option<u32>,
    /// Reason the LLM stopped generating (e.g. `stop`, `length`)
    pub finish_reason: Option<&'a str>,
    /// Prompt token count for this interaction
    pub prompt_tokens: Option<u32>,
    /// LLM model identifier used for this message
    pub model: Option<&'a str>,
    /// Ordered visual blocks lifted from the reply's prose, JSON-encoded array.
    pub content_blocks: Option<&'a str>,
    /// Where the row may be served — the stamp of what it was built from
    /// (carnet#769). A row nothing first-party-only fed is
    /// [`TransportPolicy::AnyTransport`].
    pub transport_policy: TransportPolicy,
    /// The channel the turn writing this row came over, as its wire word; see
    /// [`MessageRecord::channel_type`]. `None` for a row no turn writes.
    pub channel_type: Option<&'a str>,
    /// The one group member whose data the row carries; see
    /// [`MessageRecord::about_user_id`].
    pub about_user_id: Option<Uuid>,
    /// Whether the row's turn tried to change anything; see
    /// [`MessageRecord::turn_attempted_write`].
    pub turn_attempted_write: Option<bool>,
    /// The answering agent's id; see [`MessageRecord::answered_by`].
    pub answered_by: Option<&'a str>,
    /// See [`MessageRecord::ai_consent_sources`].
    pub ai_consent_sources: &'a [String],
}

// The content is the athlete's message or the reply: only lengths are printed.
impl fmt::Debug for AddMessageParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddMessageParams")
            .field("tenant_id", &self.tenant_id)
            .field("conversation_id", &self.conversation_id)
            .field("user_id", &self.user_id)
            .field("role", &self.role)
            .field("content_len", &self.content.len())
            .field("token_count", &self.token_count)
            .field("finish_reason", &self.finish_reason)
            .field("prompt_tokens", &self.prompt_tokens)
            .field("model", &self.model)
            .field("content_blocks_len", &self.content_blocks.map(str::len))
            .field("transport_policy", &self.transport_policy)
            .field("channel_type", &self.channel_type)
            .field("about_user_id", &self.about_user_id)
            .field("turn_attempted_write", &self.turn_attempted_write)
            .field("answered_by", &self.answered_by)
            .field("ai_consent_sources", &self.ai_consent_sources)
            .finish()
    }
}

/// Database representation of a user's thumbs up/down feedback on a message.
///
/// One row per `(message_id, user_id)` — the rating toggles and the optional
/// `comment` captures a "what went wrong?" reason.
#[derive(Clone, Serialize, Deserialize)]
pub struct MessageFeedbackRecord {
    /// Unique feedback ID
    pub id: String,
    /// Message this feedback is attached to
    pub message_id: String,
    /// Conversation the message belongs to (denormalized for conversation-
    /// scoped loads and future per-agent analytics without a re-join)
    pub conversation_id: String,
    /// User who left the feedback
    pub user_id: String,
    /// Tenant the feedback belongs to (multi-tenant isolation)
    pub tenant_id: String,
    /// Rating value: `"up"` or `"down"`
    pub rating: String,
    /// Optional free-text reason captured on a thumbs-down
    pub comment: Option<String>,
    /// When the feedback was first left (ISO 8601)
    pub created_at: String,
    /// When the feedback was last changed (ISO 8601)
    pub updated_at: String,
}

// The comment is the athlete's own words: only its length is printed.
impl fmt::Debug for MessageFeedbackRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageFeedbackRecord")
            .field("id", &self.id)
            .field("message_id", &self.message_id)
            .field("conversation_id", &self.conversation_id)
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("rating", &self.rating)
            .field("comment_len", &self.comment.as_deref().map(str::len))
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// Parameters for upserting a user's feedback on a message.
///
/// Upsert keyed on `(message_id, user_id)`: a repeat rating overwrites the
/// previous one and refreshes `comment`/`updated_at`. The write is gated on
/// the caller owning the conversation the message belongs to.
pub struct UpsertMessageFeedbackParams<'a> {
    /// Tenant that owns the conversation — every feedback write is tenant-scoped
    pub tenant_id: TenantId,
    /// Conversation the message belongs to (used in the ownership check)
    pub conversation_id: &'a str,
    /// Message being rated
    pub message_id: &'a str,
    /// User leaving the feedback (owner of the conversation)
    pub user_id: &'a str,
    /// Rating value: `"up"` or `"down"`
    pub rating: &'a str,
    /// Optional free-text reason (typically only set on a thumbs-down)
    pub comment: Option<&'a str>,
}

// The comment is the athlete's own words: only its length is printed.
impl fmt::Debug for UpsertMessageFeedbackParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertMessageFeedbackParams")
            .field("tenant_id", &self.tenant_id)
            .field("conversation_id", &self.conversation_id)
            .field("message_id", &self.message_id)
            .field("user_id", &self.user_id)
            .field("rating", &self.rating)
            .field("comment_len", &self.comment.map(str::len))
            .finish()
    }
}

/// What a participant may do in a conversation beyond reading and posting.
///
/// Every participant reads the thread, posts in it and manages the other
/// members. The owner — the athlete who opened the conversation — is the one
/// who can delete it and the one no other participant can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    /// Opened the conversation; deletes it; cannot be removed.
    Owner,
    /// Added to the conversation by a participant; reads, posts, adds and
    /// removes members; can be removed.
    Member,
}

impl ParticipantRole {
    /// The value stored in `conversation_participants.role`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Member => "member",
        }
    }

    /// Parse the stored column value. The column carries a CHECK constraint
    /// over exactly these two values, so an unknown value is a schema
    /// invariant breach, not a caller error.
    #[must_use]
    pub fn from_column(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            "member" => Some(Self::Member),
            _ => None,
        }
    }
}

impl fmt::Display for ParticipantRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One row of `conversation_participants`: a user who can read and post.
///
/// The owner has a row like anyone else, so a single membership predicate
/// serves every conversation read and write path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationParticipant {
    /// The conversation this membership belongs to
    pub conversation_id: String,
    /// The participating user
    pub user_id: String,
    /// The conversation's tenant — a participant is always a member of it
    pub tenant_id: String,
    /// Owner or member
    pub role: ParticipantRole,
    /// The participant who added this one (the owner names themself)
    pub added_by: String,
    /// When the row was written (ISO 8601)
    pub added_at: String,
}
