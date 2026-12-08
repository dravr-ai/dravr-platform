// ABOUTME: Sinks that persist a turn's tool-dispatch rounds, and the per-turn llm_usage recorder for its LLM calls
// ABOUTME: Each write is awaited inside the turn, so nothing is left to run after its request answers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Turn recorders.
//!
//! [`ChatRepoToolMessageRecorder`] implements the tool loop's round sink and is
//! handed to the loop by [`crate::stages::tool_dispatch`]; `turn_call_recorder`
//! scopes the platform's one `llm_usage` recorder to a turn, for the loop and
//! for every side call the turn makes. The turn awaits every write, so the rows
//! land inside the request that ran it rather than after it answers, where a
//! Cloud Run instance with `cpu_idle` has no CPU for them (carnet#1352). A
//! failed write is logged, never propagated: losing an accounting row is
//! strictly better than failing the athlete's turn over it. A platform-composed
//! turn holds its tool rounds until its reply is admitted and writes them
//! before it (see [`ChatRepoToolMessageRecorder`]).

use pierre_providers::ai_scope;
use std::fmt;
use std::mem;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use pierre_core::models::{
    AddMessageParams, CarriedRead, TenantId, TurnOrigin, NOTICE_FINISH_REASON,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::ChatRepository;
use pierre_llm::call_record::LlmCallRecorder;
use pierre_services::llm_usage_recorder::{LlmUsageSink, UsageRepoCallRecorder};
use pierre_tool_runtime::tool_execution as chat_tool_loop;
use pierre_tool_runtime::tool_loop_io::{ToolMessageRecorder, ToolRoundRecord};
use tracing::warn;

use crate::hooks::StoredAs;
use crate::{ChatPipelineContext, TurnInput};

/// `call_type` of a completion that re-asks a reply which claimed its data
/// access was broken, with the fetched data attached — capability recovery
/// and its subject-routed arm alike, each attempt its own row.
pub(crate) const CAPABILITY_REASK_CALL_TYPE: &str = "reask_capability_recovery";

/// `call_type` of each call of the one re-ask, with every tool loaded, of a
/// "no tool" answer given before the agent saw its whole tool list
/// (carnet#2041).
pub(crate) const CAPABILITY_RETRY_CALL_TYPE: &str = "reask_capability_retry";

/// `call_type` of the fact check that lists a reply's unsupported claims
/// about a named group peer.
pub(crate) const PEER_CLAIM_VERIFIER_CALL_TYPE: &str = "peer_claim_verifier";

/// `call_type` of the rewrite that brings a strict persona's reply inside its
/// output-format contract.
pub(crate) const PERSONA_REWRITE_CALL_TYPE: &str = "reask_persona_conformance";

/// The `llm_usage` recorder for one of `input`'s LLM calls, typed `call_type`.
///
/// Every row a turn writes shares its athlete, conversation, turn id and
/// charge ([`TurnInput::usage`]), so the turn's cost is the sum of its rows
/// and a side call — a re-ask, the claim judge, a summary — is counted apart
/// from the reply by its type alone. The rows are written under the athlete's
/// own tenant, the one their usage counters live under, not the
/// conversation's: in a shared bot's group room that is the channel's
/// (carnet#2025).
pub(crate) fn turn_call_recorder(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    call_type: &'static str,
) -> Arc<dyn LlmCallRecorder> {
    Arc::new(UsageRepoCallRecorder::new(
        usage_sink(ctx),
        input.tool_tenant_id.to_string(),
        input.user_id.clone(),
        Some(input.conversation_id.clone()),
        input.turn_id,
        call_type,
        input.usage,
    ))
}

/// Where `ctx`'s `llm_usage` rows go: its repository.
pub(crate) fn usage_sink(ctx: &ChatPipelineContext) -> LlmUsageSink {
    LlmUsageSink::new(Arc::clone(&ctx.repos.llm_usage))
}

/// Persists each tool dispatch round as `chat_messages` rows.
///
/// On a turn the athlete sent, each round is written as it completes, so a
/// turn that dies mid-loop still leaves the evidence the model consumed. A
/// turn the platform composed holds its rounds instead until its reply is to
/// be stored ([`Self::persist_held`]): such a reply may be withheld, and a
/// withheld post writes nothing to the athlete's thread — not even the tool
/// preamble that led up to it (carnet#831).
///
/// A round's rows name the one group member it read, if any; a round that
/// read several is not kept (carnet#1174).
#[derive(Debug)]
pub struct ChatRepoToolMessageRecorder {
    rows: ToolRoundRows,
    /// The rounds a platform-composed turn holds, each with the policy it was
    /// derived under; `None` on a turn the athlete sent.
    held: Option<Mutex<Vec<(ToolRoundRecord, RoundStamp)>>>,
}

impl ChatRepoToolMessageRecorder {
    /// Build a recorder scoped to a single conversation, for a turn of
    /// `origin`.
    #[must_use]
    pub fn new(
        chat: Arc<dyn ChatRepository>,
        conversation_id: String,
        user_id: String,
        tenant_id: TenantId,
        origin: TurnOrigin,
    ) -> Self {
        Self {
            rows: ToolRoundRows {
                chat,
                conversation_id,
                user_id,
                tenant_id,
            },
            held: (!origin.persists_user_row()).then(|| Mutex::new(Vec::new())),
        }
    }

    /// Write the rounds a platform-composed turn held, in the order they ran,
    /// kept as the turn's reply is (`stored_as`): a notice's rounds are
    /// stamped like its reply, so neither they nor their reads reach a later
    /// turn (carnet#1937).
    ///
    /// Called once its reply is to be stored, before the reply, so the thread
    /// reads the evidence ahead of the answer drawn from it. A no-op on a turn
    /// the athlete sent, whose rounds were written as they completed.
    pub async fn persist_held(&self, stored_as: StoredAs) {
        let Some(held) = &self.held else {
            return;
        };
        let finish_reason = match stored_as {
            StoredAs::Turn => None,
            StoredAs::Notice => Some(NOTICE_FINISH_REASON),
        };
        let rounds = mem::take(&mut *held.lock().unwrap_or_else(PoisonError::into_inner));
        for (record, stamp) in rounds {
            self.rows.write(&record, &stamp, finish_reason).await;
        }
    }
}

#[async_trait]
impl ToolMessageRecorder for ChatRepoToolMessageRecorder {
    async fn record(&self, record: ToolRoundRecord) {
        // A round's rows carry every member read it made, with how it was
        // made, so a member who withdraws or deletes their account takes them
        // out of every later prompt (carnet#1174, carnet#1511 call 19).
        // Stamped here, inside the turn's provenance: a held write runs
        // outside what the round was derived from.
        let stamp = RoundStamp {
            transport_policy: ai_scope::derived_policy(),
            ai_consent_sources: ai_scope::derived_consent_sources(),
        };
        if let Some(held) = &self.held {
            held.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((record, stamp));
            return;
        }
        self.rows.write(&record, &stamp, None).await;
    }
}

/// What a round's rows are stamped with, read inside the turn's provenance.
#[derive(Debug, Clone)]
struct RoundStamp {
    /// Where the rows may be served (carnet#769).
    transport_policy: TransportPolicy,
    /// The AI-consent keys of what the turn served so far (carnet#1157).
    ai_consent_sources: Vec<String>,
}

/// Where a turn's tool rounds are written: one conversation, as one athlete.
struct ToolRoundRows {
    chat: Arc<dyn ChatRepository>,
    conversation_id: String,
    user_id: String,
    tenant_id: TenantId,
}

impl fmt::Debug for ToolRoundRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRoundRows")
            .field("conversation_id", &self.conversation_id)
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .finish_non_exhaustive()
    }
}

impl ToolRoundRows {
    /// Write `record` as its `tool_call` and `tool_result` rows, both stamped
    /// `finish_reason` (a notice's, or none).
    async fn write(
        &self,
        record: &ToolRoundRecord,
        stamp: &RoundStamp,
        finish_reason: Option<&str>,
    ) {
        // Strip tool-call/tool-result scaffolding before persisting. The raw
        // `<tool_call>`/`<tool_result>` blocks are per-turn LLM plumbing, not
        // durable conversation content; persisting them verbatim lets a thread
        // accrete scaffolding the model later parrots (the read path strips them
        // on replay, so a stored block is dead weight anyway). A real preamble
        // ("Pulling your activities…") survives the strip and is still kept;
        // pure scaffolding reduces to empty and is skipped.
        let assistant_text = chat_tool_loop::strip_simulation_artifacts(&record.assistant_text);
        let tool_result_text = chat_tool_loop::strip_simulation_artifacts(&record.tool_result_text);
        // Every read the round made, on both of its rows (carnet#1174,
        // carnet#1511 call 19), in each row's own transaction.
        let carried: Vec<CarriedRead> = record.members_read.iter().cloned().collect();
        if !assistant_text.is_empty() {
            let params = AddMessageParams {
                tenant_id: self.tenant_id,
                conversation_id: &self.conversation_id,
                user_id: &self.user_id,
                role: "tool_call",
                content: &assistant_text,
                token_count: None,
                finish_reason,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: stamp.transport_policy,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &stamp.ai_consent_sources,
            };
            if let Err(e) = self.chat.add_message_about(&params, &carried).await {
                warn!("Failed to persist tool_call message: {e}");
                return;
            }
        }
        if !tool_result_text.is_empty() {
            let params = AddMessageParams {
                tenant_id: self.tenant_id,
                conversation_id: &self.conversation_id,
                user_id: &self.user_id,
                role: "tool_result",
                content: &tool_result_text,
                token_count: None,
                finish_reason,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: stamp.transport_policy,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &stamp.ai_consent_sources,
            };
            if let Err(e) = self.chat.add_message_about(&params, &carried).await {
                warn!("Failed to persist tool_result message: {e}");
            }
        }
    }
}
