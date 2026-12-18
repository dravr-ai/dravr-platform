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
//!   read is held to the one rule their read of the stored records follows
//!   (`CoachReach::admits`): T2, and the athlete's vital signs, only under
//!   the athlete's health-records grant to them, and T3 never;
//! - on a coach's read, each record's row as their read of that stream's
//!   stored rows shows it (`read_subject::readable_agent_row`): their
//!   wellness only under the athlete's wellness grant, cut to what it names
//!   by the one cut the native read applies, and put on the athlete's record
//!   as a read of their wellness (carnet#1445);
//! - every one served counts as a row toward the grant's budgets, and is
//!   recorded under [`AGENT_WRITE`], so the result's trust label says an
//!   agent wrote it (`untrusted`, PDPP §7.5).

use std::collections::HashMap;
#[cfg(feature = "tools-data")]
use std::future::Future;
#[cfg(not(feature = "tools-data"))]
use std::future::{ready, Ready};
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
use pierre_services::health_records::read::CoachReach;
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
    /// When the record is dated, for how far back the call reached; never
    /// served.
    #[serde(skip)]
    dated: Option<ai_scope::Dated>,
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
            ai_scope::note_served_rows(&records, |record| record.dated);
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
    let since = ceiling.as_ref().map(GrantCeiling::floor);
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    let mut served = Vec::new();
    let mut reads_wellness = false;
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
            let dated = record_dated(record.effective_at, &row);
            if ceiling
                .as_ref()
                .is_some_and(|ceiling| !in_window(ceiling, dated))
            {
                continue;
            }
            if !reaches(stored_tier(&record.tier)?, stream) {
                continue;
            }
            let Some((row, wellness)) = readable_row(stream, row) else {
                continue;
            };
            reads_wellness |= wellness;
            if !names.contains_key(&record.client_id) {
                let name = repos
                    .oauth2_server
                    .get_client(&record.client_id)
                    .await?
                    .and_then(|client| client.client_name);
                names.insert(record.client_id.clone(), name);
            }
            let proposed_by = names.get(&record.client_id).cloned().flatten();
            served.push(served_record(record, row, dated, proposed_by));
        }
    }
    if reads_wellness {
        record_wellness_read(repos).await?;
    }
    Ok(served)
}

/// When a record effective at `effective_at`, whose row is `row`, is dated: a
/// daily row on its athlete's `local_date`, any other at its moment; `None`
/// for a record no date applies to (a profile).
fn record_dated(effective_at: Option<Timestamp>, row: &Value) -> Option<ai_scope::Dated> {
    let local_date = row
        .get("local_date")
        .and_then(Value::as_str)
        .and_then(|date| CivilDate::parse_from_str(date, "%Y-%m-%d").ok());
    match (local_date, effective_at) {
        (Some(day), _) => Some(ai_scope::Dated::Day(day)),
        (None, Some(at)) => Some(ai_scope::Dated::At(at)),
        (None, None) => None,
    }
}

/// Whether a record `dated` so falls inside `ceiling`'s window; a record no
/// date applies to is inside every window.
fn in_window(ceiling: &GrantCeiling, dated: Option<ai_scope::Dated>) -> bool {
    match dated {
        Some(ai_scope::Dated::Day(day)) => ceiling.admits_day(day),
        Some(ai_scope::Dated::At(at)) => ceiling.admits_moment(at),
        Some(ai_scope::Dated::Stored(at)) => ceiling.admits_stored(at),
        None => true,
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
    if scoped_read_subject().is_some() && !coach_reach().admits(tier, Some(stream)) {
        return false;
    }
    if ai_scope::tier_readable_in(tier, stream) {
        return true;
    }
    ai_scope::withhold_tier_in(tier, stream);
    false
}

/// What the in-flight coach's read reaches of the athlete's records, by the
/// rule their read of the stored ones follows.
fn coach_reach() -> CoachReach {
    CoachReach {
        health_records: coach_holds_health_records(),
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

/// The fields of `row`, a record of `stream`, this read shows, and whether
/// they are the athlete's wellness read by their coach; `None` when it shows
/// none of the record.
#[cfg(feature = "tools-data")]
fn readable_row(stream: Stream, row: Value) -> Option<(Value, bool)> {
    read_subject::readable_agent_row(stream, row).map(|readable| (readable.row, readable.wellness))
}

/// Without the stored wellness cut compiled in, a coach's read shows no
/// record and the caller's own read every one whole.
#[cfg(not(feature = "tools-data"))]
fn readable_row(_stream: Stream, row: Value) -> Option<(Value, bool)> {
    scoped_read_subject().is_none().then_some((row, false))
}

/// Put the coach's read of the athlete's wellness on their record
/// (carnet#1445), once per call.
#[cfg(feature = "tools-data")]
fn record_wellness_read(repos: &RepositoryRegistry) -> impl Future<Output = AppResult<()>> + '_ {
    read_subject::record_wellness_read(repos)
}

/// Without the stored wellness cut compiled in, no record of the athlete's
/// wellness is served, so none goes on their record.
#[cfg(not(feature = "tools-data"))]
fn record_wellness_read(_repos: &RepositoryRegistry) -> Ready<AppResult<()>> {
    ready(Ok(()))
}

/// One stored record as served, `row` its fields read, `dated` when it is.
fn served_record(
    record: StoredAgentRecord,
    row: Value,
    dated: Option<ai_scope::Dated>,
    proposed_by: Option<String>,
) -> ServedAgentRecord {
    ServedAgentRecord {
        stream: record.stream,
        id: record.id,
        row,
        proposed_by,
        confirmed_at: record.decided_at,
        dated,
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
            dated: None,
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
    fn a_coach_never_reaches_t3_and_t2_or_a_vital_sign_only_under_a_grant() {
        let reach = coach_reach();
        assert!(reach.admits(Tier::T0, Some(Stream::Workout)), "bug: T0");
        assert!(reach.admits(Tier::T1, Some(Stream::Sleep)), "bug: T1");
        assert!(!reach.admits(Tier::T3, Some(Stream::Sleep)), "bug: T3");
        // Outside any read-subject scope no health-records grant is named.
        assert!(
            !reach.admits(Tier::T2, Some(Stream::Labs)),
            "bug: T2 with no grant"
        );
        assert!(
            !reach.admits(Stream::Vitals.tier(), Some(Stream::Vitals)),
            "bug: a T1 vital sign with no grant"
        );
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
