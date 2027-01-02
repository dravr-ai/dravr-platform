// ABOUTME: How often a client metadata document is fetched: once per sign-in, never while failing, within budgets
// ABOUTME: A spent budget is a 429 with its wait, and a stored client or a known host is not held to the strangers' one
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The budgets of client metadata document fetches (carnet#2226).
//!
//! An `https` `client_id` names a document this server fetches before anyone
//! signed in. These pin what a fetch costs and who pays: a document already
//! read or just failed is not fetched again, an address past its allowance is
//! refused with a 429 and its `Retry-After` in the shape of the endpoint it
//! asked, and neither a client with a row nor a host that served a valid
//! document before is held to the allowance strangers share.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::connect_info::MockConnectInfo;
use dravr_tronc::dates::Timestamp;
use pierre_auth::auth::AuthManager;
use pierre_auth::config::{OAuth2ServerConfig, RateLimitConfig};
use pierre_auth::oauth2_server::cimd::{client_from_document, CimdError, MetadataFetcher};
use pierre_auth::oauth2_server::endpoints::{OAuth2AuthorizationServer, OAuth2Repositories};
use pierre_auth::oauth2_server::models::{AuthorizeRejection, AuthorizeRequest, OAuth2Error};
use pierre_auth::oauth2_server::rate_limiting::OAuth2RateLimiter;
use pierre_auth::rate_limiting::OAuth2Endpoint;
use pierre_core::constants::oauth_rate_limiting::STRANGER_DOCUMENT_FETCHES;
use pierre_database::backends::factory::Database;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_test_support::db::create_test_db;
use serde_json::json;

const REDIRECT: &str = "https://app.example.com/callback";
/// A PKCE S256 challenge: 32 bytes in unpadded base64url.
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const CALLER: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));

/// The document `url` serves when its host serves any.
fn document(url: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({ "client_id": url, "redirect_uris": [REDIRECT] })).unwrap()
}

/// Serves a valid document for every URL on a host under `.serves.example`,
/// and a 404 for any other, counting the fetches.
#[derive(Default)]
struct CountingFetcher(AtomicUsize);

impl CountingFetcher {
    fn fetches(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl MetadataFetcher for CountingFetcher {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, CimdError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        if url.contains(".serves.example/") {
            Ok(document(url))
        } else {
            Err(CimdError::Status(404))
        }
    }
}

struct World {
    database: Arc<Database>,
    server: OAuth2AuthorizationServer,
    fetcher: Arc<CountingFetcher>,
}

/// A server answering requests from [`CALLER`], its documents served by a
/// fetcher nothing was read from yet.
async fn world() -> World {
    let database = Arc::new(create_test_db().await.unwrap());
    let fetcher = Arc::new(CountingFetcher::default());
    let server = OAuth2AuthorizationServer::new(
        OAuth2Repositories::from(&**database.repositories()),
        Arc::new(AuthManager::new(24)),
        common::get_shared_test_jwks(),
        30,
        vec![OAuth2ServerConfig::default().mcp_resource_url],
    )
    .with_metadata_fetcher(Arc::<CountingFetcher>::clone(&fetcher))
    .with_token_limiter(Arc::new(OAuth2RateLimiter::new(
        None,
        OAuth2RateLimiter::local_window_store(),
        &RateLimitConfig::default(),
    )))
    .for_client(Some(CALLER));
    World {
        database,
        server,
        fetcher,
    }
}

impl World {
    /// Check an authorization request by the client `url` names.
    async fn check(&self, url: &str) -> Result<(), OAuth2Error> {
        let request = AuthorizeRequest {
            response_type: "code".to_owned(),
            client_id: url.to_owned(),
            redirect_uri: REDIRECT.to_owned(),
            scope: None,
            state: None,
            code_challenge: Some(CHALLENGE.to_owned()),
            code_challenge_method: Some("S256".to_owned()),
            resource: None,
            request_uri: None,
            authorization_details: None,
            dpop_jkt: None,
        };
        self.server
            .check_authorize_request(&request)
            .await
            .map(drop)
            .map_err(AuthorizeRejection::into_error)
    }

    /// Spend the caller's allowance on hosts that serve nothing.
    async fn spend_the_strangers_allowance(&self) {
        for n in 0..STRANGER_DOCUMENT_FETCHES {
            let url = format!("https://h{n}.silent.example/client.json");
            let error = self.check(&url).await.unwrap_err();
            assert_eq!(error.error, "invalid_client", "fetch {n} was refused early");
        }
    }

    /// Store the client `url` names, as an earlier sign-in left it.
    async fn store(&self, url: &str) {
        let client = client_from_document(url, &document(url), Timestamp::now()).unwrap();
        self.database
            .repositories()
            .oauth2_server
            .store_client(&client)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_steps_of_one_sign_in_share_one_fetch() {
    let world = world().await;
    let url = "https://new.serves.example/client.json";
    for step in 0..4 {
        assert!(world.check(url).await.is_ok(), "step {step} was refused");
    }
    assert_eq!(world.fetcher.fetches(), 1, "a step fetched it again");
}

#[tokio::test]
async fn a_document_that_just_failed_is_not_fetched_again() {
    let world = world().await;
    let url = "https://gone.silent.example/client.json";
    for _ in 0..(STRANGER_DOCUMENT_FETCHES * 2) {
        let error = world.check(url).await.unwrap_err();
        assert_eq!(
            error.error, "invalid_client",
            "a remembered failure is answered as the first was"
        );
    }
    assert_eq!(world.fetcher.fetches(), 1, "a failing document was retried");
}

#[tokio::test]
async fn past_its_allowance_a_caller_waits_and_only_for_new_hosts() {
    let world = world().await;
    let read_before = "https://new.serves.example/client.json";
    assert!(world.check(read_before).await.is_ok(), "premise: it reads");
    let stored = "https://stored.serves.example/client.json";
    world.store(stored).await;
    for n in 1..STRANGER_DOCUMENT_FETCHES {
        let url = format!("https://h{n}.silent.example/client.json");
        world.check(&url).await.unwrap_err();
    }
    let fetched = world.fetcher.fetches();

    let refused = world
        .check("https://another.serves.example/client.json")
        .await
        .unwrap_err();
    assert_eq!(refused.http_status().as_u16(), 429, "{refused:?}");
    assert_eq!(refused.error, "too_many_requests", "{refused:?}");
    assert!(
        refused
            .retry_after
            .is_some_and(|wait| (1..=60).contains(&wait)),
        "the refusal says how long to wait: {refused:?}"
    );
    assert_eq!(
        world.fetcher.fetches(),
        fetched,
        "a refused fetch was sent all the same"
    );

    assert!(
        world.check(read_before).await.is_ok(),
        "a document already read was refused"
    );
    assert!(
        world.check(stored).await.is_ok(),
        "a client with a row was refused"
    );
    assert!(
        world
            .check("https://new.serves.example/other.json")
            .await
            .is_ok(),
        "a host that served a document paid as a stranger"
    );
    assert!(
        world
            .check("https://stored.serves.example/other.json")
            .await
            .is_ok(),
        "a stored client's host paid as a stranger"
    );
}

#[tokio::test]
async fn a_stored_clients_host_is_known_to_a_server_that_just_started() {
    let world = world().await;
    world.store("https://connector.serves.example/a.json").await;
    world.spend_the_strangers_allowance().await;

    assert!(
        world
            .check("https://connector.serves.example/b.json")
            .await
            .is_ok(),
        "a connector host was held to the strangers' allowance"
    );
    let lookalike = world
        .check("https://connector.serves.example.serves.example/b.json")
        .await
        .unwrap_err();
    assert_eq!(
        lookalike.error, "too_many_requests",
        "another host passed for the stored client's"
    );
}

#[tokio::test]
async fn a_stored_client_keeps_working_when_every_budget_is_spent() {
    let world = world().await;
    let stored = "https://busy.serves.example/client.json";
    world.store(stored).await;
    // Spend the caller's allowance on known hosts, all of them this one.
    let mut refused = None;
    for n in 0..100 {
        let url = format!("https://busy.serves.example/{n}.json");
        if let Err(error) = world.check(&url).await {
            refused = Some(error);
            break;
        }
    }
    assert_eq!(
        refused.map(|error| error.error).as_deref(),
        Some("too_many_requests"),
        "premise: a known host's allowance is finite"
    );
    let fetched = world.fetcher.fetches();
    assert!(
        world.check(stored).await.is_ok(),
        "a stored client was refused for a budget"
    );
    assert_eq!(
        world.fetcher.fetches(),
        fetched,
        "premise: its document was due and not fetched"
    );
}

/// The server's own routes, the strangers' allowance of every caller from
/// [`CALLER`] spent.
async fn spent_app() -> axum::Router {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await.unwrap();
    for _ in 0..STRANGER_DOCUMENT_FETCHES {
        resources
            .auth
            .oauth2_rate_limiter
            .check_rate_limit(OAuth2Endpoint::StrangerDocument, CALLER)
            .await
            .unwrap();
    }
    ProviderToolRouter::build_http_app(&resources)
        .layer(MockConnectInfo(SocketAddr::from((CALLER, 40_926))))
}

fn assert_waits(response: &AxumTestResponse) {
    assert_eq!(response.status(), 429, "{}", response.body_text());
    let wait = response.header("retry-after").map(str::parse::<u32>);
    assert!(
        matches!(wait, Some(Ok(1..=60))),
        "the refusal carries its wait: {wait:?}"
    );
}

#[tokio::test]
async fn the_authorize_page_answers_a_spent_budget_as_a_page_with_its_wait() {
    let query = format!(
        "/oauth2/authorize?response_type=code&client_id={}&redirect_uri={}\
         &code_challenge={CHALLENGE}&code_challenge_method=S256",
        urlencoding::encode("https://new.serves.example/client.json"),
        urlencoding::encode(REDIRECT),
    );
    let response = AxumTestRequest::get(&query).send(spent_app().await).await;
    assert_waits(&response);
    assert!(
        response
            .header("content-type")
            .is_some_and(|kind| kind.starts_with("text/html")),
        "a browser is answered with a page"
    );
}

#[tokio::test]
async fn a_push_answers_a_spent_budget_as_an_oauth_error_with_its_wait() {
    let response = AxumTestRequest::post("/oauth2/par")
        .form(&vec![
            ("response_type", "code"),
            ("client_id", "https://new.serves.example/client.json"),
            ("redirect_uri", REDIRECT),
            ("code_challenge", CHALLENGE),
            ("code_challenge_method", "S256"),
        ])
        .send(spent_app().await)
        .await;
    assert_waits(&response);
    let body: serde_json::Value = serde_json::from_str(&response.body_text()).unwrap();
    assert_eq!(body["error"], "too_many_requests", "{body}");
}
