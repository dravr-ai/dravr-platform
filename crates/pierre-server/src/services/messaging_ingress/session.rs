// ABOUTME: Session resolution for linked channel users (lookup, self-heal, group binding)
// ABOUTME: Plus the unlinked-user prompt that mints a link code + login URL

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::messaging::{ChannelType, OutgoingMessage, LINK_CODE_TTL_MINUTES};
use pierre_core::models::{OnboardingState, TenantId};
use pierre_database::backends::{CreateLinkStateParams, CreateSessionParams, MessagingRepository};
use pierre_database::repositories::ChatRepository;
use serde_json::Value;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::messaging::linking::{can_complete_a_link, generate_link_code};
use crate::services::conversation_title::fresh_title_fallback;
use pierre_contremaitre::messaging_strings::{
    format_template, KEY_LINK_EMAIL_NOT_CONFIGURED, KEY_LINK_FALLBACK_PROMPT,
    KEY_LINK_INITIAL_PROMPT,
};
use pierre_core::errors::AppError;
use pierre_middleware::redaction::mask_recipient;
use pierre_services::agent_selection::{record_agent_selection, AgentSelectionSource};
use pierre_services::conversation_forge::{
    agent_title, forge_conversation, resolve_conversation_model, selected_agent_id,
    selected_or_system_agent_for, ForgeAgent, ForgeParams, SlotQuota,
};
use pierre_services::messaging_broadcast::proactive_text;
use pierre_services::messaging_group_bind::{
    refresh_channel_group_title, resolve_or_create_channel_group, ChannelChatBinding,
};
use pierre_services::personal_thread::{resolve_dm_thread, PersonalForge};

use super::linking::hydrate_analytics_consent;
use super::{emit_unlinked_prompted, ResolvedSession};

/// Bundle of inbound-chat metadata threaded through the session-resolution
/// chain. Carries the platform-side chat id and (when the transport
/// exposes one) the human-readable title so the auto-bound
/// `coaching_groups` row can use the real Telegram / Discord channel name
/// instead of a synthetic `{channel} group {chat_id}` placeholder.
#[derive(Clone, Copy)]
pub(super) struct ChannelChatRef<'a> {
    pub chat_id: Option<&'a str>,
    pub chat_title: Option<&'a str>,
}

/// Where a session's turn arrived: the channel, the chat, and whether the
/// chat is a direct message. Bundled because they travel together through
/// [`resolve_session_conversation`].
#[derive(Clone, Copy)]
struct SessionScope<'a> {
    channel_type: &'a str,
    chat_id: Option<&'a str>,
    is_direct_message: bool,
}

/// Resolve the conversation id a session should use for this turn.
///
/// A direct message writes into the athlete's personal thread, the one Home
/// shows ([`route_dm_into_personal_thread`], carnet#840).
///
/// A room session returns the stored `pierre_conversation_id` when it points
/// to a row that the linked user can read; otherwise forges a fresh
/// conversation, repoints the session at it, and returns the new id.
/// The unreachable cases collapse into one branch: NULL column (FK
/// `ON DELETE SET NULL` fired), row deleted out from under the FK,
/// row owned by a previous linker (post-rebind), or row owned by a
/// different tenant. Without this self-heal, every message in such a
/// session fails the ownership check in
/// `pierre_chat_pipeline::stages::persistence` and the user gets the generic
/// "Conversation not found" error reply.
async fn resolve_session_conversation(
    resources: &ServerContext,
    session: &Value,
    session_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    scope: SessionScope<'_>,
) -> Result<String, AppError> {
    let SessionScope {
        channel_type,
        chat_id,
        is_direct_message,
    } = scope;
    let stored = session["pierre_conversation_id"].as_str();
    if is_direct_message {
        return route_dm_into_personal_thread(
            resources,
            Some(session_id),
            user_id,
            tenant_id,
            stored,
        )
        .await;
    }
    if let Some(id) = stored {
        if let Some(conversation) = resources
            .common
            .repos
            .chat
            .get_conversation(id, user_id, tenant_id)
            .await?
        {
            if conversation_follows_chat(
                resources,
                tenant_id,
                channel_type,
                chat_id,
                conversation.group_id.as_deref(),
            )
            .await
            {
                return Ok(id.to_owned());
            }
        }
    }
    forge_fresh_session_conversation(
        resources,
        resources.common.repos.messaging.as_ref(),
        session_id,
        user_id,
        tenant_id,
        channel_type,
    )
    .await
}

/// The athlete's personal thread, which their messaging DM writes into
/// (carnet#840): the app and the DM are one conversation, so a reply on
/// either reads what was said on the other.
///
/// The thread the DM was already writing into, `stored`, is adopted when it is
/// the athlete's most recent own thread and none is designated yet, so an
/// athlete who only ever wrote on Telegram keeps their history. With no thread
/// at all, one is forged with the guided walk, as a first DM always opened.
/// When the session pointed elsewhere it is repointed at the thread; the
/// thread it left stays readable in History.
async fn route_dm_into_personal_thread(
    resources: &ServerContext,
    session_id: Option<&str>,
    user_id: &str,
    tenant_id: TenantId,
    stored: Option<&str>,
) -> Result<String, AppError> {
    let title_fallback = fresh_title_fallback(resources, user_id).await;
    let thread = resolve_dm_thread(
        &resources.common.repos,
        user_id,
        tenant_id,
        stored,
        PersonalForge {
            title_fallback: &title_fallback,
            llm_chain: &resources.common.config.llm_chain,
            guided_flow: true,
        },
    )
    .await?;
    let thread_id = thread.conversation.id;
    if let Some(session_id) = session_id.filter(|_| stored != Some(thread_id.as_str())) {
        resources
            .common
            .repos
            .messaging
            .set_session_conversation(session_id, &thread_id)
            .await?;
        info!(
            session_id,
            conversation_id = %thread_id,
            previous = stored.unwrap_or("none"),
            forged = thread.forged,
            "Messaging DM routed into the athlete's personal thread"
        );
    }
    Ok(thread_id)
}

/// Whether a room session's conversation still belongs to the group its chat
/// is bound to now.
///
/// A conversation is grouped once, for life: its history was written with
/// that group's context. When the chat has since moved to another group (its
/// owner connected it to a web group, carnet#1683) or was disconnected from
/// its group, the session is given a fresh conversation, which the group
/// retrofit then binds to whatever group the chat admits the sender to now —
/// or to none. An ungrouped conversation always follows, since the retrofit
/// binds it in place; so does any conversation whose chat cannot be looked up
/// right now, rather than lose the thread over a transient error.
async fn conversation_follows_chat(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel_type: &str,
    chat_id: Option<&str>,
    conversation_group: Option<&str>,
) -> bool {
    let (Some(conversation_group), Some(chat_id)) = (conversation_group, chat_id) else {
        return true;
    };
    match resources
        .group_service()
        .get_group_by_channel(tenant_id, channel_type, chat_id)
        .await
    {
        Ok(Some(group)) if group.id.to_string() == conversation_group => true,
        Ok(current) => {
            info!(
                conversation_group,
                current_group = ?current.map(|g| g.id),
                channel_type,
                "Room session's conversation belongs to the chat's previous group; opening a fresh one"
            );
            false
        }
        Err(e) => {
            warn!(error = %e, channel_type, "Could not check the room conversation's group; keeping it");
            true
        }
    }
}

/// Create a fresh `chat_conversation` for a room session and repoint the
/// session at it.
///
/// Called from `resolve_session_conversation` whenever a room session's
/// `pierre_conversation_id` cannot be reused for the current linked
/// user (NULL column, deleted row, rebind to a different user, or
/// cross-tenant move). Returns the new conversation id. A DM never comes
/// here: it writes into the athlete's personal thread.
///
/// The row itself is forged by the shared ceremony in
/// `pierre_services::conversation_forge`, which `/reset` and a first-ever
/// session run too: all three must produce the same kind of thread.
pub(super) async fn forge_fresh_session_conversation(
    resources: &ServerContext,
    db: &dyn MessagingRepository,
    session_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    channel_type: &str,
) -> Result<String, AppError> {
    warn!(
        session_id = %session_id,
        user_id = %user_id,
        channel_type = %channel_type,
        "Session pierre_conversation_id missing or unreachable; self-healing with a fresh conversation"
    );
    let title_fallback = fresh_title_fallback(resources, user_id).await;
    let model = resolve_conversation_model(None, &resources.common.config.llm_chain)?;
    let new_id = forge_conversation(
        &resources.common.repos,
        ForgeParams {
            id: None,
            user_id,
            tenant_id,
            title_fallback: &title_fallback,
            model: &model,
            // A room session's row is forged ungrouped here and retrofitted on
            // the next turn, and must not carry a system agent in the
            // meantime.
            agent: ForgeAgent::SelectedInRoom,
            group_id: None,
            plan_thread: false,
            channel_type,
            selection_source: AgentSelectionSource::MessagingSession,
            guided_flow: false,
            // The platform repairs the channel's thread; refusing it at the
            // cap would leave the channel dead.
            quota: SlotQuota::Exempt,
        },
    )
    .await?;
    db.set_session_conversation(session_id, &new_id).await?;
    Ok(new_id)
}

/// Whether the sender of an unaddressed room message is mid guided walk on
/// their own conversation for this room.
///
/// The ambient gate calls this in mentions-mode rooms only, so the walker's
/// answers dispatch without an @-mention while every other member's chatter
/// stays silently captured. Sender-scoped by construction: room sessions are
/// per-member, so the lookup can only ever find the sender's own walk. Any
/// failure reads as "no walk" — the pre-feature behaviour.
pub(super) async fn sender_room_walk_is_active(
    resources: &ServerContext,
    channel_tenant_id: TenantId,
    channel_type: &str,
    sender_id: &str,
    chat_id: Option<&str>,
) -> bool {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let Ok(Some(session)) = db
        .get_session_by_channel_identity(channel_tenant_id, channel_type, sender_id, chat_id)
        .await
    else {
        return false;
    };
    let Some(conversation_id) = session["pierre_conversation_id"].as_str() else {
        return false;
    };
    let Some(user_id) = session["user_id"].as_str() else {
        return false;
    };
    resources
        .common
        .repos
        .chat
        .get_conversation(conversation_id, user_id, channel_tenant_id)
        .await
        .ok()
        .flatten()
        .and_then(|conv| OnboardingState::from_column(conv.onboarding_state.as_deref()))
        .is_some()
}

/// Resolve a messaging session for a linked channel user.
///
/// Looks up the channel link to find the Pierre user, then looks up or creates
/// a session. Returns `None` if the sender has no channel link (unlinked user).
///
/// `is_direct_message == false` triggers the channel-group binding pass: the
/// chat is mapped to (or auto-creates) a `coaching_groups` row, and the
/// resulting `group_id` is attached to the conversation so the prompt-assembly
/// stage injects group context (member roster, peer training data subject to
/// per-member consent).
pub(super) async fn resolve_linked_session(
    resources: &ServerContext,
    // Bot/channel-owner tenant the webhook carries — used ONLY for the
    // channel-link lookup (the link row is stored under the bot tenant, which
    // may differ from the user's own tenant when the bot is admin-owned).
    tenant_id: TenantId,
    // The linked user's OWN tenant (their personal workspace). Used as the
    // session tenant for DIRECT messages, so a DM's session + conversation +
    // messages align with the user's activity cache and the backfill-completion
    // push can find the session by the user's tenant rather than the bot's.
    // Group sessions stay on the channel tenant (see `session_tenant` below).
    user_tenant_id: TenantId,
    channel_type: &str,
    sender_id: &str,
    chat_ref: ChannelChatRef<'_>,
    is_direct_message: bool,
) -> Result<Option<ResolvedSession>, AppError> {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();

    // Channel link is the source of truth for "is this sender currently bound
    // to a Pierre user". `logout_channel_sender` deletes only the link and
    // retains messaging_sessions/messages for support and audit, so an
    // orphaned session can outlive its link. Checking the link first prevents
    // post-logout messages from leaking into the previously linked user's
    // chat history. Looked up under the BOT tenant — that is where the link
    // lives.
    let channel_link = db
        .get_channel_link(tenant_id, channel_type, sender_id)
        .await?;
    let Some(link) = channel_link else {
        return Ok(None);
    };
    let linked_user_id = link["user_id"]
        .as_str()
        .ok_or_else(|| AppError::internal("Channel link missing user_id"))?
        .to_owned();

    // A DM session belongs to exactly ONE user, so it lives under that user's
    // own tenant — aligning it with the user's activity cache and letting the
    // backfill-completion push find it. A GROUP session is shared by members who
    // may span tenants, and its coaching_group must resolve to ONE row for
    // everyone, so it stays under the channel/bot tenant (unchanged behaviour).
    // get_channel_link above always uses the bot tenant regardless — that is
    // where the link lives.
    let session_tenant = if is_direct_message {
        user_tenant_id
    } else {
        tenant_id
    };

    // Existing session, scoped to this specific chat, looked up under the
    // session tenant chosen above. A user with a Telegram DM AND a Telegram
    // group chat gets two sessions — one per (tenant, channel, user, chat) —
    // because of migration 20260505000001_messaging_sessions_per_chat.
    if let Some(session) = db
        .get_session_by_channel_identity(session_tenant, channel_type, sender_id, chat_ref.chat_id)
        .await?
    {
        return resume_existing_session(
            resources,
            session,
            &linked_user_id,
            session_tenant,
            channel_type,
            chat_ref,
            is_direct_message,
        )
        .await
        .map(Some);
    }

    // No existing session — open a fresh one for the linked user under the
    // session tenant (user's own tenant for DMs, channel tenant for groups).
    open_new_session(
        resources,
        &linked_user_id,
        session_tenant,
        channel_type,
        sender_id,
        chat_ref,
        is_direct_message,
    )
    .await
    .map(Some)
}

/// Resume the per-chat session row returned by
/// `get_session_by_channel_identity`. Self-heals a missing conversation,
/// retrofits the group binding for non-DM chats, and touches the session
/// before returning.
async fn resume_existing_session(
    resources: &ServerContext,
    session: Value,
    linked_user_id: &str,
    tenant_id: TenantId,
    channel_type: &str,
    chat_ref: ChannelChatRef<'_>,
    is_direct_message: bool,
) -> Result<ResolvedSession, AppError> {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let session_id = session["id"]
        .as_str()
        .ok_or_else(|| AppError::internal("Session missing id field"))?
        .to_owned();
    // Routing follows the channel link, not the session row. session.user_id
    // records the original linker (logout retains the session for audit), so
    // a different Pierre user re-linking the same channel sender would
    // otherwise route into the previous user's chat history.
    let session_user_id = session["user_id"].as_str().unwrap_or("");
    if session_user_id != linked_user_id {
        warn!(
            session_id = %session_id,
            session_user_id = %session_user_id,
            linked_user_id = %linked_user_id,
            "Channel link rebound — routing this turn to the currently linked user"
        );
    }
    let user_id = linked_user_id.to_owned();
    let recorded = session["is_direct_message"].as_bool();
    record_session_chat(db, tenant_id, &session_id, recorded, is_direct_message).await;

    // Self-heal: forge a fresh conversation when the stored
    // pierre_conversation_id can't be reused for this turn (NULL, row
    // deleted, owned by a different user post-rebind, etc.). See
    // [`resolve_session_conversation`] for the full case analysis.
    let conversation = resolve_session_conversation(
        resources,
        &session,
        &session_id,
        &user_id,
        tenant_id,
        SessionScope {
            channel_type,
            chat_id: chat_ref.chat_id,
            is_direct_message,
        },
    )
    .await?;

    // Retrofit group_id on conversations that predate the channel binding.
    if !is_direct_message {
        if let Some(chat_id) = chat_ref.chat_id {
            ensure_conversation_group_binding(
                resources,
                tenant_id,
                channel_type,
                chat_id,
                chat_ref.chat_title,
                &user_id,
                &conversation,
            )
            .await;
        }
    }

    // A messaging channel holds ONE long-lived conversation, so an agent the
    // athlete picks after it was opened has to reach the thread they are
    // already in. Bound only at creation, selection appeared to do nothing
    // until `/reset` forged a new conversation — which is why `/reset` looked
    // like the way to change agent, at the cost of the whole history. A DM's
    // thread is the personal one the app shows (carnet#840); every way the
    // athlete picks its agent — `/agent add`, the DM's own choice, "+" with a
    // specialist in the app — moves the selection too, so this follows them.
    rebind_conversation_agent(resources, tenant_id, &user_id, &conversation).await;

    if let Err(e) = db.touch_session(&session_id).await {
        error!(error = %e, session_id = %session_id, "Failed to touch session");
    }

    hydrate_analytics_consent(resources, &user_id).await;

    Ok(ResolvedSession {
        session_id,
        conversation,
        user_id,
    })
}

/// Point the session's conversation at the athlete's currently selected agent.
///
/// Web chat binds an agent per conversation, so it must not be rebound; a
/// messaging channel has no such choice to make — one thread, one selection —
/// and the selection is the athlete's latest word on who they are talking to.
/// On a DM, deselection falls back to the tenant's system agent, the same
/// answer a fresh forge gives, so the thread never returns to having no agent
/// at all; a room row takes the selection alone, as its forge did, because
/// the room's own agent lives on the group.
///
/// Best-effort, like the group retrofit beside it: a lookup failure leaves the
/// existing binding in place rather than dropping the turn. It is logged at
/// WARN because the visible symptom — the previous agent answering — reads to
/// the athlete as the selection being ignored.
pub(super) async fn rebind_conversation_agent(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: &str,
    conversation_id: &str,
) {
    let repos = &resources.common.repos;
    let (current, title, in_room) = match repos
        .chat
        .get_conversation(conversation_id, user_id, tenant_id)
        .await
    {
        Ok(Some(conv)) => (conv.agent_id, conv.title, conv.group_id.is_some()),
        Ok(None) => return,
        Err(e) => {
            warn!(error = %e, conversation_id, "coach rebind: conversation unreadable");
            return;
        }
    };
    let selected = if in_room {
        selected_agent_id(repos, tenant_id, user_id).await
    } else {
        selected_or_system_agent_for(repos, tenant_id, user_id).await
    };
    if current == selected {
        return;
    }

    apply_agent_rebind(
        resources,
        tenant_id,
        user_id,
        conversation_id,
        current.as_deref(),
        selected.as_deref(),
    )
    .await;
    restamp_agent_title(
        resources,
        tenant_id,
        user_id,
        conversation_id,
        &title,
        current.as_deref(),
        selected.as_deref(),
    )
    .await;
}

/// Keep a thread named after the agent it is bound to across a rebind.
///
/// The stored title is what both clients print, and a forged 1:1 thread is
/// titled with its agent's name. A title the athlete typed is left alone; only
/// a title that still reads as the previous agent's name follows the new one.
/// Best-effort like the rebind itself: a lookup failure leaves the old name,
/// which is stale, not wrong.
async fn restamp_agent_title(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: &str,
    conversation_id: &str,
    title: &str,
    previous: Option<&str>,
    selected: Option<&str>,
) {
    let (Some(previous), Some(selected), Ok(user)) = (previous, selected, Uuid::parse_str(user_id))
    else {
        return;
    };
    let repos = &resources.common.repos;
    if agent_title(repos, previous, user, tenant_id)
        .await
        .as_deref()
        != Some(title)
    {
        return;
    }
    let Some(new_title) = agent_title(repos, selected, user, tenant_id).await else {
        return;
    };
    if let Err(e) = repos
        .chat
        .update_conversation_title(conversation_id, user_id, tenant_id, &new_title)
        .await
    {
        warn!(error = %e, conversation_id, "coach rebind: title kept the previous agent's name");
    }
}

/// Write the rebind and record the switch. Split from its caller only because
/// the three outcomes plus their log lines push the combined function past the
/// cognitive-complexity gate.
async fn apply_agent_rebind(
    resources: &ServerContext,
    tenant_id: TenantId,
    user_id: &str,
    conversation_id: &str,
    previous: Option<&str>,
    selected: Option<&str>,
) {
    let written = resources
        .common
        .repos
        .chat
        .set_conversation_agent_id(conversation_id, selected, tenant_id)
        .await;

    match written {
        Ok(true) => {}
        Ok(false) => {
            warn!(conversation_id, "coach rebind: conversation row not found");
            return;
        }
        Err(e) => {
            warn!(error = %e, conversation_id, "coach rebind failed");
            return;
        }
    }

    info!(
        conversation_id,
        previous = previous.unwrap_or("none"),
        selected = selected.unwrap_or("none"),
        "Rebound messaging conversation to the athlete's selected coach"
    );
    if let Some(agent_id) = selected {
        record_rebound_agent_usage(resources, agent_id, user_id, tenant_id).await;
    }
}

/// Best-effort `agent_assignments.use_count++` for a rebound conversation,
/// through the shared recorder that also emits `agent.selected`.
async fn record_rebound_agent_usage(
    resources: &ServerContext,
    agent_id: &str,
    user_id: &str,
    tenant_id: TenantId,
) {
    let Ok(caller) = Uuid::parse_str(user_id) else {
        return;
    };
    if let Err(e) = record_agent_selection(
        resources.common.repos.agents.as_ref(),
        agent_id,
        caller,
        tenant_id,
        AgentSelectionSource::MessagingSession,
    )
    .await
    {
        warn!(error = %e, agent_id, "Failed to record the rebound coach's usage");
    }
}

/// Record on the session whether its chat is a direct message, as the
/// channel reported it on this turn: the one fact that tells a group chat's
/// thread from a DM's when no group is bound to it (carnet#1422). Written
/// only when `recorded`, what the session holds now, differs. A write that
/// fails leaves the record as it was, which the room classifier reads as a
/// room for any thread but the personal one.
async fn record_session_chat(
    db: &dyn MessagingRepository,
    tenant_id: TenantId,
    session_id: &str,
    recorded: Option<bool>,
    is_direct_message: bool,
) {
    if recorded == Some(is_direct_message) {
        return;
    }
    if let Err(e) = db
        .record_session_chat(tenant_id, session_id, is_direct_message)
        .await
    {
        warn!(session_id, error = %e, "the session's chat could not be recorded");
    }
}

/// Open a brand-new session for a linked user. The caller
/// (`resolve_linked_session`) has already verified the channel link exists
/// and passes the linked `user_id` in. For non-DM chats, resolves the
/// channel-bound `coaching_group` and attaches its id to the new
/// conversation so prompt assembly injects group context.
async fn open_new_session(
    resources: &ServerContext,
    linked_user_id: &str,
    tenant_id: TenantId,
    channel_type: &str,
    sender_id: &str,
    chat_ref: ChannelChatRef<'_>,
    is_direct_message: bool,
) -> Result<ResolvedSession, AppError> {
    let db: &dyn MessagingRepository = resources.common.repos.messaging.as_ref();
    let user_id = linked_user_id.to_owned();

    let group_id_opt = resolve_group_for_new_session(
        resources,
        tenant_id,
        channel_type,
        chat_ref,
        is_direct_message,
        &user_id,
    )
    .await;

    let conversation_id = if is_direct_message {
        // A first DM writes into the athlete's personal thread, adopted or
        // forged (carnet#840); the session is created pointing at it below.
        route_dm_into_personal_thread(resources, None, &user_id, tenant_id, None).await?
    } else {
        let title_fallback = fresh_title_fallback(resources, &user_id).await;
        let model = resolve_conversation_model(None, &resources.common.config.llm_chain)?;
        forge_conversation(
            &resources.common.repos,
            ForgeParams {
                id: None,
                user_id: &user_id,
                tenant_id,
                title_fallback: &title_fallback,
                model: &model,
                // A room member's row takes the selection alone, whether or
                // not the group resolved above.
                agent: ForgeAgent::SelectedInRoom,
                group_id: group_id_opt.as_deref(),
                plan_thread: false,
                channel_type,
                selection_source: AgentSelectionSource::MessagingSession,
                guided_flow: false,
                // The platform opens the channel's thread; refusing it at the
                // cap would leave the channel dead.
                quota: SlotQuota::Exempt,
            },
        )
        .await?
    };
    let session_id = Uuid::new_v4().to_string();

    let session_params = CreateSessionParams {
        id: &session_id,
        user_id: &user_id,
        tenant_id,
        channel_type,
        channel_user_id: sender_id,
        channel_conversation_id: chat_ref.chat_id,
        pierre_conversation_id: Some(&conversation_id),
    };
    db.create_session(&session_params).await?;
    record_session_chat(db, tenant_id, &session_id, None, is_direct_message).await;

    info!(
        session_id = %session_id,
        conversation_id = %conversation_id,
        channel_type = %channel_type,
        sender_id = %mask_recipient(sender_id),
        user_id = %user_id,
        group_id = ?group_id_opt,
        "Created messaging session for linked user"
    );

    hydrate_analytics_consent(resources, &user_id).await;

    info!(
        target: "notify",
        event = "messaging.session_started",
        user_id = %user_id,
        tenant_id = %tenant_id,
        channel = %channel_type,
        is_new = true,
        "messaging session started"
    );

    Ok(ResolvedSession {
        session_id,
        conversation: conversation_id,
        user_id,
    })
}

/// Pick the `coaching_groups.id` to attach to a new messaging conversation,
/// or `None` for DMs / when no agent is available to bootstrap the group.
///
/// `chat_ref.chat_title` carries the human-readable group name from the
/// inbound payload (Telegram `chat.title`, Discord `channel.name`). When
/// `None`, the binding helper names the group with the fallback
/// `{channel} group {id}` label, and replaces it once a title arrives.
async fn resolve_group_for_new_session(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel_type: &str,
    chat_ref: ChannelChatRef<'_>,
    is_direct_message: bool,
    user_id: &str,
) -> Option<String> {
    if is_direct_message {
        return None;
    }
    let chat_id = chat_ref.chat_id?;
    let auth = resources.common.repos.auth_repos();
    let agent = resources.common.repos.agent_repos();
    let binding = ChannelChatBinding {
        tenant_id,
        channel_type,
        channel_chat_id: chat_id,
        user_id,
        chat_title: chat_ref.chat_title,
    };
    match resolve_or_create_channel_group(&auth, &agent, resources.group_service(), &binding).await
    {
        Ok(opt) => opt,
        Err(e) => {
            error!(
                error = %e,
                channel_type,
                chat_id,
                "Failed to resolve/create channel-bound coaching_group; conversation will be ungrouped"
            );
            None
        }
    }
}

/// Retrofit `chat_conversations.group_id` for an existing conversation
/// that pre-dates the channel/group binding.
///
/// Only writes if the conversation currently has a NULL `group_id`;
/// failures are logged (not surfaced) so a binding hiccup doesn't block
/// message handling.
async fn ensure_conversation_group_binding(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel_type: &str,
    channel_chat_id: &str,
    chat_title: Option<&str>,
    user_id: &str,
    conversation_id: &str,
) {
    let chat_repo = resources.common.repos.chat.as_ref();
    let Ok(already_bound) =
        conversation_already_bound(chat_repo, conversation_id, user_id, tenant_id).await
    else {
        return;
    };
    if already_bound {
        let binding = ChannelChatBinding {
            tenant_id,
            channel_type,
            channel_chat_id,
            user_id,
            chat_title,
        };
        refresh_bound_group_title(resources, &binding).await;
        return;
    }

    let Some(new_group_id) = resolve_group_for_retrofit(
        resources,
        tenant_id,
        channel_type,
        channel_chat_id,
        user_id,
        chat_title,
    )
    .await
    else {
        return;
    };

    if let Err(e) = chat_repo
        .set_conversation_group_id(conversation_id, Some(&new_group_id), tenant_id)
        .await
    {
        error!(
            error = %e,
            conversation_id,
            group_id = %new_group_id,
            "Failed to set group_id on conversation during retrofit"
        );
    } else {
        info!(
            conversation_id,
            group_id = %new_group_id,
            "Retrofit group_id onto pre-binding conversation"
        );
    }
}

/// Look up the conversation and report whether it already has a `group_id`.
/// Returns `Err(())` on lookup failure (callers swallow the error so the
/// ongoing message turn proceeds).
async fn conversation_already_bound(
    chat_repo: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
) -> Result<bool, ()> {
    match chat_repo
        .get_conversation(conversation_id, user_id, tenant_id)
        .await
    {
        Ok(Some(c)) => Ok(c.group_id.is_some()),
        Ok(None) => {
            warn!(
                conversation_id,
                user_id, "Conversation not found while attempting group retrofit"
            );
            Err(())
        }
        Err(e) => {
            error!(
                error = %e,
                conversation_id,
                "Failed to load conversation for group retrofit"
            );
            Err(())
        }
    }
}

/// Let an already-bound chat's title replace its group's fallback name.
/// Failures are logged, never surfaced: a stale name must not block a message.
async fn refresh_bound_group_title(resources: &ServerContext, binding: &ChannelChatBinding<'_>) {
    if let Err(e) = refresh_channel_group_title(resources.group_service(), binding).await {
        warn!(
            error = %e,
            channel_type = binding.channel_type,
            channel_chat_id = binding.channel_chat_id,
            "Failed to look up the channel group to refresh its title"
        );
    }
}

/// Resolve (or auto-create on first sender) the channel-bound
/// `coaching_groups.id` for a retrofit pass. Logs and returns `None` on
/// failure or when no agent is available to bootstrap the group.
async fn resolve_group_for_retrofit(
    resources: &ServerContext,
    tenant_id: TenantId,
    channel_type: &str,
    channel_chat_id: &str,
    user_id: &str,
    chat_title: Option<&str>,
) -> Option<String> {
    let auth = resources.common.repos.auth_repos();
    let agent = resources.common.repos.agent_repos();
    let binding = ChannelChatBinding {
        tenant_id,
        channel_type,
        channel_chat_id,
        user_id,
        chat_title,
    };
    match resolve_or_create_channel_group(&auth, &agent, resources.group_service(), &binding).await
    {
        Ok(opt) => opt,
        Err(e) => {
            error!(
                error = %e,
                channel_type,
                channel_chat_id,
                "Failed to resolve/create coaching_group during retrofit"
            );
            None
        }
    }
}

/// Whether the bot `tenant_id` runs on `channel_type` has the credentials its
/// link page needs to finish a link ([`can_complete_a_link`]).
///
/// A Slack or Discord bot set from the environment has no client secret, say,
/// so its sender is linked by the emailed code alone. A config that cannot be
/// read, or is not there, is left for the page itself to answer for.
async fn link_can_finish(
    db: &dyn MessagingRepository,
    tenant_id: TenantId,
    channel_type: ChannelType,
) -> bool {
    let channel = channel_type.to_string();
    match db.get_channel_config(tenant_id, &channel).await {
        Ok(Some(config)) if !can_complete_a_link(channel_type, &config) => {
            warn!(%channel, "Unlinked user: this bot lacks the credentials to finish a link with, and no email service sends a code; nobody can link here");
            false
        }
        Ok(_) => true,
        Err(e) => {
            warn!(%channel, error = %e, "Unlinked user: the bot's credentials could not be read; sending the link");
            true
        }
    }
}

/// Create a link state and return a prompt message with a clickable login URL
///
/// A bot whose link page could never finish a link sends no URL: the reply
/// says to ask the deployment's admin instead.
///
/// Generates a 32-character cryptographic code with a 10-minute TTL, stores it
/// in the database, and constructs a message with a clickable URL for the user,
/// in `locale`, the language the channel suggests for them.
///
/// `pub` rather than `pub(super)` so integration tests can assert on the reply a
/// stranger actually receives. The outbound adapters post to hardcoded hosts, so
/// the built [`OutgoingMessage`] is the last point a test can read the text
/// without a network stub — and "what does the bot say to someone who has never
/// used Dravr" is the assertion the onboarding funnel most needs.
pub async fn create_link_and_prompt(
    resources: &ServerContext,
    db: &dyn MessagingRepository,
    tenant_id: TenantId,
    channel_type: ChannelType,
    sender_id: &str,
    sender_name: Option<&str>,
    locale: &str,
) -> OutgoingMessage {
    if !link_can_finish(db, tenant_id, channel_type).await {
        let body = resources
            .mcp
            .messaging_strings_registry
            .get(KEY_LINK_EMAIL_NOT_CONFIGURED, locale);
        emit_unlinked_prompted(tenant_id, channel_type, "no_link");
        return proactive_text(channel_type, sender_id.to_owned(), body);
    }
    emit_unlinked_prompted(tenant_id, channel_type, "link_url");
    let code = generate_link_code();
    let expires_at = Timestamp::now() + Elapsed::minutes(LINK_CODE_TTL_MINUTES);
    let id = Uuid::new_v4().to_string();
    let channel_str = channel_type.to_string();

    let params = CreateLinkStateParams {
        id: &id,
        tenant_id,
        user_id: None,
        channel_type: &channel_str,
        code: &code,
        method: "channel_initiated",
        channel_user_id: Some(sender_id),
        sender_name,
        expires_at: &expires_at.to_rfc3339(),
    };

    if let Err(e) = db.create_link_state(&params).await {
        error!(error = %e, "Failed to create link state for unlinked user");
        let body = resources
            .mcp
            .messaging_strings_registry
            .get(KEY_LINK_FALLBACK_PROMPT, locale);
        return proactive_text(channel_type, sender_id.to_owned(), body);
    }

    let link_url = format!(
        "{}/messaging/link/{code}",
        resources.common.config.base_url.trim_end_matches('/')
    );

    let template = resources
        .mcp
        .messaging_strings_registry
        .get(KEY_LINK_INITIAL_PROMPT, locale);
    let body = format_template(&template, &[&link_url]);

    proactive_text(channel_type, sender_id.to_owned(), body)
}
