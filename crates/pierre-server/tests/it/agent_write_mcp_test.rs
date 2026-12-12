// ABOUTME: Binding B end to end (owl PDPP §7.3, §7.4, §7.7): propose_health_records over /mcp and A2A, under the package's write child
// ABOUTME: Listed to a live package alone; challenged for health:write:<stream>, typed when revoked or expired, written once approved

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1544 slice 4c, plan revision 21 §21.4 B3 and §21.7. Each test
//! holds a read package (the training-coach preset, a detailed read-only
//! grant) and calls the write tool with and without a write child, with and
//! without the athlete's passkey confirmation, and with and without `DPoP`.
//! A refused call the athlete could cure also leaves an ask they approve in
//! the Dravr app (carnet#1833), for the one stream it named.

use crate::agent_write_grant_test::{
    approve, approve_proved, mcp_origin, package_request, redeem, screen, word_agent_write,
    write_child_of, write_detail,
};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::impersonation::support_grant;
use crate::oauth2_grant_details_test::{
    app, approve_with, code_of, exchange, live_grants, mcp_resource, passkey_world, register,
    tokens, world, Client, World,
};
use crate::oauth2_step_up_challenge_test::{asks, in_app_link};
use crate::oauth2_step_up_test::{challenged_scope, hosted_sign_in, param};
use dravr_barrage::agent_write::row_schema;
use dravr_barrage::Stream;
use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use futures_util::future::join_all;
use pierre_contremaitre::consent_strings::health_field_key;
use pierre_core::models::usage::JwtUsage;
use pierre_core::models::{
    GrantActor, GrantApproval, OAuthClientGrant, PendingStepUpKind, WriteChildGrant,
    AGENT_WRITE_SCOPE,
};
use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::repositories::{AgentReviewState, USER_EXPORT_TABLES};
use pierre_test_support::dpop::A;
use pierre_tool_runtime::context::SUPPORT_SESSION;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::support_session::CALLER_CREDENTIAL;
use pierre_tool_runtime::tool_access::CallerRole;
use serde_json::{json, Value};
use uuid::Uuid;

const TOOL: &str = "propose_health_records";
const STREAM: &str = "health.vault.recovery.daily.summary";
/// [`STREAM`] as a step-up names it.
const STREAM_NAME: &str = "recovery.daily.summary";

/// A recovery row of `day` this month.
fn recovery(day: u32) -> Value {
    json!({"local_date": format!("2026-11-{day:02}"), "soreness": 2, "fatigue": 3})
}

/// The arguments of one proposal of `records`.
fn proposal(records: &[Value]) -> Value {
    json!({"target_stream": STREAM, "records": records})
}

/// `POST /mcp` with `body` under `authorization`, with `proof` as its
/// `DPoP` header, dialed at the MCP resource's host.
async fn mcp(
    world: &World,
    authorization: &str,
    proof: Option<&str>,
    body: &Value,
) -> AxumTestResponse {
    let origin = url::Url::parse(&mcp_resource(world)).unwrap();
    let host = origin.port().map_or_else(
        || origin.host_str().unwrap().to_owned(),
        |port| format!("{}:{port}", origin.host_str().unwrap()),
    );
    let mut request = AxumTestRequest::post("/mcp")
        .header("host", &host)
        .header("x-forwarded-proto", origin.scheme())
        .header("authorization", authorization)
        .json(body);
    if let Some(proof) = proof {
        request = request.header("dpop", proof);
    }
    request.send(app(&world.resources)).await
}

fn list() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})
}

fn call(arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": TOOL, "arguments": arguments},
    })
}

/// The tool names a `tools/list` answer offers.
fn listed(response: &AxumTestResponse) -> Vec<String> {
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let body: Value = serde_json::from_str(&response.body_text()).unwrap();
    body["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("a list: {body}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The structured answer of a `tools/call` served 200, and whether it is an
/// error: its `structuredContent`, else the JSON block of its content, as a
/// refusal at the dispatch chokepoint carries it.
fn answered(response: &AxumTestResponse) -> (Value, bool) {
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let body: Value = serde_json::from_str(&response.body_text()).unwrap();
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

/// The client's read package on the training-coach preset, and its Bearer
/// token.
async fn read_package(world: &World, client: &Client) -> (String, String) {
    let approved = approve_with(world, client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let (token, _) = tokens(&exchange(world, client, &code_of(&approved)).await);
    let parent = live_grants(world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id && grant.scope != AGENT_WRITE_SCOPE)
        .expect("the read grant is live")
        .id;
    (parent, token)
}

/// Binding B2 approved under `cookie`: the approval's redirect.
async fn approve_write_child(world: &World, client: &Client, cookie: &str) -> AxumTestResponse {
    let extra = package_request(world, &[]);
    let page = screen(world, client, &extra).await;
    approve(world, client, cookie, &page, &extra).await
}

/// A write child of `parent`, stored straight through the repository with
/// `expires_at`.
async fn store_write_child(
    world: &World,
    client: &Client,
    parent: &str,
    expires_at: Option<Timestamp>,
) -> String {
    store_write_child_with(world, (client, parent), write_detail("none"), expires_at).await
}

/// [`store_write_child`] with `detail` for its terms.
async fn store_write_child_with(
    world: &World,
    (client, parent): (&Client, &str),
    detail: Value,
    expires_at: Option<Timestamp>,
) -> String {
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
            authorization_details: Some(json!([detail]).to_string()),
            expires_at,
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

/// How many proposals the athlete has pending.
async fn pending(world: &World) -> usize {
    world
        .resources
        .common
        .repos
        .agent_written_records
        .list_agent_records(
            &world.tenant_id,
            world.user.id,
            AgentReviewState::Pending,
            50,
        )
        .await
        .unwrap()
        .len()
}

/// The tool called through the executor over `transport`, as the
/// credential `credential` scoped: the result's `error_code`.
async fn dispatched(
    world: &World,
    transport: Transport,
    credential: Option<CallerCredential>,
) -> Option<String> {
    let response = CALLER_CREDENTIAL
        .scope(credential, async {
            UniversalToolExecutor::new(world.resources.clone())
                .with_scopes(OAuthScope::delegable_grant())
                .with_transport(transport)
                .with_caller_writing_reply()
                .execute_tool(UniversalRequest {
                    tool_name: TOOL.to_owned(),
                    parameters: proposal(&[recovery(20)]),
                    user_id: world.user.id.to_string(),
                    protocol: "mcp".to_owned(),
                    tenant_id: Some(world.tenant_id.clone()),
                })
                .await
        })
        .await
        .expect("answered in band");
    response
        .result
        .and_then(|result| result["error_code"].as_str().map(str::to_owned))
}

/// An outside client's package credential naming `package`.
fn package_credential(client: &Client, package: &str) -> CallerCredential {
    CallerCredential {
        kind: CredentialKind::OAuthGrant,
        client_id: Some(client.id.clone()),
        binding: None,
        package_grant_id: Some(package.to_owned()),
    }
}

// ============================================================================
// Who is offered the tool
// ============================================================================

/// A read-only detailed package is listed the tool; no chat surface, API
/// key or first-party caller is, and each is refused at dispatch.
#[tokio::test]
async fn the_write_tool_is_listed_to_a_live_package_and_withheld_everywhere_else() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let listing = mcp(&world, &format!("Bearer {token}"), None, &list()).await;
    let offered = listed(&listing);
    assert!(
        offered.iter().any(|name| name == TOOL),
        "bug: a read package is not listed the write tool: {offered:?}"
    );
    let body: Value = serde_json::from_str(&listing.body_text()).unwrap();
    let write_tool = body["result"]["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == TOOL))
        .unwrap_or_else(|| panic!("bug: the write tool is not in the listing: {body}"));
    assert_eq!(
        write_tool["securitySchemes"],
        json!([{"type": "oauth2", "scopes": []}]),
        "bug: the write child authorises the write tool, so it declares no scope: {write_tool}"
    );
    assert!(
        !world
            .resources
            .mcp
            .tool_registry
            .chat_callable_schemas()
            .iter()
            .any(|schema| schema.name == TOOL),
        "bug: a chat surface is offered the write tool"
    );
    assert_eq!(
        dispatched(&world, Transport::WebApp, None).await.as_deref(),
        Some("agent_write_package_required"),
        "bug: the app reached the write tool"
    );
    let api_key = CallerCredential {
        kind: CredentialKind::ApiKey,
        client_id: None,
        binding: None,
        package_grant_id: None,
    };
    assert_eq!(
        dispatched(&world, Transport::ApiKey, Some(api_key))
            .await
            .as_deref(),
        Some("agent_write_package_required"),
        "bug: an API key reached the write tool"
    );
    // The package itself, through the executor as A2A scopes it: past the
    // listing, stopped only by the missing write child.
    assert_eq!(
        dispatched(
            &world,
            Transport::A2a,
            Some(package_credential(&client, &parent))
        )
        .await
        .as_deref(),
        Some("step_up_required"),
        "bug: a package with no write child was not told to step up"
    );
}

// ============================================================================
// No write child: the step-up challenge, and the loop that cures it
// ============================================================================

/// With no write child `/mcp` answers 403 `insufficient_scope` naming the
/// token's grant and `health:write:<stream>`. An approval with no passkey
/// confirmation stores nothing and the call is challenged again; one the
/// passkey confirms stores the child,
/// and the same call with the re-issued token lands pending. No Host
/// Profile is declared anywhere.
#[tokio::test]
async fn no_write_child_is_challenged_and_the_athletes_step_up_cures_it() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let bearer = format!("Bearer {token}");
    let arguments = proposal(&[recovery(20)]);

    let challenged = mcp(&world, &bearer, None, &call(&arguments)).await;
    assert_eq!(
        challenged.status(),
        403,
        "bug: no write child was not challenged: {}",
        challenged.body_text()
    );
    let challenge = challenged
        .header("www-authenticate")
        .unwrap_or_default()
        .to_owned();
    assert!(challenge.contains("insufficient_scope"), "bug: {challenge}");
    let scope = challenged_scope(&challenge);
    assert!(
        scope
            .split_whitespace()
            .any(|name| name == "health:write:recovery.daily.summary"),
        "bug: the challenge names no write step-up: {scope}"
    );
    assert!(
        scope.split_whitespace().any(|name| name == "fitness:read"),
        "bug: the challenge dropped the token's own grant: {scope}"
    );

    // The host re-authorizes with the challenged scope.
    let extra = vec![
        ("scope".to_owned(), scope.clone()),
        ("resource".to_owned(), mcp_resource(&world)),
    ];
    let page = screen(&world, &client, &extra).await;
    let unconfirmed =
        approve_proved(&world, &client, &hosted_sign_in(&world), &page, &extra, &[]).await;
    assert_eq!(
        param(&unconfirmed, "error"),
        "access_denied",
        "bug: an approval with no passkey approved a write: {:?}",
        unconfirmed.header("location")
    );
    let still = mcp(&world, &bearer, None, &call(&arguments)).await;
    assert_eq!(
        still.status(),
        403,
        "bug: a refused approval let the write through"
    );

    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    assert!(
        param(&approved, "error").is_empty(),
        "bug: the write step-up was refused: {:?}",
        approved.header("location")
    );
    let (reissued, _) = tokens(&exchange(&world, &client, &code_of(&approved)).await);
    let (content, is_error) = answered(
        &mcp(
            &world,
            &format!("Bearer {reissued}"),
            None,
            &call(&arguments),
        )
        .await,
    );
    assert!(
        !is_error,
        "bug: the stepped-up write was refused: {content}"
    );
    let ids = content["pending_ids"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(ids.len(), 1, "one pending id: {content}");
    assert_eq!(
        pending(&world).await,
        1,
        "bug: the record was not stored pending"
    );
    // The old token names the same package, so it writes too.
    let (again, is_error) = answered(&mcp(&world, &bearer, None, &call(&arguments)).await);
    assert!(!is_error, "{again}");
    assert_eq!(
        again["pending_ids"], content["pending_ids"],
        "bug: a resend was stored under a new id"
    );
    assert_eq!(
        pending(&world).await,
        1,
        "bug: a resend stored a second record"
    );
    assert!(
        live_grants(&world)
            .await
            .iter()
            .any(|grant| grant.id == parent),
        "bug: the write step-up ended the read package"
    );
}

/// A host that cannot follow a 403 (A2A) is answered in band with the typed
/// `step_up_required` and the scope to ask for.
#[tokio::test]
async fn a_host_that_cannot_follow_a_403_reads_step_up_required() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, _) = read_package(&world, &client).await;
    let response = CALLER_CREDENTIAL
        .scope(Some(package_credential(&client, &parent)), async {
            UniversalToolExecutor::new(world.resources.clone())
                .with_scopes(OAuthScope::delegable_grant())
                .with_transport(Transport::A2a)
                .with_caller_writing_reply()
                .execute_tool(UniversalRequest {
                    tool_name: TOOL.to_owned(),
                    parameters: proposal(&[recovery(20)]),
                    user_id: world.user.id.to_string(),
                    protocol: "a2a".to_owned(),
                    tenant_id: Some(world.tenant_id.clone()),
                })
                .await
        })
        .await
        .unwrap();
    let result = response.result.unwrap_or_default();
    assert_eq!(result["error_code"], "step_up_required", "{result}");
    assert_eq!(
        result["step_up"]["scope"], "health:write:recovery.daily.summary",
        "{result}"
    );
    assert_eq!(
        pending(&world).await,
        0,
        "bug: a refused call stored a record"
    );
}

// ============================================================================
// The write child's lifecycle
// ============================================================================

/// A write child the athlete revoked answers `grant_revoked`, one that
/// expired `grant_expired`, both in band and storing nothing; a write child
/// approved again writes.
#[tokio::test]
async fn a_revoked_or_expired_write_child_is_typed() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let bearer = format!("Bearer {token}");
    let approved = approve_write_child(&world, &client, &hosted_sign_in(&world)).await;
    code_of(&approved);
    let child = write_child_of(&world, &parent)
        .await
        .expect("a write child");
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(18)]))).await);
    assert!(
        !is_error,
        "bug: the write child did not admit the call: {content}"
    );

    assert!(
        world
            .resources
            .common
            .repos
            .oauth2_server
            .revoke_client_grant(
                &child,
                &world.user.id.to_string(),
                &world.tenant_id,
                GrantActor::User
            )
            .await
            .unwrap(),
        "bug: the write child could not be revoked"
    );
    let revoked = mcp(&world, &bearer, None, &call(&proposal(&[recovery(19)]))).await;
    let (content, is_error) = answered(&revoked);
    assert!(is_error, "bug: a revoked child admitted a write: {content}");
    assert_eq!(content["error_code"], "grant_revoked", "{content}");

    store_write_child(
        &world,
        &client,
        &parent,
        Some(Timestamp::now() - Elapsed::hours(1)),
    )
    .await;
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(19)]))).await);
    assert!(
        is_error,
        "bug: an expired child admitted a write: {content}"
    );
    assert_eq!(content["error_code"], "grant_expired", "{content}");
    assert_eq!(
        pending(&world).await,
        1,
        "bug: a refused call stored a record"
    );

    store_write_child(&world, &client, &parent, None).await;
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(19)]))).await);
    assert!(
        !is_error,
        "bug: a new write child did not admit the call: {content}"
    );
    assert_eq!(
        pending(&world).await,
        2,
        "bug: the admitted call did not store its record"
    );
}

/// Approving the read package again ends its write child, so the next call,
/// under the old token or the new one, is `grant_revoked` (PDPP §7.7) until
/// the athlete steps up again. (A revoked package's token is refused at the
/// door: `oauth2_grant_receipts_test` and the grant standing suites.)
#[tokio::test]
async fn a_reconsented_package_ends_its_write_child() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let bearer = format!("Bearer {token}");
    store_write_child(&world, &client, &parent, None).await;
    let (_, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(17)]))).await);
    assert!(!is_error, "the write child admits the call");

    let (again, new_token) = read_package(&world, &client).await;
    assert!(
        write_child_of(&world, &again).await.is_none(),
        "bug: the write child outlived the package's re-consent"
    );
    for token in [&token, &new_token] {
        let (content, is_error) = answered(
            &mcp(
                &world,
                &format!("Bearer {token}"),
                None,
                &call(&proposal(&[recovery(16)])),
            )
            .await,
        );
        assert!(
            is_error,
            "bug: an ended write child admitted a write: {content}"
        );
        assert_eq!(content["error_code"], "grant_revoked", "{content}");
    }
    assert_eq!(
        pending(&world).await,
        1,
        "bug: a refused call stored a record"
    );
}

// ============================================================================
// DPoP
// ============================================================================

/// A package bound by `DPoP` is listed and served the tool under its proof,
/// and refused as Bearer; the binding-A `agent_write` token, the one bound
/// to the write resource, never reaches it over `/mcp`.
#[tokio::test]
async fn a_dpop_bound_package_writes_under_its_proof_alone() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let thumbprint = A.thumbprint().unwrap();
    let approved = approve_with(
        &world,
        &client,
        &[("dpop_jkt", thumbprint.as_str())],
        Some("training_coach"),
    )
    .await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let issued = redeem(&world, &client, &code_of(&approved), Some(A)).await;
    let (token, _) = tokens(&issued);
    let parent = live_grants(&world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id)
        .expect("the read grant is live")
        .id;
    store_write_child(&world, &client, &parent, None).await;
    let htu = format!("{}/mcp", mcp_origin(&world));

    let proof = A.proof("POST", &htu, Some(&token)).unwrap();
    let offered = listed(&mcp(&world, &format!("DPoP {token}"), Some(&proof), &list()).await);
    assert!(
        offered.iter().any(|name| name == TOOL),
        "bug: a DPoP package is not listed the write tool"
    );
    let proof = A.proof("POST", &htu, Some(&token)).unwrap();
    let (content, is_error) = answered(
        &mcp(
            &world,
            &format!("DPoP {token}"),
            Some(&proof),
            &call(&proposal(&[recovery(16)])),
        )
        .await,
    );
    assert!(!is_error, "bug: the proven package was refused: {content}");

    let bearer = mcp(
        &world,
        &format!("Bearer {token}"),
        None,
        &call(&proposal(&[recovery(15)])),
    )
    .await;
    assert_eq!(
        bearer.status(),
        401,
        "bug: a DPoP-bound token wrote as Bearer: {}",
        bearer.body_text()
    );
    assert_eq!(
        pending(&world).await,
        1,
        "bug: the Bearer call stored a record"
    );
}

// ============================================================================
// "Today" is the athlete's civil date, as binding A reads it
// ============================================================================

/// Whether the tool refuses a recovery row dated the athlete's today, or
/// their tomorrow when `tomorrow`, the athlete living in `zone`.
async fn refused_dated_in(zone: &str, tomorrow: bool) -> bool {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    store_write_child(&world, &client, &parent, None).await;
    world
        .resources
        .common
        .repos
        .users
        .set_timezone(world.user.id, zone)
        .await
        .unwrap();
    let today = Zone::from_name(zone).unwrap().date_at(Timestamp::now());
    let day = if tomorrow {
        today.succ().unwrap()
    } else {
        today
    };
    let row = json!({"local_date": day.to_string(), "soreness": 2, "fatigue": 3});
    let (content, is_error) = answered(
        &mcp(
            &world,
            &format!("Bearer {token}"),
            None,
            &call(&proposal(&[row])),
        )
        .await,
    );
    if is_error {
        assert_eq!(
            content["error_code"], "health_write_schema_violation",
            "{content}"
        );
    }
    is_error
}

#[tokio::test]
async fn the_tool_takes_the_athletes_today_and_refuses_their_tomorrow() {
    // UTC+14 and UTC-11: at any hour, one of them reads a date UTC does not.
    for zone in ["Pacific/Kiritimati", "Pacific/Pago_Pago"] {
        assert!(
            !refused_dated_in(zone, false).await,
            "bug: a record dated today in {zone} was refused as future"
        );
        assert!(
            refused_dated_in(zone, true).await,
            "bug: a record dated tomorrow in {zone} was accepted"
        );
    }
}

// ============================================================================
// The athlete's export carries what an app proposed
// ============================================================================

/// A record proposed through the tool is in the athlete's export, pending,
/// under the write child and client that proposed it.
#[tokio::test]
async fn the_athletes_export_carries_a_proposed_record() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let child = store_write_child(&world, &client, &parent, None).await;
    let (content, is_error) = answered(
        &mcp(
            &world,
            &format!("Bearer {token}"),
            None,
            &call(&proposal(&[recovery(14)])),
        )
        .await,
    );
    assert!(!is_error, "{content}");
    let id = content["pending_ids"][0].as_str().unwrap().to_owned();
    let table = USER_EXPORT_TABLES
        .iter()
        .find(|table| table.name == "agent_written_records")
        .expect("the table is exported");
    let page = world
        .resources
        .common
        .repos
        .user_export
        .export_page(table, world.user.id, "")
        .await
        .unwrap();
    let row = page
        .rows
        .iter()
        .find(|row| row["id"] == id.as_str())
        .unwrap_or_else(|| panic!("bug: the proposal is not exported: {:?}", page.rows));
    assert_eq!(row["client_grant_id"], child.as_str(), "{row}");
    assert_eq!(row["client_id"], client.id.as_str(), "{row}");
    assert_eq!(row["stream"], "recovery.daily.summary", "{row}");
}

// ============================================================================
// Dark, metered, and never Dravr's own agent's
// ============================================================================

/// While the catalogue does not word the write consent, no write child can
/// be approved: a package is neither listed the tool nor challenged for one,
/// and a call is refused in band. Every other line worded, one field label
/// missing is enough: the authorization server would refuse that section.
#[tokio::test]
async fn while_the_write_consent_is_dark_no_package_is_offered_or_challenged() {
    let world = passkey_world().await;
    word_agent_write(&world);
    // The catalogue a host reads when one proposable field has no label.
    let unlabelled = health_field_key("value");
    world.resources.mcp.messaging_strings_registry.update(
        &unlabelled,
        "en",
        String::new(),
        "dark".to_owned(),
    );
    let client = register(&world).await;
    let (_, token) = read_package(&world, &client).await;
    let bearer = format!("Bearer {token}");
    let offered = listed(&mcp(&world, &bearer, None, &list()).await);
    assert!(
        !offered.iter().any(|name| name == TOOL),
        "bug: a dark write consent listed the write tool"
    );
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(20)]))).await);
    assert!(is_error, "{content}");
    assert_eq!(
        content["error_code"], "agent_write_package_required",
        "bug: a dark write consent challenged the host: {content}"
    );
}

/// A write child's `requests_per_hour` is metered on the child over a
/// sliding hour: the call after its limit is refused and stores nothing.
#[tokio::test]
async fn a_write_childs_hour_refuses_its_limit_plus_one() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let mut detail = write_detail("none");
    detail["rate"] = json!({"records_per_day": 5, "requests_per_hour": 2});
    store_write_child_with(&world, (&client, &parent), detail, None).await;
    let bearer = format!("Bearer {token}");
    for day in [10, 11] {
        let (content, is_error) =
            answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(day)]))).await);
        assert!(!is_error, "within the hour: {content}");
    }
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(12)]))).await);
    assert!(
        is_error,
        "bug: the third request of a two-an-hour child was admitted"
    );
    assert_eq!(
        content["error_code"], "requests_per_hour_exceeded",
        "{content}"
    );
    assert!(
        content["retry_after_secs"]
            .as_i64()
            .is_some_and(|secs| secs > 0),
        "{content}"
    );
    assert_eq!(
        pending(&world).await,
        2,
        "bug: the refused request stored a record"
    );
}

/// Calls arriving together are counted as they are admitted: of six at once
/// under a two-an-hour child, exactly two store a record.
#[tokio::test]
async fn a_write_childs_hour_holds_under_concurrent_calls() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let mut detail = write_detail("none");
    detail["rate"] = json!({"records_per_day": 10, "requests_per_hour": 2});
    store_write_child_with(&world, (&client, &parent), detail, None).await;
    let bearer = format!("Bearer {token}");
    let bodies: Vec<Value> = (10..16)
        .map(|day| call(&proposal(&[recovery(day)])))
        .collect();
    let responses = join_all(bodies.iter().map(|body| mcp(&world, &bearer, None, body))).await;
    let refused = responses
        .iter()
        .map(answered)
        .filter(|(content, is_error)| {
            *is_error && content["error_code"] == "requests_per_hour_exceeded"
        })
        .count();
    assert_eq!(
        refused, 4,
        "bug: six calls at once under a two-an-hour child were not held to two"
    );
    assert_eq!(
        pending(&world).await,
        2,
        "bug: the hour stored other than its 2 records"
    );
}

/// The child's hour slides, as the agent-write endpoint's does: requests
/// made 61 minutes ago no longer count, requests made 59 minutes ago still
/// do, and the refusal names the minute until the oldest leaves.
#[tokio::test]
async fn a_write_childs_hour_slides_rather_than_resetting_on_the_clock() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let mut detail = write_detail("none");
    detail["rate"] = json!({"records_per_day": 5, "requests_per_hour": 2});
    let child = store_write_child_with(&world, (&client, &parent), detail, None).await;
    let bearer = format!("Bearer {token}");
    let spent = |minutes_ago: i64| JwtUsage {
        id: None,
        user_id: world.user.id,
        timestamp: Timestamp::now() - Elapsed::minutes(minutes_ago),
        endpoint: "mcp:propose_health_records".to_owned(),
        method: "AGENT_WRITE".to_owned(),
        status_code: 200,
        response_time_ms: None,
        request_size_bytes: None,
        response_size_bytes: None,
        ip_address: None,
        user_agent: None,
        client_grant_id: Some(child.clone()),
    };
    let usage = &world.resources.common.repos.usage;
    for _ in 0..2 {
        usage.record_jwt_usage(&spent(61)).await.unwrap();
    }
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(10)]))).await);
    assert!(
        !is_error,
        "bug: requests made over an hour ago still count: {content}"
    );

    usage.record_jwt_usage(&spent(59)).await.unwrap();
    let (content, is_error) =
        answered(&mcp(&world, &bearer, None, &call(&proposal(&[recovery(11)]))).await);
    assert!(
        is_error,
        "bug: a request made 59 minutes ago left the hour: {content}"
    );
    assert_eq!(
        content["error_code"], "requests_per_hour_exceeded",
        "{content}"
    );
    assert!(
        content["retry_after_secs"]
            .as_i64()
            .is_some_and(|secs| (1..=120).contains(&secs)),
        "bug: the retry is not the minute until the oldest request leaves: {content}"
    );
}

/// A chat turn is Dravr's own agent, so it never proposes under the
/// package whose credential reached it (an A2A text turn, say).
#[tokio::test]
async fn a_chat_turn_never_writes_under_a_package() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, _) = read_package(&world, &client).await;
    store_write_child(&world, &client, &parent, None).await;
    let response = CALLER_CREDENTIAL
        .scope(Some(package_credential(&client, &parent)), async {
            UniversalToolExecutor::new(world.resources.clone())
                .with_scopes(OAuthScope::delegable_grant())
                .with_transport(Transport::A2a)
                .with_turn_role(CallerRole::default())
                .execute_tool(UniversalRequest {
                    tool_name: TOOL.to_owned(),
                    parameters: proposal(&[recovery(20)]),
                    user_id: world.user.id.to_string(),
                    protocol: "a2a".to_owned(),
                    tenant_id: Some(world.tenant_id.clone()),
                })
                .await
        })
        .await
        .unwrap();
    assert_eq!(
        response.result.unwrap_or_default()["error_code"],
        "agent_write_package_required",
        "bug: a chat turn reached the write tool"
    );
    assert_eq!(pending(&world).await, 0, "bug: a chat turn stored a record");
}

// ============================================================================
// A write step-up over a live child keeps what the athlete approved
// ============================================================================

const SLEEP: &str = "health.vault.sleep.summary";

/// The fields a write child's stored detail grants for `stream`, and its
/// records a day.
async fn child_terms(world: &World, parent: &str, stream: &str) -> (Vec<String>, u64) {
    let child = world
        .resources
        .common
        .repos
        .oauth2_server
        .find_write_child_grant(&world.user.id.to_string(), &world.tenant_id, parent)
        .await
        .unwrap()
        .expect("a live write child");
    let detail: Value =
        serde_json::from_str(child.authorization_details.as_deref().unwrap()).unwrap();
    let fields = detail[0]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["stream"] == stream)
        .unwrap_or_else(|| panic!("bug: the child names no {stream}: {detail}"))["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field.as_str().unwrap().to_owned())
        .collect();
    (
        fields,
        detail[0]["rate"]["records_per_day"].as_u64().unwrap(),
    )
}

/// Every proposable field of `stream`, as a write step-up asks it.
fn every_field(stream: Stream) -> Vec<String> {
    row_schema(stream)
        .unwrap()
        .fields
        .iter()
        .map(|field| field.name.to_owned())
        .collect()
}

/// Challenge a proposal into sleep under `bearer`, then approve the
/// challenged scope, confirming with the passkey: the consent page.
async fn step_up_for_sleep(world: &World, client: &Client, bearer: &str) -> String {
    let arguments = json!({"target_stream": SLEEP, "records": [{}]});
    let challenged = mcp(world, bearer, None, &call(&arguments)).await;
    assert_eq!(challenged.status(), 403, "{}", challenged.body_text());
    let scope = challenged_scope(challenged.header("www-authenticate").unwrap_or_default());
    let extra = vec![
        ("scope".to_owned(), scope),
        ("resource".to_owned(), mcp_resource(world)),
    ];
    let page = screen(world, client, &extra).await;
    let approved = approve(world, client, &hosted_sign_in(world), &page, &extra).await;
    assert!(
        param(&approved, "error").is_empty(),
        "bug: the write step-up was refused: {:?}",
        approved.header("location")
    );
    page
}

/// A child approved for labs with three fields at 7 records a day, then a
/// challenge for sleep: the consent page shows labs with its three fields,
/// and the new child keeps labs and its rate as approved and adds sleep
/// with every field. The step-up never widens labs.
#[tokio::test]
async fn a_write_step_up_over_a_live_child_keeps_its_fields_and_rate() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let narrow = ["effective_at", "code_system", "code"];
    let labs = json!({
        "type": "https://dravr.ai/pdpp/health-profile/v0/agent-write",
        "critical": true,
        "token_kind": "agent_write",
        "targets": [{"stream": "health.vault.labs.summary", "fields": narrow}],
        "max_tier": "T2",
        "rate": {"records_per_day": 7},
        "lifetime": "P30D",
        "review": "owner_confirm",
        "sender_constraint": "none",
    });
    store_write_child_with(&world, (&client, &parent), labs, None).await;

    let page = step_up_for_sleep(&world, &client, &format!("Bearer {token}")).await;
    let label = |field: &str| format!("{} (test label)", health_field_key(field));
    assert!(
        page.contains(&label("code_system")),
        "bug: the page dropped the live child's labs: {page}"
    );
    assert!(
        !page.contains(&label("unit")),
        "bug: the page widened labs past the fields the athlete approved: {page}"
    );
    assert!(
        page.contains(&label("total_sleep_s")),
        "bug: the page does not ask sleep's fields: {page}"
    );

    let (labs_fields, per_day) = child_terms(&world, &parent, "health.vault.labs.summary").await;
    assert_eq!(labs_fields, narrow, "bug: the new child widened labs");
    assert_eq!(per_day, 7, "bug: the new child dropped the approved rate");
    let (sleep_fields, _) = child_terms(&world, &parent, SLEEP).await;
    assert_eq!(
        sleep_fields,
        every_field(Stream::Sleep),
        "bug: the new stream is not asked at the defaults"
    );
}

/// With no live child the step-up asks the named stream alone, every field
/// at the default rate, as before.
#[tokio::test]
async fn a_write_step_up_with_no_live_child_asks_the_defaults() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;

    step_up_for_sleep(&world, &client, &format!("Bearer {token}")).await;

    let (sleep_fields, per_day) = child_terms(&world, &parent, SLEEP).await;
    assert_eq!(
        sleep_fields,
        every_field(Stream::Sleep),
        "bug: a first step-up does not ask every field"
    );
    assert_eq!(
        per_day, 50,
        "bug: a first step-up's rate is not the default"
    );
}

// ============================================================================
// The in-app ask (carnet#1833)
// ============================================================================

/// `/mcp`'s write challenge records an ask for the one stream the call
/// named, under the token's own package, and its reason links the app; a
/// retry records no second ask.
#[tokio::test]
async fn a_challenged_write_records_one_ask_for_the_stream_it_named() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    let bearer = format!("Bearer {token}");
    let link = in_app_link(&world);
    let arguments = proposal(&[recovery(20)]);

    let challenged = mcp(&world, &bearer, None, &call(&arguments)).await;
    assert_eq!(
        challenged.status(),
        403,
        "premise: no write child is challenged: {}",
        challenged.body_text()
    );
    assert!(
        challenged.body_text().contains(&link),
        "bug: the 403's reason does not link the waiting ask {link}: {}",
        challenged.body_text()
    );
    let recorded = asks(&world).await;
    assert_eq!(recorded.len(), 1, "bug: one refusal, one ask: {recorded:?}");
    let ask = &recorded[0];
    assert_eq!(ask.kind, PendingStepUpKind::AgentWrite, "bug: {ask:?}");
    assert_eq!(
        ask.parent_grant_id, parent,
        "bug: the ask is not under the token's own package: {ask:?}"
    );
    assert_eq!(ask.client_id, client.id, "bug: {ask:?}");
    assert_eq!(
        ask.streams,
        vec![STREAM_NAME.to_owned()],
        "bug: the ask names other streams than the call did: {ask:?}"
    );
    assert_eq!(ask.tool_name, TOOL, "bug: {ask:?}");

    let retried = mcp(&world, &bearer, None, &call(&arguments)).await;
    assert_eq!(
        retried.status(),
        403,
        "premise: the retry is challenged too"
    );
    let again = asks(&world).await;
    assert_eq!(again.len(), 1, "bug: a retry added a second ask: {again:?}");
    assert_eq!(again[0].id, ask.id, "bug: a retry replaced the ask");
    assert_eq!(
        pending(&world).await,
        0,
        "bug: a refused call stored a record"
    );
}

/// An expired write child is cured by a new one: the chokepoint records an
/// ask for the stream the call named and says so in band, beside
/// `grant_expired`.
#[tokio::test]
async fn an_expired_write_child_records_an_ask_and_links_it_in_band() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, token) = read_package(&world, &client).await;
    store_write_child(
        &world,
        &client,
        &parent,
        Some(Timestamp::now() - Elapsed::hours(1)),
    )
    .await;
    let link = in_app_link(&world);

    let (content, is_error) = answered(
        &mcp(
            &world,
            &format!("Bearer {token}"),
            None,
            &call(&proposal(&[recovery(19)])),
        )
        .await,
    );
    assert!(
        is_error,
        "bug: an expired child admitted a write: {content}"
    );
    assert_eq!(content["error_code"], "grant_expired", "premise: {content}");
    let step_up = &content["step_up"];
    assert_eq!(step_up["approval"], "dravr_app", "bug: {content}");
    assert_eq!(step_up["approval_url"], link.as_str(), "bug: {content}");
    assert_eq!(
        step_up["streams"],
        json!([STREAM_NAME]),
        "bug: the cure names other streams than the call did: {content}"
    );
    let recorded = asks(&world).await;
    assert_eq!(recorded.len(), 1, "bug: {recorded:?}");
    assert_eq!(
        recorded[0].kind,
        PendingStepUpKind::AgentWrite,
        "bug: the ask records another kind of child: {recorded:?}"
    );
    assert_eq!(
        recorded[0].parent_grant_id, parent,
        "bug: the ask is not under the token's own grant: {recorded:?}"
    );
    assert_eq!(
        recorded[0].streams,
        vec![STREAM_NAME.to_owned()],
        "bug: the ask names other streams than the call did: {recorded:?}"
    );
}

/// A server with passkeys off cannot finish an in-app approval: the write
/// challenge is today's, and nothing is recorded.
#[tokio::test]
async fn with_passkeys_off_a_challenged_write_records_no_ask() {
    let world = world().await;
    let config = &world.resources.common.config;
    assert!(
        config.oauth2_server.passkeys.is_none(),
        "premise: passkeys are off on this server"
    );
    word_agent_write(&world);
    let client = register(&world).await;
    let (_, token) = read_package(&world, &client).await;
    let challenged = mcp(
        &world,
        &format!("Bearer {token}"),
        None,
        &call(&proposal(&[recovery(20)])),
    )
    .await;
    assert_eq!(
        challenged.status(),
        403,
        "premise: no write child is challenged: {}",
        challenged.body_text()
    );
    assert!(
        !challenged.body_text().contains(&in_app_link(&world)),
        "bug: an approval no passkey can confirm was linked: {}",
        challenged.body_text()
    );
    assert!(
        asks(&world).await.is_empty(),
        "bug: an ask was recorded where no passkey can approve it"
    );
}

/// An admin's support session approves nothing for the athlete, so a write
/// called in one leaves no ask, however it is refused (today the access
/// check refuses it before the write child is read).
#[tokio::test]
async fn a_support_session_leaves_no_write_ask() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let (parent, _) = read_package(&world, &client).await;
    let support = support_grant(&world.resources, world.user.id).await;
    let response = SUPPORT_SESSION
        .scope(
            Some(support),
            CALLER_CREDENTIAL.scope(Some(package_credential(&client, &parent)), async {
                UniversalToolExecutor::new(world.resources.clone())
                    .with_scopes(OAuthScope::delegable_grant())
                    .with_transport(Transport::A2a)
                    .with_caller_writing_reply()
                    .execute_tool(UniversalRequest {
                        tool_name: TOOL.to_owned(),
                        parameters: proposal(&[recovery(20)]),
                        user_id: world.user.id.to_string(),
                        protocol: "a2a".to_owned(),
                        tenant_id: Some(world.tenant_id.clone()),
                    })
                    .await
            }),
        )
        .await
        .unwrap();
    let result = response.result.unwrap_or_default();
    assert!(
        asks(&world).await.is_empty(),
        "bug: a support session left an ask for the athlete: {result}"
    );
    assert_eq!(
        pending(&world).await,
        0,
        "bug: a support session stored a record"
    );
}
