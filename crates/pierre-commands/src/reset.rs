// ABOUTME: Handler for /reset (/nouveau, /new) — rotate the athlete onto a fresh conversation, or divide their personal thread
// ABOUTME: One implementation for every surface: a messaging channel repoints its session, the app follows the id or re-reads the thread

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    KEY_NEW_CONVERSATION_TITLE_PREFIX, KEY_RESET_CONFIRM, KEY_RESET_WALK_INTERRUPTED,
};
use pierre_core::errors::AppError;
use pierre_core::models::{ConversationRecord, OnboardingState, CHANNEL_TYPE_API};
use pierre_services::agent_selection::AgentSelectionSource;
use pierre_services::conversation_forge::{
    conversation_cap_reply, dated_title, forge_conversation, repoint_messaging_session, ForgeAgent,
    ForgeParams, SlotQuota,
};
use pierre_services::personal_thread::{open_topic, TopicOpening};
use tracing::{info, warn};

use crate::{CommandHandler, PlatformCommandContext};

/// Handler for `/reset` — abandon the current thread and continue on a fresh
/// one.
///
/// A long or derailed conversation is the athlete's to end, on whichever
/// surface they are on. The previous thread is left intact and archived: it
/// stays readable, stops counting against `max_active_conversations`, and
/// what changes is where the next turn is written.
///
/// The rotation is the same everywhere, because a conversation is the same
/// everywhere. What differs is who has to be told: a messaging channel keeps
/// its own pointer at the conversation it writes into, so that pointer moves
/// here; the in-app clients hold theirs in the UI, so the id is handed back on
/// the turn and they open it.
///
/// The athlete's personal thread is never left, nor is a coach's thread bound
/// to one athlete: a reset there opens a new topic inside it instead (see
/// [`open_thread_topic`]), and nothing is archived or forged.
#[derive(Debug)]
pub struct ResetHandler;

#[async_trait]
impl CommandHandler for ResetHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();
        let user_id = ctx.user_id.to_string();
        let repos = ctx.ctx.repos();

        let previous_id = ctx.conversation_id.as_deref().ok_or_else(|| {
            AppError::invalid_input("/reset needs a conversation to rotate away from")
        })?;
        let previous = repos
            .chat
            .get_conversation(previous_id, &user_id, ctx.conversation_tenant_id)
            .await?
            .ok_or_else(|| AppError::not_found(format!("Conversation {previous_id}")))?;

        // The personal thread is never left: a reset there opens a new topic
        // inside it, and the model starts over from the divider (carnet#840).
        // Nor is a coach's thread bound to one athlete: it is the one thread
        // about that athlete, and a fresh thread would be bound to no one
        // (carnet#1070).
        if previous.personal || previous.subject_user_id.is_some() {
            return open_thread_topic(ctx, &previous, &user_id).await;
        }

        // Read before forging: the fresh row's onboarding_state is NULL, so
        // asking afterwards always answers "no walk" and the athlete is never
        // told the seventh question is not coming.
        let interrupted_walk =
            OnboardingState::from_column(previous.onboarding_state.as_deref()).is_some();

        // The fresh thread names itself after its room or its agent, like
        // every forged thread; the dated stamp only when it has neither.
        // Carrying the old title forward left the list with rows an athlete
        // could not tell apart.
        let in_app = matches!(ctx.channel_type.as_str(), "web" | "mobile");
        // A thread a messaging chat writes into is forged on that chat's
        // channel through a reset typed anywhere, the app included: the fresh
        // row is the chat's next thread, and a row stamped "web" reads as the
        // athlete's own in-app thread, the kind Home adopts as personal
        // (carnet#1422). A session lookup that fails keeps the old row's.
        let channel_type = match repos
            .messaging
            .get_session_by_pierre_conversation_id(ctx.conversation_tenant_id, previous_id)
            .await
        {
            Ok(Some(session)) => session["channel_type"]
                .as_str()
                .unwrap_or(&previous.channel_type)
                .to_owned(),
            // A thread an API key opened stays the key's through a reset:
            // forged on the surface's "web", the key would be refused its own
            // next thread (carnet#1966).
            Ok(None) if previous.channel_type == CHANNEL_TYPE_API => previous.channel_type.clone(),
            Ok(None) => ctx.channel_type.clone(),
            Err(e) => {
                warn!(error = %e, "Reset command: the thread's messaging session could not be read");
                previous.channel_type.clone()
            }
        };
        let timezone = repos
            .users
            .get_global(ctx.user_id)
            .await
            .ok()
            .flatten()
            .and_then(|user| user.timezone);
        let title_fallback = dated_title(
            &reg.render(KEY_NEW_CONVERSATION_TITLE_PREFIX, locale, &[]),
            locale,
            timezone.as_deref(),
            Timestamp::now(),
        );

        // A reset is a swap: the thread being left is archived and stops
        // holding a quota slot, the fresh one takes it. Archiving first is
        // what lets an athlete at the cap reset at all. Only a row the athlete
        // owns and has not archived yet frees anything — a room thread someone
        // else opened, or one already retired, leaves the count unchanged.
        let released = repos
            .chat
            .archive_conversation(previous_id, &user_id, ctx.conversation_tenant_id)
            .await?;

        // The fresh thread is created under the cap, in the same locked
        // transaction that counts the slots — the "+" button's rule. The
        // athlete still asks for one more thread than the swap frees when the
        // previous one held no slot, or when the cap was lowered below what
        // they own.
        let forged = forge_conversation(
            repos,
            ForgeParams {
                id: None,
                user_id: &user_id,
                // The thread's tenant, not the caller's: a shared room files
                // its rows under the channel's tenant, and forging under the
                // caller's would leave every later turn reading an empty
                // thread.
                tenant_id: ctx.conversation_tenant_id,
                title_fallback: &title_fallback,
                model: &previous.model,
                // The thread being replaced already names the agent the
                // athlete was talking to; a reset changes the thread, not who
                // they train with. A participant resetting a thread someone
                // else opened keeps its agent only when they may bind it: the
                // fresh thread is their own. A room's fresh row otherwise
                // follows its group.
                agent: ForgeAgent::Explicit(previous.agent_id.as_deref()),
                group_id: previous.group_id.as_deref(),
                plan_thread: false,
                channel_type: &channel_type,
                selection_source: if in_app {
                    AgentSelectionSource::ChatConversation
                } else {
                    AgentSelectionSource::MessagingSession
                },
                guided_flow: ctx.is_direct_message,
                quota: SlotQuota::Capped(ctx.ctx.admin_config().as_deref()),
            },
        )
        .await;
        let new_id = match forged {
            Ok(id) => id,
            Err(e) => {
                // No fresh thread exists, so the athlete is still on the old
                // one and it holds its slot again.
                restore_previous(ctx, previous_id, &user_id, released).await;
                // A refusal at the cap carries the cap it applied; the athlete
                // hears that number in their own language, never the error's
                // wire text.
                return conversation_cap_reply(&e, reg, locale)
                    .map(CommandResponse::text)
                    .ok_or(e);
            }
        };

        // On a messaging channel this is what makes the rotation stick. In the
        // app there is no session and it finds nothing, which is the correct
        // answer rather than a failure.
        match repoint_messaging_session(repos, ctx.conversation_tenant_id, previous_id, &new_id)
            .await
        {
            Ok(repointed) => info!(
                user_id = %ctx.user_id,
                channel = %ctx.channel_type,
                previous_conversation_id = previous_id,
                conversation_id = %new_id,
                repointed,
                interrupted_walk,
                "Reset command: rotated the athlete onto a fresh conversation"
            ),
            Err(e) => {
                // The fresh conversation exists and the athlete is about to be
                // told so; a channel still writing to the old thread would
                // make that a lie.
                warn!(error = %e, previous_conversation_id = previous_id, "Reset command: the messaging session could not be repointed");
                // The channel still writes to the old thread, so the fresh one
                // is an orphan nobody will reach: remove it, best-effort, and
                // the old thread is the athlete's active one again.
                discard_forged(ctx, &new_id, &user_id).await;
                restore_previous(ctx, previous_id, &user_id, released).await;
                return Err(e);
            }
        }

        ctx.rotation.record(new_id);

        Ok(reset_confirmation(ctx, interrupted_walk))
    }
}

/// What `/reset` answers once the athlete starts over: the confirmation, and
/// the note that the walk in progress ended when one did.
fn reset_confirmation(ctx: &PlatformCommandContext, interrupted_walk: bool) -> CommandResponse {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = ctx.locale.as_str();
    let confirm = reg.render(KEY_RESET_CONFIRM, locale, &[]);
    let body = if interrupted_walk {
        format!(
            "{confirm}{}",
            reg.render(KEY_RESET_WALK_INTERRUPTED, locale, &[])
        )
    } else {
        confirm
    };
    // Rich, because the interrupted-walk note names `/pillars` as code.
    CommandResponse::rich_text(body)
}

/// `/reset` in the athlete's personal thread, or in a coach's thread bound to
/// one athlete: a divider, not a new thread.
///
/// The thread stays the one Home opens and the coach posts into, or the one
/// thread about that athlete; what resets is what the model reads, and the
/// walk in progress, as a fresh thread would reset them. Nothing is archived
/// and no cap applies — no thread is created. The guided walk restarts only
/// in the personal thread: in a thread about an athlete it would walk the
/// coach through their own profile. The surface is told through
/// [`ConversationRotation::record_topic`], and the agent welcomes the new
/// topic the way it welcomes a rotated-to thread.
///
/// [`ConversationRotation::record_topic`]: crate::ConversationRotation::record_topic
async fn open_thread_topic(
    ctx: &PlatformCommandContext,
    thread: &ConversationRecord,
    user_id: &str,
) -> Result<CommandResponse, AppError> {
    let topic = open_topic(
        ctx.ctx.repos(),
        thread,
        user_id,
        ctx.conversation_tenant_id,
        TopicOpening {
            agent_id: None,
            guided_flow: thread.personal && ctx.is_direct_message,
        },
    )
    .await?;
    // A topic nobody had spoken in yet wrote no divider: the athlete was
    // already at a fresh start, and there is nothing new to draw.
    if let Some(divider) = topic.divider {
        ctx.rotation.record_topic(divider.id);
    }
    Ok(reset_confirmation(ctx, topic.interrupted_walk))
}

/// Put the thread a failed `/reset` archived back in the active set.
///
/// The session was never repointed, so the athlete is still on it and it
/// holds a slot again — always, without consulting the cap. Availability wins
/// here: a messaging-only athlete has no sidebar and no other thread, so an
/// old thread left archived would refuse their every next message. The slot
/// it takes is normally the one this reset freed moments earlier; a create
/// that raced into the window between the archive and this restore can leave
/// the athlete one conversation over the cap until they next delete one, and
/// that is chosen over locking them out. `released` is what
/// `ChatRepository::archive_conversation` answered: `false` means the reset
/// archived nothing and there is nothing to restore.
///
/// Best-effort: the caller is already returning the reset's real outcome — a
/// refusal at the cap, or the error that stopped it — and a failed restore
/// must not replace it. It is logged instead; the thread stays readable and
/// the athlete's next turn in it reactivates it under the cap.
async fn restore_previous(
    ctx: &PlatformCommandContext,
    previous_id: &str,
    user_id: &str,
    released: bool,
) {
    if !released {
        return;
    }
    if let Err(e) = ctx
        .ctx
        .repos()
        .chat
        .reactivate_conversation(previous_id, user_id, ctx.conversation_tenant_id, None)
        .await
    {
        warn!(
            error = %e,
            previous_conversation_id = previous_id,
            "Reset command: the thread a failed reset archived could not be restored"
        );
    }
}

/// Delete the thread a failed `/reset` forged before the rotation stuck.
///
/// Nobody was moved onto it, so it holds nothing but what the forge wrote —
/// at most the guided-walk opener — and keeping it would leave the athlete
/// owning a thread they never reached. Best-effort for the same reason as
/// [`restore_previous`]: logged, never returned.
async fn discard_forged(ctx: &PlatformCommandContext, forged_id: &str, user_id: &str) {
    if let Err(e) = ctx
        .ctx
        .repos()
        .chat
        .delete_conversation(forged_id, user_id, ctx.conversation_tenant_id)
        .await
    {
        warn!(
            error = %e,
            conversation_id = forged_id,
            "Reset command: the thread a failed reset forged could not be removed"
        );
    }
}
