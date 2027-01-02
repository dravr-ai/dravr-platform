// ABOUTME: carnet#1849 — passkey enrolment by emailed link, end to end: request, email, hosted page, soft-passkey ceremony, 24 h hold
// ABOUTME: The link is single-use, expires, counts wrong guesses; recovery replaces; cancel, removal proof, other accounts, passkeys off

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::middleware;
use axum::{Json, Router};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::config::PasskeyConfig;
use pierre_auth::passkeys::{CreationChallengeResponse, RequestChallengeResponse};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_config::environment::ServerConfig;
use pierre_core::models::User;
use pierre_database::repositories::UserPasskey;
use pierre_database::repositories::{NewPasskeyEnrolmentLink, PasskeyLinkPurpose};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::csrf_protection_layer;
#[cfg(feature = "client-notifications")]
use pierre_notifications::TenantId as CommereTenantId;
use pierre_routes_auth::AuthRoutes;
use pierre_routes_identity::{PasskeyEnrolContext, PasskeyEnrolRoutes};
use pierre_services::link_token::generate_link_token;
use pierre_services::passkey_enrolment::HOLD;
use regex::Regex;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_authenticator_rs::WebauthnAuthenticator;

use crate::common::{
    create_test_server_resources_with_config, create_test_user_with_email, generate_test_token,
    issue_test_api_key, loopback_email_service, test_server_config,
};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};

/// The issuer every passkey test server runs under: localhost, where
/// browsers run a ceremony over plain http.
const ISSUER: &str = "http://localhost:8081";

/// The web app's origin, where Settings lives and the ceremony runs locally.
const WEB_APP: &str = "http://localhost:3000";

/// One email the stand-in Resend received.
#[derive(Clone, Debug)]
pub(crate) struct SentEmail {
    pub(crate) to: Vec<String>,
    pub(crate) html: String,
}

/// A loopback stand-in for Resend's API: records each email and answers as
/// Resend does.
#[derive(Clone)]
pub(crate) struct Mailbox {
    pub(crate) origin: String,
    sent: Arc<Mutex<Vec<SentEmail>>>,
}

impl Mailbox {
    pub(crate) async fn start() -> Self {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .fallback(receive)
            .with_state(Arc::clone(&sent));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { origin, sent }
    }

    pub(crate) fn sent(&self) -> Vec<SentEmail> {
        self.sent.lock().unwrap().clone()
    }

    /// The token of the last enrolment link emailed.
    fn last_link_token(&self) -> String {
        let pattern = Regex::new(r"/oauth2/passkey/enrol#token=([A-Za-z0-9.]+)").unwrap();
        self.sent()
            .iter()
            .rev()
            .find_map(|email| {
                pattern
                    .captures(&email.html)
                    .map(|found| found[1].to_owned())
            })
            .expect("an enrolment link was emailed")
    }
}

async fn receive(
    State(sent): State<Arc<Mutex<Vec<SentEmail>>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Json<Value> {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if method == Method::POST && uri.path() == "/emails" {
        sent.lock().unwrap().push(SentEmail {
            to: body["to"].as_array().map_or_default(|to| {
                to.iter()
                    .filter_map(|a| a.as_str().map(str::to_owned))
                    .collect()
            }),
            html: body["html"].as_str().unwrap_or_default().to_owned(),
        });
    }
    Json(json!({ "id": format!("email_{}", Uuid::new_v4()) }))
}

/// A server with passkeys on under [`ISSUER`] and its mail going to a stand-in.
struct Fixture {
    resources: Arc<ServerContext>,
    mailbox: Mailbox,
}

fn passkey_config(issuer: &str) -> ServerConfig {
    let mut config = test_server_config();
    issuer.clone_into(&mut config.oauth2_server.issuer_url);
    config.oauth2_server.passkeys = PasskeyConfig::from_values(None, None, issuer)
        .unwrap()
        .map(Box::new);
    config.frontend_url = Some(WEB_APP.to_owned());
    config
}

async fn fixture_with(config: ServerConfig) -> Fixture {
    let mailbox = Mailbox::start().await;
    let mut resources = create_test_server_resources_with_config(config)
        .await
        .unwrap();
    Arc::get_mut(&mut resources)
        .expect("no clone of the context exists yet")
        .common
        .email_service = Some(loopback_email_service(&mailbox.origin));
    Fixture { resources, mailbox }
}

async fn fixture() -> Fixture {
    fixture_with(passkey_config(ISSUER)).await
}

/// A signed-in athlete.
struct Athlete {
    id: Uuid,
    user: User,
    bearer: String,
}

impl Fixture {
    fn router(&self) -> Router {
        AuthRoutes::routes(self.resources.auth_routes_context()).merge(PasskeyEnrolRoutes::routes(
            PasskeyEnrolContext {
                enrolment: self.resources.passkey_enrolment(),
                csrf_manager: self.resources.auth.csrf_manager.clone(),
                strings: self.resources.mcp.messaging_strings_registry.clone(),
            },
        ))
    }

    async fn athlete(&self, email: &str) -> Athlete {
        let (id, user) = create_test_user_with_email(&self.resources.agent.database, email)
            .await
            .unwrap();
        let bearer = format!(
            "Bearer {}",
            generate_test_token(&self.resources, &user).await
        );
        Athlete { id, user, bearer }
    }

    async fn request_link(&self, athlete: &Athlete, purpose: &str) -> AxumTestResponse {
        AxumTestRequest::post("/api/user/passkeys/enrolment")
            .header("authorization", &athlete.bearer)
            .json(&json!({ "purpose": purpose }))
            .send(self.router())
            .await
    }

    /// The page, which carries no token: the link rides its fragment.
    async fn open_page(&self) -> AxumTestResponse {
        AxumTestRequest::get("/oauth2/passkey/enrol")
            .send(self.router())
            .await
    }

    /// What the page's script does with the fragment: check the link.
    async fn check(&self, token: &str) -> AxumTestResponse {
        AxumTestRequest::post("/oauth2/passkey/enrol/check")
            .json(&json!({ "token": token }))
            .send(self.router())
            .await
    }

    /// The synchronizer token the check answers for the link `token`.
    async fn page_csrf(&self, token: &str) -> String {
        let checked = self.check(token).await;
        assert_eq!(
            checked.status_code(),
            StatusCode::OK,
            "{}",
            checked.body_text()
        );
        let body: Value = checked.json();
        body["csrf_token"].as_str().unwrap().to_owned()
    }

    async fn options(&self, token: &str, csrf: &str) -> AxumTestResponse {
        AxumTestRequest::post("/oauth2/passkey/enrol/options")
            .header("x-csrf-token", csrf)
            .json(&json!({ "token": token }))
            .send(self.router())
            .await
    }

    async fn finish(
        &self,
        token: &str,
        csrf: &str,
        ceremony_id: &str,
        response: &Value,
        name: &str,
    ) -> AxumTestResponse {
        AxumTestRequest::post("/oauth2/passkey/enrol")
            .header("x-csrf-token", csrf)
            .json(&json!({
                "token": token,
                "ceremony_id": ceremony_id,
                "response": response,
                "name": name,
            }))
            .send(self.router())
            .await
    }

    /// Open the link `token`, run the ceremony with `authenticator` and finish
    /// it as `name`.
    async fn enrol_with(
        &self,
        token: &str,
        authenticator: &mut SoftPasskey,
        name: &str,
    ) -> AxumTestResponse {
        let csrf = self.page_csrf(token).await;
        let (ceremony_id, response) = self.ceremony(token, &csrf, authenticator).await;
        self.finish(token, &csrf, &ceremony_id, &response, name)
            .await
    }

    /// Start the registration on the link `token` and have `authenticator`
    /// answer it; answers the ceremony id and the browser's response.
    async fn ceremony(
        &self,
        token: &str,
        csrf: &str,
        authenticator: &mut SoftPasskey,
    ) -> (String, Value) {
        let options = self.options(token, csrf).await;
        assert_eq!(
            options.status_code(),
            StatusCode::OK,
            "{}",
            options.body_text()
        );
        let challenge: Value = options.json();
        // What passkey.js decodes from base64url before create().
        let public_key = &challenge["options"]["publicKey"];
        assert!(public_key["challenge"].is_string(), "{challenge}");
        assert!(public_key["user"]["id"].is_string(), "{challenge}");
        let creation: CreationChallengeResponse =
            serde_json::from_value(challenge["options"].clone()).unwrap();
        let response = authenticator
            .do_registration(Url::parse(WEB_APP).unwrap(), creation)
            .expect("the soft passkey answers the registration");
        let response = serde_json::to_value(&response).unwrap();
        // The shape passkey.js posts back, field for field.
        for field in [
            "/id",
            "/rawId",
            "/type",
            "/response/attestationObject",
            "/response/clientDataJSON",
        ] {
            assert!(
                response.pointer(field).is_some_and(Value::is_string),
                "{field} in {response}"
            );
        }
        (
            challenge["ceremony_id"].as_str().unwrap().to_owned(),
            response,
        )
    }

    /// Request an `enrol` link for `athlete` and add a passkey through it.
    async fn enrol(
        &self,
        athlete: &Athlete,
        authenticator: &mut SoftPasskey,
        name: &str,
    ) -> String {
        let requested = self.request_link(athlete, "enrol").await;
        assert_eq!(
            requested.status_code(),
            StatusCode::ACCEPTED,
            "{}",
            requested.body_text()
        );
        let token = self.mailbox.last_link_token();
        let finished = self.enrol_with(&token, authenticator, name).await;
        assert_eq!(
            finished.status_code(),
            StatusCode::OK,
            "{}",
            finished.body_text()
        );
        let body: Value = finished.json();
        body["passkey_id"].as_str().unwrap().to_owned()
    }

    async fn list(&self, athlete: &Athlete) -> Vec<Value> {
        let listed = AxumTestRequest::get("/api/user/passkeys")
            .header("authorization", &athlete.bearer)
            .send(self.router())
            .await;
        assert_eq!(
            listed.status_code(),
            StatusCode::OK,
            "{}",
            listed.body_text()
        );
        let body: Value = listed.json();
        body["passkeys"].as_array().unwrap().clone()
    }

    async fn stored(&self, user: Uuid) -> Vec<UserPasskey> {
        self.resources
            .common
            .repos
            .user_passkeys
            .list_passkeys(user)
            .await
            .unwrap()
    }
}

/// Request → email → page → ceremony: the passkey is stored under the name
/// typed, held 24 h, the athlete is emailed twice, and the link is spent.
#[tokio::test]
async fn an_emailed_link_adds_a_passkey_held_for_24_hours_and_is_spent() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-enrol@example.com").await;

    let requested = f.request_link(&athlete, "enrol").await;
    assert_eq!(
        requested.status_code(),
        StatusCode::ACCEPTED,
        "{}",
        requested.body_text()
    );
    let answer = requested.body_text();
    let sent = f.mailbox.sent();
    assert_eq!(sent.len(), 1, "one email per request");
    assert_eq!(
        sent[0].to,
        vec![athlete.user.email.clone()],
        "bug: the link went to another address"
    );
    let token = f.mailbox.last_link_token();
    assert!(
        !answer.contains(&token),
        "the link is emailed, never answered: {answer}"
    );
    assert!(
        sent[0]
            .html
            .contains(&format!("{ISSUER}/oauth2/passkey/enrol#token=")),
        "the link opens the hosted page on the issuer, its token in the fragment"
    );
    assert!(
        !sent[0].html.contains("?token="),
        "the token never travels in a query string"
    );

    // The page carries no token; checking the link, twice, spends nothing.
    let page = f.open_page().await;
    assert_eq!(
        page.status_code(),
        StatusCode::OK,
        "bug: the enrolment page did not open"
    );
    assert_eq!(
        page.header("cache-control"),
        Some("no-store"),
        "bug: the enrolment page may be cached"
    );
    assert_eq!(
        page.header("referrer-policy"),
        Some("no-referrer"),
        "bug: the enrolment page may leak its URL as a referrer"
    );
    assert!(
        !page.body_text().contains("{{"),
        "every placeholder is filled"
    );
    assert!(
        page.body_text().contains("/oauth2/assets/passkey.js"),
        "bug: the page does not load the ceremony script"
    );
    assert!(
        !page.body_text().contains(&token),
        "bug: the page carries the link token"
    );
    let checked = f.check(&token).await;
    assert_eq!(
        checked.status_code(),
        StatusCode::OK,
        "bug: a live link did not check"
    );
    assert_eq!(
        checked.header("cache-control"),
        Some("no-store"),
        "bug: the link check may be cached"
    );
    let body: Value = checked.json();
    assert_eq!(
        body["purpose"], "enrol",
        "bug: the check does not name the link's purpose"
    );
    assert_eq!(
        f.check(&token).await.status_code(),
        StatusCode::OK,
        "bug: checking the link spent it"
    );

    let mut authenticator = SoftPasskey::new(true);
    let before = Timestamp::now();
    let finished = f
        .enrol_with(&token, &mut authenticator, " My laptop ")
        .await;
    assert_eq!(
        finished.status_code(),
        StatusCode::OK,
        "{}",
        finished.body_text()
    );
    let body: Value = finished.json();
    assert_eq!(
        body["status"], "added",
        "bug: the enrolment did not answer added"
    );

    let stored = f.stored(athlete.id).await;
    assert_eq!(
        stored.len(),
        1,
        "bug: the enrolment stored no passkey, or more than one"
    );
    assert_eq!(
        stored[0].id,
        body["passkey_id"].as_str().unwrap(),
        "bug: the answer names another passkey than the one stored"
    );
    assert_eq!(stored[0].name, "My laptop", "the name is stored trimmed");
    assert_eq!(
        stored[0].approves_after,
        stored[0].created_at + HOLD,
        "bug: the hold is not 24 h from the passkey's creation"
    );
    assert!(
        stored[0].approves_after >= before + HOLD,
        "bug: the hold ends before 24 h from the request"
    );

    let sent = f.mailbox.sent();
    assert_eq!(sent.len(), 2, "the passkey-added email follows");
    assert_eq!(
        sent[1].to,
        vec![athlete.user.email.clone()],
        "bug: the passkey-added email went to another address"
    );
    assert!(
        sent[1]
            .html
            .contains(&format!("{WEB_APP}/#settings/account")),
        "the added email links to Settings, where the hold is cancelled"
    );

    #[cfg(feature = "client-notifications")]
    {
        // The in-app notice, in the athlete's tenant.
        let tenant = f
            .resources
            .common
            .repos
            .tenants
            .list_membership_tenant_ids(athlete.id)
            .await
            .unwrap()[0];
        let notices = f
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("the test server sends notices")
            .list_notifications(
                athlete.id,
                CommereTenantId(tenant.as_uuid()),
                20,
                0,
                None,
                false,
            )
            .await
            .unwrap()
            .0;
        assert!(
            notices
                .iter()
                .any(|notice| notice.notification_type == "passkey_added"),
            "the passkey-added notice is stored: {notices:?}"
        );
    }

    // Single use: the check and the options refuse it now.
    assert_eq!(
        f.check(&token).await.status_code(),
        StatusCode::NOT_FOUND,
        "bug: a spent link still checks"
    );
    let csrf = f
        .resources
        .auth
        .csrf_manager
        .generate_token(athlete.id)
        .unwrap();
    assert_eq!(
        f.options(&token, &csrf).await.status_code(),
        StatusCode::NOT_FOUND,
        "bug: a spent link still starts a ceremony"
    );
}

/// The ceremony script is served from this origin as JavaScript.
#[tokio::test]
async fn the_ceremony_script_is_served_from_the_same_origin() {
    let f = fixture().await;
    let script = AxumTestRequest::get("/oauth2/assets/passkey.js")
        .send(f.router())
        .await;
    assert_eq!(
        script.status_code(),
        StatusCode::OK,
        "bug: the ceremony script is not served"
    );
    assert_eq!(
        script.header("content-type"),
        Some("text/javascript; charset=utf-8"),
        "bug: the ceremony script is not served as JavaScript"
    );
    assert!(
        script.body_text().contains("navigator.credentials.create"),
        "bug: the served script is not the registration ceremony"
    );
}

/// An expired link opens nothing.
#[tokio::test]
async fn an_expired_link_is_refused() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-expired@example.com").await;
    let generated = generate_link_token();
    f.resources
        .common
        .repos
        .passkey_enrolment_links
        .insert_passkey_enrolment_link(&NewPasskeyEnrolmentLink {
            user_id: athlete.id,
            purpose: PasskeyLinkPurpose::Enrol,
            selector: &generated.selector,
            verifier_hash: &generated.verifier_hash,
            expires_at: Timestamp::now() - Elapsed::minutes(1),
        })
        .await
        .unwrap();
    assert_eq!(
        f.check(&generated.token).await.status_code(),
        StatusCode::NOT_FOUND,
        "bug: an expired link still checks"
    );
}

/// A wrong verifier costs an attempt: at the cap the link is spent, and the
/// right verifier opens nothing after.
#[tokio::test]
async fn wrong_guesses_count_attempts_until_the_link_locks() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-guess@example.com").await;
    assert_eq!(
        f.request_link(&athlete, "enrol").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: the link request was refused"
    );
    let token = f.mailbox.last_link_token();
    let (selector, _) = token.split_once('.').unwrap();

    // The right token opens it any number of times before a guess.
    assert_eq!(
        f.check(&token).await.status_code(),
        StatusCode::OK,
        "bug: a live link did not check"
    );

    for _ in 0..5 {
        let guessed = f.check(&format!("{selector}.WrongVerifier123")).await;
        assert_eq!(
            guessed.status_code(),
            StatusCode::NOT_FOUND,
            "bug: a wrong verifier opened the link"
        );
    }
    assert_eq!(
        f.check(&token).await.status_code(),
        StatusCode::NOT_FOUND,
        "five wrong guesses lock the link"
    );
}

/// A recovery link adds the new passkey and removes every other one.
#[tokio::test]
async fn a_recovery_link_replaces_the_other_passkeys() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-recover@example.com").await;
    let mut lost = SoftPasskey::new(true);
    f.enrol(&athlete, &mut lost, "Lost phone").await;
    assert_eq!(
        f.stored(athlete.id).await.len(),
        1,
        "bug: the first enrolment stored no passkey, or more than one"
    );

    assert_eq!(
        f.request_link(&athlete, "recover").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: the recovery link request was refused"
    );
    let token = f.mailbox.last_link_token();
    let mut replacement = SoftPasskey::new(true);
    let finished = f.enrol_with(&token, &mut replacement, "New phone").await;
    assert_eq!(
        finished.status_code(),
        StatusCode::OK,
        "{}",
        finished.body_text()
    );

    let stored = f.stored(athlete.id).await;
    assert_eq!(stored.len(), 1, "recovery leaves the new passkey alone");
    assert_eq!(
        stored[0].name, "New phone",
        "bug: the passkey left is not the recovery's"
    );
}

/// The list names each passkey, never its stored credential; a passkey on
/// hold is cancelled by deleting it.
#[tokio::test]
async fn the_list_never_carries_the_credential_and_a_held_passkey_is_cancelled() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-list@example.com").await;
    let mut authenticator = SoftPasskey::new(true);
    let id = f.enrol(&athlete, &mut authenticator, "Tablet").await;

    let listed = f.list(&athlete).await;
    assert_eq!(
        listed.len(),
        1,
        "bug: the list does not hold the one passkey enrolled"
    );
    let entry = listed[0].as_object().unwrap();
    let mut fields: Vec<&str> = entry.keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        vec!["approves_after", "created_at", "id", "last_used_at", "name"],
        "the list never returns the passkey JSON: {entry:?}"
    );
    assert_eq!(
        entry["id"],
        id.as_str(),
        "bug: the list names another passkey than the one enrolled"
    );

    let cancelled = AxumTestRequest::delete(&format!("/api/user/passkeys/{id}"))
        .header("authorization", &athlete.bearer)
        .send(f.router())
        .await;
    assert_eq!(
        cancelled.status_code(),
        StatusCode::NO_CONTENT,
        "{}",
        cancelled.body_text()
    );
    assert!(
        f.stored(athlete.id).await.is_empty(),
        "the cancel deletes it"
    );
}

/// A passkey past its hold is not removed by a plain delete: the removal
/// takes an assertion by a passkey, bound to that removal.
#[tokio::test]
async fn removing_an_active_passkey_needs_a_passkey_proof() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-remove@example.com").await;
    let passkeys = f.resources.auth.passkeys.clone().expect("passkeys are on");
    let mut authenticator = SoftPasskey::new(true);
    let now = Timestamp::now();
    let challenge = passkeys
        .start_registration(athlete.id, &athlete.user.email, "Athlete", now)
        .await
        .unwrap();
    let response = authenticator
        .do_registration(Url::parse(WEB_APP).unwrap(), challenge.options)
        .unwrap();
    let id = passkeys
        .finish_registration(
            athlete.id,
            &challenge.ceremony_id,
            &serde_json::to_string(&response).unwrap(),
            "Security key",
            now - Elapsed::hours(1),
            now,
        )
        .await
        .unwrap();

    let refused = AxumTestRequest::delete(&format!("/api/user/passkeys/{id}"))
        .header("authorization", &athlete.bearer)
        .send(f.router())
        .await;
    assert_eq!(
        refused.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a plain delete was not refused for an active passkey"
    );
    assert!(
        refused
            .body_text()
            .contains("needs a confirmation with one of your passkeys"),
        "the refusal names the proof it needs: {}",
        refused.body_text()
    );
    assert_eq!(f.stored(athlete.id).await.len(), 1, "nothing was removed");

    let options = AxumTestRequest::post(&format!("/api/user/passkeys/{id}/removal/options"))
        .header("authorization", &athlete.bearer)
        .send(f.router())
        .await;
    assert_eq!(
        options.status_code(),
        StatusCode::OK,
        "{}",
        options.body_text()
    );
    let challenge: Value = options.json();
    let request: RequestChallengeResponse =
        serde_json::from_value(challenge["options"].clone()).unwrap();
    let assertion = authenticator
        .do_authentication(Url::parse(WEB_APP).unwrap(), request)
        .unwrap();
    let removed = AxumTestRequest::post(&format!("/api/user/passkeys/{id}/removal"))
        .header("authorization", &athlete.bearer)
        .json(&json!({
            "ceremony_id": challenge["ceremony_id"],
            "response": serde_json::to_value(&assertion).unwrap(),
        }))
        .send(f.router())
        .await;
    assert_eq!(
        removed.status_code(),
        StatusCode::NO_CONTENT,
        "{}",
        removed.body_text()
    );
    assert!(
        f.stored(athlete.id).await.is_empty(),
        "bug: the proved removal left the passkey"
    );
}

/// A removal proof that does not confirm is a refused action, answered
/// 403: a 401 would read as an unidentified caller and sign the web app out.
/// A proof bound to removing one passkey removes no other.
#[tokio::test]
async fn a_removal_proof_for_another_passkey_is_forbidden_not_unauthorized() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-remove-other@example.com").await;
    let passkeys = f.resources.auth.passkeys.clone().expect("passkeys are on");
    let mut authenticator = SoftPasskey::new(true);
    let now = Timestamp::now();
    let mut active = Vec::new();
    for name in ["Phone", "Security key"] {
        let challenge = passkeys
            .start_registration(athlete.id, &athlete.user.email, "Athlete", now)
            .await
            .unwrap();
        let response = authenticator
            .do_registration(Url::parse(WEB_APP).unwrap(), challenge.options)
            .unwrap();
        active.push(
            passkeys
                .finish_registration(
                    athlete.id,
                    &challenge.ceremony_id,
                    &serde_json::to_string(&response).unwrap(),
                    name,
                    now - Elapsed::hours(1),
                    now,
                )
                .await
                .unwrap(),
        );
    }
    let (phone, key) = (&active[0], &active[1]);

    let options = AxumTestRequest::post(&format!("/api/user/passkeys/{phone}/removal/options"))
        .header("authorization", &athlete.bearer)
        .send(f.router())
        .await;
    assert_eq!(
        options.status_code(),
        StatusCode::OK,
        "{}",
        options.body_text()
    );
    let challenge: Value = options.json();
    let request: RequestChallengeResponse =
        serde_json::from_value(challenge["options"].clone()).unwrap();
    let assertion = authenticator
        .do_authentication(Url::parse(WEB_APP).unwrap(), request)
        .unwrap();
    let refused = AxumTestRequest::post(&format!("/api/user/passkeys/{key}/removal"))
        .header("authorization", &athlete.bearer)
        .json(&json!({
            "ceremony_id": challenge["ceremony_id"],
            "response": serde_json::to_value(&assertion).unwrap(),
        }))
        .send(f.router())
        .await;
    assert_eq!(
        refused.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a proof that does not confirm must not read as signed out: {}",
        refused.body_text()
    );
    assert_eq!(f.stored(athlete.id).await.len(), 2, "nothing was removed");
}

/// Another account's passkey cannot be cancelled, and another account's
/// page token, ceremony or link adds nothing.
#[tokio::test]
async fn another_accounts_link_ceremony_and_passkey_are_refused() {
    let f = fixture().await;
    let alice = f.athlete("passkey-alice@example.com").await;
    let bob = f.athlete("passkey-bob@example.com").await;
    let mut authenticator = SoftPasskey::new(true);
    let alice_passkey = f.enrol(&alice, &mut authenticator, "Alice's phone").await;

    let refused = AxumTestRequest::delete(&format!("/api/user/passkeys/{alice_passkey}"))
        .header("authorization", &bob.bearer)
        .send(f.router())
        .await;
    assert_eq!(
        refused.status_code(),
        StatusCode::NOT_FOUND,
        "bug: Bob reached Alice's passkey"
    );
    assert_eq!(f.stored(alice.id).await.len(), 1, "Alice's passkey stays");

    // Alice's link, Bob's page token.
    assert_eq!(
        f.request_link(&alice, "enrol").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: Alice's link request was refused"
    );
    let alice_token = f.mailbox.last_link_token();
    assert_eq!(
        f.request_link(&bob, "enrol").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: Bob's link request was refused"
    );
    let bob_token = f.mailbox.last_link_token();
    let bob_csrf = f.page_csrf(&bob_token).await;
    let crossed = f.options(&alice_token, &bob_csrf).await;
    assert!(
        crossed.status_code().is_client_error(),
        "a page token for Bob does not open Alice's link: {}",
        crossed.status()
    );

    // Alice's ceremony, finished on Bob's link.
    let alice_csrf = f.page_csrf(&alice_token).await;
    let mut other = SoftPasskey::new(true);
    let (ceremony_id, response) = f.ceremony(&alice_token, &alice_csrf, &mut other).await;
    let stolen = f
        .finish(&bob_token, &bob_csrf, &ceremony_id, &response, "Stolen")
        .await;
    assert!(
        stolen.status_code().is_client_error(),
        "Alice's ceremony does not finish on Bob's link: {}",
        stolen.status()
    );
    assert!(f.stored(bob.id).await.is_empty(), "Bob gained no passkey");
    assert_eq!(
        f.stored(alice.id).await.len(),
        1,
        "Alice gained none either"
    );
}

/// A passkey outlives the credential that asked for it, so an API key gets no
/// link.
#[tokio::test]
async fn a_link_is_asked_for_from_the_accounts_own_session() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-own-session@example.com").await;
    let key = issue_test_api_key(&f.resources.agent.database, athlete.id, "passkey")
        .await
        .unwrap();
    let refused = AxumTestRequest::post("/api/user/passkeys/enrolment")
        .header("authorization", &key)
        .json(&json!({ "purpose": "enrol" }))
        .send(f.router())
        .await;
    assert_eq!(
        refused.status_code(),
        StatusCode::FORBIDDEN,
        "bug: an API key asked for a passkey link"
    );
    assert!(
        f.mailbox.sent().is_empty(),
        "bug: the refused request sent a link"
    );
    assert_eq!(
        f.request_link(&athlete, "enrol").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: the account's own session was refused"
    );
}

/// A request with no session, or without a valid purpose, is refused.
#[tokio::test]
async fn a_request_needs_a_session_and_a_purpose() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-purpose@example.com").await;
    let anonymous = AxumTestRequest::post("/api/user/passkeys/enrolment")
        .json(&json!({ "purpose": "enrol" }))
        .send(f.router())
        .await;
    assert_eq!(
        anonymous.status_code(),
        StatusCode::UNAUTHORIZED,
        "bug: an anonymous caller asked for a link"
    );
    assert_eq!(
        f.request_link(&athlete, "steal").await.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: an unknown purpose was taken"
    );
    assert!(
        f.mailbox.sent().is_empty(),
        "no email for a refused request"
    );
}

/// The hourly budget: past three links an hour, the request is refused.
#[tokio::test]
async fn links_are_limited_per_hour() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-budget@example.com").await;
    for _ in 0..3 {
        assert_eq!(
            f.request_link(&athlete, "enrol").await.status_code(),
            StatusCode::ACCEPTED,
            "bug: a link request within the hourly budget was refused"
        );
    }
    let refused = f.request_link(&athlete, "enrol").await;
    assert_eq!(
        refused.status_code(),
        StatusCode::TOO_MANY_REQUESTS,
        "bug: the fourth link in an hour was not refused"
    );
    assert_eq!(f.mailbox.sent().len(), 3, "the fourth link is never sent");
}

/// Under an http issuer that is not localhost passkeys are off: the request
/// and the page refuse cleanly, and nothing is stored or sent.
#[tokio::test]
async fn passkeys_off_refuses_enrolment_cleanly() {
    let f = fixture_with(passkey_config("http://app.dravr.test")).await;
    assert!(f.resources.auth.passkeys.is_none(), "passkeys are off");
    let athlete = f.athlete("passkey-off@example.com").await;

    let refused = f.request_link(&athlete, "enrol").await;
    assert_eq!(
        refused.status_code(),
        StatusCode::SERVICE_UNAVAILABLE,
        "bug: passkeys off, the request did not answer unavailable"
    );
    assert!(
        f.mailbox.sent().is_empty(),
        "bug: passkeys off, an email was sent"
    );
    let listed = AxumTestRequest::get("/api/user/passkeys")
        .header("authorization", &athlete.bearer)
        .send(f.router())
        .await;
    assert_eq!(
        listed.status_code(),
        StatusCode::SERVICE_UNAVAILABLE,
        "bug: passkeys off, the list did not answer unavailable"
    );

    let page = f.open_page().await;
    assert_eq!(
        page.status_code(),
        StatusCode::SERVICE_UNAVAILABLE,
        "bug: passkeys off, the page did not answer unavailable"
    );
    assert!(!page.body_text().contains("passkey-enrol"), "no form");
    assert_eq!(
        f.check("any.token").await.status_code(),
        StatusCode::SERVICE_UNAVAILABLE,
        "bug: passkeys off, the check did not answer unavailable"
    );
}

/// Behind the server's CSRF layer, as the hosted page runs in production
/// where the web app's session cookie rides the same-origin POSTs: the
/// link check passes under any session, the page's token passes for the
/// account signed in, and a session of another account is refused before the
/// handler.
#[tokio::test]
async fn the_csrf_layer_admits_the_page_token_only_for_the_session_it_matches() {
    let f = fixture().await;
    let alice = f.athlete("passkey-csrf-alice@example.com").await;
    let bob = f.athlete("passkey-csrf-bob@example.com").await;
    assert_eq!(
        f.request_link(&alice, "enrol").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: the link request was refused"
    );
    let token = f.mailbox.last_link_token();
    let csrf = f.page_csrf(&token).await;
    let guarded = || {
        f.router().layer(middleware::from_fn_with_state(
            Arc::clone(&f.resources),
            csrf_protection_layer::<ServerContext>,
        ))
    };
    let cookie = |athlete: &Athlete| {
        format!(
            "{}={}",
            auth_cookie_name(),
            athlete.bearer.trim_start_matches("Bearer ")
        )
    };

    // The check is the page's first POST and holds no token yet: it passes
    // the layer under any session, carrying the link alone.
    let checked = AxumTestRequest::post("/oauth2/passkey/enrol/check")
        .header("cookie", &cookie(&bob))
        .json(&json!({ "token": token }))
        .send(guarded())
        .await;
    assert_eq!(
        checked.status_code(),
        StatusCode::OK,
        "{}",
        checked.body_text()
    );

    let foreign = AxumTestRequest::post("/oauth2/passkey/enrol/options")
        .header("cookie", &cookie(&bob))
        .header("x-csrf-token", &csrf)
        .json(&json!({ "token": token }))
        .send(guarded())
        .await;
    assert_eq!(
        foreign.status_code(),
        StatusCode::UNAUTHORIZED,
        "{}",
        foreign.body_text()
    );

    let own = AxumTestRequest::post("/oauth2/passkey/enrol/options")
        .header("cookie", &cookie(&alice))
        .header("x-csrf-token", &csrf)
        .json(&json!({ "token": token }))
        .send(guarded())
        .await;
    assert_eq!(own.status_code(), StatusCode::OK, "{}", own.body_text());
}

/// A token in a query string is not honoured: the page reads none, and a
/// right token sent there neither opens the link nor spends an attempt.
#[tokio::test]
async fn a_query_token_is_not_honoured() {
    let f = fixture().await;
    let athlete = f.athlete("passkey-query@example.com").await;
    assert_eq!(
        f.request_link(&athlete, "enrol").await.status_code(),
        StatusCode::ACCEPTED,
        "bug: the link request was refused"
    );
    let token = f.mailbox.last_link_token();
    let (selector, _) = token.split_once('.').unwrap();

    for query in [token.clone(), format!("{selector}.WrongVerifier123")] {
        let page = AxumTestRequest::get(&format!("/oauth2/passkey/enrol?token={query}"))
            .send(f.router())
            .await;
        assert_eq!(
            page.status_code(),
            StatusCode::OK,
            "bug: the page refused a query token instead of ignoring it"
        );
        assert!(
            !page.body_text().contains(&query),
            "the page echoes no query token"
        );
        assert_eq!(
            page.body_text(),
            f.open_page().await.body_text(),
            "a query changes nothing in the page"
        );
    }
    // Five wrong guesses would lock it; through the query they were never
    // guesses, so the link still checks.
    for _ in 0..5 {
        AxumTestRequest::get(&format!("/oauth2/passkey/enrol?token={selector}.Wrong"))
            .send(f.router())
            .await;
    }
    assert_eq!(
        f.check(&token).await.status_code(),
        StatusCode::OK,
        "bug: query tokens spent the link's attempts"
    );
}
