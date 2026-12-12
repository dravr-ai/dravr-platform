// ABOUTME: The chat function-calling catalogue: the tool declarations a turn sends, and their wire size
// ABOUTME: One measurement for the boot log, the per-turn dispatch log, the admin route and the CI budget
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Chat tool catalogue
//!
//! [`offered_schemas`] is the set one turn offers: the registry's
//! chat-callable tools, less what the turn's seat withholds and what an
//! admin switched off for the caller ([`SwitchedOff`]). The declarations,
//! the prompt's names index and the loopback listing all read it, so none of
//! them names a tool another leaves out. [`TurnListing`] holds the half of it
//! fixed when the turn starts. [`declarations`] turns a set into the function
//! declarations a turn sends, [`build_mcp_tools`] does so for the whole
//! chat-callable set, and [`measure_catalogue`] sizes either as the provider
//! receives it.
//!
//! ## Deferred loading
//!
//! The catalogue is most of a cold prompt, and the model needs a handful of
//! its tools on most turns. [`defer_beyond_core`] marks every tool outside
//! [`LOADED_CORE`] deferred, on a turn whose model [`defers_on`] names: a
//! provider with on-demand loading (Anthropic's tool search, through embacle)
//! still receives every definition but loads one into the model's context only
//! when the model looks it up by name, and every other provider sends them all
//! loaded. A fallback tier whose model does not defer is handed them all loaded
//! ([`all_loaded`]). The prompt's names index says so, so the model knows a name it cannot see the parameters of is one
//! to load rather than one that does not exist — the failure that made a meal
//! question invent a dinner when `search_recipes` was dropped (c89da2396).
//!
//! The catalogue is most of a cold prompt. A coach-seat turn on 2026-10-26
//! sent 62,199 prompt tokens before the athlete had typed more than a line,
//! an estimated two thirds of it tool definitions, and every cold turn writes
//! that prefix to cache once per model (carnet#1196). It is also the first
//! thing a provider caches: change one description or one key's position and
//! the next call on every model writes the whole prefix again. That is why the
//! measurement carries a digest — two turns with different digests cannot
//! share a cache entry, whatever else they have in common.
//!
//! Sizes are taken in the Anthropic Messages wire shape — `name`,
//! `description`, `input_schema`, `defer_loading` when set, compact JSON, in
//! the order declared — the tier the cost was measured on. They leave out what
//! the provider adds: its tool-use preamble (286 tokens on the 5.5 models),
//! the cache marker on the last loaded tool, and, when tools are deferred, the
//! tool search definition embacle puts first and the move of the deferred
//! tools behind the loaded ones. Those follow from the declarations alone, so
//! the digest still tells two cache prefixes apart.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::Arc;

use pierre_config::environment::ServerConfig;
use pierre_core::models::{ConversationRecord, EffectiveTool, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::tokens::estimate_context_tokens;
use pierre_core::transport::Transport;
use pierre_database::RepositoryRegistry;
use pierre_llm::{FunctionDeclaration, Tool};
use pierre_mcp_schema::{JsonSchema, ToolSchema};
use pierre_services::coach_roster::coaches_group;
use pierre_services::coached_athlete::solo_athletes_coached_by;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::Sha256;
use tracing::warn;
use uuid::Uuid;

use crate::clean_room::HeldWrites;
use crate::coach_seat;
use crate::deployment_tools;
use crate::implementations::answer_privately;
use crate::implementations::call_room::CallRoom;
use crate::read_subject::named::{names_matched_for, NamingCall};
use crate::read_subject::strip_athlete_argument;
use crate::registry::ToolRegistry;
use crate::security::RoomReach;
use crate::tool_access::{self, Caller, CallerRole};
use crate::tool_selection::ToolSelectionService;
use dravr_tronc::mcp::canonical::to_canonical_value;

mod listing;
pub use listing::{Offer, TurnListing};

/// Hex characters of the SHA-256 kept as the catalogue digest
const DIGEST_HEX_LEN: usize = 16;

/// The tools a turn sends loaded when the rest are deferred: the ones the
/// model reaches for on most turns, so a typical turn loads nothing.
///
/// Recent activities and the training they add up to, the plan and its
/// writer, recovery and sleep, the athlete's profile, counts and totals over
/// any period, and memory. Every other tool is one search away by its name in
/// the prompt's index.
///
/// The plan's writer is loaded beside its reader even though its schema is
/// the largest in the core. A search returns five tools unless the model asks
/// for more, and `plan`, `save` or `intervals|calendar` each match more than
/// five of the deferred tools. On 2026-12-01 an agent built an athlete's plan
/// over six turns, found `push_training_plan` but never `save_training_plan`,
/// and told the athlete it had no tool to write the plan (carnet#1922).
pub const LOADED_CORE: &[&str] = &[
    "get_activities",
    "get_activity_intelligence",
    "get_athlete",
    "get_recovery_metrics",
    "get_sleep_sessions",
    "get_training_history",
    "get_training_plan",
    "query_activities",
    "recall_user_memory",
    "remember_fact",
    "save_training_plan",
];

/// Parameters a chat turn is never offered, and never forwarded when the
/// model sends one anyway.
///
/// `format` asks a tool for TOON instead of JSON. It is there for external MCP
/// clients, and on a chat turn it only ever cost: measured over 21 data-bearing
/// tools on 2026-10-31, TOON came out 1.4% to 6.2% larger than JSON once the
/// tool loop's projection ran, smaller on none of them, and on
/// `get_activities` the TOON envelope carried the activity IDs in a key the
/// projection drops, so the model could no longer chain `analyze_activity` or
/// `compare_activities` on what it had just listed (carnet#1314). Withholding it
/// from the declarations, the names index and the loopback listing keeps the
/// model from asking; [`chat_arguments`] covers a model that asks regardless,
/// because a prompt or its own training told it the option exists.
const CHAT_WITHHELD_PARAMETERS: &[&str] = &["format"];

/// Remove [`CHAT_WITHHELD_PARAMETERS`] from a tool's input schema.
pub(crate) fn withhold_chat_parameters(schema: &mut JsonSchema) {
    if let Some(properties) = &mut schema.properties {
        for name in CHAT_WITHHELD_PARAMETERS {
            properties.remove(*name);
        }
    }
    if let Some(required) = &mut schema.required {
        required.retain(|name| !CHAT_WITHHELD_PARAMETERS.contains(&name.as_str()));
    }
}

/// A chat tool call's arguments, less [`CHAT_WITHHELD_PARAMETERS`].
///
/// Every path a chat model's call reaches a tool through goes through this:
/// the API tool loop and the loopback MCP surface an agent CLI calls.
#[must_use]
pub fn chat_arguments(mut arguments: Value) -> Value {
    if let Some(object) = arguments.as_object_mut() {
        for name in CHAT_WITHHELD_PARAMETERS {
            object.remove(*name);
        }
    }
    arguments
}

/// Build the LLM tool definition set for chat-mode function calling.
///
/// Derives function declarations from the registry's chat-callable schemas
/// so the surface stays in lockstep with what the prose "Available Tools"
/// section of the system prompt advertises. The previous hand-curated 15-tool
/// list drifted from the registry — newer tools (endurance dossier/history,
/// nutrition, mobility) ended up advertised in prose but missing from the
/// function-calling surface, producing "no callable tool" refusals when
/// agent prompts referenced them.
///
/// Tool descriptions and parameter schemas come from each `McpTool`
/// implementation's `description()` / `input_schema()` methods, with any
/// contremaitre overlay already applied by `ToolRegistry::build_schema`, less
/// the parameters a chat turn is never offered (`format`; see
/// [`chat_arguments`]).
#[must_use]
pub fn build_mcp_tools(tool_registry: &ToolRegistry) -> Tool {
    declarations(tool_registry.chat_callable_schemas())
}

/// The function declarations for `schemas`, in the order given.
///
/// Parameters go through [`to_canonical_value`]: key order is part of the
/// prefix a provider caches.
#[must_use]
pub fn declarations(schemas: Vec<ToolSchema>) -> Tool {
    let function_declarations = schemas
        .into_iter()
        .map(|schema| {
            FunctionDeclaration::new(
                schema.name,
                schema.description,
                Some(to_canonical_value(&schema.input_schema)),
            )
        })
        .collect();
    Tool {
        function_declarations,
    }
}

/// Model families that are sent deferred tools: those the live incident
/// corpus found reach a deferred tool as reliably as a loaded one.
///
/// Opus 5.5 and Sonnet 5.5 did, and did better deferred than loaded
/// (2026-10-29: Opus 0 findings against 3 with every tool loaded, Sonnet 3
/// against 6). Haiku 5.5 did not: deferred, it answered rare-tool turns from
/// its own reckoning without loading the tool (6 of 8 against 8 of 8
/// loaded), so it gets every tool loaded. A family joins only on the same
/// evidence.
///
/// A prefix names a family, not a provider, so Copilot's ids for the same
/// models (`claude-sonnet-5.5`, `claude-opus-4.8`) match too. The
/// declarations it is then handed are inert there: only the Anthropic
/// provider reads `defer_loading`, and Copilot takes every tool loaded over
/// its MCP loopback with its own tool search switched off. The chat pipeline
/// defers a turn only when the chain's head is the Anthropic API, so a
/// Copilot-led turn reads the plain index.
const DEFERRING_MODEL_PREFIXES: &[&str] = &["claude-opus", "claude-sonnet"];

/// Whether a turn answered by `model` is sent deferred tools.
#[must_use]
pub fn defers_on(model: &str) -> bool {
    DEFERRING_MODEL_PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

/// `tools` with every declaration loaded: what a tier whose model does not
/// defer ([`defers_on`]) is sent when the chain's head deferred.
#[must_use]
pub fn all_loaded(tools: &Tool) -> Tool {
    let mut loaded = tools.clone();
    for decl in &mut loaded.function_declarations {
        decl.defer_loading = false;
    }
    loaded
}

/// Mark every declaration outside [`LOADED_CORE`] deferred.
///
/// Nothing is deferred when none of the core is in `tools`: a provider needs
/// one loaded tool besides its search, and a turn whose seat or admin left
/// out the whole core is better served by the narrower set sent loaded.
pub fn defer_beyond_core(tools: &mut Tool) {
    let in_core = |name: &str| LOADED_CORE.contains(&name);
    if !tools
        .function_declarations
        .iter()
        .any(|decl| in_core(&decl.name))
    {
        return;
    }
    for decl in &mut tools.function_declarations {
        decl.defer_loading = !in_core(&decl.name);
    }
}

/// The tools an admin switched off for one caller, by name
/// ([`EffectiveTool::is_switched_off`]): globally, for the tenant, for this
/// user, or off by catalogue default.
///
/// `tools/list` leaves them out, and a chat turn must leave out the same ones,
/// or the agent is offered a tool the deployment does not. Resolved once per
/// turn and shared by every surface that lists the turn's tools. Cheap to
/// clone.
#[derive(Debug, Clone, Default)]
pub struct SwitchedOff(Arc<HashSet<String>>);

impl SwitchedOff {
    /// What is switched off for `user_id` in `tenant_id`.
    ///
    /// A lookup that fails switches nothing off, as `tools/list` does: the
    /// listing falls back to the whole set and the executor still refuses a
    /// disabled tool.
    pub async fn resolve(
        tool_selection: &ToolSelectionService,
        tenant_id: TenantId,
        user_id: Uuid,
    ) -> Self {
        match tool_selection
            .get_effective_tools_for_user(tenant_id, user_id)
            .await
        {
            Ok(effective) => Self::from_effective(&effective),
            Err(e) => {
                warn!(
                    tenant_id = %tenant_id,
                    error = %e,
                    "chat tools: enablement lookup failed; offering every chat-callable tool"
                );
                Self::default()
            }
        }
    }

    /// The switched-off names among `effective`.
    #[must_use]
    pub fn from_effective(effective: &[EffectiveTool]) -> Self {
        Self(Arc::new(
            effective
                .iter()
                .filter(|tool| tool.is_switched_off())
                .map(|tool| tool.tool_name.clone())
                .collect(),
        ))
    }

    /// Whether `tool_name` is switched off.
    #[must_use]
    pub fn contains(&self, tool_name: &str) -> bool {
        self.0.contains(tool_name)
    }

    /// How many tools are switched off.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether nothing is switched off.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Who reads what a chat turn writes, as the room gates see it.
///
/// The one classifier `call_room` asks (carnet#1422), whether the caller
/// coaches the room's group, and whether that group is a room of one athlete.
///
/// A turn's listing offers a tool, and the `athlete` argument, only where a
/// call would be taken, so it reads the room the call would be decided in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnReaders {
    /// The caller alone: no conversation, or one confirmed private to them.
    CallerAlone,
    /// The room of a group the caller coaches.
    CoachedRoom,
    /// The room of a group the caller coaches whose one athlete they share
    /// with no other member ([`solo_athletes_coached_by`], carnet#1249):
    /// every room gate reads it as [`Self::CoachedRoom`], and the coach's
    /// lane in it answers their questions about its athlete privately
    /// (`answer_privately`, carnet#2048).
    CoachedRoomOfOne,
    /// The room of a group the caller does not coach.
    GroupRoom,
    /// Others may, unconfirmed: a conversation not confirmed private nor a
    /// group's room, such as a messaging group chat whose binding failed.
    Others,
}

impl TurnReaders {
    /// Who reads a turn `caller` sends on `conversation`, the row the turn
    /// read for them, when the turn is a direct message or not.
    pub async fn of_turn(
        repos: &RepositoryRegistry,
        conversation: &ConversationRecord,
        direct_message: bool,
        caller: Uuid,
    ) -> Self {
        let room = CallRoom::of_conversation(repos, conversation, direct_message).await;
        Self::of_room(repos, &room, caller).await
    }

    /// Who reads a call `caller` makes in `room`. The room is the caller's
    /// coached room by the one coach rule
    /// ([`pierre_services::coach_roster::coaches_group`]), so a coach whose coach access was
    /// taken back reads it as any member does, as the coach tools' gates do.
    /// A group whose coach cannot be read is taken for one the caller does
    /// not coach.
    pub(crate) async fn of_room(repos: &RepositoryRegistry, room: &CallRoom, caller: Uuid) -> Self {
        match room {
            CallRoom::Private => Self::CallerAlone,
            CallRoom::Unresolved => Self::Others,
            CallRoom::Group(group) => match coaches_group(repos, caller, group).await {
                Ok(true) => Self::coached(repos, group, caller).await,
                Ok(false) => Self::GroupRoom,
                Err(e) => {
                    warn!(error = %e, "chat tools: the room's coach could not be read; reading it as a room the caller does not coach");
                    Self::GroupRoom
                }
            },
        }
    }

    /// The room of `group`, which `caller` coaches: a room of one athlete
    /// when its one athlete is the coach's alone there. A room whose members
    /// cannot be read is taken for one of several, which offers no lane.
    async fn coached(repos: &RepositoryRegistry, group: &str, caller: Uuid) -> Self {
        let Ok(group) = Uuid::parse_str(group) else {
            return Self::CoachedRoom;
        };
        match solo_athletes_coached_by(repos, caller, &HashSet::from([group])).await {
            Ok(rooms) if rooms.contains_key(&group) => Self::CoachedRoomOfOne,
            Ok(_) => Self::CoachedRoom,
            Err(e) => {
                warn!(error = %e, "chat tools: the room's athletes could not be read; reading it as a room of several");
                Self::CoachedRoom
            }
        }
    }
}

impl RoomReach {
    /// Whether a call made where `readers` read it is taken.
    const fn admits(self, readers: TurnReaders) -> bool {
        match self {
            Self::Anywhere => true,
            Self::PrivateOrGroupRoom => !matches!(readers, TurnReaders::Others),
            Self::PrivateOrCoachedRoom => matches!(
                readers,
                TurnReaders::CallerAlone | TurnReaders::CoachedRoom | TurnReaders::CoachedRoomOfOne
            ),
            Self::PrivateOnly => matches!(readers, TurnReaders::CallerAlone),
        }
    }
}

/// Who one turn's tools are offered to, and where: what the listing decides
/// by beside the registry, the seat and the switched-off set.
#[derive(Debug, Clone, Copy)]
pub struct OfferedTo<'grant> {
    /// The transport the turn is served over (`None` is external, as at
    /// dispatch).
    pub transport: Option<Transport>,
    /// The grant the turn runs under.
    pub grant: &'grant [OAuthScope],
    /// The caller's role, read once for the turn.
    pub role: CallerRole,
    /// Who reads what the turn writes.
    pub readers: TurnReaders,
    /// What the turn read of members other than the caller
    /// ([`coach_seat::MemberReads`]): a write that can only act on the caller
    /// is then withheld beyond the room's view, and a write that files a
    /// fact or a prompt after any member read.
    pub member_reads: coach_seat::MemberReads,
}

/// The chat-callable tools one turn offers, in registry order.
///
/// Less those `seat` withholds, those switched off for the caller, those the
/// one access predicate withholds over `to.transport` under `to.grant`
/// ([`tool_access::withheld`]; `None` is external, as at dispatch), and those
/// the deployment can only fail ([`deployment_tools::answers_with`]: a
/// food-database tool with no USDA key), the same predicates the MCP and A2A
/// listings read.
///
/// A chat turn is decided for `to.role`, the caller's role the turn service read
/// once for the turn ([`CallerRole::resolve`]), through the one access check
/// `/mcp`, the A2A card and dispatch read (carnet#1511, plan site 5). On
/// Dravr's own surfaces the role changes nothing a chat turn offers: chat
/// never offers an admin tool, and the coach tools' own gates decide there.
/// On a turn served over an API key or the A2A text turn, a human coach is
/// offered the coach tools, which show only the members who allowed the
/// coach's assistant, and an admin is offered the tools kept in the app only
/// when the grant holds `admin`. The turn's executor is bound to the same
/// role, so its calls are refused exactly as this set leaves them out.
///
/// The `athlete` argument follows the `/mcp` rule on such a turn
/// ([`tool_access::retain_offered`], carnet#1511 Q16): a human coach is
/// offered it on the reads, and every other caller on no tool. In Dravr's
/// own app the coach is offered it on those reads in Home and their direct
/// messages alone (carnet#2068); dispatch takes a name by the same rule
/// ([`names_matched_for`]). In a coach's thread about one athlete, wherever
/// it is served, no chat turn is offered it on a training or wellness read
/// ([`ToolRegistry::chat_callable_schemas`]): the thread names its athlete.
/// A plan tool keeps the `athlete` it declares itself there (the plan reads,
/// and in the app the plan writes and `propose_athlete_link`), offered to
/// a coach alone; dispatch takes a name there only
/// when it is the thread's own athlete
/// (`plan_scope::resolve_subject_scope`) and refuses any other.
/// Nor is a turn whose `to.readers` are not the caller alone: a name is taken
/// only where the caller alone reads the reply, so in a group's room, or a
/// conversation not confirmed private, every name would be refused.
///
/// On a turn that answers a stored question, a write the turn's reads of
/// other members would hold is offered as it is: dispatch composes it in the
/// turn's clean room ([`crate::clean_room`], carnet#2041). Every other turn
/// ([`HeldWrites::Withheld`]) on the subject's own seat that read another
/// member's data wider than its room's own view, by a tool or by replaying
/// rows about them (`to.member_reads`), is offered no write that could only
/// act on the caller's own account, and one that read any other member at
/// all, the room's view included, no write that stores free text a later
/// prompt reads ([`WriteKind::FreeText`](crate::tool_data::WriteKind::FreeText),
/// carnet#1511 call 16); the coach's seats already withhold those writes. A
/// write that may name someone else is offered with `athlete` required
/// instead, since dispatch takes it then only naming them
/// ([`coach_seat::offer_after_member_read`]). The declarations are built once
/// the history is loaded, so a replayed read is known then; a read a tool
/// makes later in the turn narrows every later model call of the turn
/// ([`UniversalExecutor::offered_now`](crate::protocol::UniversalExecutor::offered_now)).
///
/// A clean room's listing ([`Offer::CleanRoom`]) offers its held write and
/// the reads of no one but the person and the write's target.
///
/// A turn in an admin's support session, which its [`TurnListing`] names, is
/// offered no tool that carries the record away, as dispatch refuses one
/// there. `answer_privately` is offered only under the turn's offer
/// ([`answer_privately::PrivateAskOffer`]), the value its executors are bound
/// to as well (carnet#2048).
///
/// The one set a turn's declarations, its names index and its loopback listing
/// are built from, so the three cannot disagree, and none offers a tool the
/// executor would refuse the turn when it starts. The index and the loopback
/// are listed once, from the reads the topic carries then; a read a tool
/// makes later in the turn refuses a write at dispatch, saying why, on those
/// tiers alone (carnet#1511 call 25, one of the two recorded exceptions to
/// I7; the grant taint of call 34 is the other). No input moves from turn
/// to turn but a member read, which holds while its origin is in the replay
/// window, so the set stays byte-stable and the provider's cached prefix
/// survives (carnet#1256).
#[must_use]
pub fn offered_schemas(
    registry: &ToolRegistry,
    listing: &TurnListing,
    to: OfferedTo<'_>,
    deployment: &ServerConfig,
) -> Vec<ToolSchema> {
    let (seat, held) = (listing.seat(), listing.held_writes());
    let OfferedTo {
        transport,
        grant,
        role,
        readers,
        member_reads,
    } = to;
    let caller = Caller {
        role,
        grant,
        transport,
        support_session: listing.support_session(),
        // A chat turn runs under the account's own grant, never a detailed
        // consent grant's ceiling.
        ceiling: None,
        // Nor in an outside client's package: a turn is Dravr's agent's.
        package: None,
    };
    // A training or wellness read is offered the argument where dispatch
    // takes a name ([`names_matched_for`]): never in a coach's thread about
    // one athlete, which names its athlete, nor in a clean room, which reads
    // its person and its write's target alone (carnet#2041). A plan tool
    // keeps its own `athlete`, which dispatch takes there only naming the
    // thread's athlete. Nowhere others read the reply is it offered at all,
    // where every room gate refuses a name, a plan tool's own `athlete`
    // included.
    let private = readers == TurnReaders::CallerAlone;
    // A clean room's listing offers no read a name, on every transport.
    let clean_room = matches!(listing.offer(), Offer::CleanRoom { .. });
    let names_athletes = private
        && !clean_room
        && names_matched_for(NamingCall {
            transport,
            seat,
            chat_turn: true,
            writes_own_reply: false,
            support_session: listing.support_session(),
            clean_room,
        })
        .is_some();
    let chat_callable = if names_athletes {
        registry.chat_callable_schemas_naming_athletes()
    } else {
        registry.chat_callable_schemas()
    };
    let mut schemas: Vec<ToolSchema> = chat_callable
        .into_iter()
        .filter(|schema| {
            !listing.switched_off().contains(&schema.name)
                && !seat.withholds(registry, &schema.name, held)
                && listing.offer().admits(registry, &schema.name)
                && registry.room_reach(&schema.name).admits(readers)
                && deployment_tools::answers_with(registry, &schema.name, deployment)
        })
        .collect();
    if !private {
        schemas.retain_mut(|schema| strip_athlete_argument(&mut schema.input_schema));
    }
    // `answer_privately` only under the turn's offer, which its executors
    // are bound to as well (carnet#2048).
    answer_privately::narrow_listing(listing.private_ask(), &mut schemas);
    tool_access::retain_offered(registry, &mut schemas, &caller);
    if seat.sender_is_subject() && held == HeldWrites::Withheld {
        schemas.retain_mut(|schema| {
            coach_seat::offer_after_member_read(registry, schema, member_reads)
        });
    }
    schemas
}

/// One tool's share of a catalogue
#[derive(Debug, Clone, Serialize)]
pub struct ToolSize {
    /// Tool name
    pub name: String,
    /// Bytes of the tool's serialized wire definition
    pub bytes: usize,
    /// Structure-aware token estimate of those bytes
    pub estimated_tokens: u32,
}

/// The wire size of a tool catalogue
#[derive(Debug, Clone, Serialize)]
pub struct CatalogueSize {
    /// Number of tool declarations
    pub tool_count: usize,
    /// Bytes of the serialized `tools` array
    pub bytes: usize,
    /// Structure-aware estimate from [`estimate_context_tokens`]. A provider's
    /// own count differs by tokenizer, and by model within one provider.
    pub estimated_tokens: u32,
    /// Leading hex of the SHA-256 of those bytes: two catalogues with the same
    /// digest open with the same cache prefix
    pub digest: String,
    /// How many of the tools are deferred
    pub deferred_count: usize,
    /// Bytes of the loaded tools alone: what the model holds in context before
    /// it searches. Equal to [`Self::bytes`] when nothing is deferred.
    pub loaded_bytes: usize,
    /// Structure-aware estimate of [`Self::loaded_bytes`]
    pub loaded_estimated_tokens: u32,
    /// Every tool, largest first
    pub per_tool: Vec<ToolSize>,
}

impl CatalogueSize {
    /// The `count` largest tools as `name=bytes`, comma-separated, for one log field
    #[must_use]
    pub fn largest(&self, count: usize) -> String {
        self.per_tool
            .iter()
            .take(count)
            .map(|tool| format!("{}={}", tool.name, tool.bytes))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// One tool definition as the Anthropic Messages API receives it
#[derive(Serialize)]
struct WireTool<'decl> {
    name: &'decl str,
    #[serde(skip_serializing_if = "str::is_empty")]
    description: &'decl str,
    input_schema: &'decl Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    defer_loading: bool,
}

/// Measure `tools` as the provider receives them.
///
/// A declaration without parameters is sized with the empty object schema
/// embacle sends in its place.
#[must_use]
pub fn measure_catalogue(tools: &Tool) -> CatalogueSize {
    use sha2::Digest;

    let empty_schema = json!({"type": "object", "properties": {}});
    let wire: Vec<WireTool<'_>> = tools
        .function_declarations
        .iter()
        .map(|decl| WireTool {
            name: &decl.name,
            description: &decl.description,
            input_schema: decl.parameters.as_ref().unwrap_or(&empty_schema),
            defer_loading: decl.defer_loading,
        })
        .collect();

    // Serializing borrowed strings and `Value`s cannot fail.
    let serialized = serde_json::to_string(&wire).unwrap_or_default();
    let digest: String = format!("{:x}", Sha256::digest(serialized.as_bytes()))
        .chars()
        .take(DIGEST_HEX_LEN)
        .collect();

    let mut per_tool: Vec<ToolSize> = wire
        .iter()
        .map(|tool| {
            let one = serde_json::to_string(tool).unwrap_or_default();
            ToolSize {
                name: tool.name.to_owned(),
                bytes: one.len(),
                estimated_tokens: estimate_context_tokens(&one),
            }
        })
        .collect();
    per_tool.sort_by_key(|tool| Reverse(tool.bytes));

    let loaded: Vec<&WireTool<'_>> = wire.iter().filter(|tool| !tool.defer_loading).collect();
    let loaded_serialized = serde_json::to_string(&loaded).unwrap_or_default();

    CatalogueSize {
        tool_count: wire.len(),
        bytes: serialized.len(),
        estimated_tokens: estimate_context_tokens(&serialized),
        digest,
        deferred_count: wire.len() - loaded.len(),
        loaded_bytes: loaded_serialized.len(),
        loaded_estimated_tokens: estimate_context_tokens(&loaded_serialized),
        per_tool,
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{TenantPlan, ToolCategory, ToolEnablementSource};

    use super::*;
    use crate::coach_seat::TurnSeat;

    fn effective(name: &str, is_enabled: bool, source: ToolEnablementSource) -> EffectiveTool {
        EffectiveTool {
            tool_name: name.to_owned(),
            display_name: name.to_owned(),
            description: String::new(),
            category: ToolCategory::Fitness,
            is_enabled,
            source,
            min_plan: TenantPlan::Starter,
        }
    }

    #[test]
    fn what_an_admin_switched_off_is_off_and_a_plan_gap_is_not() {
        let switched_off = SwitchedOff::from_effective(&[
            effective("on", true, ToolEnablementSource::Default),
            effective("catalogue_off", false, ToolEnablementSource::Default),
            effective("tenant_off", false, ToolEnablementSource::TenantOverride),
            effective("user_off", false, ToolEnablementSource::UserOverride),
            effective("global_off", false, ToolEnablementSource::GlobalDisabled),
            effective("above_plan", false, ToolEnablementSource::PlanRestriction),
            effective("user_on", true, ToolEnablementSource::UserOverride),
        ]);

        for name in ["catalogue_off", "tenant_off", "user_off", "global_off"] {
            assert!(switched_off.contains(name), "{name} must be switched off");
        }
        for name in ["on", "above_plan", "user_on"] {
            assert!(!switched_off.contains(name), "{name} must stay offered");
        }
        assert_eq!(
            switched_off.len(),
            4,
            "exactly the four admin-switched-off tools are off"
        );
    }

    #[test]
    fn beyond_the_core_every_tool_is_deferred() {
        let mut tools = catalogue(vec![
            declaration("get_activities", "core", None),
            declaration("search_recipes", "rare", None),
            declaration("get_athlete", "core", None),
        ]);

        defer_beyond_core(&mut tools);

        let deferred: Vec<(&str, bool)> = tools
            .function_declarations
            .iter()
            .map(|decl| (decl.name.as_str(), decl.defer_loading))
            .collect();
        assert_eq!(
            deferred,
            [
                ("get_activities", false),
                ("search_recipes", true),
                ("get_athlete", false)
            ],
            "only the tool outside LOADED_CORE is deferred, in declaration order"
        );
    }

    #[test]
    fn a_set_without_the_core_is_sent_loaded() {
        let mut tools = catalogue(vec![
            declaration("search_recipes", "rare", None),
            declaration("get_group_member_activities", "rare", None),
        ]);

        defer_beyond_core(&mut tools);

        assert!(
            tools
                .function_declarations
                .iter()
                .all(|decl| !decl.defer_loading),
            "a set holding none of the core must be sent loaded: a provider needs one loaded tool"
        );
    }

    #[test]
    fn the_loaded_size_leaves_the_deferred_tools_out_and_the_digest_sees_them() {
        let loaded = catalogue(vec![
            declaration("get_activities", "core", None),
            declaration("search_recipes", "rare", None),
        ]);
        let mut deferred = loaded.clone();
        defer_beyond_core(&mut deferred);

        let all_loaded = measure_catalogue(&loaded);
        let size = measure_catalogue(&deferred);

        assert_eq!(
            all_loaded.deferred_count, 0,
            "nothing is deferred before defer_beyond_core runs"
        );
        assert_eq!(
            all_loaded.loaded_bytes, all_loaded.bytes,
            "with nothing deferred the loaded size is the whole size"
        );
        assert_eq!(
            size.deferred_count, 1,
            "the one tool outside the core is deferred"
        );
        let core_only = measure_catalogue(&catalogue(vec![declaration(
            "get_activities",
            "core",
            None,
        )]));
        assert_eq!(
            size.loaded_bytes, core_only.bytes,
            "the loaded size must count the core tool alone"
        );
        assert_ne!(
            size.digest, all_loaded.digest,
            "deferring a tool changes the prefix, so it must change the digest"
        );
    }

    #[test]
    fn only_opus_and_sonnet_are_sent_deferred_tools() {
        assert!(defers_on("claude-opus-5-5"), "Opus 5.5 defers");
        assert!(defers_on("claude-sonnet-5-5"), "Sonnet 5.5 defers");
        for model in ["claude-haiku-5-5", "gemini-flash-lite-latest", ""] {
            assert!(
                !defers_on(model),
                "{model:?} must be sent every tool loaded"
            );
        }
    }

    #[test]
    fn all_loaded_clears_every_deferral() {
        let mut tools = catalogue(vec![
            declaration("get_activities", "core", None),
            declaration("search_recipes", "rare", None),
        ]);
        defer_beyond_core(&mut tools);

        let loaded = all_loaded(&tools);

        assert!(
            loaded
                .function_declarations
                .iter()
                .all(|decl| !decl.defer_loading),
            "a non-deferring tier must receive every tool loaded"
        );
        assert_eq!(
            loaded.function_declarations.len(),
            tools.function_declarations.len(),
            "loading the tools must not drop one"
        );
    }

    #[test]
    fn nothing_is_switched_off_by_default() {
        let switched_off = SwitchedOff::default();

        assert!(
            switched_off.is_empty(),
            "a default SwitchedOff must hold nothing"
        );
        assert!(
            !switched_off.contains("get_activities"),
            "a default SwitchedOff must switch no tool off"
        );
    }

    fn declaration(
        name: &str,
        description: &str,
        parameters: Option<Value>,
    ) -> FunctionDeclaration {
        FunctionDeclaration::new(name.to_owned(), description.to_owned(), parameters)
    }

    fn catalogue(declarations: Vec<FunctionDeclaration>) -> Tool {
        Tool {
            function_declarations: declarations,
        }
    }

    #[test]
    fn bytes_are_the_compact_wire_array() {
        let schema = json!({"type": "object", "properties": {"days": {"type": "integer"}}});
        let tools = catalogue(vec![
            declaration("get_stats", "Totals for a period.", Some(schema.clone())),
            declaration("ping", "", None),
        ]);
        let expected = serde_json::to_string(&json!([
            {"name": "get_stats", "description": "Totals for a period.", "input_schema": schema},
            {"name": "ping", "input_schema": {"type": "object", "properties": {}}},
        ]))
        .unwrap();

        let size = measure_catalogue(&tools);

        assert_eq!(size.tool_count, 2);
        assert_eq!(size.bytes, expected.len());
        assert_eq!(size.estimated_tokens, estimate_context_tokens(&expected));
    }

    #[test]
    fn per_tool_is_largest_first_and_sums_to_the_array_less_its_punctuation() {
        let tools = catalogue(vec![
            declaration("a", "short", None),
            declaration("b", "a much longer description than the first one", None),
            declaration("c", "medium length", None),
        ]);

        let size = measure_catalogue(&tools);

        let names: Vec<&str> = size.per_tool.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["b", "c", "a"]);
        // `[`, `]` and one comma between each pair of tools.
        let punctuation = 2 + (tools.function_declarations.len() - 1);
        let summed: usize = size.per_tool.iter().map(|t| t.bytes).sum();
        assert_eq!(summed + punctuation, size.bytes);
        assert_eq!(
            size.largest(2),
            format!("b={},c={}", size.per_tool[0].bytes, size.per_tool[1].bytes)
        );
    }

    #[test]
    fn digest_is_stable_and_moves_with_any_byte() {
        let base = catalogue(vec![declaration("get_stats", "Totals for a period.", None)]);
        let edited = catalogue(vec![declaration("get_stats", "Totals for a period!", None)]);

        let first = measure_catalogue(&base);

        assert_eq!(first.digest.len(), DIGEST_HEX_LEN);
        assert_eq!(first.digest, measure_catalogue(&base).digest);
        assert_ne!(first.digest, measure_catalogue(&edited).digest);
    }

    #[test]
    fn digest_moves_with_tool_order() {
        let forward = catalogue(vec![
            declaration("a", "x", None),
            declaration("b", "y", None),
        ]);
        let reversed = catalogue(vec![
            declaration("b", "y", None),
            declaration("a", "x", None),
        ]);

        assert_eq!(
            measure_catalogue(&forward).bytes,
            measure_catalogue(&reversed).bytes
        );
        assert_ne!(
            measure_catalogue(&forward).digest,
            measure_catalogue(&reversed).digest
        );
    }

    #[test]
    fn a_chat_schema_offers_no_format_and_requires_none() {
        let mut schema: JsonSchema = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "limit": {"type": "integer"},
                "format": {"type": "string", "description": "'json' (default) or 'toon'"}
            },
            "required": ["limit", "format"]
        }))
        .unwrap();

        withhold_chat_parameters(&mut schema);

        let properties = schema.properties.unwrap();
        assert!(
            properties.contains_key("limit"),
            "only `format` is withheld; `limit` must survive: {properties:?}"
        );
        assert!(
            !properties.contains_key("format"),
            "a chat turn must not be offered `format`: {properties:?}"
        );
        assert_eq!(
            schema.required,
            Some(vec!["limit".to_owned()]),
            "a withheld parameter left in `required` makes a strict provider reject every call"
        );
    }

    #[test]
    fn a_chat_call_asking_for_toon_reaches_the_tool_without_it() {
        let arguments = chat_arguments(json!({"limit": 30, "format": "toon"}));
        assert_eq!(
            arguments,
            json!({"limit": 30}),
            "`format` must be stripped before the call reaches the tool, the rest kept"
        );
        assert_eq!(
            chat_arguments(json!("not an object")),
            json!("not an object"),
            "a non-object argument value passes through for the tool to reject"
        );
    }

    #[test]
    fn an_empty_catalogue_is_the_empty_array() {
        let size = measure_catalogue(&catalogue(Vec::new()));

        assert_eq!(size.tool_count, 0);
        assert_eq!(size.bytes, 2);
        assert!(size.per_tool.is_empty());
        assert_eq!(size.largest(20), "");
    }

    /// What one chat turn offers from the nutrition tools on a deployment
    /// holding `usda_key`, over the A2A door a text turn comes in through.
    #[cfg(feature = "tools-nutrition")]
    fn offered_nutrition(usda_key: Option<&str>) -> Vec<String> {
        offered_nutrition_over(usda_key, Transport::A2a)
    }

    /// [`offered_nutrition`] for a turn served over `transport`.
    #[cfg(feature = "tools-nutrition")]
    fn offered_nutrition_over(usda_key: Option<&str>, transport: Transport) -> Vec<String> {
        use secrecy::SecretString;

        use crate::implementations::nutrition::create_nutrition_tools;

        let mut registry = ToolRegistry::new();
        for tool in create_nutrition_tools() {
            registry.register_with_category(Arc::from(tool), "nutrition");
        }
        let deployment = ServerConfig {
            usda_api_key: usda_key.map(SecretString::from),
            ..ServerConfig::default()
        };
        offered_schemas(
            &registry,
            &TurnListing::new(TurnSeat::Subject, SwitchedOff::default()),
            OfferedTo {
                transport: Some(transport),
                grant: &OAuthScope::self_grant(),
                role: CallerRole::default(),
                readers: TurnReaders::CallerAlone,
                member_reads: coach_seat::MemberReads::default(),
            },
            &deployment,
        )
        .into_iter()
        .map(|schema| schema.name)
        .collect()
    }

    #[cfg(feature = "tools-nutrition")]
    const FOOD_DATABASE_TOOLS: [&str; 3] =
        ["search_food", "get_food_details", "analyze_meal_nutrition"];

    #[cfg(feature = "tools-nutrition")]
    #[test]
    fn a_deployment_holding_the_usda_key_offers_the_food_tools_to_chat() {
        let offered = offered_nutrition(Some("a-usda-key"));
        for food_tool in FOOD_DATABASE_TOOLS {
            assert!(
                offered.iter().any(|name| name == food_tool),
                "bug: a deployment holding the USDA key must offer {food_tool} to chat: {offered:?}"
            );
        }
    }

    #[cfg(feature = "tools-nutrition")]
    #[test]
    fn a_deployment_with_no_usda_key_offers_chat_no_food_tool() {
        for key in [None, Some("")] {
            let offered = offered_nutrition(key);
            for food_tool in FOOD_DATABASE_TOOLS {
                assert!(
                    !offered.iter().any(|name| name == food_tool),
                    "bug: a chat turn on a deployment with no USDA key ({key:?}) is offered {food_tool}, which can only fail"
                );
            }
            // `calculate_daily_nutrition` calls no food database, so the key
            // never decides it; it runs only on Dravr's own surfaces
            // (carnet#1565), so the in-app turn is where it stays offered.
            let in_app = offered_nutrition_over(key, Transport::WebApp);
            assert!(
                in_app
                    .iter()
                    .any(|name| name == "calculate_daily_nutrition"),
                "bug: a nutrition tool that calls no food database stays offered: {in_app:?}"
            );
            assert!(
                !offered
                    .iter()
                    .any(|name| name == "calculate_daily_nutrition"),
                "bug: an A2A turn is offered a tool kept to Dravr's own surfaces: {offered:?}"
            );
        }
    }
}
