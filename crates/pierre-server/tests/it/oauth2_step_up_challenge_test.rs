// ABOUTME: The 403 insufficient_scope challenge a step-up would cure, and the host's re-authorization with its scope
// ABOUTME: Over /mcp, authorize and consent: a child its token names the parent of; no challenge for T3 or a non-T2 host

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The step-up challenge (owl phase 5, slice 4b; owl §7.6 row 2)
//!
//! A call under a training-coach parent that a step-up would cure (a T2 lab
//! read by a client declaring a Host Profile T2) is answered 403 with a
//! `WWW-Authenticate` challenge naming the cure's scope. The host
//! re-authorizes with that scope, the athlete approves the step-up screen,
//! and the token the code mints names the parent while its response states
//! the child. A call no step-up cures, a dark screen and a client declaring
//! no T2 host stay in band.
//!
//! Where the athlete can approve it in the Dravr app instead (carnet#1833),
//! the challenge also records an ask under the token's own parent grant and
//! its reason links the app's Account pane; a retry records no second ask.
//! A server with passkeys off and a token naming no grant record nothing.

use crate::helpers::consent_form::hidden_field;
use crate::helpers::impersonation::support_grant;
use crate::oauth2_grant_details_test::{
    approve_with, claimed_grant, code_of, exchange, live_grants, passkey_world, register, tokens,
    world, Client, World,
};
use crate::oauth2_step_up_test::{
    approve_asking, authorize_asking, challenged_scope, children, darken_step_up, declare_t2_host,
    hosted_sign_in, light_step_up, param, records_status,
};

use dravr_tronc::dates::{Timestamp, Zone};
use jsonwebtoken::dangerous::insecure_decode;
use pierre_auth::auth::{Claims, DelegatedGrant, ImpersonationGrant};
use pierre_auth::oauth2_server::grant_ceiling::GrantCeiling;
use pierre_core::models::{PendingStepUpKind, OWNER_VERIFIED_ACR};
use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::repositories::PendingStepUp;
use pierre_services::passkey_enrolment::{account_settings_url, app_url};
use pierre_tool_runtime::context::SUPPORT_SESSION;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::support_session::CALLER_CREDENTIAL;
use serde_json::{json, Value};

/// A world whose athlete holds a training-coach parent for a T2 host, with
/// the step-up screen lit: the client, the parent's id and its token.
async fn under_a_parent() -> (World, Client, String, String) {
    let world = passkey_world().await;
    let (client, parent, token) = parent_in(&world).await;
    (world, client, parent, token)
}

/// On `world`, a client declaring a Host Profile T2 whose training-coach
/// parent the athlete approved, the step-up screen lit: the client, the
/// parent's id and its token.
pub(crate) async fn parent_in(world: &World) -> (Client, String, String) {
    let client = register(world).await;
    light_step_up(world);
    declare_t2_host(world, &client).await;
    let approved = approve_with(world, &client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let code = code_of(&approved);
    let (token, _) = tokens(&exchange(world, &client, &code).await);
    let parent = live_grants(world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id)
        .expect("the parent grant is live")
        .id;
    (client, parent, token)
}

#[tokio::test]
async fn a_call_a_step_up_would_cure_is_answered_403_with_the_cures_scope() {
    let (world, _client, _parent, token) = under_a_parent().await;
    let (status, challenge, body) = records_status(&world, &token, "labs").await;
    assert_eq!(
        status, 403,
        "bug: a curable call was not challenged: {body}"
    );
    assert!(
        challenge.contains("error=\"insufficient_scope\""),
        "bug: {challenge}"
    );
    let scope = challenged_scope(&challenge);
    assert!(
        scope.ends_with("pdpp:preset:one_off_question pdpp:stream:labs.summary"),
        "bug: the challenge's scope: {scope}"
    );
    assert!(
        scope.contains("fitness:read"),
        "bug: the challenge drops the token's own grant: {scope}"
    );

    // A call no step-up cures (T3 streams beside) stays in band.
    let (status, challenge, body) = records_status(&world, &token, "clinical").await;
    assert_eq!(
        status, 200,
        "bug: an incurable call was challenged: {challenge}"
    );
    assert!(
        !body.contains("step_up_required"),
        "bug: a step-up was offered for T3 streams: {body}"
    );

    // Dark, nothing is challenged.
    darken_step_up(&world);
    let (status, _, _) = records_status(&world, &token, "labs").await;
    assert_eq!(status, 200, "bug: a dark step-up was challenged");
}

#[tokio::test]
async fn a_host_reauthorizing_with_the_challenge_gets_a_child_its_token_names_the_parent_of() {
    let (world, client, parent, token) = under_a_parent().await;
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
    let page = screen.body_text();
    assert!(
        page.contains("asks for a one-off look at your health records")
            && page.contains("Lab results (test wording)</label></li>"),
        "bug: the challenge's scope is not the step-up screen: {page}"
    );
    let digest = hidden_field(&page, "review_digest").expect("the screen carries its digest");
    let approved = approve_asking(
        &world,
        &client,
        (&hosted_sign_in(&world), &digest),
        &[("scope", &scope)],
    )
    .await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    assert!(
        param(&approved, "error").is_empty(),
        "bug: the re-authorization was refused: {:?}",
        approved.header("location")
    );
    let child = children(&world).await;
    assert_eq!(child.len(), 1, "bug: no child under the parent");
    assert_eq!(
        child[0].terms.parent_grant_id, parent,
        "bug: another parent"
    );
    let response = exchange(&world, &client, &code_of(&approved)).await;
    let (stepped, _) = tokens(&response);
    assert_eq!(
        claimed_grant(&stepped).as_deref(),
        Some(parent.as_str()),
        "bug: the re-authorized token does not name the parent"
    );
    // The token response states the child beside the parent it names.
    let body: Value = serde_json::from_str(&response.body_text()).unwrap();
    let step_up = &body["step_up"];
    assert_eq!(
        step_up["grant_id"],
        json!(child[0].grant.id),
        "bug: the token response does not state the child: {body}"
    );
    assert_eq!(
        step_up["step_up_result"]["acr"],
        json!(OWNER_VERIFIED_ACR),
        "bug: {step_up}"
    );
    assert!(
        step_up["step_up_result"]["device"].is_null(),
        "bug: a device named: {step_up}"
    );
    assert_eq!(
        step_up["host_profile"],
        json!({"basis": "declared_cimd", "tier": "T2"}),
        "bug: {step_up}"
    );
    assert_eq!(
        step_up["authorization_details"][0]["selection_preset"],
        json!("one_off_question"),
        "bug: {step_up}"
    );
}

#[tokio::test]
async fn a_client_declaring_no_t2_host_is_never_told_to_step_up() {
    let world = world().await;
    let client = register(&world).await;
    light_step_up(&world);
    let approved = approve_with(&world, &client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let (token, _) = tokens(&exchange(&world, &client, &code_of(&approved)).await);
    let (status, challenge, body) = records_status(&world, &token, "labs").await;
    assert_eq!(
        status, 200,
        "bug: a client that cannot step up was challenged: {challenge}"
    );
    assert!(
        !body.contains("step_up_required") && !body.contains("one_off_question"),
        "bug: a client that cannot step up was told to: {body}"
    );
    assert!(
        body.contains("tier_exceeds_grant") || body.contains("stream_not_granted"),
        "bug: the call is not refused on its grant's ceiling, in band: {body}"
    );
}

// ============================================================================
// The in-app ask (carnet#1833)
// ============================================================================

/// The athlete's live in-app step-up asks.
pub(crate) async fn asks(world: &World) -> Vec<PendingStepUp> {
    world
        .resources
        .common
        .repos
        .pending_step_ups
        .list_live_pending_step_ups(
            &world.user.id.to_string(),
            &world.tenant_id,
            Timestamp::now(),
        )
        .await
        .unwrap()
}

/// Where a refusal with an ask waiting sends the athlete: the web app's
/// Account pane, as this server's configuration names it.
pub(crate) fn in_app_link(world: &World) -> String {
    account_settings_url(&app_url(&world.resources.common.config))
}

#[tokio::test]
async fn a_challenged_read_records_one_ask_and_the_403_links_it() {
    let (world, client, parent, token) = under_a_parent().await;
    let link = in_app_link(&world);
    let (status, challenge, body) = records_status(&world, &token, "labs").await;
    assert_eq!(status, 403, "premise: a curable call is challenged: {body}");
    assert!(
        challenge.contains("error=\"insufficient_scope\""),
        "premise: {challenge}"
    );
    assert!(
        body.contains(&link),
        "bug: the 403's reason does not link the waiting ask {link}: {body}"
    );
    let recorded = asks(&world).await;
    assert_eq!(recorded.len(), 1, "bug: one refusal, one ask: {recorded:?}");
    let ask = &recorded[0];
    assert_eq!(ask.kind, PendingStepUpKind::OneOffRead, "bug: {ask:?}");
    assert_eq!(
        ask.parent_grant_id, parent,
        "bug: the ask is not under the token's own grant: {ask:?}"
    );
    assert_eq!(ask.client_id, client.id, "bug: {ask:?}");
    assert_eq!(
        ask.streams,
        vec!["labs.summary".to_owned()],
        "bug: the ask names other streams than the cure: {ask:?}"
    );
    assert_eq!(ask.tool_name, "get_health_records", "bug: {ask:?}");

    // The host retries, and is refused the same way: still one ask.
    let (status, _, body) = records_status(&world, &token, "labs").await;
    assert_eq!(status, 403, "premise: the retry is challenged too: {body}");
    let again = asks(&world).await;
    assert_eq!(again.len(), 1, "bug: a retry added a second ask: {again:?}");
    assert_eq!(again[0].id, ask.id, "bug: a retry replaced the ask");
}

#[tokio::test]
async fn with_passkeys_off_a_challenged_read_records_no_ask() {
    let world = world().await;
    let config = &world.resources.common.config;
    assert!(
        config.oauth2_server.passkeys.is_none(),
        "premise: passkeys are off on this server"
    );
    let client = register(&world).await;
    light_step_up(&world);
    declare_t2_host(&world, &client).await;
    let approved = approve_with(&world, &client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let (token, _) = tokens(&exchange(&world, &client, &code_of(&approved)).await);
    let (status, challenge, body) = records_status(&world, &token, "labs").await;
    assert_eq!(status, 403, "premise: a curable call is challenged: {body}");
    assert!(
        challenge.contains("error=\"insufficient_scope\""),
        "premise: {challenge}"
    );
    assert!(
        !body.contains(&in_app_link(&world)),
        "bug: an approval no passkey can confirm was linked: {body}"
    );
    assert!(
        asks(&world).await.is_empty(),
        "bug: an ask was recorded where no passkey can approve it"
    );
}

#[tokio::test]
async fn a_token_naming_no_grant_records_no_ask() {
    let (world, client, _parent, token) = under_a_parent().await;
    let scopes: Vec<String> = insecure_decode::<Claims>(&token)
        .unwrap()
        .claims
        .scope
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let legacy = world
        .resources
        .auth
        .auth_manager
        .generate_oauth_access_token(
            &world.resources.auth.jwks_manager,
            &DelegatedGrant {
                client_id: &client.id,
                scopes: &scopes,
                audience: None,
            },
            &world.user.id,
            Some(world.tenant_id.clone()),
        )
        .unwrap();
    assert_eq!(claimed_grant(&legacy), None, "premise: no grant claim");
    let (status, _, body) = records_status(&world, &legacy, "labs").await;
    assert_eq!(
        status, 403,
        "premise: the detailed grant the client holds still challenges the call: {body}"
    );
    assert!(
        !body.contains(&in_app_link(&world)),
        "bug: an ask under a grant the token does not name was linked: {body}"
    );
    assert!(
        asks(&world).await.is_empty(),
        "bug: an ask was recorded under a grant the token does not name"
    );
}

/// `get_health_records` of the athlete's labs through the dispatch
/// chokepoint, as a host that cannot follow a 403 reaches it: under the
/// parent token's scopes, the parent's ceiling and its package credential,
/// in the admin's support session `support` when one is given. The
/// result's JSON.
async fn labs_in_band(
    world: &World,
    client: &Client,
    (parent, token): (&str, &str),
    support: Option<ImpersonationGrant>,
) -> Value {
    let grant = live_grants(world)
        .await
        .into_iter()
        .find(|grant| grant.id == parent)
        .expect("the parent grant is live");
    let ceiling = GrantCeiling::from_document(
        &grant.tenant_id,
        parent,
        grant
            .authorization_details
            .as_deref()
            .expect("a detailed parent"),
        &Zone::utc(),
    )
    .unwrap();
    let scopes = OAuthScope::parse_granted(&insecure_decode::<Claims>(token).unwrap().claims.scope);
    let credential = CallerCredential {
        kind: CredentialKind::OAuthGrant,
        client_id: Some(client.id.clone()),
        binding: None,
        package_grant_id: Some(parent.to_owned()),
    };
    let call = async {
        UniversalToolExecutor::new(world.resources.clone())
            .with_scopes(scopes)
            .with_ceiling(Some(ceiling))
            .with_transport(Transport::McpHttp)
            .with_caller_writing_reply()
            .execute_tool(UniversalRequest {
                tool_name: "get_health_records".to_owned(),
                parameters: json!({"kind": "labs"}),
                user_id: world.user.id.to_string(),
                protocol: "mcp".to_owned(),
                tenant_id: Some(world.tenant_id.clone()),
            })
            .await
    };
    SUPPORT_SESSION
        .scope(support, CALLER_CREDENTIAL.scope(Some(credential), call))
        .await
        .expect("answered in band")
        .result
        .unwrap_or_default()
}

/// The chokepoint answers the same curable read in band: it records the ask
/// and says `dravr_app`, with its link and no sign-in age.
#[tokio::test]
async fn the_chokepoint_records_the_ask_and_says_the_dravr_app() {
    let (world, client, parent, token) = under_a_parent().await;
    let result = labs_in_band(&world, &client, (&parent, &token), None).await;
    assert_eq!(
        result["error_code"], "step_up_required",
        "premise: the read is curable in band: {result}"
    );
    let step_up = &result["step_up"];
    assert_eq!(step_up["approval"], "dravr_app", "bug: {result}");
    assert_eq!(
        step_up["approval_url"],
        in_app_link(&world).as_str(),
        "bug: {result}"
    );
    assert!(
        step_up.get("max_age").is_none(),
        "bug: a sign-in age still gates an in-app approval: {result}"
    );
    assert_eq!(
        step_up["preset"], "one_off_question",
        "bug: the way back is gone: {result}"
    );
    let recorded = asks(&world).await;
    assert_eq!(recorded.len(), 1, "bug: {recorded:?}");
    assert_eq!(
        recorded[0].kind,
        PendingStepUpKind::OneOffRead,
        "bug: the ask records another kind of child: {recorded:?}"
    );
    assert_eq!(
        recorded[0].parent_grant_id, parent,
        "bug: the ask is not under the token's own grant: {recorded:?}"
    );
    assert_eq!(
        recorded[0].streams,
        vec!["labs.summary".to_owned()],
        "bug: the ask names other streams than the call did: {recorded:?}"
    );
}

/// An admin's support session approves nothing for the athlete: the
/// chokepoint's refusal is the re-authorization one and records no ask.
#[tokio::test]
async fn a_support_session_records_no_read_ask() {
    let (world, client, parent, token) = under_a_parent().await;
    let support = support_grant(&world.resources, world.user.id).await;
    let result = labs_in_band(&world, &client, (&parent, &token), Some(support)).await;
    assert_eq!(
        result["error_code"], "step_up_required",
        "premise: the read is curable in band: {result}"
    );
    assert_eq!(
        result["step_up"]["approval"], "reauthorize",
        "bug: a support session was offered the athlete's in-app approval: {result}"
    );
    assert!(
        asks(&world).await.is_empty(),
        "bug: a support session left an ask for the athlete"
    );
}
