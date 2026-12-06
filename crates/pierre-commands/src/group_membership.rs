// ABOUTME: Handlers for /group create and /group join — how a coaching group enters a conversation list
// ABOUTME: Create and a coach's join bind the thread typed in; a member's join files their group conversation and is proposed their roster link
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::{CommandAction, CommandResponse};
use pierre_contremaitre::messaging_strings::{
    KEY_GROUP_COACH_JOINED_NOTICE, KEY_GROUP_COACH_SHARING_NAMED, KEY_GROUP_COACH_SHARING_PENDING,
    KEY_GROUP_CREATED, KEY_GROUP_CREATE_FORBIDDEN, KEY_GROUP_CREATE_NO_AGENT,
    KEY_GROUP_CREATE_UNAVAILABLE, KEY_GROUP_CREATE_USAGE, KEY_GROUP_INVITE_LABEL, KEY_GROUP_JOINED,
    KEY_GROUP_JOINED_AS_COACH, KEY_GROUP_JOIN_ALREADY_MEMBER, KEY_GROUP_JOIN_FULL,
    KEY_GROUP_JOIN_INVALID_CODE,
};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::agents::Agent;
use pierre_core::models::groups::{CoachingGroup, CreateGroupRequest, GroupInviteKind};
use pierre_core::models::{AddMessageParams, ConversationRecord, TenantId, User};
use pierre_core::transport::TransportPolicy;
use pierre_core::usage_log::{self, LimitHit};
use pierre_groups::creation_policy::{
    check_create_group_permission, creator_coaches_group, may_coach_group, refuses_group_coaching,
    GROUP_CREATION_POLICY_KEY,
};
use pierre_groups::strategies::tier::tier_strategy_for;
use pierre_runtime_context::ConfigLookupScope;
use pierre_services::answering_agent::answering_agent;
use pierre_services::coach_access::name_requested_group;
use pierre_services::default_agent::group_default;
use pierre_services::delegated_connections::person_name;
use pierre_services::delegated_link_on_join::propose_on_join;
use pierre_services::locale::user_locale;
use pierre_tool_runtime::protocol::delegation_services;
use tracing::{info, warn};
use uuid::Uuid;

use crate::{CommandHandler, PlatformCommandContext};

/// The conversation the command was typed in, when the surface has one and
/// the caller is in it. `None` on a synthetic dispatch (a Slack button).
async fn typed_in_thread(
    ctx: &PlatformCommandContext,
) -> Result<Option<ConversationRecord>, AppError> {
    let Some(conversation_id) = ctx.conversation_id.as_deref() else {
        return Ok(None);
    };
    ctx.ctx
        .repos()
        .chat
        .get_conversation(
            conversation_id,
            &ctx.user_id.to_string(),
            ctx.conversation_tenant_id,
        )
        .await
}

/// Handler for `/group create <name>`.
///
/// Creates a coaching group around the agent of the chat it is typed in
/// (else the caller's selected agent, else the default one), behind the same gates as the web and
/// mobile create flows: the tenant plan must include group coaching and the
/// tenant's `group_creation_policy` decides whether a non-admin may create.
/// A coach who creates it is attached as its human coach
/// ([`creator_coaches_group`]). The creator then gets a conversation that is
/// the group's chat — see [`GroupCreateHandler::file_creator_conversation`].
#[derive(Debug)]
pub struct GroupCreateHandler;

impl GroupCreateHandler {
    /// The agent the new group answers with: the one that answers the thread
    /// ([`answering_agent`]: in a room, its group's), else the caller's
    /// selected agent, unless it is coach-facing — then the tenant's first
    /// athlete-facing agent. One the caller cannot read is no preference: a
    /// group's agent answers members who cannot give it to a group of their
    /// own, and a selection outlives what allowed it. `None` when the caller
    /// prefers none and the catalogue holds no athlete-facing agent.
    async fn resolve_group_agent(
        ctx: &PlatformCommandContext,
        thread: Option<&ConversationRecord>,
    ) -> Result<Option<Agent>, AppError> {
        let repos = ctx.ctx.repos();
        let answering = match thread {
            Some(thread) => {
                let sender = ctx.user_id.to_string();
                answering_agent(repos, thread, &sender, ctx.conversation_tenant_id).await?
            }
            None => None,
        };
        let answering = match answering {
            Some(agent) => {
                repos
                    .agents
                    .get_by_id(&agent.id.to_string(), ctx.user_id, ctx.tenant_id)
                    .await?
            }
            None => None,
        };
        let preferred = match answering {
            Some(agent) => Some(agent),
            None => Self::readable_selection(ctx).await?,
        };
        // The group's athletes talk to it: never a coach-facing agent, such as
        // the roster agent a coach who does not train runs their practice with.
        let system = repos.agents.list_catalogue_system_agents().await?;
        let Some(agent_id) = group_default(&system, preferred.as_ref()) else {
            return Ok(None);
        };
        repos
            .agents
            .get_by_id(&agent_id, ctx.user_id, ctx.tenant_id)
            .await
    }

    /// The caller's selected agent, while they can read it.
    async fn readable_selection(ctx: &PlatformCommandContext) -> Result<Option<Agent>, AppError> {
        let repos = ctx.ctx.repos();
        let Some(selected) = repos
            .tenants
            .get_selected_agent(ctx.tenant_id, ctx.user_id)
            .await?
        else {
            return Ok(None);
        };
        repos
            .agents
            .get_by_id(&selected, ctx.user_id, ctx.tenant_id)
            .await
    }

    /// The tenant's creation policy, read lazily through the admin config
    /// exactly as `POST /api/groups` reads it. `None` — no admin config
    /// wired, or no policy set — is the default policy.
    async fn creation_policy(ctx: &PlatformCommandContext) -> Option<String> {
        let lookup = ctx.ctx.admin_config()?;
        let tenant = ctx.tenant_id.to_string();
        lookup
            .get_value(
                GROUP_CREATION_POLICY_KEY,
                ConfigLookupScope::tenant(&tenant),
            )
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
    }

    /// Give the creator — or a coach attaching through a coach code — a
    /// conversation that is the group's chat.
    ///
    /// An in-app thread with no group and no coaching turn yet — the one the
    /// apps open for "New group chat" before sending this command — becomes
    /// it: bound to the group and renamed after it. Adopted or filed, the
    /// conversation is bound to no agent of its own, so the group's agent
    /// answers there, whichever it is at each turn. A slash command's own
    /// rows (stamped
    /// [`COMMAND_FINISH_REASON`](pierre_core::models::COMMAND_FINISH_REASON),
    /// this command's line included) do not count as history: a thread whose
    /// only rows are commands has never held a coaching turn. An archived
    /// thread is never adopted: `/group create` claims its thread before this
    /// runs, and `/group join` claims none. Nor is the athlete's personal
    /// thread, however empty: it is the one Home opens and the coach posts
    /// into, and a room is somebody else's history too (carnet#840). Nor is a
    /// coach's thread bound to one athlete: a room's replies reach every
    /// member, and that thread works on one athlete's plan (carnet#1070). Any
    /// other thread is left as it is and a group-scoped conversation named
    /// after the group is created beside it, which is how a member's group
    /// chat is made everywhere else (`POST /api/chat/conversations` with a
    /// `group_id`, `/group join`). In the app the creator is moved onto it,
    /// and this command's own turn with them: the answer and its invite
    /// button belong to the new group's chat, where `/group invite` resolves
    /// the new group rather than the one the command was typed in
    /// (carnet#1186). Home's personal thread stays put, since Home never opens
    /// a room; the button names its group, so it invites to the new group
    /// from there too (carnet#1187). A messaging channel keeps its session
    /// where it was — a rotation there would post the new thread's welcome
    /// into the room. A messaging DM's session conversation is the athlete's
    /// one thread on that channel and stays theirs, so it is never bound; a
    /// dispatch with no conversation has nothing to file.
    async fn file_creator_conversation(
        ctx: &PlatformCommandContext,
        thread: Option<ConversationRecord>,
        group: &CoachingGroup,
    ) -> Result<(), AppError> {
        let Some(thread) = thread else {
            return Ok(());
        };
        let chat = &ctx.ctx.repos().chat;
        let user_id = ctx.user_id.to_string();
        let group_id = group.id.to_string();

        let in_app = ctx.sender_id.is_none();
        if in_app
            && thread.group_id.is_none()
            && thread.archived_at.is_none()
            && !thread.personal
            && thread.subject_user_id.is_none()
        {
            let messages = chat
                .get_messages(&thread.id, &user_id, ctx.conversation_tenant_id)
                .await?;
            // An agent's welcome is its opening, not a turn: a thread that
            // holds only one is still empty enough to adopt.
            let has_coaching_turn = messages.iter().any(|message| {
                matches!(message.role.as_str(), "user" | "assistant")
                    && !message.is_command_turn()
                    && !message.is_agent_welcome()
            });
            if !has_coaching_turn {
                // Unbound first: the thread's own agent may be coach-facing,
                // and it never answers in the room (carnet#910).
                chat.set_conversation_agent_id(&thread.id, None, ctx.conversation_tenant_id)
                    .await?;
                chat.set_conversation_group_id(
                    &thread.id,
                    Some(&group_id),
                    ctx.conversation_tenant_id,
                )
                .await?;
                chat.update_conversation_title(
                    &thread.id,
                    &user_id,
                    ctx.conversation_tenant_id,
                    &group.name,
                )
                .await?;
                return Ok(());
            }
        }

        let room = chat
            .create_conversation(
                &user_id,
                ctx.tenant_id,
                &group.name,
                &thread.model,
                None,
                Some(&group_id),
            )
            .await?;
        if in_app && !thread.personal {
            ctx.rotation.record_with_turn(room.id);
        }
        Ok(())
    }
}

#[async_trait]
impl CommandHandler for GroupCreateHandler {
    /// Adopts an empty thread as the new group's room.
    fn resumes_thread(&self, _args: &[String]) -> bool {
        true
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        // The whole rest of the line is the name, so multi-word names arrive intact.
        let name = ctx.args.join(" ");
        let name = name.trim();
        if name.is_empty() {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_CREATE_USAGE,
                locale,
                &[],
            )));
        }

        let thread = typed_in_thread(ctx).await?;
        let Some(agent) = Self::resolve_group_agent(ctx, thread.as_ref()).await? else {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_CREATE_NO_AGENT,
                locale,
                &[],
            )));
        };

        let repos = ctx.ctx.repos();
        if let Err(e) = check_create_group_permission(
            repos.tenants.as_ref(),
            ctx.user_id,
            ctx.tenant_id,
            Self::creation_policy(ctx),
        )
        .await
        {
            if e.code == ErrorCode::PermissionDenied {
                return Ok(CommandResponse::text(reg.render(
                    KEY_GROUP_CREATE_FORBIDDEN,
                    locale,
                    &[],
                )));
            }
            return Err(e);
        }

        // The tenant plan's tier, resolved as the REST route resolves it. A
        // plan without group coaching is refused by the one gate every
        // creation path asks, and answered here in the caller's locale rather
        // than as the service's PermissionDenied error.
        let plan = repos.tenants.get_by_id(ctx.tenant_id).await?.plan;
        let plan_tier = tier_strategy_for(&plan);
        if refuses_group_coaching(
            plan_tier.as_ref(),
            ctx.user_id,
            ctx.tenant_id,
            &ctx.channel_type,
        ) {
            return Ok(CommandResponse::text(reg.render(
                KEY_GROUP_CREATE_UNAVAILABLE,
                locale,
                &[],
            )));
        }

        // A coach who creates a group is its human coach; anyone else's group
        // waits for a coach to redeem a coach invite.
        let creator = repos
            .users
            .get_global(ctx.user_id)
            .await?
            .ok_or_else(|| AppError::not_found("User not found"))?;
        let coach_user_id = creator_coaches_group(&creator, ctx.tenant_id).then_some(ctx.user_id);

        let request = CreateGroupRequest {
            name: name.to_owned(),
            description: None,
            agent_id: agent.id.to_string(),
            max_members: None,
            coach_user_id,
        };
        // `group.created` is emitted by the service, once for every surface.
        let group = ctx
            .ctx
            .group_service()
            .create_group(&request, ctx.user_id, ctx.tenant_id, plan_tier.as_ref())
            .await?;

        // A coach whose coach access is still waiting gets the group named on
        // that request, so the grant attaches them to it — as `POST
        // /api/groups` does for onboarding's group step.
        if group.coach_user_id.is_none() {
            if let Err(e) =
                name_requested_group(repos, ctx.user_id, (group.id, ctx.tenant_id)).await
            {
                warn!(
                    user_id = %ctx.user_id,
                    group_id = %group.id,
                    error = %e,
                    "Could not name the new group on the creator's waiting coach access request"
                );
            }
        }

        Self::file_creator_conversation(ctx, thread, &group).await?;

        info!(
            user_id = %ctx.user_id,
            group_id = %group.id,
            agent_id = %agent.id,
            channel = %ctx.channel_type,
            coach_attached = group.coach_user_id.is_some(),
            "Coaching group created via /group create"
        );

        // The button names the group, so it invites to this one wherever it
        // is pressed: Home's personal thread names no group, and a messaging
        // DM would fall back to the group touched last (carnet#1187).
        Ok(CommandResponse::card(
            group.name.clone(),
            reg.render(KEY_GROUP_CREATED, locale, &[&group.name, &agent.title]),
            vec![CommandAction {
                label: reg.render(KEY_GROUP_INVITE_LABEL, locale, &[]),
                action_type: "postback".to_owned(),
                value: format!("/group invite {}", group.id),
            }],
        ))
    }
}

/// A refusal of a member's join that names the group: the caller's own
/// standing, not the code's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinRefusal {
    /// The caller is already a member.
    AlreadyMember,
    /// The group holds as many members as it may.
    Full,
}

/// What joining from an invite the server held did (carnet#1648).
#[derive(Debug)]
pub enum HeldInviteJoin {
    /// The caller joined the group now, as an athlete for a member invite or
    /// as its human coach for a coach invite; `reply` is what `/group join`
    /// would have answered (for an athlete, what joining shares with the
    /// coach and how to stop it).
    Joined {
        /// The group joined
        group: CoachingGroup,
        /// Which side of the group the caller joined
        kind: GroupInviteKind,
        /// The reply `/group join` would have given
        reply: String,
    },
    /// The caller was already in the invite's group on that side.
    AlreadyMember {
        /// The group
        group: CoachingGroup,
        /// Which side of the group the caller is on
        kind: GroupInviteKind,
    },
    /// The invite could not be used: gone, withdrawn, used up, or its group
    /// archived or full. `reply` says so in the caller's language.
    Refused {
        /// Why: a full group is kept for a retry, anything else is final
        reason: HeldInviteRefusal,
        /// The refusal `/group join` would have given
        reply: String,
    },
}

/// Why a held invite's join was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldInviteRefusal {
    /// The group holds as many members as it may: a seat may open, so the
    /// hold is kept (carnet#1650)
    GroupFull,
    /// The invite is unusable for this account, now or ever
    Invalid,
}

/// Handler for `/group join <invite-code>`.
///
/// The one door into a group: a member-kind invite adds the caller as
/// an athlete through `GroupService::join_group`, a coach-kind invite
/// attaches them as the group's human coach through
/// `GroupService::redeem_coach_invite`, and both run under the group's own
/// tenant since membership is cross-tenant by design. Every way a code can
/// be unusable — unknown, expired, deactivated, used up, or a coach invite
/// the caller is not eligible for — gets one fixed reply that never echoes
/// the code back.
///
/// A member whose verified email is on the coach's coaching-platform roster
/// is proposed the link to that roster athlete as they join
/// ([`propose_on_join`]), so the coach has nothing to propose by hand.
#[derive(Debug)]
pub struct GroupJoinHandler;

impl GroupJoinHandler {
    /// The fixed refusal for an unusable code.
    fn invalid_code(ctx: &PlatformCommandContext) -> CommandResponse {
        CommandResponse::text(ctx.ctx.messaging_strings_registry().render(
            KEY_GROUP_JOIN_INVALID_CODE,
            ctx.locale.as_str(),
            &[],
        ))
    }

    /// Whether a service refusal means the code itself is unusable — an
    /// invalid-input or not-found answer from the invite checks — as opposed
    /// to a failure the caller should see as an error.
    fn is_code_refusal(error: &AppError) -> bool {
        matches!(
            error.code,
            ErrorCode::InvalidInput | ErrorCode::ResourceNotFound
        )
    }

    /// The member's own group-scoped conversation, named after the group, so
    /// the group appears in their conversation list the moment they join. It
    /// is filed under the member's own tenant, exactly as the apps file one
    /// through `POST /api/chat/conversations` with a `group_id`: bound to no
    /// agent, so it follows whichever the group runs. It takes its model from
    /// the thread the command was typed in. A dispatch with no conversation
    /// has no model to inherit; the membership stands and the app creates the
    /// conversation on first open.
    async fn file_member_conversation(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
    ) -> Result<(), AppError> {
        let Some(thread) = typed_in_thread(ctx).await? else {
            return Ok(());
        };
        ctx.ctx
            .repos()
            .chat
            .create_conversation(
                &ctx.user_id.to_string(),
                ctx.tenant_id,
                &group.name,
                &thread.model,
                None,
                Some(&group.id.to_string()),
            )
            .await?;
        Ok(())
    }

    /// The two refusals worth naming the group for, read before anything is
    /// written — both are the caller's own situation, not the code's.
    async fn standing_refusal(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
    ) -> Result<Option<JoinRefusal>, AppError> {
        let repos = ctx.ctx.repos();
        let group_id = group.id.to_string();
        if repos
            .groups
            .get_member(&group_id, ctx.user_id)
            .await?
            .is_some()
        {
            return Ok(Some(JoinRefusal::AlreadyMember));
        }
        let members = repos.groups.count_members(&group_id).await?;
        if members >= i64::from(group.max_members) {
            usage_log::limit_reached(&LimitHit {
                user_id: &ctx.user_id.to_string(),
                tenant_id: Some(&ctx.tenant_id.to_string()),
                limit_type: "group_members",
                current: members,
                limit: i64::from(group.max_members),
                surface: &ctx.channel_type,
            });
            return Ok(Some(JoinRefusal::Full));
        }
        Ok(None)
    }

    /// The reply naming the group for a [`JoinRefusal`].
    fn refusal_text(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
        refusal: JoinRefusal,
    ) -> String {
        let key = match refusal {
            JoinRefusal::AlreadyMember => KEY_GROUP_JOIN_ALREADY_MEMBER,
            JoinRefusal::Full => KEY_GROUP_JOIN_FULL,
        };
        ctx.ctx
            .messaging_strings_registry()
            .render(key, ctx.locale.as_str(), &[&group.name])
    }

    async fn join_as_member(
        ctx: &PlatformCommandContext,
        code: &str,
        group: &CoachingGroup,
        group_tenant: TenantId,
    ) -> Result<CommandResponse, AppError> {
        if let Some(refusal) = Self::standing_refusal(ctx, group).await? {
            return Ok(CommandResponse::text(Self::refusal_text(
                ctx, group, refusal,
            )));
        }

        // `group.joined` is emitted by the service, once for every surface.
        match ctx
            .ctx
            .group_service()
            .join_group(code, ctx.user_id, group_tenant)
            .await
        {
            Ok(_) => {}
            Err(e) if Self::is_code_refusal(&e) => return Ok(Self::invalid_code(ctx)),
            Err(e) => return Err(e),
        }

        Self::file_member_conversation(ctx, group).await?;

        info!(
            user_id = %ctx.user_id,
            group_id = %group.id,
            channel = %ctx.channel_type,
            "Joined coaching group via /group join"
        );

        let reply = Self::after_member_joined(ctx, group, group_tenant).await?;
        Ok(CommandResponse::text(reply))
    }

    /// Join the caller to the group of the invite the server held for them
    /// (carnet#1648), as `/group join` would: a member invite joins them as an
    /// athlete, with the coach-link proposal, the coach's notice and the reply
    /// that tells them what joining shares; a coach invite attaches them as
    /// the group's human coach.
    ///
    /// The caller's conversation in the group is theirs to file, since no
    /// thread was typed in to take its model from; the reply goes into it.
    /// The checks are the command's, except a member invite's expiry
    /// ([`pierre_groups::GroupService::join_group_from_held_invite`]).
    ///
    /// # Errors
    ///
    /// Returns the repository's or the service's error for a failure that is
    /// not the invite's or the caller's standing; every refusal is an
    /// [`HeldInviteJoin`] outcome instead.
    pub async fn join_held_invite(
        ctx: &PlatformCommandContext,
        invite_id: Uuid,
    ) -> Result<HeldInviteJoin, AppError> {
        let repos = ctx.ctx.repos();
        let invalid = || Self::held_invalid(ctx);
        let Some(invite) = repos
            .groups
            .get_invite_by_id(&invite_id.to_string())
            .await?
        else {
            return Ok(invalid());
        };
        let group_tenant = TenantId::parse_str(&invite.tenant_id)
            .map_err(|e| AppError::internal(format!("Invalid invite tenant: {e}")))?;
        let Some(group) = repos
            .groups
            .get_group(&invite.group_id.to_string(), group_tenant)
            .await?
        else {
            return Ok(invalid());
        };
        if invite.kind == GroupInviteKind::Coach {
            return Self::attach_held_coach(ctx, &invite.code, group, group_tenant).await;
        }

        match Self::standing_refusal(ctx, &group).await? {
            Some(JoinRefusal::AlreadyMember) => {
                return Ok(HeldInviteJoin::AlreadyMember {
                    group,
                    kind: GroupInviteKind::Member,
                })
            }
            Some(JoinRefusal::Full) => {
                let reply = Self::refusal_text(ctx, &group, JoinRefusal::Full);
                return Ok(HeldInviteJoin::Refused {
                    reason: HeldInviteRefusal::GroupFull,
                    reply,
                });
            }
            None => {}
        }

        match ctx
            .ctx
            .group_service()
            .join_group_from_held_invite(&invite_id.to_string(), ctx.user_id)
            .await
        {
            Ok(_) => {}
            Err(e) if Self::is_code_refusal(&e) => return Ok(invalid()),
            Err(e) => return Err(e),
        }

        info!(
            user_id = %ctx.user_id,
            group_id = %group.id,
            channel = %ctx.channel_type,
            "Joined coaching group from a held invite"
        );

        let reply = Self::after_member_joined(ctx, &group, group_tenant).await?;
        Ok(HeldInviteJoin::Joined {
            group,
            kind: GroupInviteKind::Member,
            reply,
        })
    }

    /// The refusal of a held invite no one could use, in the caller's
    /// language: the same fixed reply `/group join` gives an unusable code.
    fn held_invalid(ctx: &PlatformCommandContext) -> HeldInviteJoin {
        HeldInviteJoin::Refused {
            reason: HeldInviteRefusal::Invalid,
            reply: ctx.ctx.messaging_strings_registry().render(
                KEY_GROUP_JOIN_INVALID_CODE,
                ctx.locale.as_str(),
                &[],
            ),
        }
    }

    /// Attach the caller as `group`'s human coach from a held coach invite,
    /// under the rule `/group join` applies ([`may_coach_group`]). The invite
    /// is checked whole, expiry included: a coach invite goes to an account
    /// that already coaches, which signs in and redeems it at once.
    async fn attach_held_coach(
        ctx: &PlatformCommandContext,
        code: &str,
        group: CoachingGroup,
        group_tenant: TenantId,
    ) -> Result<HeldInviteJoin, AppError> {
        let Some(user) = ctx.ctx.repos().users.get_global(ctx.user_id).await? else {
            return Ok(Self::held_invalid(ctx));
        };
        if !may_coach_group(&user, ctx.tenant_id, group_tenant) {
            return Ok(Self::held_invalid(ctx));
        }
        if group.coach_user_id == Some(ctx.user_id) {
            return Ok(HeldInviteJoin::AlreadyMember {
                group,
                kind: GroupInviteKind::Coach,
            });
        }
        let attached = match ctx
            .ctx
            .group_service()
            .redeem_coach_invite(code, ctx.user_id, group_tenant)
            .await
        {
            Ok(attached) => attached,
            Err(e) if Self::is_code_refusal(&e) => return Ok(Self::held_invalid(ctx)),
            Err(e) => return Err(e),
        };
        info!(
            user_id = %ctx.user_id,
            group_id = %attached.id,
            channel = %ctx.channel_type,
            "Attached as human coach from a held invite"
        );
        let reply = ctx.ctx.messaging_strings_registry().render(
            KEY_GROUP_JOINED_AS_COACH,
            ctx.locale.as_str(),
            &[&attached.name],
        );
        Ok(HeldInviteJoin::Joined {
            group: attached,
            kind: GroupInviteKind::Coach,
            reply,
        })
    }

    /// What follows a member's join on every path: the coach-link proposal,
    /// the coach's notice, and the reply for the athlete.
    async fn after_member_joined(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
        group_tenant: TenantId,
    ) -> Result<String, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();

        Self::propose_coach_link(ctx, group, group_tenant).await;

        // Joining shares the athlete's training with the group's coach
        // (ADR-002), so both sides are told: the athlete in this reply, with
        // the way to revoke it, and the coach in their copy of the group's
        // chat.
        let repos = ctx.ctx.repos();
        let coach = match group.coach_user_id.filter(|coach| *coach != ctx.user_id) {
            Some(coach_id) => repos.users.get_global(coach_id).await?,
            None => None,
        };
        let sharing = coach.as_ref().map_or_else(
            || reg.render(KEY_GROUP_COACH_SHARING_PENDING, locale, &[]),
            |coach| {
                reg.render(
                    KEY_GROUP_COACH_SHARING_NAMED,
                    locale,
                    &[&person_name(coach)],
                )
            },
        );
        if let Some(coach) = coach.as_ref() {
            Self::notify_coach_of_join(ctx, group, coach).await;
        }

        let welcome = reg.render(KEY_GROUP_JOINED, locale, &[&group.name]);
        Ok(format!("{welcome}\n\n{sharing}"))
    }

    /// Propose the joining member's coaching-platform link, when the group's
    /// coach reads a roster that lists them by their verified email
    /// ([`propose_on_join`]): the link the coach would otherwise propose from
    /// the group's picker. The member is asked through the proposal's own
    /// notice and confirms in the app, granting no consent until they choose
    /// to. A failure is logged and never fails the join, which has already
    /// happened, nor changes its reply.
    async fn propose_coach_link(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
        group_tenant: TenantId,
    ) {
        let services = delegation_services(ctx.tool_runtime.as_ref());
        match propose_on_join(services, group, group_tenant, ctx.user_id).await {
            Ok(Some(link)) => info!(
                user_id = %ctx.user_id,
                group_id = %group.id,
                link_id = %link.id,
                provider = %link.provider,
                "Proposed the joining member's coaching-platform link"
            ),
            Ok(None) => {}
            Err(e) => warn!(
                user_id = %ctx.user_id,
                group_id = %group.id,
                error = %e,
                "Could not propose the joining member's coaching-platform link"
            ),
        }
    }

    /// Tell the group's coach, in their own copy of the group's chat, that an
    /// athlete joined and shares their training with them.
    ///
    /// The notice is a platform-authored assistant row, written straight to
    /// the coach's conversation like the backfill completion notice: it must
    /// leave the coach's read marker where it is, so it reads as unread, and
    /// must not fan out to the group's shared transcript, which the athletes
    /// read. The coach's copy is filed under their own tenant when they attach
    /// (`/group join` with a coach code), so every tenant they belong to is
    /// searched. A coach with no copy yet is told nothing here — the app
    /// files one on first open. A failure is logged and never fails the
    /// athlete's join, which has already happened.
    async fn notify_coach_of_join(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
        coach: &User,
    ) {
        match Self::post_join_notice(ctx, group, coach).await {
            Ok(delivered) => info!(
                coach_id = %coach.id,
                group_id = %group.id,
                delivered,
                "Posted the athlete-joined notice to the group's coach"
            ),
            Err(e) => warn!(
                coach_id = %coach.id,
                group_id = %group.id,
                error = %e,
                "Could not post the athlete-joined notice to the group's coach"
            ),
        }
    }

    /// Write the join notice into every copy of the group's chat the coach
    /// owns, returning how many received it.
    async fn post_join_notice(
        ctx: &PlatformCommandContext,
        group: &CoachingGroup,
        coach: &User,
    ) -> Result<usize, AppError> {
        let repos = ctx.ctx.repos();
        let athlete = repos
            .users
            .get_global(ctx.user_id)
            .await?
            .ok_or_else(|| AppError::not_found("joining athlete"))?;
        let text = ctx.ctx.messaging_strings_registry().render(
            KEY_GROUP_COACH_JOINED_NOTICE,
            &user_locale(Some(coach)),
            &[&person_name(&athlete), &group.name],
        );
        let coach_id = coach.id.to_string();
        let group_id = group.id.to_string();
        let mut delivered = 0_usize;
        for tenant in repos.tenants.list_for_user(coach.id).await? {
            let Some(conversation) = repos
                .chat
                .find_group_conversation(&coach_id, tenant.id, &group_id)
                .await?
            else {
                continue;
            };
            repos
                .chat
                .add_message(&AddMessageParams {
                    tenant_id: tenant.id,
                    conversation_id: &conversation.id,
                    user_id: &coach_id,
                    role: "assistant",
                    content: &text,
                    // Platform-authored, like a command reply: no model
                    // answered and no tokens were spent.
                    token_count: None,
                    finish_reason: None,
                    prompt_tokens: None,
                    model: None,
                    content_blocks: None,
                    // Names and the group title only, built from no provider data.
                    transport_policy: TransportPolicy::AnyTransport,
                    channel_type: None,
                    about_user_id: None,
                    turn_attempted_write: None,
                    answered_by: None,
                    ai_consent_sources: &[],
                })
                .await?;
            delivered += 1;
        }
        Ok(delivered)
    }

    /// Attach an eligible coach as the group's human coach, and give them
    /// the group's chat the way its creator gets it
    /// ([`GroupCreateHandler::file_creator_conversation`]): the coach holds no
    /// membership row, but reaches the group's info and its linking from that
    /// thread. A coach already attached re-redeems idempotently and is filed
    /// nothing a second time.
    async fn join_as_coach(
        ctx: &PlatformCommandContext,
        code: &str,
        group: &CoachingGroup,
        group_tenant: TenantId,
    ) -> Result<CommandResponse, AppError> {
        // Eligibility: the one rule for being a group's human coach.
        let Some(user) = ctx.ctx.repos().users.get_global(ctx.user_id).await? else {
            return Ok(Self::invalid_code(ctx));
        };
        if !may_coach_group(&user, ctx.tenant_id, group_tenant) {
            return Ok(Self::invalid_code(ctx));
        }

        // `group.joined` is emitted by the service when the attach happens.
        match ctx
            .ctx
            .group_service()
            .redeem_coach_invite(code, ctx.user_id, group_tenant)
            .await
        {
            Ok(attached) => {
                if group.coach_user_id != Some(ctx.user_id) {
                    let thread = typed_in_thread(ctx).await?;
                    GroupCreateHandler::file_creator_conversation(ctx, thread, &attached).await?;
                }
                info!(
                    user_id = %ctx.user_id,
                    group_id = %attached.id,
                    channel = %ctx.channel_type,
                    "Attached as human coach via /group join"
                );
                Ok(CommandResponse::text(
                    ctx.ctx.messaging_strings_registry().render(
                        KEY_GROUP_JOINED_AS_COACH,
                        ctx.locale.as_str(),
                        &[&attached.name],
                    ),
                ))
            }
            Err(e) if Self::is_code_refusal(&e) => Ok(Self::invalid_code(ctx)),
            Err(e) => Err(e),
        }
    }
}

#[async_trait]
impl CommandHandler for GroupJoinHandler {
    /// A join never claims the thread it is typed in: a member code always
    /// files a room beside it, and a coach code adopts the thread only while
    /// it is active (see [`GroupCreateHandler::file_creator_conversation`]),
    /// so an archived thread is left archived and holds no slot.
    fn resumes_thread(&self, _args: &[String]) -> bool {
        false
    }

    /// Joining grants the group's coach sharing (ADR-002), and a coach code
    /// attaches the caller as the coach who reads every member.
    fn outlives_support_session(&self, _: &[String]) -> bool {
        true
    }

    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let Some(code) = ctx.args.first().map(|a| a.trim()).filter(|a| !a.is_empty()) else {
            return Ok(Self::invalid_code(ctx));
        };

        let repos = ctx.ctx.repos();
        let Some(invite) = repos.groups.get_invite_by_code(code).await? else {
            return Ok(Self::invalid_code(ctx));
        };
        // The invite's tenant is the group's tenant: membership is filed
        // there, not under the caller's home tenant.
        let group_tenant = TenantId::parse_str(&invite.tenant_id)
            .map_err(|e| AppError::internal(format!("Invalid invite tenant: {e}")))?;
        let Some(group) = repos
            .groups
            .get_group(&invite.group_id.to_string(), group_tenant)
            .await?
        else {
            return Ok(Self::invalid_code(ctx));
        };

        match invite.kind {
            GroupInviteKind::Member => Self::join_as_member(ctx, code, &group, group_tenant).await,
            GroupInviteKind::Coach => Self::join_as_coach(ctx, code, &group, group_tenant).await,
        }
    }
}
