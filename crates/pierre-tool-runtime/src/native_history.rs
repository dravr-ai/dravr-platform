// ABOUTME: How a native tool round sits in the conversation — the calls the model made, each paired with its result
// ABOUTME: Folds those rounds back to plain text once the API loop is done, for every reader that knows only text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The calls a native round leaves behind
//!
//! A model calling tools natively writes its calls beside its text, not in it.
//! A history that keeps the text alone shows it results under a tool's name
//! and never the arguments it sent, so it cannot tell that it already asked:
//! it sent the same `get_activities` call until the turn's budget ran out
//! (carnet#2138). While the API loop runs, each round therefore carries its
//! calls, and each result names the call it answers.
//!
//! Only the API loop's providers read that pairing. The Copilot transports
//! take the last `User` message as the turn and leave out what follows it, and
//! the chat pipeline looks for results in `User` messages, so
//! [`fold_native_rounds`] turns the rounds back into text when the loop ends, and
//! for the closing call, which any tier of the chain may answer.

use pierre_llm::{ChatMessage, FunctionCall, MessageRole, ToolCallRequest};
use serde_json::json;

/// The longest function name every API tier takes back in a replayed call.
const MAX_REPLAYED_NAME_CHARS: usize = 64;

/// `name` as a provider takes it back in a replayed call: ASCII letters,
/// digits, `_` and `-`, never empty.
///
/// A model can call a name no tool has (`multi_tool_use.parallel`). The call
/// is refused and the model reads why, but a provider that checks the names in
/// the history would refuse the next request over it. A declared tool's name
/// already has this form.
fn replayable_name(name: &str) -> String {
    let replayed: String = name
        .chars()
        .take(MAX_REPLAYED_NAME_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if replayed.is_empty() {
        "unnamed_tool".to_owned()
    } else {
        replayed
    }
}

/// The calls of round `iteration`, each under an id its result will name.
///
/// The ids are the platform's own: a provider's are dropped before the loop
/// sees a call, and a provider only needs a pair to match. A replayed call's
/// arguments are a JSON object, so any other value goes back as `{}`: the
/// `null` a provider's unparsed arguments arrive as, or the list or string a
/// model sent in their place. The call's result already says what was missing.
pub(crate) fn round_calls(iteration: usize, calls: &[FunctionCall]) -> Vec<ToolCallRequest> {
    calls
        .iter()
        .enumerate()
        .map(|(at, call)| ToolCallRequest {
            id: format!("call_{iteration}_{at}"),
            function_name: replayable_name(&call.name),
            arguments: if call.args.is_object() {
                call.args.clone()
            } else {
                json!({})
            },
        })
        .collect()
}

/// The assistant message a native tool round leaves in the conversation: its
/// text, the calls it made and the provider's replay blocks.
pub(crate) fn assistant_round_message(
    text: &str,
    calls: Vec<ToolCallRequest>,
    replay_blocks: Option<Vec<serde_json::Value>>,
) -> ChatMessage {
    let mut message =
        ChatMessage::assistant(text).with_replay_blocks(replay_blocks.unwrap_or_default());
    message.tool_calls = Some(calls);
    message
}

/// Turn the native rounds in `llm_messages` back into plain text messages.
///
/// A result becomes a `User` message with the same content, and an assistant
/// message loses its calls. One left with neither text nor replay blocks goes,
/// since it would say nothing.
pub(crate) fn fold_native_rounds(llm_messages: &mut Vec<ChatMessage>) {
    llm_messages.retain_mut(|message| {
        if message.role == MessageRole::Tool {
            message.role = MessageRole::User;
            message.tool_call_id = None;
            message.name = None;
        }
        message.tool_calls.take().is_none()
            || !message.content.is_empty()
            || message.replay_blocks.is_some()
    });
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{assistant_round_message, fold_native_rounds, round_calls, ToolCallRequest};
    use pierre_llm::{ChatMessage, FunctionCall, MessageRole};

    fn calls(iteration: usize) -> Vec<ToolCallRequest> {
        round_calls(
            iteration,
            &[FunctionCall {
                name: "get_activities".to_owned(),
                args: json!({"limit": 50}),
            }],
        )
    }

    /// A round whose call ran a tool search keeps the search on the assistant
    /// message even with no text, so the next call does not search again and
    /// is not billed the prompt twice (carnet#1633).
    #[test]
    fn a_round_keeps_its_calls_and_replay_blocks_even_without_text() {
        let search = json!({"type": "server_tool_use", "id": "srvtoolu_1"});
        let message = assistant_round_message("", calls(0), Some(vec![search.clone()]));
        assert_eq!(
            message.replay_blocks,
            Some(vec![search]),
            "the round's search rides the next request"
        );
        assert_eq!(message.content, "", "a silent round gains no text");
        let kept = message.tool_calls.expect("the round's calls are kept");
        assert_eq!(
            kept[0].function_name, "get_activities",
            "the call names its tool"
        );
        assert_eq!(
            kept[0].arguments,
            json!({"limit": 50}),
            "the call carries the arguments the model sent"
        );
    }

    /// Arguments that did not parse are `null` by the time the loop sees them,
    /// and a model can send a list or a string instead of an object; replayed
    /// that way, a provider that wants an object refuses the request.
    #[test]
    fn arguments_that_are_not_an_object_go_back_as_an_empty_one() {
        for args in [Value::Null, json!(["strava"]), json!("strava")] {
            let call = FunctionCall {
                name: "get_athlete".to_owned(),
                args: args.clone(),
            };
            assert_eq!(
                round_calls(0, &[call])[0].arguments,
                json!({}),
                "{args} is not an object, so it is not replayed"
            );
        }
    }

    /// A name no tool has is refused at dispatch, so the model must be able to
    /// read that refusal: the replayed call carries a name a provider takes.
    #[test]
    fn a_name_no_provider_takes_back_is_replayed_in_a_form_it_does() {
        let replayed = |name: &str| {
            let call = FunctionCall {
                name: name.to_owned(),
                args: json!({}),
            };
            round_calls(0, &[call])[0].function_name.clone()
        };
        assert_eq!(
            replayed("get_activities"),
            "get_activities",
            "a declared tool keeps its name"
        );
        assert_eq!(
            replayed("multi_tool_use.parallel"),
            "multi_tool_use_parallel",
            "a character outside the accepted set is replaced"
        );
        assert_eq!(
            replayed(""),
            "unnamed_tool",
            "a call with no name is not replayed without one"
        );
        assert_eq!(
            replayed(&"a".repeat(65)).len(),
            64,
            "a name past the limit is cut to it"
        );
    }

    /// Two rounds of one turn never share an id, or a result would answer
    /// both.
    #[test]
    fn each_round_numbers_its_calls_apart() {
        assert_ne!(
            calls(0)[0].id,
            calls(1)[0].id,
            "the round is part of the id"
        );
    }

    /// After the loop every result is a `User` message again, a silent round
    /// leaves nothing, and text and searches stay.
    #[test]
    fn folding_leaves_text_messages_only() {
        let result = |id: &str| ChatMessage::tool("get_activities", id, "[Tool Result]");
        let search = json!({"type": "server_tool_use", "id": "srvtoolu_1"});
        let mut messages = vec![
            ChatMessage::user("my rides?"),
            assistant_round_message("", calls(0), None),
            result("call_0_0"),
            assistant_round_message("Looking further.", calls(1), None),
            result("call_1_0"),
            assistant_round_message("", calls(2), Some(vec![search])),
            result("call_2_0"),
        ];

        fold_native_rounds(&mut messages);

        let shape: Vec<(MessageRole, &str)> = messages
            .iter()
            .map(|message| (message.role, message.content.as_str()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (MessageRole::User, "my rides?"),
                (MessageRole::User, "[Tool Result]"),
                (MessageRole::Assistant, "Looking further."),
                (MessageRole::User, "[Tool Result]"),
                (MessageRole::Assistant, ""),
                (MessageRole::User, "[Tool Result]"),
            ],
            "results are user messages again and only a silent round is gone"
        );
        assert!(
            messages
                .iter()
                .all(|message| message.tool_calls.is_none() && message.tool_call_id.is_none()),
            "no half of a call and result pair outlives the loop"
        );
    }
}
