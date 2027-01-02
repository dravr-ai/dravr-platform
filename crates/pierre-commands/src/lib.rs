// ABOUTME: Slash-command runtime — catalog loader plus handler trait, registry, and dispatcher
// ABOUTME: Decouples /-command logic from pierre-server via the CommandCtx trait in pierre-runtime-context
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Pierre Commands
//!
//! Two layers in one crate:
//!
//! 1. **Catalog loader** ([`parser::load_command_catalog`]). Reads
//!    `commands/*.md` files with YAML frontmatter into the
//!    `dravr_canot::commands::CommandDefinition` shape, plus the
//!    argument signatures `/help` renders beside each command.
//! 2. **Handler runtime** ([`CommandHandler`], [`CommandHandlerRegistry`],
//!    [`PlatformCommandContext`], and the per-command modules
//!    [`account`], [`agent`], [`agent_create`], [`discover`], [`group`],
//!    [`group_membership`], [`help`], [`privacy`], [`status`]).
//!    The [`dispatch::try_dispatch`] entry point is the single authority
//!    for every chat surface — messaging ingress, web chat, mobile chat,
//!    Slack ops buttons.
//!
//! The runtime depends on the narrow
//! [`pierre_runtime_context::CommandCtx`] trait for `ServerContext` access
//! rather than the composition root, so the crate stays a leaf.

/// Account management commands (logout, profile)
pub mod account;
/// `/deleteaccount` — self-serve account deletion behind a typed-email confirmation
pub mod account_deletion;
/// The `/agent` command tree (list, add, remove, invite, assign)
pub mod agent;
/// `/agent create` — draft an agent from the conversation, confirm to create it.
pub mod agent_create;
/// Difficulty-calibration interview command (`/calibrate`)
pub mod calibration;

/// Agent catalogue commands (`/discover`, `/discover install`)
pub mod discover;
/// Transport-agnostic slash-command dispatcher — single authority for every chat surface
pub mod dispatch;
/// `/fortnight` — decide whether the next two weeks of the plan can be written.
pub mod fortnight;
/// Group coaching commands (status, members, leave)
pub mod group;
/// `/group consent` — whether a member shares with the group's coach and members
pub mod group_consent;
/// `/group invite` — an invite into the conversation's group, or the one a button names
pub mod group_invite;
/// Group membership commands (`/group create`, `/group join`)
pub mod group_membership;
/// `/group reads` — the member's own record of their group's human coach reading their data
pub mod group_reads;
/// Where a guided walk runs, and starting a fixed-list one — the sequence `/calibrate` and `/season` share
pub mod guided_walk;
/// Help command listing available commands
pub mod help;
/// Language command pinning the locale a messaging channel reads in
pub mod language;
/// Guided pillar-onboarding command (`/pillars`)
pub mod onboarding;
/// Markdown command definition loader for messaging slash commands
pub mod parser;
/// Handlers for /confirm and /deny — resolve a parked agent draft.
pub mod pending_confirm;
/// The asks an athlete may write in plain words instead of a command.
pub mod plain_words;
/// `/plan` — deterministic display of the athlete's stored training plan.
pub mod plan;
/// Privacy consent commands (view, enable, disable analytics)
pub mod privacy;
/// `/reset` — rotate the athlete onto a fresh conversation
pub mod reset;
/// Season walk command (`/season`) — the race calendar and what it demands
pub mod season;
/// Status command showing user and platform state
pub mod status;
/// Timezone command persisting the user's IANA timezone
pub mod timezone;

pub use group::{caller_group_standing, CallerGroupStanding};
pub use parser::{load_command_catalog, requires_argument, CommandCatalog};

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock};

use tracing::warn;

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use pierre_core::errors::AppError;
use pierre_core::models::TenantId;
use pierre_runtime_context::CommandCtx;
use pierre_tool_runtime::runtime::ToolRuntime;
use uuid::Uuid;

/// Platform-specific command execution context
pub struct PlatformCommandContext {
    /// Authenticated user ID
    pub user_id: Uuid,
    /// Active tenant ID
    pub tenant_id: TenantId,
    /// Messaging channel type (telegram, slack, etc.)
    pub channel_type: String,
    /// Command arguments (tokens after the command string)
    pub args: Vec<String>,
    /// Full raw message text
    pub raw_text: String,
    /// Narrow runtime-context handle — exposes the repository registry,
    /// group service, and messaging-strings registry the handlers need.
    /// Concrete type is `pierre-server`'s `ServerContext`, behind the
    /// [`CommandCtx`] trait so this crate stays a leaf.
    pub ctx: Arc<dyn CommandCtx>,
    /// Resolved BCP-47 locale for this command turn.
    ///
    /// Populated once in the messaging ingress before dispatch by walking
    /// `messaging_channel_links.locale` (per-channel override) →
    /// `users.locale` → `DEFAULT_LOCALE` (currently `"fr"`). Handlers pass
    /// this to `MessagingStringsRegistry::render` for every user-facing
    /// string.
    pub locale: String,
    /// `true` when the user invoked the command from a 1:1 DM with the bot.
    /// Sourced from `IncomingMessage::is_direct_message` — each transport
    /// extracts this from its native chat-kind signal (Telegram `chat.type`,
    /// Slack `event.channel_type`, Discord `guild_id` absence, `WhatsApp`
    /// / Messenger always true). Web and mobile derive it from the
    /// conversation: a thread with no `group_id` is personal. Commands with
    /// different personal vs group semantics (notably `/agent add` →
    /// user-scoped selection in a personal thread, group agent binding
    /// otherwise) branch on this flag.
    pub is_direct_message: bool,
    /// Whether a `/group` command typed where no group is bound may act on
    /// the first group the caller belongs to.
    ///
    /// `true` on the messaging surfaces: a DM with the bot is the athlete's
    /// one thread, and the group they mean is the group they are in. `false`
    /// in the app and for the command catalogue, where a solo thread is
    /// exactly that — the group commands resolve no group there and are
    /// refused (and hidden from the palette) rather than aimed at whichever
    /// group the caller touched last. `/group consent` reads neither way: in
    /// any direct message it acts on all of the caller's groups or asks which
    /// (`group::resolve_consent_targets`).
    pub ambient_group_fallback: bool,
    /// Pierre `chat_conversations.id` for this turn, when known.
    ///
    /// Carries the chat-bound conversation from the dispatch layer so
    /// commands can resolve the conversation's `group_id` without
    /// guessing from `list_groups_for_user`. Populated by every chat
    /// surface that has a resolved conversation (web/mobile chat,
    /// messaging ingress); `None` only on synthetic dispatch sites
    /// without a persisted conversation.
    pub conversation_id: Option<String>,
    /// Tenant that owns [`Self::conversation_id`]'s `chat_conversations` row.
    ///
    /// Distinct from [`Self::tenant_id`], which scopes the *caller's* own data.
    /// A 1:1 DM files its session, conversation and messages under the user's
    /// own tenant, but a shared room files them under the channel/bot tenant —
    /// one per-member conversation row each, under a tenant the members (who
    /// may belong to different tenants) all resolve. Handlers must use this
    /// tenant for conversation and group lookups, otherwise a member whose
    /// tenant is not the bot's never finds the row and falls through to a
    /// guess.
    pub conversation_tenant_id: TenantId,
    /// Channel sender identifier (Telegram chat id, Slack user id, ...) on
    /// messaging surfaces; `None` on web/mobile and synthetic dispatch.
    /// `/logout` uses it to unlink the exact channel sender.
    pub sender_id: Option<String>,
    /// Where a handler records that it moved the athlete onto a different
    /// conversation, for the dispatcher to carry back to the surface.
    ///
    /// A reply cannot say this: `CommandResponse` is dravr-canot's type and
    /// describes what to render, while "you are now on conversation X" is
    /// navigation the platform owns. So it travels beside the reply rather
    /// than inside it, written once by the handler and read once by
    /// [`dispatch::try_dispatch`].
    pub rotation: ConversationRotation,
    /// Tool-dispatch runtime for handlers that execute MCP tools.
    /// Deliberately a separate handle
    /// from [`Self::ctx`]: widening [`CommandCtx`] would cycle
    /// `pierre-runtime-context` → `pierre-tool-runtime` →
    /// `pierre-runtime-context`. Concrete type is the same `ServerContext`.
    pub tool_runtime: Arc<dyn ToolRuntime>,
}

impl PlatformCommandContext {
    /// Point this command at `home_id`, its caller's Home, and file its turn
    /// there.
    ///
    /// The handler then reads and writes Home as the conversation it runs in:
    /// a personal thread, so a direct message, under the caller's own tenant
    /// ([`Self::tenant_id`]), where Home lives. The command's rows land there
    /// and the surface follows the caller to it
    /// ([`RotatedTo::AthleteAndTurn`]). A guided walk typed in a coach's
    /// thread about one athlete runs this way ([`guided_walk::walk_place`],
    /// carnet#2048).
    pub fn run_in_home(&mut self, home_id: String) {
        self.conversation_id = Some(home_id.clone());
        self.conversation_tenant_id = self.tenant_id;
        self.is_direct_message = true;
        self.rotation.record_with_turn(home_id);
    }
}

impl fmt::Debug for PlatformCommandContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The typed command line carries invite codes and single-use confirm
        // tokens, and the sender is a phone number on some channels.
        f.debug_struct("PlatformCommandContext")
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("channel_type", &self.channel_type)
            .field("args", &self.args.len())
            .field("raw_text", &"[REDACTED]")
            .field("locale", &self.locale)
            .field("is_direct_message", &self.is_direct_message)
            .field("ambient_group_fallback", &self.ambient_group_fallback)
            .field("conversation_id", &self.conversation_id)
            .field("conversation_tenant_id", &self.conversation_tenant_id)
            .field("sender_id", &self.sender_id.as_ref().map(|_| "[REDACTED]"))
            .field("rotation", &self.rotation)
            .finish_non_exhaustive()
    }
}

/// The conversation a handler moved the athlete onto, or the topic it opened
/// in the one they are on, if either.
///
/// Write-once: a command moves a thread at most once, and a second write
/// would mean two handlers each believing they owned the turn. Defaults to
/// "nothing moved", which is the answer for all but `/reset`, an in-app
/// `/group create` that files the group's chat beside the thread, and a
/// guided walk typed in a coach's thread about one athlete, which runs in
/// their Home.
#[derive(Debug, Default)]
pub struct ConversationRotation(OnceLock<ThreadMove>);

/// What a handler did to the thread the command was typed in.
#[derive(Debug)]
enum ThreadMove {
    /// Moved the athlete onto another conversation, and the command's own
    /// turn with them when [`RotatedTo`] says so.
    Rotated(RotatedTo),
    /// Opened a new topic inside the same conversation — the athlete's
    /// personal thread (carnet#840) — by the divider row's id.
    OpenedTopic(String),
}

/// The conversation a command moved the athlete onto, by its id, and whether
/// the command's own turn — its line, its answer and the caller's read
/// marker — moved with them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RotatedTo {
    /// The athlete alone: the command's rows stay in the thread it was typed
    /// in — `/reset`, whose rows stay in the thread it archives.
    Athlete(String),
    /// The athlete and the command's own turn: its rows are filed in the
    /// conversation it moved them onto — `/group create`, whose answer and
    /// invite button belong to the group's new chat (carnet#1186), and a
    /// guided walk typed in a coach's thread about one athlete, which runs in
    /// their Home (carnet#2048).
    AthleteAndTurn(String),
}

impl RotatedTo {
    /// The conversation the athlete is now on.
    #[must_use]
    pub fn conversation_id(&self) -> &str {
        match self {
            Self::Athlete(conversation_id) | Self::AthleteAndTurn(conversation_id) => {
                conversation_id
            }
        }
    }

    /// The conversation the athlete is now on, owned.
    #[must_use]
    pub fn into_conversation_id(self) -> String {
        match self {
            Self::Athlete(conversation_id) | Self::AthleteAndTurn(conversation_id) => {
                conversation_id
            }
        }
    }
}

impl ConversationRotation {
    /// Record the conversation the athlete is now on. The command's own turn
    /// stays in the thread it was typed in.
    ///
    /// A second call is ignored and logged: the first writer is the one that
    /// actually rotated the thread.
    pub fn record(&self, conversation_id: String) {
        self.set(ThreadMove::Rotated(RotatedTo::Athlete(conversation_id)));
    }

    /// Record the conversation the athlete is now on, and that the command's
    /// own turn belongs there rather than in the thread it was typed in —
    /// `/group create`, whose answer and invite button belong to the group's
    /// new chat (carnet#1186), and a walk run in the caller's Home
    /// ([`PlatformCommandContext::run_in_home`]). Write-once like
    /// [`Self::record`].
    pub fn record_with_turn(&self, conversation_id: String) {
        self.set(ThreadMove::Rotated(RotatedTo::AthleteAndTurn(
            conversation_id,
        )));
    }

    /// Record that the athlete stays on the thread, in a new topic opened by
    /// the divider `divider_id`. Write-once like [`Self::record`].
    pub fn record_topic(&self, divider_id: String) {
        self.set(ThreadMove::OpenedTopic(divider_id));
    }

    fn set(&self, moved: ThreadMove) {
        if let Err(ignored) = self.0.set(moved) {
            warn!(
                ignored = ?ignored,
                "a second conversation rotation was recorded for one command turn; keeping the first"
            );
        }
    }

    /// The recorded conversation and whether the command's turn moved with
    /// the athlete, or `None` when the turn stayed put.
    #[must_use]
    pub fn taken(&self) -> Option<&RotatedTo> {
        match self.0.get() {
            Some(ThreadMove::Rotated(moved)) => Some(moved),
            _ => None,
        }
    }

    /// The divider of the topic the turn opened, or `None` when it opened
    /// none.
    #[must_use]
    pub fn opened_topic(&self) -> Option<&str> {
        match self.0.get() {
            Some(ThreadMove::OpenedTopic(divider_id)) => Some(divider_id),
            _ => None,
        }
    }
}

/// Handler for a slash command.
///
/// Implementations execute the command using platform services
/// and return a formatted response.
#[async_trait]
pub trait CommandHandler: Send + Sync {
    /// Execute the command and return a response
    ///
    /// # Errors
    ///
    /// Returns an error if the command execution fails
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError>;

    /// Whether [`Self::execute`] would do real work for a caller with this
    /// group standing, rather than refuse them.
    ///
    /// `/help` lists only the commands whose handler answers `true`, so that a
    /// listing is a promise the command will work. The handler answers because
    /// it is the only thing that knows which group it acts on: `/group status`
    /// reads whichever group the caller belongs to, `/group invite` reads the
    /// one bound to the conversation, and `/agent assign` reads the one named
    /// in the arguments. No catalog declaration can express that difference,
    /// which is why the catalog no longer tries.
    ///
    /// Takes the standing already resolved for the turn, so listing every
    /// command costs the same queries as listing one.
    ///
    /// The default is `true`: a command with no group precondition is always
    /// listed. Override it with the same predicate `execute` enforces, so the
    /// two cannot drift.
    fn is_available(&self, _standing: &CallerGroupStanding) -> bool {
        true
    }

    /// Whether running this command, with these arguments, carries the
    /// conversation it is typed in on as a live thread: it opens a flow the
    /// next turns answer there (a guided walk), rebinds who speaks in it or
    /// what it belongs to (an agent, a group room), or completes an action
    /// parked in it (`/confirm`).
    ///
    /// Typed by the athlete into a thread `/reset` archived, such a command
    /// asks for one of their `max_active_conversations` slots back, so the
    /// dispatcher reactivates the thread under the cap after the command
    /// resolves and before the handler runs — or refuses the command at the
    /// cap, recorded as a failed command, with nothing written. The athlete
    /// chose to act in that thread, so the claim stands even when the handler
    /// then finds nothing to do. A command that only reads or changes account
    /// state (`/help`, `/status`, `/language`), or that leaves the thread
    /// (`/reset`, which archives it), runs without touching the thread's
    /// archive state: its answer lands in the transcript as history, and the
    /// thread takes no slot for it.
    ///
    /// The handler answers, like [`Self::is_available`], because it is the
    /// only thing that knows what it writes; `args` lets one handler answer
    /// per subcommand. The default is `false`.
    fn resumes_thread(&self, _args: &[String]) -> bool {
        false
    }

    /// Whether running this command, with these arguments, starts or resumes
    /// a guided walk in the conversation it is typed in — an interview of the
    /// caller about their own training, or the fortnight rail that writes
    /// their own plan.
    ///
    /// Such a command typed in a coach's thread about one athlete runs in
    /// their Home instead, pointed there before the handler runs
    /// ([`guided_walk::walk_place`]): every turn of the thread is about the
    /// athlete, and a walk there would supersede the coach's own earlier
    /// answers and file the new ones nowhere. When Home already runs a walk
    /// the thread hears so and nothing is written. The default is `false`.
    fn opens_guided_walk(&self, _args: &[String]) -> bool {
        false
    }

    /// Whether running this command, with these arguments, leaves something
    /// behind that outlives the session that typed it: an invite code someone
    /// else redeems, a group joined (which grants its coach sharing), a
    /// sharing consent turned on — or a decision only the account's owner
    /// makes, such as deleting the account.
    ///
    /// An admin's support session refuses such a command with the refusal
    /// every REST route that makes the same grant gives (carnet#1634): the
    /// chat route asks [`dispatch::command_outliving_support_session`] before
    /// the turn starts, and [`dispatch::try_dispatch`] asks again on the words
    /// a tapped suggestion stands for. An outside client, such as an API key,
    /// is refused it at the same two places
    /// ([`dispatch::outside_command_refused`]): the command runs in Dravr's
    /// own app or a linked chat. A withdrawal is not a grant: it narrows who
    /// reads the athlete, so it answers `false`.
    ///
    /// The handler answers, like [`Self::resumes_thread`], because it is the
    /// only thing that knows what it writes. The default is `false`.
    fn outlives_support_session(&self, _: &[String]) -> bool {
        false
    }
}

/// Registry mapping command names to handler implementations.
///
/// Built at startup alongside the `CommandRegistry` (which maps
/// command strings to definitions).
pub struct CommandHandlerRegistry {
    handlers: HashMap<String, Arc<dyn CommandHandler>>,
}

impl fmt::Debug for CommandHandlerRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandHandlerRegistry")
            .finish_non_exhaustive()
    }
}

impl CommandHandlerRegistry {
    /// Create an empty handler registry
    #[must_use]
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register a handler for a command name
    pub fn register(&mut self, command_name: &str, handler: Arc<dyn CommandHandler>) {
        self.handlers.insert(command_name.to_owned(), handler);
    }

    /// Look up a handler by command name
    #[must_use]
    pub fn get(&self, command_name: &str) -> Option<&Arc<dyn CommandHandler>> {
        self.handlers.get(command_name)
    }

    /// Number of registered handlers
    #[must_use]
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    /// Whether the registry is empty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }
}

impl Default for CommandHandlerRegistry {
    fn default() -> Self {
        Self::new()
    }
}
