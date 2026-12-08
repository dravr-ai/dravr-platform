// ABOUTME: Attaches tool declarations to a request and lifts a response's tool calls into ChatResponseWithTools
// ABOUTME: Lives apart from the dispatch enum so deciding and speaking to a provider stay separate jobs

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The tool half of the provider boundary.
//!
//! `LlmProvider` has exactly one completion method — `complete()` — and it
//! returns embacle's `ChatResponse`, which already carries `tool_calls`. So a
//! provider reached through the trait can participate in tool calling without
//! any new trait method; what it needs is for the declarations to travel out
//! and the calls to travel back.
//!
//! The declarations are embacle's own `ToolDefinition`s and the calls are
//! embacle's `FunctionCall`s, so nothing is renamed on the way out or back.
//! These live here rather than in `provider.rs` because that file's job is
//! choosing which provider to ask, and this file's job is speaking to
//! whichever one was chosen — a dispatch enum that also owns the request and
//! response shapes ends up deciding what providers are capable of.

use embacle::types::{ToolCallRequest, ToolChoice, ToolDefinition};

use super::{ChatRequest, ChatResponse, ChatResponseWithTools, FunctionCall, Tool};

/// Flatten the tool surface into the declarations a request carries.
///
/// `Tool` groups many declarations; embacle's request takes one flat list.
fn tool_defs_from(tools: Option<Vec<Tool>>) -> Option<Vec<ToolDefinition>> {
    let defs: Vec<ToolDefinition> = tools?
        .into_iter()
        .flat_map(|t| t.function_declarations)
        .collect();
    (!defs.is_empty()).then_some(defs)
}

/// The calls a provider reported, as the tool loop dispatches them.
///
/// `ToolCallRequest.id` is dropped by embacle's own conversion: the tool loop
/// correlates by position and name.
fn function_calls_from(calls: Option<Vec<ToolCallRequest>>) -> Option<Vec<FunctionCall>> {
    let mapped: Vec<FunctionCall> = calls?.into_iter().map(FunctionCall::from).collect();
    (!mapped.is_empty()).then_some(mapped)
}

/// Clone `request` with the tool declarations attached, so a provider reached
/// through the trait's plain `complete()` still sees what it may call.
pub(crate) fn with_tool_defs(request: &ChatRequest, tools: Option<Vec<Tool>>) -> ChatRequest {
    tool_defs_from(tools).map_or_else(|| request.clone(), |defs| request.clone().with_tools(defs))
}

/// `request` declaring the turn's `tools` with none of them callable
/// (`tool_choice: none`).
///
/// A repair completion after the turn must not call a tool, yet sending no
/// tool block gives it a prefix that differs from the turn's from the first
/// byte, since the tools lead the cached prefix: every repair then wrote the
/// whole prompt to the cache again (carnet#2027). Declared and uncallable,
/// the tools change nothing the model may do, and the repair reads the turn's
/// cached tools and system prompt. A provider that caches by tier still
/// writes the messages again, since its tier for them is keyed on the tool
/// choice (Anthropic).
#[must_use]
pub fn with_uncallable_tools(request: ChatRequest, tools: &Tool) -> ChatRequest {
    match tool_defs_from(Some(vec![tools.clone()])) {
        Some(defs) => request.with_tools(defs).with_tool_choice(ToolChoice::None),
        None => request,
    }
}

impl ChatResponseWithTools {
    /// Lift a plain `ChatResponse` into the tool-carrying shape, preserving
    /// any tool calls the provider reported — the closing response of a
    /// streamed tool turn included.
    #[must_use]
    pub fn from_chat_response(response: ChatResponse) -> Self {
        Self {
            content: Some(response.content),
            model: response.model,
            usage: response.usage,
            function_calls: function_calls_from(response.tool_calls),
            finish_reason: response.finish_reason,
            warnings: response.warnings,
            replay_blocks: response.replay_blocks,
        }
    }
}

#[cfg(test)]
mod tests {
    use embacle::types::{ToolChoice, ToolDefinition};

    use super::{with_uncallable_tools, ChatRequest, Tool};
    use crate::ChatMessage;

    fn request() -> ChatRequest {
        ChatRequest::new(vec![ChatMessage::user("How was my week?")]).with_model("m")
    }

    /// A repair declares the turn's tools, so it reads the turn's cached tools
    /// and system prompt, and may call none of them.
    #[test]
    fn a_repair_declares_the_turns_tools_and_may_call_none() {
        let tools = Tool {
            function_declarations: vec![
                ToolDefinition::new("get_activities", "Read activities", None),
                ToolDefinition::new("get_sleep_sessions", "Read sleep", None)
                    .with_defer_loading(true),
            ],
        };
        let repaired = with_uncallable_tools(request(), &tools);
        let declared = repaired
            .tools
            .expect("bridge bug: the turn's tools were not declared on the repair");
        let shape = |defs: &[ToolDefinition]| -> Vec<(String, bool)> {
            defs.iter()
                .map(|def| (def.name.clone(), def.defer_loading))
                .collect()
        };
        assert_eq!(
            shape(&declared),
            shape(&tools.function_declarations),
            "bridge bug: the repair's tool block differs from the turn's, so its cached prefix is lost"
        );
        assert!(
            matches!(repaired.tool_choice, Some(ToolChoice::None)),
            "bridge bug: a repair may call a tool"
        );
    }

    /// A turn that offered no tool sends a repair with none, as before.
    #[test]
    fn a_turn_with_no_tool_sends_a_repair_with_none() {
        let repaired = with_uncallable_tools(
            request(),
            &Tool {
                function_declarations: Vec::new(),
            },
        );
        assert!(
            repaired.tools.is_none() && repaired.tool_choice.is_none(),
            "bridge bug: an empty tool surface added a tool block to the repair"
        );
    }
}
