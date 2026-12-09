// ABOUTME: Binding A end to end: an agent_write token proposes records at POST /api/agent-write/v0/records, pending review
// ABOUTME: Every refusal of the door and the body, the day and hour caps, a resend, revocation, review, the log and the purge

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Owl phase 5, slice 4c (carnet#1544, plan revision 21 §21.6, §21.8,
//! §21.11, §21.12). The token is minted through the real flow: the
//! consent screen confirmed with the athlete's passkey, a `DPoP`-bound code, a
//! proof at the token endpoint.

use std::sync::Arc;

use bytes::Bytes;
use dravr_barrage::agent_write::{review_content, ReviewDecision as LoggedDecision};
use dravr_barrage::record_log::entry::EntryKind;
use dravr_barrage::{Scope, SourceKey};
use dravr_tronc::dates::{Timestamp, Zone};

use futures_util::future::join_all;
use pierre_core::models::AGENT_WRITE_SCOPE;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{AgentReviewState, ReviewDecision, AGENT_WRITE_PROVIDER};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::lab_documents::upload_lab_document;
use pierre_services::lab_document_model::LabReaderModel;
use pierre_services::record_log_worker::{GrantReceiptOutbox, RecordLogWorker};
use pierre_test_support::dpop::{Key, A, B};
use serde_json::{json, Value};

use crate::agent_write_grant_test::{approve, redeem, screen, word_agent_write, write_resource};
use crate::archive_import_test::seed_athlete;
use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::lab_document_test::{context, REPORT};
use crate::oauth2_grant_details_test::{
    app, approve_with, code_of, exchange, live_grants, passkey_world, register, tokens, Client,
    World,
};
use crate::oauth2_step_up_test::hosted_sign_in;

const AGENT_WRITE: &str = "https://dravr.ai/pdpp/health-profile/v0/agent-write";
const RECORDS: &str = "/api/agent-write/v0/records";
const RECOVERY: &str = "health.vault.recovery.daily.summary";

/// A recovery target, `per_day` records a day and `per_hour` requests an
/// hour, plus a conditions target.
fn detail(per_day: u32, per_hour: Option<u32>) -> Value {
    let mut rate = json!({ "records_per_day": per_day });
    if let Some(per_hour) = per_hour {
        rate["requests_per_hour"] = json!(per_hour);
    }
    json!({
        "type": AGENT_WRITE,
        "critical": true,
        "token_kind": "agent_write",
        "targets": [
            {"stream": RECOVERY, "fields": ["local_date", "soreness", "fatigue"]},
            {"stream": "health.vault.conditions.summary",
             "fields": ["effective_at", "code_system", "code"]},
        ],
        "max_tier": "T2",
        "rate": rate,
        "lifetime": "P30D",
        "review": "owner_confirm",
        "sender_constraint": "dpop",
    })
}

/// An athlete whose client holds a binding A grant, and its token.
struct Writer {
    world: World,
    client: Client,
    token: String,
    grant_id: String,
}

/// Mint a binding A grant of `detail` through the consent screen, bound to
/// key A.
async fn writer_with(detail: Value) -> Writer {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let extra = vec![
        (
            "authorization_details".to_owned(),
            json!([detail]).to_string(),
        ),
        ("resource".to_owned(), write_resource(&world)),
        ("dpop_jkt".to_owned(), A.thumbprint().unwrap()),
    ];
    let page = screen(&world, &client, &extra).await;
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let code = code_of(&approved);
    let issued = redeem(&world, &client, &code, Some(A)).await;
    let (token, _) = tokens(&issued);
    let grant_id = live_grants(&world)
        .await
        .into_iter()
        .find(|grant| grant.scope == AGENT_WRITE_SCOPE)
        .expect("bug: no agent-write grant was stored")
        .id;
    Writer {
        world,
        client,
        token,
        grant_id,
    }
}

async fn writer() -> Writer {
    writer_with(detail(5, None)).await
}

/// A recovery row of `day`.
fn recovery(day: u32) -> Value {
    json!({"local_date": format!("2026-11-{day:02}"), "soreness": 2, "fatigue": 3})
}

/// `POST /api/agent-write/v0/records` with `authorization` and, when
/// `key` is named, a proof by it over the token, dialed at the resource.
async fn post(
    world: &World,
    authorization: Option<&str>,
    proof: Option<(Key, &str)>,
    body: &Value,
) -> AxumTestResponse {
    let url = format!("{}/records", write_resource(world));
    let origin = url::Url::parse(&url).unwrap();
    let host = origin.port().map_or_else(
        || origin.host_str().unwrap().to_owned(),
        |port| format!("{}:{port}", origin.host_str().unwrap()),
    );
    let mut request = AxumTestRequest::post(RECORDS)
        .header("host", &host)
        .header("x-forwarded-proto", origin.scheme())
        .json(body);
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    if let Some((key, token)) = proof {
        let proof = key.proof("POST", &url, Some(token)).unwrap();
        request = request.header("dpop", &proof);
    }
    request.send(app(&world.resources)).await
}

impl Writer {
    /// Propose `records` into `stream` as the client does: `DPoP`, key A.
    async fn propose(&self, stream: &str, records: Vec<Value>) -> AxumTestResponse {
        post(
            &self.world,
            Some(&format!("DPoP {}", self.token)),
            Some((A, &self.token)),
            &json!({"target_stream": stream, "records": records}),
        )
        .await
    }

    /// The athlete's own web session, as `Authorization`.
    async fn session(&self) -> String {
        let token = common::generate_test_token(&self.world.resources, &self.world.user).await;
        format!("Bearer {token}")
    }

    /// The athlete's records in `state`.
    async fn listed(&self, state: &str) -> Vec<Value> {
        let response = AxumTestRequest::get(&format!("/api/me/agent-proposals?state={state}"))
            .header("authorization", &self.session().await)
            .send(app(&self.world.resources))
            .await;
        assert_eq!(response.status(), 200, "{}", response.body_text());
        let body: Value = serde_json::from_str(&response.body_text()).unwrap();
        body["records"].as_array().unwrap().clone()
    }

    /// The athlete decides `ids`: the ids the answer says were decided.
    async fn review(&self, ids: &[&str], decision: &str) -> Vec<String> {
        let response = AxumTestRequest::post("/api/me/agent-proposals/review")
            .header("authorization", &self.session().await)
            .json(&json!({"ids": ids, "decision": decision}))
            .send(app(&self.world.resources))
            .await;
        assert_eq!(response.status(), 200, "{}", response.body_text());
        let body: Value = serde_json::from_str(&response.body_text()).unwrap();
        serde_json::from_value(body["decided"].clone()).unwrap()
    }

    /// Every stored record of the athlete, any state.
    async fn stored(&self) -> usize {
        let repo = &self.world.resources.common.repos.agent_written_records;
        let mut total = 0;
        for state in [
            AgentReviewState::Pending,
            AgentReviewState::Confirmed,
            AgentReviewState::Rejected,
        ] {
            total += repo
                .list_agent_records(&self.world.tenant_id, self.world.user.id, state, 200)
                .await
                .unwrap()
                .len();
        }
        total
    }
}

fn body_of(response: &AxumTestResponse) -> Value {
    serde_json::from_str(&response.body_text()).unwrap_or(Value::Null)
}

fn pending_ids(response: &AxumTestResponse) -> Vec<String> {
    assert_eq!(response.status(), 202, "{}", response.body_text());
    serde_json::from_value(body_of(response)["pending_ids"].clone()).unwrap()
}

// ============================================================================
// A proposal lands pending, once, and the athlete decides it once
// ============================================================================

#[tokio::test]
async fn a_proposal_lands_pending_once_and_is_decided_once() {
    let writer = writer().await;
    let ids = pending_ids(&writer.propose(RECOVERY, vec![recovery(20)]).await);
    assert_eq!(ids.len(), 1, "bug: one record proposed, {} ids", ids.len());
    assert!(
        ids[0].starts_with("agent-k"),
        "bug: not a keyed id: {ids:?}"
    );

    // A resend, its keys in another order, is the same record.
    let resent = writer
        .propose(
            RECOVERY,
            vec![json!({"fatigue": 3, "soreness": 2, "local_date": "2026-11-20"})],
        )
        .await;
    assert_eq!(pending_ids(&resent), ids, "bug: a resend is a new record");
    assert_eq!(
        writer.stored().await,
        1,
        "bug: a resend stored a second row"
    );

    let pending = writer.listed("pending").await;
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(
        pending[0]["stream"], RECOVERY,
        "bug: the pending record is not of its stream"
    );
    assert_eq!(
        pending[0]["review_state"], "pending",
        "bug: a new record is not pending"
    );
    assert_eq!(
        pending[0]["fields"]["soreness"], 2,
        "bug: the pending record lost its field"
    );
    assert_eq!(
        pending[0]["client_id"],
        writer.client.id.as_str(),
        "bug: the pending record does not name its client"
    );
    assert_eq!(
        pending[0]["grant_live"], true,
        "bug: a live grant's record reads as ended"
    );
    assert!(pending[0]["proposed_by"].is_string(), "bug: {pending:?}");

    let id = ids[0].as_str();
    assert_eq!(
        writer.review(&[id], "confirm").await,
        vec![id.to_owned()],
        "bug: the confirm did not decide the record"
    );
    assert!(
        writer.review(&[id], "reject").await.is_empty(),
        "bug: a decided record was decided again"
    );
    assert_eq!(
        writer.listed("pending").await,
        Vec::<Value>::new(),
        "bug: a decided record is still pending"
    );
    assert_eq!(
        writer.listed("confirmed").await.len(),
        1,
        "bug: the confirmed record is not listed as confirmed"
    );
    assert_eq!(
        writer.listed("rejected").await,
        Vec::<Value>::new(),
        "bug: a confirmed record is listed as rejected"
    );
}

#[tokio::test]
async fn an_outside_credential_never_reviews_proposals() {
    let writer = writer().await;
    let response = AxumTestRequest::get("/api/me/agent-proposals")
        .header("authorization", &format!("DPoP {}", writer.token))
        .send(app(&writer.world.resources))
        .await;
    assert!(
        matches!(response.status(), 401 | 403),
        "bug: an agent_write token read the review queue: {}",
        response.status()
    );
}

// ============================================================================
// The door: only an agent_write token, proven, at its own resource
// ============================================================================

#[tokio::test]
async fn the_door_refuses_every_other_credential_and_presentation() {
    let writer = writer().await;
    let world = &writer.world;
    let body = json!({"target_stream": RECOVERY, "records": [recovery(20)]});

    // No credential: the web session's cookie is not one.
    let response = AxumTestRequest::post(RECORDS)
        .header("cookie", &world.cookie)
        .json(&body)
        .send(app(&world.resources))
        .await;
    assert_eq!(
        response.status(),
        401,
        "bug: a session wrote: {}",
        response.body_text()
    );

    // The athlete's own session token, as Bearer.
    let session = post(world, Some(&writer.session().await), None, &body).await;
    assert!(
        matches!(session.status(), 401 | 403),
        "bug: a session wrote: {}",
        session.body_text()
    );

    // The agent_write token as Bearer, and under DPoP without a proof.
    let bearer = post(
        world,
        Some(&format!("Bearer {}", writer.token)),
        None,
        &body,
    )
    .await;
    assert_eq!(
        bearer.status(),
        401,
        "bug: Bearer agent_write: {}",
        bearer.body_text()
    );
    let unproven = post(world, Some(&format!("DPoP {}", writer.token)), None, &body).await;
    assert_eq!(
        unproven.status(),
        401,
        "bug: no proof: {}",
        unproven.body_text()
    );
    assert!(
        unproven
            .header("www-authenticate")
            .is_some_and(|c| c.contains("DPoP")),
        "bug: no DPoP challenge"
    );

    // A proof under another key.
    let foreign = post(
        world,
        Some(&format!("DPoP {}", writer.token)),
        Some((B, &writer.token)),
        &body,
    )
    .await;
    assert_eq!(foreign.status(), 401, "bug: key B proved key A's token");

    // The client's read token, audience the MCP resource.
    let read_code =
        code_of(&approve_with(world, &writer.client, &[], Some("training_coach")).await);
    let (read_token, _) = tokens(&exchange(world, &writer.client, &read_code).await);
    let read = post(world, Some(&format!("Bearer {read_token}")), None, &body).await;
    assert_eq!(
        read.status(),
        401,
        "bug: a read token wrote: {}",
        read.body_text()
    );

    assert_eq!(
        writer.stored().await,
        0,
        "bug: a refused request stored a record"
    );
}

// ============================================================================
// The body: one refusal refuses the request, and stores nothing
// ============================================================================

#[tokio::test]
async fn a_refused_body_stores_nothing_and_names_why() {
    let writer = writer().await;
    let not_granted = writer
        .propose("health.vault.sleep.summary", vec![recovery(20)])
        .await;
    assert_eq!(not_granted.status(), 403, "{}", not_granted.body_text());
    assert_eq!(
        body_of(&not_granted)["error"],
        "stream_not_granted",
        "bug: an ungranted stream refused for another reason"
    );

    let cases = [
        (
            json!({"local_date": "2026-11-20", "soreness": 2, "injury": 1}),
            "injury",
            "not_granted",
        ),
        (json!({"soreness": 2}), "local_date", "missing"),
        (
            json!({"local_date": "2026-11-20", "soreness": "sore"}),
            "soreness",
            "type",
        ),
        (
            json!({"local_date": "2026-11-20", "id": "x"}),
            "id",
            "as_set",
        ),
    ];
    for (record, field, reason) in cases {
        // A valid record first: the bad one still refuses the whole request.
        let response = writer
            .propose(RECOVERY, vec![recovery(21), record.clone()])
            .await;
        assert_eq!(response.status(), 400, "{record}: {}", response.body_text());
        let body = body_of(&response);
        assert_eq!(body["error"], "health_write_schema_violation", "{body}");
        assert_eq!(body["index"], 1, "{body}");
        assert_eq!(body["field"], field, "{body}");
        assert_eq!(body["reason"], reason, "{body}");
    }

    let t3 = writer
        .propose(
            "health.vault.conditions.summary",
            vec![json!({
                "effective_at": "2024-01-01T00:00:00Z",
                "code_system": "http://hl7.org/fhir/sid/icd-10", "code": "F32.9"
            })],
        )
        .await;
    assert_eq!(
        t3.status(),
        400,
        "bug: a T3-coded condition: {}",
        t3.body_text()
    );
    assert_eq!(
        body_of(&t3)["reason"],
        "tier_t3",
        "bug: a T3-coded condition refused for another reason"
    );

    assert_eq!(
        writer.stored().await,
        0,
        "bug: a refused request stored a record"
    );
}

#[tokio::test]
async fn a_clinical_proposal_stores_its_fhir_resource() {
    let writer = writer().await;
    let ids = pending_ids(
        &writer
            .propose(
                "health.vault.conditions.summary",
                vec![json!({
                    "effective_at": "2020-03-01T00:00:00Z",
                    "code_system": "http://snomed.info/sct", "code": "195967001"
                })],
            )
            .await,
    );
    let stored = writer
        .world
        .resources
        .common
        .repos
        .agent_written_records
        .list_agent_records(
            &writer.world.tenant_id,
            writer.world.user.id,
            AgentReviewState::Pending,
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        stored.len(),
        1,
        "bug: one clinical record proposed, another count stored"
    );
    assert_eq!(
        stored[0].id, ids[0],
        "bug: the stored id is not the one answered"
    );
    assert_eq!(stored[0].tier, "T2", "bug: a condition is not stored as T2");
    let fhir: Value = serde_json::from_str(stored[0].fhir.as_deref().unwrap()).unwrap();
    assert_eq!(
        fhir["resourceType"], "Condition",
        "bug: the condition's FHIR resource is not a Condition"
    );
    assert_eq!(
        fhir["id"],
        json!(ids[0]),
        "bug: the FHIR resource is not under the record's id"
    );
    let provenance: Value = serde_json::from_str(&stored[0].provenance).unwrap();
    assert_eq!(
        provenance["lane"], "AG",
        "bug: the provenance is not the agent lane"
    );
    assert_eq!(
        provenance["legal_basis"]["ref"],
        writer.grant_id.as_str(),
        "bug: the provenance's legal basis is not the grant"
    );
    assert_eq!(
        provenance["author"]["client_id"],
        writer.client.id.as_str(),
        "bug: the provenance does not name its client"
    );
}

// ============================================================================
// The caps: records a day, requests an hour
// ============================================================================

#[tokio::test]
async fn the_day_caps_what_is_stored_even_under_concurrent_requests() {
    let writer = writer().await;
    let first = writer.propose(RECOVERY, vec![recovery(1), recovery(2), recovery(3)]);
    let second = writer.propose(RECOVERY, vec![recovery(4), recovery(5), recovery(6)]);
    let (first, second) = tokio::join!(first, second);
    let statuses = [first.status(), second.status()];
    assert!(
        statuses.contains(&202) && statuses.contains(&429),
        "bug: two requests of 3 under a day of 5: {statuses:?}"
    );
    assert_eq!(
        writer.stored().await,
        3,
        "bug: the day stored more than it allows"
    );

    let two_more = writer
        .propose(RECOVERY, vec![recovery(7), recovery(8)])
        .await;
    assert_eq!(
        pending_ids(&two_more).len(),
        2,
        "bug: the refused count was not given back"
    );
    let over = writer.propose(RECOVERY, vec![recovery(9)]).await;
    assert_eq!(over.status(), 429, "{}", over.body_text());
    assert!(over.header("retry-after").is_some(), "bug: no Retry-After");
    let too_many = writer
        .propose(RECOVERY, (10..16).map(recovery).collect())
        .await;
    assert_eq!(
        too_many.status(),
        400,
        "bug: more records than a day in one request"
    );
    assert_eq!(
        writer.stored().await,
        5,
        "bug: the day stored other than its 5 records"
    );
}

#[tokio::test]
async fn the_hour_refuses_its_limit_plus_one() {
    let writer = writer_with(detail(50, Some(2))).await;
    for day in [1, 2] {
        let response = writer.propose(RECOVERY, vec![recovery(day)]).await;
        assert_eq!(
            response.status(),
            202,
            "request {day}: {}",
            response.body_text()
        );
    }
    let third = writer.propose(RECOVERY, vec![recovery(3)]).await;
    assert_eq!(
        third.status(),
        429,
        "bug: the hour's third request: {}",
        third.body_text()
    );
    assert_eq!(
        writer.stored().await,
        2,
        "bug: the hour stored other than its 2 records"
    );
}

/// Requests arriving together are counted as they are admitted: of six at
/// once under a two-an-hour grant, exactly two pass. A meter that reads the
/// hour, then writes its row, lets every one of them read the same count.
#[tokio::test]
async fn the_hour_holds_under_concurrent_requests() {
    let writer = writer_with(detail(50, Some(2))).await;
    let responses =
        join_all((1..=6).map(|day| writer.propose(RECOVERY, vec![recovery(day)]))).await;
    let statuses: Vec<u16> = responses.iter().map(AxumTestResponse::status).collect();
    assert_eq!(
        statuses.iter().filter(|status| **status == 202).count(),
        2,
        "bug: six requests at once under a two-an-hour grant: {statuses:?}"
    );
    assert!(
        statuses
            .iter()
            .all(|status| *status == 202 || *status == 429),
        "{statuses:?}"
    );
    assert_eq!(
        writer.stored().await,
        2,
        "bug: the hour stored other than its 2 records"
    );
}

/// A request whose hour cannot be counted is refused, as binding B refuses
/// it: the store refuses every new `jwt_usage` row, and nothing is admitted
/// uncounted.
#[tokio::test]
async fn a_request_the_hour_cannot_count_is_refused() {
    let writer = writer_with(detail(50, Some(5))).await;
    // Reads still work; only a new row is refused.
    match writer.world.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(
                "CREATE TRIGGER refuse_jwt_usage BEFORE INSERT ON jwt_usage \
                 BEGIN SELECT RAISE(ABORT, 'jwt_usage refused'); END",
            )
            .execute(db.pool())
            .await
            .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(
                "ALTER TABLE jwt_usage ADD CONSTRAINT refuse_jwt_usage CHECK (false) NOT VALID",
            )
            .execute(db.pool())
            .await
            .unwrap();
        }
    }
    let response = writer.propose(RECOVERY, vec![recovery(1)]).await;
    assert_ne!(
        response.status(),
        202,
        "bug: a request the hour could not count was admitted: {}",
        response.body_text()
    );
    assert_eq!(
        writer.stored().await,
        0,
        "bug: an uncounted request stored a record"
    );
}

// ============================================================================
// Revocation, the record log, and the lifecycle
// ============================================================================

#[tokio::test]
async fn a_revoked_grant_writes_no_more_and_leaves_its_pending_records() {
    let writer = writer().await;
    pending_ids(&writer.propose(RECOVERY, vec![recovery(20)]).await);
    let revoked = AxumTestRequest::delete(&format!("/api/me/oauth-grants/{}", writer.grant_id))
        .header("authorization", &writer.session().await)
        .send(app(&writer.world.resources))
        .await;
    assert!(
        matches!(revoked.status(), 200 | 204),
        "{}: {}",
        revoked.status(),
        revoked.body_text()
    );
    let after = writer.propose(RECOVERY, vec![recovery(21)]).await;
    assert_eq!(
        after.status(),
        401,
        "bug: a revoked grant wrote: {}",
        after.body_text()
    );
    let pending = writer.listed("pending").await;
    assert_eq!(
        pending.len(),
        1,
        "bug: revocation took the athlete's records"
    );
    assert_eq!(
        pending[0]["grant_live"], false,
        "bug: a revoked grant's record reads as live"
    );
}

/// The `record_log` worker over `resources`, draining agent records and
/// clinical review decisions.
fn record_log(resources: &ServerContext) -> RecordLogWorker {
    let repos = &resources.common.repos;
    RecordLogWorker::new(
        Arc::clone(&resources.common.activity_records),
        Arc::clone(&repos.import_tombstones),
        Arc::clone(&repos.account_deletion),
        Arc::clone(&repos.users),
        GrantReceiptOutbox {
            events: Arc::clone(&repos.oauth_grant_events),
            issuer_url: "https://issuer.example".to_owned(),
        },
        None,
        None,
    )
    .with_agent_records(Arc::clone(&repos.agent_written_records))
}

#[tokio::test]
async fn the_record_log_holds_one_ingest_and_one_review_per_record() {
    let writer = writer().await;
    let ids = pending_ids(
        &writer
            .propose(RECOVERY, vec![recovery(20), recovery(21)])
            .await,
    );
    writer.review(&[ids[0].as_str()], "reject").await;
    let worker = record_log(&writer.world.resources);
    let tick = worker.run().await.unwrap();
    assert_eq!(
        tick.agent_entries_logged, 3,
        "bug: two ingests and one review: {tick:?}"
    );
    assert_eq!(
        worker.run().await.unwrap().agent_entries_logged,
        0,
        "bug: a logged entry was appended again"
    );
    writer.review(&[ids[1].as_str()], "confirm").await;
    assert_eq!(
        worker.run().await.unwrap().agent_entries_logged,
        1,
        "bug: a later decision was not logged"
    );
}

#[tokio::test]
async fn the_agent_write_purge_deletes_the_proposals() {
    let writer = writer().await;
    pending_ids(
        &writer
            .propose(RECOVERY, vec![recovery(20), recovery(21)])
            .await,
    );
    let purge = writer
        .world
        .resources
        .common
        .repos
        .provider_data
        .purge_provider_data(AGENT_WRITE_PROVIDER)
        .await
        .unwrap();
    assert_eq!(
        purge.removed_from("agent_written_records"),
        2,
        "bug: {purge:?}"
    );
    assert_eq!(writer.stored().await, 0, "bug: the purge left proposals");
}

// ============================================================================
// "Today" is the athlete's civil date, wherever they live
// ============================================================================

/// The status of proposing a recovery row dated the athlete's today, or
/// their tomorrow when `tomorrow`, the athlete living in `zone`.
async fn propose_dated_in(zone: &str, tomorrow: bool) -> u16 {
    let writer = writer().await;
    writer
        .world
        .resources
        .common
        .repos
        .users
        .set_timezone(writer.world.user.id, zone)
        .await
        .unwrap();
    let today = Zone::from_name(zone).unwrap().date_at(Timestamp::now());
    let day = if tomorrow {
        today.succ().unwrap()
    } else {
        today
    };
    let row = json!({"local_date": day.to_string(), "soreness": 2, "fatigue": 3});
    writer.propose(RECOVERY, vec![row]).await.status()
}

#[tokio::test]
async fn a_record_dated_the_athletes_today_is_accepted_and_tomorrow_refused() {
    // UTC+14 is a day ahead of UTC from 10:00 UTC, UTC-11 a day behind
    // until 11:00 UTC: at any hour, one of them reads a date UTC does not.
    for zone in ["Pacific/Kiritimati", "Pacific/Pago_Pago"] {
        assert_eq!(
            propose_dated_in(zone, false).await,
            202,
            "bug: a record dated today in {zone} was refused as future"
        );
        assert_eq!(
            propose_dated_in(zone, true).await,
            400,
            "bug: a record dated tomorrow in {zone} was accepted"
        );
    }
}

/// Connected apps says which app may propose records, so the athlete can
/// find its proposals from its line.
#[tokio::test]
async fn connected_apps_names_the_app_that_may_propose_records() {
    let writer = writer().await;
    let response = AxumTestRequest::get("/api/me/oauth-grants")
        .header("authorization", &writer.session().await)
        .send(app(&writer.world.resources))
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let grants = body_of(&response)["grants"].as_array().unwrap().clone();
    let line = grants
        .iter()
        .find(|grant| grant["id"] == writer.grant_id.as_str())
        .unwrap_or_else(|| panic!("bug: the agent-write grant is listed: {grants:?}"));
    assert_eq!(line["agent_write"], true, "bug: {line}");
}

#[tokio::test]
async fn the_record_log_holds_one_review_per_decided_lab_record() {
    let resources = context(LabReaderModel::rules()).await;
    let athlete = seed_athlete(&resources, "lab-review-log").await;
    let (user, tenant) = (athlete.user_id, athlete.tenant);
    let repos = &resources.common.repos;
    let view = upload_lab_document(&resources, tenant, user, Bytes::from_static(REPORT))
        .await
        .unwrap();
    let (confirmed, rejected) = (&view.records[0].id, &view.records[1].id);
    for (id, decision) in [
        (confirmed, ReviewDecision::Confirmed),
        (rejected, ReviewDecision::Rejected),
    ] {
        assert!(
            repos
                .health_records
                .decide_clinical_record(&tenant, user, id, decision, Timestamp::now())
                .await
                .unwrap(),
            "bug: {decision:?} was not recorded"
        );
    }
    // The two decisions, as the outbox lists them, before the worker drains
    // them: a pending record has nothing to log.
    let decided = repos
        .agent_written_records
        .list_unlogged_clinical_reviews(500)
        .await
        .unwrap();
    let mut ids: Vec<&str> = decided.iter().map(|row| row.id.as_str()).collect();
    ids.sort_unstable();
    let mut expected = vec![confirmed.as_str(), rejected.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected, "bug: the outbox is not the two decisions");

    let worker = record_log(&resources);
    let tick = worker.run().await.unwrap();
    assert_eq!(
        tick.clinical_reviews_logged, 2,
        "bug: one review per decision: {tick:?}"
    );
    assert!(
        repos
            .agent_written_records
            .list_unlogged_clinical_reviews(500)
            .await
            .unwrap()
            .is_empty(),
        "bug: a logged review was left unmarked"
    );
    // Each review is in the athlete's log already: appending it again adds
    // nothing.
    let scope = Scope::new(tenant.as_uuid(), user);
    for row in &decided {
        let decision = match row.review_decision.as_str() {
            "confirmed" => LoggedDecision::Confirmed,
            _ => LoggedDecision::Rejected,
        };
        let appended = resources
            .common
            .activity_records
            .log_agent_write(
                &scope,
                EntryKind::Review,
                SourceKey::parse(&row.provider).unwrap(),
                &row.record_id,
                review_content(&row.record_id, decision),
            )
            .await
            .unwrap();
        assert!(
            !appended,
            "bug: the {} review of {} was not in the log",
            row.review_decision, row.id
        );
    }
    assert_eq!(
        worker.run().await.unwrap().clinical_reviews_logged,
        0,
        "bug: a logged review was appended again"
    );
}
