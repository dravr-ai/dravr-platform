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

use crate::helpers::consent_form::hidden_field;
use crate::oauth2_grant_details_test::{
    approve_with, claimed_grant, code_of, exchange, live_grants, passkey_world, register, tokens,
    world, Client, World,
};
use crate::oauth2_step_up_test::{
    approve_asking, authorize_asking, challenged_scope, children, darken_step_up, declare_t2_host,
    hosted_sign_in, light_step_up, param, records_status,
};

use pierre_core::models::OWNER_VERIFIED_ACR;
use serde_json::{json, Value};

/// A world whose athlete holds a training-coach parent for a T2 host, with
/// the step-up screen lit: the client, the parent's id and its token.
async fn under_a_parent() -> (World, Client, String, String) {
    let world = passkey_world().await;
    let client = register(&world).await;
    light_step_up(&world);
    declare_t2_host(&world, &client).await;
    let approved = approve_with(&world, &client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    let code = code_of(&approved);
    let (token, _) = tokens(&exchange(&world, &client, &code).await);
    let parent = live_grants(&world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id)
        .expect("the parent grant is live")
        .id;
    (world, client, parent, token)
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
