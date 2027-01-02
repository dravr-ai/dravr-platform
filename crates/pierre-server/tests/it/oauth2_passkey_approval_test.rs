// ABOUTME: carnet#1849 — a step-up or agent-write approval is confirmed with a passkey on the consent screen, bound to that screen
// ABOUTME: Proof bound to the screen's digest records owner_verified and opens T2; no proof, another screen's, held, none, or off: refused

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Passkey approval (carnet#1849, plan version 3 §1, §5)
//!
//! `acr = owner_verified` is recorded only once a passkey assertion,
//! started for the screen's review digest, verifies at the consent
//! submission. The screen says up front whether the athlete can confirm one;
//! any sign-in reaches it, with no freshness redirect. Every refusal is
//! `access_denied` with an `error_description` starting `passkey_required:`
//! and saying what to do.

use crate::agent_write_grant_test::{
    approve, approve_proved, profile_request, screen, word_agent_write,
};
use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::consent_form::hidden_field;
use crate::helpers::passkey::{enrol_passkey_held_until, passkeys_on, word_passkey_lines};
use crate::oauth2_grant_details_test::{
    app, claimed_grant, code_of, exchange, passkey_world, register, tokens, world, world_with,
    Client, World,
};
use crate::oauth2_step_up_test::{
    allow_health_records, approve_asking, approve_asking_proved, approve_parent, authorize_one_off,
    children, declare_t2_host, file_a_lab, hosted_sign_in, light_step_up, one_off_details, param,
    read_records,
};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::passkeys::RequestChallengeResponse;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::models::{AGENT_WRITE_SCOPE, OWNER_VERIFIED_ACR};
use pierre_test_support::dpop::A;
use serde_json::{json, Value};

/// A world whose athlete gave `client` a training-coach parent, the client
/// declaring a T2 host, the step-up and passkey lines worded: the step-up
/// screen's page under `cookie`.
async fn step_up_screen_under(world: &World, client: &Client, cookie: &str) -> String {
    approve_parent(world, client).await;
    light_step_up(world);
    word_passkey_lines(&world.resources, &["en", &world.user.locale]);
    declare_t2_host(world, client).await;
    let screen = authorize_one_off(world, client, cookie).await;
    assert_eq!(
        screen.status(),
        200,
        "bug: the step-up screen was not shown: {:?}",
        screen.header("location")
    );
    screen.body_text()
}

/// The step-up screen's review digest.
fn digest_of(page: &str) -> String {
    hidden_field(page, "review_digest").expect("the screen carries its digest")
}

/// Approve the step-up screen with review `digest` under `cookie`, the form
/// carrying `proof`.
async fn approve_step_up(
    world: &World,
    client: &Client,
    (cookie, digest): (&str, &str),
    proof: &[(&'static str, String)],
) -> AxumTestResponse {
    let details = one_off_details(world);
    approve_asking_proved(
        world,
        client,
        (cookie, digest),
        &[("authorization_details", details.as_str())],
        proof,
    )
    .await
}

/// The `error_description` of a refused approval, which must be
/// `access_denied`.
fn refusal(response: &AxumTestResponse) -> String {
    assert_eq!(
        param(response, "error"),
        "access_denied",
        "bug: not refused: {:?}",
        response.header("location")
    );
    let description = param(response, "error_description");
    assert!(
        description.starts_with("passkey_required:"),
        "bug: the refusal does not say a passkey is required: {description}"
    );
    description
}

/// `POST /oauth2/passkey/approval/options` for `digest` under `cookie`, with
/// `csrf` as the screen's token: status and body.
async fn options(world: &World, cookie: &str, csrf: Option<&str>, digest: &str) -> (u16, Value) {
    let mut request = AxumTestRequest::post("/oauth2/passkey/approval/options")
        .header("cookie", cookie)
        .json(&json!({ "digest": digest, "client_id": "a-client" }));
    if let Some(csrf) = csrf {
        request = request.header("x-csrf-token", csrf);
    }
    let response = request.send(app(&world.resources)).await;
    let body = serde_json::from_str(&response.body_text()).unwrap_or(Value::Null);
    (response.status(), body)
}

/// The screen's synchronizer token for the world's athlete.
fn csrf(world: &World) -> String {
    world
        .resources
        .auth
        .csrf_manager
        .generate_token(world.user.id)
        .unwrap()
}

// ============================================================================
// A step-up
// ============================================================================

/// The passkey confirmation, bound to the screen, records `owner_verified` at
/// the instant it verified, and the child it records opens the labs (T2).
#[tokio::test]
async fn a_step_up_confirmed_with_a_passkey_records_owner_verified_and_opens_t2() {
    common::init_server_config();
    let world = passkey_world().await;
    let client = register(&world).await;
    let cookie = hosted_sign_in(&world);
    let page = step_up_screen_under(&world, &client, &cookie).await;
    let digest = digest_of(&page);
    assert!(
        page.contains(&format!(r#"data-binding="{digest}""#))
            && page.contains("/oauth2/assets/passkey.js")
            && page.contains("Approving this needs your passkey (test wording)."),
        "bug: the screen does not ask for the passkey bound to its digest: {page}"
    );
    file_a_lab(&world).await;
    allow_health_records(&world).await;

    let before = Timestamp::now().trunc_subsecs(0);
    let proof = world.passkey_proof(&cookie, (&digest, &client.id)).await;
    let approved = approve_step_up(&world, &client, (&cookie, &digest), &proof.fields()).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    assert!(
        param(&approved, "error").is_empty(),
        "bug: a passkey-confirmed step-up was refused: {:?}",
        approved.header("location")
    );
    let child = children(&world).await.pop().expect("bug: no child stored");
    assert_eq!(
        child.terms.acr, OWNER_VERIFIED_ACR,
        "bug: the passkey-confirmed child does not record owner_verified"
    );
    assert!(
        child.terms.auth_time >= before && child.terms.auth_time <= Timestamp::now(),
        "bug: the child's auth_time is not the passkey's instant: {}",
        child.terms.auth_time
    );

    let code = code_of(&approved);
    let (token, _) = tokens(&exchange(&world, &client, &code).await);
    assert!(claimed_grant(&token).is_some(), "a token naming the parent");
    let labs = read_records(&world, &token, "labs", Some("T2")).await;
    assert!(
        labs.to_string().contains("ferritin"),
        "bug: the passkey-confirmed child did not open T2: {labs}"
    );

    // The proof is single-use: posting it again approves nothing.
    let replayed = approve_step_up(&world, &client, (&cookie, &digest), &proof.fields()).await;
    assert!(
        refusal(&replayed).contains("did not verify"),
        "bug: a replayed proof was not refused as unverified"
    );
}

#[tokio::test]
async fn a_step_up_without_a_passkey_proof_is_refused() {
    let world = passkey_world().await;
    let client = register(&world).await;
    let cookie = hosted_sign_in(&world);
    let digest = digest_of(&step_up_screen_under(&world, &client, &cookie).await);
    let refused = approve_step_up(&world, &client, (&cookie, &digest), &[]).await;
    assert!(
        refusal(&refused).contains("passkey confirmation on the consent screen"),
        "bug: the refusal does not ask for the consent screen's passkey confirmation"
    );
    assert!(children(&world).await.is_empty(), "bug: a child was stored");
}

/// A proof made for another screen (another client's step-up) does not
/// confirm this one, even from the same athlete and passkey, and even when
/// both clients ask for the same access and so render the same digest.
#[tokio::test]
async fn a_proof_bound_to_another_grants_digest_is_refused() {
    let world = passkey_world().await;
    let cookie = hosted_sign_in(&world);
    let client = register(&world).await;
    let digest = digest_of(&step_up_screen_under(&world, &client, &cookie).await);
    let other = register(&world).await;
    let other_digest = digest_of(&step_up_screen_under(&world, &other, &cookie).await);
    assert_eq!(
        digest, other_digest,
        "premise: both clients ask for the same access, so their screens share a digest"
    );

    let proof = world
        .passkey_proof(&cookie, (&other_digest, &other.id))
        .await;
    let refused = approve_step_up(&world, &client, (&cookie, &digest), &proof.fields()).await;
    assert!(
        refusal(&refused).contains("did not verify"),
        "bug: a proof bound to another screen was not refused as unverified"
    );
    assert!(children(&world).await.is_empty(), "bug: a child was stored");
}

/// A passkey still on its 24 h hold confirms nothing: the screen says when
/// it can and offers no Allow, the options refuse, and an approval is
/// refused naming the time.
#[tokio::test]
async fn a_held_only_passkey_is_refused_with_its_time() {
    let world = world_with(passkeys_on(common::test_server_config())).await;
    let approves_after = (Timestamp::now() + Elapsed::hours(23)).trunc_subsecs(0);
    enrol_passkey_held_until(&world.resources, &world.user, approves_after).await;
    let client = register(&world).await;
    let cookie = hosted_sign_in(&world);
    let page = step_up_screen_under(&world, &client, &cookie).await;
    assert!(
        page.contains("passkey-held") && page.contains("Your new passkey can approve this from"),
        "bug: the screen does not say the passkey is on hold: {page}"
    );
    assert!(
        !page.contains(r#"value="approve""#),
        "bug: Allow offered while the passkey is held: {page}"
    );
    let digest = digest_of(&page);

    let (status, body) = options(&world, &cookie, Some(&csrf(&world)), &digest).await;
    assert_eq!(status, 403, "bug: a held passkey was challenged: {body}");

    let refused = approve_step_up(&world, &client, (&cookie, &digest), &[]).await;
    let description = refusal(&refused);
    assert!(
        description.contains(&approves_after.to_rfc3339()),
        "bug: the refusal does not name when the hold ends: {description}"
    );
    assert!(children(&world).await.is_empty(), "bug: a child was stored");
}

/// An athlete with no passkey is shown the add-a-passkey path and no Allow,
/// and an approval is refused pointing at Settings.
#[tokio::test]
async fn no_passkey_is_refused_with_the_add_path() {
    let world = world_with(passkeys_on(common::test_server_config())).await;
    let client = register(&world).await;
    let cookie = hosted_sign_in(&world);
    let page = step_up_screen_under(&world, &client, &cookie).await;
    assert!(
        page.contains("passkey-missing")
            && page.contains("Add a passkey in Settings")
            && page.contains("#settings/account"),
        "bug: the screen does not offer the add-a-passkey path: {page}"
    );
    assert!(
        !page.contains(r#"value="approve""#),
        "bug: Allow offered with no passkey: {page}"
    );
    let digest = digest_of(&page);
    let refused = approve_step_up(&world, &client, (&cookie, &digest), &[]).await;
    let description = refusal(&refused);
    assert!(
        description.contains("no passkey") && description.contains("#settings/account"),
        "bug: the refusal does not say where to add one: {description}"
    );
}

/// With passkeys off, a step-up is shown as unavailable and refused, and
/// the options POST says so.
#[tokio::test]
async fn passkeys_off_refuse_a_step_up() {
    let world = world().await;
    let client = register(&world).await;
    let cookie = hosted_sign_in(&world);
    let page = step_up_screen_under(&world, &client, &cookie).await;
    assert!(
        page.contains("passkey-unavailable") && !page.contains(r#"value="approve""#),
        "bug: passkeys off, the step-up screen still offers Allow: {page}"
    );
    let digest = digest_of(&page);
    let (status, _) = options(&world, &cookie, Some(&csrf(&world)), &digest).await;
    assert_eq!(
        status, 503,
        "bug: passkeys off, the options did not answer unavailable"
    );
    let refused = approve_step_up(&world, &client, (&cookie, &digest), &[]).await;
    assert!(
        refusal(&refused).contains("not available on this server"),
        "bug: passkeys off, the refusal does not say passkeys are unavailable"
    );
}

// ============================================================================
// The options POST
// ============================================================================

#[tokio::test]
async fn the_options_need_the_session_and_the_screens_token() {
    let world = passkey_world().await;
    let cookie = hosted_sign_in(&world);
    let digest = "0".repeat(64);
    let (status, _) = options(&world, "", Some(&csrf(&world)), &digest).await;
    assert_eq!(status, 401, "bug: an anonymous caller was challenged");
    let (status, _) = options(&world, &cookie, Some("not-the-token"), &digest).await;
    assert!(
        status == 403 || status == 401,
        "bug: a forged token was challenged: {status}"
    );
    let (status, _) = options(&world, &cookie, Some(&csrf(&world)), "not a digest!").await;
    assert_eq!(status, 400, "bug: a malformed digest was taken");
    let (status, body) = options(&world, &cookie, Some(&csrf(&world)), &digest).await;
    assert_eq!(status, 200, "{body}");
    // What passkey.js decodes before get(): a challenge over the athlete's
    // passkeys, all of them past their hold.
    let request: RequestChallengeResponse =
        serde_json::from_value(body["options"].clone()).unwrap();
    assert!(
        !request.public_key.allow_credentials.is_empty(),
        "bug: the challenge allows none of the athlete's passkeys"
    );
    assert!(
        body["ceremony_id"].is_string(),
        "bug: the options carry no ceremony id"
    );
}

/// A browser signed in to the web app as one account and on the hosted page as
/// another approves for the account the screen was rendered for: that
/// account's token starts the confirmation and the approval is recorded as
/// its own. The web account's token, or none, starts nothing.
#[tokio::test]
async fn an_athlete_approves_beside_another_accounts_web_session() {
    let world = passkey_world().await;
    let (other, web_session) =
        common::create_test_tenant(&world.resources, "beside-the-screen@example.test")
            .await
            .unwrap();
    let client = register(&world).await;
    let cookie = format!(
        "{}={web_session}; {}",
        auth_cookie_name(),
        hosted_sign_in(&world)
    );
    let page = step_up_screen_under(&world, &client, &cookie).await;
    let digest = digest_of(&page);

    let others = world
        .resources
        .auth
        .csrf_manager
        .generate_token(other.id)
        .unwrap();
    for (what, token) in [
        ("the web account's token", Some(others.as_str())),
        ("no token", None),
    ] {
        let (status, body) = options(&world, &cookie, token, &digest).await;
        assert_eq!(status, 403, "bug: {what} started a confirmation: {body}");
    }

    // The screen's own token, as the page carries it.
    let screens = hidden_field(&page, "csrf_token").expect("the screen carries its token");
    let (status, body) = options(&world, &cookie, Some(&screens), &digest).await;
    assert_eq!(
        status, 200,
        "bug: the screen's own token was refused: {body}"
    );

    let proof = world.passkey_proof(&cookie, (&digest, &client.id)).await;
    let approved = approve_step_up(&world, &client, (&cookie, &digest), &proof.fields()).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    assert!(
        param(&approved, "error").is_empty(),
        "bug: the approval was refused: {:?}",
        approved.header("location")
    );
    assert_eq!(
        children(&world).await.len(),
        1,
        "bug: the approval is not recorded once for the screen's account"
    );
}

// ============================================================================
// Any sign-in reaches the screen
// ============================================================================

/// No sign-in is asked to be fresh: the web app's session and the hosted
/// login's sign-in (the one token the password form, Google and Apple all
/// mint) both reach the step-up screen, whose Allow the passkey then
/// confirms.
#[tokio::test]
async fn any_session_reaches_the_step_up_screen_without_a_freshness_redirect() {
    let world = passkey_world().await;
    let client = register(&world).await;
    let signed_in = hosted_sign_in(&world);
    let page = step_up_screen_under(&world, &client, &signed_in).await;
    let digest = digest_of(&page);
    let again = authorize_one_off(&world, &client, &world.cookie).await;
    assert_eq!(
        again.status(),
        200,
        "bug: the web app's session was sent to sign in again: {:?}",
        again.header("location")
    );
    let approved = approve_asking(
        &world,
        &client,
        (&signed_in, &digest),
        &[("authorization_details", one_off_details(&world).as_str())],
    )
    .await;
    assert!(
        param(&approved, "error").is_empty(),
        "bug: a sign-in session's passkey-confirmed step-up was refused: {:?}",
        approved.header("location")
    );
    assert_eq!(
        children(&world).await.len(),
        1,
        "bug: the passkey-confirmed step-up stored no child, or more than one"
    );
}

// ============================================================================
// An agent-write grant
// ============================================================================

/// The live agent-write profile grant's document.
async fn profile_document(world: &World, client: &Client) -> Option<Value> {
    world
        .resources
        .common
        .repos
        .oauth2_server
        .find_active_client_grant(
            &world.user.id.to_string(),
            &world.tenant_id,
            &client.id,
            AGENT_WRITE_SCOPE,
        )
        .await
        .unwrap()
        .and_then(|grant| grant.authorization_details)
        .map(|document| serde_json::from_str(&document).unwrap())
}

/// An agent-write grant is confirmed the same way: its proof is bound to the
/// write section's digest; without one, or with the step-up screen's, it is
/// refused; with it, the grant records `owner_verified`.
#[tokio::test]
async fn an_agent_write_grant_is_confirmed_with_a_passkey_bound_to_its_section() {
    let world = passkey_world().await;
    word_agent_write(&world);
    word_passkey_lines(&world.resources, &["en", &world.user.locale]);
    let client = register(&world).await;
    let cookie = hosted_sign_in(&world);
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    let write_digest = hidden_field(&page, "agent_write_digest").expect("the write section");
    assert!(
        page.contains(&format!(r#"data-binding="{write_digest}""#)),
        "bug: the write screen's passkey is not bound to its section: {page}"
    );

    let unconfirmed = approve_proved(&world, &client, &cookie, &page, &extra, &[]).await;
    refusal(&unconfirmed);

    // A proof made for a step-up screen does not confirm the write.
    let step_up_client = register(&world).await;
    let step_up_digest = digest_of(&step_up_screen_under(&world, &step_up_client, &cookie).await);
    let proof = world
        .passkey_proof(&cookie, (&step_up_digest, &step_up_client.id))
        .await;
    let page = screen(&world, &client, &extra).await;
    let crossed = approve_proved(&world, &client, &cookie, &page, &extra, &proof.fields()).await;
    assert!(
        refusal(&crossed).contains("did not verify"),
        "bug: a step-up screen's proof was not refused as unverified on the write screen"
    );
    assert!(
        profile_document(&world, &client).await.is_none(),
        "bug: a refused approval stored a grant"
    );

    let page = screen(&world, &client, &extra).await;
    let approved = approve(&world, &client, &cookie, &page, &extra).await;
    assert!(
        param(&approved, "error").is_empty(),
        "bug: a passkey-confirmed agent-write grant was refused: {:?}",
        approved.header("location")
    );
    let document = profile_document(&world, &client)
        .await
        .expect("bug: no agent-write grant stored");
    let text = document.to_string();
    assert!(
        text.contains("\"step_up_result\"") && text.contains(OWNER_VERIFIED_ACR),
        "bug: the grant does not record the passkey's owner_verified: {text}"
    );
}

/// Passkeys off, an agent-write grant is refused like a step-up.
#[tokio::test]
async fn passkeys_off_refuse_an_agent_write_grant() {
    let world = world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    assert!(
        page.contains("passkey-unavailable") && !page.contains(r#"value="approve""#),
        "bug: passkeys off, the write screen still offers Allow: {page}"
    );
    let refused = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    assert!(
        refusal(&refused).contains("not available on this server"),
        "bug: passkeys off, the refusal does not say passkeys are unavailable"
    );
    assert!(
        profile_document(&world, &client).await.is_none(),
        "bug: a refused approval stored a grant"
    );
}
