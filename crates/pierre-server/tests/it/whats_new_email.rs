// ABOUTME: What's New by email against a local Resend stand-in: contact sync and its Terms hold, the publish's broadcasts, the webhook
// ABOUTME: Every Resend call the server makes is recorded and read back; the webhook is signed as Svix signs it (carnet#2017, #2042)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::held_group_invite_test::{auth_routes, bearer};
use crate::legal_acceptance_test::current_box;
use crate::legal_gate::{accepting_athlete, existing_owing_athlete, owing_athlete, Athlete};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use common::{
    create_test_server_resources_with_config, create_test_user_with_email, generate_test_token,
    test_server_config,
};
use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::axum_test::AxumTestRequest;
use pierre_auth::dto::auth::RegisterRequest;
use pierre_config::environment::{ProductUpdatesEmailConfig, ServerConfig};
use pierre_core::admin::models::{AdminPermission, CreateAdminTokenRequest};
use pierre_core::feature_flags::FeatureKey;
use pierre_core::models::{
    LegalAcceptanceInput, ProductUpdateConsentSource, ProductUpdateEmailFrequency,
    ProductUpdateSurface, WhatsNewAudience, WhatsNewContent, WhatsNewEntry, WhatsNewLocaleContent,
    WhatsNewSurface, WhatsNewWeight,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::whats_new::WhatsNewRoutes;
use pierre_routes_admin::auth::service::AdminAuthService;
use pierre_services::admin_ops::AccountCaller;
use pierre_services::product_update_contacts::{ContactSync, ProductUpdateContacts};
use pierre_services::user_removal::{remove_user, ExternalIdentities, UserRemoval};
use pierre_services::whats_new_email::WhatsNewMailer;
use ring::hmac;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;
use uuid::Uuid;

/// The signing key the test webhook secret carries, base64 after `whsec_`.
const SIGNING_KEY: &[u8] = b"a test key for resend hooks";

/// The weekly topic's id.
const WEEKLY_TOPIC: &str = "topic_weekly";

/// One call the server made to the stand-in.
#[derive(Debug, Clone)]
struct Call {
    method: String,
    path: String,
    body: Value,
}

/// A contact create the stand-in holds back: it tells the test it arrived,
/// and answers once the test lets it go.
struct Pause {
    reached: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

/// What the stand-in holds: every call, the weekly topic of every contact
/// create in the order the creates were answered, and the creates to hold
/// back, in order.
#[derive(Clone)]
struct Held {
    calls: Arc<Mutex<Vec<Call>>>,
    answered: Arc<Mutex<Vec<Value>>>,
    pauses: Arc<Mutex<VecDeque<Pause>>>,
    delete_pauses: Arc<Mutex<VecDeque<Pause>>>,
    refused_deletes: Arc<Mutex<usize>>,
    refused_creates: Arc<Mutex<usize>>,
    listed: Arc<Mutex<Vec<(String, String)>>>,
    refused_lists: Arc<Mutex<usize>>,
}

/// A local stand-in for Resend's API: records every call and answers as
/// Resend documents.
#[derive(Clone)]
struct Resend {
    origin: String,
    calls: Arc<Mutex<Vec<Call>>>,
    answered: Arc<Mutex<Vec<Value>>>,
    pauses: Arc<Mutex<VecDeque<Pause>>>,
    delete_pauses: Arc<Mutex<VecDeque<Pause>>>,
    refused_deletes: Arc<Mutex<usize>>,
    refused_creates: Arc<Mutex<usize>>,
    listed: Arc<Mutex<Vec<(String, String)>>>,
    refused_lists: Arc<Mutex<usize>>,
}

impl Resend {
    async fn start() -> Self {
        let held = Held {
            calls: Arc::new(Mutex::new(Vec::new())),
            answered: Arc::new(Mutex::new(Vec::new())),
            pauses: Arc::new(Mutex::new(VecDeque::new())),
            delete_pauses: Arc::new(Mutex::new(VecDeque::new())),
            refused_deletes: Arc::new(Mutex::new(0)),
            refused_creates: Arc::new(Mutex::new(0)),
            listed: Arc::new(Mutex::new(Vec::new())),
            refused_lists: Arc::new(Mutex::new(0)),
        };
        let app = Router::new().fallback(answer).with_state(held.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            calls: held.calls,
            answered: held.answered,
            pauses: held.pauses,
            delete_pauses: held.delete_pauses,
            refused_deletes: held.refused_deletes,
            refused_creates: held.refused_creates,
            listed: held.listed,
            refused_lists: held.refused_lists,
        }
    }

    /// Hold back the next contact delete, as [`Self::pause_next_create`]
    /// does a create.
    fn pause_next_delete(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, arrived) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        self.delete_pauses
            .lock()
            .unwrap()
            .push_back(Pause { reached, resume });
        (arrived, release)
    }

    /// Refuse the next contact listing with a 400.
    fn refuse_next_list(&self) {
        *self.refused_lists.lock().unwrap() += 1;
    }

    /// Hold a contact `email` in the segment `segment_id`, as `GET /contacts`
    /// lists it: one the server's own syncs did not write.
    fn hold_contact(&self, segment_id: &str, email: &str) {
        self.listed
            .lock()
            .unwrap()
            .push((segment_id.to_owned(), email.to_owned()));
    }

    /// Refuse the next contact delete with a 400, as Resend refuses a call
    /// it will not retry.
    fn refuse_next_delete(&self) {
        *self.refused_deletes.lock().unwrap() += 1;
    }

    /// Fail the next contact create with a 500 after storing it, as a create
    /// Resend took but whose answer never arrived.
    fn fail_next_create(&self) {
        *self.refused_creates.lock().unwrap() += 1;
    }

    /// Hold back the next contact create not already held back: the
    /// receiver fires when it arrives, and it is answered once the sender is
    /// used or dropped.
    fn pause_next_create(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, arrived) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        self.pauses
            .lock()
            .unwrap()
            .push_back(Pause { reached, resume });
        (arrived, release)
    }

    /// The weekly topic of every contact create, in the order answered: the
    /// last is the one Resend holds.
    fn answered_creates(&self) -> Vec<Value> {
        self.answered.lock().unwrap().clone()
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
        self.answered.lock().unwrap().clear();
    }
}

async fn answer(State(held): State<Held>, method: Method, uri: Uri, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let topics = body["topics"].clone();
    let path = uri.path().to_owned();
    let n = {
        let mut calls = held.calls.lock().unwrap();
        calls.push(Call {
            method: method.to_string(),
            path: path.clone(),
            body,
        });
        calls.len()
    };
    if method == Method::POST && path == "/contacts" {
        let pause = held.pauses.lock().unwrap().pop_front();
        if let Some(pause) = pause {
            let _ = pause.reached.send(());
            let _ = pause.resume.await;
        }
        held.answered.lock().unwrap().push(topics);
    }
    if method == Method::POST && path == "/contacts" {
        let mut refused = held.refused_creates.lock().unwrap();
        if *refused > 0 {
            *refused -= 1;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "name": "internal_server_error", "message": "failed" })),
            )
                .into_response();
        }
    }
    if method == Method::DELETE {
        let pause = held.delete_pauses.lock().unwrap().pop_front();
        if let Some(pause) = pause {
            let _ = pause.reached.send(());
            let _ = pause.resume.await;
        }
    }
    if method == Method::DELETE {
        let mut refused = held.refused_deletes.lock().unwrap();
        if *refused > 0 {
            *refused -= 1;
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "name": "validation_error", "message": "refused" })),
            )
                .into_response();
        }
    }
    if method == Method::GET && path == "/contacts" {
        let mut refused = held.refused_lists.lock().unwrap();
        if *refused > 0 {
            *refused -= 1;
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "name": "validation_error", "message": "refused" })),
            )
                .into_response();
        }
        drop(refused);
        let segment = uri.query().and_then(|query| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("segment_id="))
                .map(str::to_owned)
        });
        let data: Vec<Value> = held
            .listed
            .lock()
            .unwrap()
            .iter()
            .filter(|(listed_in, _)| segment.as_deref().is_none_or(|segment| segment == listed_in))
            .enumerate()
            .map(|(at, (_, email))| json!({ "id": format!("l_{at}"), "email": email, "unsubscribed": false }))
            .collect();
        return Json(json!({ "object": "list", "has_more": false, "data": data })).into_response();
    }
    Json(match (method, path.as_str()) {
        (Method::DELETE, _) => json!({ "object": "contact", "contact": "c_1", "deleted": true }),
        (Method::POST, "/broadcasts") => json!({ "object": "broadcast", "id": format!("b_{n}") }),
        _ => json!({ "object": "contact", "id": "c_1" }),
    })
    .into_response()
}

fn segments() -> BTreeMap<String, String> {
    [("fr", "seg_fr"), ("en", "seg_en")]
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
        weekly_topic: Some(WEEKLY_TOPIC.to_owned()),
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

/// Choosing an email makes the person a contact in their language's segment,
/// subscribed to the weekly topic or opted out of it by frequency; turning
/// it off deletes the contact, and so does deleting the account.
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
            &contact["topics"],
            &contact["properties"]["locale"],
            &contact["properties"]["role"]
        ),
        (
            &json!(ana.email),
            &json!(false),
            &json!([{ "id": "seg_fr" }]),
            &json!([{ "id": WEEKLY_TOPIC, "subscription": "opt_in" }]),
            &json!("fr"),
            &json!("athlete")
        ),
        "bug: the contact is not a subscribed French athlete in fr, on the weekly topic: {contact}"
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
        (&moved[0].body["segments"], &moved[0].body["topics"]),
        (
            &json!([{ "id": "seg_fr" }]),
            &json!([{ "id": WEEKLY_TOPIC, "subscription": "opt_out" }])
        ),
        "bug: a launches-only reader is still on the weekly topic, or left fr"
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

/// A deployment that names no weekly topic writes no reader's contact, since
/// it cannot say weekly from launches, yet still deletes the contact of an
/// email turned off and of a deleted account: Resend keeps no one who does
/// not get these emails.
#[tokio::test]
async fn without_a_weekly_topic_no_contact_is_written_and_every_contact_still_goes() {
    let resend = Resend::start().await;
    let mut config = email_config(&resend);
    config.product_updates_email.weekly_topic = None;
    let resources = create_test_server_resources_with_config(config)
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let noa = reader(&resources, "noa@topics.test").await;

    choose(&router, &noa, "weekly").await;
    let calls = resend.calls();
    assert!(
        calls.is_empty(),
        "bug: a reader's contact was touched without a weekly topic: {calls:?}"
    );

    choose(&router, &noa, "off").await;
    let calls = resend.calls();
    assert!(
        calls.len() == 1 && calls[0].method == "DELETE" && calls[0].path.ends_with(&noa.email),
        "bug: turning the email off without a weekly topic kept the contact: {calls:?}"
    );

    resend.clear();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config)
        .expect("contacts are kept without a weekly topic, so they can be deleted");
    let repos = &resources.common.repos;
    let user = repos.users.get_global(noa.id).await.unwrap().unwrap();
    let removal = remove_user(
        repos,
        None,
        &ExternalIdentities::default(),
        Some(&contacts),
        None,
        &AccountCaller::account_holder(noa.id)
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
    assert!(
        deleted.len() == 1 && deleted[0].path.ends_with(&noa.email),
        "bug: the deleted account's contact was kept without a weekly topic: {deleted:?}"
    );
}

/// A ticked sign-up box makes the new account a subscribed contact in its
/// language's segment, on the weekly topic; an unticked one calls Resend for
/// nothing. The form's Terms box is ticked too, and recorded before the
/// contact is written: a new account that owes the Terms is held from the
/// broadcast (carnet#1081).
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
        legal_acceptance: Some(LegalAcceptanceInput::current(None)),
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
        ("fr", "seg_fr")
    } else {
        ("en", "seg_en")
    };
    let created = resend.calls_to("POST", "/contacts");
    assert_eq!(created.len(), 1, "bug: the ticked box created no contact");
    let contact = &created[0].body;
    assert_eq!(
        (
            &contact["email"],
            &contact["unsubscribed"],
            &contact["segments"],
            &contact["topics"],
            &contact["properties"]["locale"],
            &contact["first_name"]
        ),
        (
            &json!("ticked@contacts.test"),
            &json!(false),
            &json!([{ "id": segment }]),
            &json!([{ "id": WEEKLY_TOPIC, "subscription": "opt_in" }]),
            &json!(group),
            &json!("Jeanne")
        ),
        "bug: the new reader is not a weekly contact in their language's segment: {contact}"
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
/// weekly post is one broadcast per language, limited to the weekly topic,
/// written in its language with the catalogue's words; a launch is one
/// broadcast per language to the whole segment, launches-only readers
/// included.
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
            { "segment": "fr", "id": null },
            { "segment": "en", "id": null },
        ] }),
        "bug: the dry run does not address both language segments"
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
        (&json!("seg_fr"), &json!(true), &json!("seg_en")),
        "bug: the broadcasts are not sent to fr then en: {fr} / {en}"
    );
    assert_eq!(
        (&fr["topic_id"], &en["topic_id"]),
        (&json!(WEEKLY_TOPIC), &json!(WEEKLY_TOPIC)),
        "bug: a weekly post would reach the launches-only readers: {fr} / {en}"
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
        [("fr", ids[0]), ("en", ids[1])],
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
    let launched = resend.calls_to("POST", "/broadcasts");
    let segments: Vec<&Value> = launched
        .iter()
        .map(|call| &call.body["segment_id"])
        .collect();
    assert_eq!(
        segments,
        [&json!("seg_fr"), &json!("seg_en")],
        "bug: a launch is not one broadcast per language segment"
    );
    assert!(
        launched
            .iter()
            .all(|call| call.body.get("topic_id").is_none()),
        "bug: a launch is limited to a topic and misses the launches-only readers: {launched:?}"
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
    config.product_updates_email.weekly_topic = None;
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
            && message.contains("PRODUCT_UPDATES_MAILING_ADDRESS")
            && message.contains("RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC"),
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
// The Resend webhook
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

/// A `contact.updated` delivery of an unsubscribe from everything, in an
/// event Resend created at `created_at`.
fn unsubscribed(email: &str, created_at: &str) -> String {
    json!({
        "type": "contact.updated",
        "created_at": created_at,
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
    let body = unsubscribed(&zoe.email, &now());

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

    let status = signed(&unsubscribed(&yves.email, &now()), SIGNING_KEY)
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

/// A `contact.topics.updated` delivery: the weekly topic's `subscription`,
/// in an event Resend created at `created_at`.
fn topics_updated(email: &str, subscription: &str, created_at: &str) -> String {
    json!({
        "type": "contact.topics.updated",
        "created_at": created_at,
        "data": {
            "email": email,
            "topics": [{ "id": WEEKLY_TOPIC, "subscription": subscription }]
        }
    })
    .to_string()
}

/// Wait for the stand-in to receive the call the test paused, failing
/// rather than hanging when the sync never makes it.
async fn reached(arrived: oneshot::Receiver<()>) {
    timeout(Duration::from_secs(10), arrived)
        .await
        .expect("bug: the sync never made the call the test paused")
        .unwrap();
}

/// Resend's time for an event created now.
fn now() -> String {
    Timestamp::now().to_rfc3339()
}

/// Resend's time for an event created `seconds` ago.
fn seconds_ago(seconds: i64) -> String {
    Timestamp::now()
        .checked_sub(Elapsed::seconds(seconds))
        .unwrap()
        .to_rfc3339()
}

/// Deliver `body` signed, and require the route to accept it.
async fn deliver(router: &Router, body: &str) {
    let status = signed(body, SIGNING_KEY)
        .send(router.clone())
        .await
        .status_code();
    assert_eq!(
        status,
        StatusCode::OK,
        "bug: a signed topics event was refused"
    );
}

/// The choice of `user_id`.
async fn frequency_of(resources: &ServerContext, user_id: Uuid) -> ProductUpdateEmailFrequency {
    resources
        .common
        .repos
        .product_updates
        .get(user_id)
        .await
        .unwrap()
        .email_frequency
}

/// The weekly topic subscription of every contact the stand-in was asked to
/// create, oldest first.
fn created_topics(resend: &Resend) -> Vec<Value> {
    resend
        .calls_to("POST", "/contacts")
        .into_iter()
        .map(|call| call.body["topics"].clone())
        .collect()
}

fn weekly_topic(subscription: &str) -> Value {
    json!([{ "id": WEEKLY_TOPIC, "subscription": subscription }])
}

fn owned(f: &str, s: &str, w: &str) -> (String, String, String) {
    (f.to_owned(), s.to_owned(), w.to_owned())
}

/// A weekly reader who left the weekly topic on Resend's preferences page
/// reads launches only from then on, with one receipt from the unsubscribe
/// link however often the event is delivered, and a contact off the topic.
/// The route decides from the event, not from what Resend holds now: a sync
/// that rewrote the contact before the delivery arrived cannot hide it.
#[tokio::test]
async fn a_weekly_readers_topic_opt_out_moves_them_to_launches_once() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let lea = reader(&resources, "lea@topics.test").await;
    choose(&router, &lea, "weekly").await;
    resend.clear();

    let opt_out = topics_updated(&lea.email, "opt_out", &now());
    deliver(&router, &opt_out).await;
    deliver(&router, &opt_out).await;

    assert_eq!(
        frequency_of(&resources, lea.id).await,
        ProductUpdateEmailFrequency::Launches,
        "bug: the weekly topic's opt-out did not move the reader to launches"
    );
    assert_eq!(
        receipt_sources(&resources, lea.id).await,
        [
            owned("weekly", "settings", "web"),
            owned("launches", "unsubscribe_link", "email")
        ],
        "bug: the opt-out left no receipt, or one per delivery"
    );
    assert!(
        resend.calls_to("GET", "/contacts/").is_empty(),
        "bug: the route asked Resend for a state a sync may have rewritten"
    );
    let created = created_topics(&resend);
    assert!(
        !created.is_empty()
            && created
                .iter()
                .all(|topics| *topics == weekly_topic("opt_out")),
        "bug: the moved reader's contact is not off the weekly topic: {created:?}"
    );
}

/// An opt-out older than a choice the person made since (a delivery that
/// arrived late, or was retried) never overrides it: the later choice
/// stands, nothing is recorded, and the contact is put back in line with it.
/// An opt-out within the clocks' margin of that choice still narrows it,
/// since the order cannot be told and the email is never widened then.
#[tokio::test]
async fn a_late_opt_out_never_overrides_a_later_choice() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let max = reader(&resources, "max@topics.test").await;
    choose(&router, &max, "weekly").await;
    resend.clear();

    deliver(
        &router,
        &topics_updated(&max.email, "opt_out", &seconds_ago(3600)),
    )
    .await;
    assert_eq!(
        frequency_of(&resources, max.id).await,
        ProductUpdateEmailFrequency::Weekly,
        "bug: an opt-out older than the reader's choice overrode it"
    );
    assert_eq!(
        receipt_sources(&resources, max.id).await,
        [owned("weekly", "settings", "web")],
        "bug: a late opt-out was recorded"
    );
    assert_eq!(
        created_topics(&resend),
        [weekly_topic("opt_in")],
        "bug: the contact was not put back in line with the later choice"
    );

    deliver(
        &router,
        &topics_updated(&max.email, "opt_out", &seconds_ago(10)),
    )
    .await;
    assert_eq!(
        frequency_of(&resources, max.id).await,
        ProductUpdateEmailFrequency::Launches,
        "bug: an opt-out the clocks cannot order against the choice widened nothing but was dropped"
    );
    let times = receipt_times(&resources, max.id).await;
    assert!(
        times.windows(2).all(|pair| pair[0] <= pair[1]),
        "bug: the opt-out that replaced weekly is dated before weekly's receipt: {times:?}"
    );
}

/// An event dated ahead of this server's clock is taken as made now: it
/// cannot have happened after it was delivered. Its receipt then never lends
/// a future time to the choice made after it, which would block the
/// unsubscribe that follows.
#[tokio::test]
async fn an_event_dated_ahead_never_outranks_the_choice_made_after_it() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let ivy = reader(&resources, "ivy@topics.test").await;
    choose(&router, &ivy, "weekly").await;
    backdate_receipts(&resources, ivy.id, 300).await;

    // Resend's clock runs two minutes ahead.
    deliver(
        &router,
        &topics_updated(&ivy.email, "opt_out", &seconds_ago(-120)),
    )
    .await;
    assert_eq!(
        frequency_of(&resources, ivy.id).await,
        ProductUpdateEmailFrequency::Launches,
        "bug: a weekly topic opt-out dated ahead of the server's clock did not narrow the choice"
    );
    choose(&router, &ivy, "weekly").await;
    deliver(&router, &unsubscribed(&ivy.email, &now())).await;

    assert_eq!(
        frequency_of(&resources, ivy.id).await,
        ProductUpdateEmailFrequency::Off,
        "bug: an event dated ahead blocked the unsubscribe made after the next choice"
    );
    let times = receipt_times(&resources, ivy.id).await;
    let delivered = Timestamp::now();
    assert!(
        times.iter().all(|time| *time <= delivered),
        "bug: a receipt is dated after it was stored: {times:?}"
    );
}

/// A move to launches never overwrites a choice stored since the event: an
/// unsubscribe from everything that lands first stands, with no receipt
/// for the move. While the choice is still weekly and no receipt is later,
/// the move is stored with its receipt.
#[tokio::test]
async fn a_move_to_launches_never_overwrites_a_later_unsubscribe() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let repos = &resources.common.repos;
    let ines = reader(&resources, "ines@topics.test").await;
    let tenant = repos
        .tenants
        .first_for_user(ines.id)
        .await
        .unwrap()
        .unwrap();
    let by_now = || Timestamp::now().checked_add(Elapsed::seconds(30)).unwrap();
    choose(&router, &ines, "weekly").await;

    let moved = repos
        .product_updates
        .narrow_from_unsubscribe_link(
            ines.id,
            tenant,
            ProductUpdateEmailFrequency::Weekly,
            ProductUpdateEmailFrequency::Launches,
            "fr",
            by_now(),
        )
        .await
        .unwrap();
    assert_eq!(
        moved.map(|stored| stored.email_frequency),
        Some(ProductUpdateEmailFrequency::Launches),
        "bug: a choice still weekly was not moved to launches"
    );

    // The webhook read weekly, then an unsubscribe from everything landed
    // before its write.
    choose(&router, &ines, "weekly").await;
    choose(&router, &ines, "off").await;
    let moved = repos
        .product_updates
        .narrow_from_unsubscribe_link(
            ines.id,
            tenant,
            ProductUpdateEmailFrequency::Weekly,
            ProductUpdateEmailFrequency::Launches,
            "fr",
            by_now(),
        )
        .await
        .unwrap();
    assert!(
        moved.is_none(),
        "bug: a move decided from an earlier read overwrote a later choice: {moved:?}"
    );
    assert_eq!(
        frequency_of(&resources, ines.id).await,
        ProductUpdateEmailFrequency::Off,
        "bug: the later unsubscribe did not stand"
    );
    assert_eq!(
        receipt_sources(&resources, ines.id).await,
        [
            owned("weekly", "settings", "web"),
            owned("launches", "unsubscribe_link", "email"),
            owned("weekly", "settings", "web"),
            owned("off", "settings", "web")
        ],
        "bug: a move that did not happen left a receipt"
    );
}

/// A sync that read the choice before it changed writes the contact again
/// from the new choice once it has written it: a webhook's narrowing that
/// lands while another sync runs is never left behind by it.
#[tokio::test]
async fn a_sync_overtaken_by_a_change_writes_the_contact_again() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let noe = reader(&resources, "noe@topics.test").await;
    choose(&router, &noe, "weekly").await;
    resend.clear();

    let (arrived, release) = resend.pause_next_create();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let syncing = {
        let resources = Arc::clone(&resources);
        tokio::spawn(async move { contacts.sync(&resources.common.repos, noe.id).await })
    };
    reached(arrived).await;
    deliver(&router, &topics_updated(&noe.email, "opt_out", &now())).await;
    release.send(()).unwrap();
    syncing.await.unwrap().unwrap();

    assert_eq!(
        frequency_of(&resources, noe.id).await,
        ProductUpdateEmailFrequency::Launches,
        "bug: the opt-out was not stored"
    );
    let answered = resend.answered_creates();
    assert_eq!(
        answered.last(),
        Some(&weekly_topic("opt_out")),
        "bug: a sync overtaken by the opt-out left the reader on the weekly topic: {answered:?}"
    );
}

/// Take `user_id` out of every tenant: no membership row, and no tenant on
/// the user row.
async fn detach_from_tenants(resources: &ServerContext, user_id: Uuid) {
    const MEMBERSHIPS: &str = "DELETE FROM tenant_users WHERE CAST(user_id AS TEXT) = $1";
    const USER_ROW: &str = "UPDATE users SET tenant_id = NULL WHERE CAST(id AS TEXT) = $1";
    macro_rules! run {
        ($pool:expr) => {
            for sql in [MEMBERSHIPS, USER_ROW] {
                sqlx::query(sql)
                    .bind(user_id.to_string())
                    .execute($pool)
                    .await
                    .unwrap();
            }
        };
    }
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => run!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => run!(db.pool()),
    }
}

/// An account no tenant holds can record no receipt, so a weekly topic
/// opt-out Resend reports for it cannot be stored: rather than keep sending
/// what it opted out of, it is kept no contact at all, and the next sync
/// keeps it so.
#[tokio::test]
async fn an_account_no_tenant_holds_keeps_no_contact() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let zoe = reader(&resources, "zoe@topics.test").await;
    choose(&router, &zoe, "weekly").await;
    detach_from_tenants(&resources, zoe.id).await;
    resend.clear();

    deliver(&router, &topics_updated(&zoe.email, "opt_out", &now())).await;
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    contacts
        .sync(&resources.common.repos, zoe.id)
        .await
        .unwrap();

    assert!(
        resend.calls_to("POST", "/contacts").is_empty()
            && !resend.calls_to("DELETE", "/contacts/").is_empty(),
        "bug: an account whose opt-out cannot be recorded still has a contact: {:?}",
        resend.calls()
    );
}

/// A weekly topic opted in from Resend, which no reader can do (the topic is
/// private), never widens the choice: the contact is put back in line with
/// it and nothing is recorded. An opt-out whose time cannot be read is taken
/// as made now, so it narrows the choice rather than be undone by a sync.
#[tokio::test]
async fn an_opt_in_from_resend_is_undone_and_records_nothing() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let max = reader(&resources, "max@topics.test").await;
    choose(&router, &max, "launches").await;
    resend.clear();

    deliver(&router, &topics_updated(&max.email, "opt_in", &now())).await;
    assert_eq!(
        frequency_of(&resources, max.id).await,
        ProductUpdateEmailFrequency::Launches,
        "bug: a topic subscription made outside the app widened the choice"
    );
    assert_eq!(
        receipt_sources(&resources, max.id).await,
        [owned("launches", "settings", "web")],
        "bug: a widening from Resend was recorded as consent"
    );
    assert_eq!(
        created_topics(&resend),
        [weekly_topic("opt_out")],
        "bug: the widened contact was not put back off the weekly topic"
    );

    choose(&router, &max, "off").await;
    resend.clear();
    deliver(&router, &topics_updated(&max.email, "opt_in", &now())).await;
    let calls = resend.calls();
    assert!(
        calls.len() == 1 && calls[0].method == "DELETE" && calls[0].path.ends_with(&max.email),
        "bug: a contact left for an email that is off was not deleted: {calls:?}"
    );

    choose(&router, &max, "weekly").await;
    resend.clear();
    deliver(
        &router,
        &topics_updated(&max.email, "opt_out", "not a time"),
    )
    .await;
    assert_eq!(
        frequency_of(&resources, max.id).await,
        ProductUpdateEmailFrequency::Launches,
        "bug: an opt-out of unreadable time was not taken as made now, so the next sync would undo it"
    );
    assert_eq!(
        created_topics(&resend),
        [weekly_topic("opt_out")],
        "bug: the contact of an opt-out of unreadable time is back on the weekly topic"
    );
}

/// An unsubscribe from everything older than a choice the person made since
/// (a delivery that arrived late, or was retried) never overrides it: the
/// later choice stands with no receipt dated after it, and the contact is
/// put back in line with it. A fresh one still turns the email off.
#[tokio::test]
async fn a_late_unsubscribe_never_overrides_a_later_choice() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let ari = reader(&resources, "ari@topics.test").await;
    choose(&router, &ari, "weekly").await;
    resend.clear();

    deliver(&router, &unsubscribed(&ari.email, &seconds_ago(3600))).await;
    assert_eq!(
        frequency_of(&resources, ari.id).await,
        ProductUpdateEmailFrequency::Weekly,
        "bug: an unsubscribe older than the reader's choice overrode it"
    );
    assert_eq!(
        receipt_sources(&resources, ari.id).await,
        [owned("weekly", "settings", "web")],
        "bug: a late unsubscribe was recorded"
    );
    assert_eq!(
        created_topics(&resend),
        [weekly_topic("opt_in")],
        "bug: the contact was not put back in line with the later choice"
    );

    deliver(&router, &unsubscribed(&ari.email, &now())).await;
    assert_eq!(
        frequency_of(&resources, ari.id).await,
        ProductUpdateEmailFrequency::Off,
        "bug: a fresh unsubscribe did not turn the email off"
    );
}

/// A sync that writes a contact while the account is deleted removes it once
/// it finds the account gone: the deletion found no contact to delete yet,
/// and Resend keeps no one whose account is gone.
#[tokio::test]
async fn a_contact_written_while_its_account_is_deleted_is_removed() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let eli = reader(&resources, "eli@topics.test").await;
    choose(&router, &eli, "weekly").await;
    resend.clear();

    let (arrived, release) = resend.pause_next_create();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let syncing = {
        let resources = Arc::clone(&resources);
        let contacts = contacts.clone();
        tokio::spawn(async move { contacts.sync(&resources.common.repos, eli.id).await })
    };
    reached(arrived).await;
    let repos = &resources.common.repos;
    let user = repos.users.get_global(eli.id).await.unwrap().unwrap();
    let removal = remove_user(
        repos,
        None,
        &ExternalIdentities::default(),
        Some(&contacts),
        None,
        &AccountCaller::account_holder(eli.id)
            .acting_on(user)
            .unwrap(),
    )
    .await
    .unwrap();
    assert!(
        matches!(removal, UserRemoval::Removed(_)),
        "the account was deleted: {removal:?}"
    );
    release.send(()).unwrap();
    syncing.await.unwrap().unwrap();

    let calls = resend.calls();
    let created = calls
        .iter()
        .position(|call| call.method == "POST" && call.path == "/contacts")
        .expect("the sync created the contact");
    let deletes_after = calls[created..]
        .iter()
        .filter(|call| call.method == "DELETE" && call.path.ends_with(&eli.email))
        .count();
    assert_eq!(
        deletes_after, 2,
        "bug: the contact written as the account went was left at Resend: {calls:?}"
    );
}

/// Move every receipt of `user_id` `seconds` into the past, as though the
/// choices were made then.
async fn backdate_receipts(resources: &ServerContext, user_id: Uuid, seconds: i64) {
    const SQL: &str =
        "UPDATE product_update_consent_events SET occurred_at = $1 WHERE CAST(user_id AS TEXT) = $2";
    let then = Timestamp::now()
        .checked_sub(Elapsed::seconds(seconds))
        .unwrap();
    macro_rules! run {
        ($pool:expr) => {{
            sqlx::query(SQL)
                .bind(then)
                .bind(user_id.to_string())
                .execute($pool)
                .await
                .unwrap();
        }};
    }
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => run!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => run!(db.pool()),
    }
}

/// A topic opt-out processed late carries the time the person acted on its
/// receipt, not the time it was processed, so an unsubscribe from everything
/// they made after it, processed after it, still turns the email off.
#[tokio::test]
async fn a_late_opt_out_never_blocks_the_unsubscribe_made_after_it() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let ugo = reader(&resources, "ugo@topics.test").await;
    choose(&router, &ugo, "weekly").await;
    backdate_receipts(&resources, ugo.id, 300).await;

    // Both made minutes ago, during an outage, and delivered only now.
    deliver(
        &router,
        &topics_updated(&ugo.email, "opt_out", &seconds_ago(200)),
    )
    .await;
    deliver(&router, &unsubscribed(&ugo.email, &seconds_ago(100))).await;

    assert_eq!(
        frequency_of(&resources, ugo.id).await,
        ProductUpdateEmailFrequency::Off,
        "bug: a narrowing processed late blocked the unsubscribe made after it"
    );
    assert_eq!(
        receipt_sources(&resources, ugo.id).await,
        [
            owned("weekly", "settings", "web"),
            owned("launches", "unsubscribe_link", "email"),
            owned("off", "unsubscribe_link", "email")
        ],
        "bug: the two narrowings were not both recorded"
    );
    let opted_out_at = receipt_times(&resources, ugo.id).await[1];
    let processed = Timestamp::now().checked_sub(Elapsed::seconds(150)).unwrap();
    assert!(
        opted_out_at < processed,
        "bug: the opt-out's receipt carries the time it was processed ({opted_out_at:?}), not the time the person acted"
    );
}

/// When each receipt of `user_id` says the choice was made, oldest first.
async fn receipt_times(resources: &ServerContext, user_id: Uuid) -> Vec<Timestamp> {
    use sqlx::Row;
    const SQL: &str = "SELECT occurred_at FROM product_update_consent_events \
                       WHERE CAST(user_id AS TEXT) = $1 ORDER BY id";
    macro_rules! read {
        ($pool:expr) => {
            sqlx::query(SQL)
                .bind(user_id.to_string())
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| row.get("occurred_at"))
                .collect()
        };
    }
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => read!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => read!(db.pool()),
    }
}

/// A sync whose every write is overtaken by a change of the choice gives up
/// on the narrowest state: no contact, and a failure the repair writes
/// again. It never leaves a contact following a choice no longer stored.
#[tokio::test]
async fn a_sync_that_never_settles_leaves_no_contact_and_fails() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let repos = Arc::clone(&resources.common.repos);
    let vic = reader(&resources, "vic@topics.test").await;
    choose(&router, &vic, "weekly").await;
    let tenant = repos.tenants.first_for_user(vic.id).await.unwrap().unwrap();
    resend.clear();

    let held: Vec<_> = (0..3).map(|_| resend.pause_next_create()).collect();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let syncing = {
        let repos = Arc::clone(&repos);
        tokio::spawn(async move { contacts.sync(&repos, vic.id).await })
    };
    for ((arrived, release), next) in held.into_iter().zip(["launches", "weekly", "launches"]) {
        reached(arrived).await;
        repos
            .product_updates
            .set(
                vic.id,
                tenant,
                ProductUpdateEmailFrequency::parse(next).unwrap(),
                ProductUpdateConsentSource::Settings,
                ProductUpdateSurface::Web,
                "fr",
            )
            .await
            .unwrap();
        release.send(()).unwrap();
    }
    let result = syncing.await.unwrap();

    assert!(
        result.is_err(),
        "bug: a sync that never settled reported success: {result:?}"
    );
    let calls = resend.calls();
    let last = calls.last().expect("the sync called Resend");
    assert!(
        last.method == "DELETE" && last.path.ends_with(&vic.email),
        "bug: a sync that never settled left a contact behind: {calls:?}"
    );
}

/// An unsubscribe from everything delivered after a topic opt-out the person
/// made later still turns the email off: a narrowing never outranks another
/// narrowing, only a choice the person made.
#[tokio::test]
async fn an_unsubscribe_delivered_after_a_later_opt_out_still_applies() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let wes = reader(&resources, "wes@topics.test").await;
    choose(&router, &wes, "weekly").await;
    backdate_receipts(&resources, wes.id, 300).await;

    // Unsubscribed 200 s ago, opted out of the topic 100 s ago; the
    // unsubscribe's first delivery failed, so it arrives second.
    deliver(
        &router,
        &topics_updated(&wes.email, "opt_out", &seconds_ago(100)),
    )
    .await;
    deliver(&router, &unsubscribed(&wes.email, &seconds_ago(200))).await;

    assert_eq!(
        frequency_of(&resources, wes.id).await,
        ProductUpdateEmailFrequency::Off,
        "bug: a later topic opt-out blocked the unsubscribe from everything"
    );
    assert_eq!(
        resend.calls().last().map(|call| call.method.clone()),
        Some("DELETE".to_owned()),
        "bug: the contact of a person who unsubscribed from everything was kept"
    );
}

/// The mailer refuses to send without the webhook secret: every unsubscribe
/// Resend reports would be refused, and the next sync undo it.
#[tokio::test]
async fn whats_new_is_not_sent_without_the_webhook_secret() {
    let resend = Resend::start().await;
    let mut config = email_config(&resend);
    config.webhooks.resend_secret = None;
    let refused = WhatsNewMailer::from_config(&config)
        .err()
        .map(|e| e.to_string());
    assert!(
        refused
            .as_deref()
            .is_some_and(|message| message.contains("RESEND_WEBHOOK_SECRET")),
        "bug: What's New could be sent with no webhook secret: {refused:?}"
    );
}

/// A sync that fails after writing a contact the choice has since moved away
/// from removes that contact: a failure never leaves Resend holding a wider
/// subscription than the stored choice.
#[tokio::test]
async fn a_sync_that_fails_after_a_stale_write_removes_the_contact() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let repos = Arc::clone(&resources.common.repos);
    let ida = reader(&resources, "ida@topics.test").await;
    choose(&router, &ida, "weekly").await;
    let tenant = repos.tenants.first_for_user(ida.id).await.unwrap().unwrap();
    resend.clear();

    let (arrived, release) = resend.pause_next_create();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let syncing = {
        let repos = Arc::clone(&repos);
        tokio::spawn(async move { contacts.sync(&repos, ida.id).await })
    };
    reached(arrived).await;
    // Turned off while the weekly contact is written; the sync's delete
    // that follows it is refused.
    repos
        .product_updates
        .set(
            ida.id,
            tenant,
            ProductUpdateEmailFrequency::Off,
            ProductUpdateConsentSource::Settings,
            ProductUpdateSurface::Web,
            "fr",
        )
        .await
        .unwrap();
    resend.refuse_next_delete();
    release.send(()).unwrap();
    let result = syncing.await.unwrap();

    assert!(
        result.is_err(),
        "the refused delete fails the sync: {result:?}"
    );
    let calls = resend.calls();
    let created = calls
        .iter()
        .position(|call| call.method == "POST" && call.path == "/contacts")
        .expect("the sync created the contact");
    let deletes_after = calls[created..]
        .iter()
        .filter(|call| call.method == "DELETE" && call.path.ends_with(&ida.email))
        .count();
    assert_eq!(
        deletes_after,
        2,
        "bug: a failed sync left the weekly contact of a person who turned the email off: {calls:?}"
    );
}

/// A create that failed may have landed all the same, so the sync removes
/// the address after it: Resend never keeps a contact no write vouches for.
/// A sync whose every create is refused fails on that removal.
#[tokio::test]
async fn a_failed_create_removes_the_contact_it_may_have_made() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let jo = reader(&resources, "jo@topics.test").await;
    choose(&router, &jo, "weekly").await;
    resend.clear();

    // One refusal for each of the sync's three writes.
    for _ in 0..3 {
        resend.fail_next_create();
    }
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let result = contacts.sync(&resources.common.repos, jo.id).await;

    let error = result.expect_err("the refused creates fail the sync");
    assert!(
        error.to_string().contains("could not create the contact"),
        "bug: the sync failed for another reason than the refused creates: {error}"
    );
    assert_eq!(
        resend.calls_to("POST", "/contacts").len(),
        3,
        "bug: the sync gave up before its last write"
    );
    let calls = resend.calls();
    let created = calls
        .iter()
        .rposition(|call| call.method == "POST" && call.path == "/contacts")
        .expect("the sync tried to create the contact");
    assert!(
        calls[created + 1..]
            .iter()
            .any(|call| call.method == "DELETE" && call.path.ends_with(&jo.email)),
        "bug: a create that may have landed was left at Resend: {calls:?}"
    );
}

/// The removal after a refused create is by address, so it also takes a
/// contact another sync for the same person had just written. The sync
/// whose create was refused therefore writes the contact again: a reader
/// is never left without one while every sync reports success.
#[tokio::test]
async fn a_refused_create_is_written_again() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let kim = reader(&resources, "kim@topics.test").await;
    choose(&router, &kim, "weekly").await;
    resend.clear();

    resend.fail_next_create();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let result = contacts.sync(&resources.common.repos, kim.id).await;

    assert!(
        matches!(result, Ok(ContactSync::Subscribed { .. })),
        "bug: a sync gave up after one refused create: {result:?}"
    );
    let calls = resend.calls();
    let creates: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.method == "POST" && call.path == "/contacts")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(
        creates.len(),
        2,
        "bug: the refused create was not written again: {calls:?}"
    );
    assert!(
        calls[creates[0] + 1..creates[1]]
            .iter()
            .any(|call| call.method == "DELETE" && call.path.ends_with(&kim.email)),
        "bug: the refused create was not removed before it was written again: {calls:?}"
    );
    assert_eq!(
        creates[1],
        calls.len() - 1,
        "bug: something after the second create left the reader with no contact: {calls:?}"
    );
}

/// The repair deletes a contact in a language segment that no account owns,
/// left by an account deletion whose Resend delete failed. A contact whose
/// account exists, whatever the case of its address, is kept in line with
/// that account's choice instead, and each account is written once
/// (carnet#2054).
#[tokio::test]
async fn the_repair_deletes_a_contact_no_account_owns() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    let ana = reader(&resources, "ana@sweep.test").await;
    choose(&router, &ana, "weekly").await;
    let bob = reader(&resources, "bob@sweep.test").await;
    resend.clear();
    resend.hold_contact("seg_fr", "ghost@sweep.test");
    resend.hold_contact("seg_en", "ANA@sweep.test");
    resend.hold_contact("seg_fr", "bob@sweep.test");
    resend.hold_contact("seg_other", "elsewhere@sweep.test");

    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let repair = contacts.repair(&resources.common.repos).await.unwrap();

    assert_eq!(
        (repair.orphans_removed, repair.failed),
        (1, 0),
        "bug: the repair did not delete exactly the contact no account owns: {repair:?}"
    );
    assert_eq!(
        (repair.subscribed, repair.removed),
        (1, 1),
        "bug: an account a listed contact names was not synced, or was synced twice: {repair:?}"
    );
    let deleted: Vec<String> = resend
        .calls_to("DELETE", "/contacts/")
        .into_iter()
        .map(|call| call.path)
        .collect();
    assert!(
        deleted
            .iter()
            .any(|path| path.ends_with("ghost@sweep.test")),
        "bug: the contact of a deleted account was left at Resend: {deleted:?}"
    );
    assert!(
        deleted.iter().any(|path| path.ends_with(&bob.email)),
        "bug: the contact of an account whose email is off was left at Resend: {deleted:?}"
    );
    assert_eq!(
        deleted
            .iter()
            .filter(|path| path.to_lowercase().ends_with(&ana.email))
            .count(),
        1,
        "bug: a reader's contact was deleted again, taken for an orphan because of its case: {deleted:?}"
    );
    assert!(
        !deleted
            .iter()
            .any(|path| path.ends_with("elsewhere@sweep.test")),
        "bug: the repair deleted a contact outside What's New's segments: {deleted:?}"
    );
    assert_eq!(
        resend.calls_to("POST", "/contacts").len(),
        1,
        "bug: the weekly reader's contact was written more than once"
    );
}

/// A segment Resend will not list is counted as a failure, so the repair
/// script exits 1, and the other segment is still swept.
#[tokio::test]
async fn a_segment_resend_will_not_list_fails_the_repair() {
    let resend = Resend::start().await;
    let mut config = email_config(&resend);
    config
        .product_updates_email
        .segments
        .insert("de".to_owned(), "seg_refused".to_owned());
    let resources = create_test_server_resources_with_config(config)
        .await
        .unwrap();
    resend.refuse_next_list();
    resend.hold_contact("seg_fr", "ghost@sweep.test");

    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let repair = contacts.repair(&resources.common.repos).await.unwrap();

    assert_eq!(
        (repair.failed, repair.orphans_removed),
        (1, 1),
        "bug: a segment that could not be read went unreported, or stopped the sweep: {repair:?}"
    );
}

/// An orphan delete Resend refuses is counted as a failure: the deleted
/// person's contact is still at Resend, so the repair script exits 1.
#[tokio::test]
async fn a_refused_orphan_delete_fails_the_repair() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    resend.hold_contact("seg_fr", "ghost@sweep.test");
    resend.refuse_next_delete();

    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let repair = contacts.repair(&resources.common.repos).await.unwrap();

    assert_eq!(
        (repair.failed, repair.orphans_removed),
        (1, 0),
        "bug: an orphan Resend kept was not reported as a failure: {repair:?}"
    );
}

/// An orphan is deleted by its address as Resend lists it, capitals kept:
/// a delete by another spelling may match no contact and still pass for one.
#[tokio::test]
async fn an_orphan_is_deleted_by_the_address_resend_holds() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    resend.hold_contact("seg_fr", "Ghost@Sweep.test");

    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let repair = contacts.repair(&resources.common.repos).await.unwrap();

    assert_eq!(
        (repair.orphans_removed, repair.failed),
        (1, 0),
        "bug: the orphan was not deleted: {repair:?}"
    );
    let deleted: Vec<String> = resend
        .calls_to("DELETE", "/contacts/")
        .into_iter()
        .map(|call| call.path)
        .collect();
    assert!(
        deleted
            .iter()
            .any(|path| path.ends_with("Ghost@Sweep.test")),
        "bug: the orphan was deleted under another spelling than Resend holds: {deleted:?}"
    );
}

/// An account signed up with an orphan's address while the repair deleted
/// that contact is synced right after: its own contact, written in that
/// window, is never left deleted.
#[tokio::test]
async fn an_account_that_appears_during_an_orphan_delete_keeps_its_contact() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let router = WhatsNewRoutes::routes(Arc::clone(&resources));
    resend.hold_contact("seg_fr", "late@sweep.test");
    let (arrived, release) = resend.pause_next_delete();

    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    let repairing = {
        let repos = Arc::clone(&resources.common.repos);
        tokio::spawn(async move { contacts.repair(&repos).await })
    };
    reached(arrived).await;
    let late = reader(&resources, "late@sweep.test").await;
    choose(&router, &late, "weekly").await;
    resend.clear();
    release.send(()).unwrap();
    let repair = repairing.await.unwrap().unwrap();

    assert_eq!(
        (repair.orphans_removed, repair.subscribed, repair.failed),
        (1, 1, 0),
        "bug: the account that appeared during the delete was not synced: {repair:?}"
    );
    let calls = resend.calls();
    let last = calls.last().expect("the repair called Resend");
    assert!(
        last.method == "POST" && last.path == "/contacts",
        "bug: the new account's contact was left deleted: {calls:?}"
    );
}

// ============================================================================
// The Terms hold (carnet#1081)
// ============================================================================

/// `athlete`'s weekly What's New choice, stored as the settings screen
/// stores it: a blocking account's session is refused on that screen, so
/// the choice is written beneath it.
async fn weekly_in_store(resources: &ServerContext, athlete: &Athlete) {
    let repos = &resources.common.repos;
    repos
        .feature_flags
        .set_user_override(athlete.user.id, FeatureKey::WhatsNew, true, None)
        .await
        .unwrap();
    repos
        .product_updates
        .set(
            athlete.user.id,
            athlete.tenant_id,
            ProductUpdateEmailFrequency::parse("weekly").unwrap(),
            ProductUpdateConsentSource::Settings,
            ProductUpdateSurface::Web,
            "fr",
        )
        .await
        .unwrap();
}

/// A blocking account that chose the weekly email has no contact: the
/// broadcast is a proactive send. Accepting the Terms on the accept screen
/// writes its contact at once.
#[tokio::test]
async fn a_blocking_account_has_no_contact_until_it_accepts() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let held = owing_athlete(&resources, "contact-held").await;
    weekly_in_store(&resources, &held).await;
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();

    resend.clear();
    let synced = contacts
        .sync(&resources.common.repos, held.user.id)
        .await
        .unwrap();
    assert!(
        matches!(synced, ContactSync::Removed | ContactSync::NotHeld),
        "bug: a blocking account was synced as a reader: {synced:?}"
    );
    assert!(
        resend.calls_to("POST", "/contacts").is_empty(),
        "bug: a blocking account's contact was written: {:?}",
        resend.calls()
    );

    resend.clear();
    let mut accepted = current_box();
    accepted["surface"] = json!("web");
    let response = AxumTestRequest::post("/api/user/legal-acceptance")
        .header("authorization", &bearer(&resources, &held.user).await)
        .json(&accepted)
        .send(auth_routes(&resources))
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    let created = resend.calls_to("POST", "/contacts");
    assert_eq!(
        created.len(),
        1,
        "bug: accepting the Terms did not write the contact: {:?}",
        resend.calls()
    );
    assert_eq!(
        created[0].body["email"],
        json!(held.user.email),
        "bug: another contact was written: {}",
        created[0].body
    );
}

/// An account created before the gate that owes the Terms, and a new one
/// that accepted them, keep their contact.
#[tokio::test]
async fn an_existing_owing_account_and_an_accepting_one_keep_their_contact() {
    let resend = Resend::start().await;
    let resources = create_test_server_resources_with_config(email_config(&resend))
        .await
        .unwrap();
    let contacts = ProductUpdateContacts::from_config(&resources.common.config).unwrap();
    for (label, athlete) in [
        (
            "an existing account that owes the Terms",
            existing_owing_athlete(&resources, "contact-existing").await,
        ),
        (
            "a new account that accepted",
            accepting_athlete(&resources, "contact-accepted").await,
        ),
    ] {
        weekly_in_store(&resources, &athlete).await;
        let synced = contacts
            .sync(&resources.common.repos, athlete.user.id)
            .await
            .unwrap();
        assert!(
            matches!(synced, ContactSync::Subscribed { .. }),
            "bug: {label} lost its contact: {synced:?}"
        );
    }
}
