// ABOUTME: Holds the server's one tool-to-step table to the tools a chat turn can call, both ways, and to the catalogue
// ABOUTME: A tool added without a step reads as "looking things up" on every client; this fails before an athlete sees it
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// The shipped tool set registers every category; a build with fewer
// categories offers fewer tools and is not that set.
#![cfg(feature = "tools-all")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Every tool a turn can call names its step, on the wire
//!
//! The web, the React Native app and the native app show what a running turn
//! is doing from the `step` key each tool `progress` frame carries
//! (carnet#1887). The server picks it from
//! `pierre_tool_runtime::turn_step::TOOL_STEPS`, so this suite builds the full
//! registry and holds that table to `chat_callable_schemas()` name for name,
//! and every key it can send to the five catalogues the clients translate it
//! with.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use embacle::types::RunnerError;
use pierre_llm::{HeadlessStreamEvent, HeadlessToolResponse, ObservedToolCall};
use pierre_mcp_server::tools::registry_builtin::register_builtin_tools;
use pierre_services::chat_stream::{TurnEvent, TurnProgress, TOOL_STATUS_IN_PROGRESS};
use pierre_tool_runtime::headless_stream::forward_headless_stream;
use pierre_tool_runtime::registry::ToolRegistry;
use pierre_tool_runtime::turn_step::{self, TurnStep, TOOL_STEPS};
use serde_json::Value;
use tokio::sync::mpsc;

const LOCALES: [&str; 5] = ["fr", "en", "es", "de", "pt"];

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    registry
}

fn chat_callable(registry: &ToolRegistry) -> BTreeSet<String> {
    let names: BTreeSet<String> = registry
        .chat_callable_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .collect();
    assert!(
        !names.is_empty(),
        "the full registry offers a chat turn no tool: the registry is broken"
    );
    names
}

/// The JSON of the `progress` frame the tool loops send for a call of `tool`.
fn tool_frame(tool: &str) -> Value {
    let event = TurnEvent::Progress(TurnProgress::tool(
        "call-1".to_owned(),
        tool.to_owned(),
        TOOL_STATUS_IN_PROGRESS.to_owned(),
        turn_step::for_tool(tool).key(),
    ));
    let (name, data) = event.frame();
    assert_eq!(
        name, "progress",
        "a bug: progress rides the `progress` frame"
    );
    serde_json::from_str(&data).expect("progress frame is JSON")
}

#[test]
fn every_tool_a_turn_can_call_rides_its_frame_with_a_step_of_its_own() {
    let callable = chat_callable(&registry());
    let generic = TurnStep::LookingUp.key();
    let unnamed: Vec<&String> = callable
        .iter()
        .filter(|tool| {
            let frame = tool_frame(tool);
            assert_eq!(
                frame["title"],
                tool.as_str(),
                "the tool id stays on the frame"
            );
            frame["step"].as_str().is_none_or(|step| step == generic)
        })
        .collect();
    assert!(
        unnamed.is_empty(),
        "chat-callable tools with no step of their own (add each to TOOL_STEPS in \
         crates/pierre-tool-runtime/src/turn_step.rs): {unnamed:?}"
    );
}

#[test]
fn the_step_table_names_only_tools_a_turn_can_call() {
    let registry = registry();
    let callable = chat_callable(&registry);
    let stale: Vec<&str> = TOOL_STEPS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !callable.contains(*name))
        .collect();
    assert!(
        stale.is_empty(),
        "TOOL_STEPS names tools no chat turn can call; drop them: {stale:?}"
    );
    let uncallable_named: Vec<&str> = registry
        .tool_names()
        .into_iter()
        .filter(|name| {
            !callable.contains(*name) && turn_step::for_tool(name) != TurnStep::LookingUp
        })
        .collect();
    assert!(
        uncallable_named.is_empty(),
        "a tool no turn can call reads as a step: {uncallable_named:?}"
    );
}

#[test]
fn every_step_names_a_tool_a_turn_can_call() {
    let callable = chat_callable(&registry());
    let used: BTreeSet<TurnStep> = callable
        .iter()
        .map(|tool| turn_step::for_tool(tool))
        .collect();
    let unused: Vec<&TurnStep> = TurnStep::ALL
        .iter()
        .filter(|step| **step != TurnStep::LookingUp && !used.contains(*step))
        .collect();
    assert!(
        unused.is_empty(),
        "steps no callable tool reads as; drop them: {unused:?}"
    );
}

fn leaf<'a>(bundle: &'a Value, key: &str) -> Option<&'a str> {
    key.split('.')
        .try_fold(bundle, |node, part| node.get(part))
        .and_then(Value::as_str)
}

#[test]
fn every_step_the_server_sends_has_words_in_all_five_locales() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/locales");
    let missing: Vec<String> = LOCALES
        .iter()
        .flat_map(|locale| {
            let path = root.join(locale).join("translation.json");
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
            let bundle: Value = serde_json::from_str(&text).unwrap();
            TurnStep::ALL
                .iter()
                .filter(|step| {
                    leaf(&bundle, step.key()).is_none_or(|words| words.trim().is_empty())
                })
                .map(|step| format!("{locale}:{}", step.key()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        missing.is_empty(),
        "step keys a client would render as the key itself: {missing:?}"
    );
}

fn observed(title: &str, name: Option<&str>) -> HeadlessStreamEvent {
    HeadlessStreamEvent::ToolCall(ObservedToolCall {
        id: "acp-1".to_owned(),
        title: title.to_owned(),
        status: "InProgress".to_owned(),
        name: name.map(str::to_owned),
        arguments: None,
        result: None,
    })
}

fn done() -> HeadlessStreamEvent {
    HeadlessStreamEvent::Done(HeadlessToolResponse {
        content: "Voilà.".to_owned(),
        model: "gpt-5".to_owned(),
        tool_calls: Vec::new(),
        usage: None,
        finish_reason: Some("stop".to_owned()),
    })
}

#[tokio::test]
async fn a_streamed_copilot_call_rides_its_frame_with_the_step_of_the_tool_it_names() {
    let events: Vec<Result<HeadlessStreamEvent, RunnerError>> = vec![
        Ok(observed("pierre__get_group_member_activities", None)),
        Ok(observed("Reading the plan", Some("get_training_plan"))),
        Ok(observed("bash", None)),
        Ok(done()),
    ];
    let (tx, mut rx) = mpsc::unbounded_channel();
    forward_headless_stream(Box::pin(tokio_stream::iter(events)), "", &tx)
        .await
        .expect("the stream ends with Done");

    let mut steps = Vec::new();
    while let Ok(event) = rx.try_recv() {
        let (name, data) = event.frame();
        if name == "progress" {
            let frame: Value = serde_json::from_str(&data).unwrap();
            steps.push((
                frame["title"].as_str().unwrap().to_owned(),
                frame["step"].as_str().unwrap().to_owned(),
            ));
        }
    }
    assert_eq!(
        steps,
        vec![
            (
                "pierre__get_group_member_activities".to_owned(),
                "chat.turn.step.readMemberActivities".to_owned()
            ),
            (
                "Reading the plan".to_owned(),
                "chat.turn.step.readPlan".to_owned()
            ),
            ("bash".to_owned(), "chat.turn.step.lookingUp".to_owned()),
        ],
        "a qualified title reads as its tool, a carried name wins, an unknown one is generic"
    );
}
