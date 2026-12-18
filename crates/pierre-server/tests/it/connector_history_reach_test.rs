// ABOUTME: A connector call's history_reach names beyond 30 days exactly when a 30-day window would drop a row it served
// ABOUTME: Pinned over every tool a preset offers, on a long history; a whole-history total is named whole_history

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The history gate of the connector record (carnet#1062)
//!
//! A call's arguments cannot say how far back it reads, so the record
//! observes the rows its readers serve. Completeness is pinned here, not by
//! the list of readers: the same long history, the one the grant window suite
//! reads, is connected twice under each preset, once with the preset's own
//! window (which holds every row) and once with its window moved to 30 days
//! back. For every tool the preset offers, the first call names a reach
//! beyond 30 days exactly when the 30-day window drops a row it served (the
//! two grants' row budgets count apart), and whenever the 30-day window
//! changes its answer.

use crate::helpers::notify_capture::{capture_notify, named};
use crate::oauth2_grant_details_test::World;
use crate::oauth2_grant_window_test::{
    arguments, athlete, comparable, connect, counted, long_account, long_rides, mcp, offered,
    served, LONG_DAYS,
};

use dravr_tronc::dates::{Elapsed, Timestamp};
use serde_json::{json, Value};

/// The event every dispatch reports.
const TOOL_EXECUTED: &str = "messaging.tool_executed";

/// The reaches past the history gate's 30 days.
const BEYOND_THE_GATE: [&str; 3] = ["within_90_days", "within_365_days", "beyond_365_days"];

/// One `tools/call` of `tool` under `bearer`: its answer, and the
/// `history_reach` its record named, `None` when it reported no record (a
/// call raised before its record is written).
async fn call(world: &World, bearer: &str, tool: &str, params: &Value) -> (Value, Option<String>) {
    let (events, _guard) = capture_notify();
    let answer = mcp(world, bearer, "tools/call", params).await;
    let reach = named(&events, TOOL_EXECUTED)
        .into_iter()
        .rev()
        .find(|event| event.fields.get("tool_name").map(String::as_str) == Some(tool))
        .map(|event| event.field("history_reach").to_owned());
    (answer, reach)
}

/// The rows grant `grant_id` was counted for `tool`'s call under `bearer`,
/// with the call's answer and named reach.
async fn counted_call(
    world: &World,
    (bearer, grant_id): (&str, &str),
    tool: &str,
    params: &Value,
) -> (Value, Option<String>, i64) {
    let before = counted(world, grant_id).await.0;
    let (answer, reach) = call(world, bearer, tool, params).await;
    let rows = counted(world, grant_id).await.0 - before;
    (answer, reach, rows)
}

fn beyond_the_gate(reach: Option<&str>) -> bool {
    reach.is_some_and(|reach| BEYOND_THE_GATE.contains(&reach))
}

#[tokio::test]
async fn every_tool_names_beyond_30_days_exactly_when_a_30_day_window_drops_a_row() {
    // Two athletes with the same long history, so neither call's side
    // effects reach the other's answer.
    let whole = athlete(long_account, long_rides(), &LONG_DAYS).await;
    let floored = athlete(long_account, long_rides(), &LONG_DAYS).await;
    // The gate's line, as its `within_30_days` band names it on the record.
    let floor = Timestamp::now() - Elapsed::days(30);

    for preset in ["training_coach", "sleep_coach"] {
        // The preset's own window holds the whole history: 90 days.
        let (whole_token, whole_grant) = connect(&whole, preset, None).await;
        let (floored_token, floored_grant) = connect(&floored, preset, Some(floor)).await;
        let tools = offered(&floored, &floored_token).await;

        let mut wrong = Vec::new();
        let mut recorded = 0_usize;
        let mut reached_beyond = 0_usize;
        for (tool, schema) in &tools {
            let params = json!({"name": tool, "arguments": arguments(schema)});
            let (over_whole, whole_reach, whole_rows) =
                counted_call(&whole, (&whole_token, &whole_grant), tool, &params).await;
            let (over_floored, floored_reach, floored_rows) =
                counted_call(&floored, (&floored_token, &floored_grant), tool, &params).await;
            if beyond_the_gate(floored_reach.as_deref()) {
                wrong.push(format!(
                    "{tool}: under a 30-day window it named {floored_reach:?}"
                ));
            }
            let Some(whole_reach) = whole_reach else {
                // Raised before its record: a refusal, which served nothing.
                if served(&over_whole) {
                    wrong.push(format!("{tool}: answered with no record: {over_whole}"));
                }
                continue;
            };
            recorded += 1;
            let beyond = beyond_the_gate(Some(whole_reach.as_str()));
            reached_beyond += usize::from(beyond);
            let dropped = whole_rows != floored_rows;
            if beyond != dropped {
                wrong.push(format!(
                    "{tool}: named {whole_reach}, but the 30-day window served {floored_rows} \
                     rows of its {whole_rows}"
                ));
            }
            if !beyond && comparable(&over_whole) != comparable(&over_floored) {
                wrong.push(format!(
                    "{tool}: named {whole_reach}, but the 30-day window changed its answer:\n  \
                     whole:   {}\n  floored: {}",
                    comparable(&over_whole),
                    comparable(&over_floored)
                ));
            }
        }
        assert!(
            wrong.is_empty(),
            "bug: {preset}'s history reach disagrees with a 30-day window:\n{}",
            wrong.join("\n")
        );
        assert!(
            recorded >= 5,
            "{preset}: only {recorded} calls were recorded"
        );
        assert!(
            reached_beyond > 0,
            "{preset}: no tool reached the history before 30 days, so this proves nothing"
        );
    }
}

#[tokio::test]
async fn get_stats_names_whole_history_under_a_plain_grant() {
    let long = athlete(long_account, long_rides(), &LONG_DAYS).await;
    let (plain, _) = connect(&long, "everything", None).await;
    let (answer, reach) = call(
        &long,
        &plain,
        "get_stats",
        &json!({"name": "get_stats", "arguments": {}}),
    )
    .await;
    assert_eq!(
        reach.as_deref(),
        Some("whole_history"),
        "bug: an all-time total is named whole_history, whatever rows it served: {answer}"
    );
}
