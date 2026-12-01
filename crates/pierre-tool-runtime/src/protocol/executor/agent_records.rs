// ABOUTME: The confirmed agent records of a call's admitted streams, joined to its result under the call's grant and tiers
// ABOUTME: Each served one is recorded under the agent_write source key, so the result's trust label reads untrusted (carnet#1544)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Serving confirmed agent records (owl Data Model §2.5; plan revision 21
//! §21.9, carnet#1544).
//!
//! What an outside client proposed and the athlete confirmed is the
//! athlete's record of its stream. The executor joins it to every read of
//! that stream here, once, rather than in each tool's body: a tool whose
//! admitted streams hold confirmed records gets them, so no reader can forget
//! them. They ride beside what the tool computed, under `agent_records`, in
//! the structured result and in a text block of their own; analytics keep
//! computing from the native rows (open question 4 of revision 21).
//!
//! The join runs inside the call's scopes, after the tier gate admitted it:
//!
//! - under a consent grant, only the streams the call's ceiling holds at
//!   their tier, and only records dated inside its window (a record no date
//!   applies to, a profile, is inside every window); a read grant names no
//!   fields, so every field of a served record is served;
//! - each record by its own stored tier, as the athlete's consents let it be
//!   read here, every one left out tallied for the withheld note; a coach's
//!   read reaches T2 only under the athlete's health-records grant to them,
//!   and T3 never;
//! - every one served counts as a row toward the grant's budgets, and is
//!   recorded under [`AGENT_WRITE`], so the result's trust label says an
//!   agent wrote it (`untrusted`, PDPP §7.5).

use std::collections::HashMap;
use std::sync::Arc;

use dravr_barrage::{Stream, Tier};
use dravr_tronc::dates::{CivilDate, Timestamp};
use dravr_tronc::mcp::schema::{Content, ToolResponse};
use dravr_tronc::mcp::tool::ToolContext;
use pierre_auth::oauth2_server::grant_ceiling::GrantCeiling;
use pierre_core::constants::oauth_providers::AGENT_WRITE;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::repositories::{StoredAgentRecord, MAX_AGENT_RECORDS_PAGE};
use pierre_database::RepositoryRegistry;
use pierre_providers::ai_scope;
use serde::Serialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::context::scoped_read_subject;
use crate::conversions::tool_result_to_response;
#[cfg(feature = "tools-data")]
use crate::read_subject;
use crate::runtime::ToolRuntime;
use crate::tool_data::ToolData;

/// The key the joined records sit under, in the structured result and in
/// their text block.
const AGENT_RECORDS_KEY: &str = "agent_records";

/// One confirmed record, as a read serves it.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct ServedAgentRecord {
    /// owl's stream name, without the `health.vault.` prefix.
    stream: String,
    /// The record's keyed id.
    id: String,
    /// The proposed row, as the athlete confirmed it.
    row: Value,
    /// The registered name of the client that proposed it; `None` once that
    /// client is deleted.
    proposed_by: Option<String>,
    /// When the athlete confirmed it.
    confirmed_at: Option<Timestamp>,
}

/// The streams a call to a tool declaring `data` (narrowed by the call's
/// arguments) joins records of: those a read declares. A write's result is
/// what it stored, never a read of the stream.
pub(super) fn joined_streams(data: Option<&ToolData>) -> Vec<Stream> {
    data.filter(|data| data.write_kind().is_none())
        .map_or_else(Vec::new, |data| data.streams().to_vec())
}

/// `response`, the result of a call reading `streams` of the athlete its
/// context `ctx` names (their id and tenant), with the confirmed agent
/// records it reaches joined to it.
///
/// An error result, a call naming no athlete or no stream, and a read
/// reaching no record are returned as they are. A store failure fails the
/// call: a read leaving out records it should serve is never answered as
/// whole.
pub(super) async fn joined(
    runtime: &Arc<dyn ToolRuntime>,
    ctx: &ToolContext,
    streams: &[Stream],
    response: ToolResponse,
) -> ToolResponse {
    if response.is_error || streams.is_empty() {
        return response;
    }
    let Some((user_id, tenant_id)) = owner_of(ctx.user_id.as_deref(), ctx.tenant_id.as_deref())
    else {
        return response;
    };
    match served(runtime.repos(), user_id, &tenant_id, streams).await {
        Ok(records) if records.is_empty() => response,
        Ok(records) => {
            ai_scope::note_served_from(AGENT_WRITE);
            ai_scope::note_rows(records.len());
            with_records(response, &records)
        }
        Err(error) => tool_result_to_response(Err(error)),
    }
}

/// The confirmed records of `streams` this read reaches, stream by stream.
async fn served(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: &str,
    streams: &[Stream],
) -> AppResult<Vec<ServedAgentRecord>> {
    let ceiling = ai_scope::grant_ceiling();
    let since = ceiling.as_ref().map(window_floor);
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    let mut served = Vec::new();
    for &stream in streams {
        if ceiling
            .as_ref()
            .is_some_and(|ceiling| !ceiling.holds(stream) || !ceiling.reaches(stream.tier()))
        {
            continue;
        }
        let stored = repos
            .agent_written_records
            .list_confirmed_agent_records(
                tenant_id,
                user_id,
                stream.name(),
                since,
                MAX_AGENT_RECORDS_PAGE,
            )
            .await?;
        for record in stored {
            let row: Value = serde_json::from_str(&record.fields)
                .map_err(|e| AppError::internal(format!("agent record {}: {e}", record.id)))?;
            if ceiling
                .as_ref()
                .is_some_and(|ceiling| !in_window(ceiling, record.effective_at, &row))
            {
                continue;
            }
            if !reaches(stored_tier(&record.tier)?, stream) {
                continue;
            }
            if !names.contains_key(&record.client_id) {
                let name = repos
                    .oauth2_server
                    .get_client(&record.client_id)
                    .await?
                    .and_then(|client| client.client_name);
                names.insert(record.client_id.clone(), name);
            }
            let proposed_by = names.get(&record.client_id).cloned().flatten();
            served.push(served_record(record, row, proposed_by));
        }
    }
    Ok(served)
}

/// The earliest `effective_at` a record inside `ceiling`'s window can carry.
///
/// A daily record is stored at the UTC midnight of its `local_date`, which for an athlete west
/// of UTC falls before [`GrantCeiling::since`] on the window's first day; [`in_window`] then
/// decides each record the query returns.
fn window_floor(ceiling: &GrantCeiling) -> Timestamp {
    ceiling
        .first_day
        .and_hms(0, 0, 0)
        .ok()
        .and_then(|midnight| midnight.and_utc().ok())
        .map_or(ceiling.since, |midnight| midnight.min(ceiling.since))
}

/// Whether a record dated `effective_at`, whose row is `row`, falls inside
/// `ceiling`'s window: a daily row by its athlete's `local_date`, any other by
/// its moment; a record no date applies to (a profile) is inside every window.
fn in_window(ceiling: &GrantCeiling, effective_at: Option<Timestamp>, row: &Value) -> bool {
    let local_date = row
        .get("local_date")
        .and_then(Value::as_str)
        .and_then(|date| CivilDate::parse_from_str(date, "%Y-%m-%d").ok());
    match (local_date, effective_at) {
        (Some(day), _) => ceiling.admits_day(day),
        (None, Some(at)) => ceiling.admits_moment(at),
        (None, None) => true,
    }
}

/// A stored tier, as barrage serializes it.
fn stored_tier(tier: &str) -> AppResult<Tier> {
    serde_json::from_value(Value::String(tier.to_owned()))
        .map_err(|e| AppError::internal(format!("stored agent record tier {tier}: {e}")))
}

/// Whether a `tier` record of `stream` reaches this read, tallied when the
/// athlete's consents leave it out.
fn reaches(tier: Tier, stream: Stream) -> bool {
    if scoped_read_subject().is_some() && !coach_reaches(tier) {
        return false;
    }
    if ai_scope::tier_readable_in(tier, stream) {
        return true;
    }
    ai_scope::withhold_tier_in(tier, stream);
    false
}

/// Whether a coach's read reaches a `tier` record: T0 and T1 always, T2
/// under the athlete's health-records grant to them, T3 never.
fn coach_reaches(tier: Tier) -> bool {
    match tier {
        Tier::T0 | Tier::T1 => true,
        Tier::T2 => coach_holds_health_records(),
        Tier::T3 => false,
    }
}

#[cfg(feature = "tools-data")]
fn coach_holds_health_records() -> bool {
    read_subject::health_records_named()
}

#[cfg(not(feature = "tools-data"))]
const fn coach_holds_health_records() -> bool {
    false
}

/// One stored record as served, `row` its fields read.
fn served_record(
    record: StoredAgentRecord,
    row: Value,
    proposed_by: Option<String>,
) -> ServedAgentRecord {
    ServedAgentRecord {
        stream: record.stream,
        id: record.id,
        row,
        proposed_by,
        confirmed_at: record.decided_at,
    }
}

/// `response` with `records` under [`AGENT_RECORDS_KEY`]: in its structured
/// result (an object gains the key; any other is kept under `result`), and
/// in a text block of their own after its text.
fn with_records(mut response: ToolResponse, records: &[ServedAgentRecord]) -> ToolResponse {
    let joined = json!(records);
    let mut structured = match response.structured_content.take() {
        Some(Value::Object(object)) => object,
        Some(other) => {
            let mut kept = Map::new();
            kept.insert("result".to_owned(), other);
            kept
        }
        None => Map::new(),
    };
    structured.insert(AGENT_RECORDS_KEY.to_owned(), joined.clone());
    response.structured_content = Some(Value::Object(structured));
    response.content.push(Content::text(
        json!({ AGENT_RECORDS_KEY: joined }).to_string(),
    ));
    response
}

/// The owner a call's context names, as the join reads it.
fn owner_of(user_id: Option<&str>, tenant_id: Option<&str>) -> Option<(Uuid, String)> {
    let user_id = Uuid::parse_str(user_id?).ok()?;
    let tenant_id = Uuid::parse_str(tenant_id?).ok()?;
    Some((user_id, tenant_id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(stream: &str) -> ServedAgentRecord {
        ServedAgentRecord {
            stream: stream.to_owned(),
            id: "rec-1".to_owned(),
            row: json!({ "local_date": "2026-11-20", "soreness": 2 }),
            proposed_by: Some("Host".to_owned()),
            confirmed_at: None,
        }
    }

    #[test]
    fn an_object_result_gains_the_records_and_a_text_block() {
        let mut response = ToolResponse::text("{\"a\":1}".to_owned());
        response.structured_content = Some(json!({ "a": 1 }));
        let joined = with_records(response, &[record("recovery.daily.summary")]);
        let structured = joined.structured_content.as_ref().unwrap_or(&Value::Null);
        assert_eq!(structured["a"], 1, "bug: the tool's own result is kept");
        assert_eq!(
            structured[AGENT_RECORDS_KEY][0]["stream"], "recovery.daily.summary",
            "bug: the record is joined"
        );
        assert_eq!(joined.content.len(), 2, "bug: the text form names them too");
    }

    #[test]
    fn a_result_that_is_no_object_is_kept_under_result() {
        let mut response = ToolResponse::text("[1]".to_owned());
        response.structured_content = Some(json!([1]));
        let joined = with_records(response, &[record("workout.summary")]);
        let structured = joined.structured_content.unwrap_or(Value::Null);
        assert_eq!(structured["result"], json!([1]), "bug: the array is kept");
        assert!(structured[AGENT_RECORDS_KEY].is_array(), "bug: records");
    }

    #[test]
    fn a_coach_never_reaches_t3_and_t2_only_under_a_grant() {
        assert!(coach_reaches(Tier::T0), "bug: T0");
        assert!(coach_reaches(Tier::T1), "bug: T1");
        assert!(!coach_reaches(Tier::T3), "bug: T3");
        // Outside any read-subject scope no health-records grant is named.
        assert!(!coach_reaches(Tier::T2), "bug: T2 with no grant");
    }

    #[test]
    fn a_write_joins_nothing() {
        use crate::read_subject::DataClass;
        use crate::tool_data::WriteKind;
        let read = ToolData::of(DataClass::Wellness, &[Stream::Fitness]);
        assert_eq!(
            joined_streams(Some(&read)),
            vec![Stream::Fitness],
            "bug: a read"
        );
        let write =
            ToolData::of(DataClass::Wellness, &[Stream::Fitness]).writes(WriteKind::Structured);
        assert!(joined_streams(Some(&write)).is_empty(), "bug: a write");
        assert!(joined_streams(None).is_empty(), "bug: no declaration");
    }
}
