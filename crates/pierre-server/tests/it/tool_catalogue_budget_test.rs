// ABOUTME: Byte budget on the chat tool catalogue, the largest share of a cold prompt (carnet#1196)
// ABOUTME: Fails over budget, and well under it, so a saving lowers the budget in the same commit
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Every chat turn sends the whole chat-callable catalogue. On 2026-10-26 it
//! was an estimated two thirds of a 62,199-token cold prompt, re-sent in every
//! call's prefix and written to cache once per model on every cold turn. On a
//! model that defers (Opus), every tool outside the loaded core is sent
//! deferred (carnet#406), so a
//! provider with tool search holds only the core in context, and the rest
//! costs only on the turns that load it. Two budgets follow: the whole
//! catalogue, which every provider without tool search still receives in
//! context, and the loaded prefix, which is what a deferred turn pays.
//!
//! The unit is bytes of the compact Anthropic wire shape: CI computes it
//! without a provider key, and it does not move when a tokenizer does. The
//! boot log (`tool_catalogue_size`) and every turn's dispatch line report the
//! same measurement from production. This test sees the compiled-in
//! descriptions only; a contremaitre overlay can make the wire larger or
//! smaller than what is counted here.
//!
//! The budget is a ratchet. Going over it fails, and so does falling more than
//! [`RATCHET_SLACK_BYTES`] under it: a change that saves bytes lowers the
//! budget in the same commit, so the saving cannot be spent again unseen.

use pierre_mcp_server::tools::registry_builtin::register_builtin_tools;
use pierre_tool_runtime::chat_catalogue::{
    build_mcp_tools, defer_beyond_core, measure_catalogue, CatalogueSize,
};
use pierre_tool_runtime::registry::ToolRegistry;

use crate::common;

/// Bytes the chat catalogue may take on the wire. It measured 112,728 bytes
/// (88 tools, ~44k estimated tokens) on 2026-10-27; carnet#1196 rewrote every
/// long description to its purpose, routing and rules, against a target of a
/// fifth under that, about 90,000. The test prints the current size.
///
/// 2026-10-28: 94,750 → 95,100 for `get_group_member_plan_status` (carnet#1244),
/// the coach seat's one plan read, kept to a single argument and a two-line
/// description (~330 bytes).
///
/// 2026-11-02: 95,100 → 92,950. `format` is withheld from the 27 chat tools
/// that declared it (carnet#1314); measured 92,914.
///
/// 2026-11-05: 92,950 → 93,400 for `set_preferred_calendar` (carnet#1393), the
/// athlete's answer when a push with several calendars asks which, kept to a
/// one-line description and two short arguments; the push tools' `provider`
/// text was tightened to its old length. Measured 93,370 (~456 bytes).
///
/// 2026-11-11: 93,400 → 93,850 for the parametric workout families
/// (carnet#1465): `prescribe_workout`'s `preset`, `sport` and
/// `template_params`, and `save_training_plan`'s `template_preset` plus three
/// `template_params` keys (`set_rest_seconds`, `pacing`, `anchor`), each cut to
/// a few words before measuring. Measured 93,810 (~440 bytes).
///
/// 2026-11-11: 93,850 → 95,000 for per-sport physiology anchors
/// (carnet#1496): `set_physiology`'s `sport_anchors`, one array of objects
/// whose ten fields carry the value, its range, kind, method (MAP's
/// definition), source, day and confidence the workout families resolve on.
/// Every field was cut to a few words before measuring, which saved 231
/// bytes. Measured 94,967 (~1,160 bytes).
///
/// 2026-11-13: 95,000 → 95,450 for the history walk (carnet#1482):
/// `get_stats` and `get_training_history` read one stored window behind one
/// `Coverage`, and their arguments now say what an incomplete window means.
/// Measured 95,022 (~55 bytes).
///
/// 2026-11-14: 95,450 → 95,900 for `get_segment_history` (carnet#1483), one
/// segment's efforts across the athlete's activities: five string arguments
/// cut to a few words each, and a description that says how to read its
/// coverage, whose first draft was cut by 202 bytes. Measured 95,871 (~849
/// bytes).
///
/// 2026-11-15: 95,900 → 96,400 for `name_place` (carnet#1484), the athlete
/// naming a place they train from by a row's place id or an activity id:
/// four arguments of a few words each, and a description whose first draft
/// was cut by 60 bytes. Measured 96,358 against 95,871 without it (~487
/// bytes).
///
/// 2026-11-16: 96,400 → 96,500 for Strava's `grade_smooth` and `moving`
/// channels (carnet#1603): `extract_activity_streams` names them and says they
/// come only from the Strava source. The sentence was cut to a few words and
/// the tool's closing sentence trimmed before measuring, which saved 67 bytes
/// (~105 bytes added).
///
/// 2026-11-17: 96,500 → 97,400 for `query_activities` (carnet#1485), every
/// count, total and breakdown over a period from one read of the store:
/// sixteen arguments of a few words each, and a description cut from 640 to
/// 230 bytes before measuring, with `get_stats`' description shortened to a
/// view of it. The tool measured 2,341 bytes before the cut, 1,726 after;
/// the catalogue 97,331.
///
/// 2026-11-18: 97,400 → 97,700 for the declared home (carnet#1593):
/// `name_place` takes `home` (here, elsewhere or forget, named in its
/// one-line description), and its description gains one sentence.
/// `name_place` measured 794 bytes against 486 (~308 bytes); the catalogue
/// 97,639.
///
/// 2026-11-18: 97,700 → 97,900 for `get_weather_forecast`'s default place and
/// daylight (carnet#1486): two sentences on omitting the location and on the
/// sunrise and sunset in the answer, cut by 13 bytes before measuring.
/// Measured 97,857 against 97,684 without them (~173 bytes).
///
/// 2026-11-19: 97,900 → 98,250 for the athlete's own loops (carnet#1665):
/// `discover_routes`' `effort` argument and the sentences on the loops, on
/// `osm_unavailable` and on reading the forecast, plus the forecast's own
/// nudge to be read for every planned outdoor session; the route description
/// was cut by about 200 bytes before measuring. Measured 98,183.
///
/// 2026-11-21: 98,250 → 98,850 for `get_health_records` (carnet#1544), the
/// athlete's lab results, clinical records, glucose and cycle tracking, each
/// row read by its own tier: a one-line description and `kind` and `limit`
/// arguments of a few words each, cut by 233 bytes before measuring. The
/// tool measures 615 bytes; the catalogue 98,770, over the coach tools' text
/// that landed the same day.
///
/// 2026-11-23: 98,850 → 99,650 for `save_workout_to_library` (carnet#1726), a
/// plan session kept as a template in the caller's own Intervals.icu library:
/// a two-line description, `date`, `session` and `folder` of a few words each,
/// and the plan tools' shared `athlete` text. The first draft was cut by 163
/// bytes before measuring; the tool is about 790 bytes, the catalogue 99,614.
///
/// 2026-11-26: 99,650 → 100,050 for `save_workout_to_library`'s two new
/// sources (carnet#1835): `prescription_id`, and `session`, a session the
/// caller designs. `session` names `prescribe_workout`'s inline shape in one
/// line instead of copying its nested schema, which would have cost ~2.7 KB.
/// The tool grows by 364 bytes on the wire.
///
/// 2026-12-07: 100,050 → 100,300 for `save_training_plan`'s `end_walk`
/// (carnet#2041), the athlete's agreement to stop their guided walk for the
/// plan: one boolean and a two-sentence description, 212 bytes on the wire.
///
/// 2026-12-09: 100,300 → 100,800 for `answer_privately` (carnet#2048), the
/// one tool that asks a question again in its asker's private place: one
/// boolean and a two-sentence description, about 495 bytes on the wire.
///
/// 2026-12-14: 100,800 → 101,100 for `import_activities` (carnet#2104), an
/// athlete's Strava recordings written onto their calendar: a two-sentence
/// description, `from`, `to` and the confirmed `activity_ids`, and the
/// calendar tools' shared `provider` and `athlete` text, 1,206 bytes on the
/// wire. A pointer to it in `record_session_done`'s description was cut
/// before measuring: production serves contremaitre's overlay there. With
/// `get_activity_intelligence`'s longer description (carnet#2093) landed
/// beside it, the catalogue measured 101,120; the import's three argument
/// texts were cut by 42 bytes to 101,078 rather than raise the budget again,
/// then `activity_ids` by 8 more to 101,070: "once confirmed" fits an athlete
/// importing their own recordings as well as a coach.
///
/// 2026-12-28: 101,100 → 101,610 for `activate_agent` (carnet#2194), how an
/// athlete asks in words for another agent to answer: one argument and a
/// three-sentence description, cut by 75 bytes first, 465 bytes on the wire
/// with its comma. `install_agent_from_store` names it as the next step, 44
/// more.
const CATALOGUE_BUDGET_BYTES: usize = 101_610;

/// Bytes the loaded core may take when the rest is deferred: what the model
/// holds in context on a provider with tool search before it loads anything.
/// It measured 10,418 bytes (10 of 89 tools, ~3.9k estimated tokens) on
/// 2026-10-29, against 95,050 for the whole catalogue (carnet#406).
///
/// 2026-11-02: 10,450 → 9,950 with `format` withheld (carnet#1314); measured 9,932.
///
/// 2026-11-17: 9,950 → 10,550 with `query_activities` loaded in place of
/// `get_stats` (carnet#1485): a count over any period is what a turn reaches
/// for, and `get_stats` is one search away. Measured 10,500.
///
/// 2026-12-01: 10,550 → 23,550 with `save_training_plan` loaded beside
/// `get_training_plan` (carnet#1922). Deferred, the plan's writer sat past the
/// fifth match of `plan`, `save` and `intervals|calendar`, and an agent that
/// built a plan over six turns told the athlete it had no tool to write it.
/// Its schema is the core's largest, about 13 KB. Measured 23,533 (11 of 93
/// tools, ~10.9k estimated tokens), still under a quarter of the catalogue.
///
/// 2026-12-07: 23,550 → 23,800 for `save_training_plan`'s `end_walk`
/// (carnet#2041), the same 212 bytes the catalogue grows by: the tool is in
/// the loaded core.
const LOADED_PREFIX_BUDGET_BYTES: usize = 23_800;

/// How far under budget the catalogue may fall before the budget follows it down.
const RATCHET_SLACK_BYTES: usize = 4 * 1024;

/// How many of the largest tools a report lists
const REPORTED_TOOLS: usize = 20;

fn builtin_registry() -> ToolRegistry {
    common::init_server_config();
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    registry
}

fn report(size: &CatalogueSize) -> String {
    let mut lines = vec![format!(
        "chat catalogue: {} tools, {} bytes, ~{} tokens, digest {}",
        size.tool_count, size.bytes, size.estimated_tokens, size.digest
    )];
    lines.extend(size.per_tool.iter().take(REPORTED_TOOLS).map(|tool| {
        format!(
            "  {:<36} {:>6} bytes  ~{:>5} tokens",
            tool.name, tool.bytes, tool.estimated_tokens
        )
    }));
    lines.join("\n")
}

#[test]
fn chat_catalogue_stays_within_its_byte_budget() {
    let size = measure_catalogue(&build_mcp_tools(&builtin_registry()));
    let report = report(&size);
    println!("{report}");

    assert!(
        size.bytes <= CATALOGUE_BUDGET_BYTES,
        "The chat tool catalogue is {} bytes, over its {CATALOGUE_BUDGET_BYTES}-byte budget. \
         Every turn sends it and every cold turn writes it to cache once per model \
         (carnet#1196): tighten a description before raising the budget.\n{report}",
        size.bytes
    );
    assert!(
        size.bytes + RATCHET_SLACK_BYTES >= CATALOGUE_BUDGET_BYTES,
        "The chat tool catalogue is {} bytes, more than {RATCHET_SLACK_BYTES} under its \
         {CATALOGUE_BUDGET_BYTES}-byte budget. Lower CATALOGUE_BUDGET_BYTES to {} in this \
         commit so the saving stays saved.\n{report}",
        size.bytes,
        size.bytes
    );
}

#[test]
fn the_loaded_prefix_stays_within_its_byte_budget() {
    let mut tools = build_mcp_tools(&builtin_registry());
    defer_beyond_core(&mut tools);
    let size = measure_catalogue(&tools);
    println!(
        "loaded prefix: {} of {} tools loaded, {} bytes, ~{} tokens",
        size.tool_count - size.deferred_count,
        size.tool_count,
        size.loaded_bytes,
        size.loaded_estimated_tokens
    );

    assert!(
        size.loaded_bytes <= LOADED_PREFIX_BUDGET_BYTES,
        "The loaded core is {} bytes, over its {LOADED_PREFIX_BUDGET_BYTES}-byte budget. \
         Every deferred turn holds it in context: tighten a core tool's description, \
         or move a tool out of LOADED_CORE, before raising the budget.",
        size.loaded_bytes
    );
    assert!(
        size.loaded_bytes + RATCHET_SLACK_BYTES >= LOADED_PREFIX_BUDGET_BYTES,
        "The loaded core is {} bytes, more than {RATCHET_SLACK_BYTES} under its \
         {LOADED_PREFIX_BUDGET_BYTES}-byte budget. Lower LOADED_PREFIX_BUDGET_BYTES to {} \
         in this commit so the saving stays saved.",
        size.loaded_bytes,
        size.loaded_bytes
    );
}
