// ABOUTME: carnet#1617 — a provider sign-in run in the athlete's own browser hands Dravr its cookies
// ABOUTME: Pins the catalogue from the service, the domain check, the read that proves the session, and its storage,
// ABOUTME: which settles the athlete's earlier sign-in refusals so their follow-up pages no one
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Dravr extension (or the app's `WebView`) signs the athlete in to the
//! provider in their own browser and posts that provider's cookies to
//! `POST /api/providers/browser-signin/{target}`. These tests run the
//! platform's real routes against a loopback stand-in of the session-read service
//! (a test double, per the repo's mock rule), on a thread of its own so it
//! outlives each test's runtime.

use crate::common;
use crate::helpers;

use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use common::{create_test_user_with_email, generate_test_token};
use dravr_barrage::record_log::entry::{EntryKind, LogEntry};
use dravr_barrage::{LiveSource, Scope, SourceKey};
use dravr_tronc::dates::Timestamp;
use helpers::axum_test::AxumTestRequest;
use helpers::hosted_signin::{connect_session, hosted_signin_session};
use helpers::impersonation::{assert_refusal_audited, assert_support_refused, impersonation_of};
use pierre_cache::{CacheKey, CacheResource};
use pierre_core::constants::oauth::providers::provider_terms_version;
use pierre_core::constants::oauth_providers::SCIOTTE_GARMIN;
use pierre_core::models::TenantId;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_middleware::provider_link_token::{
    mint_connect_link_token, mint_link_token, MintProviderLinkTokenArgs,
};
use pierre_routes_auth::sign_in_follow_up::{self, FollowUp, FollowUpVerdict};
use pierre_routes_auth::AuthRoutes;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::runtime::Builder;
use uuid::Uuid;

/// The cookie value the stand-in reads as a session Garmin accepts.
const SIGNED_IN: &str = "signed-in";

/// The prefix of a cookie value whose read the stand-in fails as a fault of
/// its own, not a refusal by the provider.
const FAULT: &str = "fault-";

/// What the stand-in saw: every imported session's cookie names and values,
/// and every session id the platform dropped.
#[derive(Default)]
struct Seen {
    imports: Mutex<Vec<Value>>,
    deletes: Mutex<Vec<String>>,
}

static READER: OnceLock<(Arc<Seen>, String)> = OnceLock::new();

fn reader() -> &'static (Arc<Seen>, String) {
    READER.get_or_init(|| {
        let seen = Arc::new(Seen::default());
        let (sender, receiver) = mpsc::channel();
        let state = Arc::clone(&seen);
        thread::spawn(move || {
            let runtime = Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                sender
                    .send(format!("http://{}", listener.local_addr().unwrap()))
                    .unwrap();
                axum::serve(listener, stand_in(state)).await.unwrap();
            });
        });
        (seen, receiver.recv().unwrap())
    })
}

fn stand_in(seen: Arc<Seen>) -> Router {
    Router::new()
        .route("/providers/browser-signin", get(catalogue))
        .route("/auth/import-session", post(import))
        .route("/api/athlete", get(athlete))
        .route("/auth/sessions/{id}", delete(drop_session))
        .with_state(seen)
}

async fn catalogue() -> Json<Value> {
    Json(json!({
        "providers": [{
            "provider": "garmin",
            "login_url": "https://sso.garmin.com/portal/sso/en-US/sign-in",
            "success_patterns": ["/app", "/modern"],
            "cookie_domain": "garmin.com",
            "remember_cookie": "CASRMC"
        }]
    }))
}

async fn import(State(seen): State<Arc<Seen>>, Json(body): Json<Value>) -> Json<Value> {
    seen.imports.lock().unwrap().push(body.clone());
    Json(json!({
        "status": "imported",
        "session_id": body["session"]["session_id"],
        "provider": body["provider"]
    }))
}

async fn drop_session(State(seen): State<Arc<Seen>>, Path(id): Path<String>) -> Json<Value> {
    seen.deletes.lock().unwrap().push(id.clone());
    Json(json!({ "status": "removed", "session_id": id }))
}

/// The athlete's profile for a session holding the signed-in cookie; a 401
/// as the service answers a session the provider refused, for any other.
async fn athlete(State(seen): State<Arc<Seen>>, headers: HeaderMap) -> Response {
    let session_id = headers
        .get("x-session-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let accepted = seen.imports.lock().unwrap().iter().any(|import| {
        import["session"]["session_id"] == session_id
            && import["session"]["cookies"]
                .as_array()
                .is_some_and(|cookies| cookies.iter().any(|c| c["value"] == SIGNED_IN))
    });
    let faulted = seen.imports.lock().unwrap().iter().any(|import| {
        import["session"]["session_id"] == session_id
            && import["session"]["cookies"]
                .as_array()
                .is_some_and(|cookies| {
                    cookies
                        .iter()
                        .any(|c| c["value"].as_str().is_some_and(|v| v.starts_with(FAULT)))
                })
    });
    if faulted {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": "the read service failed" })),
        )
            .into_response();
    }
    if accepted {
        Json(json!({ "id": "900101", "display_name": "Alex Athlete" })).into_response()
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "session_expired", "message": "the provider refused the session" })),
        )
            .into_response()
    }
}

/// One athlete, signed in to Dravr, who accepted Garmin's exposure notice.
struct Athlete {
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant_id: TenantId,
    bearer: String,
}

impl Athlete {
    async fn new() -> Self {
        let resources = common::create_test_server_resources_with_config(
            common::test_server_config_with_sciotte_usr_pwd_garmin(&reader().1),
        )
        .await
        .unwrap();
        let (user_id, user) = create_test_user_with_email(
            &resources.agent.database,
            &format!("athlete-{}@example.com", Uuid::new_v4()),
        )
        .await
        .unwrap();
        if let Some(version) = provider_terms_version(SCIOTTE_GARMIN) {
            resources
                .common
                .repos
                .users
                .record_provider_terms(user_id, SCIOTTE_GARMIN, version)
                .await
                .unwrap();
        }
        let tenant_id = resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()
            .first()
            .expect("user has a tenant")
            .id;
        let bearer = format!("Bearer {}", generate_test_token(&resources, &user).await);
        Self {
            resources,
            user_id,
            tenant_id,
            bearer,
        }
    }

    async fn catalogue(&self) -> (u16, Value) {
        let resp = AxumTestRequest::get("/api/providers/browser-signin")
            .header("authorization", &self.bearer)
            .send(AuthRoutes::routes(self.resources.auth_routes_context()))
            .await;
        (resp.status(), resp.json())
    }

    async fn hand_over(&self, target: &str, cookies: &Value) -> (u16, Value) {
        let resp = AxumTestRequest::post(&format!("/api/providers/browser-signin/{target}"))
            .header("authorization", &self.bearer)
            .json(&json!({ "cookies": cookies }))
            .send(AuthRoutes::routes(self.resources.auth_routes_context()))
            .await;
        (resp.status(), resp.json())
    }

    async fn holds_garmin_session(&self) -> bool {
        self.resources
            .common
            .repos
            .oauth_tokens
            .get_token(self.user_id, self.tenant_id, SCIOTTE_GARMIN)
            .await
            .unwrap()
            .is_some()
    }

    /// The `connect` entries in the athlete's log.
    async fn connect_entries(&self) -> Vec<LogEntry> {
        self.resources
            .common
            .activity_records
            .log_entries(&Scope::new(self.tenant_id.as_uuid(), self.user_id), 0, 10)
            .await
            .unwrap()
            .into_iter()
            .filter(|entry| entry.kind == EntryKind::Connect)
            .collect()
    }
}

/// The cookies a browser holds once signed in to Garmin, the session cookie's
/// value being `session`.
fn garmin_cookies(session: &str) -> Value {
    json!([
        { "name": "CASTGC", "value": "tgc", "domain": "sso.garmin.com", "path": "/", "secure": true, "http_only": true },
        { "name": "CASRMC", "value": "rmc", "domain": "sso.garmin.com", "path": "/", "secure": true, "http_only": true, "expires": 1_830_000_000.0 },
        { "name": "GARMIN-SSO", "value": "1", "domain": ".garmin.com", "path": "/", "secure": true, "http_only": false },
        { "name": "SESSIONID", "value": session, "domain": "connect.garmin.com", "path": "/", "secure": true, "http_only": true, "expires": 1_800_000_000.0 }
    ])
}

/// The session ids of the imports the stand-in saw for a session holding
/// `value`.
fn imports_holding(value: &str) -> Vec<String> {
    reader()
        .0
        .imports
        .lock()
        .unwrap()
        .iter()
        .filter(|import| {
            import["session"]["cookies"]
                .as_array()
                .is_some_and(|cookies| cookies.iter().any(|c| c["value"] == value))
        })
        .filter_map(|import| import["session"]["session_id"].as_str().map(str::to_owned))
        .collect()
}

/// Whether the platform dropped the stand-in's copy of `session_id`.
fn dropped(session_id: &str) -> bool {
    reader()
        .0
        .deletes
        .lock()
        .unwrap()
        .iter()
        .any(|id| id == session_id)
}

#[tokio::test]
async fn the_catalogue_is_sciottes_own() {
    let athlete = Athlete::new().await;
    let (status, body) = athlete.catalogue().await;
    assert_eq!(
        status, 200,
        "bug: the catalogue was answered {status}: {body}"
    );
    assert_eq!(
        body["providers"][0]["provider"], "garmin",
        "bug: the catalogue is not the service's: {body}"
    );
    assert_eq!(
        body["providers"][0]["cookie_domain"], "garmin.com",
        "bug: the catalogue is not the service's: {body}"
    );
    assert_eq!(
        body["providers"][0]["remember_cookie"], "CASRMC",
        "bug: no client can say which box to tick before the sign-in: {body}"
    );
    // Pinned as literals: the store listings every client opens (carnet#1617).
    assert_eq!(
        body["extension_store_urls"],
        json!({
            "chrome": "https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm",
            "firefox": "https://addons.mozilla.org/firefox/addon/dravr-sign-in/",
            "edge": "https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm",
        }),
        "bug: the catalogue does not say where the extension installs from: {body}"
    );
}

#[tokio::test]
async fn a_browser_signed_in_to_garmin_connects_it() {
    let athlete = Athlete::new().await;
    let (status, body) = athlete
        .hand_over("garmin", &garmin_cookies(SIGNED_IN))
        .await;

    assert_eq!(
        status, 200,
        "bug: a signed-in hand-over was answered {status}: {body}"
    );
    assert_eq!(
        body["status"], "connected",
        "bug: a signed-in hand-over did not connect: {body}"
    );
    assert_eq!(
        body["provider"], SCIOTTE_GARMIN,
        "bug: the hand-over connected the wrong provider: {body}"
    );
    assert!(
        athlete.holds_garmin_session().await,
        "bug: a session the provider accepted was not stored"
    );
    let imported = imports_holding(SIGNED_IN);
    assert!(
        !imported.is_empty(),
        "bug: the accepted session never reached the service"
    );
    assert!(
        imported.iter().all(|id| !dropped(id)),
        "bug: the session the stored connection reads through was dropped"
    );
    let connects = athlete.connect_entries().await;
    let [connect] = connects.as_slice() else {
        panic!("bug: the connect was not logged exactly once: {connects:?}");
    };
    assert_eq!(
        connect.source,
        SourceKey::Live(LiveSource::SciotteGarmin),
        "bug: the connect was logged under the wrong source"
    );
}

/// A password the credential sign-in refused, then a browser hand-over that
/// connected: the stored session settles the refusal, so its follow-up finds
/// nothing to follow and cannot page ops if the athlete disconnects first.
#[tokio::test]
async fn a_browser_connect_settles_the_refusals_before_it() {
    let athlete = Athlete::new().await;
    let cache = &athlete.resources.common.cache;
    let key = |resource| {
        CacheKey::new(
            athlete.tenant_id,
            athlete.user_id,
            "garmin".to_owned(),
            resource,
        )
    };
    let refused_at_ms = Timestamp::now().epoch_millis();
    let window = Duration::from_secs(3600);
    cache
        .set(
            &key(CacheResource::SignInLastRefusal),
            &json!({
                "refused_at_ms": refused_at_ms,
                "reason": "Invalid password",
                "method_used": "email",
                "account": "a***@example.com",
                "refusals": 1
            }),
            window,
        )
        .await
        .unwrap();
    cache
        .set(&key(CacheResource::SignInRefusals), &1_u64, window)
        .await
        .unwrap();

    let (status, body) = athlete
        .hand_over("garmin", &garmin_cookies(SIGNED_IN))
        .await;
    assert_eq!(
        body["status"], "connected",
        "bug: a signed-in hand-over did not connect ({status}): {body}"
    );
    let last: Option<Value> = cache
        .get(&key(CacheResource::SignInLastRefusal))
        .await
        .unwrap();
    let count: Option<u64> = cache
        .get(&key(CacheResource::SignInRefusals))
        .await
        .unwrap();
    assert!(
        last.is_none() && count.is_none(),
        "bug: a browser connect left the refusal window open for its follow-up: {last:?} {count:?}"
    );
    let follow_up = FollowUp {
        tenant_id: athlete.tenant_id.as_uuid(),
        user_id: athlete.user_id,
        backend: SCIOTTE_GARMIN.to_owned(),
        refused_at_ms,
    };
    let verdict = sign_in_follow_up::check(
        cache,
        &athlete.resources.common.repos,
        &follow_up,
        Timestamp::now(),
    )
    .await
    .unwrap();
    assert_eq!(
        verdict,
        FollowUpVerdict::Superseded,
        "bug: the follow-up of a refusal a browser connect settled still acted"
    );
}

#[tokio::test]
async fn a_session_the_provider_refuses_is_never_stored() {
    let athlete = Athlete::new().await;
    let refused = format!("expired-{}", Uuid::new_v4());
    let (status, body) = athlete.hand_over("garmin", &garmin_cookies(&refused)).await;

    // A 400, never a 401: a 401 tells the app the athlete's own Dravr
    // session failed, and it re-authenticates or signs them out.
    assert_eq!(
        status, 400,
        "bug: a refused provider session was answered {status}: {body}"
    );
    let imported = imports_holding(&refused);
    assert_eq!(
        imported.len(),
        1,
        "bug: the session was not tried exactly once"
    );
    assert!(
        dropped(&imported[0]),
        "bug: the refused session was left on the read service"
    );
    assert!(
        !athlete.holds_garmin_session().await,
        "bug: a session the provider refused was stored"
    );
    assert!(
        athlete.connect_entries().await.is_empty(),
        "bug: a refused session was logged as a connect"
    );
}

/// A session Garmin would accept now but never renew: refused with the reason
/// the sign-in UIs word, before it reaches the read service (carnet#2065).
#[tokio::test]
async fn a_session_garmin_was_not_asked_to_remember_is_refused_before_any_import() {
    let athlete = Athlete::new().await;
    let marker = format!("unticked-{}", Uuid::new_v4());
    let mut cookies = garmin_cookies(&marker);
    cookies
        .as_array_mut()
        .unwrap()
        .retain(|cookie| cookie["name"] != "CASRMC");
    let (status, body) = athlete.hand_over("garmin", &cookies).await;

    assert_eq!(
        status, 400,
        "bug: a session that dies within hours was answered {status}: {body}"
    );
    assert_eq!(
        body["details"]["reason"], "sign_in_not_remembered",
        "bug: no sign-in UI can tell the athlete to tick the box: {body}"
    );
    assert!(
        imports_holding(&marker).is_empty(),
        "bug: a session refused for its cookies reached the read service"
    );
    assert!(
        !athlete.holds_garmin_session().await,
        "bug: a session that cannot be renewed was stored"
    );
}

#[tokio::test]
async fn a_read_service_fault_is_not_called_a_refusal() {
    let athlete = Athlete::new().await;
    let faulted = format!("{FAULT}{}", Uuid::new_v4());
    let (status, body) = athlete.hand_over("garmin", &garmin_cookies(&faulted)).await;

    assert!(
        status >= 500,
        "bug: a read-service fault was answered {status} as if the provider refused: {body}"
    );
    let imported = imports_holding(&faulted);
    assert_eq!(
        imported.len(),
        1,
        "bug: the session was not tried exactly once"
    );
    assert!(
        dropped(&imported[0]),
        "bug: the session whose read failed was left on the read service"
    );
    assert!(
        !athlete.holds_garmin_session().await,
        "bug: a session whose read failed was stored"
    );
}

#[tokio::test]
async fn a_cookie_of_another_site_refuses_the_hand_over_before_any_import() {
    let athlete = Athlete::new().await;
    let marker = format!("foreign-{}", Uuid::new_v4());
    let mut cookies = garmin_cookies(&marker);
    cookies.as_array_mut().unwrap().push(json!({
        "name": "SID", "value": "google", "domain": ".google.com", "path": "/", "secure": true, "http_only": true
    }));
    let (status, body) = athlete.hand_over("garmin", &cookies).await;

    assert_eq!(
        status, 400,
        "bug: a foreign cookie was answered {status}: {body}"
    );
    assert!(
        imports_holding(&marker).is_empty(),
        "bug: a foreign cookie reached the service"
    );
    assert!(
        !athlete.holds_garmin_session().await,
        "bug: a hand-over carrying a foreign cookie was stored"
    );
}

#[tokio::test]
async fn a_provider_with_no_browser_sign_in_is_refused() {
    let athlete = Athlete::new().await;
    let (status, body) = athlete.hand_over("whoop", &garmin_cookies(SIGNED_IN)).await;
    assert_eq!(
        status, 400,
        "bug: a provider with no browser sign-in was answered {status}: {body}"
    );
}

impl Athlete {
    /// The same athlete, calling with `bearer`: a hosted page's session, or a
    /// link-token.
    fn calling_with(self, bearer: &str) -> Self {
        Self {
            bearer: format!("Bearer {bearer}"),
            ..self
        }
    }

    /// The hosted sign-in session a chat link for `target` opens with, for
    /// this athlete.
    fn signin_session(&self, target: &str) -> String {
        hosted_signin_session(
            &MintProviderLinkTokenArgs {
                user_id: self.user_id,
                tenant_id: self.tenant_id.as_uuid(),
                provider: "sciotte",
                target,
                channel: "telegram",
                channel_thread: None,
            },
            &self.resources.auth.admin_jwt_secret,
        )
    }
}

/// The hosted sign-in offers the extension after a failed sign-in
/// (carnet#1617): its session reads the catalogue and hands over the session
/// of the provider its link was minted for, stored under the athlete the
/// session names.
#[tokio::test]
async fn a_hosted_sign_in_session_hands_over_its_providers_session() {
    let athlete = Athlete::new().await;
    let session = athlete.signin_session("garmin");
    let hosted = athlete.calling_with(&session);

    let (status, body) = hosted.catalogue().await;
    assert_eq!(
        status, 200,
        "bug: the hosted sign-in cannot read the catalogue, answered {status}: {body}"
    );
    assert_eq!(
        body["providers"][0]["provider"], "garmin",
        "bug: the hosted sign-in reads another catalogue: {body}"
    );
    let (status, body) = hosted.hand_over("garmin", &garmin_cookies(SIGNED_IN)).await;
    assert_eq!(
        status, 200,
        "bug: the hosted sign-in's hand-over was answered {status}: {body}"
    );
    assert_eq!(
        body["status"], "connected",
        "bug: the hosted sign-in's hand-over did not connect: {body}"
    );
    assert!(
        hosted.holds_garmin_session().await,
        "bug: the hosted sign-in's hand-over was not stored under its athlete"
    );
}

/// A link minted for one provider signs in only to it: its session hands
/// over no other provider's session, before anything reaches the service.
#[tokio::test]
async fn a_hosted_sign_in_session_hands_over_no_other_providers_session() {
    let athlete = Athlete::new().await;
    let session = athlete.signin_session("strava");
    let hosted = athlete.calling_with(&session);
    let marker = format!("other-provider-{}", Uuid::new_v4());

    let (status, body) = hosted.hand_over("garmin", &garmin_cookies(&marker)).await;
    assert_eq!(
        status, 403,
        "bug: a Strava link handed over a Garmin session, answered {status}: {body}"
    );
    assert!(
        imports_holding(&marker).is_empty(),
        "bug: another provider's hand-over reached the service"
    );
    assert!(
        !hosted.holds_garmin_session().await,
        "bug: another provider's hand-over was stored"
    );
}

/// The connect picker leaves the provider to the athlete: its session hands
/// over the one picked.
#[tokio::test]
async fn a_connect_session_hands_over_the_provider_the_picker_chose() {
    let athlete = Athlete::new().await;
    let secret = athlete.resources.auth.admin_jwt_secret.to_string();
    let link = mint_connect_link_token(
        athlete.user_id,
        athlete.tenant_id.as_uuid(),
        "telegram",
        None,
        &secret,
    )
    .unwrap();
    let picker = athlete.calling_with(&connect_session(&link, &secret));

    let (status, body) = picker.catalogue().await;
    assert_eq!(
        status, 200,
        "bug: the picker cannot read the catalogue, answered {status}: {body}"
    );
    let (status, body) = picker.hand_over("garmin", &garmin_cookies(SIGNED_IN)).await;
    assert_eq!(
        status, 200,
        "bug: the picker's hand-over was answered {status}: {body}"
    );
    assert!(
        picker.holds_garmin_session().await,
        "bug: the picker's hand-over was not stored"
    );
}

/// A channel's link-token itself reaches neither route: its page burned it
/// on load, and a copy of its URL must sign in to nothing (carnet#1874).
#[tokio::test]
async fn a_channels_link_token_reaches_neither_route() {
    let athlete = Athlete::new().await;
    let link = mint_link_token(
        &MintProviderLinkTokenArgs {
            user_id: athlete.user_id,
            tenant_id: athlete.tenant_id.as_uuid(),
            provider: "sciotte",
            target: "garmin",
            channel: "telegram",
            channel_thread: None,
        },
        &athlete.resources.auth.admin_jwt_secret,
    )
    .unwrap();
    let copied = athlete.calling_with(&link);
    let marker = format!("link-{}", Uuid::new_v4());

    let (status, body) = copied.catalogue().await;
    assert_eq!(
        status, 401,
        "bug: a link-token read the catalogue, answered {status}: {body}"
    );
    let (status, body) = copied.hand_over("garmin", &garmin_cookies(&marker)).await;
    assert_eq!(
        status, 401,
        "bug: a link-token handed over a session, answered {status}: {body}"
    );
    assert!(
        imports_holding(&marker).is_empty(),
        "bug: a link-token's hand-over reached the service"
    );
    assert!(
        !copied.holds_garmin_session().await,
        "bug: a link-token's hand-over was stored"
    );
}

#[tokio::test]
async fn an_unauthenticated_caller_reaches_neither_route() {
    let athlete = Athlete::new().await;
    let anonymous = Athlete {
        bearer: String::new(),
        ..athlete
    };
    let (status, body) = anonymous.catalogue().await;
    assert_eq!(
        status, 401,
        "bug: an anonymous caller read the catalogue, answered {status}: {body}"
    );
    let (status, body) = anonymous
        .hand_over("garmin", &garmin_cookies(SIGNED_IN))
        .await;
    assert_eq!(
        status, 401,
        "bug: an anonymous hand-over was answered {status}: {body}"
    );
}

/// An admin acting as the athlete stores no provider session: it would keep
/// reading the athlete's account after the support session ends
/// (carnet#1634). The refusal is audited; the athlete's own hand-over is
/// served.
#[tokio::test]
async fn a_support_session_hands_over_no_sign_in() {
    let athlete = Athlete::new().await;
    let support = impersonation_of(&athlete.resources, &athlete.bearer).await;

    let resp = AxumTestRequest::post("/api/providers/browser-signin/garmin")
        .header("authorization", &support)
        .json(&json!({ "cookies": garmin_cookies(SIGNED_IN) }))
        .send(AuthRoutes::routes(athlete.resources.auth_routes_context()))
        .await;
    assert_support_refused(
        resp.status(),
        &resp.body_text(),
        "hand over a browser sign-in",
    );
    assert!(
        !athlete.holds_garmin_session().await,
        "no session was stored"
    );
    assert_refusal_audited(
        &athlete.resources,
        athlete.user_id,
        "hand over a provider sign-in from the browser",
    )
    .await;

    let (status, body) = athlete
        .hand_over("garmin", &garmin_cookies(SIGNED_IN))
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        athlete.holds_garmin_session().await,
        "the athlete's own hand-over stores the Garmin session"
    );
}
