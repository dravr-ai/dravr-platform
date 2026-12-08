// ABOUTME: What's New by email against a local Resend stand-in: contact sync, the publish's broadcasts, the unsubscribe webhook
// ABOUTME: Every Resend call the server makes is recorded and read back; the webhook is signed as Svix signs it (carnet#2017)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use common::{
    create_test_server_resources_with_config, create_test_user_with_email, generate_test_token,
    test_server_config,
};
use dravr_tronc::dates::Timestamp;
use helpers::axum_test::AxumTestRequest;
use pierre_auth::dto::auth::RegisterRequest;
use pierre_config::environment::{ProductUpdatesEmailConfig, ServerConfig};
use pierre_core::admin::models::{AdminPermission, CreateAdminTokenRequest};
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::{
    ProductUpdateEmailFrequency, WhatsNewAudience, WhatsNewContent, WhatsNewEntry,
    WhatsNewLocaleContent, WhatsNewSurface, WhatsNewWeight,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::whats_new::WhatsNewRoutes;
use pierre_routes_admin::auth::service::AdminAuthService;
use pierre_services::admin_ops::AccountCaller;
use pierre_services::product_update_contacts::ProductUpdateContacts;
use pierre_services::user_removal::{remove_user, ExternalIdentities, UserRemoval};
use ring::hmac;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use uuid::Uuid;

/// The signing key the test webhook secret carries, base64 after `whsec_`.
const SIGNING_KEY: &[u8] = b"a test key for resend hooks";

/// One call the server made to the stand-in.
#[derive(Debug, Clone)]
struct Call {
    method: String,
    path: String,
    body: Value,
}

/// A local stand-in for Resend's API: records every call and answers as
/// Resend documents.
#[derive(Clone)]
struct Resend {
    origin: String,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Resend {
    async fn start() -> Self {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .fallback(answer)
            .with_state(Arc::clone(&calls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { origin, calls }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn calls_to(&self, method: &str, prefix: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|call| call.method == method && call.path.starts_with(prefix))
            .collect()
    }

    fn clear(&self) {
        self.calls.lock().unwrap().clear();
    }
}

async fn answer(
    State(calls): State<Arc<Mutex<Vec<Call>>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Json<Value> {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = uri.path().to_owned();
    let mut calls = calls.lock().unwrap();
    calls.push(Call {
        method: method.to_string(),
        path: path.clone(),
        body,
    });
    let n = calls.len();
    Json(match (method, path.as_str()) {
        (Method::DELETE, _) => json!({ "object": "contact", "contact": "c_1", "deleted": true }),
        (Method::POST, "/broadcasts") => json!({ "object": "broadcast", "id": format!("b_{n}") }),
        _ => json!({ "object": "contact", "id": "c_1" }),
    })
}

fn segments() -> BTreeMap<String, String> {
    [
        ("weekly-fr", "seg_wfr"),
        ("weekly-en", "seg_wen"),
        ("launches-fr", "seg_lfr"),
        ("launches-en", "seg_len"),
    ]
    .into_iter()
    .map(|(key, id)| (key.to_owned(), id.to_owned()))
    .collect()
}

/// A server that sends What's New email through `resend`.
fn email_config(resend: &Resend) -> ServerConfig {
    let mut config = test_server_config();
    config.resend_api_key = Some(SecretString::from("re_test_key"));
    config.app_behavior.ci_mode = false;
    config.frontend_url = Some("https://app.dravr.test".to_owned());
    config.product_updates_email = ProductUpdatesEmailConfig {
        from: Some("Dravr <news@dravr.test>".to_owned()),
        reply_to: Some("hello@dravr.test".to_owned()),
        segments: segments(),
        mailing_address: Some("1 Rue Test, Québec".to_owned()),
        resend_api_origin: resend.origin.clone(),
    };
    config.webhooks.resend_secret = Some(SecretString::from(format!(
        "whsec_{}",
        STANDARD.encode(SIGNING_KEY)
    )));
    config
}

/// A signed-in person What's New is on for.
struct Reader {
    id: Uuid,
    email: String,
    auth: String,
}

async fn reader(resources: &Arc<ServerContext>, email: &str) -> Reader {
    let (id, user) = create_test_user_with_email(&resources.agent.database, email)
        .await
        .unwrap();
    resources
        .common
        .repos
        .feature_flags
        .set_user_override(id, FeatureKey::WhatsNew, true, None)
        .await
        .unwrap();
    let auth = format!("Bearer {}", generate_test_token(resources, &user).await);
    Reader {
        id,
        email: email.to_owned(),
        auth,
    }
}

async fn choose(router: &Router, who: &Reader, frequency: &str) {
    AxumTestRequest::put("/api/me/product-updates")
        .header("Authorization", &who.auth)
        .json(&json!({ "email_frequency": frequency, "source": "settings", "surface": "web" }))
        .send(router.clone())
        .await
        .assert_status(StatusCode::OK);
}

/// The sources of `user_id`'s consent receipts, oldest first.
async fn receipt_sources(
    resources: &ServerContext,
    user_id: Uuid,
) -> Vec<(String, String, String)> {
    use sqlx::Row;
    const SQL: &str = "SELECT email_frequency, source, surface FROM product_update_consent_events \
                       WHERE CAST(user_id AS TEXT) = $1 ORDER BY id";
    macro_rules! read {
        ($pool:expr) => {
            sqlx::query(SQL)
                .bind(user_id.to_string())
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row.get("email_frequency"),
                        row.get("source"),
                        row.get("surface"),
                    )
                })
                .collect()
        };
    }
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => read!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => read!(db.pool()),
    }
}

// ============================================================================
// Contact sync
// ============================================================================

/// Choosing an email makes the person a contact in exactly the segment of
/// their choice and language; turning it off deletes the contact, and so
/// does deleting the account.
#[tokio::test]
async fn the_contact_follows_the_choice_and_goes_with_the_account() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let ana = reader(&resources, "ana@contacts.test").await;

    choose(&router, &ana, "weekly").await;
    let created = resend.calls_to("POST", "/contacts");
    assert_eq!(
        created.len(),
        1,
        "bug: the opt-in did not create one contact"
    );
    let contact = &created[0].body;
    assert_eq!(
        (
            &contact["email"],
            &contact["unsubscribed"],
            &contact["segments"],
            &contact["properties"]["locale"],
            &contact["properties"]["role"]
        ),
        (
            &json!(ana.email),
            &json!(false),
            &json!([{ "id": "seg_wfr" }]),
            &json!("fr"),
            &json!("athlete")
        ),
        "bug: the contact is not a subscribed French athlete in weekly-fr: {contact}"
    );
    assert_eq!(
        resend.calls_to("DELETE", "/contacts").len(),
        1,
        "bug: the contact was not cleared before it joined its one segment"
    );

    resend.clear();
    choose(&router, &ana, "launches").await;
    let moved = resend.calls_to("POST", "/contacts");
    assert_eq!(
        moved[0].body["segments"],
        json!([{ "id": "seg_lfr" }]),
        "bug: a changed frequency did not move the contact to launches-fr"
    );

    resend.clear();
    choose(&router, &ana, "off").await;
    let calls = resend.calls();
    assert_eq!(calls.len(), 1, "bug: turning the email off made {calls:?}");
    assert!(
        calls[0].method == "DELETE" && calls[0].path.ends_with(&ana.email),
        "bug: turning the email off did not delete the contact: {calls:?}"
    );

    resend.clear();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config)
        .expect("this server sends What's New email");
    let repos = &resources.common.repos;
    let user = repos.users.get_global(ana.id).await.unwrap().unwrap();
    let removal = remove_user(
        repos,
        None,
        &ExternalIdentities::default(),
        Some(&contacts),
        None,
        &AccountCaller::account_holder(ana.id)
            .acting_on(user)
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(
        matches!(removal, UserRemoval::Removed(_)),
        "the account was deleted: {removal:?}"
    );
    let deleted = resend.calls_to("DELETE", "/contacts/");
    assert_eq!(
        deleted.len(),
        1,
        "bug: the deleted account's contact was not deleted"
    );
    assert!(
        deleted[0].path.ends_with(&ana.email),
        "bug: another contact was deleted: {}",
        deleted[0].path
    );
}

/// A ticked sign-up box makes the new account a subscribed contact in its
/// language's weekly segment; an unticked one calls Resend for nothing.
#[tokio::test]
async fn a_ticked_signup_box_makes_the_new_account_a_contact() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let service = resources.account_service();
    let register = |email: &str, ticked: bool| RegisterRequest {
        email: email.to_owned(),
        password: SecretString::from("WhatsNew-Contact-2026!".to_owned()),
        display_name: Some("Jeanne Mance".to_owned()),
        analytics_consent: None,
        product_updates_email: Some(ticked),
        legal_acceptance: None,
    };

    service
        .self_register(register("unticked@contacts.test", false))
        .await
        .unwrap();
    assert!(
        resend.calls().is_empty(),
        "bug: an unticked box called Resend: {:?}",
        resend.calls()
    );

    let ticked = service
        .self_register(register("ticked@contacts.test", true))
        .await
        .unwrap();
    let user_id: Uuid = ticked.user_id.parse().unwrap();
    let user = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .unwrap()
        .unwrap();
    let (group, segment) = if user.locale == "fr" {
        ("fr", "seg_wfr")
    } else {
        ("en", "seg_wen")
    };
    let created = resend.calls_to("POST", "/contacts");
    assert_eq!(created.len(), 1, "bug: the ticked box created no contact");
    let contact = &created[0].body;
    assert_eq!(
        (
            &contact["email"],
            &contact["unsubscribed"],
            &contact["segments"],
            &contact["properties"]["locale"],
            &contact["first_name"]
        ),
        (
            &json!("ticked@contacts.test"),
            &json!(false),
            &json!([{ "id": segment }]),
            &json!(group),
            &json!("Jeanne")
        ),
        "bug: the new reader is not a subscribed contact in their weekly segment: {contact}"
    );
}

// ============================================================================
// The publish's broadcasts
// ============================================================================

fn entry(id: &str, audience: WhatsNewAudience, weight: WhatsNewWeight) -> WhatsNewEntry {
    WhatsNewEntry {
        id: id.to_owned(),
        audience: vec![audience],
        surface: vec![WhatsNewSurface::Everywhere],
        weight,
        title: format!("{id} title"),
        body: format!("{id} body"),
        cta: None,
    }
}

fn content() -> WhatsNewContent {
    let locale = |intro: &str| WhatsNewLocaleContent {
        subject: format!("{intro} subject"),
        preview: format!("{intro} preview"),
        notice: format!("{intro} notice"),
        intro: intro.to_owned(),
        signoff: "Phil et JF".to_owned(),
        entries: vec![
            entry("lead", WhatsNewAudience::Athlete, WhatsNewWeight::Headline),
            entry("roster", WhatsNewAudience::Coach, WhatsNewWeight::Normal),
        ],
    };
    WhatsNewContent {
        fr: locale("Cette semaine"),
        en: locale("This week"),
        es: None,
        de: None,
        pt: None,
    }
}

async fn admin(resources: &Arc<ServerContext>) -> (Router, String) {
    let token = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: format!("whats-new-{}", Uuid::new_v4().simple()),
                service_description: None,
                permissions: Some(vec![AdminPermission::ManageConfiguration]),
                expires_in_days: Some(1),
                is_super_admin: false,
                tenant_id: None,
                operator_user_id: None,
            },
            &resources.auth.admin_jwt_secret,
            &*resources.auth.jwks_manager,
        )
        .await
        .unwrap();
    let auth = AdminAuthService::new(
        Arc::clone(&resources.common.repos.admin),
        Arc::clone(&resources.common.repos.users),
        Arc::clone(&resources.auth.jwks_manager),
    );
    (
        WhatsNewRoutes::admin_routes(Arc::clone(resources), auth),
        format!("Bearer {}", token.jwt_token.expose_secret()),
    )
}

async fn publish(router: &Router, token: &str, body: &Value) -> (StatusCode, Value) {
    let response = AxumTestRequest::post("/admin/whats-new/posts")
        .header("Authorization", token)
        .json(body)
        .send(router.clone())
        .await;
    (response.status_code(), response.json::<Value>())
}

fn publication(slug: &str, kind: &str, dry_run: bool) -> Value {
    json!({
        "kind": kind,
        "slug": slug,
        "week": "2026-W49",
        "content": content(),
        "send_email": true,
        "dry_run": dry_run,
    })
}

/// A dry run renders and addresses every broadcast and creates none; a
/// weekly post is one broadcast per language to the weekly readers, written
/// in their language with the catalogue's words; a launch also reaches the
/// launches-only readers.
#[tokio::test]
async fn a_publish_sends_one_broadcast_per_segment_and_a_dry_run_none() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let (router, token) = admin(&resources).await;

    let (status, dry) = publish(&router, &token, &publication("2026-W49", "weekly", true)).await;
    assert_eq!(status, StatusCode::OK, "{dry}");
    assert_eq!(
        dry["email"],
        json!({ "broadcasts": [
            { "segment": "weekly-fr", "id": null },
            { "segment": "weekly-en", "id": null },
        ] }),
        "bug: the dry run does not address the weekly segments"
    );
    assert!(
        resend.calls().is_empty(),
        "bug: a dry run called Resend: {:?}",
        resend.calls()
    );

    let (status, sent) = publish(&router, &token, &publication("2026-W49", "weekly", false)).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    let broadcasts = resend.calls_to("POST", "/broadcasts");
    assert_eq!(
        broadcasts.len(),
        2,
        "bug: a weekly post is not two broadcasts"
    );
    let (fr, en) = (&broadcasts[0].body, &broadcasts[1].body);
    assert_eq!(
        (&fr["segment_id"], &fr["send"], &en["segment_id"]),
        (&json!("seg_wfr"), &json!(true), &json!("seg_wen")),
        "bug: the broadcasts are not sent to weekly-fr then weekly-en: {fr} / {en}"
    );
    let fr_html = fr["html"].as_str().unwrap();
    let en_html = en["html"].as_str().unwrap();
    assert!(
        fr_html.contains("Ce qui change dans Dravr") && fr_html.contains("Cette semaine"),
        "bug: the French broadcast is not in French"
    );
    assert!(
        en_html.contains("What&#x27;s new in Dravr") || en_html.contains("What's new in Dravr"),
        "bug: the English broadcast lacks its heading"
    );
    assert!(
        en_html.contains("This week") && en_html.contains("For coaches"),
        "bug: the English broadcast lacks its post or its coaches' section"
    );
    assert!(
        en_html.contains("{{{RESEND_UNSUBSCRIBE_URL}}}") && en_html.contains("1 Rue Test, Québec"),
        "bug: the broadcast lacks its unsubscribe link or the mailing address"
    );
    assert_eq!(
        (&fr["from"], &fr["reply_to"]),
        (
            &json!("Dravr <news@dravr.test>"),
            &json!(["hello@dravr.test"])
        ),
        "bug: the broadcast's sender or reply-to moved"
    );
    let ids: Vec<&str> = sent["email"]["broadcasts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.len(),
        2,
        "bug: the answer does not name both broadcasts: {sent}"
    );
    let stored = resources
        .common
        .repos
        .whats_new_posts
        .get_by_slug("2026-W49")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored
            .email_broadcasts
            .iter()
            .map(|b| (b.segment.as_str(), b.id.as_str()))
            .collect::<Vec<_>>(),
        [("weekly-fr", ids[0]), ("weekly-en", ids[1])],
        "bug: the post does not record its broadcasts"
    );

    resend.clear();
    let (status, launch) = publish(
        &router,
        &token,
        &publication("2026-12-06-launch", "launch", false),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{launch}");
    let segments: Vec<Value> = resend
        .calls_to("POST", "/broadcasts")
        .iter()
        .map(|call| call.body["segment_id"].clone())
        .collect();
    assert_eq!(
        segments,
        [
            json!("seg_wfr"),
            json!("seg_wen"),
            json!("seg_lfr"),
            json!("seg_len")
        ],
        "bug: a launch does not reach the weekly and the launches-only readers"
    );
}

/// Without its configuration the send is refused before anything is stored,
/// naming what is missing.
#[tokio::test]
async fn a_send_without_its_configuration_names_what_is_missing() {
    let resend = Resend::start().await;
    let mut config = email_config(&resend);
    config.product_updates_email.mailing_address = None;
    config.product_updates_email.from = None;
    let resources = create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let (router, token) = admin(&resources).await;
    let (status, refusal) =
        publish(&router, &token, &publication("2026-W49", "weekly", false)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal}");
    let message = refusal.to_string();
    assert!(
        message.contains("RESEND_PRODUCT_UPDATES_FROM")
            && message.contains("PRODUCT_UPDATES_MAILING_ADDRESS"),
        "bug: the refusal does not name what is missing: {message}"
    );
    assert!(
        resources
            .common
            .repos
            .whats_new_posts
            .get_by_slug("2026-W49")
            .await
            .unwrap()
            .is_none(),
        "bug: a refused send stored its post"
    );
}

// ============================================================================
// The unsubscribe webhook
// ============================================================================

/// A Svix-signed delivery of `body`, as Resend sends it.
fn signed(body: &str, key: &[u8]) -> AxumTestRequest {
    let id = "msg_test";
    let timestamp = Timestamp::now().epoch_seconds().to_string();
    let signature = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key),
        format!("{id}.{timestamp}.{body}").as_bytes(),
    );
    AxumTestRequest::post("/webhooks/resend")
        .header("svix-id", id)
        .header("svix-timestamp", &timestamp)
        .header(
            "svix-signature",
            &format!("v1,{}", STANDARD.encode(signature.as_ref())),
        )
        .text(body)
}

fn unsubscribed(email: &str) -> String {
    json!({
        "type": "contact.updated",
        "created_at": "2026-12-07T10:00:00.000Z",
        "data": {
            "id": "c_1",
            "email": email,
            "unsubscribed": true,
            "created_at": "2026-12-06T10:00:00.000Z",
            "updated_at": "2026-12-07T10:00:00.000Z"
        }
    })
    .to_string()
}

/// A delivery signed with another key is refused and changes nothing; a
/// signed unsubscribe turns the email off with a receipt from the link,
/// once however often it is delivered, and deletes the contact once.
#[tokio::test]
async fn a_signed_unsubscribe_turns_the_email_off_and_a_forged_one_is_refused() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let zoe = reader(&resources, "zoe@unsubscribe.test").await;
    choose(&router, &zoe, "weekly").await;
    resend.clear();
    let body = unsubscribed(&zoe.email);

    let forged = signed(&body, b"another key entirely")
        .send(router.clone())
        .await
        .status_code();
    assert_eq!(
        forged,
        StatusCode::UNAUTHORIZED,
        "bug: a forged delivery was accepted"
    );
    let unsigned = AxumTestRequest::post("/webhooks/resend")
        .text(&body)
        .send(router.clone())
        .await
        .status_code();
    assert_eq!(
        unsigned,
        StatusCode::UNAUTHORIZED,
        "bug: an unsigned delivery was accepted"
    );
    assert_eq!(
        resources
            .common
            .repos
            .product_updates
            .get(zoe.id)
            .await
            .unwrap()
            .email_frequency,
        ProductUpdateEmailFrequency::Weekly,
        "bug: a refused delivery changed the choice"
    );

    for _ in 0..2 {
        let status = signed(&body, SIGNING_KEY)
            .send(router.clone())
            .await
            .status_code();
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: a signed unsubscribe was refused"
        );
    }
    assert_eq!(
        resources
            .common
            .repos
            .product_updates
            .get(zoe.id)
            .await
            .unwrap()
            .email_frequency,
        ProductUpdateEmailFrequency::Off,
        "bug: the unsubscribe did not turn the email off"
    );
    let owned = |f: &str, s: &str, w: &str| (f.to_owned(), s.to_owned(), w.to_owned());
    assert_eq!(
        receipt_sources(&resources, zoe.id).await,
        [
            owned("weekly", "settings", "web"),
            owned("off", "unsubscribe_link", "email")
        ],
        "bug: the unsubscribe left no receipt, or one per delivery"
    );
    let calls = resend.calls();
    assert!(
        calls.len() == 1 && calls[0].method == "DELETE" && calls[0].path.ends_with(&zoe.email),
        "bug: the unsubscribe did not delete the contact exactly once: {calls:?}"
    );

    let other =
        json!({ "type": "email.delivered", "created_at": "2026-12-07T10:00:00.000Z", "data": {} })
            .to_string();
    let ignored = signed(&other, SIGNING_KEY)
        .send(router.clone())
        .await
        .status_code();
    assert_eq!(
        ignored,
        StatusCode::OK,
        "bug: an event the route ignores was refused"
    );
}

/// Make every tenant `user_id` belongs to inactive, so no session opens in
/// one and `first_for_user` names none.
async fn deactivate_tenants_of(resources: &ServerContext, user_id: Uuid) {
    const SQL: &str = "UPDATE tenants SET is_active = $1 WHERE id IN \
                       (SELECT tenant_id FROM tenant_users WHERE CAST(user_id AS TEXT) = $2)";
    macro_rules! run {
        ($pool:expr) => {
            sqlx::query(SQL)
                .bind(false)
                .bind(user_id.to_string())
                .execute($pool)
                .await
                .unwrap()
                .rows_affected()
        };
    }
    let changed = match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => run!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => run!(db.pool()),
    };
    assert!(
        changed > 0,
        "bug in the test: the reader belongs to no tenant"
    );
}

/// An unsubscribe is honoured when every tenant of the account has gone
/// inactive since it chose the email: left on, the next sync would put the
/// contact back in its segment.
#[tokio::test]
async fn an_unsubscribe_is_honoured_when_the_accounts_tenant_is_inactive() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let yves = reader(&resources, "yves@unsubscribe.test").await;
    choose(&router, &yves, "launches").await;
    deactivate_tenants_of(&resources, yves.id).await;
    assert!(
        resources
            .common
            .repos
            .tenants
            .first_for_user(yves.id)
            .await
            .unwrap()
            .is_none(),
        "bug in the test: a session still opens in the reader's tenant"
    );

    let status = signed(&unsubscribed(&yves.email), SIGNING_KEY)
        .send(router.clone())
        .await
        .status_code();
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a signed unsubscribe was refused"
    );
    assert_eq!(
        resources
            .common
            .repos
            .product_updates
            .get(yves.id)
            .await
            .unwrap()
            .email_frequency,
        ProductUpdateEmailFrequency::Off,
        "bug: an unsubscribe from an account whose tenant is inactive was dropped"
    );
    let owned = |f: &str, s: &str, w: &str| (f.to_owned(), s.to_owned(), w.to_owned());
    assert_eq!(
        receipt_sources(&resources, yves.id).await,
        [
            owned("launches", "settings", "web"),
            owned("off", "unsubscribe_link", "email")
        ],
        "bug: the unsubscribe left no receipt"
    );
}
