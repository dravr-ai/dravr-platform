// ABOUTME: What Apple says after sign-in: its signed server-to-server notifications, and revocations retried after a deletion (carnet#1882)
// ABOUTME: Drives the notification route and the identity deletion sweep against a local Apple that signs and refuses on demand

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Two things happen to a Sign in with Apple authorization after the
//! sign-in itself. Apple tells this server, in a JWT it signs, when the
//! athlete stops using Sign in with Apple with the app or deletes their Apple
//! Account: the link to that Apple account goes, with its refresh token, and
//! the Dravr account stays. And deleting the Dravr account revokes the
//! authorization at Apple; when Apple refuses or cannot be reached, the
//! refresh token is queued, sealed, in the identity deletion outbox, and the
//! sweep retries until Apple confirms.

use crate::helpers;
use crate::key_rotation_test::sql_text;
use crate::oauth2_apple_login_test::{apple_account, delete, Fixture};
use crate::oauth2_google_login_test::{oauth2_routes, resources_with, MCP_RESOURCE};

use std::net::SocketAddr;

use axum::extract::connect_info::MockConnectInfo;
use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::apple_oidc::{APPLE_APP_ID, APPLE_ISSUER, APPLE_REFRESH_TOKEN, APPLE_SERVICES_ID};
use helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use helpers::google_token::{now_secs, TestSigner};
use helpers::notify_capture::capture_logs;
use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::config::OAuth2ServerConfig;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_database::repositories::{IdentityCleanupKind, PendingFirebaseDeletion};
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_services::firebase_identity_outbox::sweep_apple_revocations;
use pierre_services::user_removal::UserRemoval;
use secrecy::ExposeSecret;
use serde_json::{json, Value};

/// Where Apple posts its notifications.
const NOTIFICATIONS: &str = "/oauth2/login/apple/notifications";

/// A notification's claims as Apple's documentation shows them: no `exp`,
/// no top-level `sub`, the event under `events`.
fn notification(events: &Value) -> Value {
    json!({
        "iss": APPLE_ISSUER,
        "aud": APPLE_SERVICES_ID,
        "iat": now_secs(),
        "jti": "apple-notification-jti",
        "events": events,
    })
}

/// The `events` claim of one event about Apple account `sub`.
fn event(event_type: &str, sub: &str) -> Value {
    json!({"type": event_type, "sub": sub, "event_time": now_secs()})
}

/// Post `body` to the notification route of `f`.
async fn post(f: &Fixture, body: &Value) -> AxumTestResponse {
    AxumTestRequest::post(NOTIFICATIONS)
        .json(body)
        .send(f.routes())
        .await
}

/// Post `claims`, signed by Apple's key, as Apple does.
async fn notify(f: &Fixture, claims: &Value) -> AxumTestResponse {
    post(f, &json!({"payload": f.signer.mint(claims)})).await
}

// ── A: Apple's notifications ─────────────────────────────────────────────────

#[tokio::test]
async fn a_revoked_consent_unlinks_the_apple_account_and_the_dravr_account_stays() {
    let f = Fixture::new().await;
    let sub = "001234.notify.0001";
    let user = apple_account(&f, sub, "consent@icloud.com").await;
    assert_eq!(f.linked_subject(user.id).await.as_deref(), Some(sub));
    assert_eq!(f.held_tokens(user.id).await.len(), 1);

    let claims = notification(&event("consent-revoked", sub));
    let response = notify(&f, &claims).await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    assert_eq!(f.linked_subject(user.id).await, None);
    assert_eq!(f.held_tokens(user.id).await, Vec::<(String, String)>::new());
    let kept = f
        .user("consent@icloud.com")
        .await
        .expect("the account stays");
    assert_eq!(kept.id, user.id);

    // Apple delivers again: nothing left to remove, the same answer.
    let again = notify(&f, &claims).await;
    assert_eq!(again.status(), 200, "{}", again.body_text());
    assert!(f.user("consent@icloud.com").await.is_some());
    assert!(
        f.apple.revocations().is_empty(),
        "Apple already ended the authorization; nothing is revoked"
    );
}

#[tokio::test]
async fn a_deleted_apple_account_is_unlinked_however_apple_spells_and_encodes_the_event() {
    let f = Fixture::new().await;
    // Apple's page spells it `account-deleted`, its servers `account-delete`;
    // `events` arrives as an object or as a string holding one.
    let cases = [
        ("001234.notify.0002", "account-delete", true),
        ("001234.notify.0003", "account-deleted", false),
        ("001234.notify.0004", "consent-revoked", true),
    ];
    for (index, (sub, event_type, as_string)) in cases.into_iter().enumerate() {
        let email = format!("deleted{index}@icloud.com");
        let user = apple_account(&f, sub, &email).await;
        let events = event(event_type, sub);
        let events = if as_string {
            Value::String(events.to_string())
        } else {
            events
        };
        let response = notify(&f, &notification(&events)).await;
        assert_eq!(
            response.status(),
            200,
            "{event_type}: {}",
            response.body_text()
        );
        assert_eq!(f.linked_subject(user.id).await, None, "{event_type}");
        assert!(f.held_tokens(user.id).await.is_empty(), "{event_type}");
        assert!(f.user(&email).await.is_some(), "{event_type}");
    }
}

#[tokio::test]
async fn email_changes_and_unknown_events_are_acknowledged_and_the_address_is_masked() {
    let f = Fixture::new().await;
    let sub = "001234.notify.0005";
    let relay = "x7kq2mbn9p@privaterelay.appleid.com";
    let user = apple_account(&f, sub, "forwarding@icloud.com").await;

    let (logs, guard) = capture_logs();
    for event_type in ["email-disabled", "email-enabled"] {
        let events = json!({
            "type": event_type,
            "sub": sub,
            "email": relay,
            "is_private_email": "true",
            "event_time": now_secs(),
        });
        let response = notify(&f, &notification(&events)).await;
        assert_eq!(
            response.status(),
            200,
            "{event_type}: {}",
            response.body_text()
        );
    }
    let unknown = notify(&f, &notification(&event("account-renamed", sub))).await;
    drop(guard);
    assert_eq!(unknown.status(), 200, "{}", unknown.body_text());

    assert_eq!(f.linked_subject(user.id).await.as_deref(), Some(sub));
    assert_eq!(f.held_tokens(user.id).await.len(), 1);
    let lines = logs.events();
    let forwarding = lines
        .iter()
        .filter(|line| {
            line.fields
                .get("event_type")
                .is_some_and(|t| t.starts_with("email-"))
        })
        .count();
    assert_eq!(forwarding, 2, "{lines:?}");
    for line in &lines {
        assert!(
            !line.event.contains(relay) && line.fields.values().all(|v| !v.contains(relay)),
            "the relay address is logged masked: {line:?}"
        );
    }
}

#[tokio::test]
async fn a_notification_apple_did_not_sign_for_this_services_id_is_refused() {
    let f = Fixture::new().await;
    let sub = "001234.notify.0006";
    let user = apple_account(&f, sub, "forged@icloud.com").await;
    let revoked = event("consent-revoked", sub);
    let stranger = TestSigner::generate();

    let mut wrong_audience = notification(&revoked);
    wrong_audience["aud"] = json!("ai.someone.else");
    let mut wrong_issuer = notification(&revoked);
    wrong_issuer["iss"] = json!("https://appleid.apple.test");
    let mut expired = notification(&revoked);
    expired["exp"] = json!(now_secs() - 3600);
    let mut no_audience = notification(&revoked);
    no_audience.as_object_mut().unwrap().remove("aud");
    let no_event = json!({"iss": APPLE_ISSUER, "aud": APPLE_SERVICES_ID, "iat": now_secs()});
    let no_subject = notification(&json!({"type": "consent-revoked"}));
    let mut no_issue_time = notification(&revoked);
    no_issue_time.as_object_mut().unwrap().remove("iat");
    let mut issue_time_as_text = notification(&revoked);
    issue_time_as_text["iat"] = json!(now_secs().to_string());
    let mut to_the_app_id = notification(&revoked);
    to_the_app_id["aud"] = json!(APPLE_APP_ID);
    let string_without_json = notification(&json!("not json"));

    let payloads = [
        ("an unknown key", stranger.mint(&notification(&revoked))),
        (
            "a forged signature under Apple's key id",
            stranger.mint_with_kid(&notification(&revoked), &f.signer.jwk().kid),
        ),
        ("another audience", f.signer.mint(&wrong_audience)),
        ("another issuer", f.signer.mint(&wrong_issuer)),
        ("an expired payload", f.signer.mint(&expired)),
        ("no audience", f.signer.mint(&no_audience)),
        ("no event", f.signer.mint(&no_event)),
        ("an event naming no account", f.signer.mint(&no_subject)),
        ("no issue time", f.signer.mint(&no_issue_time)),
        (
            "an issue time that is not a number",
            f.signer.mint(&issue_time_as_text),
        ),
        (
            "the App ID, when none is configured",
            f.signer.mint(&to_the_app_id),
        ),
        (
            "events that hold no JSON",
            f.signer.mint(&string_without_json),
        ),
        ("not a JWT", "not-a-jwt".to_owned()),
    ];
    for (why, payload) in payloads {
        let response = post(&f, &json!({ "payload": payload })).await;
        assert_eq!(response.status(), 400, "{why}: {}", response.body_text());
    }
    for body in [json!({}), json!({"payload": 7}), json!("payload")] {
        let response = post(&f, &body).await;
        assert_eq!(response.status(), 400, "{body}: {}", response.body_text());
    }
    assert_eq!(
        f.linked_subject(user.id).await.as_deref(),
        Some(sub),
        "no refused notification unlinks anything"
    );
}

/// Apple configures notifications on the primary App ID, and its example
/// names that App ID as the audience: configured, it is taken beside the
/// Services ID; any other audience is still refused.
#[tokio::test]
async fn a_notification_to_the_configured_app_id_is_taken_and_another_audience_is_not() {
    let f = Fixture::with_app_id(APPLE_APP_ID).await;
    let sub = "001234.notify.0009";
    let user = apple_account(&f, sub, "app.audience@icloud.com").await;

    let mut stranger = notification(&event("consent-revoked", sub));
    stranger["aud"] = json!("ai.someone.else.app");
    let refused = notify(&f, &stranger).await;
    assert_eq!(refused.status(), 400, "{}", refused.body_text());
    assert_eq!(f.linked_subject(user.id).await.as_deref(), Some(sub));

    let mut to_the_app = notification(&event("consent-revoked", sub));
    to_the_app["aud"] = json!(APPLE_APP_ID);
    let taken = notify(&f, &to_the_app).await;
    assert_eq!(taken.status(), 200, "{}", taken.body_text());
    assert_eq!(f.linked_subject(user.id).await, None);
    assert_eq!(f.held_tokens(user.id).await, Vec::<(String, String)>::new());

    // The Services ID stays an audience beside it.
    let other_sub = "001234.notify.0010";
    let other = apple_account(&f, other_sub, "services.audience@icloud.com").await;
    let response = notify(&f, &notification(&event("account-delete", other_sub))).await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    assert_eq!(f.linked_subject(other.id).await, None);
}

/// A genuinely signed notification can be captured and posted again later.
/// One issued before the Apple account was (re)linked says nothing about
/// that link: it is acknowledged and the link stays; one issued after it
/// removes it.
#[tokio::test]
async fn an_event_issued_before_the_link_leaves_it_and_one_issued_after_removes_it() {
    let f = Fixture::new().await;
    let sub = "001234.notify.0011";
    let user = apple_account(&f, sub, "relinked@icloud.com").await;

    for event_type in ["consent-revoked", "account-delete"] {
        let mut captured = notification(&event(event_type, sub));
        captured["iat"] = json!(now_secs() - 3600);
        let replayed = notify(&f, &captured).await;
        assert_eq!(
            replayed.status(),
            200,
            "{event_type}: {}",
            replayed.body_text()
        );
        assert_eq!(
            f.linked_subject(user.id).await.as_deref(),
            Some(sub),
            "{event_type}: a link made after the event stays"
        );
        assert_eq!(f.held_tokens(user.id).await.len(), 1, "{event_type}");
    }

    let current = notify(&f, &notification(&event("consent-revoked", sub))).await;
    assert_eq!(current.status(), 200, "{}", current.body_text());
    assert_eq!(f.linked_subject(user.id).await, None);
    assert_eq!(f.held_tokens(user.id).await, Vec::<(String, String)>::new());
    assert!(f.user("relinked@icloud.com").await.is_some());
}

#[tokio::test]
async fn unconfigured_or_off_https_the_notification_route_does_not_answer() {
    let unconfigured = resources_with(OAuth2ServerConfig {
        issuer_url: "https://app.example.test".to_owned(),
        mcp_resource_url: MCP_RESOURCE.to_owned(),
        ..OAuth2ServerConfig::default()
    })
    .await;
    let response = AxumTestRequest::post(NOTIFICATIONS)
        .json(&json!({"payload": "x"}))
        .send(oauth2_routes(&unconfigured))
        .await;
    assert_eq!(response.status(), 404, "{}", response.body_text());

    let plain_http = Fixture::with("http://app.example.test", true).await;
    let signed = plain_http.signer.mint(&notification(&event(
        "consent-revoked",
        "001234.notify.0007",
    )));
    let response = post(&plain_http, &json!({ "payload": signed })).await;
    assert_eq!(response.status(), 404, "{}", response.body_text());
}

/// Apple's server posts with no `X-CSRF-Token`; through the server's own
/// router, even with a web session cookie riding along, the notification
/// still reaches the handler, which Apple's signature authorizes.
#[tokio::test]
async fn the_production_router_takes_apples_notification_without_a_csrf_header() {
    let f = Fixture::new().await;
    let sub = "001234.notify.0008";
    let user = apple_account(&f, sub, "router.notify@icloud.com").await;
    let web_session = f
        .resources
        .auth
        .auth_manager
        .generate_token(&user, &f.resources.auth.jwks_manager)
        .unwrap();
    let app = ProviderToolRouter::build_http_app(&f.resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 41_883))));
    let response = AxumTestRequest::post(NOTIFICATIONS)
        .header("cookie", &format!("{}={web_session}", auth_cookie_name()))
        .json(&json!({"payload": f.signer.mint(&notification(&event("consent-revoked", sub)))}))
        .send(app)
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    assert_eq!(f.linked_subject(user.id).await, None);
}

// ── B: a revocation Apple did not confirm is retried ─────────────────────────

/// Every Apple revocation queued, due or not.
async fn queued(f: &Fixture) -> Vec<PendingFirebaseDeletion> {
    f.resources
        .common
        .repos
        .firebase_identity_deletions
        .due(
            Timestamp::now() + Elapsed::days(365),
            IdentityCleanupKind::AppleRevocation,
            100,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn an_unconfirmed_revocation_is_queued_sealed_and_the_sweep_revokes_it_once_apple_answers() {
    let f = Fixture::new().await;
    let sub = "001234.retry.0001";
    let user = apple_account(&f, sub, "retry@icloud.com").await;
    let client = AppleOidcClient::new(f.apple.config());
    let repos = f.resources.common.repos.clone();
    let outbox = repos.firebase_identity_deletions.as_ref();
    f.apple.refuse_revocations();

    let UserRemoval::Removed(report) = delete(&f, user, Some(&client)).await else {
        panic!("the account is removed");
    };
    assert_eq!(report.apple_sign_in.len(), 1);
    assert!(report.apple_sign_in[0].queued_for_retry);
    assert!(
        report.ledger.not_deleted.iter().any(|line| line.starts_with(
            "apple_sign_in_grant: Apple did not confirm the revocation (invalid_request); the refresh token is kept sealed"
        )),
        "{:?}",
        report.ledger.not_deleted
    );
    assert!(f.user("retry@icloud.com").await.is_none());

    let rows = queued(&f).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        (row.firebase_uid.as_str(), row.firebase_project.as_str()),
        (sub, APPLE_SERVICES_ID)
    );
    assert_eq!(row.kind, IdentityCleanupKind::AppleRevocation);
    assert_eq!(row.attempts, 1, "the attempt before the deletion counts");
    assert_eq!(row.last_error.as_deref(), Some("invalid_request"));
    assert!(
        row.next_attempt_at > Timestamp::now(),
        "held for the backoff"
    );
    let stored = sql_text(
        &f.resources.agent.database,
        "SELECT sealed_token AS v FROM firebase_identity_deletions WHERE firebase_uid = $1",
        sub,
    )
    .await;
    assert!(
        stored.starts_with('v') && !stored.contains(APPLE_REFRESH_TOKEN),
        "sealed"
    );
    assert_eq!(
        outbox
            .apple_revocation_token(sub)
            .await
            .unwrap()
            .unwrap()
            .expose_secret(),
        APPLE_REFRESH_TOKEN
    );

    // Not due yet: the sweep leaves it.
    let asked = f.apple.revocations().len();
    assert_eq!(
        sweep_apple_revocations(outbox, &client, Timestamp::now())
            .await
            .unwrap(),
        0
    );
    assert_eq!(f.apple.revocations().len(), asked);

    // Due, Apple still refusing: one more failure counted, held again.
    let due_at = queued(&f).await[0].next_attempt_at;
    let (logs, guard) = capture_logs();
    assert_eq!(
        sweep_apple_revocations(outbox, &client, due_at)
            .await
            .unwrap(),
        0
    );
    drop(guard);
    let rows = queued(&f).await;
    assert_eq!(rows[0].attempts, 2);
    assert!(rows[0].next_attempt_at > due_at);
    for line in logs.events() {
        assert!(
            !line.event.contains(APPLE_REFRESH_TOKEN)
                && line
                    .fields
                    .values()
                    .all(|v| !v.contains(APPLE_REFRESH_TOKEN)),
            "{line:?}"
        );
    }

    // Apple answers: revoked with the token the account held, and settled.
    f.apple.accept_revocations();
    let due_at = rows[0].next_attempt_at;
    assert_eq!(
        sweep_apple_revocations(outbox, &client, due_at)
            .await
            .unwrap(),
        1
    );
    let revocations = f.apple.revocations();
    let last = revocations.last().unwrap();
    assert_eq!(last["token"], APPLE_REFRESH_TOKEN);
    assert_eq!(last["token_type_hint"], "refresh_token");
    assert_eq!(queued(&f).await, Vec::<PendingFirebaseDeletion>::new());
    assert!(outbox.apple_revocation_token(sub).await.unwrap().is_none());
}

#[tokio::test]
async fn a_queued_revocation_waits_while_its_apple_account_backs_a_live_account_again() {
    let f = Fixture::new().await;
    let sub = "001234.retry.0002";
    let user = apple_account(&f, sub, "back.again@icloud.com").await;
    let client = AppleOidcClient::new(f.apple.config());
    let outbox = f.resources.common.repos.firebase_identity_deletions.clone();
    f.apple.refuse_revocations();
    let UserRemoval::Removed(_) = delete(&f, user, Some(&client)).await else {
        panic!("the account is removed");
    };
    assert_eq!(queued(&f).await.len(), 1);

    // The athlete signs up again with the same Apple account: revoking now
    // would end the new account's authorization too.
    let again = apple_account(&f, sub, "back.again@icloud.com").await;
    assert!(
        queued(&f).await.is_empty(),
        "not due while the Apple account is linked"
    );
    f.apple.accept_revocations();
    let later = Timestamp::now() + Elapsed::days(30);
    let asked = f.apple.revocations().len();
    assert_eq!(
        sweep_apple_revocations(outbox.as_ref(), &client, later)
            .await
            .unwrap(),
        0
    );
    assert_eq!(f.apple.revocations().len(), asked);

    // That account deleted in turn (Apple confirming), the old row is due.
    let UserRemoval::Removed(report) = delete(&f, again, Some(&client)).await else {
        panic!("the account is removed");
    };
    assert!(report.apple_sign_in[0].confirmed());
    assert!(!report.apple_sign_in[0].queued_for_retry);
    assert_eq!(
        sweep_apple_revocations(outbox.as_ref(), &client, later)
            .await
            .unwrap(),
        1
    );
    assert_eq!(queued(&f).await, Vec::<PendingFirebaseDeletion>::new());
}

#[tokio::test]
async fn a_confirmed_or_unconfigured_revocation_queues_nothing() {
    let f = Fixture::new().await;
    let client = AppleOidcClient::new(f.apple.config());
    let confirmed = apple_account(&f, "001234.retry.0003", "confirmed@icloud.com").await;
    let UserRemoval::Removed(report) = delete(&f, confirmed, Some(&client)).await else {
        panic!("the account is removed");
    };
    assert!(report.apple_sign_in[0].confirmed());

    let unconfigured = apple_account(&f, "001234.retry.0004", "unconfigured@icloud.com").await;
    let UserRemoval::Removed(report) = delete(&f, unconfigured, None).await else {
        panic!("the account is removed");
    };
    assert_eq!(report.apple_sign_in[0].outcome, "not_configured");
    assert!(!report.apple_sign_in[0].queued_for_retry);
    assert_eq!(queued(&f).await, Vec::<PendingFirebaseDeletion>::new());
}
