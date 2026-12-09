// ABOUTME: The native tool declarations — one declared set, a names-only index of it, byte-stable order
// ABOUTME: A guided walk does not narrow them (carnet#1256); deferral loads a tested core, the rest by name
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! What the model is told it can call.
//!
//! Inside the prompt there is ONE advertisement surface: the native
//! declarations built by `build_mcp_tools` at Stage 13, which both the API
//! providers and embacle's text catalogue derive from, plus the names-only
//! index generated from the same source. A guided walk does not narrow the
//! set, because the tools block heads every cached prefix and changing it on a
//! walk's first and last turn re-wrote the whole prefix (carnet#1256).
//!
//! The two listings an agent reads off-prompt are pinned beside their own
//! surfaces: the ACP loopback in `tool_surface_cutover_test.rs`, `/mcp`
//! `tools/list` in `mcp_advertised_surface_test.rs`. Which flows refuse the
//! save is pinned in `guided_flow.rs`'s unit tests; the refusal itself in
//! `training_plan_tools_test.rs`.

use pierre_config::environment::ServerConfig;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::tools::registry_builtin::register_builtin_tools;
use pierre_tool_runtime::chat_catalogue::{
    self, build_mcp_tools, defer_beyond_core, SwitchedOff, LOADED_CORE,
};
use pierre_tool_runtime::coach_seat::{MemberReads, TurnSeat};
use pierre_tool_runtime::registry::ToolRegistry;
use pierre_tool_runtime::tool_access::CallerRole;
use std::sync::Arc;

fn full_registry() -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    Arc::new(registry)
}

/// The declared tool names the provider sees on every turn, a walk's included.
fn declared_names(registry: &Arc<ToolRegistry>) -> Vec<String> {
    build_mcp_tools(registry)
        .function_declarations
        .into_iter()
        .map(|decl| decl.name)
        .collect()
}

/// The plan-writing tool is declared, so a walk reaches it and is refused
/// rather than never seeing it. A declaration missing from the registry would
/// make the refusal untested on the path the model actually takes.
#[test]
fn the_plan_writing_tool_is_declared() {
    let registry = full_registry();
    assert!(
        declared_names(&registry)
            .iter()
            .any(|d| d == "save_training_plan"),
        "save_training_plan must be natively declared"
    );
}

/// The boundary statement itself must name no tool.
///
/// Stage 7a.2 generated a prose list for months: a line per tool, 11,763
/// characters beside embacle's 16,127-character catalogue of the same ~58
/// tools. Worse than the size, it was built from `all_schemas()` while
/// the declarations came from `chat_callable_schemas()`, so it advertised
/// categories the agent could not call on any path.
///
/// A names-only index generated from the declarations' own source is back
/// alongside the boundary — see
/// `the_tool_index_is_exactly_the_declared_set`, which asserts the property
/// that makes that safe. This test guards the other half: the boundary PROSE
/// stays tool-free. Prose is what cannot be regenerated, so prose is what must
/// never name a tool.
#[test]
fn the_prompt_carries_no_second_tool_list() {
    use pierre_chat_pipeline::stages::prompt_builder::TOOL_BOUNDARY;

    let registry = full_registry();
    for name in declared_names(&registry) {
        assert!(
            !TOOL_BOUNDARY.contains(&name),
            "TOOL_BOUNDARY names {name} — it must state the boundary without \
             listing tools, or it becomes the second list again"
        );
    }
    assert!(
        TOOL_BOUNDARY.contains("cannot browse the web"),
        "the closed-world statement must survive: it is the only place that says \
         a missing capability should be admitted rather than invented"
    );
}

/// The surviving advertisement surface must be populated.
///
/// `TOOL_BOUNDARY` tells the agent to look its tools up before claiming it has
/// none. Deleting the prose list made the declarations the only place there is
/// to look: if they ever come back empty, the agent is told to check a surface
/// that holds nothing, and every capability question resolves to a denial. The
/// duplication used to mask that; it does not any more.
///
/// The rendering and injection downstream of here are covered in
/// `chat_tool_loop_test` (`test_generate_tool_catalog_has_tools`,
/// `test_inject_tool_catalog_appends_to_system`). What was untested is the
/// input to that path — that `build_mcp_tools` yields real tools at all — which
/// is the half that goes silent if a filter or a category list is wrong.
///
/// Counterpart to `the_prompt_carries_no_second_tool_list`: that one says the
/// platform must not list tools, this says something else must.
/// The boundary must not put the athlete's own connected platforms outside it.
///
/// Live incident 2026-08-26 (Telegram, two athletes): the agent answered «je
/// n'ai pas d'outil qui écrit vers intervals.icu» with zero tool calls, about
/// `prescribe_workout` — shipped the day before, chat-callable, and doing
/// exactly that. It was not hallucinating. `TOOL_BOUNDARY` said it could not
/// "use third-party services", and Intervals.icu is one; it obeyed.
///
/// The same model searches out `save_training_plan` unprompted — that name
/// appears in no prompt in dravr-contremaitre — so discovery was never the
/// defect. Being told the athlete's connected accounts belong to someone else
/// was. These two assertions pin the repair: no blanket ban that swallows a
/// connected platform, and an explicit instruction to look before denying.
#[test]
fn the_boundary_does_not_disown_the_athletes_connected_platforms() {
    use pierre_chat_pipeline::stages::prompt_builder::TOOL_BOUNDARY;

    let lower = TOOL_BOUNDARY.to_lowercase();
    assert!(
        !lower.contains("use third-party services"),
        "TOOL_BOUNDARY bans 'third-party services' outright. The athlete's \
         connected provider IS a third-party service, so this sentence tells \
         the coach its own calendar-write tool is off-limits — the 2026-08-26 \
         denial. Scope the prohibition to services the athlete has NOT connected."
    );
    assert!(
        lower.contains("connected"),
        "TOOL_BOUNDARY must say the athlete's connected accounts are inside the \
         boundary; without it, the open-internet prohibition reads as covering \
         them"
    );
    assert!(
        lower.contains("look") || lower.contains("check"),
        "TOOL_BOUNDARY must tell the coach to look its tools up before claiming \
         it has none — under MCP tool calling the catalogue is not in the \
         prompt, so an unchecked denial is the default failure"
    );
}

/// `TOOL_BOUNDARY` and the names-only index are concatenated into one system
/// prompt by `prompt_assembly` (`"{base_prompt}\n\n{TOOL_BOUNDARY}{index}"`),
/// so a boundary sentence claiming the tools are absent from the prompt is
/// contradicted two lines later by the prompt listing every one of them.
///
/// That is the same defect as the 2026-08-26 denial, pointing the other way:
/// there the prompt promised a description it did not carry, here it denied one
/// it did. Both teach the agent that the prompt's account of its own tools
/// cannot be trusted. The boundary may say the prompt withholds what a tool
/// *does* — the index says so itself — but not that it withholds the names.
#[test]
fn the_boundary_does_not_deny_the_index_that_follows_it() {
    use pierre_chat_pipeline::stages::prompt_builder::{render_tool_index, TOOL_BOUNDARY};

    let names = vec![
        "get_activities".to_owned(),
        "prescribe_workout".to_owned(),
        "save_training_plan".to_owned(),
    ];
    let index = render_tool_index(&names, true);
    assert!(
        index.contains("prescribe_workout"),
        "the index must actually name the tools, or this test proves nothing"
    );

    let lower = TOOL_BOUNDARY.to_lowercase();
    for denial in [
        "not all listed in this prompt",
        "are not listed in this prompt",
        "not listed in this prompt",
    ] {
        assert!(
            !lower.contains(denial),
            "TOOL_BOUNDARY says \"{denial}\" while render_tool_index appends \
             every callable name directly after it. One of the two is lying to \
             the coach about its own prompt."
        );
    }
}

#[test]
fn the_surviving_advertisement_surface_is_populated() {
    let registry = full_registry();
    let declared = declared_names(&registry);

    assert!(
        declared.len() > 20,
        "the declarations are now the ONLY advertisement surface, and only {} \
         tools reached it — an empty or near-empty set means the coach is told \
         nothing about its tools while TOOL_BOUNDARY claims they are described",
        declared.len()
    );

    for expected in ["get_activities", "get_athlete", "save_training_plan"] {
        assert!(
            declared.iter().any(|d| d == expected),
            "{expected} must be advertised — with the prose list deleted, a tool \
             missing from the declarations is invisible to the coach"
        );
    }
}

/// The index and the declarations must be the same set, not two aligned sets.
///
/// The deleted list's defect was never that it existed — it was that it read
/// `all_schemas()` while the declarations read
/// `chat_callable_schemas()`. Two sources drift, and discipline does not stop
/// it; this file exists because it did not.
///
/// So the index is generated from the declarations' own source, and this
/// asserts the consequence: every declared tool appears, and the block carries
/// names only. A capability question is then answered by reading the prompt
/// rather than guessing — which is what the agent failed to do on 2026-08-26,
/// telling two athletes it had no tool to write to Intervals.icu, with zero
/// tool calls, about a tool it had.
///
/// With deferred loading the index is also the only place the model sees the
/// names of the tools whose schemas are not loaded, so a missing name there is
/// a tool the model cannot find (carnet#406).
#[test]
fn the_tool_index_is_exactly_the_declared_set() {
    use pierre_chat_pipeline::stages::prompt_builder::render_tool_index;

    let registry = full_registry();
    let declared = declared_names(&registry);
    assert!(
        !declared.is_empty(),
        "the registry declares no chat-callable tools — the index below would be \
         empty and every capability question would resolve to a denial"
    );

    let index = render_tool_index(&declared, true);
    assert!(
        !index.is_empty(),
        "a non-empty declaration set must render a non-empty index"
    );

    for name in &declared {
        assert!(
            index.contains(name.as_str()),
            "{name} is declared to the model but missing from the index — the two \
             have drifted, which is the exact defect that deleted the last list"
        );
    }

    // Names only. A description leaking in would make this the prose list again,
    // and put the schema text on a second maintenance path.
    for decl in build_mcp_tools(&registry).function_declarations {
        if decl.description.len() > 40 {
            assert!(
                !index.contains(decl.description.as_str()),
                "the index carries {}'s description — it must carry names only",
                decl.name
            );
        }
    }

    // Sorted, so the block is byte-stable turn to turn: this sits in the prompt
    // prefix, and a prefix that reorders cannot be cached.
    // The names line is the last non-empty one; the prose above it also contains
    // commas, so match on position rather than punctuation.
    let names_line = index
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim();
    let rendered: Vec<&str> = names_line.split(", ").collect();
    let mut expected = rendered.clone();
    expected.sort_unstable();
    assert_eq!(
        rendered, expected,
        "the index must be sorted, or the prompt prefix changes between turns"
    );
}

/// The wire `tools` array must be byte-stable across processes.
///
/// `build_mcp_tools` hands `chat_callable_schemas()` straight to the provider as
/// the `tools` array, and `tools` renders BEFORE `system` in every provider's
/// cache prefix — so its order decides whether anything downstream of it can be
/// cached at all.
///
/// The registry stores tools in a `HashMap`, whose iteration order is seeded per
/// instance: stable inside one process, different in the next. Two Cloud Run
/// replicas therefore served the same catalogue in two different orders, and an
/// athlete whose consecutive turns landed on different instances could never hit
/// a prompt cache — the first bytes of the prefix disagreed.
///
/// This is provider-agnostic. It defeats implicit prefix caching (OpenAI-style,
/// which needs only a stable prefix) and explicit `cache_control` breakpoints
/// (Anthropic-style) equally, so it would follow us off ACP onto any provider.
#[test]
fn the_wire_tool_array_is_deterministically_ordered() {
    let registry = full_registry();
    let names: Vec<String> = build_mcp_tools(&registry)
        .function_declarations
        .into_iter()
        .map(|d| d.name)
        .collect();

    assert!(
        names.len() > 1,
        "need more than one tool for ordering to mean anything; got {}",
        names.len()
    );

    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(
        names, sorted,
        "the tools array is not sorted, so its order comes from HashMap seeding \
         and differs between replicas — every prompt cache misses on the first \
         bytes of the prefix"
    );

    // Two reads of the same registry must agree, or nothing downstream is stable
    // even within one process.
    let again: Vec<String> = build_mcp_tools(&registry)
        .function_declarations
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, again, "two reads of one registry disagreed");
}

/// Every name in the loaded core is a declared tool. A renamed or dropped core
/// tool would leave the core one short without anything failing, and the turn
/// that needs it would pay a search for what was meant to be loaded.
#[test]
fn every_loaded_core_tool_is_declared() {
    let declared = declared_names(&full_registry());

    for core in LOADED_CORE {
        assert!(
            declared.iter().any(|name| name == core),
            "LOADED_CORE names {core}, which no chat-callable tool is"
        );
    }
}

/// With deferral, exactly the tools outside the core are deferred: the core
/// is what a typical turn needs loaded, and every other tool is one search
/// away.
#[test]
fn deferral_loads_the_core_and_defers_everything_else() {
    let registry = full_registry();
    let mut tools = build_mcp_tools(&registry);
    defer_beyond_core(&mut tools);

    let (loaded, deferred): (Vec<_>, Vec<_>) = tools
        .function_declarations
        .iter()
        .partition(|decl| !decl.defer_loading);
    let mut loaded: Vec<&str> = loaded.iter().map(|decl| decl.name.as_str()).collect();
    loaded.sort_unstable();
    let mut core = LOADED_CORE.to_vec();
    core.sort_unstable();
    assert_eq!(
        loaded, core,
        "the loaded tools are the core, no more and no less"
    );
    assert!(
        deferred.iter().any(|decl| decl.name == "search_recipes"),
        "the dinner incident's tool must be deferred, not dropped"
    );
}

/// The deferral-aware index says how to reach a tool whose parameters are not
/// loaded: by its exact name through the tool search, never by guessing. The
/// probe on 2026-10-29 found a model given only names called deferred tools
/// with invented arguments.
#[test]
fn the_on_demand_index_says_to_load_by_exact_name() {
    use pierre_chat_pipeline::stages::prompt_builder::render_tool_index;

    let names = vec!["get_activities".to_owned(), "search_recipes".to_owned()];
    let on_demand = render_tool_index(&names, true);
    let loaded = render_tool_index(&names, false);

    assert!(
        on_demand.contains("tool search by its exact name"),
        "the on-demand index must say to load a tool by its exact name: {on_demand}"
    );
    assert!(
        on_demand.contains("^search_recipes$"),
        "the on-demand index must show an exact-name search pattern: {on_demand}"
    );
    assert!(
        on_demand.contains("never guess its parameters"),
        "the on-demand index must forbid guessing parameters: {on_demand}"
    );
    assert!(
        !loaded.contains("tool search"),
        "with every tool loaded the index must not mention a tool search: {loaded}"
    );
}

/// The coach's seat withholds every core tool, so it offers no core and
/// nothing on it is deferred: its narrow set goes out loaded, and a coach turn
/// reaches its group tools without a search.
#[test]
fn on_the_coachs_seat_nothing_is_deferred() {
    let registry = full_registry();
    let mut tools = chat_catalogue::declarations(chat_catalogue::offered_schemas(
        &registry,
        &chat_catalogue::TurnListing::new(TurnSeat::Coach, SwitchedOff::default()),
        chat_catalogue::OfferedTo {
            transport: Some(Transport::WebApp),
            grant: &OAuthScope::self_grant(),
            // The role the turn service resolves in the app for a human
            // coach, who alone holds the coach's seat with coach access.
            role: CallerRole {
                admin: false,
                coach: true,
            },
            readers: chat_catalogue::TurnReaders::CallerAlone,
            member_reads: MemberReads::default(),
        },
        &ServerConfig::default(),
    ));
    assert!(
        tools
            .function_declarations
            .iter()
            .any(|decl| decl.name == "get_group_member_plan_status"),
        "premise: the coach's seat offers its plan view"
    );

    defer_beyond_core(&mut tools);

    assert!(
        tools
            .function_declarations
            .iter()
            .all(|decl| !decl.defer_loading),
        "a coach-seat tool was deferred: {:?}",
        tools
            .function_declarations
            .iter()
            .filter(|decl| decl.defer_loading)
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>()
    );
}

/// carnet#1422: no declaration a chat turn is offered requires an argument
/// it does not declare. Every listing that withholds `athlete` takes it out
/// of `properties` and `required` together, in every room, over every
/// transport, for every seat and role: a tool whose `athlete` is required
/// (`propose_athlete_link`) declared without it tells the model the call
/// needs what it cannot send, and a strict provider rejects the whole array.
#[test]
fn no_offered_declaration_requires_an_argument_it_does_not_declare() {
    let registry = full_registry();
    let config = ServerConfig::default();
    let transports = [
        Some(Transport::WebApp),
        Some(Transport::MobileApp),
        Some(Transport::Messaging),
        Some(Transport::PlatformJob),
        Some(Transport::McpHttp),
        Some(Transport::A2a),
        Some(Transport::ApiKey),
        None,
    ];
    let readers = [
        chat_catalogue::TurnReaders::CallerAlone,
        chat_catalogue::TurnReaders::CoachedRoom,
        chat_catalogue::TurnReaders::GroupRoom,
        chat_catalogue::TurnReaders::Others,
    ];
    let roles = [
        CallerRole::default(),
        CallerRole {
            admin: false,
            coach: true,
        },
        CallerRole {
            admin: true,
            coach: false,
        },
        CallerRole {
            admin: true,
            coach: true,
        },
    ];
    let grants = [
        OAuthScope::self_grant(),
        vec![OAuthScope::FitnessRead, OAuthScope::ProfileRead],
    ];
    let mut checked = 0_usize;
    let mut malformed = Vec::new();
    for transport in transports {
        for seat in [TurnSeat::Subject, TurnSeat::Coach, TurnSeat::AthleteThread] {
            for role in roles {
                for readers in readers {
                    for grant in &grants {
                        let schemas = chat_catalogue::offered_schemas(
                            &registry,
                            &chat_catalogue::TurnListing::new(seat, SwitchedOff::default()),
                            chat_catalogue::OfferedTo {
                                transport,
                                grant,
                                role,
                                readers,
                                member_reads: MemberReads::default(),
                            },
                            &config,
                        );
                        for schema in schemas {
                            checked += 1;
                            let declared = schema.input_schema.properties.as_ref();
                            for name in schema.input_schema.required.iter().flatten() {
                                if !declared.is_some_and(|properties| properties.contains_key(name))
                                {
                                    malformed.push(format!(
                                        "{transport:?}/{seat:?}/{role:?}/{readers:?}: {} requires `{name}`",
                                        schema.name
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 0, "premise: the listings offered tools to check");
    assert!(
        malformed.is_empty(),
        "a declaration requires an argument it does not declare: {malformed:#?}"
    );
}
