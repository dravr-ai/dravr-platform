// ABOUTME: Forges a fresh chat conversation for an athlete — agent binding, counterpart title, channel stamp, guided flow
// ABOUTME: One ceremony for every caller: the messaging self-heal, /reset on any surface, and the title rule REST create shares

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Creating a conversation an athlete lands in.
//!
//! Two callers need the same five steps and must not drift apart: the
//! messaging ingress, when a session's `pierre_conversation_id` cannot be
//! reused, and `/reset`, when the athlete asks for a clean thread. Both want a
//! row bound to the right agent, titled after who the athlete is talking to,
//! stamped with the surface it was opened from, and — for an athlete who has
//! told us nothing yet — carrying the guided walk that stands in for the web
//! signup form.
//!
//! The title rule ([`counterpart_title`]) is public on its own because the
//! REST create route names a thread the same way without running the rest of
//! the ceremony: the room's name, else the bound agent's title, else the
//! untitled name ([`untitled_title`]) until the athlete's first words in it
//! name it. The stored title is what every list row and thread header prints,
//! on both clients, so it has to be meaningful the moment the row exists.
//!
//! Everything here is a repository call, which is why it can live below both
//! callers rather than in either one.

use std::fmt;

use pierre_config::constants::usage_quotas::{
    DEFAULT_MAX_ACTIVE_CONVERSATIONS, UNLIMITED_CONVERSATIONS,
};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ARCHIVED_CONVERSATION_QUOTA, KEY_NEW_CONVERSATION_TITLE,
    KEY_RESET_QUOTA,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::agents::Agent;
use pierre_core::models::{
    ConversationRecord, CoverageMap, GuidedFlow, OnboardingState, TenantId, SUPPORTED_LOCALES,
};
use pierre_core::usage_log::{self, LimitHit};
use pierre_core::uuid_utils;
use pierre_database::repositories::{
    ChatRepository, GroupRoomClaim, NewConversation, Reactivation, SlotClaim,
};
use pierre_database::RepositoryRegistry;
use pierre_llm::config::LlmChain;
use pierre_providers::ai_scope;
use pierre_runtime_context::{default_admin_config, AdminConfigLookup, ConfigLookupScope};
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::agent_selection::{record_agent_selection, AgentSelectionSource};
use crate::agents::user_sees_coach_tools;
use crate::answering_agent::room_agent;
use crate::default_agent::own_thread_default;
use crate::intake::{athlete_steps_waived, is_outstanding};
use crate::locale::user_locale;

/// Which agent the fresh conversation binds to.
#[derive(Debug, Clone, Copy)]
pub enum ForgeAgent<'a> {
    /// The athlete's tenant-level selected agent, else the tenant's first
    /// system agent. What a messaging DM uses: the session carries no agent
    /// of its own, and a DM with no agent at all is answered by the house
    /// prompt with nothing to name it after, so the room bind's fallback
    /// applies to a DM too.
    Selected,
    /// The athlete's tenant-level selected agent, or none. What a room
    /// member's row uses — the row a room session forges, whether the group
    /// is attached now or retrofitted on a later turn. The room's own agent
    /// lives on the group and answers there, and a system agent bound to the
    /// member's row would shadow the selected-agent rung every
    /// athlete-scoped read (`/plan`) resolves through.
    SelectedInRoom,
    /// The agent named here, carried from the thread being replaced. What
    /// `/reset` uses in the app, so an athlete resetting a conversation with
    /// one agent does not silently land on another. Kept only when the
    /// athlete may be bound to it: the thread it is carried from may be
    /// another person's, or bound before the athlete lost the agent. Else
    /// [`Self::Selected`] in a thread of their own. A room's row keeps it only
    /// when it is not the agent the room's group runs, and else is bound to
    /// none, so it follows the group.
    Explicit(Option<&'a str>),
}

/// Everything [`forge_conversation`] needs.
#[derive(Debug)]
pub struct ForgeParams<'a> {
    /// The id the row takes when the caller chose it; `None` mints one.
    pub id: Option<&'a str>,
    /// The athlete the conversation belongs to.
    pub user_id: &'a str,
    /// Tenant that will own the `chat_conversations` row.
    ///
    /// A 1:1 thread files under the athlete's own tenant, a shared room under
    /// the channel's — pass the tenant the caller's *conversation* lives in,
    /// never the caller's own, or every later turn reads an empty thread.
    pub tenant_id: TenantId,
    /// What the row is called when it has neither a room nor an agent to be
    /// named after — the untitled name in the athlete's language
    /// ([`untitled_title`]). See [`counterpart_title`] for the rule that runs
    /// first.
    pub title_fallback: &'a str,
    /// Model recorded on the thread — the one asked for, else the model the
    /// chain's head runs, as [`resolve_conversation_model`] picks it.
    /// A turn runs on the configured model and reads this one only when none
    /// is configured (carnet#824).
    pub model: &'a str,
    /// Which agent to bind.
    pub agent: ForgeAgent<'a>,
    /// Group the thread belongs to, when it is a group thread.
    pub group_id: Option<&'a str>,
    /// Surface the conversation was opened from (`telegram`, `web`, …). The
    /// column defaults to `web`, so a thread forged from anywhere else must
    /// say so or it is badged wrong for the rest of its life.
    pub channel_type: &'a str,
    /// What to attribute the agent-usage bump to. `MessagingSession` for a
    /// channel thread, `ChatConversation` for one opened in the app — the
    /// counter measures conversations, not choices, so every forge records
    /// one.
    pub selection_source: AgentSelectionSource,
    /// Whether the row is its owner's plan thread (carnet#1841), set as the
    /// row is written.
    pub plan_thread: bool,
    /// Whether to offer the guided walk on the fresh row.
    ///
    /// True for a 1:1 thread, where the walk is how an athlete who never saw
    /// the web wizard tells us who they are. It still only fires for an
    /// athlete who has answered nothing anywhere — see [`start_guided_flow`].
    pub guided_flow: bool,
    /// Whether the forge answers to the athlete's conversation cap.
    pub quota: SlotQuota<'a>,
}

/// The `usage_quotas.max_active_conversations` key every quota read names.
pub const MAX_ACTIVE_CONVERSATIONS_KEY: &str = "usage_quotas.max_active_conversations";

/// The conversation cap in force for one athlete.
///
/// Resolved user → tenant → global, with the registered default when the
/// lookup fails or the key is unset. [`UNLIMITED_CONVERSATIONS`] (`0`) means
/// no cap.
pub async fn max_active_conversations(
    admin_config: &dyn AdminConfigLookup,
    user_id: &str,
    tenant_id: TenantId,
) -> i64 {
    admin_config
        .get_value(
            MAX_ACTIVE_CONVERSATIONS_KEY,
            ConfigLookupScope::user(user_id, &tenant_id.to_string()),
        )
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_i64())
        .unwrap_or(DEFAULT_MAX_ACTIVE_CONVERSATIONS)
}

/// Whether a new conversation answers to the athlete's
/// `max_active_conversations` cap.
#[derive(Clone, Copy)]
pub enum SlotQuota<'a> {
    /// The athlete asked for a fresh thread — the REST create, `/reset` — so
    /// the cap applies. The lookup resolves it; `None` degrades to the
    /// registered defaults, never to no cap.
    Capped(Option<&'a dyn AdminConfigLookup>),
    /// The platform forges the thread to keep a channel alive — a messaging
    /// session repaired, a first contact answered. Refusing there leaves the
    /// channel dead, with no sidebar to delete from, so no cap applies.
    Exempt,
}

impl fmt::Debug for SlotQuota<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capped(lookup) => f
                .debug_struct("Capped")
                .field("has_lookup", &lookup.is_some())
                .finish(),
            Self::Exempt => f.write_str("Exempt"),
        }
    }
}

/// Create a conversation under the athlete's `max_active_conversations` cap.
///
/// The cap counts the active conversations the athlete *owns* in the tenant —
/// every owned row a `/reset` has not archived — which the sidebar lets them
/// delete. The count and the insert are decided together, under the owner
/// slot lock, by [`ChatRepository::create_conversation_within_cap`], so two
/// requests at 9/10 cannot both get the tenth slot.
///
/// # Errors
///
/// [`AppError::quota_exceeded`] with `limit_type` `max_active_conversations`
/// when the owner is at the cap under [`SlotQuota::Capped`]; nothing is
/// written then. The database error when the transaction fails. An
/// [`UNLIMITED_CONVERSATIONS`] cap never refuses.
pub async fn create_conversation_slot(
    repos: &RepositoryRegistry,
    quota: SlotQuota<'_>,
    new: &NewConversation<'_>,
) -> AppResult<ConversationRecord> {
    let cap = match quota {
        SlotQuota::Capped(admin_config) => {
            resolved_cap(admin_config, new.user_id, new.tenant_id).await
        }
        SlotQuota::Exempt => None,
    };
    match repos.chat.create_conversation_within_cap(new, cap).await? {
        SlotClaim::Claimed(conversation) => Ok(*conversation),
        SlotClaim::AtCap { current } => Err(conversation_cap_error(
            new.user_id,
            new.tenant_id,
            current,
            cap.unwrap_or(UNLIMITED_CONVERSATIONS),
        )),
    }
}

/// Whether the conversation [`open_group_room_slot`] answers with was
/// already held or opened by that call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomOrigin {
    /// The owner already held it; nothing was written.
    Held,
    /// Opened by this call; it took one of the owner's slots.
    Opened,
}

/// The conversation `new.user_id` holds in `new.group_id`'s room, or one
/// opened now under the same cap [`create_conversation_slot`] applies, and
/// whether it was opened by this call.
///
/// The lookup and the create are one decision under the owner slot lock
/// ([`ChatRepository::open_group_conversation`]), so two opens racing each
/// other — the same coach tapping on two devices — return one room.
///
/// # Errors
///
/// The [`create_conversation_slot`] refusal when the owner holds no room and
/// is at the cap; nothing is written then. The database error when the
/// transaction fails.
pub async fn open_group_room_slot(
    repos: &RepositoryRegistry,
    quota: SlotQuota<'_>,
    new: &NewConversation<'_>,
) -> AppResult<(ConversationRecord, RoomOrigin)> {
    let cap = match quota {
        SlotQuota::Capped(admin_config) => {
            resolved_cap(admin_config, new.user_id, new.tenant_id).await
        }
        SlotQuota::Exempt => None,
    };
    match repos.chat.open_group_conversation(new, cap).await? {
        GroupRoomClaim::Held(conversation) => Ok((*conversation, RoomOrigin::Held)),
        GroupRoomClaim::Opened(conversation) => Ok((*conversation, RoomOrigin::Opened)),
        GroupRoomClaim::AtCap { current } => Err(conversation_cap_error(
            new.user_id,
            new.tenant_id,
            current,
            cap.unwrap_or(UNLIMITED_CONVERSATIONS),
        )),
    }
}

/// Bring an archived conversation back into the active set before a turn is
/// written to it, under the same cap a fresh thread answers to.
///
/// A thread `/reset` archived holds no slot, so a turn posted into it asks for
/// one: without this, archiving and then chatting on in the old thread would
/// sidestep `max_active_conversations` entirely. The chat turn service calls
/// it for every athlete coaching turn, and the command dispatcher for every
/// command that carries the thread on, before anything is persisted. A thread
/// that is active, or that someone else owns (it holds their slot, not the
/// poster's), passes untouched.
///
/// The archive state is read fresh — one owner-scoped primary-key read — and
/// the cap is resolved only when the thread is archived, so the common case,
/// a turn into an active thread, costs that one read. An archived thread is reactivated
/// under the owner slot lock [`create_conversation_slot`] takes, which
/// re-reads the archive state, so a reactivation and a create cannot both
/// take the last slot.
///
/// # Errors
///
/// The [`create_conversation_slot`] refusal — [`AppError::quota_exceeded`]
/// with `limit_type` `max_active_conversations` — when the owner is at the
/// cap; the thread then stays archived. The database error when the lookup or
/// the update fails.
pub async fn reactivate_for_turn(
    repos: &RepositoryRegistry,
    admin_config: Option<&dyn AdminConfigLookup>,
    user_id: &str,
    tenant_id: TenantId,
    conversation_id: &str,
) -> AppResult<()> {
    if !repos
        .chat
        .is_conversation_archived(conversation_id, user_id, tenant_id)
        .await?
    {
        return Ok(());
    }
    let cap = resolved_cap(admin_config, user_id, tenant_id).await;
    match repos
        .chat
        .reactivate_conversation(conversation_id, user_id, tenant_id, cap)
        .await?
    {
        Reactivation::NotArchived => Ok(()),
        Reactivation::Reactivated => {
            info!(
                user_id,
                conversation_id, "archived conversation reactivated by a new turn"
            );
            Ok(())
        }
        Reactivation::AtCap { current } => Err(archived_conversation_cap_error(
            user_id,
            tenant_id,
            current,
            cap.unwrap_or(UNLIMITED_CONVERSATIONS),
        )),
    }
}

/// The athlete's words for a `max_active_conversations` refusal on a
/// messaging surface, in `locale`: the cap they hit and what to do about it.
///
/// A refusal whose `details.reason` is `conversation_archived` says the thread they
/// wrote into is archived, since "before starting another" would be wrong
/// there — they started nothing. `None` for any other error, which keeps its
/// own rendering.
#[must_use]
pub fn conversation_cap_reply(
    err: &AppError,
    strings: &MessagingStringsRegistry,
    locale: &str,
) -> Option<String> {
    if err.code != ErrorCode::QuotaExceeded {
        return None;
    }
    let details = err.details.as_deref()?;
    if details.get("limit_type").and_then(Value::as_str) != Some(CONVERSATION_CAP_LIMIT_TYPE) {
        return None;
    }
    let cap = details.get("limit").and_then(Value::as_i64)?;
    let key = if details.get("reason").and_then(Value::as_str) == Some(ARCHIVED_CONVERSATION_REASON)
    {
        KEY_ARCHIVED_CONVERSATION_QUOTA
    } else {
        KEY_RESET_QUOTA
    };
    Some(strings.render(key, locale, &[&cap.to_string()]))
}

/// The `limit_type` every conversation-cap refusal carries.
const CONVERSATION_CAP_LIMIT_TYPE: &str = "max_active_conversations";

/// The `details.reason` of a cap refusal for a turn into an archived thread.
///
/// Both clients read it (`quotaKey` in `@pierre/ui-logic`) to word the refusal
/// as "this conversation is archived" rather than "delete one to start a new
/// one", and [`conversation_cap_reply`] does the same on messaging.
const ARCHIVED_CONVERSATION_REASON: &str = "conversation_archived";

/// The one refusal shape for the conversation cap, whichever path hit it,
/// logged as the usage limit `user_id` reached.
fn conversation_cap_error(user_id: &str, tenant_id: TenantId, current: i64, cap: i64) -> AppError {
    let tenant_id = tenant_id.to_string();
    usage_log::limit_reached(&LimitHit {
        user_id,
        tenant_id: Some(&tenant_id),
        limit_type: CONVERSATION_CAP_LIMIT_TYPE,
        current,
        limit: cap,
        surface: "chat",
    });
    AppError::quota_exceeded(CONVERSATION_CAP_LIMIT_TYPE, current, cap, "")
}

/// The cap refusal for a turn into an archived thread: the same shape as
/// [`conversation_cap_error`], plus `details.reason` naming the archive.
fn archived_conversation_cap_error(
    user_id: &str,
    tenant_id: TenantId,
    current: i64,
    cap: i64,
) -> AppError {
    let mut err = conversation_cap_error(user_id, tenant_id, current, cap);
    if let Some(Value::Object(details)) = err.details.as_deref_mut() {
        details.insert(
            "reason".to_owned(),
            Value::from(ARCHIVED_CONVERSATION_REASON),
        );
    }
    err
}

/// The cap in force, `None` when it is [`UNLIMITED_CONVERSATIONS`].
///
/// Degrades to the registered defaults when admin config is not wired into
/// the running server — never to no cap.
async fn resolved_cap(
    admin_config: Option<&dyn AdminConfigLookup>,
    user_id: &str,
    tenant_id: TenantId,
) -> Option<i64> {
    let registered_defaults: &dyn AdminConfigLookup = default_admin_config();
    let admin_config = admin_config.unwrap_or(registered_defaults);
    let cap = max_active_conversations(admin_config, user_id, tenant_id).await;
    (cap != UNLIMITED_CONVERSATIONS).then_some(cap)
}

/// The model recorded on a new conversation.
///
/// The one asked for, else the model `llm_chain`'s head runs (its
/// `PIERRE_LLM_CHAIN` entry's, else that provider's default) — the chain the
/// server read at boot. Turns run on the configured model; this record is
/// their fallback when none is configured (carnet#824).
///
/// # Errors
///
/// Returns [`AppError::config`] when no model is given and the chain's head
/// resolves none.
pub fn resolve_conversation_model(
    requested: Option<&str>,
    llm_chain: &LlmChain,
) -> AppResult<String> {
    requested.map_or_else(
        || {
            llm_chain.head_model().ok_or_else(|| {
                AppError::config(
                    "No model specified and the PIERRE_LLM_CHAIN head names no model \
                     (write it as provider=model)",
                )
            })
        },
        |m| Ok(m.to_owned()),
    )
}

/// Create the conversation and return its id.
///
/// Best-effort for everything after the row exists: an agent-usage write, a
/// channel stamp or a guided-flow start that fails costs a nicety, never the
/// conversation the athlete is about to be dropped into.
///
/// # Errors
///
/// Returns the [`create_conversation_slot`] refusal when a
/// [`SlotQuota::Capped`] forge finds the athlete at their cap, and the
/// database error when the row cannot be created or a carried-over agent
/// cannot be read.
pub async fn forge_conversation(
    repos: &RepositoryRegistry,
    params: ForgeParams<'_>,
) -> AppResult<String> {
    let ForgeParams {
        id,
        user_id,
        tenant_id,
        title_fallback,
        model,
        agent,
        group_id,
        channel_type,
        selection_source,
        plan_thread,
        guided_flow,
        quota,
    } = params;

    let agent_id = match agent {
        ForgeAgent::Selected => selected_or_system_agent_for(repos, tenant_id, user_id).await,
        ForgeAgent::SelectedInRoom => selected_agent_id(repos, tenant_id, user_id).await,
        ForgeAgent::Explicit(Some(carried)) => {
            carried_agent(repos, tenant_id, user_id, group_id, carried).await?
        }
        ForgeAgent::Explicit(None) => None,
    };
    let title = counterpart_title(
        repos,
        tenant_id,
        user_id,
        group_id,
        agent_id.as_deref(),
        title_fallback,
    )
    .await;

    let conversation = create_conversation_slot(
        repos,
        quota,
        &NewConversation {
            id,
            user_id,
            tenant_id,
            title: &title,
            model,
            agent_id: agent_id.as_deref(),
            group_id,
            plan_thread,
        },
    )
    .await?;
    let conversation_id = conversation.id;

    if let Some(agent_id) = agent_id.as_deref() {
        record_agent_usage(repos, agent_id, user_id, tenant_id, selection_source).await;
    }
    if guided_flow {
        start_guided_flow(repos, tenant_id, user_id, &conversation_id).await;
    }
    stamp_channel_origin(
        repos.chat.as_ref(),
        &conversation_id,
        user_id,
        tenant_id,
        channel_type,
    )
    .await;

    Ok(conversation_id)
}

/// The agent a thread forged for `user_id` keeps of `agent_id`, the binding
/// carried over from the thread it replaces.
///
/// `agent_id` itself when the athlete may bind it, by the rule every chosen
/// agent meets ([`require_bindable_agent`](crate::agents::require_bindable_agent),
/// or [`require_room_agent`](crate::agents::require_room_agent) for a room's
/// row). Otherwise what a thread of their own forged with no agent named
/// binds, and nothing in a room: its group's current agent answers there, and
/// a selection bound to the row would answer instead. Carrying the agent the
/// group runs binds nothing either, so the row follows the group's next one.
async fn carried_agent(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: &str,
    group_id: Option<&str>,
    agent_id: &str,
) -> AppResult<Option<String>> {
    let user = uuid_utils::parse_uuid(user_id)?;
    if let Some(room) = group_id {
        let groups_own = room_agent(repos, room, user_id, tenant_id).await?;
        if groups_own.is_some_and(|agent| agent.id.to_string() == agent_id) {
            return Ok(None);
        }
    }
    let bindable = match repos.agents.get_by_id(agent_id, user, tenant_id).await? {
        Some(agent) if agent.is_coach_facing() => {
            group_id.is_none() && user_sees_coach_tools(repos.users.as_ref(), user).await
        }
        found => found.is_some(),
    };
    if bindable {
        return Ok(Some(agent_id.to_owned()));
    }
    if group_id.is_some() {
        return Ok(None);
    }
    Ok(selected_or_system_agent(repos, tenant_id, user).await)
}

/// The agent the athlete selected in the tenant, while they can read it.
///
/// The stored pointer outlives what allowed it (an assignment that ended, a
/// listing unpublished), so it counts only when the agent still reads. A
/// lookup failure reads as "no selection".
async fn readable_selection(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
) -> Option<Agent> {
    let selected = repos
        .tenants
        .get_selected_agent(tenant_id, user_id)
        .await
        .ok()??;
    repos
        .agents
        .get_by_id(&selected, user_id, tenant_id)
        .await
        .ok()?
}

/// The athlete's tenant-level selected agent, or `None`.
///
/// What a room row binds: the selection alone, never a system agent, so the
/// member's row shadows nothing (see [`ForgeAgent::SelectedInRoom`]). A
/// lookup failure reads as "no selection".
///
/// A room is where athletes talk, so a coach-facing selection — the roster
/// agent a coach who does not train holds — reads as no selection here, and
/// so does one the athlete can no longer read.
pub async fn selected_agent_id(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: &str,
) -> Option<String> {
    let parsed = Uuid::parse_str(user_id).ok()?;
    readable_selection(repos, tenant_id, parsed)
        .await
        .filter(|agent| !agent.is_coach_facing())
        .map(|agent| agent.id.to_string())
}

/// The person's tenant-level selected agent while they can read it, else the
/// default for their own thread ([`own_thread_default`]), else `None`.
///
/// One answer for every place a person's own 1:1 thread is bound to an agent
/// without them naming one: the DM forge and the per-turn rebind. A lookup
/// failure reads as "no agent" — the thread is still usable on the house
/// prompt, the attribution panels simply skip it. The onboarding steps are
/// read only when nothing readable is selected; an unreadable record reads as an
/// athlete, the default every account had before the coach-only answer.
pub async fn selected_or_system_agent(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
) -> Option<String> {
    if let Some(selected) = readable_selection(repos, tenant_id, user_id).await {
        return Some(selected.id.to_string());
    }
    let system = repos.agents.list_catalogue_system_agents().await.ok()?;
    let coach_only = repos
        .user_onboarding
        .get_onboarding_steps(&user_id.to_string())
        .await
        .is_ok_and(|steps| athlete_steps_waived(&steps));
    own_thread_default(&system, coach_only)
}

/// [`selected_or_system_agent`] for a textual user id.
pub async fn selected_or_system_agent_for(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: &str,
) -> Option<String> {
    let parsed = Uuid::parse_str(user_id).ok()?;
    selected_or_system_agent(repos, tenant_id, parsed).await
}

/// The title a conversation is stored under: the room's name, else the bound
/// agent's title, else `fallback`.
///
/// A row with a room is the room, whoever answers in it; a 1:1 thread is the
/// agent the athlete talks to — on Telegram the DM with the bot carries the
/// bot's name on every thread, so the agent is the one fact that tells two
/// rows apart. Both clients print this value as-is, so the lookups happen
/// here, once, rather than in every list and header. A lookup that fails
/// falls through to the next tier rather than failing the forge.
pub async fn counterpart_title(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: &str,
    group_id: Option<&str>,
    agent_id: Option<&str>,
    fallback: &str,
) -> String {
    let group_name = match group_id {
        Some(id) => repos
            .groups
            .get_group(id, tenant_id)
            .await
            .ok()
            .flatten()
            .map(|group| group.name),
        None => None,
    };
    let agent_title = match (agent_id, Uuid::parse_str(user_id).ok()) {
        (Some(id), Some(user)) => agent_title(repos, id, user, tenant_id).await,
        _ => None,
    };
    forged_title(group_name.as_deref(), agent_title.as_deref(), fallback)
}

/// The bound agent's title, when the athlete can see the agent.
///
/// `get_by_id` answers for the athlete's own agents, every system agent and
/// the agents on their team.
pub async fn agent_title(
    repos: &RepositoryRegistry,
    agent_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Option<String> {
    repos
        .agents
        .get_by_id(agent_id, user_id, tenant_id)
        .await
        .ok()
        .flatten()
        .map(|agent| agent.title)
}

/// The pure title rule behind [`counterpart_title`]: room, else agent, else
/// the fallback. A blank name at any tier counts as absent.
#[must_use]
pub fn forged_title(group_name: Option<&str>, agent_title: Option<&str>, fallback: &str) -> String {
    fn present(name: Option<&str>) -> Option<&str> {
        name.map(str::trim).filter(|name| !name.is_empty())
    }
    present(group_name)
        .or_else(|| present(agent_title))
        .unwrap_or(fallback)
        .to_owned()
}

/// Best-effort `agent_assignments.use_count++` through the shared recorder,
/// which also emits `agent.selected`.
pub(crate) async fn record_agent_usage(
    repos: &RepositoryRegistry,
    agent_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    source: AgentSelectionSource,
) {
    let Ok(user_uuid) = Uuid::parse_str(user_id) else {
        return;
    };
    if let Err(e) = record_agent_selection(
        repos.agents.as_ref(),
        agent_id,
        user_uuid,
        tenant_id,
        source,
    )
    .await
    {
        warn!(error = %e, agent_id, "Failed to record coach usage on a forged conversation");
    }
}

/// Record which surface opened the conversation.
async fn stamp_channel_origin(
    chat: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    channel_type: &str,
) {
    if let Err(e) = chat
        .set_conversation_channel(conversation_id, user_id, tenant_id, channel_type)
        .await
    {
        warn!(error = %e, conversation_id, "Failed to stamp the conversation's channel_type");
    }
}

/// Put the intake, or failing that the pillar walk, on a fresh conversation.
///
/// The intake wins when it is outstanding, because it asks the two things
/// every later answer is read against. Neither fires for an athlete who has
/// already answered — on any surface, since coverage is shared.
pub async fn start_guided_flow(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: &str,
    conversation_id: &str,
) {
    if !maybe_start_intake(repos, user_id, conversation_id, tenant_id).await {
        maybe_start_pillar_walk(repos, tenant_id, user_id, conversation_id).await;
    }
}

/// Start the intake when the athlete still owes it. Returns whether it took.
async fn maybe_start_intake(
    repos: &RepositoryRegistry,
    user_id: &str,
    conversation_id: &str,
    tenant_id: TenantId,
) -> bool {
    let steps = match repos.user_onboarding.get_onboarding_steps(user_id).await {
        Ok(steps) => steps,
        Err(e) => {
            warn!(error = %e, "intake: could not read the onboarding steps; not starting");
            return false;
        }
    };
    if !is_outstanding(&steps) {
        return false;
    }
    activate(repos, conversation_id, tenant_id, GuidedFlow::Intake).await
}

/// Start the guided pillar walk when the athlete has told us nothing yet.
///
/// This is how a chat surface reaches parity with the web wizard: the wizard
/// asks on a form, the walk asks conversationally. Only fires on a genuinely
/// empty dossier — a returning athlete, or anyone who already answered on web,
/// is left alone, because coverage is shared across surfaces precisely so the
/// two never both ask.
///
/// Public because the intake hands over to it: an athlete who has just
/// finished the two intake questions is offered the walk on the same thread.
///
/// Never starts for a coach who said they do not train: the walk asks about
/// the person's own life and training, which is the athlete questionnaire the
/// coach was promised they would not get. Never starts on an outside client's
/// call either, which cannot read the coverage it decides on.
pub async fn maybe_start_pillar_walk(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: &str,
    conversation_id: &str,
) {
    let Ok(user_uuid) = Uuid::parse_str(user_id) else {
        return;
    };
    // Coverage is the agent's memory, which an outside client's call never
    // reads (T3, carnet#1966): withheld would read as nothing captured and
    // start a walk the athlete may already have done.
    if ai_scope::memory_withheld_outside() {
        return;
    }
    match repos.user_onboarding.get_onboarding_steps(user_id).await {
        Ok(steps) if athlete_steps_waived(&steps) => return,
        Ok(_) => {}
        Err(e) => {
            warn!(error = %e, "pillar walk: could not read the onboarding steps; not starting");
            return;
        }
    }
    let Ok(dossier) = repos
        .dossier
        .compose_dossier(
            tenant_id,
            user_uuid,
            ai_scope::readable_policy(),
            &ai_scope::admit_derived,
            &ai_scope::admit_memory_by_stamp,
        )
        .await
    else {
        return;
    };
    // Anything already captured means the walk has run, or web asked.
    if CoverageMap::from_dossier(&dossier).covered_count() > 0 {
        return;
    }
    activate(repos, conversation_id, tenant_id, GuidedFlow::Pillars).await;
}

/// Write a fresh guided-flow state onto the conversation. Returns whether the
/// row took it.
async fn activate(
    repos: &RepositoryRegistry,
    conversation_id: &str,
    tenant_id: TenantId,
    flow: GuidedFlow,
) -> bool {
    let json = OnboardingState::start_now_column(flow);
    match repos
        .chat
        .set_conversation_onboarding_state(conversation_id, Some(&json), tenant_id)
        .await
    {
        Ok(true) => {
            info!(conversation_id, flow = ?flow, "guided flow started on a fresh conversation");
            true
        }
        Ok(false) => {
            warn!(conversation_id, flow = ?flow, "guided-flow activation matched no conversation row");
            false
        }
        Err(e) => {
            warn!(error = %e, flow = ?flow, "guided flow failed to start");
            false
        }
    }
}

/// Point the messaging session that currently holds `previous_conversation_id`
/// at `conversation_id`, when one exists.
///
/// The in-app surfaces have no session, so this finding nothing is the normal
/// answer there, not a failure. On a messaging channel it is what makes the
/// rotation stick: the session binding is what the next inbound turn reads.
///
/// # Errors
///
/// Returns the database error when the session exists but cannot be repointed
/// — the athlete would otherwise be told they are on a fresh thread while the
/// channel keeps writing to the old one.
pub async fn repoint_messaging_session(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    previous_conversation_id: &str,
    conversation_id: &str,
) -> AppResult<bool> {
    let Some(session) = repos
        .messaging
        .get_session_by_pierre_conversation_id(tenant_id, previous_conversation_id)
        .await?
    else {
        return Ok(false);
    };
    let Some(session_id) = session["id"].as_str() else {
        warn!(
            previous_conversation_id,
            "messaging session row carries no id; leaving it pointed at the old conversation"
        );
        return Ok(false);
    };
    repos
        .messaging
        .set_session_conversation(session_id, conversation_id)
        .await?;
    Ok(true)
}

/// The name a conversation carries while nobody has named it: no title
/// typed, no room and no agent to be named after.
///
/// It is the catalogue's "New chat", in `locale`, and only until the athlete
/// speaks: their first words in the thread become its title
/// (`pierre_chat_pipeline::thread_title::name_after_first_words`), so two such
/// threads read apart in a list by what they are about rather than by the
/// minute they were opened. The one untitled name for every surface: the
/// messaging forge, `/reset` and the REST create route all write it, and no
/// client invents its own.
#[must_use]
pub fn untitled_title(strings: &MessagingStringsRegistry, locale: &str) -> String {
    strings.render(KEY_NEW_CONVERSATION_TITLE, locale, &[])
}

/// Whether `title` is still the untitled name ([`untitled_title`]), in any of
/// the catalogue's languages.
///
/// Read against every language, not the athlete's current one: a thread
/// opened before the athlete changed their language is still unnamed. A title
/// anyone set, the athlete's own rename included, is not the untitled name
/// unless it spells it exactly. The rule restamping an agent's title
/// (`restamp_agent_title`) reads a stored title the same way: a title still
/// reading as the rule's own output is the rule's to change. The comparison
/// is with the catalogue's current wording, so a thread opened under an
/// earlier wording of the untitled name keeps it until the athlete renames it.
#[must_use]
pub fn is_untitled(strings: &MessagingStringsRegistry, title: &str) -> bool {
    SUPPORTED_LOCALES
        .iter()
        .filter_map(|locale| strings.get_exact(KEY_NEW_CONVERSATION_TITLE, locale))
        .any(|name| name == title)
}

/// The [`untitled_title`] a thread forged for `user_id` now falls back to, in
/// their stored language.
///
/// A user whose row cannot be read, or whose id does not parse, reads the
/// default language: the title is a fallback, and a thread is still forged
/// with it.
pub async fn fresh_title_fallback(
    repos: &RepositoryRegistry,
    strings: &MessagingStringsRegistry,
    user_id: &str,
) -> String {
    let user = match Uuid::parse_str(user_id) {
        Ok(id) => repos.users.get_global(id).await.ok().flatten(),
        Err(_) => None,
    };
    untitled_title(strings, &user_locale(user.as_ref()))
}

#[cfg(test)]
mod tests {

    use pierre_test_support::log_capture::{capture_target, drain};

    use super::*;

    #[test]
    fn the_untitled_name_is_read_back_in_every_language() {
        let strings = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            let name = untitled_title(&strings, locale);
            assert!(
                !name.trim().is_empty(),
                "bug: {locale} has no name for an untitled thread"
            );
            assert!(
                is_untitled(&strings, &name),
                "bug: {locale}'s untitled name {name:?} does not read back as untitled"
            );
        }
        assert_ne!(
            untitled_title(&strings, "fr"),
            untitled_title(&strings, "en"),
            "bug: French fell back to another language's untitled name"
        );
    }

    #[test]
    fn a_title_anyone_set_is_not_the_untitled_name() {
        let strings = MessagingStringsRegistry::new();
        for title in [
            "Agent Marathon",
            "Bloc hivernal",
            "Chat Oct 1 05:28",
            "",
            "How should I taper for UTMB?",
        ] {
            assert!(
                !is_untitled(&strings, title),
                "bug: {title:?} read as untitled and would be renamed"
            );
        }
    }

    /// A conversation-cap refusal is logged with who, the cap and the count
    /// that met it (carnet#1630).
    #[test]
    fn a_conversation_cap_refusal_is_logged_with_the_athlete_and_the_count() {
        let (events, _guard) = capture_target(usage_log::TARGET);
        let error = conversation_cap_error("athlete-1", TenantId::generate(), 50, 50);
        assert_eq!(error.code, ErrorCode::QuotaExceeded);
        let lines = drain(&events);
        assert_eq!(lines.len(), 1, "one line per refusal: {lines:?}");
        let line = &lines[0];
        assert_eq!(line.get("user_id").map(String::as_str), Some("athlete-1"));
        assert_eq!(
            line.get("limit_type").map(String::as_str),
            Some(CONVERSATION_CAP_LIMIT_TYPE)
        );
        assert_eq!(line.get("current").map(String::as_str), Some("50"));
        assert_eq!(line.get("limit").map(String::as_str), Some("50"));
    }
}
