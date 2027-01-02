// ABOUTME: The console actions that yield a super-admin credential each take a passkey confirmation made for that request
// ABOUTME: Pins what is refused and leaves nothing behind, what a proof is bound to, the hold, and the 365-day limit

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Minting or rotating a super-admin token, promoting a user, resetting an
//! admin's password and reinstating an admin are driven through the server's
//! own HTTP composition. Each is refused to a session with no passkey proof
//! and writes nothing; a proof is good for one request, with the very
//! parameters it was made for, from the admin who made it; and a passkey on
//! its 24-hour hold gives none. An ordinary service token takes no proof and
//! may never expire.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::admin_role_rules_test::reset_tokens_issued_for;
use crate::admin_token_routes_test::{is_active, mint, quotable, session};
use crate::common;
use crate::helpers;

use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::admin_step_up::{confirmed, proof_for, server_with_passkeys, step_up_options};
use helpers::axum_test::AxumTestRequest;
use helpers::device_approval::app;
use helpers::passkey::{enrol_passkey, enrol_passkey_held_until};
use pierre_core::models::{User, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use serial_test::serial;
use uuid::Uuid;

const TOKENS: &str = "/api/admin/tokens";

/// `POST {path}` as the session `bearer`: the status and the answer, fit to
/// quote.
async fn post(
    resources: &Arc<ServerContext>,
    bearer: &str,
    path: &str,
    body: &Value,
) -> (u16, Value) {
    let response = AxumTestRequest::post(path)
        .header("authorization", bearer)
        .json(body)
        .send(app(resources))
        .await;
    let (status, text) = quotable(response);
    let answer = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, answer)
}

/// The account behind `email`, as it is stored now.
async fn stored(resources: &Arc<ServerContext>, email: &str) -> User {
    resources
        .common
        .repos
        .users
        .get_by_email_required(email)
        .await
        .unwrap()
}

/// An admin signed in to the console, and its account.
async fn admin(resources: &Arc<ServerContext>, email: &str) -> (User, String) {
    let bearer = session(resources, email, UserRole::Admin).await.unwrap();
    (stored(resources, email).await, bearer)
}

/// How many admin tokens the table holds, revoked ones included.
async fn token_rows(resources: &Arc<ServerContext>) -> usize {
    resources
        .common
        .repos
        .admin
        .list_tokens(true)
        .await
        .unwrap()
        .len()
}

async fn set_status(resources: &Arc<ServerContext>, user: Uuid, status: UserStatus) {
    resources
        .common
        .repos
        .users
        .update_status(user, status, None)
        .await
        .unwrap();
}

/// Assert `answer` is the 403 whose `details.reason` is `reason`.
fn assert_refused(what: &str, (status, answer): &(u16, Value), reason: &str) {
    assert_eq!(*status, 403, "{what}: {answer}");
    assert_eq!(answer["details"]["reason"], reason, "{what}: {answer}");
}

fn super_token(name: &str, days: Option<u64>) -> (Value, Value) {
    let action = json!({
        "action": "create_token", "service_name": name, "expires_in_days": days,
    });
    let body = json!({
        "service_name": name, "is_super_admin": true, "expires_in_days": days,
    });
    (action, body)
}

/// Days from now until `expires_at`, as an answer writes it.
fn days_until(expires_at: &Value) -> i64 {
    let at =
        Timestamp::parse_from_rfc3339(expires_at.as_str().expect("an expiry")).expect("a date");
    (at - Timestamp::now()).num_days()
}

/// The session alone does none of the five, and each refusal leaves the
/// store as it was. Confirmed, the same request goes through.
#[tokio::test]
#[serial]
async fn each_action_takes_a_passkey_confirmation_and_writes_nothing_without_one() {
    let resources = server_with_passkeys().await;
    let (acting, bearer) = admin(&resources, "acting@example.com").await;
    enrol_passkey(&resources, &acting).await;
    let (peer, _) = admin(&resources, "peer@example.com").await;
    let (barred, _) = admin(&resources, "barred@example.com").await;
    set_status(&resources, barred.id, UserStatus::Suspended).await;
    session(&resources, "rising@example.com", UserRole::User)
        .await
        .unwrap();
    let rising = stored(&resources, "rising@example.com").await;
    let live = mint(&resources, "svc-live", vec![], true).await.unwrap();

    let (create, create_body) = super_token("svc-new", Some(30));
    let cases = [
        (TOKENS.to_owned(), create, create_body, 201),
        (
            format!("{TOKENS}/{}/rotate", live.token_id),
            json!({ "action": "rotate_token", "token_id": live.token_id }),
            json!({}),
            200,
        ),
        (
            format!("/api/admin/users/{}/promote", rising.id),
            json!({ "action": "promote_user", "user_id": rising.id }),
            json!({}),
            200,
        ),
        (
            format!("/api/admin/users/{}/reset-password", peer.id),
            json!({ "action": "reset_admin_password", "user_id": peer.id }),
            json!({}),
            200,
        ),
        (
            format!("/api/admin/approve-user/{}", barred.id),
            json!({ "action": "reinstate_admin", "user_id": barred.id }),
            json!({}),
            200,
        ),
    ];

    for (path, _, body, _) in &cases {
        let answer = post(&resources, &bearer, path, body).await;
        assert_refused(path, &answer, "passkey_required");
    }
    assert_eq!(token_rows(&resources).await, 1, "no token was minted");
    assert!(
        is_active(&resources, &live.token_id).await.unwrap(),
        "the token a refused rotation named is still live"
    );
    assert_eq!(
        stored(&resources, &rising.email).await.role,
        UserRole::User,
        "the refused promotion gave no role"
    );
    assert_eq!(
        reset_tokens_issued_for(&resources, peer.id).await,
        0,
        "the refused reset issued nothing"
    );
    assert_eq!(
        stored(&resources, &barred.email).await.user_status,
        UserStatus::Suspended,
        "the refused approval reinstated nobody"
    );

    for (path, action, body, expected) in cases {
        let body = confirmed(&resources, &bearer, &action, body).await;
        let (status, answer) = post(&resources, &bearer, &path, &body).await;
        assert_eq!(status, expected, "{path}, confirmed: {answer}");
    }
    assert!(
        stored(&resources, &rising.email).await.is_active_admin(),
        "the confirmed promotion landed"
    );
    assert!(
        stored(&resources, &barred.email).await.is_active_admin(),
        "the confirmed approval landed"
    );
    assert!(
        !is_active(&resources, &live.token_id).await.unwrap(),
        "the confirmed rotation retired the token"
    );
}

/// A proof confirms the request it was made for: another name, another
/// lifetime, an added permission or another action is refused with it, and it
/// is spent by the attempt.
#[tokio::test]
#[serial]
async fn a_proof_is_bound_to_the_action_and_every_parameter() {
    let resources = server_with_passkeys().await;
    let (acting, bearer) = admin(&resources, "acting@example.com").await;
    let mut passkey = enrol_passkey(&resources, &acting).await;
    session(&resources, "rising@example.com", UserRole::User)
        .await
        .unwrap();
    let rising = stored(&resources, "rising@example.com").await;
    let (action, asked) = super_token("nightly", Some(30));

    for (what, path, changed) in [
        (
            "another name",
            TOKENS.to_owned(),
            json!({ "service_name": "weekly" }),
        ),
        (
            "another lifetime",
            TOKENS.to_owned(),
            json!({ "expires_in_days": 365 }),
        ),
        (
            "a permission",
            TOKENS.to_owned(),
            json!({ "permissions": ["list_keys"] }),
        ),
        (
            "a description",
            TOKENS.to_owned(),
            json!({ "service_description": "x" }),
        ),
        (
            "a promotion",
            format!("/api/admin/users/{}/promote", rising.id),
            json!({}),
        ),
    ] {
        let mut body = asked.clone();
        for (key, value) in changed.as_object().unwrap() {
            body[key] = value.clone();
        }
        body["passkey"] = proof_for(&resources, &bearer, &action, &mut passkey).await;
        let answer = post(&resources, &bearer, &path, &body).await;
        assert_refused(what, &answer, "passkey_not_confirmed");

        // Spent: the request it was made for is refused with it now.
        let mut body_as_asked = asked.clone();
        body_as_asked["passkey"] = body["passkey"].clone();
        let answer = post(&resources, &bearer, TOKENS, &body_as_asked).await;
        assert_refused(what, &answer, "passkey_not_confirmed");
    }
    assert_eq!(token_rows(&resources).await, 0, "nothing was minted");
    assert_eq!(
        stored(&resources, &rising.email).await.role,
        UserRole::User,
        "nobody was promoted"
    );
}

/// One proof mints one token, and another admin's session cannot use it.
#[tokio::test]
#[serial]
async fn a_proof_is_used_once_and_by_the_admin_who_gave_it() {
    let resources = server_with_passkeys().await;
    let (acting, bearer) = admin(&resources, "acting@example.com").await;
    let mut passkey = enrol_passkey(&resources, &acting).await;
    let (peer, peer_bearer) = admin(&resources, "peer@example.com").await;
    enrol_passkey(&resources, &peer).await;
    let (action, mut body) = super_token("nightly", Some(30));
    body["passkey"] = proof_for(&resources, &bearer, &action, &mut passkey).await;

    let answer = post(&resources, &peer_bearer, TOKENS, &body).await;
    assert_refused("another admin", &answer, "passkey_not_confirmed");
    assert_eq!(token_rows(&resources).await, 0, "nothing was minted");

    let (status, answer) = post(&resources, &bearer, TOKENS, &body).await;
    assert_eq!(status, 201, "the admin who confirmed: {answer}");
    let answer = post(&resources, &bearer, TOKENS, &body).await;
    assert_refused("a second use", &answer, "passkey_not_confirmed");
    assert_eq!(token_rows(&resources).await, 1, "one proof, one token");
}

/// An admin with no passkey is told so, and one whose passkey is on hold is
/// told when it ends, by the options and by the action alike.
#[tokio::test]
#[serial]
async fn an_admin_without_a_usable_passkey_is_told_which_it_is() {
    let resources = server_with_passkeys().await;
    let (_, without) = admin(&resources, "without@example.com").await;
    let (holding, held) = admin(&resources, "held@example.com").await;
    let ends = Timestamp::now() + Elapsed::hours(24);
    enrol_passkey_held_until(&resources, &holding, ends).await;
    let (action, body) = super_token("nightly", Some(30));

    for (bearer, reason) in [(&without, "no_passkey"), (&held, "passkey_on_hold")] {
        let options = step_up_options(&resources, bearer, &action).await;
        let asked = (options.status(), options.json());
        assert_refused("the options", &asked, reason);
        let sent = post(&resources, bearer, TOKENS, &body).await;
        assert_refused("the action", &sent, reason);
        for (_, answer) in [asked, sent] {
            assert_eq!(
                answer["details"]["approves_after"].is_string(),
                reason == "passkey_on_hold",
                "only a hold says when it ends: {answer}"
            );
        }
    }
    assert_eq!(token_rows(&resources).await, 0, "nothing was minted");
}

/// The admin is read again when the action is served: suspended after it
/// confirmed, it mints nothing.
#[tokio::test]
#[serial]
async fn an_admin_suspended_after_confirming_mints_nothing() {
    let resources = server_with_passkeys().await;
    let (acting, bearer) = admin(&resources, "acting@example.com").await;
    admin(&resources, "standing@example.com").await;
    let (action, body) = super_token("nightly", Some(30));
    let body = confirmed(&resources, &bearer, &action, body).await;
    set_status(&resources, acting.id, UserStatus::Suspended).await;

    let (status, answer) = post(&resources, &bearer, TOKENS, &body).await;
    assert_eq!(status, 403, "a suspended admin is refused: {answer}");
    assert_eq!(token_rows(&resources).await, 0, "nothing was minted");
}

/// Where passkeys are off nothing can confirm, so the action is refused.
#[tokio::test]
#[serial]
async fn a_server_without_passkeys_mints_no_super_admin_token() {
    let mut config = common::test_server_config();
    config.oauth2_server.passkeys = None;
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let (_, bearer) = admin(&resources, "acting@example.com").await;
    let (_, body) = super_token("nightly", Some(30));

    let (status, answer) = post(&resources, &bearer, TOKENS, &body).await;
    assert_eq!(status, 503, "{answer}");
    assert_eq!(token_rows(&resources).await, 0, "nothing was minted");
}

/// A super-admin token expires within 365 days, minted or rotated. A
/// lifetime past that, or none at all, is refused before the proof is asked
/// for; a request that names no lifetime takes the longest.
#[tokio::test]
#[serial]
async fn a_super_admin_token_expires_within_a_year() {
    let resources = server_with_passkeys().await;
    let (_, bearer) = admin(&resources, "acting@example.com").await;
    let live = mint(&resources, "svc-live", vec![], true).await.unwrap();
    let rotate = format!("{TOKENS}/{}/rotate", live.token_id);

    for days in [0, 366, u64::MAX] {
        let (_, body) = super_token("nightly", Some(days));
        let (status, answer) = post(&resources, &bearer, TOKENS, &body).await;
        assert_eq!(status, 400, "minted for {days} days: {answer}");
        let body = json!({ "expires_in_days": days });
        let (status, answer) = post(&resources, &bearer, &rotate, &body).await;
        assert_eq!(status, 400, "rotated for {days} days: {answer}");
    }
    assert_eq!(token_rows(&resources).await, 1, "nothing was minted");

    for days in [Some(365), None] {
        let (action, body) = super_token("nightly", days);
        let body = confirmed(&resources, &bearer, &action, body).await;
        let (status, answer) = post(&resources, &bearer, TOKENS, &body).await;
        assert_eq!(status, 201, "minted for {days:?} days: {answer}");
        let lasts = days_until(&answer["data"]["expires_at"]);
        assert!(
            (364..=365).contains(&lasts),
            "asked for {days:?}, lasts {lasts} days"
        );
    }
    let action = json!({ "action": "rotate_token", "token_id": live.token_id });
    let body = confirmed(&resources, &bearer, &action, json!({})).await;
    let (status, answer) = post(&resources, &bearer, &rotate, &body).await;
    assert_eq!(status, 200, "{answer}");
    let lasts = days_until(&answer["data"]["expires_at"]);
    assert!((364..=365).contains(&lasts), "rotated, lasts {lasts} days");
}

/// An ordinary service token, and a user's own account, take no proof: the
/// admin here holds no passkey at all. The token may never expire.
#[tokio::test]
#[serial]
async fn what_yields_no_super_admin_credential_takes_no_confirmation() {
    let resources = server_with_passkeys().await;
    let (_, bearer) = admin(&resources, "acting@example.com").await;
    session(&resources, "athlete@example.com", UserRole::User)
        .await
        .unwrap();
    let athlete = stored(&resources, "athlete@example.com").await;

    for body in [
        json!({ "service_name": "website" }),
        json!({ "service_name": "exports", "expires_in_days": 0 }),
    ] {
        let (status, minted) = post(&resources, &bearer, TOKENS, &body).await;
        assert_eq!(status, 201, "a service token: {minted}");
        assert!(
            minted["data"]["expires_at"].is_null(),
            "a service token never expires when asked not to: {minted}"
        );
        let token_id = minted["data"]["token_id"].as_str().expect("a token id");
        let rotate = format!("{TOKENS}/{token_id}/rotate");
        let (status, rotated) = post(&resources, &bearer, &rotate, &json!({})).await;
        assert_eq!(status, 200, "its rotation: {rotated}");
    }

    let reset = format!("/api/admin/users/{}/reset-password", athlete.id);
    let (status, answer) = post(&resources, &bearer, &reset, &json!({})).await;
    assert_eq!(status, 200, "a user's password reset: {answer}");
    set_status(&resources, athlete.id, UserStatus::Suspended).await;
    let approve = format!("/api/admin/approve-user/{}", athlete.id);
    let (status, answer) = post(&resources, &bearer, &approve, &json!({})).await;
    assert_eq!(status, 200, "a user's approval: {answer}");
}
