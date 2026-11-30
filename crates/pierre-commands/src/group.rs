// ABOUTME: Handlers for /group slash commands in messaging
// ABOUTME: List groups, show stats, list members, leave group; resolve the group a command acts on
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use pierre_core::errors::AppError;
use tracing::{info, warn};

use pierre_contremaitre::messaging_strings::{
    KEY_GROUP_COACH_DETACHED, KEY_GROUP_DIGEST_FORBIDDEN, KEY_GROUP_DIGEST_STATUS_CHAT,
    KEY_GROUP_DIGEST_STATUS_MANAGERS, KEY_GROUP_DIGEST_STATUS_OFF, KEY_GROUP_DIGEST_TIER_OFF,
    KEY_GROUP_DIGEST_USAGE, KEY_GROUP_INVITE_FORBIDDEN, KEY_GROUP_LEAVE_PROMPT,
    KEY_GROUP_LIST_EMPTY, KEY_GROUP_LIST_HEADER, KEY_GROUP_LIST_ITEM, KEY_GROUP_MEMBERS_HEADER,
    KEY_GROUP_MEMBERS_ITEM, KEY_GROUP_MEMBERS_UNKNOWN, KEY_GROUP_NOT_A_MEMBER,
    KEY_GROUP_PEER_SHARING_OFF, KEY_GROUP_PEER_SHARING_ON, KEY_GROUP_RESPOND_ALL,
    KEY_GROUP_RESPOND_MENTIONS, KEY_GROUP_RESPOND_STATUS_MENTIONS, KEY_GROUP_RESPOND_USAGE,
    KEY_GROUP_ROLE_ADMIN, KEY_GROUP_ROLE_AGENT, KEY_GROUP_ROLE_COACH, KEY_GROUP_ROLE_MEMBER,
    KEY_GROUP_ROLE_OWNER, KEY_GROUP_STATUS_SUMMARY,
};
use pierre_core::models::agents::ListAgentsFilter;
use pierre_core::models::groups::{
    CoachingGroup, GroupDigestMode, GroupRespondMode, GroupRole, UpdateGroupRequest,
};
use pierre_core::models::TenantId;
use pierre_core::untrusted::{display_line, ROSTER_NAME_MAX_CHARS};
use pierre_groups::group_agent::require_athlete_facing;
use pierre_groups::strategies::tier::tier_enables_digest;
use pierre_providers::ai_scope;
use pierre_services::group_staff::resolve_group_staff;
use uuid::Uuid;

use crate::{CommandHandler, PlatformCommandContext};

/// The coaching group a `/group` subcommand — or `/agent add` in a group
/// conversation — acts on, together with the tenant whose rows describe it.
pub(crate) struct TargetGroup {
    /// `coaching_groups.id`.
    pub(crate) id: Uuid,
    /// Display name, echoed back in confirmations.
    pub(crate) name: String,
    /// Tenant that owns the `coaching_groups` row, read from the row however
    /// the group was resolved. A group's members and admins may have joined
    /// from other tenants: their authority is their role in the group, and
    /// every write lands under the group's own tenant (carnet#1205).
    pub(crate) tenant_id: TenantId,
    /// How the group was resolved, for the admin log line:
    /// `"conversation_group_id"`, `"list_groups_for_user_first"`,
    /// `"list_groups_for_user_all"` for a `/group consent` from a direct
    /// message, or `"named_group_id"` for a group a command named by id.
    pub(crate) source: &'static str,
}

/// The groups a `/group consent` decision applies to.
pub(crate) enum ConsentTargets {
    /// The chat names its group: the decision applies there.
    Bound(TargetGroup),
    /// A direct message names none: every group the caller belongs to, for
    /// the handler to withdraw from all of them or ask which one to grant.
    Direct(Vec<TargetGroup>),
}

/// Resolve the group bound to this turn's conversation.
///
/// `Ok(None)` means the conversation exists and simply carries no group — a
/// personal chat. A conversation id that is invisible under
/// [`PlatformCommandContext::conversation_tenant_id`], or a binding pointing at
/// a group that tenant cannot see, is an error: the caller must refuse rather
/// than pick some other group.
///
/// The group's tenant is the row's own, not the conversation's: a member's
/// in-app room is filed under the member's tenant, which need not own the
/// group.
async fn conversation_bound_group(
    ctx: &PlatformCommandContext,
    conversation_id: &str,
) -> Result<Option<TargetGroup>, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();

    let conversation = ctx
        .ctx
        .repos()
        .chat
        .get_conversation(
            conversation_id,
            &ctx.user_id.to_string(),
            ctx.conversation_tenant_id,
        )
        .await?
        .ok_or_else(|| AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[])))?;

    let Some(group_id) = conversation.group_id else {
        return Ok(None);
    };

    let group = ctx
        .ctx
        .repos()
        .groups
        .get_group(&group_id, ctx.conversation_tenant_id)
        .await?
        .ok_or_else(|| AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[])))?;

    Ok(Some(target_of(group, "conversation_group_id")?))
}

/// The [`TargetGroup`] for a `coaching_groups` row, under the row's own
/// tenant.
fn target_of(group: CoachingGroup, source: &'static str) -> Result<TargetGroup, AppError> {
    let tenant_id = group.owning_tenant()?;
    Ok(TargetGroup {
        id: group.id,
        name: group.name,
        tenant_id,
        source,
    })
}

/// The [`TargetGroup`] for each group `list_groups_for_user` named, read
/// from its row so it reports the row's own tenant: the summaries carry
/// none. A group whose row is gone by the second read is skipped.
async fn targets_of_listed(
    ctx: &PlatformCommandContext,
    group_ids: impl IntoIterator<Item = Uuid>,
    source: &'static str,
) -> Result<Vec<TargetGroup>, AppError> {
    let mut targets = Vec::new();
    for group_id in group_ids {
        if let Some(group) = ctx
            .ctx
            .repos()
            .groups
            .get_group(&group_id.to_string(), ctx.tenant_id)
            .await?
        {
            targets.push(target_of(group, source)?);
        }
    }
    Ok(targets)
}

/// Resolve the coaching group a `/group` subcommand acts on.
///
/// The conversation carrying the turn is the authority. Its `group_id` and the
/// group it names are read under [`PlatformCommandContext::conversation_tenant_id`]
/// — a shared room's conversation and coaching group belong to the channel/bot
/// tenant, which is not the caller's tenant whenever a member joined from
/// elsewhere.
///
/// `list_groups_for_user` is the fallback only for the messaging surfaces
/// ([`PlatformCommandContext::ambient_group_fallback`]) — a personal chat with
/// the bot, or a Slack `block_actions` button that carries no conversation id
/// at all. It spans tenants, applies no tenant filter and orders by
/// `updated_at DESC`, so using it after a failed conversation lookup would
/// silently point the command at whichever other group the caller touched last.
/// A visible refusal is the safer failure, so a shared room that cannot name
/// its group refuses — and so does a solo in-app thread, where the fallback is
/// off and `/group invite` in a conversation bound to no group offers nothing
/// instead of the wrong group. `/group consent`, a privacy control, never takes
/// the fallback at all: it resolves through [`resolve_consent_targets`]. A
/// command that names its group by id takes neither: see [`named_group`].
pub(crate) async fn resolve_target_group(
    ctx: &PlatformCommandContext,
) -> Result<TargetGroup, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();

    find_target_group(ctx)
        .await?
        .ok_or_else(|| AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[])))
}

/// Find the group a command names by id, or `None` when no group has it.
///
/// `/group invite <group-id>` — the button `/group create` puts on its
/// answer, which must invite to the group just made wherever it is pressed
/// (carnet#1187) — and `/agent assign <agent-id> <group-id>` name their group
/// this way. The id alone finds the row: a coaching group spans tenants, so
/// the lookup admits no one — each command checks the caller's membership
/// next — and the tenant reported is the row's own. Each command answers
/// `None` with the refusal it gives a group the caller is not in, so the
/// reply never tells a stranger whether a group exists.
pub(crate) async fn named_group(
    ctx: &PlatformCommandContext,
    group_id: Uuid,
) -> Result<Option<TargetGroup>, AppError> {
    ctx.ctx
        .repos()
        .groups
        .get_group(&group_id.to_string(), ctx.tenant_id)
        .await?
        .map(|group| target_of(group, "named_group_id"))
        .transpose()
}

/// Resolve the groups a `/group consent` decision may apply to.
///
/// A conversation bound to a group names it, read exactly as
/// [`resolve_target_group`] reads it. A direct message names none — the
/// athlete's chat with the bot, or their personal thread in the app — and
/// answers with every group the caller belongs to rather than the one they
/// touched last: whether sharing stays on in the group the athlete meant must
/// never depend on which group was updated most recently. A shared room that
/// names no group refuses, as does a caller in no group.
///
/// # Errors
///
/// "Not a member" when no group resolves; the repository error when a lookup
/// fails.
pub(crate) async fn resolve_consent_targets(
    ctx: &PlatformCommandContext,
) -> Result<ConsentTargets, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();
    let not_a_member = || AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[]));

    if let Some(conversation_id) = ctx.conversation_id.as_deref() {
        if let Some(group) = conversation_bound_group(ctx, conversation_id).await? {
            return Ok(ConsentTargets::Bound(group));
        }
    }
    if !ctx.is_direct_message {
        return Err(not_a_member());
    }

    let listed = ctx
        .ctx
        .repos()
        .groups
        .list_groups_for_user(ctx.user_id)
        .await?;
    let groups = targets_of_listed(
        ctx,
        listed.into_iter().map(|group| group.id),
        "list_groups_for_user_all",
    )
    .await?;
    if groups.is_empty() {
        return Err(not_a_member());
    }
    Ok(ConsentTargets::Direct(groups))
}

/// The same resolution as [`resolve_target_group`], reporting "no group" as
/// `None` instead of an error.
///
/// Split out so `/help` can ask which group a command *would* act on without
/// treating the absence of one as a failure. Keeping one ladder matters: a
/// second copy would drift, and `/help` would then advertise a different group
/// than the handlers act on.
async fn find_target_group(ctx: &PlatformCommandContext) -> Result<Option<TargetGroup>, AppError> {
    if let Some(conversation_id) = ctx.conversation_id.as_deref() {
        if let Some(group) = conversation_bound_group(ctx, conversation_id).await? {
            return Ok(Some(group));
        }
        if !ctx.is_direct_message {
            return Ok(None);
        }
    }
    if !ctx.ambient_group_fallback {
        return Ok(None);
    }

    let groups = ctx
        .ctx
        .repos()
        .groups
        .list_groups_for_user(ctx.user_id)
        .await?;

    Ok(targets_of_listed(
        ctx,
        groups.first().map(|group| group.id),
        "list_groups_for_user_first",
    )
    .await?
    .pop())
}

/// Everything `/help` needs to ask a handler whether it would refuse the
/// caller, resolved once per turn.
///
/// Two facts, because the handlers genuinely ask two different questions
/// about the caller's groups:
///
/// - `/group invite`, `/group agent`, `/group respond`, `/group digest`,
///   `/group consent`, `/group members` resolve the conversation's group and
///   check the caller's standing *there*. `ambient` answers them, and
///   `ambient_coach` too for `/group digest` and `/group members`, which the
///   group's human coach may also run.
/// - `/group status`, `/group leave` read `list_groups_for_user().first()`
///   instead — any group the caller belongs to will do, and the
///   conversation's group is irrelevant. `/agent assign <agent-id>
///   <group-id>` checks the group the caller *typed*, which no
///   conversation-scoped fact can decide. `highest` answers all three,
///   because holding a role anywhere means some invocation succeeds. It
///   answers `/group consent` in a direct message too, where the command acts
///   on every group the caller belongs to ([`resolve_consent_targets`]).
#[derive(Debug)]
pub struct CallerGroupStanding {
    /// The caller's role in the group [`resolve_target_group`] names — `None`
    /// when no group resolves, or when the caller is not one of its members.
    pub ambient: Option<GroupRole>,
    /// Whether the caller is the human coach attached to that same group
    /// (`coaching_groups.coach_user_id`) — an attachment, not a membership,
    /// so `ambient` cannot say it. `false` when no group resolves.
    pub ambient_coach: bool,
    /// The strongest role the caller holds in any group — `None` when they
    /// belong to none, which also answers "does this caller have a group".
    pub highest: Option<GroupRole>,
    /// Whether the command palette / listing is being resolved for a direct
    /// (solo) conversation rather than a shared room. What a command ACTS ON
    /// is unchanged by this flag — it exists for listing coherence: a command
    /// whose room variant renders identically to its private one in a DM
    /// (`/plan share` beside `/plan`) is listed only where a room exists, and
    /// `/group consent`, which a DM aims at the caller's own groups, is listed
    /// there for a member of any group.
    pub is_direct_message: bool,
}

/// Rank the roles so "strongest held" is well defined. `Owner` outranks
/// `Admin` outranks `Member`; [`GroupRole`] itself is deliberately not `Ord`,
/// since ordering roles only means something for this one comparison.
const fn role_rank(role: GroupRole) -> u8 {
    match role {
        GroupRole::Owner => 2,
        GroupRole::Admin => 1,
        GroupRole::Member => 0,
    }
}

/// Resolve the caller's standing for `/help`, so it can ask each handler
/// whether that handler would refuse.
///
/// Walks the same ladder the handlers do and reads the same membership row
/// they check (`get_member`) and the group row `/group digest` reads its
/// coach from, then adds the group list the other half of them read instead.
/// Three queries beyond what a single group command costs, paid once for the
/// whole listing.
///
/// `pub` because the command-catalogue route filters its listing through the
/// same standing: a palette that offers `/group invite` to an athlete in no
/// group is lying, and re-deriving the ladder there would be a second source
/// of truth for group standing.
///
/// # Errors
///
/// Returns the underlying repository error when the caller's groups or their
/// membership row cannot be read.
pub async fn caller_group_standing(
    ctx: &PlatformCommandContext,
) -> Result<CallerGroupStanding, AppError> {
    let (ambient, ambient_coach) = match find_target_group(ctx).await? {
        Some(group) => {
            let group_id = group.id.to_string();
            let groups = &ctx.ctx.repos().groups;
            let role = groups
                .get_member(&group_id, ctx.user_id)
                .await?
                .map(|m| m.role);
            let coach = groups
                .get_group(&group_id, group.tenant_id)
                .await?
                .is_some_and(|g| g.coach_user_id == Some(ctx.user_id));
            (role, coach)
        }
        None => (None, false),
    };

    // `GroupSummary` already carries the caller's role, so the strongest role
    // costs no lookup beyond this one list.
    let highest = ctx
        .ctx
        .repos()
        .groups
        .list_groups_for_user(ctx.user_id)
        .await?
        .iter()
        .map(|g| g.my_role)
        .max_by_key(|role| role_rank(*role));

    Ok(CallerGroupStanding {
        ambient,
        ambient_coach,
        highest,
        is_direct_message: ctx.is_direct_message,
    })
}

/// Map a [`GroupRole`] to its localized messaging-string key so the role
/// label renders in the user's locale instead of leaking the raw English
/// enum value into an otherwise-translated reply.
const fn role_label_key(role: GroupRole) -> &'static str {
    match role {
        GroupRole::Owner => KEY_GROUP_ROLE_OWNER,
        GroupRole::Admin => KEY_GROUP_ROLE_ADMIN,
        GroupRole::Member => KEY_GROUP_ROLE_MEMBER,
    }
}

/// Handler for `/group` — list user's groups
#[derive(Debug)]
pub struct GroupListHandler;

#[async_trait]
impl CommandHandler for GroupListHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        let groups = ctx
            .ctx
            .repos()
            .groups
            .list_groups_for_user(ctx.user_id)
            .await?;

        if groups.is_empty() {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_LIST_EMPTY,
                locale,
                &[],
            )));
        }

        let mut text = String::with_capacity(256);
        let count = groups.len().to_string();
        text.push_str(&reg.render(KEY_GROUP_LIST_HEADER, locale, &[&count]));
        for g in &groups {
            let member_count = g.member_count.to_string();
            let role = reg.render(role_label_key(g.my_role), locale, &[]);
            text.push_str(&reg.render(
                KEY_GROUP_LIST_ITEM,
                locale,
                &[&g.name, &member_count, &role],
            ));
            text.push('\n');
        }

        Ok(CommandResponse::text(text))
    }
}

/// Handler for `/group status` — aggregate stats
#[derive(Debug)]
pub struct GroupStatusHandler;

#[async_trait]
impl CommandHandler for GroupStatusHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        let groups = ctx
            .ctx
            .repos()
            .groups
            .list_groups_for_user(ctx.user_id)
            .await?;

        let group = groups
            .first()
            .ok_or_else(|| AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[])))?;

        let member_count = ctx
            .ctx
            .repos()
            .groups
            .count_members(&group.id.to_string())
            .await
            .unwrap_or(0);

        let peer_sharing_key = if group.peer_data_sharing {
            KEY_GROUP_PEER_SHARING_ON
        } else {
            KEY_GROUP_PEER_SHARING_OFF
        };
        let peer_sharing = reg.render(peer_sharing_key, locale, &[]);
        let mc = member_count.to_string();
        let active = group.member_count.to_string();

        let mut text = reg.render(
            KEY_GROUP_STATUS_SUMMARY,
            locale,
            &[&group.name, &mc, &active, &peer_sharing],
        );

        // Respond mode and digest mode live on the full group row (the
        // summary omits them). The digest line always shows, with how to
        // change it; the respond line only when it narrows the default.
        if let Ok(Some(full)) = ctx
            .ctx
            .repos()
            .groups
            .get_group(&group.id.to_string(), ctx.tenant_id)
            .await
        {
            if full.respond_mode == GroupRespondMode::Mentions {
                text.push('\n');
                text.push_str(&reg.render(KEY_GROUP_RESPOND_STATUS_MENTIONS, locale, &[]));
            }
            text.push('\n');
            text.push_str(&digest_status_text(ctx, &full).await);
        }

        Ok(CommandResponse::text(text))
    }

    /// Reads `list_groups_for_user().first()`, so any group the caller belongs
    /// to will do — the conversation's group never enters into it.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.highest.is_some()
    }
}

/// Handler for `/group members` — who is who in the group.
///
/// Lists the group [`resolve_target_group`] names — the group every
/// group-acting subcommand acts on, the chat's own in a shared room — to its
/// live members and its human coach, the readers
/// `GET /api/groups/{id}/members` admits. After the header come the AI agent
/// that answers in the chat, the human coach when one is attached, then each
/// member with their role; a name that cannot be read renders as the
/// localized "unknown". The agent and the coach hold no membership row, so
/// the header counts the members alone. Typed by the group's coach through an
/// outside client, it neither lists nor counts a member who stopped sharing
/// with the coach.
#[derive(Debug)]
pub struct GroupMembersHandler;

#[async_trait]
impl CommandHandler for GroupMembersHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();
        let not_a_member = || AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[]));

        let target = resolve_target_group(ctx).await?;
        let group_id = target.id.to_string();
        let repos = ctx.ctx.repos();
        if !repos
            .groups
            .admits_member_or_coach(&group_id, ctx.user_id, target.tenant_id)
            .await?
        {
            return Err(not_a_member());
        }
        let group = repos
            .groups
            .get_group(&group_id, target.tenant_id)
            .await?
            .ok_or_else(not_a_member)?;
        let staff = resolve_group_staff(repos, &group, locale).await?;
        let mut members = repos.groups.list_members(&group_id).await?;
        // A command turn runs under the transport its surface declared: an
        // outside client acting for the group's coach (an API key on the
        // chat routes) is never told of a member who stopped sharing with
        // the coach (EFVP 2026-11-17, decision 9.4c), as the room's own
        // roster never tells one. A handler holds no credential, so the
        // declared transport alone decides.
        if ai_scope::served_outside(false) {
            let unnamed = group.unnamed_to_outside_client_of(ctx.user_id, &members);
            members.retain(|member| !unnamed.contains(&member.user_id));
        }

        let unknown = reg.render(KEY_GROUP_MEMBERS_UNKNOWN, locale, &[]);
        // Every name here was typed by someone other than the reader, so each
        // is flattened to one defanged line: a newline in a display name would
        // otherwise forge a roster line of its own, a `[coach]` one included.
        let line = |name: &str, role_key: &str| {
            let role = reg.render(role_key, locale, &[]);
            let name = display_line(name, ROSTER_NAME_MAX_CHARS);
            let mut item = reg.render(KEY_GROUP_MEMBERS_ITEM, locale, &[&name, &role]);
            item.push('\n');
            item
        };

        let mut text = String::with_capacity(256);
        let count = members.len().to_string();
        let group_name = display_line(&group.name, ROSTER_NAME_MAX_CHARS);
        text.push_str(&reg.render(KEY_GROUP_MEMBERS_HEADER, locale, &[&group_name, &count]));
        text.push_str(&line(
            staff.agent_title.as_deref().unwrap_or(&unknown),
            KEY_GROUP_ROLE_AGENT,
        ));
        if group.coach_user_id.is_some() {
            text.push_str(&line(
                staff.coach_display_name.as_deref().unwrap_or(&unknown),
                KEY_GROUP_ROLE_COACH,
            ));
        }
        for m in &members {
            let name = m.display_name.as_deref().unwrap_or(&unknown);
            text.push_str(&line(name, role_label_key(m.role)));
        }

        Ok(CommandResponse::text(text))
    }

    /// Acts on the conversation's group, which admits its live members and
    /// its human coach.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.ambient.is_some() || standing.ambient_coach
    }
}

/// Handler for `/group agent <name>` and `/group agent detach`.
///
/// Owner/admin only, both forms. `<name>` resolves a Dravr agent by
/// (case-insensitive) title from the agents visible to the caller and points
/// the group's `agent_id` at it, so that persona answers in the group
/// thereafter. `detach` clears the group's *human* coach
/// (`coaching_groups.coach_user_id`) — the attachment `/group invite coach`
/// creates — leaving the AI persona untouched, and is the only way to undo it
/// from chat.
#[derive(Debug)]
pub struct GroupAgentHandler;

impl GroupAgentHandler {
    /// The single authority on who may change the group's agent, shared by
    /// `execute` and `is_available`.
    fn permits(role: GroupRole) -> bool {
        role.can_manage_members()
    }

    /// Clear `coaching_groups.coach_user_id` for the resolved group.
    ///
    /// Called only after `execute` has confirmed the caller is an owner or
    /// admin of that group. Scoped to the tenant that owns the group row,
    /// which is the channel tenant when the command came from a shared room.
    async fn detach_human_coach(
        ctx: &PlatformCommandContext,
        group: &TargetGroup,
    ) -> Result<CommandResponse, AppError> {
        let cleared = ctx
            .ctx
            .group_service()
            .set_group_coach(&group.id.to_string(), None, group.tenant_id, ctx.user_id)
            .await?;
        if !cleared {
            return Err(AppError::not_found("Group not found"));
        }

        info!(
            group_id = %group.id,
            "Group human coach detached via /group agent detach"
        );

        Ok(CommandResponse::text(
            ctx.ctx.messaging_strings_registry().render(
                KEY_GROUP_COACH_DETACHED,
                ctx.locale.as_str(),
                &[&group.name],
            ),
        ))
    }
}

#[async_trait]
impl CommandHandler for GroupAgentHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        // Agent name argument — joined so multi-word names like "5K Marathon"
        // arrive intact.
        let name = ctx.args.join(" ");
        let name = name.trim();
        if name.is_empty() {
            return Ok(CommandResponse::text(
                "Usage: /group agent <name> — set this group's Dravr agent (e.g. /group agent 5K Marathon), \
                 or /group agent detach to remove the group's human coach."
                    .to_owned(),
            ));
        }

        // Resolve the chat-bound group (mirrors /group invite).
        let group = resolve_target_group(ctx).await?;

        // Owner/admin only — changing the group's agent is a settings change.
        let member = ctx
            .ctx
            .repos()
            .groups
            .get_member(&group.id.to_string(), ctx.user_id)
            .await?
            .ok_or_else(|| AppError::not_found("Membership not found"))?;
        if !Self::permits(member.role) {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_INVITE_FORBIDDEN,
                locale,
                &[],
            )));
        }

        // `detach` clears the human coach attached by `/group invite coach`.
        // It runs behind the same owner/admin gate as setting the persona, and
        // is deliberately not an agent *title*: a Dravr agent named "detach"
        // would still be reachable as `/group agent detach agent`.
        if name.eq_ignore_ascii_case("detach") {
            return Self::detach_human_coach(ctx, &group).await;
        }

        // Find a visible agent whose title matches — exact (case-insensitive)
        // first, otherwise the first whose title contains the text.
        let filter = ListAgentsFilter::with_defaults();
        let agents = ctx
            .ctx
            .repos()
            .agents
            .list(ctx.user_id, ctx.tenant_id, &filter)
            .await?;
        let needle = name.to_lowercase();
        let matched = agents
            .iter()
            .find(|c| c.agent.title.eq_ignore_ascii_case(name))
            .or_else(|| {
                agents
                    .iter()
                    .find(|c| c.agent.title.to_lowercase().contains(&needle))
            });
        let Some(found) = matched else {
            return Ok(CommandResponse::text(format!(
                "No agent matching \"{name}\" found. Use /agent to see the agents available to you."
            )));
        };
        require_athlete_facing(&found.agent)?;

        // Point the group at the chosen agent persona.
        let request = UpdateGroupRequest {
            name: None,
            description: None,
            agent_id: Some(found.agent.id.to_string()),
            peer_data_sharing: None,
            respond_mode: None,
            digest_mode: None,
            is_active: None,
        };
        // Scoped to the tenant that owns the group row, which is the channel
        // tenant when the command came from a shared room.
        let updated = ctx
            .ctx
            .group_service()
            .update_group(
                &group.id.to_string(),
                group.tenant_id,
                &request,
                Some(ctx.user_id),
            )
            .await?
            .ok_or_else(|| AppError::not_found("Group not found"))?;

        info!(
            group_id = %updated.id,
            agent_id = %found.agent.id,
            "Group agent updated via /group agent"
        );

        Ok(CommandResponse::text(format!(
            "{}'s agent is now {}.",
            updated.name, found.agent.title
        )))
    }

    /// Acts on the conversation's group, so the caller's role *there* decides.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.ambient.is_some_and(Self::permits)
    }
}

/// Handler for `/group respond <mentions|all>` — set when the group's AI
/// agent replies in the bound chat.
///
/// Owner/admin only. `mentions` restricts replies to explicitly-addressed
/// messages (an @-mention of the bot or a reply to one of its messages);
/// unaddressed chatter is captured silently as ambient context. `all`
/// restores the answer-everything default. Replies in plain text so it does
/// not depend on the `tools-groups`-gated messaging strings (mirrors
/// `/group agent`).
#[derive(Debug)]
pub struct GroupRespondHandler;

impl GroupRespondHandler {
    /// The single authority on who may change when the agent speaks, shared by
    /// `execute` and `is_available`.
    fn permits(role: GroupRole) -> bool {
        role.can_modify_settings()
    }
}

#[async_trait]
impl CommandHandler for GroupRespondHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        let mode = match ctx
            .args
            .first()
            .map(|a| a.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("mentions" | "mention") => GroupRespondMode::Mentions,
            Some("all" | "everything") => GroupRespondMode::All,
            _ => {
                return Ok(CommandResponse::text(reg.render(
                    KEY_GROUP_RESPOND_USAGE,
                    locale,
                    &[],
                )))
            }
        };

        // Resolve the chat-bound group (mirrors /group agent).
        let group = resolve_target_group(ctx).await?;

        // Owner/admin only — changing when the agent speaks is a settings change.
        let member = ctx
            .ctx
            .repos()
            .groups
            .get_member(&group.id.to_string(), ctx.user_id)
            .await?
            .ok_or_else(|| AppError::not_found("Membership not found"))?;
        if !Self::permits(member.role) {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_INVITE_FORBIDDEN,
                locale,
                &[],
            )));
        }

        let request = UpdateGroupRequest {
            name: None,
            description: None,
            agent_id: None,
            peer_data_sharing: None,
            respond_mode: Some(mode),
            digest_mode: None,
            is_active: None,
        };
        // Scoped to the tenant that owns the group row, which is the channel
        // tenant when the command came from a shared room.
        let updated = ctx
            .ctx
            .group_service()
            .update_group(
                &group.id.to_string(),
                group.tenant_id,
                &request,
                Some(ctx.user_id),
            )
            .await?
            .ok_or_else(|| AppError::not_found("Group not found"))?;

        info!(
            group_id = %updated.id,
            respond_mode = %mode,
            "Group respond mode updated via /group respond"
        );

        // Deliberately no group name in the body: this reply is posted into the
        // shared room, and an auto-bound group carries the synthetic
        // "{channel} group {chat_id}" label, which would put a raw chat id in
        // front of every member.
        let key = match mode {
            GroupRespondMode::Mentions => KEY_GROUP_RESPOND_MENTIONS,
            GroupRespondMode::All => KEY_GROUP_RESPOND_ALL,
        };
        Ok(CommandResponse::text(reg.render(key, locale, &[])))
    }

    /// Acts on the conversation's group, so the caller's role *there* decides.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.ambient.is_some_and(Self::permits)
    }
}

/// Handler for `/group digest [off|chat|managers]` — where the group's weekly
/// digest goes.
///
/// With no argument it reports the current mode and how to change it, to
/// anyone the conversation's group resolves for. With a mode it changes it,
/// for the group's owner, its admins and its attached human coach
/// ([`GroupDigestMode::may_change`]): the coach is attached to the group
/// rather than enrolled in it, so the membership row alone cannot decide.
/// Every reply is the status line of the mode the group is now in, so the
/// confirmation and the no-argument answer say the same thing about it.
///
/// The tenant tier stays the ceiling: the mode is stored whatever the group's
/// plan, and the reply says so when that plan sends nothing.
#[derive(Debug)]
pub struct GroupDigestHandler;

#[async_trait]
impl CommandHandler for GroupDigestHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        let arg = ctx
            .args
            .first()
            .map_or_default(|a| a.trim().to_ascii_lowercase());
        let requested = if arg.is_empty() {
            None
        } else if let Some(mode) = GroupDigestMode::from_str_opt(&arg) {
            Some(mode)
        } else {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_DIGEST_USAGE,
                locale,
                &[],
            )));
        };

        // Resolve the chat-bound group (mirrors /group respond).
        let target = resolve_target_group(ctx).await?;
        let group_id = target.id.to_string();
        let group = ctx
            .ctx
            .repos()
            .groups
            .get_group(&group_id, target.tenant_id)
            .await?
            .ok_or_else(|| AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[])))?;

        let Some(mode) = requested else {
            return Ok(CommandResponse::text(digest_status_text(ctx, &group).await));
        };

        let role = ctx
            .ctx
            .repos()
            .groups
            .get_member(&group_id, ctx.user_id)
            .await?
            .map(|m| m.role);
        if !GroupDigestMode::may_change(role, group.coach_user_id == Some(ctx.user_id)) {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_DIGEST_FORBIDDEN,
                locale,
                &[],
            )));
        }

        let request = UpdateGroupRequest {
            name: None,
            description: None,
            agent_id: None,
            peer_data_sharing: None,
            respond_mode: None,
            digest_mode: Some(mode),
            is_active: None,
        };
        // Scoped to the tenant that owns the group row, which is the channel
        // tenant when the command came from a shared room.
        let updated = ctx
            .ctx
            .group_service()
            .update_group(&group_id, target.tenant_id, &request, Some(ctx.user_id))
            .await?
            .ok_or_else(|| AppError::not_found("Group not found"))?;

        info!(
            group_id = %updated.id,
            digest_mode = %mode,
            "Group digest mode updated via /group digest"
        );

        Ok(CommandResponse::text(
            digest_status_text(ctx, &updated).await,
        ))
    }

    /// Acts on the conversation's group, where the caller's role — or their
    /// attachment as its human coach — decides.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        GroupDigestMode::may_change(standing.ambient, standing.ambient_coach)
    }
}

/// Where `group`'s weekly digest goes and how to change that, in the caller's
/// locale — the `/group digest` reply and the `/group status` line — followed
/// by a note when the group's plan does not include the digest.
async fn digest_status_text(ctx: &PlatformCommandContext, group: &CoachingGroup) -> String {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();
    let key = match group.digest_mode {
        GroupDigestMode::Off => KEY_GROUP_DIGEST_STATUS_OFF,
        GroupDigestMode::Chat => KEY_GROUP_DIGEST_STATUS_CHAT,
        GroupDigestMode::Managers => KEY_GROUP_DIGEST_STATUS_MANAGERS,
    };
    let mut text = reg.render(key, locale, &[]);
    if plan_excludes_digest(ctx, group).await {
        text.push('\n');
        text.push_str(&reg.render(KEY_GROUP_DIGEST_TIER_OFF, locale, &[]));
    }
    text
}

/// Whether the plan of the tenant that owns `group` leaves out the weekly
/// digest ([`tier_enables_digest`], the ceiling the scheduler sweeps by).
/// A plan that cannot be read adds no note, and the failed read is logged.
async fn plan_excludes_digest(ctx: &PlatformCommandContext, group: &CoachingGroup) -> bool {
    let Ok(tenant_id) = group.owning_tenant() else {
        return false;
    };
    match ctx.ctx.repos().tenants.get_by_id(tenant_id).await {
        Ok(tenant) => !tier_enables_digest(&tenant.plan),
        Err(e) => {
            warn!(group_id = %group.id, error = %e, "digest status: tenant plan unreadable; no plan note");
            false
        }
    }
}

/// Handler for `/group leave` — leave the group
#[derive(Debug)]
pub struct GroupLeaveHandler;

#[async_trait]
impl CommandHandler for GroupLeaveHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        let groups = ctx
            .ctx
            .repos()
            .groups
            .list_groups_for_user(ctx.user_id)
            .await?;

        let group = groups
            .first()
            .ok_or_else(|| AppError::not_found(reg.render(KEY_GROUP_NOT_A_MEMBER, locale, &[])))?;

        let text = reg.render(KEY_GROUP_LEAVE_PROMPT, locale, &[&group.name]);

        Ok(CommandResponse::with_confirmation(text))
    }

    /// Reads `list_groups_for_user().first()`, so any group the caller belongs
    /// to will do — the conversation's group never enters into it.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        standing.highest.is_some()
    }
}
