// ABOUTME: Agent generation from a conversation — the excerpt /agent create drafts from and the persona the model proposes
// ABOUTME: Reads the transcript through the chat repository, asks the LLM for a persona, and reads the per-user agent quota
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Drafting an agent out of the conversation `/agent create` is typed in.
//!
//! The last turns are handed to the model, which proposes a persona, and
//! nothing exists until the athlete confirms it. The read and the model call
//! are two steps on purpose — an empty conversation is refused before any
//! provider is resolved, so the refusal costs nothing and needs no LLM.
//!
//! The transcript is read by the durable rule
//! ([`transcript_reading::read_own_rows`], carnet#1511 A20), on either
//! database engine: an agent's system prompt outlives the thread and can be
//! bound to a group's room, so it reads only the caller's own words in their
//! own conversation, quoting no member, even one the caller may read now,
//! and no other participant (carnet#1070, carnet#1422). Only what the athlete and the agent
//! actually said reaches the prompt: tool rows, slash-command turns and the
//! replies the platform withheld or could not stand behind are skipped by
//! their stamp, the same rule the coaching prompt applies on replay.
//!
//! Creation itself goes through `AgentsRepository::create` under the same
//! per-user quota `POST /api/agents` enforces, read here by [`agent_quota`]
//! so the two creation surfaces cannot drift.

use pierre_providers::ai_scope;
use std::sync::Arc;

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConversationTurnId, MessageRecord, TenantId, STOPPED_TURN_FINISH_REASON,
    UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON, WITHHELD_REPLY_FINISH_REASON,
};
use pierre_database::repositories::AgentsRepository;
use pierre_database::RepositoryRegistry;
use pierre_llm::call_record::{complete_recorded, LlmCallRecorder};
use pierre_llm::{ChatMessage, ChatProvider, ChatRequest, LlmProvider};
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use serde::Deserialize;
use uuid::Uuid;

use crate::llm_usage_recorder::{background_charge, LlmUsageSink, UsageRepoCallRecorder};
use crate::transcript_reading;

/// Turns read when the caller sets no bound: the last ten carry the athlete's
/// current concern without dragging the whole thread into the prompt.
pub const DEFAULT_MAX_MESSAGES: usize = 10;

/// `call_type` of the model call that drafts an agent from a conversation.
pub(crate) const AGENT_GENERATION_CALL_TYPE: &str = "agent_generation";

/// Admin-config key for the per-user agent cap.
pub const MAX_AGENTS_PER_USER_KEY: &str = "usage_quotas.max_coaches_per_user";

/// Agent cap applied when the key carries no value and when no admin config
/// is wired at all — the quota degrades to this rather than being skipped.
pub const DEFAULT_MAX_AGENTS_PER_USER: i64 = 3;

/// Which conversation to draft from, and for whom.
#[derive(Debug, Clone, Copy)]
pub struct ExcerptRequest<'a> {
    /// `chat_conversations.id` to read.
    pub conversation_id: &'a str,
    /// The athlete asking; the conversation must be theirs to open.
    pub user_id: Uuid,
    /// Tenant that owns the conversation row.
    pub tenant_id: TenantId,
    /// Upper bound on the turns read, counted from the most recent.
    pub max_messages: usize,
}

/// One turn of the excerpt, as the model reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcerptLine {
    /// `user` or `assistant`.
    pub role: String,
    /// The turn's text.
    pub content: String,
}

/// The turns a proposal is drafted from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationExcerpt {
    /// The most recent coaching turns, oldest first.
    pub lines: Vec<ExcerptLine>,
    /// How many coaching turns the conversation holds in total.
    pub total_messages: usize,
}

/// The persona the model proposed for a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProposal {
    /// Display title for the agent.
    pub title: String,
    /// One-paragraph description of what the agent is for.
    pub description: String,
    /// System prompt that shapes the agent's answers.
    pub system_prompt: String,
    /// Suggested category, as the model named it.
    pub category: String,
    /// Suggested tags.
    pub tags: Vec<String>,
}

/// The fields the generation prompt asks the model to return.
#[derive(Debug, Deserialize)]
struct ProposedFields {
    title: String,
    description: String,
    system_prompt: String,
    category: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// Whether a persisted row is coaching the athlete actually read.
///
/// Tool rows are not turns; a slash-command turn and the Guardian's reply to a
/// tool call it blocked are the platform talking; a withheld reply
/// never reached the athlete; an unverified claim must never re-enter a prompt; a stopped notice is the platform closing a question the
/// agent never answered; an agent's welcome is its canned opening, not a reply
/// to anything. Each is recognised by its stamp, never by its prose.
fn is_coaching_turn(row: &MessageRecord) -> bool {
    matches!(row.role.as_str(), "user" | "assistant")
        && !row.is_command_turn()
        && !row.is_guardian_reply()
        && !row.is_agent_welcome()
        && !matches!(
            row.finish_reason.as_deref(),
            Some(
                WITHHELD_REPLY_FINISH_REASON
                    | UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON
                    | STOPPED_TURN_FINISH_REASON
            )
        )
}

/// Read the turns a proposal would be drafted from.
///
/// Reads the conversation under the caller's identity, so a conversation
/// they cannot open is "not found" rather than someone else's transcript,
/// and only the rows the durable rule admits
/// ([`transcript_reading::read_own_rows`]): the agent the proposal becomes
/// keeps its system prompt after the thread, and binding it to a group's
/// room would hand every member what the caller read about one of them
/// (carnet#1070, carnet#1422). So the draft reads no member, and the proposal
/// the command stores is about no one. `Ok(None)` is the honest answer for a conversation with nothing to draft
/// from — the model is never asked to invent an agent out of silence.
///
/// # Errors
///
/// Returns not-found when the conversation is not the caller's, and the
/// repository error when it cannot be read.
pub async fn conversation_excerpt(
    repos: &RepositoryRegistry,
    request: &ExcerptRequest<'_>,
) -> AppResult<Option<ConversationExcerpt>> {
    let user_id = request.user_id.to_string();
    let conversation = repos
        .chat
        .get_conversation(request.conversation_id, &user_id, request.tenant_id)
        .await?
        .ok_or_else(|| AppError::not_found("Conversation"))?;

    let mut messages = transcript_reading::read_own_rows(
        repos,
        &conversation,
        request.user_id,
        request.tenant_id,
        transcript_reading::OwnRows::whole(),
    )
    .await?;
    // A row derived from first-party-only data is withheld from an external
    // caller; the excerpt quotes the rest (carnet#769).
    ai_scope::retain_admitted(&mut messages, |m| m.transport_policy);
    // Nor a row drawn from data whose AI consent was withdrawn (carnet#1157).
    ai_scope::retain_consented(&mut messages, |m| &m.ai_consent_sources, false);
    let turns: Vec<&MessageRecord> = messages.iter().filter(|m| is_coaching_turn(m)).collect();
    let total_messages = turns.len();
    if total_messages == 0 {
        return Ok(None);
    }

    let keep = request.max_messages.max(1);
    let lines = turns
        .iter()
        .skip(total_messages.saturating_sub(keep))
        .map(|m| ExcerptLine {
            role: m.role.clone(),
            content: m.replayable_content().to_owned(),
        })
        .collect();
    Ok(Some(ConversationExcerpt {
        lines,
        total_messages,
    }))
}

/// Resolve the chat provider an agent proposal runs on.
///
/// Prefers the pre-built [`ChatProvider`] singleton (it keeps any Copilot ACP
/// subprocess and OAuth cache warm across requests) and falls back to
/// wrapping a bare [`LlmProvider`] when only the lower-level provider is
/// wired.
///
/// # Errors
///
/// Returns an internal error when neither is configured — a wiring bug, not
/// a transient failure.
pub fn resolve_chat_provider(
    chat_provider: Option<&Arc<ChatProvider>>,
    llm_provider: Option<&Arc<dyn LlmProvider>>,
) -> AppResult<Arc<ChatProvider>> {
    if let Some(provider) = chat_provider {
        return Ok(Arc::clone(provider));
    }
    if let Some(provider) = llm_provider {
        return Ok(Arc::new(ChatProvider::Custom(Arc::clone(provider))));
    }
    Err(AppError::internal(
        "No chat provider configured for coach generation — chat_provider or llm_provider must be set",
    ))
}

/// The `llm_usage` recorder of the proposal drafted for `request`'s athlete.
///
/// Its row is written under `athlete_tenant`, the athlete's own, as
/// background work charged to the seat paying for their usage (carnet#2025).
pub async fn proposal_recorder(
    repos: &RepositoryRegistry,
    athlete_tenant: TenantId,
    request: &ExcerptRequest<'_>,
) -> Arc<dyn LlmCallRecorder> {
    let usage = LlmUsageSink::new(Arc::clone(&repos.llm_usage));
    let attribution = background_charge(repos, request.user_id, AGENT_GENERATION_CALL_TYPE).await;
    Arc::new(UsageRepoCallRecorder::new(
        usage,
        athlete_tenant.to_string(),
        request.user_id.to_string(),
        Some(request.conversation_id.to_owned()),
        ConversationTurnId::new(),
        AGENT_GENERATION_CALL_TYPE,
        attribution,
    ))
}

/// Ask the model for the persona an excerpt calls for, the call recorded on
/// `recorder`.
///
/// # Errors
///
/// Returns the provider's error when the model call fails, and an internal
/// error when the model's answer is empty or not the JSON the prompt asked
/// for.
pub async fn propose_agent(
    provider: &ChatProvider,
    system_prompt: &str,
    excerpt: &ConversationExcerpt,
    recorder: &Arc<dyn LlmCallRecorder>,
) -> AppResult<AgentProposal> {
    let messages_analyzed = excerpt.lines.len();
    let total_messages = excerpt.total_messages;
    let conversation_text = excerpt
        .lines
        .iter()
        .map(|line| format!("[{}]: {}", line.role, line.content))
        .collect::<Vec<_>>()
        .join("\n\n");
    let user_prompt = format!(
        "Analyze this fitness conversation and create a specialized persona profile.\n\n\
         Conversation (last {messages_analyzed} of {total_messages} messages):\n\n\
         {conversation_text}"
    );
    let request = ChatRequest::new(vec![
        ChatMessage::system(system_prompt),
        ChatMessage::user(&user_prompt),
    ]);
    let response = complete_recorded(provider, &request, Some(recorder)).await?;
    if response.content.trim().is_empty() {
        return Err(AppError::internal(
            "Coach generation: the model returned an empty answer",
        ));
    }

    let fields: ProposedFields = serde_json::from_str(strip_code_fence(&response.content))
        .map_err(|e| {
            AppError::internal(format!(
                "Coach generation: the model's answer is not the expected JSON: {e}"
            ))
        })?;
    Ok(AgentProposal {
        title: fields.title,
        description: fields.description,
        system_prompt: fields.system_prompt,
        category: fields.category,
        tags: fields.tags,
    })
}

/// Strip the Markdown code fence a model sometimes wraps its JSON in.
///
/// The prompt asks for bare JSON, but a fenced answer is the single most
/// common way a compliant model still fails to parse, and the fence carries no
/// information.
fn strip_code_fence(content: &str) -> &str {
    let trimmed = content.trim();
    let Some(inner) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let inner = inner.strip_prefix("json").unwrap_or(inner);
    inner.strip_suffix("```").unwrap_or(inner).trim()
}

/// Where a user stands against their agent cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentQuota {
    /// Coaches the user has today.
    pub current: i64,
    /// The most they may have.
    pub max: i64,
}

impl AgentQuota {
    /// Whether creating one more agent would breach the cap.
    #[must_use]
    pub const fn is_full(self) -> bool {
        self.current >= self.max
    }
}

/// Read the user's agent count against `usage_quotas.max_coaches_per_user`.
///
/// One read for `POST /api/agents` and `/agent create confirm`, so the two
/// creation surfaces enforce the same cap. Resolved per user, then tenant,
/// then system-wide; a missing value — or no admin config at all — falls to
/// [`DEFAULT_MAX_AGENTS_PER_USER`].
///
/// # Errors
///
/// Returns the repository error when the agent count cannot be read.
pub async fn agent_quota(
    admin_config: Option<&dyn AdminConfigLookup>,
    agents: &dyn AgentsRepository,
    user_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<AgentQuota> {
    let max = match admin_config {
        Some(config) => config
            .get_value(
                MAX_AGENTS_PER_USER_KEY,
                ConfigLookupScope::user(&user_id.to_string(), &tenant_id.to_string()),
            )
            .await
            .ok()
            .flatten()
            .and_then(|value| value.as_i64())
            .unwrap_or(DEFAULT_MAX_AGENTS_PER_USER),
        None => DEFAULT_MAX_AGENTS_PER_USER,
    };
    let current = i64::from(agents.count(user_id, tenant_id).await?);
    Ok(AgentQuota { current, max })
}
