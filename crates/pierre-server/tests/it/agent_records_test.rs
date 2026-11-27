// ABOUTME: A record an outside client proposed is served beside every read of its stream once, and only once, the athlete confirms it
// ABOUTME: Each by its own stream, inside the caller's grant window, labelled untrusted as agent-written (carnet#1544 plan 21.9)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Owl Data Model §2.5: authorship never changes, only the review state
//! moves. A pending or rejected proposal is never served; a confirmed one is
//! the athlete's record of its stream, joined by the executor to the result
//! of any tool reading that stream, under the caller's grant, and labelled
//! `untrusted` with `agent_written` among its source classes (PDPP §7.5).

use std::collections::BTreeSet;

use dravr_barrage::Stream;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::constants::oauth::providers::SENSITIVE_T2;
use pierre_core::constants::oauth_providers::NoticeKind;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::repositories::{AgentRecordWrite, AgentReviewState};
use pierre_services::provider_notice::grant_consent;
use pierre_tool_runtime::protocol::trust_labels::labels_of;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use serde_json::{json, Value};

use crate::oauth2_grant_ceiling_test::{call, reading_world, under_preset};
use crate::oauth2_grant_details_test::{register, Client, World};

/// An athlete, and the outside client whose proposals they review.
struct Fixture {
    world: World,
    client: Client,
}

/// The athlete has a provider connected: a read of a reader with none
/// answers that nothing is connected before any body runs.
async fn fixture() -> Fixture {
    let world = reading_world().await;
    let client = register(&world).await;
    Fixture { world, client }
}

impl Fixture {
    /// Store a proposal of `stream` dated `days_ago` (none: undated), its
    /// row `row`, in `state`: its id.
    async fn proposed(
        &self,
        stream: Stream,
        days_ago: Option<i64>,
        row: Value,
        state: AgentReviewState,
    ) -> String {
        let id = format!("agent-test-{}", uuid::Uuid::new_v4());
        let repo = &self.world.resources.common.repos.agent_written_records;
        let tier = serde_json::to_value(stream.tier()).unwrap();
        let stored = repo
            .insert_agent_records(
                &self.world.tenant_id,
                self.world.user.id,
                &[AgentRecordWrite {
                    id: id.clone(),
                    client_grant_id: "grant-of-the-test".to_owned(),
                    client_id: self.client.id.clone(),
                    stream: stream.name().to_owned(),
                    tier: tier.as_str().unwrap().to_owned(),
                    effective_at: days_ago.map(|days| Timestamp::now() - Elapsed::days(days)),
                    fields: row.to_string(),
                    fhir: None,
                    provenance: "{}".to_owned(),
                }],
                Timestamp::now(),
            )
            .await
            .unwrap();
        assert_eq!(stored, 1, "fixture: the proposal is stored");
        if state != AgentReviewState::Pending {
            self.decide(&id, state).await;
        }
        id
    }

    async fn decide(&self, id: &str, state: AgentReviewState) {
        let decided = self
            .world
            .resources
            .common
            .repos
            .agent_written_records
            .decide_agent_records(
                &self.world.tenant_id,
                self.world.user.id,
                &[id.to_owned()],
                state,
                Timestamp::now(),
            )
            .await
            .unwrap();
        assert_eq!(decided, vec![id.to_owned()], "fixture: {id} is decided");
    }

    /// `tool`'s answer to the athlete over `transport`.
    async fn ask(&self, transport: Transport, tool: &str, params: Value) -> UniversalResponse {
        let executor = UniversalToolExecutor::new(self.world.resources.clone())
            .with_scopes(OAuthScope::self_grant())
            .with_transport(transport);
        let executor = if transport.is_first_party() {
            executor
        } else {
            executor.with_caller_writing_reply()
        };
        let response = executor
            .execute_tool(UniversalRequest {
                tool_name: tool.to_owned(),
                parameters: params,
                user_id: self.world.user.id.to_string(),
                protocol: "test".to_owned(),
                tenant_id: Some(self.world.tenant_id.clone()),
            })
            .await
            .unwrap_or_else(|e| panic!("{tool} raised: {e}"));
        assert!(
            response.success,
            "{tool} failed: {:?} {:?}",
            response.error, response.result
        );
        response
    }
}

/// The ids of the agent records a result carries.
fn joined(result: &Value) -> BTreeSet<String> {
    result["agent_records"]
        .as_array()
        .map(|records| {
            records
                .iter()
                .map(|record| record["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The ids of the agent records an MCP `tools/call` answer carries, in its
/// structured result; the text form must name each of them too.
fn joined_over_mcp(body: &Value) -> BTreeSet<String> {
    let result = &body["result"];
    let ids = joined(&result["structuredContent"]);
    let text = result["content"].to_string();
    for id in &ids {
        assert!(
            text.contains(id.as_str()),
            "bug: the text form lacks {id}: {text}"
        );
    }
    ids
}

fn recovery_row() -> Value {
    json!({ "local_date": "2026-11-20", "soreness": 2, "fatigue": 3 })
}

fn date_args() -> Value {
    let now = Timestamp::now();
    json!({
        "start_date": (now - Elapsed::days(30)).utc_date().to_string(),
        "end_date": now.utc_date().to_string(),
    })
}

// ============================================================================
// Served only once confirmed, by its stream's readers only
// ============================================================================

#[tokio::test]
async fn a_proposal_is_served_by_its_streams_reader_only_once_confirmed() {
    let f = fixture().await;
    let pending = f
        .proposed(
            Stream::RecoveryDaily,
            Some(2),
            recovery_row(),
            AgentReviewState::Pending,
        )
        .await;
    let rejected = f
        .proposed(
            Stream::RecoveryDaily,
            Some(3),
            recovery_row(),
            AgentReviewState::Rejected,
        )
        .await;
    let sleep = f
        .proposed(
            Stream::Sleep,
            Some(2),
            json!({ "local_date": "2026-11-20", "total_sleep_s": 25_200 }),
            AgentReviewState::Confirmed,
        )
        .await;

    let before = f
        .ask(Transport::WebApp, "get_recovery_metrics", date_args())
        .await;
    assert!(
        joined(&before.result.clone().unwrap_or_default()).is_empty(),
        "bug: a pending, rejected or other stream's record was served: {:?}",
        before.result
    );

    f.decide(&pending, AgentReviewState::Confirmed).await;
    let after = f
        .ask(Transport::WebApp, "get_recovery_metrics", date_args())
        .await;
    let result = after.result.unwrap_or_default();
    assert_eq!(
        joined(&result),
        BTreeSet::from([pending.clone()]),
        "bug: the confirmed recovery record, alone: {result}"
    );
    let record = &result["agent_records"][0];
    assert_eq!(record["stream"], "recovery.daily.summary", "{record}");
    assert_eq!(record["row"]["soreness"], 2, "bug: the row as confirmed");
    assert_eq!(
        record["proposed_by"], "Grant details client",
        "bug: the client's registered name: {record}"
    );
    assert!(record["confirmed_at"].is_string(), "{record}");
    assert!(
        !joined(&result).contains(&rejected),
        "bug: a rejected record is never served"
    );

    let sleeping = f
        .ask(Transport::WebApp, "get_sleep_sessions", date_args())
        .await;
    assert_eq!(
        joined(&sleeping.result.unwrap_or_default()),
        BTreeSet::from([sleep]),
        "bug: the sleep reader serves the sleep record alone"
    );
}

#[tokio::test]
async fn a_write_tool_and_a_failed_read_carry_no_record() {
    let f = fixture().await;
    f.proposed(
        Stream::Fitness,
        None,
        json!({ "ftp_w": 250 }),
        AgentReviewState::Confirmed,
    )
    .await;
    let written = f
        .ask(Transport::WebApp, "set_physiology", json!({ "vdot": 50.0 }))
        .await;
    assert!(
        joined(&written.result.unwrap_or_default()).is_empty(),
        "bug: a write's answer is what it stored, never a read of the stream"
    );
}

// ============================================================================
// An outside caller: labelled untrusted, inside its grant's window
// ============================================================================

#[tokio::test]
async fn an_outside_read_labels_the_confirmed_record_agent_written_and_untrusted() {
    let f = fixture().await;
    let confirmed = f
        .proposed(
            Stream::RecoveryDaily,
            Some(2),
            recovery_row(),
            AgentReviewState::Confirmed,
        )
        .await;
    let answer = f
        .ask(Transport::McpHttp, "get_recovery_metrics", date_args())
        .await;
    assert_eq!(
        joined(&answer.result.clone().unwrap_or_default()),
        BTreeSet::from([confirmed]),
        "{:?}",
        answer.result
    );
    let label = labels_of(&answer).expect("bug: the served record is labelled");
    assert_eq!(label["untrusted"], true, "bug: an agent wrote it: {label}");
    assert!(
        label["source_class"]
            .as_array()
            .unwrap()
            .contains(&json!("agent_written")),
        "bug: its source class: {label}"
    );
}

#[tokio::test]
async fn a_grant_serves_only_its_streams_records_inside_its_window() {
    let f = fixture().await;
    let (_, token) = under_preset(&f.world, "sleep_coach").await;
    let recent = f
        .proposed(
            Stream::Sleep,
            Some(1),
            json!({ "local_date": "2026-11-26", "total_sleep_s": 25_200 }),
            AgentReviewState::Confirmed,
        )
        .await;
    let ancient = f
        .proposed(
            Stream::Sleep,
            Some(3_000),
            json!({ "local_date": "2018-09-09", "total_sleep_s": 25_200 }),
            AgentReviewState::Confirmed,
        )
        .await;
    let body = call(&f.world, &token, "get_sleep_sessions", &date_args()).await;
    let ids = joined_over_mcp(&body);
    assert!(
        ids.contains(&recent),
        "bug: the record inside the window: {body}"
    );
    assert!(
        !ids.contains(&ancient),
        "bug: a record dated before the grant's window was served: {body}"
    );
    let meta = body["result"]["_meta"].to_string();
    assert!(
        meta.contains("agent_written"),
        "bug: the MCP answer's label names the agent's writing: {body}"
    );
}

// ============================================================================
// get_health_records: each of owl's clinical kinds serves its own stream
// ============================================================================

#[tokio::test]
async fn each_clinical_kind_serves_its_own_confirmed_records() {
    let f = fixture().await;
    // Dravr's agent reads T2 only under the athlete's consent to it.
    grant_consent(
        &f.world.resources.common.repos,
        f.world.tenant_id.parse().unwrap(),
        f.world.user.id,
        SENSITIVE_T2,
        NoticeKind::AiConsent,
        "agent-records-test",
    )
    .await
    .unwrap();
    let kinds = [
        ("labs", Stream::Labs),
        ("vitals", Stream::Vitals),
        ("reports", Stream::Reports),
        ("medications", Stream::Medications),
        ("conditions", Stream::Conditions),
        ("allergies", Stream::Allergies),
        ("immunizations", Stream::Immunizations),
        ("procedures", Stream::Procedures),
    ];
    let mut ids = Vec::new();
    for (_, stream) in kinds {
        let row = json!({ "effective_at": (Timestamp::now() - Elapsed::days(2)).to_rfc3339() });
        ids.push(
            f.proposed(stream, Some(2), row, AgentReviewState::Confirmed)
                .await,
        );
    }
    for ((kind, stream), id) in kinds.into_iter().zip(&ids) {
        let answer = f
            .ask(
                Transport::WebApp,
                "get_health_records",
                json!({ "kind": kind }),
            )
            .await;
        let result = answer.result.unwrap_or_default();
        assert_eq!(
            joined(&result),
            BTreeSet::from([id.clone()]),
            "bug: kind {kind} serves {stream:?}'s record alone: {result}"
        );
    }
    // The kinds owl names no stream for read none of them.
    for kind in ["clinical", "glucose", "self_reports"] {
        let answer = f
            .ask(
                Transport::WebApp,
                "get_health_records",
                json!({ "kind": kind }),
            )
            .await;
        assert!(
            joined(&answer.result.unwrap_or_default()).is_empty(),
            "bug: kind {kind} carried another stream's record"
        );
    }
}
