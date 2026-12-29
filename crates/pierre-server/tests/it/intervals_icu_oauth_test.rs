// ABOUTME: Pins the Intervals.icu OAuth link end to end — authorize URL, code exchange, stored token, bearer reads, request budgets, revocation
// ABOUTME: Mocks the Intervals.icu token, athlete and disconnect-app endpoints; an API-key link stays as it was
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Intervals.icu OAuth link suite (carnet#47).
//
// This `//!` must precede the crate-level `#![cfg]`: when a feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so
// without a surviving crate doc the command-line `-D warnings` trips
// `missing_docs`.
//
// Intervals.icu answers a code exchange with a bearer token that never expires,
// no refresh token, and the athlete inline with a *string* id. Each of those
// broke the shared flow before: the numeric-only athlete id failed the whole
// token response, a missing `expires_in` was stored as an hour, and the
// provider sent every token as an HTTP Basic API key. These run the real flow
// against a local mock through the `PIERRE_INTERVALS_ICU_*` seams.
#![cfg(feature = "provider-intervals-icu")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use secrecy::{ExposeSecret, SecretString};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Form, Json, Router};
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use helpers::axum_test::AxumTestRequest;
use pierre_config::environment::{OAuthProviderConfig, ProviderEndpointOverride, ServerConfig};
use pierre_core::constants::rate_limits;
use pierre_core::errors::ErrorCode;
use pierre_core::models::{
    ConnectionType, OAuthClientState, TenantId, UserOAuthToken, API_KEY_TOKEN_TYPE,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_providers::request_budget::{
    api_key_counter_key, budget_counter_key, budget_period, FIFTEEN_MINUTES, ONE_DAY,
    PLATFORM_SCOPE,
};
use pierre_routes_auth::AuthRoutes;
use pierre_services::oauth_flow::{AuthUrlOptions, OAuthService};
use pierre_services::provider_revocation::{DisconnectReason, RevocationOutcome};
use pierre_tool_runtime::protocol::auth::AuthService;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

pub(crate) const PROVIDER: &str = "intervals_icu";

/// The client id the server's Intervals.icu app is configured with here.
const CLIENT_ID: &str = "icu_client";

/// The athlete id a seeded API-key link addresses.
const KEY_ATHLETE: &str = "i777";

/// Where the server is reached from outside, as `BASE_URL` sets it.
const PUBLIC_BASE_URL: &str = "https://app.dravr.test";

/// The five scopes the server's app asks Intervals.icu for, comma-joined as
/// Intervals.icu documents them: a wire value its authorization page parses.
const REQUESTED_SCOPES: &str =
    "ACTIVITY:READ,WELLNESS:READ,CALENDAR:WRITE,SETTINGS:READ,LIBRARY:WRITE";

/// What the Intervals.icu-shaped mock saw, one line per request:
/// `"<route> <authorization header>"`.
#[derive(Default)]
pub(crate) struct MockIntervals {
    requests: Mutex<Vec<String>>,
    /// The form fields of every code exchange.
    pub(crate) exchanges: Mutex<Vec<HashMap<String, String>>>,
    /// Whether its token answer leaves the granted scope out, as Strava's does.
    pub(crate) names_no_scope: AtomicBool,
}

impl MockIntervals {
    fn record(&self, route: &str, headers: &HeaderMap) {
        let auth = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        self.requests
            .lock()
            .unwrap()
            .push(format!("{route} {auth}"));
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// Stand up a mock Intervals.icu: the token exchange answers exactly as the
/// published example does, the athlete read and the deauthorize record the
/// credential they were called with.
pub(crate) async fn mock_intervals() -> (String, Arc<MockIntervals>) {
    let recorder = Arc::new(MockIntervals::default());
    let token_recorder = Arc::clone(&recorder);
    let athlete_recorder = Arc::clone(&recorder);
    let revoke_recorder = Arc::clone(&recorder);
    let app = Router::new()
        .route(
            "/api/oauth/token",
            post(move |Form(form): Form<HashMap<String, String>>| {
                let recorder = Arc::clone(&token_recorder);
                async move {
                    recorder.exchanges.lock().unwrap().push(form);
                    let mut token = json!({
                        "token_type": "Bearer",
                        "access_token": "icu-oauth-token",
                        "athlete": { "id": "2049151", "name": "Test Athlete" }
                    });
                    if !recorder.names_no_scope.load(Ordering::Relaxed) {
                        token["scope"] = json!(REQUESTED_SCOPES);
                    }
                    Json(token)
                }
            }),
        )
        .route(
            "/api/v1/athlete/{id}",
            get(move |Path(id): Path<String>, headers: HeaderMap| {
                let recorder = Arc::clone(&athlete_recorder);
                async move {
                    recorder.record(&format!("GET /api/v1/athlete/{id}"), &headers);
                    Json(json!({ "id": "i2049151", "name": "Test Athlete" }))
                }
            }),
        )
        .route(
            "/api/v1/disconnect-app",
            delete(move |headers: HeaderMap| {
                let recorder = Arc::clone(&revoke_recorder);
                async move {
                    recorder.record("DELETE /api/v1/disconnect-app", &headers);
                    StatusCode::OK
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (format!("http://{addr}"), recorder)
}

/// The config of a server whose Intervals.icu exchange, reads and revocation
/// all reach the mock at `base`, under the server's own app.
pub(crate) fn config_pointed_at(base: &str) -> ServerConfig {
    let mut config = common::test_server_config_with_app(PROVIDER, CLIENT_ID, "icu_secret");
    common::set_provider_endpoints(
        &mut config,
        PROVIDER,
        ProviderEndpointOverride {
            token_url: Some(format!("{base}/api/oauth/token")),
            api_base_url: Some(base.to_owned()),
            revoke_url: Some(format!("{base}/api/v1/disconnect-app")),
            ..ProviderEndpointOverride::default()
        },
    );
    config
}

/// A server context built over [`config_pointed_at`].
pub(crate) async fn context_pointed_at(base: &str) -> Arc<ServerContext> {
    context_over(config_pointed_at(base)).await
}

/// A server context built over `config`.
pub(crate) async fn context_over(config: ServerConfig) -> Arc<ServerContext> {
    common::create_test_server_resources_with_config(config)
        .await
        .unwrap()
}

pub(crate) async fn linked_user(resources: &ServerContext, email: &str) -> (Uuid, TenantId) {
    let (user_id, _user, tenant_id) =
        common::create_test_user_with_plan(&resources.agent.database, email, "starter")
            .await
            .unwrap();
    (user_id, tenant_id)
}

pub(crate) async fn stored_token(
    resources: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Option<UserOAuthToken> {
    resources
        .common
        .repos
        .oauth_tokens
        .get_token(user_id, tenant_id, PROVIDER)
        .await
        .unwrap()
}

/// Run the OAuth callback for `user_id` the way the redirect lands it.
async fn complete_oauth_link(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId) {
    let state = format!("{user_id}:{}", Uuid::new_v4());
    resources
        .common
        .repos
        .oauth_client_state
        .store_oauth_client_state(&OAuthClientState {
            state: state.clone(),
            provider: PROVIDER.to_owned(),
            user_id: Some(user_id),
            tenant_id: Some(tenant_id.to_string()),
            redirect_uri: "http://localhost:8081/api/oauth/callback/intervals_icu".to_owned(),
            scope: None,
            pkce_code_verifier: None,
            oauth_app_client_id: None,
            return_redirect: None,
            created_at: Timestamp::now(),
            expires_at: Timestamp::now() + Elapsed::minutes(10),
            used: false,
        })
        .await
        .unwrap();

    let service = OAuthService::new(resources.data(), resources.common.config.clone());
    let callback = service
        .handle_callback("icu-code-1", &state, PROVIDER)
        .await
        .expect("the exchange succeeds against the mock token endpoint");
    assert_eq!(callback.provider, PROVIDER);
    assert!(
        callback.expires_at.is_none(),
        "a token issued without expires_in reports no expiry"
    );
}

/// Seed a link made by pasting an athlete id + API key.
async fn seed_api_key_link(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId) {
    let now = Timestamp::now();
    resources
        .common
        .repos
        .oauth_tokens
        .upsert_token(&UserOAuthToken {
            id: Uuid::new_v4().to_string(),
            user_id,
            tenant_id: tenant_id.to_string(),
            provider: PROVIDER.to_owned(),
            access_token: SecretString::from("pasted-api-key"),
            refresh_token: None,
            token_type: API_KEY_TOKEN_TYPE.to_owned(),
            expires_at: None,
            scope: None,
            provider_user_id: Some(KEY_ATHLETE.to_owned()),
            oauth_app_client_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    resources
        .common
        .repos
        .provider_connections
        .register_connection(user_id, tenant_id, PROVIDER, &ConnectionType::Manual, None)
        .await
        .unwrap();
}

/// The code exchange stores a bearer token with the athlete's string id and
/// no expiry, under the configured client, and registers an OAuth connection.
#[tokio::test]
async fn code_exchange_stores_a_non_expiring_bearer_token_with_the_athlete_id() {
    let (base, mock) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    let (user_id, tenant_id) = linked_user(&resources, "icu-exchange@example.com").await;

    complete_oauth_link(&resources, user_id, tenant_id).await;

    let exchanges = mock.exchanges.lock().unwrap().clone();
    assert_eq!(exchanges.len(), 1, "one code exchange");
    assert_eq!(
        exchanges[0].get("client_id").map(String::as_str),
        Some("icu_client")
    );
    assert_eq!(
        exchanges[0].get("client_secret").map(String::as_str),
        Some("icu_secret")
    );
    assert_eq!(
        exchanges[0].get("code").map(String::as_str),
        Some("icu-code-1")
    );

    let stored = stored_token(&resources, user_id, tenant_id)
        .await
        .expect("an intervals_icu token row exists");
    assert_eq!(stored.access_token.expose_secret(), "icu-oauth-token");
    assert_eq!(stored.token_type, "Bearer");
    assert_eq!(
        stored
            .refresh_token
            .as_ref()
            .map(ExposeSecret::expose_secret),
        None
    );
    assert_eq!(
        stored.expires_at, None,
        "a token Intervals.icu issued without expires_in never expires"
    );
    assert_eq!(
        stored.provider_user_id.as_deref(),
        Some("2049151"),
        "the athlete's string id is read from the token response"
    );

    let connections = resources
        .common
        .repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
        .unwrap();
    let connection = connections
        .iter()
        .find(|connection| connection.provider == PROVIDER)
        .expect("a connection is registered");
    assert_eq!(connection.connection_type, ConnectionType::OAuth);
}

/// The serving path sends the stored OAuth token as a bearer credential
/// addressed to athlete `0`, never as a Basic API key.
#[tokio::test]
async fn an_oauth_link_reads_with_its_bearer_token() {
    let (base, mock) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    let (user_id, tenant_id) = linked_user(&resources, "icu-bearer@example.com").await;
    complete_oauth_link(&resources, user_id, tenant_id).await;

    let auth = AuthService::new(Arc::<ServerContext>::clone(&resources));
    let provider = auth
        .create_authenticated_provider(PROVIDER, user_id, Some(&tenant_id.to_string()))
        .await
        .unwrap_or_else(|response| panic!("provider builds: {:?}", response.error));
    let athlete = provider.get_athlete().await.expect("the athlete reads");
    assert_eq!(athlete.id, "i2049151");

    assert_eq!(
        mock.requests(),
        vec!["GET /api/v1/athlete/0 Bearer icu-oauth-token".to_owned()]
    );
}

/// An API-key link still reads with HTTP Basic on its athlete id, and needs no
/// OAuth client to do so.
#[tokio::test]
async fn an_api_key_link_still_reads_with_basic_auth() {
    let (base, mock) = mock_intervals().await;
    // No OAuth app configured: an API key must not need one.
    let mut config = config_pointed_at(&base);
    config.oauth.intervals_icu = OAuthProviderConfig::default();
    let resources = context_over(config).await;
    let (user_id, tenant_id) = linked_user(&resources, "icu-key@example.com").await;
    seed_api_key_link(&resources, user_id, tenant_id).await;

    let auth = AuthService::new(Arc::<ServerContext>::clone(&resources));
    let provider = auth
        .create_authenticated_provider(PROVIDER, user_id, Some(&tenant_id.to_string()))
        .await
        .unwrap_or_else(|response| panic!("provider builds: {:?}", response.error));
    provider.get_athlete().await.expect("the athlete reads");

    // base64("API_KEY:pasted-api-key")
    assert_eq!(
        mock.requests(),
        vec!["GET /api/v1/athlete/i777 Basic QVBJX0tFWTpwYXN0ZWQtYXBpLWtleQ==".to_owned()]
    );
}

/// Disconnecting an OAuth link withdraws the grant at Intervals.icu with the
/// bearer token; disconnecting an API-key link calls nothing upstream.
#[tokio::test]
async fn disconnect_revokes_an_oauth_grant_but_not_an_api_key() {
    let (base, mock) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    let service = OAuthService::new(resources.data(), resources.common.config.clone());

    let (oauth_user, oauth_tenant) = linked_user(&resources, "icu-revoke@example.com").await;
    complete_oauth_link(&resources, oauth_user, oauth_tenant).await;
    let outcome = service
        .disconnect_provider(
            oauth_user,
            PROVIDER,
            Some(oauth_tenant.as_uuid()),
            DisconnectReason::Athlete,
        )
        .await
        .expect("disconnect succeeds");
    assert!(
        matches!(outcome, RevocationOutcome::Revoked),
        "got {outcome:?}"
    );
    assert_eq!(
        mock.requests(),
        vec!["DELETE /api/v1/disconnect-app Bearer icu-oauth-token".to_owned()]
    );
    assert!(stored_token(&resources, oauth_user, oauth_tenant)
        .await
        .is_none());

    let (key_user, key_tenant) = linked_user(&resources, "icu-key-revoke@example.com").await;
    seed_api_key_link(&resources, key_user, key_tenant).await;
    let outcome = service
        .disconnect_provider(
            key_user,
            PROVIDER,
            Some(key_tenant.as_uuid()),
            DisconnectReason::Athlete,
        )
        .await
        .expect("disconnect succeeds");
    assert!(
        matches!(outcome, RevocationOutcome::NoGrant),
        "got {outcome:?}"
    );
    assert_eq!(
        mock.requests().len(),
        1,
        "an API key is never sent to the deauthorize endpoint"
    );
    assert!(stored_token(&resources, key_user, key_tenant)
        .await
        .is_none());
}

/// A session token for a new user with an active tenant, as a client presents
/// it to the OAuth start routes.
async fn signed_in_user(resources: &ServerContext, email: &str) -> String {
    let (_, user, tenant_id) =
        common::create_test_user_with_plan(&resources.agent.database, email, "starter")
            .await
            .unwrap();
    let token = resources
        .auth
        .auth_manager
        .generate_token_with_tenant(
            &user,
            &resources.auth.jwks_manager,
            Some(tenant_id.to_string()),
        )
        .unwrap();
    format!("Bearer {token}")
}

/// The query parameters of an authorize URL, decoded.
fn query_of(url: &Url) -> HashMap<String, String> {
    url.query_pairs().into_owned().collect()
}

/// The authorize URL the shared builder mints sends the athlete to
/// Intervals.icu's authorization page for the server's app, asking for the
/// four scopes comma-joined, with no PKCE challenge (Intervals.icu documents a
/// plain code exchange), and returning to this server's callback under
/// `BASE_URL`. Its state is stored for the callback to redeem.
#[tokio::test]
async fn the_authorize_url_asks_for_the_comma_joined_scopes_without_pkce() {
    let (base, _mock) = mock_intervals().await;
    let mut config = config_pointed_at(&base);
    PUBLIC_BASE_URL.clone_into(&mut config.base_url);
    let resources = context_over(config).await;
    let (user_id, tenant_id) = linked_user(&resources, "icu-authorize@example.com").await;
    let service = OAuthService::new(resources.data(), resources.common.config.clone());

    let authorization = service
        .get_auth_url(user_id, tenant_id, PROVIDER, AuthUrlOptions::default())
        .await
        .expect("the server's app is configured");

    let url = Url::parse(&authorization.authorization_url).unwrap();
    assert_eq!(
        url.as_str().split('?').next(),
        Some("https://intervals.icu/oauth/authorize")
    );
    let query = query_of(&url);
    let callback = format!("{PUBLIC_BASE_URL}/api/oauth/callback/intervals_icu");
    assert_eq!(query.get("client_id").map(String::as_str), Some(CLIENT_ID));
    assert_eq!(query.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(
        query.get("scope").map(String::as_str),
        Some(REQUESTED_SCOPES)
    );
    assert_eq!(
        query.get("redirect_uri").map(String::as_str),
        Some(callback.as_str())
    );
    assert!(
        !query.contains_key("code_challenge") && !query.contains_key("code_challenge_method"),
        "Intervals.icu takes no PKCE challenge: {url}"
    );
    assert_eq!(query.get("state"), Some(&authorization.state));

    let stored = resources
        .common
        .repos
        .oauth_client_state
        .consume_oauth_client_state(&authorization.state, PROVIDER, Timestamp::now())
        .await
        .unwrap()
        .expect("the state is stored for the callback");
    assert_eq!(stored.user_id, Some(user_id));
    assert_eq!(stored.redirect_uri, callback);
    assert_eq!(stored.scope.as_deref(), Some(REQUESTED_SCOPES));
    assert_eq!(stored.pkce_code_verifier, None);
}

/// The mobile init answers the same authorize URL, with the app's deep link
/// kept in the flow's state row for the callback to return to — never in the
/// state Intervals.icu sees (carnet#1873) — while the redirect URI it sees
/// stays this server's callback.
#[tokio::test]
async fn the_mobile_init_keeps_the_apps_deep_link_in_the_state_row() {
    let (base, _mock) = mock_intervals().await;
    let mut config = config_pointed_at(&base);
    PUBLIC_BASE_URL.clone_into(&mut config.base_url);
    let resources = context_over(config).await;
    let session = signed_in_user(&resources, "icu-mobile-init@example.com").await;
    let deep_link = "dravr://oauth-callback";

    let response = AxumTestRequest::get(&format!(
        "/api/oauth/mobile/init/intervals_icu?redirect_uri={}&tos_consent=true",
        urlencoding::encode(deep_link)
    ))
    .header("authorization", &session)
    .send(AuthRoutes::routes(resources.auth_routes_context()))
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.body_text()
    );
    let body: Value = response.json();

    let state = body["state"].as_str().expect("the init answers its state");
    assert!(
        !state.contains(':'),
        "the state is opaque, with no segment to decode: {state}"
    );
    let stored = resources
        .common
        .repos
        .oauth_client_state
        .consume_oauth_client_state(state, PROVIDER, Timestamp::now())
        .await
        .unwrap()
        .expect("the state is stored for the callback");
    assert_eq!(
        stored.return_redirect.as_deref(),
        Some(deep_link),
        "the deep link rides the state row"
    );

    let url = Url::parse(body["authorization_url"].as_str().unwrap()).unwrap();
    let query = query_of(&url);
    assert_eq!(query.get("state").map(String::as_str), Some(state));
    assert_eq!(
        query.get("scope").map(String::as_str),
        Some(REQUESTED_SCOPES)
    );
    assert_eq!(
        query.get("redirect_uri").cloned(),
        Some(format!(
            "{PUBLIC_BASE_URL}/api/oauth/callback/intervals_icu"
        ))
    );
    assert!(!query.contains_key("code_challenge"));
}

/// Count `value` requests into the `window` bucket under `key` now.
async fn spend(resources: &ServerContext, key: &str, window: Duration, value: i64) {
    resources
        .common
        .repos
        .usage_counters
        .increment_counter(
            PLATFORM_SCOPE,
            PLATFORM_SCOPE,
            key,
            &budget_period(Timestamp::now(), window),
            value,
        )
        .await
        .unwrap();
}

/// The requests counted in the `window` bucket under `key` now.
async fn spent(resources: &ServerContext, key: &str, window: Duration) -> i64 {
    resources
        .common
        .repos
        .usage_counters
        .get_counter(
            PLATFORM_SCOPE,
            PLATFORM_SCOPE,
            key,
            &budget_period(Timestamp::now(), window),
        )
        .await
        .unwrap()
        .value
}

/// An OAuth link's reads are counted in the server app's pool, which every
/// athlete it signs for shares: with the day's last request taken by one
/// athlete's read, the other athlete's next read is refused before anything
/// is sent. Few athletes granted the app here, so its day is the provider's
/// minimum, [`rate_limits::INTERVALS_ICU_OAUTH_DAILY_MIN`].
#[tokio::test]
async fn two_oauth_athletes_reads_spend_one_pool_of_the_servers_app() {
    let (base, mock) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    let (first_id, first_tenant) = linked_user(&resources, "icu-pool-first@example.com").await;
    let (second_id, second_tenant) = linked_user(&resources, "icu-pool-second@example.com").await;
    complete_oauth_link(&resources, first_id, first_tenant).await;
    complete_oauth_link(&resources, second_id, second_tenant).await;
    let app = budget_counter_key(PROVIDER, CLIENT_ID);

    let auth = AuthService::new(Arc::<ServerContext>::clone(&resources));
    let first = auth
        .create_authenticated_provider(PROVIDER, first_id, Some(&first_tenant.to_string()))
        .await
        .unwrap_or_else(|response| panic!("provider builds: {:?}", response.error));
    let second = auth
        .create_authenticated_provider(PROVIDER, second_id, Some(&second_tenant.to_string()))
        .await
        .unwrap_or_else(|response| panic!("provider builds: {:?}", response.error));
    first.get_athlete().await.expect("the first read is sent");
    let counted = spent(&resources, &app, ONE_DAY).await;
    assert!(counted >= 1, "the read is counted in the app's pool");

    let day = i64::from(rate_limits::INTERVALS_ICU_OAUTH_DAILY_MIN);
    spend(&resources, &app, ONE_DAY, day - 1 - counted).await;
    second
        .get_athlete()
        .await
        .expect("the other athlete's read takes the day's last request");
    let refused = first
        .get_athlete()
        .await
        .expect_err("the app's day is spent for every athlete");
    assert_eq!(refused.code, ErrorCode::ExternalRateLimited);
    assert_eq!(
        mock.requests().len(),
        2,
        "the refused read never reached Intervals.icu"
    );
}

/// An API-key link's reads are counted against the key, under the athlete id
/// it addresses: once the key's 15-minute window is spent, the next read is
/// refused before anything is sent.
#[tokio::test]
async fn an_api_key_links_reads_stop_at_the_keys_window() {
    let (base, mock) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    let (user_id, tenant_id) = linked_user(&resources, "icu-key-budget@example.com").await;
    seed_api_key_link(&resources, user_id, tenant_id).await;
    let key = api_key_counter_key(PROVIDER, KEY_ATHLETE);

    let auth = AuthService::new(Arc::<ServerContext>::clone(&resources));
    let provider = auth
        .create_authenticated_provider(PROVIDER, user_id, Some(&tenant_id.to_string()))
        .await
        .unwrap_or_else(|response| panic!("provider builds: {:?}", response.error));
    provider
        .get_athlete()
        .await
        .expect("the first read is sent");
    assert_eq!(spent(&resources, &key, FIFTEEN_MINUTES).await, 1);

    spend(&resources, &key, FIFTEEN_MINUTES, 2_499).await;
    let refused = provider
        .get_athlete()
        .await
        .expect_err("the key's 15-minute window is spent");
    assert_eq!(refused.code, ErrorCode::ExternalRateLimited);
    assert_eq!(
        mock.requests().len(),
        1,
        "the refused read never reached Intervals.icu"
    );
}

/// A coach who pastes their own API key over an authorized link replaces the
/// grant, so Intervals.icu is told to withdraw it: the key then stands alone
/// and the app no longer counts as authorized in their settings.
#[tokio::test]
async fn linking_a_key_over_an_oauth_link_revokes_the_grant() {
    let (base, mock) = mock_intervals().await;
    let resources = context_pointed_at(&base).await;
    let (user_id, user, tenant_id) = common::create_test_user_with_plan(
        &resources.agent.database,
        "icu-key-over-oauth@example.com",
        "starter",
    )
    .await
    .unwrap();
    complete_oauth_link(&resources, user_id, tenant_id).await;
    let token = resources
        .auth
        .auth_manager
        .generate_token_with_tenant(
            &user,
            &resources.auth.jwks_manager,
            Some(tenant_id.to_string()),
        )
        .unwrap();

    let mut config = common::offline_provider_config(PROVIDER).unwrap();
    config.api_base_url = base.clone();
    let mut registry = common::offline_provider_registry();
    registry.set_default_config(PROVIDER, config);
    let mut context = resources.auth_routes_context();
    context.provider_registry = Arc::new(registry);

    let response = AxumTestRequest::post("/api/providers/intervals_icu/link-credentials")
        .header("authorization", &format!("Bearer {token}"))
        .json(&json!({ "athlete_id": "i2049151", "api_key": "coach-own-key" }))
        .send(AuthRoutes::routes(context))
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        response.body_text()
    );

    let stored = stored_token(&resources, user_id, tenant_id)
        .await
        .expect("the key is stored");
    assert_eq!(stored.token_type, API_KEY_TOKEN_TYPE);
    assert!(
        mock.requests()
            .contains(&"DELETE /api/v1/disconnect-app Bearer icu-oauth-token".to_owned()),
        "the replaced grant is withdrawn upstream: {:?}",
        mock.requests()
    );
}
