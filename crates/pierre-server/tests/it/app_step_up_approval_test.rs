// ABOUTME: The Dravr app's approval of an outside app's refused step-up, end to end on the real router with a soft passkey
// ABOUTME: A refused read or write leaves an ask the athlete's own session lists, reviews, approves or declines; the same token then succeeds

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # In-app step-up approval (carnet#1833)
//!
//! An outside app refused a lab read or an agent write the athlete could
//! allow leaves an ask under its token's parent grant. The athlete's own
//! Dravr session lists it (`GET /api/me/step-ups`), reviews it (the options
//! answer the review's plain lines and a passkey ceremony bound to the ask),
//! and approves it with that passkey: the child the hosted consent screen
//! would have stored is stored under the parent, the ask is deleted, and the
//! app's **same token** succeeds on its next call.
//!
//! Refused: any credential but the athlete's own session (an API key, an
//! admin's support session, the outside app's own token), another athlete's
//! ask, an ask whose parent was revoked, an expired ask, a host whose Host
//! Profile claim lapsed (`410`, the ask dropped), an assertion bound to
//! another ask (`409`), a passkey still on its hold and a suspended account.
//! Declining forgets the ask. A hosted re-authorization that stores the
//! child forgets the app's asks of that kind too.

use crate::agent_write_grant_test::{rows, word_agent_write, write_child_of, write_detail};
use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::consent_form::hidden_field;
use crate::helpers::impersonation::impersonation_of;
use crate::helpers::passkey::{enrol_passkey_held_until, passkeys_on, PASSKEY_ORIGIN};
use crate::oauth2_grant_details_test::{
    app, approve_with, code_of, exchange, live_grants, mcp_resource, passkey_world, register,
    tokens, world_with, Client, World,
};
use crate::oauth2_step_up_challenge_test::{asks, parent_in};
use crate::oauth2_step_up_test::{
    allow_health_records, approve_asking, authorize_asking, challenged_scope, children, file_a_lab,
    hosted_sign_in, light_step_up, param, read_records, records_status,
};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::passkeys::RequestChallengeResponse;
use pierre_core::constants::legal::PRIVACY_ACCEPTANCE_VERSION;
use pierre_core::models::{
    GrantActor, GrantApproval, HostProfileClaim, LegalAcceptanceSource, LegalAcceptanceSurface,
    OAuthClientGrant, PendingStepUpKind, UserStatus, WriteChildGrant, AGENT_WRITE_SCOPE,
    PENDING_STEP_UP_TTL_SECS,
};
use pierre_database::repositories::{NewPendingStepUp, PendingStepUp};
use serde_json::{json, Value};
use url::Url;
use uuid::Uuid;
use webauthn_authenticator_rs::WebauthnAuthenticator;

/// The write tool an app is refused.
const TOOL: &str = "propose_health_records";
/// The stream the refused write names, as the tool takes it.
const WRITE_STREAM: &str = "health.vault.recovery.daily.summary";
/// [`WRITE_STREAM`] as an ask names it.
const WRITE_STREAM_NAME: &str = "recovery.daily.summary";
/// The T2 stream a refused lab read names.
const LABS: &str = "labs.summary";
/// A second stream of the one-off question, left unticked.
const WORKOUTS: &str = "workout.summary";

// ============================================================================
// The routes, as the Dravr app calls them
// ============================================================================

/// The athlete's own Dravr session, as the mobile app sends it.
async fn session(world: &World) -> String {
    format!(
        "Bearer {}",
        common::generate_test_token(&world.resources, &world.user).await
    )
}

/// `GET /api/me/step-ups` under `authorization`.
async fn list(world: &World, authorization: &str) -> AxumTestResponse {
    AxumTestRequest::get("/api/me/step-ups")
        .header("authorization", authorization)
        .send(app(&world.resources))
        .await
}

/// `POST /api/me/step-ups/{id}/approval/options` under `authorization`.
async fn options(world: &World, authorization: &str, id: &str) -> AxumTestResponse {
    AxumTestRequest::post(&format!("/api/me/step-ups/{id}/approval/options"))
        .header("authorization", authorization)
        .send(app(&world.resources))
        .await
}

/// `POST /api/me/step-ups/{id}/approval` with `body` under `authorization`.
async fn approve(world: &World, authorization: &str, id: &str, body: &Value) -> AxumTestResponse {
    AxumTestRequest::post(&format!("/api/me/step-ups/{id}/approval"))
        .header("authorization", authorization)
        .json(body)
        .send(app(&world.resources))
        .await
}

/// `POST /api/me/step-ups/{id}/decline` under `authorization`.
async fn decline(world: &World, authorization: &str, id: &str) -> AxumTestResponse {
    AxumTestRequest::post(&format!("/api/me/step-ups/{id}/decline"))
        .header("authorization", authorization)
        .send(app(&world.resources))
        .await
}

/// A response's JSON body; `null` when it has none.
fn body_of(response: &AxumTestResponse) -> Value {
    serde_json::from_str(&response.body_text()).unwrap_or(Value::Null)
}

/// The asks `GET /api/me/step-ups` lists under `authorization`.
async fn listed(world: &World, authorization: &str) -> Vec<Value> {
    let response = list(world, authorization).await;
    assert_eq!(response.status(), 200, "the list: {}", response.body_text());
    assert_eq!(
        response.header("cache-control"),
        Some("no-store"),
        "bug: the athlete's asks may be cached"
    );
    body_of(&response)["step_ups"]
        .as_array()
        .unwrap_or_else(|| panic!("a list: {}", response.body_text()))
        .clone()
}

/// The athlete's passkey's answer to the ceremony `review` carries, as the
/// browser's `PublicKeyCredential` JSON.
async fn sign(world: &World, review: &Value) -> Value {
    let request: RequestChallengeResponse =
        serde_json::from_value(review["options"].clone()).unwrap();
    let passkey = world
        .passkey
        .as_ref()
        .expect("a passkey world: its athlete holds a passkey");
    let mut authenticator = passkey.lock().await;
    let credential = authenticator
        .do_authentication(Url::parse(PASSKEY_ORIGIN).unwrap(), request)
        .expect("the soft passkey answers the assertion");
    serde_json::to_value(credential).unwrap()
}

/// The review of ask `id` under the athlete's session, and the approval
/// body its passkey signed (every offered stream left ticked).
async fn reviewed(world: &World, id: &str) -> (Value, Value) {
    let response = options(world, &session(world).await, id).await;
    assert_eq!(
        response.status(),
        200,
        "the review of {id}: {}",
        response.body_text()
    );
    assert_eq!(
        response.header("cache-control"),
        Some("no-store"),
        "bug: the review's ceremony may be cached"
    );
    let review = body_of(&response);
    let credential = sign(world, &review).await;
    let body = json!({"ceremony_id": review["ceremony_id"], "response": credential});
    (review, body)
}

/// The waiting ask of `kind`.
async fn ask_of(world: &World, kind: PendingStepUpKind) -> PendingStepUp {
    asks(world)
        .await
        .into_iter()
        .find(|ask| ask.kind == kind)
        .unwrap_or_else(|| panic!("premise: a {kind:?} ask is waiting"))
}

/// The sorted strings of a JSON array.
fn sorted(value: &Value) -> Vec<String> {
    let mut names: Vec<String> = value
        .as_array()
        .unwrap_or_else(|| panic!("an array: {value}"))
        .iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

// ============================================================================
// The refusals that leave an ask
// ============================================================================

/// On `world`, a T2 host's training-coach parent, the athlete's lab result
/// and health-records consent, and the host's lab read refused: the client,
/// the parent's id, its token and the ask the refusal left.
async fn refused_read_in(world: &World) -> (Client, String, String, PendingStepUp) {
    let (client, parent, token) = parent_in(world).await;
    file_a_lab(world).await;
    allow_health_records(world).await;
    let (status, _, body) = records_status(world, &token, "labs").await;
    assert_eq!(status, 403, "premise: the lab read is refused: {body}");
    let ask = ask_of(world, PendingStepUpKind::OneOffRead).await;
    assert_eq!(ask.parent_grant_id, parent, "premise: {ask:?}");
    (client, parent, token, ask)
}

/// [`refused_read_in`] on a fresh passkey world.
async fn refused_read() -> (World, Client, String, String, PendingStepUp) {
    let world = passkey_world().await;
    let (client, parent, token, ask) = refused_read_in(&world).await;
    (world, client, parent, token, ask)
}

/// Record `streams` on `ask` again at `now`, as a later refusal under the
/// same parent records them.
async fn record_again(world: &World, ask: &PendingStepUp, streams: &[String], now: Timestamp) {
    let recorded = world
        .resources
        .common
        .repos
        .pending_step_ups
        .record_pending_step_up(
            &NewPendingStepUp {
                tenant_id: &ask.tenant_id,
                user_id: &ask.user_id,
                client_id: &ask.client_id,
                parent_grant_id: &ask.parent_grant_id,
                kind: ask.kind,
                streams,
                tool_name: &ask.tool_name,
            },
            now,
        )
        .await
        .unwrap();
    assert_eq!(
        recorded.as_deref(),
        Some(ask.id.as_str()),
        "fixture: the same ask is recorded again"
    );
}

/// `POST /mcp` proposing a recovery row of `day` under `bearer`, dialed at
/// the MCP resource's host.
async fn write_call(world: &World, bearer: &str, day: u32) -> AxumTestResponse {
    let origin = Url::parse(&mcp_resource(world)).unwrap();
    let host = origin.port().map_or_else(
        || origin.host_str().unwrap().to_owned(),
        |port| format!("{}:{port}", origin.host_str().unwrap()),
    );
    let record = json!({"local_date": format!("2026-11-{day:02}"), "soreness": 2, "fatigue": 3});
    AxumTestRequest::post("/mcp")
        .header("host", &host)
        .header("x-forwarded-proto", origin.scheme())
        .header("authorization", bearer)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": TOOL,
                "arguments": {"target_stream": WRITE_STREAM, "records": [record]},
            },
        }))
        .send(app(&world.resources))
        .await
}

/// The structured answer of a `tools/call` served 200, and whether it is an
/// error: its `structuredContent`, else the JSON block of its content.
fn tool_result(response: &AxumTestResponse) -> (Value, bool) {
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let body = body_of(response);
    let result = &body["result"];
    assert!(result.is_object(), "a tool result: {body}");
    let structured = if result["structuredContent"].is_object() {
        result["structuredContent"].clone()
    } else {
        result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .find_map(|text| serde_json::from_str::<Value>(text).ok())
            .unwrap_or(Value::Null)
    };
    (structured, result["isError"].as_bool().unwrap_or(false))
}

/// The client's training-coach read package on `world`: the client, the
/// parent's id and its Bearer header.
async fn read_package(world: &World) -> (Client, String, String) {
    let client = register(world).await;
    let approved = approve_with(world, &client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let (token, _) = tokens(&exchange(world, &client, &code_of(&approved)).await);
    let parent = live_grants(world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id && grant.scope != AGENT_WRITE_SCOPE)
        .expect("the read grant is live")
        .id;
    (client, parent, format!("Bearer {token}"))
}

/// A write child of `parent` that expired an hour ago, stored straight
/// through the repository: its id.
async fn expired_write_child(world: &World, client: &Client, parent: &str) -> String {
    let child = WriteChildGrant {
        grant: OAuthClientGrant {
            id: Uuid::new_v4().to_string(),
            user_id: world.user.id.to_string(),
            tenant_id: world.tenant_id.clone(),
            client_id: client.id.clone(),
            scope: AGENT_WRITE_SCOPE.to_owned(),
            granted_at: Timestamp::now(),
            revoked_at: None,
            consent_version: Some("digest".to_owned()),
            consent_locale: Some("en".to_owned()),
            authorization_details: Some(json!([write_detail("none")]).to_string()),
            expires_at: Some(Timestamp::now() - Elapsed::hours(1)),
        },
        parent_grant_id: parent.to_owned(),
    };
    world
        .resources
        .common
        .repos
        .oauth2_server
        .store_write_child_grant(&child, &GrantApproval::by_user())
        .await
        .unwrap()
        .expect("stored under the live parent")
}

// ============================================================================
// Approval end to end
// ============================================================================

/// A refused lab read is listed, reviewed in plain lines and approved with
/// one stream unticked: the child holds the rest, the ask is gone, and the
/// app's same token reads the lab.
#[tokio::test]
async fn a_refused_read_is_approved_in_the_app_for_the_streams_left_ticked() {
    let (world, client, parent, token, ask) = refused_read().await;
    // A later refusal under the same parent named workouts too.
    record_again(&world, &ask, &[WORKOUTS.to_owned()], Timestamp::now()).await;
    let athlete = session(&world).await;

    let rows = listed(&world, &athlete).await;
    assert_eq!(rows.len(), 1, "bug: one ask, one row: {rows:?}");
    let row = &rows[0];
    assert_eq!(row["id"], ask.id.as_str(), "bug: {row}");
    assert_eq!(row["kind"], "one_off_read", "bug: {row}");
    assert_eq!(row["client_id"], client.id.as_str(), "bug: {row}");
    assert_eq!(row["client_name"], "Grant details client", "bug: {row}");
    assert_eq!(row["tool_name"], "get_health_records", "bug: {row}");
    assert_eq!(
        sorted(&row["streams"]),
        [LABS, WORKOUTS],
        "bug: the row names other streams than the refusals did: {row}"
    );
    assert!(row["expires_at"].is_string(), "bug: {row}");

    let (review, mut body) = reviewed(&world, &ask.id).await;
    assert!(review["ceremony_id"].is_string(), "bug: {review}");
    assert!(review["options"].is_object(), "bug: {review}");
    assert_eq!(
        sorted(&review["streams"]),
        [LABS, WORKOUTS],
        "bug: the review offers other streams than the ask names: {review}"
    );
    let lines = sorted(&review["lines"]);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("asks for a one-off look at your health records")),
        "bug: the review does not say what the hosted screen says: {lines:?}"
    );
    assert!(
        lines.iter().all(|line| !line.contains('<')),
        "bug: the review's lines carry markup: {lines:?}"
    );
    assert!(
        review["allow_label"].is_string() && review["deny_label"].is_string(),
        "bug: {review}"
    );

    // Workouts unticked.
    body["streams"] = json!([LABS]);
    let approved = approve(&world, &athlete, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        204,
        "bug: the approval was refused: {}",
        approved.body_text()
    );
    let stored = children(&world).await;
    assert_eq!(stored.len(), 1, "bug: no child stored: {stored:?}");
    assert_eq!(
        stored[0].terms.parent_grant_id, parent,
        "bug: the child is not under the ask's parent"
    );
    let details = stored[0]
        .grant
        .authorization_details
        .clone()
        .unwrap_or_default();
    assert!(
        details.contains(LABS) && !details.contains(WORKOUTS),
        "bug: the child does not hold exactly the ticked stream: {details}"
    );
    assert!(asks(&world).await.is_empty(), "bug: the answered ask waits");
    assert!(
        listed(&world, &athlete).await.is_empty(),
        "bug: the answered ask is listed"
    );

    // The app's same token reads the lab now.
    let labs = read_records(&world, &token, "labs", Some("T2")).await;
    assert!(
        labs.to_string().contains("ferritin"),
        "bug: the approved read was not served to the same token: {labs}"
    );
}

/// A refused write is approved in the app: a write child under the token's
/// package, and the same token proposes the record.
#[tokio::test]
async fn a_refused_write_is_approved_in_the_app_and_the_same_token_writes() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let (client, parent, bearer) = read_package(&world).await;
    let refused = write_call(&world, &bearer, 20).await;
    assert_eq!(
        refused.status(),
        403,
        "premise: no write child is challenged: {}",
        refused.body_text()
    );
    let ask = ask_of(&world, PendingStepUpKind::AgentWrite).await;
    let athlete = session(&world).await;

    let rows = listed(&world, &athlete).await;
    assert_eq!(rows.len(), 1, "bug: {rows:?}");
    assert_eq!(rows[0]["kind"], "agent_write", "bug: {rows:?}");
    assert_eq!(rows[0]["tool_name"], TOOL, "bug: {rows:?}");
    assert_eq!(rows[0]["client_id"], client.id.as_str(), "bug: {rows:?}");

    let (review, body) = reviewed(&world, &ask.id).await;
    assert_eq!(
        review["streams"],
        json!([WRITE_STREAM_NAME]),
        "bug: the review offers other streams than the call named: {review}"
    );
    let lines = sorted(&review["lines"]);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("asks to propose records (test wording)")),
        "bug: the review does not word the write: {lines:?}"
    );
    let approved = approve(&world, &athlete, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        204,
        "bug: the approval was refused: {}",
        approved.body_text()
    );
    assert!(
        write_child_of(&world, &parent).await.is_some(),
        "bug: no write child under the token's package"
    );
    assert!(asks(&world).await.is_empty(), "bug: the answered ask waits");

    let (content, is_error) = tool_result(&write_call(&world, &bearer, 20).await);
    assert!(
        !is_error,
        "bug: the same token's write was refused after the approval: {content}"
    );
}

/// An expired write child is renewed in the app: a new child, and the same
/// token writes again.
#[tokio::test]
async fn an_expired_write_child_is_renewed_in_the_app() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let (client, parent, bearer) = read_package(&world).await;
    let expired = expired_write_child(&world, &client, &parent).await;
    let (content, is_error) = tool_result(&write_call(&world, &bearer, 19).await);
    assert!(
        is_error,
        "premise: an expired child admits no write: {content}"
    );
    assert_eq!(content["error_code"], "grant_expired", "premise: {content}");
    let ask = ask_of(&world, PendingStepUpKind::AgentWrite).await;
    assert_eq!(ask.streams, vec![WRITE_STREAM_NAME.to_owned()], "premise");

    let (_, body) = reviewed(&world, &ask.id).await;
    let approved = approve(&world, &session(&world).await, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        204,
        "bug: the renewal was refused: {}",
        approved.body_text()
    );
    // The expired row may stay unrevoked; a new one must stand beside it.
    let renewed = rows(&world).await.into_iter().any(|(id, scope, of, live)| {
        live && scope == AGENT_WRITE_SCOPE
            && of.as_deref() == Some(parent.as_str())
            && id != expired
    });
    assert!(renewed, "bug: no new write child after the renewal");

    let (content, is_error) = tool_result(&write_call(&world, &bearer, 19).await);
    assert!(
        !is_error,
        "bug: the same token's write was refused after the renewal: {content}"
    );
}

/// Declining forgets the ask; a second decline finds nothing.
#[tokio::test]
async fn declining_an_ask_forgets_it() {
    let (world, _client, _parent, _token, ask) = refused_read().await;
    let athlete = session(&world).await;
    let declined = decline(&world, &athlete, &ask.id).await;
    assert_eq!(declined.status(), 204, "bug: {}", declined.body_text());
    assert!(asks(&world).await.is_empty(), "bug: the declined ask waits");
    assert!(
        listed(&world, &athlete).await.is_empty(),
        "bug: the declined ask is listed"
    );
    assert!(
        children(&world).await.is_empty(),
        "bug: a decline stored a child"
    );
    assert_eq!(
        decline(&world, &athlete, &ask.id).await.status(),
        404,
        "bug: a declined ask was declined again"
    );
    assert_eq!(
        options(&world, &athlete, &ask.id).await.status(),
        404,
        "bug: a declined ask was reviewed"
    );
}

/// The hosted consent screen's step-up for the same app answers its ask.
#[tokio::test]
async fn a_hosted_step_up_answers_the_apps_ask() {
    let (world, client, _parent, token, _ask) = refused_read().await;
    let (_, challenge, _) = records_status(&world, &token, "labs").await;
    let scope = challenged_scope(&challenge);
    let screen = authorize_asking(
        &world,
        &client,
        &hosted_sign_in(&world),
        &[("scope", &scope)],
    )
    .await;
    assert_eq!(screen.status(), 200, "{}", screen.body_text());
    let digest =
        hidden_field(&screen.body_text(), "review_digest").expect("the screen carries its digest");
    let approved = approve_asking(
        &world,
        &client,
        (&hosted_sign_in(&world), &digest),
        &[("scope", &scope)],
    )
    .await;
    assert!(
        param(&approved, "error").is_empty(),
        "premise: the hosted step-up was approved: {:?}",
        approved.header("location")
    );
    assert_eq!(
        children(&world).await.len(),
        1,
        "premise: a child is stored"
    );
    assert!(
        asks(&world).await.is_empty(),
        "bug: the hosted approval left the app's ask waiting"
    );
}

// ============================================================================
// Refusals
// ============================================================================

/// Assert a refusal left `ask` waiting and stored no child.
async fn assert_untouched(world: &World, ask: &PendingStepUp, what: &str) {
    assert!(
        asks(world).await.iter().any(|waiting| waiting.id == ask.id),
        "bug: {what} removed the ask"
    );
    assert!(
        children(world).await.is_empty(),
        "bug: {what} stored a child"
    );
}

/// An API key, an admin's support session and the outside app's own token
/// answer nothing: only the athlete's own Dravr session does.
#[tokio::test]
async fn only_the_athletes_own_session_answers_an_ask() {
    let (world, _client, _parent, token, ask) = refused_read().await;
    let api_key = common::issue_test_api_key(
        &world.resources.agent.database,
        world.user.id,
        "step-up approval",
    )
    .await
    .unwrap();
    let support = impersonation_of(&world.resources, &session(&world).await).await;
    let outside = format!("Bearer {token}");
    let (_, body) = reviewed(&world, &ask.id).await;

    for (who, authorization) in [
        ("an API key", api_key.as_str()),
        ("a support session", support.as_str()),
        ("the outside app's token", outside.as_str()),
    ] {
        let answers = [
            ("list", list(&world, authorization).await),
            ("options", options(&world, authorization, &ask.id).await),
            (
                "approval",
                approve(&world, authorization, &ask.id, &body).await,
            ),
            ("decline", decline(&world, authorization, &ask.id).await),
        ];
        for (route, response) in answers {
            assert_eq!(
                response.status(),
                403,
                "bug: {who} reached the {route}: {}",
                response.body_text()
            );
        }
        assert_untouched(&world, &ask, who).await;
    }
}

/// Another athlete's session, in their own tenant, neither sees nor answers
/// the ask.
#[tokio::test]
async fn another_tenants_athlete_cannot_reach_the_ask() {
    let (world, _client, _parent, _token, ask) = refused_read().await;
    let (_, other) = common::create_test_tenant(
        &world.resources,
        &format!("step_up_other_{}@example.test", Uuid::new_v4()),
    )
    .await
    .unwrap();
    let other = format!("Bearer {other}");
    assert!(
        listed(&world, &other).await.is_empty(),
        "bug: another tenant's athlete sees the ask"
    );
    let body = json!({"ceremony_id": "none", "response": {}});
    for (route, response) in [
        ("options", options(&world, &other, &ask.id).await),
        ("approval", approve(&world, &other, &ask.id, &body).await),
        ("decline", decline(&world, &other, &ask.id).await),
    ] {
        assert_eq!(
            response.status(),
            404,
            "bug: another tenant's athlete reached the {route}: {}",
            response.body_text()
        );
    }
    assert_untouched(&world, &ask, "another tenant's athlete").await;
}

/// A revoked parent takes its ask out of the list and out of reach.
#[tokio::test]
async fn a_revoked_parent_leaves_no_ask_to_approve() {
    let (world, _client, parent, _token, ask) = refused_read().await;
    let athlete = session(&world).await;
    let (_, body) = reviewed(&world, &ask.id).await;
    assert!(
        world
            .resources
            .common
            .repos
            .oauth2_server
            .revoke_client_grant(
                &parent,
                &world.user.id.to_string(),
                &world.tenant_id,
                GrantActor::User,
            )
            .await
            .unwrap(),
        "fixture: the parent is revoked"
    );
    assert!(
        listed(&world, &athlete).await.is_empty(),
        "bug: an ask under a revoked parent is listed"
    );
    let approved = approve(&world, &athlete, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        404,
        "bug: an ask under a revoked parent was found: {}",
        approved.body_text()
    );
    assert!(
        children(&world).await.is_empty(),
        "bug: a child was stored under a revoked parent"
    );
}

/// An ask past its expiry is neither listed nor reviewed.
#[tokio::test]
async fn an_expired_ask_is_neither_listed_nor_approved() {
    let (world, _client, _parent, _token, ask) = refused_read().await;
    let lapsed = Timestamp::now() - Elapsed::seconds(PENDING_STEP_UP_TTL_SECS + 60);
    record_again(&world, &ask, &ask.streams, lapsed).await;
    let athlete = session(&world).await;
    assert!(
        listed(&world, &athlete).await.is_empty(),
        "bug: an expired ask is listed"
    );
    let answer = options(&world, &athlete, &ask.id).await;
    assert_eq!(
        answer.status(),
        404,
        "bug: an expired ask was reviewed: {}",
        answer.body_text()
    );
    assert!(children(&world).await.is_empty(), "bug: a child was stored");
}

/// A host whose own Host Profile T2 claim lapsed can no longer be stepped
/// up: the review answers `410` and drops the ask.
#[tokio::test]
async fn a_lapsed_host_profile_claim_drops_the_ask_with_410() {
    let world = passkey_world().await;
    // A DCR client: no metadata declares its Host Profile, only its calls.
    let client = register(&world).await;
    light_step_up(&world);
    file_a_lab(&world).await;
    allow_health_records(&world).await;
    let approved = approve_with(&world, &client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let (token, _) = tokens(&exchange(&world, &client, &code_of(&approved)).await);
    let parent = live_grants(&world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id)
        .expect("the parent grant is live")
        .id;
    let refused = labs_claiming_t2(&world, &token).await;
    assert_eq!(
        refused.status(),
        403,
        "premise: the host's own T2 claim is challenged: {}",
        refused.body_text()
    );
    let ask = ask_of(&world, PendingStepUpKind::OneOffRead).await;

    // The claim ages past its window.
    let stale = HostProfileClaim {
        client_grant_id: parent,
        tier_max: "T2".to_owned(),
        seen_at: Timestamp::now() - Elapsed::seconds(16 * 60),
    };
    assert!(
        world
            .resources
            .common
            .repos
            .host_profile_claims
            .record_host_profile_claim(&world.tenant_id, &world.user.id.to_string(), &stale)
            .await
            .unwrap(),
        "fixture: the stale claim is recorded"
    );
    let answer = options(&world, &session(&world).await, &ask.id).await;
    assert_eq!(
        answer.status(),
        410,
        "bug: a lapsed claim was reviewed: {}",
        answer.body_text()
    );
    assert!(
        asks(&world).await.is_empty(),
        "bug: an ask no approval can answer still waits"
    );
    assert!(children(&world).await.is_empty(), "bug: a child was stored");
}

/// `get_health_records` of labs over `/mcp` under `token`, the request
/// declaring a Host Profile T2 itself.
async fn labs_claiming_t2(world: &World, token: &str) -> AxumTestResponse {
    AxumTestRequest::post("/mcp")
        .header("authorization", &format!("Bearer {token}"))
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "get_health_records")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_health_records",
                "arguments": {"kind": "labs"},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": {"name": "dcr-host", "version": "1"},
                    "io.modelcontextprotocol/clientCapabilities": {"extensions": {
                        "app.dravr.vault/host-profile": {"tier_max": "T2", "version": 1}
                    }},
                },
            },
        }))
        .send(app(&world.resources))
        .await
}

/// A passkey assertion made for one ask approves no other: `409`, and
/// nothing is stored.
#[tokio::test]
async fn an_assertion_bound_to_another_ask_is_refused_409() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let (_client, parent, token, read_ask) = refused_read_in(&world).await;
    let refused = write_call(&world, &format!("Bearer {token}"), 20).await;
    assert_eq!(
        refused.status(),
        403,
        "premise: the write is challenged: {}",
        refused.body_text()
    );
    let write_ask = ask_of(&world, PendingStepUpKind::AgentWrite).await;

    // Signed for the read ask, posted to the write ask.
    let (_, body) = reviewed(&world, &read_ask.id).await;
    let crossed = approve(&world, &session(&world).await, &write_ask.id, &body).await;
    assert_eq!(
        crossed.status(),
        409,
        "bug: an assertion for another ask was not refused as changed: {}",
        crossed.body_text()
    );
    assert!(
        write_child_of(&world, &parent).await.is_none(),
        "bug: a write child was stored on another ask's assertion"
    );
    assert_untouched(&world, &write_ask, "a crossed assertion").await;
    assert_untouched(&world, &read_ask, "a crossed assertion").await;
}

/// A passkey assertion whose signature does not verify is a `403` the web
/// app reads as "try the passkey again": `details.reason` names it.
#[tokio::test]
async fn an_assertion_that_does_not_verify_is_refused_as_not_confirmed() {
    let world = passkey_world().await;
    let (_client, _parent, _token, ask) = refused_read_in(&world).await;
    let (_, mut body) = reviewed(&world, &ask.id).await;
    let signature = body["response"]["response"]["signature"]
        .as_str()
        .expect("premise: the assertion carries a signature")
        .to_owned();
    let flipped = if signature.starts_with('A') { "B" } else { "A" };
    body["response"]["response"]["signature"] = json!(format!("{flipped}{}", &signature[1..]));
    let approved = approve(&world, &session(&world).await, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        403,
        "bug: a forged assertion was not refused: {}",
        approved.body_text()
    );
    assert_eq!(
        body_of(&approved)["details"]["reason"],
        "passkey_not_confirmed",
        "bug: the web app cannot tell a failed passkey from another refusal: {}",
        approved.body_text()
    );
    assert_untouched(&world, &ask, "a forged assertion").await;
}

/// A passkey still on its hold approves nothing yet.
#[tokio::test]
async fn a_held_passkey_cannot_approve_yet() {
    let world = world_with(passkeys_on(common::test_server_config())).await;
    enrol_passkey_held_until(
        &world.resources,
        &world.user,
        Timestamp::now() + Elapsed::days(1),
    )
    .await;
    let (_client, _parent, _token, ask) = refused_read_in(&world).await;
    let athlete = session(&world).await;
    let answer = options(&world, &athlete, &ask.id).await;
    assert_eq!(
        answer.status(),
        403,
        "bug: a held passkey was offered a ceremony: {}",
        answer.body_text()
    );
    let body = json!({"ceremony_id": "none", "response": {}});
    let approved = approve(&world, &athlete, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        403,
        "bug: a held passkey approved: {}",
        approved.body_text()
    );
    assert_untouched(&world, &ask, "a held passkey").await;
}

/// A suspended account approves nothing, even with a signed review.
#[tokio::test]
async fn a_suspended_account_cannot_approve() {
    let (world, _client, _parent, _token, ask) = refused_read().await;
    let (_, body) = reviewed(&world, &ask.id).await;
    let athlete = session(&world).await;
    let _suspended = world
        .resources
        .common
        .repos
        .users
        .update_status(world.user.id, UserStatus::Suspended, Some(world.user.id))
        .await
        .unwrap();
    let approved = approve(&world, &athlete, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        403,
        "bug: a suspended account approved: {}",
        approved.body_text()
    );
    assert_eq!(
        body_of(&approved)["code"],
        "AccountSuspended",
        "bug: the refusal does not name the account's state: {}",
        approved.body_text()
    );
    assert!(
        children(&world).await.is_empty(),
        "bug: a suspended account stored a child"
    );
}

/// An account the Terms block approves nothing: its standing acceptance is of
/// other versions, so its session is refused with where to accept before the
/// approval runs, and no child is stored (carnet#1081).
#[tokio::test]
async fn an_account_the_terms_block_cannot_approve() {
    let (world, _client, _parent, _token, ask) = refused_read().await;
    let (_, body) = reviewed(&world, &ask.id).await;
    let athlete = session(&world).await;
    let _stale = world
        .resources
        .common
        .repos
        .legal_acceptances
        .record_legal_acceptance(
            world.user.id,
            "2000-01-01",
            PRIVACY_ACCEPTANCE_VERSION,
            LegalAcceptanceSource::Gate,
            LegalAcceptanceSurface::Web,
            None,
        )
        .await
        .unwrap();
    let approved = approve(&world, &athlete, &ask.id, &body).await;
    assert_eq!(
        approved.status(),
        403,
        "bug: an account the Terms block approved: {}",
        approved.body_text()
    );
    assert_eq!(
        body_of(&approved)["code"],
        "LegalAcceptanceRequired",
        "bug: the refusal does not say the Terms are owed: {}",
        approved.body_text()
    );
    assert_eq!(
        body_of(&approved)["details"]["action"],
        "accept_legal_terms",
        "bug: the refusal does not name what to do: {}",
        approved.body_text()
    );
    assert!(
        children(&world).await.is_empty(),
        "bug: an account the Terms block stored a child"
    );
}
