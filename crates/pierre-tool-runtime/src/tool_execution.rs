// ABOUTME: Service layer for LLM tool execution loops in chat conversations
// ABOUTME: Supports API-based, headless (Copilot ACP), and CLI-based tool calling modes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Tool loop strategies for chat conversations
//!
//! Three strategies exist for executing tool calls during LLM conversations:
//! - `run_api_tool_loop`: Native function calling via `complete_with_tools_on_head()`
//!   (Anthropic, Gemini, Cohere, Groq)
//! - `run_headless_tool_loop`: ACP-managed tool calling via Copilot Headless `converse()`
//! - [`run_cli_tool_loop`]: Text-based tool calling via `<tool_call>` blocks (CLI providers)
//!
//! All strategies share the same MCP executor infrastructure and produce
//! identical [`ToolLoopResult`] output.
//!
//! A turn is routed by the capabilities of the chain's head, so the API and
//! headless loops converse with the head alone: sending the head's request
//! through the whole chain would let a fault hand it to a tier that cannot
//! serve it (a tool-carrying request reaching a Copilot runtime without its
//! MCP servers answers with no tools at all). On a provider fault or a lost
//! turn they re-run the turn on the chain's tail instead
//! (`tool_loop_fallback`), routed again by the tail head's own capabilities. A
//! head inside a quota cooldown is not asked at all: the turn goes straight to
//! the tail. A turn that spends its tool budget ends on one more call, with no
//! tool callable (`closing_answer`); that one goes through the whole chain.

use std::collections::BTreeSet;
use std::time::Instant;

use pierre_core::llm::tool_simulation;
use pierre_core::tokens::join_prompt_text;
use pierre_core::usage_log::{self, LimitHit};
use tracing::info;

use crate::cli_loop::cli_loop_call;
use crate::closing_answer::closing_answer;
use crate::envelope_notices::{envelope_in_responses, merge_notice_days};
use crate::function_dispatch::{execute_function_calls, ExecutedFunctionCalls};
use crate::guardian::TurnKey;
use crate::headless_finalize::settle_turn_signals;
use crate::headless_stream;
use crate::native_history::{assistant_round_message, round_calls};
use crate::protocol::UniversalResponse;
use crate::tool_iteration::{iteration_response, LoopSpend};
use crate::tool_loop_fallback::{run_api_turn, run_headless_turn, ApiLoopError};
use crate::tool_loop_io::{
    observed_tool_name, ToolLoopParams, ToolLoopResult, ToolLoopTally, ToolRoundRecord,
};
use crate::tool_loop_telemetry::millis_elapsed;
use crate::tool_results::strip_synthetic_function_calls;
use crate::tool_results::{
    consent_offers_in_responses, extract_activity_list, format_tool_results_as_text,
    incomplete_window_in_responses, reconnect_offer_in_responses, render_tool_payload_for_prompt,
};
use pierre_core::errors::AppError;
use pierre_llm::call_record::{emit_call_record_with_text, CallRecordInputs};
use pierre_llm::{
    ChatMessage, ChatRequest, ChatResponse, FunctionCall, FunctionResponse, HeadlessToolResponse,
    MessageRole, ToolCallRequest,
};

// ============================================================================
// API Tool Loop (native function calling)
// ============================================================================

/// Executes the tool loop using native LLM function calling (Anthropic,
/// Gemini, Cohere, Groq).
///
/// Flow: `complete_with_tools_on_head()` → parse `function_calls` → execute via
/// MCP → iterate. An iteration that picks a tool may run on a cheaper model
/// than the reply (`tool_iteration`); a call on the turn's own model streams
/// its prose to the turn's sink where the loop streams text (`head_stream`).
/// Every iteration's call goes to the chain's head alone, outside the chain's
/// own fallback: a head fault comes back as [`ApiLoopError::Head`] for
/// [`run_api_turn`] to re-run on the tail, routed by the tail's capabilities,
/// instead of embacle handing this tool-carrying request to a tier that cannot
/// honour it. The closing call after a spent budget can call no tool, so it
/// alone goes through the whole chain (`closing_answer`).
///
/// # Errors
///
/// [`ApiLoopError::Head`] when the head's LLM call fails, carrying the rounds
/// that completed before it; [`ApiLoopError::Other`] when a tool dispatch fails.
#[tracing::instrument(
    skip_all,
    fields(
        tenant_id = %params.tenant_id,
        user_id = %params.user_id,
        provider = %params.provider.name(),
        model = %params.model,
    )
)]
pub(crate) async fn run_api_tool_loop(
    params: &ToolLoopParams<'_>,
    llm_messages: &mut Vec<ChatMessage>,
) -> Result<ToolLoopResult, ApiLoopError> {
    let mut tally = ToolLoopTally::default();
    let mut spend = LoopSpend::default();

    for iteration in 0..params.max_iterations {
        let response =
            iteration_response(params, llm_messages, iteration, &mut spend, &mut tally).await?;
        // Only a response the loop keeps: a discarded one's searches never
        // reach a later call, so they loaded nothing the answer could use.
        tally.tool_discovery.note_call(params.tools, &response);

        // Check for function calls
        if let Some(ref function_calls) = response.function_calls {
            if !function_calls.is_empty() {
                info!(
                    "Iteration {}: Executing {} tool calls",
                    iteration,
                    function_calls.len()
                );

                let ExecutedFunctionCalls {
                    responses: function_responses,
                    auth_required_provider,
                    guardian_denied,
                    executed,
                    members_read,
                    refused_on_state,
                } = execute_function_calls(
                    &params.executor,
                    params.tools,
                    function_calls,
                    params.user_id,
                    params.tenant_id,
                    params.stream_sink.as_ref(),
                )
                .await?;

                #[allow(clippy::cast_possible_truncation)]
                {
                    tally.tool_calls_count += function_calls.len() as u32;
                }

                // Ran, not requested — viz_blocks' source_tool gate reads this.
                tally.tools_called.extend(executed);

                // A window a sibling connection served for a dead primary. Read
                // before every short-circuit below so the offer survives whichever
                // exit the round takes.
                tally.window_incomplete |= incomplete_window_in_responses(&function_responses);
                merge_notice_days(
                    &mut tally.envelope_days,
                    envelope_in_responses(&function_responses),
                );
                tally
                    .ai_consent
                    .merge(consent_offers_in_responses(&function_responses));
                if let Some(provider) = reconnect_offer_in_responses(&function_responses) {
                    tally.served_without_provider = Some(provider);
                }

                // Guardian-denied short-circuit (enforce mode): a consequential
                // tool was blocked at the chokepoint. Exit immediately so the
                // chat pipeline renders a deterministic "blocked for safety"
                // reply instead of feeding the in-band denial back to the LLM.
                //
                // Ahead of the auth trip below, in all three batches: a batch can
                // hold both (only a Guardian block stops the siblings), and a
                // block takes precedence over re-auth (carnet#1411).
                if let Some(denial) = guardian_denied {
                    return Ok(tally.guardian_denied(Some(spend.usage), denial));
                }

                // Auth-required short-circuit: if any tool failed with
                // `ProviderAuthRequired`, exit the loop immediately so the
                // chat pipeline can mint a hosted-login URL and reply
                // deterministically. Continuing iteration would have the LLM
                // either rephrase a generic refusal or call the same broken
                // tool again.
                //
                // The batch is not abandoned on the way out. Only a Guardian
                // block stops the sibling calls, so an auth trip leaves real
                // results already collected beside it — keep the window one of
                // them served, so the reconnect reply arrives WITH the athlete's
                // activities instead of replacing them.
                if let Some(provider) = auth_required_provider {
                    if let Some(list) = extract_activity_list(&function_responses) {
                        tally.activity_list = Some(list);
                    }
                    return Ok(tally.provider_auth_required(Some(spend.usage), provider));
                }

                // Add the assistant's round to the messages, even one with no
                // text: its calls, so the model sees what it asked for, its
                // text (synthetic function syntax stripped), and the provider's
                // replay blocks: a tool search the provider ran this call keeps
                // the tools it found loaded only while its blocks ride the next
                // requests. The calls are cloned: the message owns them, and
                // the results below name their ids.
                let assistant_round_text = response
                    .content
                    .as_deref()
                    .map_or_else(String::new, |text| {
                        strip_synthetic_function_calls(text).into_owned()
                    });
                let calls = round_calls(iteration, function_calls);
                llm_messages.push(assistant_round_message(
                    &assistant_round_text,
                    calls.clone(),
                    response.replay_blocks,
                ));

                // Answer each call with its result, capturing activity list if present
                let round_responses = add_function_responses_to_messages(
                    llm_messages,
                    &calls,
                    &function_responses,
                    &refused_on_state,
                );
                if let Some(list) = round_responses.activity_list {
                    tally.activity_list = Some(list);
                }

                // Persist this round so a follow-up turn replays the same
                // grounded evidence. The recorder is None for callers that
                // don't own a conversation row (one-shot, eval, etc.).
                if let Some(recorder) = params.tool_message_recorder.as_ref() {
                    recorder
                        .record(ToolRoundRecord {
                            assistant_text: assistant_round_text,
                            tool_result_text: round_responses.combined_text,
                            refused_result_text: round_responses.refused_text,
                            members_read,
                        })
                        .await;
                }
                continue;
            }
        }

        // No structured function calls — but a native-tool model can still emit
        // the call as a text `<tool_call>` block because the shared system prompt
        // teaches that syntax (e.g. Cohere on a messaging turn). Parse and execute
        // those before treating the content as a final answer, so the turn runs
        // the tool instead of leaking the raw block to the user. run_cli_tool_loop
        // does the same for CLI providers.
        let text_tool_calls = response
            .content
            .as_deref()
            .map_or_default(parse_lenient_tool_call_blocks);
        if !text_tool_calls.is_empty() {
            info!(
                "Iteration {}: executing {} text <tool_call> block(s) from a native-tool response",
                iteration,
                text_tool_calls.len()
            );
            let ExecutedFunctionCalls {
                responses: function_responses,
                auth_required_provider,
                guardian_denied,
                executed,
                members_read,
                refused_on_state,
            } = execute_function_calls(
                &params.executor,
                params.tools,
                &text_tool_calls,
                params.user_id,
                params.tenant_id,
                params.stream_sink.as_ref(),
            )
            .await?;
            #[allow(clippy::cast_possible_truncation)]
            {
                tally.tool_calls_count += text_tool_calls.len() as u32;
            }
            // Ran-only, as above.
            tally.tools_called.extend(executed);
            // Served-without-a-provider offer, as in the structured branch above.
            tally.window_incomplete |= incomplete_window_in_responses(&function_responses);
            merge_notice_days(
                &mut tally.envelope_days,
                envelope_in_responses(&function_responses),
            );
            tally
                .ai_consent
                .merge(consent_offers_in_responses(&function_responses));
            if let Some(provider) = reconnect_offer_in_responses(&function_responses) {
                tally.served_without_provider = Some(provider);
            }
            if let Some(denial) = guardian_denied {
                return Ok(tally.guardian_denied(Some(spend.usage), denial));
            }
            // Keep the siblings' work on the way out, as in the structured
            // branch above.
            if let Some(provider) = auth_required_provider {
                if let Some(list) = extract_activity_list(&function_responses) {
                    tally.activity_list = Some(list);
                }
                return Ok(tally.provider_auth_required(Some(spend.usage), provider));
            }
            let assistant_round_text =
                response
                    .content
                    .as_deref()
                    .map_or_else(String::new, |text| {
                        let cleaned = strip_synthetic_function_calls(text).into_owned();
                        if !cleaned.is_empty() {
                            llm_messages.push(ChatMessage::assistant(&cleaned));
                        }
                        cleaned
                    });
            // The call is in the round's text, so its result needs no pair.
            let round_responses = add_function_responses_to_messages(
                llm_messages,
                &[],
                &function_responses,
                &refused_on_state,
            );
            if let Some(list) = round_responses.activity_list {
                tally.activity_list = Some(list);
            }
            if let Some(recorder) = params.tool_message_recorder.as_ref() {
                recorder
                    .record(ToolRoundRecord {
                        assistant_text: assistant_round_text,
                        tool_result_text: round_responses.combined_text,
                        refused_result_text: round_responses.refused_text,
                        members_read,
                    })
                    .await;
            }
            continue;
        }

        // No tool calls - we have a text response (strip any synthetic function syntax)
        let content = response
            .content
            .map_or_default(|c| strip_synthetic_function_calls(&c).into_owned());
        return Ok(tally.answered(content, Some(spend.usage), response.finish_reason));
    }

    // Max iterations reached: the last round's results still deserve an answer
    log_iteration_cap(params, params.max_iterations);
    let closing = closing_answer(params, llm_messages, spend.next_call()).await;
    if let Some(usage) = closing.as_ref().and_then(|call| call.usage.as_ref()) {
        spend.add(usage);
    }
    Ok(tally.out_of_iterations(closing, spend.reported()))
}

// ============================================================================
// CLI Tool Loop (text-based tool calling for CLI providers)
// ============================================================================

/// Maximum number of tool-calling iterations for CLI providers.
/// CLI providers are slower (subprocess per call), so keep this conservative.
const CLI_MAX_TOOL_ITERATIONS: usize = 5;

/// Re-write the text catalogue `injected` in the system prompt when what the
/// turn offers now ([`crate::protocol::UniversalExecutor::offered_now`]) no
/// longer matches it:
/// a round's member read narrowed the writes the turn takes.
fn refresh_catalog(
    params: &ToolLoopParams<'_>,
    llm_messages: &mut [ChatMessage],
    injected: &mut String,
) {
    let offered = params.executor.offered_now(params.tools, params.user_id);
    let current = tool_simulation::generate_tool_catalog(&offered.function_declarations);
    if current == *injected {
        return;
    }
    if let Some(system) = llm_messages
        .first_mut()
        .filter(|message| message.role == MessageRole::System)
    {
        if system.content.contains(injected.as_str()) {
            system.content = system.content.replacen(injected.as_str(), &current, 1);
            *injected = current;
        }
    }
}

/// Executes the tool loop using text-based tool calling for CLI providers.
///
/// Uses embacle's [`tool_simulation`] module for catalog generation, tool call
/// parsing, and result formatting. The MCP execution and domain-specific logic
/// (activity list capture) remain here.
///
/// Flow:
/// 1. Inject tool catalog into system prompt (via embacle)
/// 2. Call `complete()` → parse `<tool_call>` blocks (via embacle)
/// 3. If tool calls found: execute via MCP, format results (via embacle), iterate
/// 4. Repeat until text response or max iterations, then ask once for the
///    answer with no tool callable
///
/// `first_reply` is a reply its caller already asked for and recorded as call
/// 1 — a Copilot headless turn that wrote `<tool_call>` blocks instead of
/// calling its tools natively. The first iteration runs that reply's blocks
/// rather than asking again, and the calls this loop makes number on from it.
///
/// # Errors
///
/// Returns error if the LLM call or tool execution fails.
#[tracing::instrument(
    skip_all,
    fields(
        tenant_id = %params.tenant_id,
        user_id = %params.user_id,
        provider = %params.provider.name(),
        model = %params.model,
    )
)]
pub async fn run_cli_tool_loop(
    params: &ToolLoopParams<'_>,
    llm_messages: &mut Vec<ChatMessage>,
    first_reply: Option<ChatResponse>,
) -> Result<ToolLoopResult, AppError> {
    // The text catalog goes in ONLY when the runner has no MCP servers to
    // reach the same tools through. Handing a model both is handing it the
    // same tools twice and letting it pick — and it picks the prose, which is
    // the form that does not work: a model with a real toolset answers "that
    // isn't part of my real toolset" to a catalog, and taking the prose route
    // means it never opens an MCP session, so the server's `initialize`
    // instructions — the caller's persona — never reach its system prompt.
    // The catalogue offers what the turn offers now: its declarations,
    // narrowed by a member read a tool made since they were built, and
    // re-written before each later call once a round narrows them further,
    // so a write dispatch would refuse is never offered mid-turn
    // (carnet#1511 I7, call 16).
    let mut catalog = params.mcp_servers.is_empty().then(|| {
        let offered = params.executor.offered_now(params.tools, params.user_id);
        let tool_catalog = tool_simulation::generate_tool_catalog(&offered.function_declarations);
        tool_simulation::inject_tool_catalog(llm_messages, &tool_catalog);
        tool_catalog
    });

    let mut tally = ToolLoopTally::default();
    let max_iterations = params.max_iterations.min(CLI_MAX_TOOL_ITERATIONS);
    let mut first_reply = first_reply;
    let sequence_base = i64::from(first_reply.is_some());

    for iteration in 0..max_iterations {
        let call_seq = Some(i64::try_from(iteration).unwrap_or(i64::MAX) + 1 + sequence_base);
        let (response, asked) = if let Some(reply) = first_reply.take() {
            (reply, None)
        } else {
            if let Some(injected) = catalog.as_mut() {
                refresh_catalog(params, llm_messages, injected);
            }
            let (reply, asked) = cli_loop_call(params, llm_messages, call_seq).await?;
            (reply, Some(asked))
        };
        tally.note_provider_warnings(response.warnings.as_deref());

        // Parse <tool_call> blocks from the response text (via embacle).
        // Done before `emit_call_record_with_text` so the per-call usage row
        // carries the parsed tool names — the structured `function_calls`
        // field is absent on this provider's `complete()` return type.
        let parsed_tool_calls = tool_simulation::parse_tool_call_blocks(&response.content);
        // A reply handed in was recorded by the caller that asked for it.
        if let Some(asked) = asked {
            let tools_in_response: Vec<String> =
                parsed_tool_calls.iter().map(|c| c.name.clone()).collect();
            // The assembled prompt feeds the character-based token estimator when
            // the provider returns `usage: None` (e.g. Copilot ACP, which
            // doesn't expose token counts). Without this fallback the per-call
            // row would land with zeros and no `_estimated` suffix.
            let prompt_text = join_prompt_text(llm_messages.iter().map(|m| m.content.as_str()));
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
                    tools_called: tools_in_response,
                },
                Some(&prompt_text),
                Some(&response.content),
            )
            .await;
        }

        if parsed_tool_calls.is_empty() {
            // No tool calls — this is the final text response. Strip both the
            // model's tool calls and any echoed tool-result scaffolding (weak
            // CLI models parrot the injected `<tool_result>` turn back), so
            // neither leaks to the user.
            let content = strip_simulation_artifacts(&response.content);
            return Ok(tally.answered(content, response.usage, response.finish_reason));
        }

        info!(
            "CLI iteration {}: Parsed {} tool call(s) from text",
            iteration,
            parsed_tool_calls.len()
        );

        // Execute the parsed tool calls via MCP
        let ExecutedFunctionCalls {
            responses: function_responses,
            auth_required_provider,
            guardian_denied,
            executed,
            members_read,
            refused_on_state,
        } = execute_function_calls(
            &params.executor,
            params.tools,
            &parsed_tool_calls,
            params.user_id,
            params.tenant_id,
            params.stream_sink.as_ref(),
        )
        .await?;

        #[allow(clippy::cast_possible_truncation)]
        {
            tally.tool_calls_count += parsed_tool_calls.len() as u32;
        }

        // Ran-only, as in the api loop.
        tally.tools_called.extend(executed);

        // Served-without-a-provider offer, as in the api loop.
        tally.window_incomplete |= incomplete_window_in_responses(&function_responses);
        merge_notice_days(
            &mut tally.envelope_days,
            envelope_in_responses(&function_responses),
        );
        tally
            .ai_consent
            .merge(consent_offers_in_responses(&function_responses));
        if let Some(provider) = reconnect_offer_in_responses(&function_responses) {
            tally.served_without_provider = Some(provider);
        }

        // Guardian-denied short-circuit (mirror of the API loop, and ahead of the
        // auth trip for the same reason): a blocked consequential tool exits the
        // turn so the chat pipeline renders the deterministic "blocked for
        // safety" reply.
        if let Some(denial) = guardian_denied {
            return Ok(tally.guardian_denied(response.usage, denial));
        }

        // Auth-required short-circuit (mirror of the API loop): exit early so
        // the chat pipeline can render the deterministic hosted-login reply,
        // carrying whatever the sibling calls in the same batch already served.
        if let Some(provider) = auth_required_provider {
            if let Some(list) = extract_activity_list(&function_responses) {
                tally.activity_list = Some(list);
            }
            return Ok(tally.provider_auth_required(response.usage, provider));
        }

        // Add assistant message (with tool calls and any echoed tool-result
        // scaffolding stripped via embacle, so parroted output never accumulates)
        let assistant_text = strip_simulation_artifacts(&response.content);
        if !assistant_text.is_empty() {
            llm_messages.push(ChatMessage::assistant(&assistant_text));
        }

        // The crate's wrapper, not embacle directly: this path gets the same
        // `get_activities` projection the API loop and the re-ask get.
        let tool_results_text = format_tool_results_as_text(&function_responses);

        // Capture activity list if present in function responses
        if let Some(list) = extract_activity_list(&function_responses) {
            tally.activity_list = Some(list);
        }

        llm_messages.push(ChatMessage::user(&tool_results_text));

        // Persist this round so a follow-up turn replays the same grounded
        // evidence. Mirrors the API loop's recorder call so both paths
        // produce identical conversation history rows.
        if let Some(recorder) = params.tool_message_recorder.as_ref() {
            let (kept_rows, refused_rows) =
                text_round_rows(&function_responses, &refused_on_state, tool_results_text);
            recorder
                .record(ToolRoundRecord {
                    assistant_text,
                    tool_result_text: kept_rows,
                    refused_result_text: refused_rows,
                    members_read,
                })
                .await;
        }
    }

    // Max iterations reached without a final text response
    log_iteration_cap(params, max_iterations);
    let call_seq = i64::try_from(max_iterations).unwrap_or(i64::MAX) + 1 + sequence_base;
    let closing = closing_answer(params, llm_messages, call_seq).await;
    let usage = closing.as_ref().and_then(|call| call.usage.clone());
    Ok(tally.out_of_iterations(closing, usage))
}

/// The text loop's round as its rows keep it (carnet#2041): `formatted`,
/// every result as the model read it, when the conversation's state refused
/// none of `responses`; else the results that replay and, apart, those of
/// the calls it refused (`refused`, their places in `responses`).
fn text_round_rows(
    responses: &[FunctionResponse],
    refused: &BTreeSet<usize>,
    formatted: String,
) -> (String, String) {
    if refused.is_empty() {
        return (formatted, String::new());
    }
    let mut kept = Vec::with_capacity(responses.len());
    let mut apart = Vec::with_capacity(refused.len());
    for (at, response) in responses.iter().enumerate() {
        if refused.contains(&at) {
            apart.push(response.clone());
        } else {
            kept.push(response.clone());
        }
    }
    (
        formatted_unless_empty(&kept),
        formatted_unless_empty(&apart),
    )
}

/// `responses` formatted as the text loop hands them to the model; nothing
/// when there are none.
fn formatted_unless_empty(responses: &[FunctionResponse]) -> String {
    if responses.is_empty() {
        String::new()
    } else {
        format_tool_results_as_text(responses)
    }
}

pub use crate::headless_finalize::finalize_headless_turn;

// Re-export embacle's pure functions for direct use (no type conversion needed)
pub use tool_simulation::inject_tool_catalog as inject_tool_catalog_into_system_prompt;
pub use tool_simulation::strip_simulation_artifacts;

/// The tag that opens a text tool call in a reply.
pub(crate) const TOOL_CALL_OPEN: &str = "<tool_call>";
/// The tag that closes one.
pub(crate) const TOOL_CALL_CLOSE: &str = "</tool_call>";

/// The tools a headless reply asked for, as its usage row records them.
///
/// The runtime's own calls when it made any; otherwise the `<tool_call>`
/// blocks of its text, which [`finalize_headless_turn`] hands to the text
/// tool loop with the same parser. That loop treats the handed-in reply as
/// already recorded, so a row built from the native calls alone named no
/// tool for a turn whose tools all ran from text: the incident corpus graded
/// a `get_activities` call made five times as "called nothing", and the
/// admin tool-usage view never counted it. Names asked for, run or refused,
/// as on the API loop's rows.
fn headless_tools_asked(response: &HeadlessToolResponse) -> Vec<String> {
    if response.tool_calls.is_empty() {
        parse_lenient_tool_call_blocks(&response.content)
            .into_iter()
            .map(|call| call.name)
            .collect()
    } else {
        response.tool_calls.iter().map(observed_tool_name).collect()
    }
}

/// Parse `<tool_call>` blocks tolerantly into pierre-llm function calls.
///
/// Accepts both the canonical `{"name": X, "arguments": {...}}` shape and the
/// flat `{"name": X, ...args}` shape some native-tool models (e.g. Cohere) emit
/// when they return a call as text instead of a structured `function_calls`
/// payload. The canonical [`tool_simulation::parse_tool_call_blocks`] drops the flat args (it
/// only reads a nested `arguments` field), which would run the tool with no
/// parameters. Used as the API-loop fallback so such a call still executes
/// correctly instead of leaking the raw block to the user, and by
/// [`finalize_headless_turn`] to recognise a headless reply that asked for
/// tools this way.
#[must_use]
pub fn parse_lenient_tool_call_blocks(content: &str) -> Vec<FunctionCall> {
    let mut calls = Vec::new();
    let mut rest = content;
    while let Some(open) = rest.find(TOOL_CALL_OPEN) {
        let after_open = &rest[open + TOOL_CALL_OPEN.len()..];
        let Some(close) = after_open.find(TOOL_CALL_CLOSE) else {
            break;
        };
        let json_str = after_open[..close].trim();
        rest = &after_open[close + TOOL_CALL_CLOSE.len()..];

        if let Ok(serde_json::Value::Object(mut obj)) =
            serde_json::from_str::<serde_json::Value>(json_str)
        {
            let Some(name) = obj
                .remove("name")
                .and_then(|n| n.as_str().map(str::to_owned))
            else {
                continue;
            };
            // Canonical shape carries a nested `arguments`; the flat shape (e.g.
            // Cohere's `{"name":X,"after":..,"limit":..}`) leaves the parameters
            // as the remaining top-level keys.
            let args = obj
                .remove("arguments")
                .unwrap_or(serde_json::Value::Object(obj));
            calls.push(FunctionCall { name, args });
        }
    }
    calls
}

// ============================================================================
// Shared Infrastructure
// ============================================================================

/// Measure a tool's serialized response size and estimated token cost, logging
/// both for token-efficiency observability.
///
/// `response_bytes` is the payload as the tool returned it; `prompt_bytes` is
/// what [`render_tool_payload_for_prompt`] puts in front
/// of the model and replays on every later turn. They differ for a projected
/// payload (`get_activities`), and only the second is a context cost, so a
/// budget is set from it rather than from the first.
pub(crate) fn log_tool_response_size(func_response: &FunctionResponse) {
    log_size(
        "tool_response_size",
        &func_response.name,
        &func_response.response,
    );
}

/// The same measurement for a call the Copilot/ACP agent made through the
/// loopback seam, which calls the executor directly and so never reaches
/// [`log_tool_response_size`].
///
/// A distinct `event_type` on purpose: the presence of `tool_response_size` is
/// how ADR-016 tells an API or CLI loop from the loopback path, so reusing it
/// would erase the one signal that names the path a turn ran.
pub fn log_loopback_tool_response_size(tool_name: &str, response: &serde_json::Value) {
    log_size("loopback_tool_response_size", tool_name, response);
}

fn log_size(event_type: &str, tool_name: &str, response: &serde_json::Value) {
    use pierre_formatters::TokenEfficiencyMetrics;

    let serialized = serde_json::to_string(response).unwrap_or_default();
    let byte_size = serialized.len();
    let prompt = render_tool_payload_for_prompt(tool_name, response);
    let estimated_tokens = TokenEfficiencyMetrics::estimate_tokens(&prompt);
    info!(
        event_type = event_type,
        tool_name = %tool_name,
        response_bytes = byte_size,
        prompt_bytes = prompt.len(),
        estimated_tokens = estimated_tokens,
        "Tool response measurement"
    );
}

/// Build a function response from an MCP tool response.
pub(crate) fn build_function_response(
    function_call: &FunctionCall,
    response: &UniversalResponse,
) -> FunctionResponse {
    let result_value = if response.success {
        response
            .result
            .clone()
            .unwrap_or_else(|| serde_json::json!({"status": "success"}))
    } else {
        serde_json::json!({
            "error": response.error.as_deref().unwrap_or("Unknown error")
        })
    };

    FunctionResponse {
        name: function_call.name.clone(),
        response: result_value,
    }
}

/// Outcome of [`add_function_responses_to_messages`].
///
/// Carries the captured `get_activities` list (used to prepend a deterministic
/// activity summary to the final reply) plus the joined tool-result text
/// representing the round. The joined text is what a
/// [`crate::tool_loop_io::ToolMessageRecorder`]
/// persists as a `tool_result` row so a follow-up turn can replay the same
/// evidence the model just consumed; the results of the calls the
/// conversation's state refused are joined apart, for a row that never
/// replays (carnet#2041).
#[derive(Debug)]
pub struct AddedFunctionResponses {
    /// Activity list extracted from `get_activities` when present.
    pub activity_list: Option<String>,
    /// Every formatted `[Tool Result for X]: ...` block from this round but
    /// the refused calls', joined by `"\n\n"`. Empty when there is none.
    pub combined_text: String,
    /// The refused calls' blocks, joined the same way. Empty when no call
    /// was refused.
    pub refused_text: String,
}

/// Log a turn whose tool loop ran out of iterations before the model answered.
fn log_iteration_cap(params: &ToolLoopParams<'_>, max_iterations: usize) {
    let tenant_id = params.tenant_id.to_string();
    let cap = i64::try_from(max_iterations).unwrap_or(i64::MAX);
    usage_log::reply_cut_short(&LimitHit {
        user_id: params.user_id,
        tenant_id: Some(&tenant_id),
        limit_type: "max_tool_iterations",
        current: cap,
        limit: cap,
        surface: "chat",
    });
}

/// Add function responses as messages for the next LLM iteration.
///
/// The response at the place of one of `calls` answers it, as a tool message.
/// One with no call there goes as a user message: a round that wrote its calls
/// as text has none to pair.
///
/// Returns the captured `get_activities` list (to prepend to the final
/// response) and the joined tool-result text for persistence: the blocks of
/// the responses at the places `refused_on_state` names apart from the rest.
pub fn add_function_responses_to_messages(
    llm_messages: &mut Vec<ChatMessage>,
    calls: &[ToolCallRequest],
    function_responses: &[FunctionResponse],
    refused_on_state: &BTreeSet<usize>,
) -> AddedFunctionResponses {
    let mut activity_list_content: Option<String> = None;
    let mut combined_blocks: Vec<String> = Vec::with_capacity(function_responses.len());
    let mut refused_blocks: Vec<String> = Vec::with_capacity(refused_on_state.len());

    for (at, func_response) in function_responses.iter().enumerate() {
        // See `render_tool_payload_for_prompt`: a `get_activities` envelope is
        // projected before it is serialized, every other tool passes through.
        let response_text =
            render_tool_payload_for_prompt(&func_response.name, &func_response.response);

        // For get_activities, extract the activity_list to prepend to final response
        if func_response.name == "get_activities" {
            if let Some(activity_list) = func_response
                .response
                .get("activity_list")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                let list_len = activity_list.len();
                activity_list_content = Some(activity_list.to_owned());
                info!("Extracted activity list ({list_len} chars) to prepend to response");
            }
        }

        // All tool results use the same format
        let name = &func_response.name;
        let message = format!("[Tool Result for {name}]: {response_text}");
        if refused_on_state.contains(&at) {
            refused_blocks.push(message.clone());
        } else {
            combined_blocks.push(message.clone());
        }
        llm_messages.push(match calls.get(at) {
            Some(call) => ChatMessage::tool(name, &call.id, message),
            None => ChatMessage::user(message),
        });
    }

    AddedFunctionResponses {
        activity_list: activity_list_content,
        combined_text: combined_blocks.join("\n\n"),
        refused_text: refused_blocks.join("\n\n"),
    }
}

/// Select and run the appropriate tool loop strategy based on provider capabilities.
///
/// Three-way dispatch:
/// - Providers with `FUNCTION_CALLING` capability use `run_api_tool_loop`
/// - Providers with `SDK_TOOL_CALLING` capability use `run_headless_tool_loop`
/// - Providers with neither use [`run_cli_tool_loop`] (text-based tool calling)
///
/// # Errors
///
/// Returns error if the LLM call or tool execution fails.
pub async fn run_tool_loop(
    params: &ToolLoopParams<'_>,
    llm_messages: &mut Vec<ChatMessage>,
) -> Result<ToolLoopResult, AppError> {
    let mut result = run_react_tool_loop(params, llm_messages).await?;
    // Every path ends here, so the turn's first block reaches the reply however
    // the turn got here, and no entry outlives a turn that returned.
    settle_turn_signals(params, &mut result);
    Ok(result)
}

/// Route one `ReAct` turn by provider capability: native function calling →
/// API loop; SDK tool calling → headless (Copilot ACP) loop with retryable
/// fallback; otherwise the text-simulation CLI loop.
async fn run_react_tool_loop(
    params: &ToolLoopParams<'_>,
    llm_messages: &mut Vec<ChatMessage>,
) -> Result<ToolLoopResult, AppError> {
    let capabilities = params.provider.capabilities();

    if capabilities.supports_function_calling() {
        run_api_turn(params, llm_messages).await
    } else if capabilities.supports_sdk_tool_calling() {
        run_headless_turn(params, llm_messages).await
    } else {
        run_cli_tool_loop(params, llm_messages, None).await
    }
}

// ============================================================================
// Headless Tool Loop (Copilot ACP autonomous tool calling)
// ============================================================================

/// Executes the tool loop using Copilot Headless ACP (Agent Client Protocol).
///
/// Copilot Headless manages its own tool execution loop internally via ACP.
/// Tool calls are observed and reported via [`HeadlessToolResponse`], but the
/// caller does not execute them — Copilot handles that autonomously. A reply
/// that asks for tools as text `<tool_call>` blocks instead is the exception:
/// [`finalize_headless_turn`] runs it through [`run_cli_tool_loop`].
///
/// # Errors
///
/// Returns error if the headless runner cannot be extracted, or the ACP call fails.
pub(crate) async fn run_headless_tool_loop(
    params: &ToolLoopParams<'_>,
    llm_messages: &mut Vec<ChatMessage>,
) -> Result<ToolLoopResult, AppError> {
    // The Copilot turn provider behind the ChatProvider, whichever transport it is
    let embacle_provider = params.provider.as_embacle_provider().ok_or_else(|| {
        AppError::internal(
            "Headless tool loop requires a Copilot turn provider but provider is not an embacle provider",
        )
    })?;

    let headless_runner = embacle_provider.as_turn_provider().ok_or_else(|| {
        AppError::internal(
            "Headless tool loop requires a Copilot turn provider but inner runner is a different type",
        )
    })?;

    let stream = params.streams_text();
    info!(
        stream,
        provider = params.provider.name(),
        "Headless tool loop: invoking {}",
        if stream {
            "converse_stream()"
        } else {
            "converse()"
        }
    );

    // Build the ChatRequest from the accumulated messages. Borrowed (not
    // consumed) by the converse/stream call, so the degenerate-turn retry
    // below reuses the same request.
    let request = {
        let req = ChatRequest::new(llm_messages.clone())
            .with_model(params.model)
            .with_mcp_servers(params.mcp_servers.clone());
        match params.temperature {
            Some(t) => req.with_temperature(t),
            None => req,
        }
    };

    // Copilot Headless handles tool execution internally via ACP — and, when
    // mcp_servers are present, calls Dravr tools natively over those servers.
    let call_start = Instant::now();
    // The sink the turn's prose reached, when any did: what a reply that turns
    // out not to be the turn's answer has to take back.
    let converse_result = if let Some(sink) = params.stream_sink.as_ref().filter(|_| stream) {
        headless_stream::run_headless_streaming(headless_runner.as_ref(), &request, sink)
            .await
            .map(|turn| (turn.response, turn.prose_delivered.then_some(sink)))
    } else {
        headless_runner
            .converse(&request)
            .await
            .map(|response| (response, None))
            .map_err(AppError::from)
    };
    let latency_ms = millis_elapsed(call_start);
    let prompt_text = join_prompt_text(llm_messages.iter().map(|m| m.content.as_str()));
    let (headless_response, streamed_to) = match converse_result {
        Ok((r, streamed_to)) => {
            let tools_in_response = headless_tools_asked(&r);
            emit_call_record_with_text(
                CallRecordInputs {
                    recorder: params.call_recorder.as_ref(),
                    provider: params.provider.name(),
                    // The model that served, as the runtime reported it — the
                    // SDK transport names it per call; ACP echoes the request.
                    model: &r.model,
                    configured_provider: params.provider.name(),
                    configured_model: params.model,
                    usage: r.usage.as_ref(),
                    latency_ms,
                    success: true,
                    call_sequence: Some(1),
                    tools_called: tools_in_response,
                },
                Some(&prompt_text),
                Some(&r.content),
            )
            .await;
            (r, streamed_to)
        }
        Err(e) => {
            // `prompt_text` is already assembled above for the success
            // path; the failed leg sent exactly the same prompt. Estimated
            // whatever the error: one `converse()` is a whole ACP session, so
            // a rate limit or an auth failure may end it after model calls
            // that were billed, and `emit_failed_call_record`'s refusal rule
            // does not hold for it.
            emit_call_record_with_text(
                CallRecordInputs {
                    recorder: params.call_recorder.as_ref(),
                    provider: params.provider.name(),
                    model: params.model,
                    configured_provider: params.provider.name(),
                    configured_model: params.model,
                    usage: None,
                    latency_ms,
                    success: false,
                    call_sequence: Some(1),
                    tools_called: Vec::new(),
                },
                Some(&prompt_text),
                None,
            )
            .await;
            return Err(e);
        }
    };

    info!(
        content_len = headless_response.content.len(),
        model = %headless_response.model,
        tool_calls = headless_response.tool_calls.len(),
        "Headless tool loop completed"
    );

    finalize_headless_turn(
        headless_response,
        streamed_to,
        headless_runner.as_ref(),
        &request,
        params,
        &prompt_text,
        llm_messages,
    )
    .await
}

/// The out-of-band key for a turn's signals. Two the chokepoint raises during
/// the ACP subprocess's tool calls are recorded and later consumed under it: a
/// Guardian block (#10) and the served-without-a-provider offer a
/// `get_activities` payload carries. It is the executor's turn token and the
/// turn's tenant, the very [`TurnKey`] the tool-host surface dispatches under,
/// so overlapping turns of one athlete keep apart (carnet#1404). `None` for an
/// executor bound to no turn, whose dispatches recorded nothing.
pub(crate) fn headless_turn_key(params: &ToolLoopParams<'_>) -> Option<TurnKey> {
    params
        .executor
        .turn_token()
        .map(|token| TurnKey::new(Some(params.tenant_id.as_uuid()), token))
}

/// Whether a consequential call reached the Guardian's gate under `params`' turn.
///
/// It is all a loop that failed leaves of a write it made before failing, so
/// its caller still knows sending the question again could repeat it.
#[must_use]
pub fn turn_attempted_write(params: &ToolLoopParams<'_>) -> bool {
    headless_turn_key(params).is_some_and(|key| {
        params
            .executor
            .resources
            .guardian_turns()
            .write_attempted(&key)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_llm::ObservedToolCall;

    fn reply(content: &str, tool_calls: Vec<ObservedToolCall>) -> HeadlessToolResponse {
        HeadlessToolResponse {
            content: content.to_owned(),
            model: "claude-sonnet-5.5".to_owned(),
            tool_calls,
            usage: None,
            finish_reason: Some("stop".to_owned()),
        }
    }

    /// A headless reply that asked for its tools as text blocks records
    /// their names on its usage row: the text loop it is handed to records
    /// only the calls it makes itself.
    #[test]
    fn a_reply_of_text_blocks_records_the_tools_it_asked_for() {
        let content = "<tool_call>\n{\"name\": \"get_activities\", \"arguments\": \
                       {\"after\": 1735689600}}\n</tool_call>\n<tool_call>\n\
                       {\"name\": \"search_food\", \"query\": \"rice\"}\n</tool_call>";

        assert_eq!(
            headless_tools_asked(&reply(content, Vec::new())),
            vec!["get_activities".to_owned(), "search_food".to_owned()],
            "every text block's tool, in order, must reach the usage row"
        );
    }

    /// The runtime's own calls win: a reply that made native calls and
    /// quotes a block in its prose is not counted twice.
    #[test]
    fn native_calls_are_recorded_as_the_runtime_reported_them() {
        let native = ObservedToolCall {
            id: "acp-tool-1".to_owned(),
            title: "get_stats".to_owned(),
            status: "Completed".to_owned(),
            ..ObservedToolCall::default()
        };
        let content = "<tool_call>{\"name\": \"get_activities\", \"arguments\": {}}</tool_call>";

        assert_eq!(
            headless_tools_asked(&reply(content, vec![native])),
            vec!["get_stats".to_owned()],
            "native calls win over a block quoted in prose"
        );
    }

    /// Prose with no block records no tool.
    #[test]
    fn a_plain_answer_records_no_tool() {
        assert_eq!(
            headless_tools_asked(&reply("Tu as roulé 0 km.", Vec::new())),
            Vec::<String>::new(),
            "a reply with no tool_call block names no tool"
        );
    }
}
