// ABOUTME: Handlers for the /agent command tree — list installed agents, add one to a conversation, remove it, assign to a group
// ABOUTME: One binding implementation behind /agent add and the confirm step of /agent create
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::{CommandAction, CommandResponse};
use pierre_core::errors::AppError;
use pierre_core::markdown::strip_emphasis;
use pierre_core::models::agents::{Agent, AgentHandle, ListAgentsFilter};
use pierre_core::models::groups::GroupInviteKind;
use pierre_core::models::{GroupRole, MessageRecord, TenantId};
use pierre_core::uuid_utils::parse_uuid;

use pierre_contremaitre::messaging_strings::{
    KEY_AGENT_ADD_UNKNOWN, KEY_AGENT_ADD_USAGE, KEY_AGENT_ASSIGN_FORBIDDEN,
    KEY_AGENT_ASSIGN_NOT_A_MEMBER, KEY_AGENT_GROUP_UPDATED, KEY_AGENT_LIST_CARD_TITLE,
    KEY_AGENT_LIST_EMPTY, KEY_AGENT_LIST_FOOTER, KEY_AGENT_LIST_ITEM,
    KEY_AGENT_LIST_ITEM_NO_HANDLE, KEY_AGENT_LIST_MORE_LABEL, KEY_AGENT_NO_DESCRIPTION,
    KEY_AGENT_REMOVED, KEY_AGENT_REMOVE_GROUP_THREAD, KEY_AGENT_REMOVE_NOTHING,
    KEY_AGENT_USER_UPDATED,
};
use pierre_groups::group_agent::require_athlete_facing;
use pierre_providers::ai_scope;
use pierre_services::agent_selection::{
    bind_own_conversation, record_agent_switch, AgentSelectionSource,
};
use pierre_services::agents::{retain_visible_agents, user_sees_coach_tools};
use pierre_services::first_run;
use pierre_services::lead_offer::settle_after_hand_pick;
use tracing::warn;

use crate::group::{named_group, resolve_target_group};
use crate::group_invite::{issue_group_invite, GroupInviteHandler};
use crate::{CallerGroupStanding, CommandHandler, PlatformCommandContext};

/// Maximum number of agents offered as buttons on the list card.
const MAX_AGENT_BUTTONS: usize = 8;

/// What the list card's last button sends: the catalogue, for an agent the
/// caller does not have yet.
const BROWSE_CATALOGUE: &str = "/discover";

/// How many of the thread's newest rows are searched for the welcome `/agent`
/// answers.
const WELCOME_SCAN_ROWS: i64 = 50;

/// Handler for `/agent` (also `/agent list`, and the legacy `/agent` spellings) — the caller's own
/// agent list as an interactive card.
///
/// The list is what `find_installed_by_handle` resolves against: the agents
/// the caller created and the ones they installed from Discover. System
/// agents they never installed are deliberately absent — `/discover` is the
/// catalogue, this is the shelf — so every entry here can be added to a
/// conversation, and each carries the `@handle` that does it.
#[derive(Debug)]
pub struct AgentListHandler;

#[async_trait]
impl CommandHandler for AgentListHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        if let Err(e) = meet_team_when_answering_a_welcome(ctx).await {
            warn!(error = %e, "personal thread unreadable; /agent marks no first-run progress");
        }
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();
        let mut agents = ctx
            .ctx
            .repos()
            .agents
            .list(ctx.user_id, ctx.tenant_id, &installed_filter())
            .await?;
        let users = ctx.ctx.repos().users.as_ref();
        retain_visible_agents(users, ctx.user_id, &mut agents, |item| &item.agent).await;

        // Overlay per-locale translations on title/description. Canonical
        // English stays on the agents row; missing translations fall back to
        // English automatically. Fast-path for locale == "en" avoids a
        // round-trip.
        ctx.ctx
            .repos()
            .agents
            .apply_translations(&mut agents, locale)
            .await?;

        // A messaging channel refuses a whole card over one blank label, so a
        // catalogue with no words for the button leaves it out.
        let more_label = reg.render(KEY_AGENT_LIST_MORE_LABEL, locale, &[]);
        let browse = (!more_label.trim().is_empty()).then(|| CommandAction {
            label: more_label,
            action_type: "postback".to_owned(),
            value: BROWSE_CATALOGUE.to_owned(),
        });

        if agents.is_empty() {
            // An athlete answered by the default agent has joined none, and
            // still needs a tap that leads to another one.
            let empty = reg.render(KEY_AGENT_LIST_EMPTY, locale, &[]);
            return Ok(match browse {
                Some(browse) => CommandResponse::card(
                    reg.render(KEY_AGENT_LIST_CARD_TITLE, locale, &[]),
                    empty,
                    vec![browse],
                ),
                None => CommandResponse::text(empty),
            });
        }

        let no_description = reg.render(KEY_AGENT_NO_DESCRIPTION, locale, &[]);
        let mut body = String::with_capacity(512);
        for item in &agents {
            let raw_desc = item
                .agent
                .description
                .as_deref()
                .unwrap_or(no_description.as_str());
            // Agent markdown files use CommonMark emphasis (*x*, **x**, _x_,
            // __x__). Only Slack's renderer interprets asterisks natively;
            // Telegram/Discord/WhatsApp/Messenger render them literally. Strip
            // here so every channel gets uniform plain text.
            let desc = strip_emphasis(raw_desc);
            let line = item.agent.handle.as_deref().map_or_else(
                || {
                    reg.render(
                        KEY_AGENT_LIST_ITEM_NO_HANDLE,
                        locale,
                        &[&item.agent.title, &desc],
                    )
                },
                |handle| {
                    reg.render(
                        KEY_AGENT_LIST_ITEM,
                        locale,
                        &[&item.agent.title, handle, &desc],
                    )
                },
            );
            body.push_str(&line);
        }
        body.push('\n');
        body.push_str(&reg.render(KEY_AGENT_LIST_FOOTER, locale, &[]));

        let mut actions: Vec<CommandAction> = agents
            .iter()
            .take(MAX_AGENT_BUTTONS)
            .map(|item| CommandAction {
                label: item.agent.title.clone(),
                action_type: "postback".to_owned(),
                value: add_postback(&item.agent),
            })
            .collect();
        actions.extend(browse);

        Ok(CommandResponse::card(
            reg.render(KEY_AGENT_LIST_CARD_TITLE, locale, &[]),
            body,
            actions,
        ))
    }
}

/// The `/agent add` text that names `agent`: its handle when it owns one,
/// its id otherwise — an agent created through the editor owns none until
/// the Store approves it.
///
/// Bounded by construction: `/agent add @` plus a handle of at most
/// [`AgentHandle::MAX_LEN`] characters is 52 bytes, and the id form is 47 —
/// both under the 64-byte ceiling Telegram puts on a button's callback data.
fn add_postback(agent: &Agent) -> String {
    agent.handle.as_deref().map_or_else(
        || format!("/agent add {}", agent.id),
        |handle| format!("/agent add @{handle}"),
    )
}

/// Mark Meet your team when `/agent` answers a welcome in the caller's
/// personal thread, as a tap on one of that welcome's starters does: the
/// welcome's own Change agent sends it. The agent picked next then opens with
/// its greeting alone instead of a second first-run welcome (carnet#2200). A
/// thread no agent has opened yet marks nothing, so its first welcome still
/// introduces the team.
///
/// # Errors
///
/// Returns the repository error when the thread cannot be read.
async fn meet_team_when_answering_a_welcome(ctx: &PlatformCommandContext) -> Result<(), AppError> {
    let Some(conversation_id) = ctx.conversation_id.as_deref() else {
        return Ok(());
    };
    let repos = ctx.ctx.repos();
    let user = ctx.user_id.to_string();
    let tenant = ctx.conversation_tenant_id;
    let personal = repos
        .chat
        .get_conversation(conversation_id, &user, tenant)
        .await?
        .is_some_and(|thread| thread.personal && thread.group_id.is_none());
    if !personal {
        return Ok(());
    }
    let welcomed = repos
        .chat
        .get_recent_messages(
            conversation_id,
            &user,
            tenant,
            WELCOME_SCAN_ROWS,
            ai_scope::readable_policy(),
        )
        .await?
        .iter()
        .any(MessageRecord::is_agent_welcome);
    if welcomed {
        // Progress is reported under the surface's telemetry name, which for
        // the app's own clients is not the channel's wire word.
        let surface = match ctx.channel_type.as_str() {
            "web" => "web_chat",
            "mobile" => "mobile_chat",
            channel => channel,
        };
        first_run::after_personal_tap(repos, ctx.user_id, ctx.tenant_id, surface).await;
    }
    Ok(())
}

/// Handler for `/agent add @handle` — bring an installed agent into this
/// conversation.
///
/// The argument is the catalogue handle shown by `/agent`, or an agent id (the
/// form the list card sends for an agent that owns no handle). Either way the
/// agent has to be on the caller's list: a catalogue agent they never
/// installed is refused by name, and no `/discover install` happens on their
/// behalf. Everything after the lookup is [`bind_agent`].
///
/// Listed for every caller: in a personal conversation it always works, and
/// the group-thread refusal is decided by a role no group standing can see
/// without also knowing whether the conversation is personal.
#[derive(Debug)]
pub struct AgentAddHandler;

#[async_trait]
impl CommandHandler for AgentAddHandler {
    /// Binds the agent to this thread, so it answers the next message here.
    fn resumes_thread(&self, _args: &[String]) -> bool {
        true
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        let typed = ctx.args.first().map_or("", String::as_str).trim();
        if typed.is_empty() {
            return Ok(CommandResponse::text(reg.render(
                KEY_AGENT_ADD_USAGE,
                locale,
                &[],
            )));
        }

        let Some(agent) = resolve_listed_agent(ctx, typed).await? else {
            let shown = if typed.starts_with('@') {
                typed.to_owned()
            } else {
                format!("@{typed}")
            };
            return Ok(CommandResponse::text(reg.render(
                KEY_AGENT_ADD_UNKNOWN,
                locale,
                &[&shown],
            )));
        };

        let binding = bind_agent(ctx, &agent).await?;
        let text = match &binding {
            AgentBinding::Personal => reg.render(KEY_AGENT_USER_UPDATED, locale, &[&agent.title]),
            AgentBinding::Group(group_name) => {
                reg.render(KEY_AGENT_GROUP_UPDATED, locale, &[&agent.title, group_name])
            }
            AgentBinding::Refused => reg.render(KEY_AGENT_ASSIGN_FORBIDDEN, locale, &[]),
        };
        Ok(CommandResponse::text(text))
    }
}

/// The caller's own agent list — their team: the agents they created or
/// edited, and every agent they are a member of (installed from Discover,
/// assigned, activated or favourited) — the set `/agent` shows and
/// `/agent add` resolves against. A system agent they only used, or never
/// touched, is not on it.
fn installed_filter() -> ListAgentsFilter {
    ListAgentsFilter {
        include_system: false,
        ..ListAgentsFilter::with_defaults()
    }
}

/// Resolve the argument of `/agent add` to an agent on the caller's list.
///
/// A catalogue handle resolves through `find_installed_by_handle`. An agent id
/// — the form the list card sends for an agent that owns no handle — resolves
/// within that same list, so neither form reaches an agent the caller never
/// installed. A token the handle grammar refuses (`@Agent Tempo`) is the same
/// case as a well-formed handle nobody owns: neither names a listed agent.
async fn resolve_listed_agent(
    ctx: &PlatformCommandContext,
    typed: &str,
) -> Result<Option<Agent>, AppError> {
    let agents = &ctx.ctx.repos().agents;
    let found = if let Ok(id) = parse_uuid(typed) {
        agents
            .list(ctx.user_id, ctx.tenant_id, &installed_filter())
            .await?
            .into_iter()
            .map(|item| item.agent)
            .find(|agent| agent.id == id)
    } else {
        match AgentHandle::parse(typed) {
            Ok(handle) => {
                agents
                    .find_installed_by_handle(&handle, ctx.user_id, ctx.tenant_id)
                    .await?
            }
            Err(_) => None,
        }
    };
    // `/agent` never lists a coach-facing agent to an athlete, so it is not
    // on their list to add either.
    match found {
        Some(agent)
            if agent.is_coach_facing()
                && !user_sees_coach_tools(ctx.ctx.repos().users.as_ref(), ctx.user_id).await =>
        {
            Ok(None)
        }
        found => Ok(found),
    }
}

/// Where an agent ended up after [`bind_agent`].
pub(crate) enum AgentBinding {
    /// A personal conversation: the selection pointer moved and the
    /// conversation rebound.
    Personal,
    /// A group conversation: the named group's agent changed and the
    /// conversation follows it.
    Group(String),
    /// A group conversation whose settings the caller may not change.
    Refused,
}

/// Make `agent` answer in the conversation the command was typed in.
///
/// The one implementation behind `/agent add` and the confirm step of
/// `/agent create`: the two differ only in where the agent comes from.
///
/// In a personal conversation the selection is per-membership: the selection
/// pointer moves and the conversation the command was typed in rebinds (see
/// [`bind_conversation_agent`]), so the agent answers from the next message
/// on. In a group conversation the agent becomes the group's — a settings
/// change, so only an owner or admin of that group may make it — and the
/// conversation is left bound to none, so it follows the group's agent from
/// then on.
pub(crate) async fn bind_agent(
    ctx: &PlatformCommandContext,
    agent: &Agent,
) -> Result<AgentBinding, AppError> {
    let agent_id = agent.id.to_string();
    let agent_id = agent_id.as_str();

    if ctx.is_direct_message {
        let tenants = &ctx.ctx.repos().tenants;
        let from = tenants
            .get_selected_agent(ctx.tenant_id, ctx.user_id)
            .await?;
        tenants
            .set_selected_agent(ctx.tenant_id, ctx.user_id, Some(agent_id))
            .await?;
        bind_conversation_agent(ctx, Some(agent_id)).await?;
        record_slash_selection(ctx, agent_id, from.as_deref()).await;
        settle_after_hand_pick(ctx.ctx.repos(), ctx.tenant_id, ctx.user_id).await;
        return Ok(AgentBinding::Personal);
    }

    let reg = ctx.ctx.messaging_strings_registry();
    let group = resolve_target_group(ctx).await?;
    let member = ctx
        .ctx
        .repos()
        .groups
        .get_member(&group.id.to_string(), ctx.user_id)
        .await?
        .ok_or_else(|| {
            AppError::not_found(reg.render(KEY_AGENT_ASSIGN_NOT_A_MEMBER, ctx.locale.as_str(), &[]))
        })?;
    if !AgentAssignHandler::permits(member.role) {
        return Ok(AgentBinding::Refused);
    }

    require_athlete_facing(agent)?;
    update_group_agent(ctx, &group.id.to_string(), group.tenant_id, agent_id).await?;
    bind_conversation_agent(ctx, None).await?;
    Ok(AgentBinding::Group(group.name))
}

/// Point the conversation the command was typed in at `agent_id`, or at none:
/// a room's, which then runs its group's agent ([`bind_own_conversation`]).
/// A dispatch site with no conversation (a Slack button in a chat with no
/// session yet, the catalogue read) has nothing to bind.
async fn bind_conversation_agent(
    ctx: &PlatformCommandContext,
    agent_id: Option<&str>,
) -> Result<(), AppError> {
    let Some(conversation_id) = ctx.conversation_id.as_deref() else {
        return Ok(());
    };
    bind_own_conversation(
        ctx.ctx.repos().chat.as_ref(),
        conversation_id,
        ctx.conversation_tenant_id,
        ctx.user_id,
        agent_id,
    )
    .await
}

/// Handler for `/agent remove` — detach this conversation's agent.
///
/// Personal conversations only: in a group conversation the agent is the
/// group's, and `/group agent` is the command that changes it. Clears both
/// the conversation row and the selection pointer — a messaging thread
/// re-applies the pointer on every inbound turn, so clearing the row alone
/// would bring the agent back with the athlete's next message.
#[derive(Debug)]
pub struct AgentRemoveHandler;

#[async_trait]
impl CommandHandler for AgentRemoveHandler {
    /// Detaches this thread's agent; the next message here is answered without it.
    fn resumes_thread(&self, _args: &[String]) -> bool {
        true
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        if !ctx.is_direct_message {
            return Ok(CommandResponse::text(reg.render(
                KEY_AGENT_REMOVE_GROUP_THREAD,
                locale,
                &[],
            )));
        }
        let nothing = || CommandResponse::text(reg.render(KEY_AGENT_REMOVE_NOTHING, locale, &[]));
        let Some(conversation_id) = ctx.conversation_id.as_deref() else {
            return Ok(nothing());
        };
        let chat = &ctx.ctx.repos().chat;
        let Some(conversation) = chat
            .get_conversation(
                conversation_id,
                &ctx.user_id.to_string(),
                ctx.conversation_tenant_id,
            )
            .await?
        else {
            return Ok(nothing());
        };
        let Some(agent_id) = conversation.agent_id else {
            return Ok(nothing());
        };

        // The title is only decoration on the confirmation; an agent deleted
        // from under the conversation still gets detached.
        let title = ctx
            .ctx
            .repos()
            .agents
            .get_by_id(&agent_id, ctx.user_id, ctx.tenant_id)
            .await?
            .map_or_else(|| "Agent".to_owned(), |agent| agent.title);

        chat.set_conversation_agent_id(conversation_id, None, ctx.conversation_tenant_id)
            .await?;
        ctx.ctx
            .repos()
            .tenants
            .set_selected_agent(ctx.tenant_id, ctx.user_id, None)
            .await?;

        Ok(CommandResponse::text(reg.render(
            KEY_AGENT_REMOVED,
            locale,
            &[&title],
        )))
    }
}

/// Handler for `/agent invite` — the `/agent`-domain spelling of
/// `/group invite coach`.
///
/// Both run [`issue_group_invite`], so whoever redeems the code is attached
/// as the group's human coach either way. Bringing a Dravr agent into a
/// conversation is `/agent add`, not this.
#[derive(Debug)]
pub struct CoachInviteHandler;

#[async_trait]
impl CommandHandler for CoachInviteHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        issue_group_invite(ctx, GroupInviteKind::Coach, None).await
    }

    /// The same coach invite `/group invite coach` issues.
    fn outlives_support_session(&self, _: &[String]) -> bool {
        true
    }

    /// Acts on the conversation's group, so the caller's role *there* decides
    /// — the same gate [`issue_group_invite`] enforces.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.ambient.is_some_and(GroupInviteHandler::permits)
    }
}

/// Handler for `/agent assign <agent_id> <group_id>` — bind an agent to a specific group
#[derive(Debug)]
pub struct AgentAssignHandler;

impl AgentAssignHandler {
    /// The single authority on who may change a group's agent, shared by
    /// `execute`, `is_available` and the group branch of [`bind_agent`].
    fn permits(role: GroupRole) -> bool {
        role.can_modify_settings()
    }
}

#[async_trait]
impl CommandHandler for AgentAssignHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let agent_id = ctx
            .args
            .first()
            .ok_or_else(|| AppError::invalid_input("Usage: /agent assign <agent_id> <group_id>"))?;
        let group_id = ctx
            .args
            .get(1)
            .ok_or_else(|| AppError::invalid_input("Usage: /agent assign <agent_id> <group_id>"))?;

        // Validate both IDs are valid UUIDs
        let _ = parse_uuid(agent_id)?;
        let group_uuid = parse_uuid(group_id)?;

        // Verify agent exists and is accessible in this tenant
        let agent = ctx
            .ctx
            .repos()
            .agents
            .get_by_id(agent_id, ctx.user_id, ctx.tenant_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("Coach {agent_id}")))?;

        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        // An unknown id and a group the caller is not in read the same.
        let not_a_member =
            || AppError::not_found(reg.render(KEY_AGENT_ASSIGN_NOT_A_MEMBER, locale, &[]));
        let group = named_group(ctx, group_uuid)
            .await?
            .ok_or_else(not_a_member)?;

        // Verify user is admin/owner of this group
        let member = ctx
            .ctx
            .repos()
            .groups
            .get_member(group_id, ctx.user_id)
            .await?
            .ok_or_else(not_a_member)?;

        if !Self::permits(member.role) {
            return Ok(CommandResponse::text(reg.render(
                KEY_AGENT_ASSIGN_FORBIDDEN,
                locale,
                &[],
            )));
        }

        require_athlete_facing(&agent)?;
        // Written under the group's own tenant, as `PUT /api/groups/{id}`
        // writes it: an admin's authority is their role in the group,
        // whichever tenant they joined from (carnet#1205).
        update_group_agent(ctx, group_id, group.tenant_id, agent_id).await?;

        Ok(CommandResponse::text(reg.render(
            KEY_AGENT_GROUP_UPDATED,
            locale,
            &[&agent.title, &group.name],
        )))
    }

    /// Checks the group named in the arguments, not the conversation's — so
    /// holding the role in *any* group means some invocation succeeds, and
    /// filtering on the conversation's role would hide a command that works.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.highest.is_some_and(Self::permits)
    }
}

/// Record the agent selection an `/agent` command just made, emitting the
/// catalogued `agent.selected` event through the shared recorder.
///
/// `/agent add` is the chat equivalent of picking an agent on Discover, so it
/// is the same product event as `POST /api/agents/{id}/usage` — before this
/// call existed, the slash command was the one selection surface that emitted
/// nothing, and it is the surface most Dravr users actually have.
///
/// Best-effort by design: the selection itself is already persisted by the
/// caller, so a failed usage bump must not turn a working command into an
/// error reply. The agent's visibility is verified by the caller's lookup, so
/// the recorder's "not visible" branch is unreachable here.
///
/// `from` is the agent the athlete had selected until now; `None` for a
/// group, whose agent is not one athlete's selection.
async fn record_slash_selection(ctx: &PlatformCommandContext, agent_id: &str, from: Option<&str>) {
    if let Err(e) = record_agent_switch(
        ctx.ctx.repos().agents.as_ref(),
        agent_id,
        ctx.user_id,
        ctx.tenant_id,
        AgentSelectionSource::SlashCommand,
        from,
    )
    .await
    {
        warn!(agent_id, error = %e, "failed to record coach usage from slash command");
    }
}

/// Point a group at `agent_id` and record the selection.
///
/// `group_tenant_id` is the tenant that owns the group's row, which the
/// update filters on. A write that matched no row is answered not-found
/// rather than reported as done.
async fn update_group_agent(
    ctx: &PlatformCommandContext,
    group_id: &str,
    group_tenant_id: TenantId,
    agent_id: &str,
) -> Result<(), AppError> {
    use pierre_core::models::groups::UpdateGroupRequest;

    let update = UpdateGroupRequest {
        name: None,
        description: None,
        agent_id: Some(agent_id.to_owned()),
        peer_data_sharing: None,
        respond_mode: None,
        digest_mode: None,
        is_active: None,
    };

    ctx.ctx
        .repos()
        .groups
        .update_group(group_id, group_tenant_id, &update, Some(ctx.user_id))
        .await?
        .ok_or_else(|| AppError::not_found(format!("Group {group_id}")))?;

    // Shared by `/agent add` (group conversation) and `/agent assign`, so
    // both surfaces record the selection exactly once.
    record_slash_selection(ctx, agent_id, None).await;

    Ok(())
}
