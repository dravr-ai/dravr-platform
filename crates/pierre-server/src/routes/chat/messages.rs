// ABOUTME: GET /api/chat/conversations/{id}/messages and /topics — a thread read in windows from the newest back, and its topics
// ABOUTME: Participant-gated; the personal thread never rotates, so neither read serves it whole (carnet#840)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Reading a thread.
//!
//! The athlete's personal thread is one conversation for good: "+" and
//! `/reset` open topics inside it rather than new threads, and the messaging
//! DM writes into it too. Served whole, it would grow without bound, so the
//! transcript comes in windows: the newest by default — what a client gets
//! without asking for anything else — and the window before a row the client
//! already holds when it scrolls back. History lists the thread's topics, each
//! titled with the athlete's first words in it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;

use crate::mcp::resources::ServerContext;
use crate::services::turn_runner::turn_watchdog;
use crate::services::visual_attribution::reply_attribution;
use dravr_tronc::dates::Timestamp;
use pierre_chat_pipeline::thread_title::preview_text;
use pierre_chat_pipeline::turn_stop::{awaiting_question, recent_rows};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Agent, AnsweredBy, ConversationRecord, MessageRecord, TenantId};
use pierre_core::uuid_utils;
use pierre_database::repositories::{ChatRepository, ReadableReads};
use pierre_database::RepositoryRegistry;
use pierre_middleware::AuthenticatedUser;
use pierre_providers::ai_scope;
use pierre_services::locale::resolve_user_locale;
use pierre_services::transcript_reading::{screen_reads, TranscriptRoom};
use pierre_tool_runtime::derived_content;
use tracing::warn;
use uuid::Uuid;

use super::common::{
    conversation_not_found, get_tenant_id, refuse_foreign_thread, refuse_unshared_subject,
};
use super::dto::{
    resolve_stored_blocks, AwaitingReply, CheckInCardResponse, MessageFeedbackEntry,
    MessageResponse, MessagesListResponse, TopicResponse, TopicsListResponse,
};
#[cfg(feature = "client-notifications")]
use super::read_marker::clear_thread_notifications;
use super::room_quote::quote_reading;

/// Messages served when the caller names no window size.
const DEFAULT_MESSAGE_LIMIT: i64 = 100;

/// Upper bound on one window.
const MAX_MESSAGE_LIMIT: i64 = 200;

/// Most topics one History list reads.
const MAX_TOPICS: i64 = 200;

/// Query parameters for a window of the transcript.
#[derive(Debug, Deserialize)]
pub(super) struct MessagesQuery {
    /// Messages to return (clamped to `1..=200`; 100 when absent).
    #[serde(default)]
    pub limit: Option<i64>,
    /// Id of the oldest message the caller already holds: the window then
    /// holds the messages before it. Absent for the newest window.
    #[serde(default)]
    pub before: Option<String>,
    /// A read that does not count as the athlete reading: a client polling
    /// while its thread is off screen (a hidden tab) sets it, so the read
    /// marker stays put and a reply they missed still badges the thread.
    #[serde(default)]
    pub peek: bool,
}

/// Read one window of a conversation's messages, as a participant.
///
/// Reading the newest window is reading the thread: the caller's read marker
/// advances to the newest turn, so the list row's unread badge clears on the
/// next list. An older window moves nothing, and neither does a `peek`: a
/// poll from a client whose thread is off screen. The marker write is
/// best-effort — the rows are what the caller asked for, and a marker that
/// failed to move costs one spurious badge, not the transcript.
pub(super) async fn get_messages(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(conversation_id): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    let user_id_str = auth.user_id.to_string();
    let chat = resources.common.repos.chat.as_ref();

    // Verify the caller participates in this conversation
    let conversation = chat
        .get_conversation(&conversation_id, &user_id_str, tenant_id)
        .await?
        .ok_or_else(conversation_not_found)?;
    refuse_unshared_subject(&resources, &auth, &conversation).await?;

    // A thread opened from a first-party-only activity is about it
    // throughout (carnet#769).
    derived_content::refuse_withheld_thread(resources.as_ref(), &tenant_id, &conversation_id)
        .await?;
    // An API key reads only a thread it opened itself: any other may hold
    // replies built from the agent's memory, which never reaches an outside
    // app (carnet#1966).
    refuse_foreign_thread(&auth, &conversation)?;

    let limit = query
        .limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .clamp(1, MAX_MESSAGE_LIMIT);
    let before = query.before.as_deref().filter(|id| !id.is_empty());
    // A row carrying a read the caller may not read is not served, nor any
    // row after it in its topic, which restates it: the one rule, for this
    // reader (carnet#1422, carnet#1511 call 19). A participant added to a
    // coach's thread reads none of what the coach read through the coach's
    // view of another member there.
    let readable = screen_reads(
        &resources.common.repos,
        TranscriptRoom::of(&conversation),
        auth.user_id,
        tenant_id,
    )
    .await?;
    let page = chat
        .get_message_page(
            &conversation_id,
            &user_id_str,
            tenant_id,
            before,
            limit,
            ReadableReads {
                keys: &readable,
                author: Some(auth.user_id),
            },
        )
        .await?;
    let mut messages = page.messages;
    // A row derived from first-party-only data is withheld from an external
    // caller; the rest of the window is served (carnet#769).
    ai_scope::retain_admitted(&mut messages, |m| m.transport_policy);

    // The stored locale rather than a per-turn detection: a chart written three
    // weeks ago should not relabel its axis because the athlete's last message
    // happened to be in another language.
    let locale = resolve_user_locale(resources.common.repos.users.as_ref(), auth.user_id).await;
    // A quoted athlete's words show only while the room would show them to
    // the caller (carnet#1249).
    let quotes = quote_reading(&resources.common.repos, &conversation, auth.user_id).await;

    let answering_titles = answering_agent_titles(
        &resources.common.repos,
        tenant_id,
        &conversation,
        &locale,
        &messages,
    )
    .await;
    let coach_told = check_in_cards_told(&resources.common.repos, &conversation, &messages).await;

    let registry = &resources.mcp.messaging_strings_registry;
    let messages_list: Vec<MessageResponse> = messages
        .into_iter()
        .map(|m| {
            let attribution = reply_attribution(registry, &m.content);
            let blocks = resolve_stored_blocks(
                m.content_blocks.as_deref(),
                registry,
                &locale,
                attribution.as_deref(),
            );
            let quote = quotes.quote_of(&m);
            let check_in = m.check_in_card().map(|card| CheckInCardResponse {
                coach_alerted: coach_told.contains(&m.id),
                card,
            });
            MessageResponse {
                id: m.id,
                role: m.role,
                content: m.content,
                token_count: m.token_count,
                scene_blocks: blocks.scene_blocks,
                finish_reason: m.finish_reason,
                actions: blocks.actions,
                envelope_notice: blocks.envelope_notice,
                ai_consent: blocks.ai_consent,
                channel_type: m.channel_type,
                quote,
                check_in,
                created_at: m.created_at,
                turn_attempted_write: m.turn_attempted_write,
                answered_by_title: m
                    .answered_by
                    .as_ref()
                    .and_then(|answered| answering_titles.get(&answering_key(answered)).cloned()),
                answered_by: m.answered_by.map(|answered| answered.agent_id),
            }
        })
        .collect();

    if before.is_none() && !query.peek {
        mark_read(chat, &conversation_id, &user_id_str, tenant_id).await;
        #[cfg(feature = "client-notifications")]
        clear_thread_notifications(&resources, auth.user_id, tenant_id, &conversation_id).await;
    }

    // The caller's own thumbs up/down feedback for this conversation, so the
    // client re-renders the rating state (and any saved reason) after a reload.
    let feedback: Vec<MessageFeedbackEntry> = chat
        .get_conversation_feedback(&conversation_id, &user_id_str, tenant_id)
        .await?
        .into_iter()
        .map(|f| MessageFeedbackEntry {
            message_id: f.message_id,
            rating: f.rating,
            comment: f.comment,
        })
        .collect();

    let awaiting_reply = awaiting_reply(
        &resources,
        chat,
        &conversation_id,
        &user_id_str,
        tenant_id,
        before,
    )
    .await?;

    let response = MessagesListResponse {
        messages: messages_list,
        feedback,
        has_more: page.has_more,
        awaiting_reply,
    };

    Ok((StatusCode::OK, Json(response)).into_response())
}

/// Advance the caller's read marker to the thread's newest turn, logging a
/// marker that did not move: best-effort, as [`get_messages`] says.
async fn mark_read(
    chat: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
) {
    match chat
        .mark_conversation_read(conversation_id, user_id, tenant_id, None)
        .await
    {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            conversation_id = %conversation_id,
            "read marker did not advance for a participant who just read the thread"
        ),
        Err(e) => tracing::warn!(
            conversation_id = %conversation_id,
            error = %e,
            "read marker could not advance after the thread was read"
        ),
    }
}

/// The caller's question a turn is still working on, if any.
///
/// Only the newest window (`before` absent) says whether a reply is coming:
/// an older one is history the client scrolled back to, and answers `None`.
///
/// Read from the same tail of the conversation `POST …/stop` reads, not from
/// the window being served — a window of one row may not reach the question —
/// so a client told a reply is coming can always stop that turn, and the two
/// never disagree about which question is open. Only the caller's own question
/// counts: in a shared conversation, another participant's running turn is
/// theirs to wait on.
///
/// Aged against the turn watchdog ([`turn_watchdog`]), the one figure the
/// server names as the longest a healthy turn can run. An in-app turn is not
/// cut at it — only the messaging path enforces it — but nothing a live turn
/// waits on lasts longer, so an unanswered question past it is a turn that died
/// without writing a row, and reporting it would keep a client waiting on
/// nothing.
async fn awaiting_reply(
    resources: &ServerContext,
    chat: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    before: Option<&str>,
) -> Result<Option<AwaitingReply>, AppError> {
    if before.is_some() {
        return Ok(None);
    }
    let rows = recent_rows(chat, conversation_id, user_id, tenant_id).await?;
    let ceiling = turn_watchdog(&resources.common.config.timeouts);
    Ok(
        awaiting_question(&rows, user_id, Timestamp::now(), ceiling).map(|question| {
            AwaitingReply {
                question_id: question.id.clone(),
                asked_at: question.created_at.clone(),
            }
        }),
    )
}

/// List a conversation's topics, newest first, as a participant: one per
/// divider, plus the thread's opening.
///
/// History draws them as the stretches of the personal thread, each titled
/// with the athlete's first words in it.
///
/// An outside client lists only a thread it opened (carnet#1966): a topic is
/// titled with the athlete's words in a thread the agent's memory built.
pub(super) async fn list_topics(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(conversation_id): Path<String>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    let user_id_str = auth.user_id.to_string();
    let chat = resources.common.repos.chat.as_ref();

    let conversation = chat
        .get_conversation(&conversation_id, &user_id_str, tenant_id)
        .await?
        .ok_or_else(conversation_not_found)?;
    refuse_unshared_subject(&resources, &auth, &conversation).await?;
    refuse_foreign_thread(&auth, &conversation)?;
    derived_content::refuse_withheld_thread(resources.as_ref(), &tenant_id, &conversation_id)
        .await?;

    let topics = chat
        .list_topics(&conversation_id, &user_id_str, tenant_id, MAX_TOPICS)
        .await?
        .into_iter()
        .map(|topic| TopicResponse {
            divider_id: topic.divider_id,
            started_at: topic.started_at,
            // The athlete's own words, so nothing first-party-only titles a
            // topic; laid out as one plain line, like a list row's preview.
            title: topic
                .first_words
                .map(|words| preview_text(&words))
                .filter(|title| !title.is_empty()),
        })
        .collect();

    Ok((StatusCode::OK, Json(TopicsListResponse { topics })).into_response())
}

/// The ids of the rows in `messages` whose check-in card stands for an answer
/// the athlete's human coach was told of (carnet#1855).
///
/// Read from the answer when the rows are served, as an answering agent's
/// title is: the card is posted before the coach is alerted, so the row
/// cannot carry it. The card is posted into its athlete's own thread, so the
/// answer is looked up as the thread owner's, in the thread's tenant, and it
/// counts only for the row it records as its card. A card whose answer
/// cannot be read reads as not told, and is logged.
async fn check_in_cards_told(
    repos: &RepositoryRegistry,
    conversation: &ConversationRecord,
    messages: &[MessageRecord],
) -> HashSet<String> {
    let mut told = HashSet::new();
    let cards: Vec<(&str, String)> = messages
        .iter()
        .filter_map(|m| {
            m.check_in_card()
                .map(|card| (m.id.as_str(), card.answer_id))
        })
        .collect();
    if cards.is_empty() {
        return told;
    }
    let (Ok(owner), Ok(tenant)) = (
        uuid_utils::parse_uuid(&conversation.user_id),
        TenantId::parse_str(&conversation.tenant_id),
    ) else {
        warn!(conversation_id = %conversation.id, "check-in cards: the thread's owner or tenant does not parse; none reads as told");
        return told;
    };
    for (row_id, answer_id) in cards {
        if check_in_card_told(repos, tenant, owner, row_id, &answer_id).await {
            told.insert(row_id.to_owned());
        }
    }
    told
}

/// Whether the human coach was told of `owner`'s answer `answer_id`, as the
/// card on row `row_id` shows it: the answer is stamped as told and records
/// this row as its card. An answer id that does not parse, or an answer that
/// cannot be read, reads as not told, and is logged.
async fn check_in_card_told(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    owner: Uuid,
    row_id: &str,
    answer_id: &str,
) -> bool {
    let Ok(answer) = uuid_utils::parse_uuid(answer_id) else {
        warn!(
            message_id = row_id,
            "check-in card names an answer id that does not parse"
        );
        return false;
    };
    match repos.check_in_answers.answer(tenant, owner, answer).await {
        Ok(found) => found.is_some_and(|stored| {
            stored.coach_alerted_at.is_some() && stored.message_id.as_deref() == Some(row_id)
        }),
        Err(e) => {
            warn!(error = %e, message_id = row_id, "check-in card's answer unreadable; read as not told");
            false
        }
    }
}

/// An answering agent as a row names it: its id and the tenant it was
/// resolved in. Two rows naming one agent in different tenants are two keys.
type AnsweringKey = (String, Option<String>);

fn answering_key(answered: &AnsweredBy) -> AnsweringKey {
    (answered.agent_id.clone(), answered.tenant_id.clone())
}

/// The title, in `locale`, of each agent the assistant rows of `messages`
/// name as having answered (carnet#1836), keyed by [`answering_key`].
///
/// Read when the rows are served rather than stored with them, so a rename
/// or a translation reaches old replies. An agent that cannot be read has no
/// entry, and its rows are headed with the thread's agent.
///
/// An agent is read where the pipeline resolved it when it answered, which
/// the row records: tenant-scoped, never past the tenant line the live turn
/// stayed behind. A row without a tenant, and an agent not held in the
/// tenant it records, fall back to the reader's tenant, then for a group room
/// to the group's own agent, which lives in its owner's tenant (carnet#1909).
pub(super) async fn answering_agent_titles(
    repos: &RepositoryRegistry,
    reader_tenant: TenantId,
    conversation: &ConversationRecord,
    locale: &str,
    messages: &[MessageRecord],
) -> HashMap<AnsweringKey, String> {
    let keys: BTreeSet<AnsweringKey> = messages
        .iter()
        .filter_map(|m| m.answered_by.as_ref().map(answering_key))
        .collect();
    let mut titles = HashMap::with_capacity(keys.len());
    for key in keys {
        let (id, row_tenant) = &key;
        let row_tenant = row_tenant
            .as_deref()
            .and_then(|tenant| TenantId::parse_str(tenant).ok());
        let agent = match readable_answering_agent(
            repos,
            id,
            reader_tenant,
            row_tenant,
            conversation.group_id.as_deref(),
        )
        .await
        {
            Ok(Some(agent)) => agent,
            Ok(None) => continue,
            Err(e) => {
                warn!(error = %e, agent_id = id, "answering agent unreadable for its title");
                continue;
            }
        };
        let mut agents = [agent];
        if let Err(e) = repos.agents.translate_agents(&mut agents, locale).await {
            warn!(error = %e, agent_id = id, locale, "answering agent title translation unreadable");
            continue;
        }
        let [agent] = agents;
        titles.insert(key, agent.title);
    }
    titles
}

/// The agent `id` as the reader may read it: in the tenant the row records,
/// else the reader's, else as the room's own agent.
async fn readable_answering_agent(
    repos: &RepositoryRegistry,
    id: &str,
    reader_tenant: TenantId,
    row_tenant: Option<TenantId>,
    group_id: Option<&str>,
) -> AppResult<Option<Agent>> {
    if let Some(tenant) = row_tenant {
        if let Some(agent) = repos.agents.get_in_tenant(id, tenant).await? {
            return Ok(Some(agent));
        }
    }
    if row_tenant != Some(reader_tenant) {
        if let Some(agent) = repos.agents.get_in_tenant(id, reader_tenant).await? {
            return Ok(Some(agent));
        }
    }
    match group_id {
        Some(group) => repos.agents.get_group_agent(id, group).await,
        None => Ok(None),
    }
}
