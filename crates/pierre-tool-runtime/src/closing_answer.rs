// ABOUTME: The closing call of a turn that spent its tool budget — one more completion, with no tool callable
// ABOUTME: The athlete gets an answer written from what the turn already read instead of an empty reply
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Answering when the tool budget runs out
//!
//! A loop that spent its last iteration on a tool call has results the model
//! never got to write about. An empty reply there would hand the turn to
//! capability recovery, which fetches the activities again and tells the model
//! its draft was written without them, though the turn read them
//! (carnet#2138). The loop asks once more instead: same messages, the turn's
//! tools declared so the cached prefix holds, none of them callable.
//!
//! The call goes through the whole chain, unlike the API loop's own: with no
//! tool to call, every tier behind the head can serve it. It is best effort. A
//! provider fault, or a reply with no prose in it, leaves the turn empty, for
//! the chat pipeline to handle.

use pierre_core::errors::AppError;
use pierre_core::tokens::join_prompt_text;
use pierre_llm::call_record::{emit_call_record_with_text, CallRecordInputs};
use pierre_llm::{with_uncallable_tools, ChatMessage, ChatRequest, ChatResponse};
use tracing::{info, warn};

use crate::cli_loop::completion_call;
use crate::native_history::fold_native_rounds;
use crate::tool_execution::{strip_simulation_artifacts, TOOL_CALL_OPEN};
use crate::tool_loop_io::ToolLoopParams;
use crate::tool_results::strip_synthetic_function_calls;

/// What the model is told once no more tool can run this turn.
///
/// What is missing is to be named as not looked at yet, never as data it
/// cannot fetch: capability recovery reads that claim as broken access, fetches
/// the activities again and replaces the answer.
const BUDGET_SPENT: &str = "The tool budget for this turn is spent: no tool can run any more. \
     Answer the athlete now from the results above. If you saved or changed something, say \
     what. If something they asked for is still missing, say in plain words that you have not \
     looked at it yet and that they can ask for it next. Never say that you cannot fetch or \
     access their data, and never blame a connection: the results above were read without a \
     problem unless one of them says otherwise. Do not mention tools or this limit. Write in \
     the reply language your instructions set.";

/// Ask for the turn's answer with no tool callable, after its budget ran out.
///
/// `call_seq` numbers the call's `llm_usage` row after the loop's own. The
/// returned content is prose only, empty when the model wrote none or asked for
/// a tool again, since the words beside a call announce work instead of
/// answering. An empty reply was billed all the same, so its usage still
/// reaches the turn. `None` when the call failed.
pub(crate) async fn closing_answer(
    params: &ToolLoopParams<'_>,
    llm_messages: &[ChatMessage],
    call_seq: i64,
) -> Option<ChatResponse> {
    let request = closing_request(params, llm_messages);
    let mut response = match recorded_closing_call(params, &request, call_seq).await {
        Ok(response) => response,
        Err(error) => {
            warn!(
                %error,
                "the closing call failed after the tool budget ran out; the turn has no answer"
            );
            return None;
        }
    };
    response.content = closing_prose(&response);
    Some(response)
}

/// Make the closing call and write its `llm_usage` row.
async fn recorded_closing_call(
    params: &ToolLoopParams<'_>,
    request: &ChatRequest,
    call_seq: i64,
) -> Result<ChatResponse, AppError> {
    let call_seq = Some(call_seq);
    let (response, asked) =
        completion_call(params, request, "tool_budget_closing", call_seq).await?;
    let prompt_text = join_prompt_text(request.messages.iter().map(|m| m.content.as_str()));
    emit_call_record_with_text(
        CallRecordInputs {
            recorder: params.call_recorder.as_ref(),
            provider: asked.served_provider,
            model: &response.model,
            configured_provider: params.provider.name(),
            configured_model: params.model,
            usage: response.usage.as_ref(),
            latency_ms: asked.latency_ms,
            success: true,
            call_sequence: call_seq,
            tools_called: Vec::new(),
        },
        Some(&prompt_text),
        Some(&response.content),
    )
    .await;
    Ok(response)
}

/// The closing reply's prose, empty when it has none or asks for a tool again.
fn closing_prose(response: &ChatResponse) -> String {
    let prose = if asked_for_a_tool(response) {
        String::new()
    } else {
        strip_simulation_artifacts(&response.content)
    };
    if prose.is_empty() {
        warn!("the closing call wrote no answer after the tool budget ran out");
    } else {
        info!(
            reply_len = prose.len(),
            "the tool budget ran out; the turn answered from what it had read"
        );
    }
    prose
}

/// Whether the closing reply asks for a tool again, in any form a call takes.
///
/// Not every provider honours the uncallable declaration: Gemini and Cohere
/// send the tools as callable, so a reply can carry a structured call beside
/// its words. A `<tool_call>` block counts even when it is malformed or cut
/// off, since the words before it are the same announcement.
fn asked_for_a_tool(response: &ChatResponse) -> bool {
    let text = response.content.trim();
    response
        .tool_calls
        .as_ref()
        .is_some_and(|calls| !calls.is_empty())
        || text.contains(TOOL_CALL_OPEN)
        || strip_synthetic_function_calls(text).as_ref() != text
}

/// The turn's messages and the closing instruction, on the turn's model.
///
/// The MCP servers stay off: a runner that takes them would run tools itself.
/// A provider that takes declarations keeps the turn's tool block, uncallable,
/// so the call reads the cached tools and system prompt.
///
/// The native rounds go as text. Any tier may answer, and a Copilot one keeps
/// only the last messages of the history: a call and its result apart would
/// push the athlete's question out twice as fast.
fn closing_request(params: &ToolLoopParams<'_>, llm_messages: &[ChatMessage]) -> ChatRequest {
    let mut messages = llm_messages.to_vec();
    fold_native_rounds(&mut messages);
    messages.push(ChatMessage::user(BUDGET_SPENT));
    let mut request = ChatRequest::new(messages).with_model(params.model);
    if let Some(temperature) = params.temperature {
        request = request.with_temperature(temperature);
    }
    if params.provider.capabilities().supports_function_calling() {
        let offered = params.executor.offered_now(params.tools, params.user_id);
        with_uncallable_tools(request, &offered)
    } else {
        request
    }
}
