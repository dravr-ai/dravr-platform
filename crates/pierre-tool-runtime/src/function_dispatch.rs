// ABOUTME: Dispatches a batch of model-requested tool calls and reports what actually ran
// ABOUTME: The executed set is evidence; the requested set is only what the model asked for

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Batch tool dispatch, and the distinction between asked-for and ran.
//!
//! Every tool loop hands its model's requested calls here. What comes back
//! separates three things the loops used to conflate: the responses the model
//! is owed (one per request, including failures, so it can see its own
//! mistake), the out-of-band control signals that short-circuit the turn
//! (auth-required, Guardian denial), and the names of the
//! tools that actually succeeded.
//!
//! That last one is a security surface, not bookkeeping. It is the evidence
//! the anti-fabrication gate on agent visuals checks a cited `source_tool`
//! against, so it must contain nothing a tool did not actually produce.
//!
//! A turn the athlete watches also sees each call here as a step: a progress
//! frame when the call starts and another when it ends, in the ACP words the
//! Copilot turn reports its own calls in, so a client draws one trail
//! whichever loop ran. A call the Guardian blocked never ran, and
//! its closing frame says so ([`TOOL_STATUS_NOT_RUN`]) instead of checking it
//! off.

use std::collections::BTreeSet;

use tracing::{info, warn};
use uuid::Uuid;

use pierre_core::errors::AppError;
use pierre_core::models::{CarriedRead, TenantId};
use pierre_llm::{FunctionCall, FunctionResponse, Tool};
use pierre_providers::ai_scope;
use pierre_services::chat_stream::{TurnEventSink, TOOL_STATUS_IN_PROGRESS, TOOL_STATUS_NOT_RUN};

use crate::chat_catalogue;
use crate::clean_room::{self, HeldWrite};
use crate::protocol::types::{
    auth_required_provider, failed_dispatch, guardian_block_reason, metadata_str,
    stamped_state_block, state_block,
};
use crate::protocol::{UniversalExecutor, UniversalRequest, UniversalResponse};
use crate::protocols::ProtocolError;
use crate::tool_execution::{build_function_response, log_tool_response_size};
use crate::tool_loop_io::GuardianDenial;
use crate::tool_progress::{closing_status, report_call};

/// Output of [`execute_function_calls`].
///
/// Carries the function responses for the LLM plus an out-of-band signal
/// for the tool loop when one of the calls failed with
/// `AppError::ProviderAuthRequired`. The signal travels separately
/// because `FunctionResponse` drops the underlying
/// `UniversalResponse::metadata` to keep the LLM-visible payload minimal.
#[derive(Debug)]
pub struct ExecutedFunctionCalls {
    /// LLM-visible function responses, one per call in input order.
    pub responses: Vec<FunctionResponse>,
    /// Provider slug of the first tool that returned `ProviderAuthRequired`,
    /// or `None` if every call landed cleanly. The tool loop short-circuits
    /// on `Some(_)` and the chat pipeline mints a hosted-login URL.
    pub auth_required_provider: Option<String>,
    /// The first tool the runtime Guardian blocked in `enforce` mode, or
    /// `None` if no call was denied. The tool loop short-circuits on `Some(_)`
    /// and the chat pipeline renders a localized "blocked for safety" reply.
    /// Travels separately from `responses` because the in-band denial would
    /// otherwise be fed back to the LLM as an ordinary failed tool result.
    pub guardian_denied: Option<GuardianDenial>,
    /// Names of the tools that actually ran and succeeded, in call order.
    ///
    /// NOT the requested `function_calls`: a denial, a refusal, an error and a
    /// hallucinated name all appear there. The anti-fabrication gate on agent
    /// visuals checks a cited `source_tool` against this, and a citation met by
    /// a merely-attempted call is not evidence.
    pub executed: Vec<String>,
    /// The member reads the batch made, each with how it was made
    /// (carnet#1174, carnet#1511 call 19): what the round's rows carry.
    pub members_read: BTreeSet<CarriedRead>,
    /// The places in `responses` of the calls refused on the conversation's
    /// state ([`state_block`], carnet#2041): the round keeps their results
    /// in a row of their own, which never replays.
    pub refused_on_state: BTreeSet<usize>,
}

/// Lift a provider-emitted `{"parameters": {...}}` envelope off a tool call's
/// arguments, or `None` when the arguments are already flat.
///
/// Cohere's v1 tool-call format keyed arguments under `parameters`, and
/// command models still emit that shape on the v2 OpenAI-compatible surface.
/// Observed 2026-08-22 on the headless-fallback path: four consecutive
/// `get_group_member_activities` calls each carried
/// `{"parameters":{"member":...}}`, so the tool saw no `member` argument and
/// every retry died on the same "Missing required 'member'" error the model
/// could not repair. The envelope is lifted only when it is the sole key with
/// an object value and `tool_takes_parameters` is false, so a tool whose
/// schema really declares a top-level `parameters` argument (e.g.
/// `validate_configuration`) receives its call untouched.
#[must_use]
pub fn unwrap_parameters_envelope(
    args: &serde_json::Value,
    tool_takes_parameters: bool,
) -> Option<serde_json::Value> {
    if tool_takes_parameters {
        return None;
    }
    let obj = args.as_object()?;
    if obj.len() != 1 {
        return None;
    }
    let inner = obj.get("parameters")?;
    inner.is_object().then(|| inner.clone())
}

/// Execute a single MCP tool call and return the response.
///
/// Runs the Sprint C10 post-LLM allowlist check before dispatch so a
/// prompt-injected tool name that slipped past the catalog filter cannot
/// actually reach the tool handler. Tool execution errors are converted
/// to failed responses so the LLM can observe them in the next turn.
async fn execute_mcp_tool(
    executor: &UniversalExecutor,
    function_call: &FunctionCall,
    user_id: &str,
    tenant_id: TenantId,
) -> UniversalResponse {
    let declares_parameters = executor.tool_declares_property(&function_call.name, "parameters");
    let parameters = unwrap_parameters_envelope(&function_call.args, declares_parameters)
        .map_or_else(
            || function_call.args.clone(),
            |inner| {
                info!(
                    tool_name = %function_call.name,
                    "Lifted provider-emitted 'parameters' envelope off tool-call arguments"
                );
                inner
            },
        );
    // The tool-disable allowlist (formerly enforced here, chat-only) now runs
    // inside `UniversalExecutor::execute_tool` via the Guardian, so every
    // transport — not just chat — honours it, per tenant and per user. See
    // `guardian::caller_tool_enabled`.
    let request = UniversalRequest {
        tool_name: function_call.name.clone(),
        parameters: chat_catalogue::chat_arguments(parameters),
        user_id: user_id.to_owned(),
        protocol: "chat".to_owned(),
        tenant_id: Some(tenant_id.to_string()),
    };

    executor
        .execute_tool(request)
        .await
        .unwrap_or_else(|e| failed_dispatch(&e))
}

/// Read a Guardian block out of a failed tool response, if one is stamped
/// ([`guardian_block_reason`]'s trust rule).
fn capture_guardian_block(
    tool_name: &str,
    tool_response: &UniversalResponse,
) -> Option<GuardianDenial> {
    guardian_block_reason(tool_response)?;
    Some(GuardianDenial {
        tool_name: tool_name.to_owned(),
        reason: metadata_str(tool_response, "guardian_reason")
            .unwrap_or("denied")
            .to_owned(),
        // The turn's store holds these: `settle_turn_signals` reads them when the
        // loop returns, for this denial's own block record.
        committed: Vec::new(),
        unconfirmed: Vec::new(),
    })
}

/// The refusal of a call to `tool_name`, which the turn did not offer.
///
/// The shape a name the registry does not hold gets ([`ProtocolError::ToolNotFound`]),
/// counted against what the turn offered: to the model it is a name it was
/// never given. True of this turn's offer alone, so it is stamped as a
/// refusal the conversation's state caused ([`state_block`]): its row never
/// replays as a fact (carnet#2041).
#[must_use]
pub fn not_offered(tool_name: &str, offered_count: usize) -> UniversalResponse {
    stamped_state_block(failed_dispatch(&ProtocolError::ToolNotFound {
        tool_id: tool_name.to_owned(),
        available_count: offered_count,
    }))
}

/// Execute a batch of function calls via the MCP executor and return responses.
///
/// Only a name `offered` declares runs: a chat turn runs no tool its
/// catalogue did not offer (carnet#1511 design call 13). Any other name is
/// refused here, once, before the executor sees it ([`not_offered`]), so a
/// model talked into naming another tool (a prompt injection in a member's
/// room words) reaches nothing the turn's listing left out, whatever the
/// listing left it out for.
///
/// With a `sink`, each call is reported to it as a step while it runs: a
/// started frame before dispatch, a closing one after (see the module docs).
/// The call's id is minted here, unique across the turn, since the provider's
/// own call id does not survive into a [`FunctionCall`].
///
/// A write the turn's reads of other members hold is answered pending by
/// dispatch, on a turn with a clean-room writer: once the batch is
/// dispatched, its clean room runs here, on the same task, and its answer
/// takes the pending one's place, its reads the batch's (carnet#2041). A
/// batch that ends early (a Guardian block, a reconnect) runs none, and the
/// held call counts as neither a write nor a tool that ran.
///
/// # Errors
///
/// Returns error if any tool execution produces an unrecoverable failure.
pub async fn execute_function_calls(
    executor: &UniversalExecutor,
    offered: &Tool,
    function_calls: &[FunctionCall],
    user_id: &str,
    tenant_id: TenantId,
    sink: Option<&TurnEventSink>,
) -> Result<ExecutedFunctionCalls, AppError> {
    let batch = Batch {
        executor,
        function_calls,
        tenant_id,
        sink,
    };
    let (executed, members_read) =
        ai_scope::reading_members(Box::pin(run_and_settle(batch, offered, user_id))).await;
    let mut executed = executed?;
    executed.members_read = members_read;
    Ok(executed)
}

/// One batch of a turn's calls, as its settling reads it.
#[derive(Clone, Copy)]
struct Batch<'calls> {
    executor: &'calls UniversalExecutor,
    function_calls: &'calls [FunctionCall],
    tenant_id: TenantId,
    sink: Option<&'calls TurnEventSink>,
}

/// A call dispatch answered pending: where its answer and its name go.
#[derive(Debug)]
struct PendingCall {
    /// Its place among the batch's calls and answers.
    index: usize,
    /// How many calls before it ran.
    ran_before: usize,
    /// The id its steps were reported under.
    call_id: String,
}

/// [`run_function_calls`], then the clean room a pending answer waits on.
async fn run_and_settle(
    batch: Batch<'_>,
    offered: &Tool,
    user_id: &str,
) -> Result<ExecutedFunctionCalls, AppError> {
    let (round, held) =
        clean_room::settling_round(Box::pin(run_function_calls(batch, offered, user_id))).await;
    let (mut executed, pending) = round?;
    if let (Some(pending), Some(held)) = (pending, held) {
        Box::pin(settle_pending(batch, &pending, held, &mut executed)).await;
    }
    Ok(executed)
}

/// Put the clean room's answer to `held` in `pending`'s place, or, when the
/// batch ended early, drop it: the turn's one clean room is spent.
async fn settle_pending(
    batch: Batch<'_>,
    pending: &PendingCall,
    held: HeldWrite,
    executed: &mut ExecutedFunctionCalls,
) {
    let Some(call) = batch.function_calls.get(pending.index) else {
        return;
    };
    if executed.guardian_denied.is_some() || executed.auth_required_provider.is_some() {
        report_call(
            batch.sink,
            &pending.call_id,
            &call.name,
            TOOL_STATUS_NOT_RUN,
        );
        return;
    }
    let Some(answer) = batch
        .executor
        .compose_pending_write(held, batch.tenant_id.as_uuid())
        .await
    else {
        return;
    };
    report_call(
        batch.sink,
        &pending.call_id,
        &call.name,
        closing_status(&answer),
    );
    if executed.auth_required_provider.is_none() {
        executed.auth_required_provider = auth_required_provider(&answer);
    }
    if executed.guardian_denied.is_none() {
        executed.guardian_denied = capture_guardian_block(&call.name, &answer);
    }
    if answer.success && !clean_room::wrote_nothing(&answer) {
        let at = pending.ran_before.min(executed.executed.len());
        executed.executed.insert(at, call.name.clone());
    }
    if state_block(&answer) {
        executed.refused_on_state.insert(pending.index);
    }
    // Logged here, as the batch logs each call it answers: a clean room
    // returns on its write's answer before its own batch logs it.
    let response = build_function_response(call, &answer);
    log_tool_response_size(&response);
    if !answer.success {
        warn!(
            tool_name = %call.name,
            error = %response.response,
            "Tool call failed; error payload returned to the model"
        );
    }
    if let Some(slot) = executed.responses.get_mut(pending.index) {
        *slot = response;
    }
}

/// [`execute_function_calls`]' body, inside the scope that collects the
/// members the batch read: the batch's answers, and the call dispatch
/// answered pending, if one was.
async fn run_function_calls(
    batch: Batch<'_>,
    offered: &Tool,
    user_id: &str,
) -> Result<(ExecutedFunctionCalls, Option<PendingCall>), AppError> {
    let Batch {
        executor,
        function_calls,
        tenant_id,
        sink,
    } = batch;
    let mut responses = Vec::with_capacity(function_calls.len());
    let mut executed: Vec<String> = Vec::new();
    let mut dead_provider: Option<String> = None;
    let mut guardian_denied: Option<GuardianDenial> = None;
    let mut pending: Option<PendingCall> = None;
    let mut refused_on_state = BTreeSet::new();
    for function_call in function_calls {
        info!(
            tool_name = %function_call.name,
            args = %function_call.args,
            "Executing tool"
        );
        let call_id = Uuid::new_v4().to_string();
        report_call(sink, &call_id, &function_call.name, TOOL_STATUS_IN_PROGRESS);
        let tool_response =
            execute_offered_tool(executor, offered, function_call, user_id, tenant_id).await;
        // A held write's step closes once its clean room answers.
        if clean_room::is_pending(&tool_response) && pending.is_none() {
            pending = Some(PendingCall {
                index: responses.len(),
                ran_before: executed.len(),
                call_id,
            });
            responses.push(build_function_response(function_call, &tool_response));
            continue;
        }
        report_call(
            sink,
            &call_id,
            &function_call.name,
            closing_status(&tool_response),
        );

        // Capture the auth-required provider before building the
        // `FunctionResponse`, which intentionally drops `metadata` (the LLM
        // doesn't need it). First tool to trip wins so we don't lose it across
        // a multi-tool batch.
        if dead_provider.is_none() {
            dead_provider = auth_required_provider(&tool_response);
        }

        // Capture the first Guardian denial (enforce mode) before
        // `build_function_response` reshapes the payload. First to trip wins
        // across the batch.
        if guardian_denied.is_none() {
            guardian_denied = capture_guardian_block(&function_call.name, &tool_response);
        }

        let func_response = build_function_response(function_call, &tool_response);

        log_tool_response_size(&func_response);

        // A failed call's error payload travels only to the model, which may
        // silently retry around it — without this line admins see four
        // `success=false` events and an 88-byte response size but never the
        // reason (the 2026-08-22 Cohere `parameters`-envelope outage took a
        // log-archaeology session to diagnose for exactly this gap). Tool
        // error strings are already model-visible user-facing text, so they
        // are safe at WARN.
        if !tool_response.success {
            warn!(
                tool_name = %function_call.name,
                error = %func_response.response,
                "Tool call failed; error payload returned to the model"
            );
        }

        // Beside the notify event reporting the same flag, so evidence and
        // admin log cannot disagree about what ran.
        if tool_response.success {
            executed.push(function_call.name.clone());
        }
        if state_block(&tool_response) {
            refused_on_state.insert(responses.len());
        }

        responses.push(func_response);

        // P4: once the Guardian denies a tool in this batch, stop — do not
        // execute the remaining siblings (they would commit side effects while
        // the user is shown a "blocked" reply). The turn short-circuits anyway.
        if guardian_denied.is_some() {
            break;
        }
    }
    Ok((
        ExecutedFunctionCalls {
            responses,
            auth_required_provider: dead_provider,
            guardian_denied,
            executed,
            members_read: BTreeSet::new(),
            refused_on_state,
        },
        pending,
    ))
}

/// Run `function_call` when `offered` declares it, else refuse it
/// ([`not_offered`]) without reaching the executor.
async fn execute_offered_tool(
    executor: &UniversalExecutor,
    offered: &Tool,
    function_call: &FunctionCall,
    user_id: &str,
    tenant_id: TenantId,
) -> UniversalResponse {
    if offers(offered, &function_call.name) {
        return execute_mcp_tool(executor, function_call, user_id, tenant_id).await;
    }
    warn!(
        tool_name = %function_call.name,
        "Tool call refused: the turn did not offer it"
    );
    not_offered(&function_call.name, offered.function_declarations.len())
}

/// Whether `offered` declares `tool_name`, deferred or loaded.
fn offers(offered: &Tool, tool_name: &str) -> bool {
    offered
        .function_declarations
        .iter()
        .any(|declaration| declaration.name == tool_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_the_turn_did_not_offer_is_refused_on_the_turns_state() {
        let refused = not_offered("list_agents", 12);
        assert!(
            !refused.success,
            "bug: a call the turn did not offer reads as run"
        );
        assert!(
            state_block(&refused),
            "bug: the refusal is not stamped, so a later turn reads the tool as missing"
        );
        assert!(
            refused
                .error
                .as_deref()
                .is_some_and(|error| error.contains("list_agents")),
            "bug: the refusal does not name the tool the model called: {:?}",
            refused.error
        );
    }
}
