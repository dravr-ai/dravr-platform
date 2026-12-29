// ABOUTME: Handlers for /api/chat/personal — the caller's one personal thread, and the topics onboarding and a first chat open in it
// ABOUTME: Resolved on the server (carnet#840): Home opens the thread it names; a later new chat is its own conversation (carnet#1473)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use pierre_core::errors::AppError;
use pierre_core::models::{ConversationRecord, TenantId};
use pierre_middleware::AuthenticatedUser;
use pierre_services::agents::localized_name;
use pierre_services::answering_agent::answering_agent;
use pierre_services::locale::resolve_user_locale;
use pierre_services::personal_thread::{
    find_personal_thread, open_topic, resolve_personal_thread, PersonalForge, TopicOpening,
};
use pierre_tool_runtime::derived_content;
use tracing::warn;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::conversation_title::fresh_title_fallback;

use super::common::{conversation_response, get_tenant_id, served_outside};
use super::conversations::post_welcome_best_effort;
use super::dto::{OpenTopicRequest, OpenTopicResponse, PersonalThreadResponse};
use super::send_message::client_surface;
use super::turn_response::message_response;

/// The caller's personal thread: the designated one, else their newest
/// in-app thread of their own, adopted now.
///
/// `conversation` is `null` for an athlete who has none yet. No thread is
/// forged for a look: Home opens on its empty pane, and the first thing the
/// athlete starts there — a new chat, a starter — opens the thread. A thread
/// adopted with turns in it gets its divider row on this call (see
/// [`find_personal_thread`]).
///
/// First-party only (carnet#1966): the personal thread is an in-app thread
/// whose replies an in-app turn built from the agent's memory (T3), and an
/// outside client uses only threads it opened itself. Refused before the
/// lookup, so an outside client never adopts a thread nor writes its divider.
pub(super) async fn get_personal_thread(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    if served_outside(&auth) {
        return Err(derived_content::withheld_thread_refusal());
    }
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    let conversation = find_personal_thread(
        &resources.common.repos,
        &auth.user_id.to_string(),
        tenant_id,
    )
    .await?;
    let response = match conversation {
        Some(conv) => PersonalThreadResponse {
            agent_title: leading_agent_title(&resources, &conv, auth.user_id, tenant_id).await,
            conversation: Some(conversation_response(&resources, conv).await),
        },
        None => PersonalThreadResponse {
            conversation: None,
            agent_title: None,
        },
    };
    Ok((StatusCode::OK, Json(response)).into_response())
}

/// The title, in `user_id`'s language, of the agent that answers in their
/// personal `thread` ([`answering_agent`]). `None` when nobody does, and when
/// the agent cannot be read: the thread still opens, its header names no one.
async fn leading_agent_title(
    resources: &ServerContext,
    thread: &ConversationRecord,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Option<String> {
    let repos = &resources.common.repos;
    let agent = answering_agent(repos, thread, &user_id.to_string(), tenant_id)
        .await
        .inspect_err(|e| warn!(error = %e, conversation_id = %thread.id, "Personal thread: its agent is unreadable"))
        .ok()??;
    let locale = resolve_user_locale(repos.users.as_ref(), user_id).await;
    Some(localized_name(repos.agents.as_ref(), agent, &locale).await)
}

/// Open a new topic in the caller's personal thread — onboarding's Start, and
/// a new chat for an athlete who has no personal thread yet. A new chat for
/// one who has it is `POST /api/chat/conversations` instead (carnet#1473).
///
/// A divider row, after which the model reads the thread afresh; the thread
/// is rebound to the agent the request names, when it names one, and that
/// agent's welcome opens the topic unless the athlete is about to speak
/// first. An athlete with no thread yet gets one, opened the way a new chat
/// opens a thread: bound to their agent, with no guided walk. No cap applies.
///
/// First-party only (carnet#1966), as [`get_personal_thread`]: an outside
/// client neither forges, rebinds nor writes in the personal thread.
pub(super) async fn open_personal_topic(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    headers: HeaderMap,
    Json(request): Json<OpenTopicRequest>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    if served_outside(&auth) {
        return Err(derived_content::withheld_thread_refusal());
    }
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    let user = auth.user_id.to_string();
    let title_fallback = fresh_title_fallback(&resources, &user).await;
    let thread = resolve_personal_thread(
        &resources.common.repos,
        &user,
        tenant_id,
        PersonalForge {
            title_fallback: &title_fallback,
            guided_flow: false,
            llm_chain: &resources.common.config.llm_chain,
        },
    )
    .await?
    .conversation;

    let topic = open_topic(
        &resources.common.repos,
        &thread,
        &user,
        tenant_id,
        TopicOpening {
            agent_id: request.agent_id.as_deref(),
            // A new chat never started a walk; it was a blank thread with its agent.
            guided_flow: false,
        },
    )
    .await?;

    // The thread as it stands now: the topic may have rebound its agent. A
    // thread forged for this topic is welcomed here, once, by that agent.
    let thread = resources
        .common
        .repos
        .chat
        .get_conversation(&thread.id, &user, tenant_id)
        .await?
        .ok_or_else(|| AppError::internal("personal thread unreadable after opening a topic"))?;
    if !request.athlete_speaks_first {
        if let Some(agent_id) = thread.agent_id.as_deref() {
            post_welcome_best_effort(
                &resources,
                &thread,
                agent_id,
                auth.user_id,
                tenant_id,
                client_surface(&headers),
            )
            .await;
        }
    }

    let response = OpenTopicResponse {
        conversation: conversation_response(&resources, thread).await,
        divider: topic.divider.map(message_response),
    };
    Ok((StatusCode::CREATED, Json(response)).into_response())
}

/// Open the caller's personal thread with the welcome of the lead the
/// onboarding team step named (carnet#1099): the first-run Meet your team
/// turn, posted on Skip as on Start so every surface lands on it.
///
/// Forges the thread when there is none yet, bound to the athlete's
/// selection with no guided walk, as a first chat opens one. Posts only when the
/// thread answers with `lead` — a thread the athlete had pointed elsewhere
/// keeps its own agent — and the introduction ledger makes it once per
/// topic, so the topic Start opens next finds it already welcomed.
/// Best-effort: the step is the athlete's answer, and a welcome that cannot
/// be written is logged.
pub(crate) async fn welcome_onboarding_lead(
    resources: &ServerContext,
    headers: &HeaderMap,
    user_id: Uuid,
    tenant_id: TenantId,
    lead: &str,
) {
    let user = user_id.to_string();
    let title_fallback = fresh_title_fallback(resources, &user).await;
    let forge = PersonalForge {
        title_fallback: &title_fallback,
        guided_flow: false,
        llm_chain: &resources.common.config.llm_chain,
    };
    let thread = match resolve_personal_thread(&resources.common.repos, &user, tenant_id, forge)
        .await
    {
        Ok(thread) => thread.conversation,
        Err(e) => {
            tracing::warn!(error = %e, "onboarding lead: the personal thread could not be resolved; no welcome");
            return;
        }
    };
    if thread.agent_id.as_deref() == Some(lead) {
        post_welcome_best_effort(
            resources,
            &thread,
            lead,
            user_id,
            tenant_id,
            client_surface(headers),
        )
        .await;
    }
}
