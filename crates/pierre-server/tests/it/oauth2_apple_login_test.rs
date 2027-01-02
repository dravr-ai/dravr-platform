// ABOUTME: "Continue with Apple" on the hosted OAuth login page: to Apple and back by form POST, to a refreshable session (carnet#1882)
// ABOUTME: Drives start, callback, code exchange, ID-token checks and the revocation on deletion against a local Apple
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! App Store guideline 4.8 asks an app offering Google sign-in to offer Sign
//! in with Apple beside it. The authorization server signs athletes in with
//! Apple itself, on the same hosted page the native app opens: the start
//! sends them to Apple, Apple returns with a cross-site form POST, the
//! callback exchanges the code over the back channel (authenticating with a
//! client secret it signs with its key), checks the ID token and signs the
//! athlete in by the account rules every federated sign-in follows. The
//! refresh token Apple issues is kept sealed, so deleting the account revokes
//! it at Apple (guideline 5.1.1(v)).
//!
//! Apple is a local listener here: it serves the token, key and revocation
//! endpoints, and a test mints the ID token with the nonce the start put in
//! the redirect to Apple's page.

use crate::agent_write_grant_test::{word_agent_write_in, write_detail};
use crate::common;
use crate::common::acting_on;
use crate::helpers;
use crate::legal_acceptance_test::receipts;
use crate::oauth2_google_login_test::{
    authorize_query, cookie_parts, expected_authorize, fresh_code, oauth2_routes, query_param,
    refused_without_session, register, resources_with, session, ISSUER, MCP_RESOURCE, REDIRECT,
    SESSION,
};

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use helpers::apple_oidc::{
    AppleIdClaims, AppleStub, APPLE_APP_ID, APPLE_AUTHORIZE, APPLE_REFRESH_TOKEN, APPLE_SERVICES_ID,
};
use helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use helpers::first_party_sign_in::{
    callback_param, first_party_router, redeem, Pkce, DEFAULT_PEER,
};
use helpers::google_token::{now_secs, TestSigner};
use helpers::notify_capture::{capture_logs, capture_notify, only};
use helpers::sign_up::with_bot_check;
use pierre_auth::apple_oidc::AppleOidcClient;
use pierre_auth::config::{AppleSignInConfig, OAuth2ServerConfig};
use pierre_auth::human_check::HumanCheckVerdict;
use pierre_auth::oauth2_server::first_party::{MOBILE_CALLBACK_URI, MOBILE_CLIENT_ID};
use pierre_auth::oauth2_server::step_up_scope::{STEP_UP_PRESET_SCOPE, STEP_UP_STREAM_SCOPE};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_contremaitre::consent_strings::{
    KEY_ERROR_APPLE_EXPIRED, KEY_ERROR_APPLE_REFUSED, KEY_SIGN_IN_STEP_UP_REASON,
    STEP_UP_SCREEN_KEYS,
};
use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
use pierre_core::html::escape_html_attribute;
use pierre_core::models::{User, UserStatus, FEDERATED_ONLY_PASSWORD_HASH, SUPPORTED_LOCALES};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::admin_ops::AccountCaller;
use pierre_services::user_removal::{remove_user, ExternalIdentities, UserRemoval};
use pierre_test_support::dpop::A;
use secrecy::ExposeSecret;
use serde_json::{json, Value};
use url::Url;
use uuid::Uuid;

/// The Set-Cookie name of the Apple sign-in transaction on an HTTPS issuer.
const TRANSACTION: &str = "__Host-pierre_apple_sign_in";
/// What the page says to a sign-in refused for its account.
const REFUSED_PAGE: &str = "Apple sign-in could not be completed for this account.";
/// A string no page or log line may ever carry: Apple's response body.
const SENTINEL: &str = "sentinel-apple-body-41d7";
/// The catalogue key of the button's title.
const KEY_APPLE: &str = "auth.appleContinueButton";

/// One deployment with Sign in with Apple pointed at a local Apple.
pub(crate) struct Fixture {
    pub(crate) resources: Arc<ServerContext>,
    pub(crate) apple: AppleStub,
    pub(crate) signer: TestSigner,
    client_id: String,
}

impl Fixture {
    pub(crate) async fn new() -> Self {
        Self::with(ISSUER, true).await
    }

    /// A fixture on `issuer`; unless `worded`, the button's English title is
    /// blanked, as a catalogue that does not word it reads.
    pub(crate) async fn with(issuer: &str, worded: bool) -> Self {
        Self::build(issuer, worded, None).await
    }

    /// A fixture whose configuration also names `app_id`, the App ID
    /// Apple's notifications may be addressed to.
    pub(crate) async fn with_app_id(app_id: &str) -> Self {
        Self::build(ISSUER, true, Some(app_id)).await
    }

    async fn build(issuer: &str, worded: bool, app_id: Option<&str>) -> Self {
        let signer = TestSigner::generate();
        let apple = AppleStub::serve(vec![signer.jwk()]).await;
        let oauth2_server = OAuth2ServerConfig {
            issuer_url: issuer.to_owned(),
            mcp_resource_url: MCP_RESOURCE.to_owned(),
            apple_sign_in: Some(Box::new(apple.config().with_app_id(app_id))),
            ..OAuth2ServerConfig::default()
        };
        let resources = resources_with(oauth2_server).await;
        if !worded {
            resources.mcp.messaging_strings_registry.update(
                KEY_APPLE,
                "en",
                String::new(),
                "test".to_owned(),
            );
        }
        let client_id = register(&resources, vec![REDIRECT.to_owned()]).await;
        Self {
            resources,
            apple,
            signer,
            client_id,
        }
    }

    pub(crate) fn routes(&self) -> axum::Router {
        oauth2_routes(&self.resources)
    }

    /// `GET /oauth2/login/apple` for this fixture's client.
    async fn start(&self) -> Started {
        started(
            &AxumTestRequest::get(&format!(
                "/oauth2/login/apple?{}",
                authorize_query(&self.client_id)
            ))
            .send(self.routes())
            .await,
        )
    }

    /// Apple's form POST back for `started`, carrying its cookie and `form`.
    async fn callback(&self, cookie: Option<&str>, form: &[(&str, &str)]) -> AxumTestResponse {
        let mut request = AxumTestRequest::post("/oauth2/login/apple/callback").form(&form);
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        request.send(self.routes()).await
    }

    /// A whole sign-in: start, Apple answering with the token `claims` builds
    /// from the start's nonce, and the callback carrying `user` when given.
    async fn sign_in(
        &self,
        claims: impl FnOnce(&str) -> AppleIdClaims,
        user: Option<&str>,
    ) -> AxumTestResponse {
        let started = self.start().await;
        self.apple
            .set_id_token(&self.signer.mint(&claims(&started.nonce)));
        let code = fresh_code();
        let mut form = vec![("state", started.state.as_str()), ("code", code.as_str())];
        if let Some(user) = user {
            form.push(("user", user));
        }
        self.callback(Some(&started.cookie), &form).await
    }

    pub(crate) async fn allow(&self, email: &str) {
        self.resources
            .common
            .repos
            .pre_approved_emails
            .allow(email, None, None)
            .await
            .unwrap();
    }

    pub(crate) async fn user(&self, email: &str) -> Option<User> {
        self.resources
            .common
            .repos
            .users
            .get_by_email(email)
            .await
            .unwrap()
    }

    pub(crate) async fn linked_subject(&self, user_id: Uuid) -> Option<String> {
        self.resources
            .common
            .repos
            .federated_identities
            .subject_for_user(user_id, "apple.com")
            .await
            .unwrap()
    }

    /// The refresh tokens `user_id` holds, opened.
    pub(crate) async fn held_tokens(&self, user_id: Uuid) -> Vec<(String, String)> {
        self.resources
            .common
            .repos
            .federated_identities
            .refresh_tokens_for_user(user_id)
            .await
            .unwrap()
            .into_iter()
            .map(|held| (held.provider, held.token.expose_secret().to_owned()))
            .collect()
    }

    /// An existing account for `email`, active, verified when `verified`.
    async fn account(&self, email: &str, verified: bool) -> User {
        let (_, user) = common::create_test_user_with_email(&self.resources.agent.database, email)
            .await
            .unwrap();
        if verified {
            self.resources
                .common
                .repos
                .email_verification
                .mark_verified(user.id)
                .await
                .unwrap();
        }
        user
    }
}

/// What the start answered: the redirect to Apple and the cookie.
struct Started {
    location: Url,
    state: String,
    nonce: String,
    /// `name=value` of the transaction cookie, as a browser sends it back
    cookie: String,
    /// The full `Set-Cookie` value
    set_cookie: String,
}

fn started(response: &AxumTestResponse) -> Started {
    assert_eq!(response.status(), 303, "{}", response.body_text());
    let location = response.header("location").expect("a redirect to Apple");
    assert!(location.starts_with(APPLE_AUTHORIZE), "{location}");
    let location = Url::parse(location).unwrap();
    let set_cookie = response
        .header("set-cookie")
        .expect("the transaction cookie")
        .to_owned();
    let cookie = set_cookie.split(';').next().unwrap().to_owned();
    Started {
        state: query_param(&location, "state").unwrap(),
        nonce: query_param(&location, "nonce").unwrap(),
        location,
        cookie,
        set_cookie,
    }
}

/// Whether a response clears the Apple transaction cookie.
fn clears_transaction(response: &AxumTestResponse) -> bool {
    response
        .header_all("set-cookie")
        .iter()
        .any(|c| c.starts_with(&format!("{TRANSACTION}=;")) && c.contains("Max-Age=0"))
}

/// Builds an ID token's claims from the nonce of the sign-in it answers.
type ClaimsFor = Box<dyn Fn(&str) -> AppleIdClaims>;

/// The `user` field Apple posts on a first sign-in.
fn user_field(first: &str, last: &str) -> String {
    json!({"name": {"firstName": first, "lastName": last}, "email": "ignored@example.com"})
        .to_string()
}

// ── A: a new athlete, through to a refreshable session ──────────────────────

/// The native app's flow: the mobile client opens the hosted page, the
/// athlete continues with Apple, and the app redeems the code for a session
/// it can refresh.
#[tokio::test]
async fn a_new_athlete_signs_in_with_apple_and_gets_a_refreshable_session() {
    let f = Fixture::new().await;
    f.allow("new.athlete@icloud.com").await;
    let router = || first_party_router(&f.resources, DEFAULT_PEER);
    let pkce = Pkce::generate();
    let authorize = format!(
        "response_type=code&client_id={}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state=app-state",
        urlencoding::encode(MOBILE_CLIENT_ID),
        urlencoding::encode(MOBILE_CALLBACK_URI),
        pkce.challenge,
    );

    let start = started(
        &AxumTestRequest::get(&format!("/oauth2/login/apple?{authorize}"))
            .send(router())
            .await,
    );
    let param = |name: &str| query_param(&start.location, name);
    assert_eq!(param("response_type").as_deref(), Some("code"));
    assert_eq!(param("response_mode").as_deref(), Some("form_post"));
    assert_eq!(param("scope").as_deref(), Some("name email"));
    assert_eq!(param("client_id").as_deref(), Some(APPLE_SERVICES_ID));
    assert_eq!(
        param("redirect_uri").as_deref(),
        Some("https://app.example.test/oauth2/login/apple/callback")
    );
    assert_eq!(param("code_challenge"), None, "Apple supports no PKCE here");
    assert_eq!(start.state.len(), 43);
    assert_eq!(start.nonce.len(), 43);
    assert_ne!(start.state, start.nonce);
    let (pair, attributes) = cookie_parts(&start.set_cookie);
    assert!(pair.starts_with(&format!("{TRANSACTION}=")), "{pair}");
    assert_eq!(
        attributes,
        [
            "HttpOnly",
            "Max-Age=600",
            "Path=/",
            "SameSite=None",
            "Secure"
        ],
        "Apple's form POST is cross-site: only SameSite=None rides it"
    );

    let (events, guard) = capture_notify();
    let apple_sub = "001234.0f1e2d3c4b5a69788796a5b4c3d2e1f0.1234";
    f.apple.set_id_token(&f.signer.mint(&AppleIdClaims::issued(
        apple_sub,
        "New.Athlete@icloud.com",
        &start.nonce,
    )));
    let code = fresh_code();
    let user = user_field("Jeanne", "Tremblay");
    let callback = AxumTestRequest::post("/oauth2/login/apple/callback")
        .header("cookie", &start.cookie)
        .form(&[
            ("state", start.state.as_str()),
            ("code", code.as_str()),
            ("user", user.as_str()),
        ])
        .send(router())
        .await;
    drop(guard);
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    assert_eq!(callback.header("cache-control"), Some("no-store"));
    assert!(clears_transaction(&callback));
    let resume = callback.header("location").unwrap().to_owned();
    assert!(resume.starts_with("/oauth2/authorize?"), "{resume}");
    let jwt = session(&callback).unwrap();

    // The code exchange Apple received: a client secret Apple accepts (the
    // stub refuses any other), no PKCE verifier.
    let requests = f.apple.token_requests();
    assert_eq!(requests.len(), 1);
    let form = &requests[0];
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], code);
    assert_eq!(form["client_id"], APPLE_SERVICES_ID);
    assert_eq!(
        form["redirect_uri"],
        "https://app.example.test/oauth2/login/apple/callback"
    );
    assert!(!form.contains_key("code_verifier"));

    // The account: federated only, Apple's, named from the `user` field,
    // linked by its Apple account id, its refresh token kept sealed.
    let user = f.user("new.athlete@icloud.com").await.unwrap();
    assert_eq!(user.auth_provider, "apple.com");
    assert_eq!(user.firebase_uid, None);
    assert_eq!(user.password_hash, FEDERATED_ONLY_PASSWORD_HASH);
    assert_eq!(user.display_name.as_deref(), Some("Jeanne Tremblay"));
    assert_eq!(user.user_status, UserStatus::Active);
    assert_eq!(f.linked_subject(user.id).await.as_deref(), Some(apple_sub));
    assert_eq!(
        f.held_tokens(user.id).await,
        [("apple.com".to_owned(), APPLE_REFRESH_TOKEN.to_owned())]
    );
    let stored = stored_refresh_token(&f, user.id).await;
    assert!(!stored.is_empty(), "a refresh token is kept");
    assert!(
        !stored.contains(APPLE_REFRESH_TOKEN),
        "sealed, never in the clear"
    );
    assert_eq!(only(&events, "user.signed_up").field("source"), "apple");

    // An Apple sign-up records no acceptance, since nobody ticked a box: the
    // hosted sign-in asks for it before any code (carnet#1081).
    assert!(
        receipts(&f.resources, user.id).await.is_empty(),
        "bug: a federated sign-up must record no acceptance"
    );
    let legal = AxumTestRequest::get(&resume)
        .header("cookie", &format!("{SESSION}={jwt}"))
        .send(router())
        .await;
    assert_eq!(legal.status(), 200, "{}", legal.body_text());
    let legal_page = legal.body_text();
    assert!(
        legal_page.contains("action=\"/oauth2/legal-accept\""),
        "bug: a new Apple account meets the accept page first: {legal_page}"
    );
    let legal_token = legal_page
        .split("name=\"csrf_token\" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap()
        .to_owned();
    let accepted = AxumTestRequest::post("/oauth2/legal-accept")
        .header("cookie", &format!("{SESSION}={jwt}"))
        .form(&[
            ("response_type", "code"),
            ("client_id", MOBILE_CLIENT_ID),
            ("redirect_uri", MOBILE_CALLBACK_URI),
            ("state", "app-state"),
            ("code_challenge", pkce.challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("csrf_token", legal_token.as_str()),
            ("legal_accept", "yes"),
            ("terms_version", TERMS_ACCEPTANCE_VERSION),
            ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
        ])
        .send(router())
        .await;
    assert_eq!(accepted.status(), 303, "{}", accepted.body_text());
    assert_eq!(
        receipts(&f.resources, user.id).await.len(),
        1,
        "bug: the accept page records its acceptance"
    );

    // Back at /oauth2/authorize with the session, the app's callback gets a
    // code, which redeems for a session that refreshes.
    let authorized = AxumTestRequest::get(&resume)
        .header("cookie", &format!("{SESSION}={jwt}"))
        .send(router())
        .await;
    let to_app = authorized.header("location").unwrap().to_owned();
    assert_eq!(
        callback_param(&to_app, MOBILE_CALLBACK_URI, "state").as_deref(),
        Some("app-state")
    );
    let app_code = callback_param(&to_app, MOBILE_CALLBACK_URI, "code").unwrap();
    let token = redeem(
        router(),
        MOBILE_CLIENT_ID,
        &app_code,
        MOBILE_CALLBACK_URI,
        Some(&pkce.verifier),
        Some("offline_access"),
    )
    .await;
    assert_eq!(token.status(), 200, "{}", token.body_text());
    let body: Value = token.json();
    assert_eq!(body["user"]["email"], "new.athlete@icloud.com", "{body}");
    let refresh_token = body["refresh_token"].as_str().expect("a refresh token");

    let refreshed = AxumTestRequest::post("/oauth/token")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send(router())
        .await;
    assert_eq!(refreshed.status(), 200, "{}", refreshed.body_text());
    let refreshed: Value = refreshed.json();
    assert!(refreshed["access_token"].is_string(), "{refreshed}");
    assert_eq!(refreshed["user"]["email"], "new.athlete@icloud.com");
}

/// The value `user_federated_identities.refresh_token` holds for `user_id`'s
/// Apple link, as the database stores it.
async fn stored_refresh_token(f: &Fixture, user_id: Uuid) -> String {
    const SELECT: &str = "SELECT refresh_token FROM user_federated_identities \
         WHERE provider = 'apple.com' AND user_id = $1";
    // SQLite keeps `user_id` as TEXT; PostgreSQL keeps it as UUID.
    macro_rules! stored {
        ($pool:expr, $user_id:expr) => {
            sqlx::query_scalar::<_, String>(SELECT)
                .bind($user_id)
                .fetch_one($pool)
                .await
                .unwrap()
        };
    }
    match f.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => stored!(db.pool(), user_id.to_string()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => stored!(db.pool(), user_id),
    }
}

// ── B: existing accounts ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_verified_account_with_the_same_email_is_attached_and_keeps_its_password() {
    let f = Fixture::new().await;
    let existing = f.account("runner@icloud.com", true).await;

    let callback = f
        .sign_in(
            |nonce| AppleIdClaims::issued("001234.attach.0001", "runner@icloud.com", nonce),
            None,
        )
        .await;

    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    let user = f.user("runner@icloud.com").await.unwrap();
    assert_eq!(user.id, existing.id, "no second account");
    assert_eq!(user.password_hash, existing.password_hash);
    assert_eq!(
        f.linked_subject(user.id).await.as_deref(),
        Some("001234.attach.0001")
    );
}

#[tokio::test]
async fn an_unverified_account_with_the_same_email_has_its_credentials_retired() {
    let f = Fixture::new().await;
    let existing = f.account("squatter@icloud.com", false).await;

    let callback = f
        .sign_in(
            |nonce| AppleIdClaims::issued("001234.attach.0002", "squatter@icloud.com", nonce),
            None,
        )
        .await;

    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    let user = f.user("squatter@icloud.com").await.unwrap();
    assert_eq!(user.id, existing.id);
    assert_eq!(
        user.password_hash, FEDERATED_ONLY_PASSWORD_HASH,
        "whoever registered the address first proved nothing about it"
    );
}

#[tokio::test]
async fn a_private_relay_address_creates_its_own_account_beside_the_real_one() {
    let f = Fixture::new().await;
    let real = f.account("athlete@icloud.com", true).await;
    let relay = "x7k2m9p4q1@privaterelay.appleid.com";
    f.allow(relay).await;

    let callback = f
        .sign_in(
            |nonce| AppleIdClaims {
                is_private_email: Some(json!("true")),
                ..AppleIdClaims::issued("001234.relay.0003", relay, nonce)
            },
            Some(&user_field("Hidden", "Athlete")),
        )
        .await;

    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    let created = f
        .user(relay)
        .await
        .expect("an account for the relay address");
    assert_ne!(created.id, real.id);
    assert_eq!(
        f.linked_subject(real.id).await,
        None,
        "the real one untouched"
    );
    assert_eq!(
        f.linked_subject(created.id).await.as_deref(),
        Some("001234.relay.0003")
    );
}

#[tokio::test]
async fn a_returning_athlete_is_found_by_the_apple_account_id_after_the_email_changed() {
    let f = Fixture::new().await;
    f.allow("first@icloud.com").await;
    let first = f
        .sign_in(
            |nonce| AppleIdClaims::issued("001234.return.0004", "first@icloud.com", nonce),
            Some(&user_field("Marie", "Curie")),
        )
        .await;
    assert_eq!(first.status(), 303, "{}", first.body_text());
    let account = f.user("first@icloud.com").await.unwrap();

    // Apple posts the name only once; the next sign-in names a new address
    // and issues a new refresh token.
    let second_token = "r.apple-second-refresh-token";
    let started = f.start().await;
    f.apple.set_tokens(
        &f.signer.mint(&AppleIdClaims::issued(
            "001234.return.0004",
            "second@icloud.com",
            &started.nonce,
        )),
        Some(second_token),
    );
    let code = fresh_code();
    let again = f
        .callback(
            Some(&started.cookie),
            &[("state", started.state.as_str()), ("code", code.as_str())],
        )
        .await;
    assert_eq!(again.status(), 303, "{}", again.body_text());
    assert!(
        f.user("second@icloud.com").await.is_none(),
        "no second account"
    );
    let same = f.user("first@icloud.com").await.unwrap();
    assert_eq!(same.id, account.id);
    assert_eq!(same.display_name.as_deref(), Some("Marie Curie"));
    assert_eq!(
        f.held_tokens(account.id).await,
        [("apple.com".to_owned(), second_token.to_owned())],
        "the newest refresh token replaced the first"
    );
}

// ── C: refusals ──────────────────────────────────────────────────────────────

/// The App ID notifications may be addressed to is never an ID token's
/// audience: the sign-in is the Services ID's alone.
#[tokio::test]
async fn an_id_token_for_the_app_id_is_refused_even_when_the_app_id_is_configured() {
    let f = Fixture::with_app_id(APPLE_APP_ID).await;
    let email = "app.audience@icloud.com";
    f.allow(email).await;
    let callback = f
        .sign_in(
            |n| AppleIdClaims {
                aud: Some(APPLE_APP_ID.to_owned()),
                ..AppleIdClaims::issued("001234.checks.0009", email, n)
            },
            None,
        )
        .await;
    refused_without_session(&callback);
    assert!(callback.body_text().contains(REFUSED_PAGE));
    assert!(f.user(email).await.is_none(), "no account");
}

#[tokio::test]
async fn every_id_token_that_fails_a_check_is_refused_without_an_account_or_session() {
    let f = Fixture::new().await;
    f.allow("checked@icloud.com").await;
    let sub = "001234.checks.0005";
    let email = "checked@icloud.com";
    let cases: Vec<(&str, ClaimsFor)> = vec![
        (
            "another sign-in's nonce",
            Box::new(|_| AppleIdClaims::issued(sub, email, "another-nonce")),
        ),
        (
            "no nonce",
            Box::new(|n| AppleIdClaims {
                nonce: None,
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
        (
            "another audience",
            Box::new(|n| AppleIdClaims {
                aud: Some("com.example.other".to_owned()),
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
        (
            "another issuer",
            Box::new(|n| AppleIdClaims {
                iss: Some("https://accounts.google.com".to_owned()),
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
        (
            "expired",
            Box::new(|n| AppleIdClaims {
                exp: Some(now_secs() - 3600),
                iat: Some(now_secs() - 7200),
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
        (
            "an unverified email (boolean)",
            Box::new(|n| AppleIdClaims {
                email_verified: Some(json!(false)),
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
        (
            "an unverified email (string)",
            Box::new(|n| AppleIdClaims {
                email_verified: Some(json!("false")),
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
        (
            "no email",
            Box::new(|n| AppleIdClaims {
                email: Some(String::new()),
                ..AppleIdClaims::issued(sub, email, n)
            }),
        ),
    ];
    for (case, claims) in cases {
        let callback = f.sign_in(|nonce| claims(nonce), None).await;
        refused_without_session(&callback);
        assert!(callback.body_text().contains(REFUSED_PAGE), "{case}");
        assert!(clears_transaction(&callback), "{case}");
        assert!(f.user(email).await.is_none(), "{case}: no account");
    }

    // A token under a key Apple never published.
    let started = f.start().await;
    f.apple.set_id_token(&f.signer.mint_with_kid(
        &AppleIdClaims::issued(sub, email, &started.nonce),
        "unknown-kid",
    ));
    let code = fresh_code();
    let callback = f
        .callback(
            Some(&started.cookie),
            &[("state", &started.state), ("code", &code)],
        )
        .await;
    refused_without_session(&callback);
    assert!(f.user(email).await.is_none());
}

/// The back channel decides: an `id_token` the browser posts beside the code
/// is never read, so a forged one proves nothing.
#[tokio::test]
async fn an_id_token_in_the_form_is_ignored_and_the_back_channel_decides() {
    let f = Fixture::new().await;
    let started = f.start().await;
    let forged = f.signer.mint(&AppleIdClaims::issued(
        "001234.forged.0006",
        "victim@icloud.com",
        &started.nonce,
    ));
    f.apple.set_error(400, r#"{"error":"invalid_grant"}"#);
    let code = fresh_code();
    let callback = f
        .callback(
            Some(&started.cookie),
            &[
                ("state", &started.state),
                ("code", &code),
                ("id_token", &forged),
            ],
        )
        .await;
    refused_without_session(&callback);
    assert!(f.user("victim@icloud.com").await.is_none());
}

#[tokio::test]
async fn a_callback_this_browser_did_not_start_never_reaches_apple() {
    let f = Fixture::new().await;
    let started = f.start().await;
    let code = fresh_code();

    // No cookie; another state; a Google transaction offered as Apple's.
    let google_cookie = started
        .cookie
        .replace(TRANSACTION, "__Host-pierre_google_sign_in");
    for (cookie, state) in [
        (None, started.state.as_str()),
        (Some(started.cookie.as_str()), "another-state"),
        (Some(google_cookie.as_str()), started.state.as_str()),
    ] {
        let callback = f
            .callback(cookie, &[("state", state), ("code", &code)])
            .await;
        refused_without_session(&callback);
        assert!(
            callback.body_text().contains("This Apple sign-in expired"),
            "{}",
            callback.body_text()
        );
    }
    assert!(f.apple.token_requests().is_empty(), "Apple never called");
}

#[tokio::test]
async fn cancelling_at_apple_returns_to_the_login_page_and_any_other_error_is_refused() {
    let f = Fixture::new().await;
    let started = f.start().await;
    let cancelled = f
        .callback(
            Some(&started.cookie),
            &[
                ("state", &started.state),
                ("error", "user_cancelled_authorize"),
            ],
        )
        .await;
    assert_eq!(cancelled.status(), 303, "{}", cancelled.body_text());
    assert!(cancelled
        .header("location")
        .unwrap()
        .starts_with("/oauth2/login?"));
    assert!(session(&cancelled).is_none());

    let started = f.start().await;
    let refused = f
        .callback(
            Some(&started.cookie),
            &[("state", &started.state), ("error", "invalid_request")],
        )
        .await;
    refused_without_session(&refused);
    assert!(refused.body_text().contains(REFUSED_PAGE));
}

/// Both Apple refusals read in the browser's language, from the catalogue's
/// own lines: a callback this browser did not start, and one Apple refused.
#[tokio::test]
async fn the_apple_refusals_read_in_the_browsers_language() {
    let f = Fixture::new().await;
    let strings = &f.resources.mcp.messaging_strings_registry;
    for locale in SUPPORTED_LOCALES {
        let expired = strings
            .get_exact(KEY_ERROR_APPLE_EXPIRED, locale)
            .unwrap_or_default();
        let refused = strings
            .get_exact(KEY_ERROR_APPLE_REFUSED, locale)
            .unwrap_or_default();
        assert!(!expired.is_empty(), "bug: no appleExpired line in {locale}");
        assert!(!refused.is_empty(), "bug: no appleRefused line in {locale}");

        let unstarted = AxumTestRequest::post("/oauth2/login/apple/callback")
            .form(&[("state", "s"), ("code", "c")])
            .header("accept-language", locale)
            .send(f.routes())
            .await;
        refused_without_session(&unstarted);
        let body = unstarted.body_text();
        assert!(
            body.contains(&escape_html_attribute(&expired)),
            "{locale}: {body}"
        );

        let started = f.start().await;
        let denied = AxumTestRequest::post("/oauth2/login/apple/callback")
            .form(&[
                ("state", started.state.as_str()),
                ("error", "invalid_request"),
            ])
            .header("cookie", &started.cookie)
            .header("accept-language", locale)
            .send(f.routes())
            .await;
        refused_without_session(&denied);
        let body = denied.body_text();
        assert!(
            body.contains(&escape_html_attribute(&refused)),
            "{locale}: {body}"
        );
    }
    assert!(f.apple.token_requests().is_empty(), "Apple never called");
}

#[tokio::test]
async fn a_refused_code_is_a_refusal_and_a_failing_apple_a_fault_neither_echoing_its_body() {
    let f = Fixture::new().await;
    let (logs, guard) = capture_logs();
    for (status, body, page) in [
        (400, r#"{"error":"invalid_grant"}"#.to_owned(), REFUSED_PAGE),
        (
            500,
            format!(r#"{{"error":"server_error","detail":"{SENTINEL}"}}"#),
            "Apple sign-in is unavailable right now",
        ),
        (
            502,
            format!("<html>{SENTINEL}</html>"),
            "Apple sign-in is unavailable right now",
        ),
    ] {
        let started = f.start().await;
        f.apple.set_error(status, &body);
        let code = fresh_code();
        let callback = f
            .callback(
                Some(&started.cookie),
                &[("state", &started.state), ("code", &code)],
            )
            .await;
        refused_without_session(&callback);
        let text = callback.body_text();
        assert!(text.contains(page), "{status}: {text}");
        assert!(!text.contains(SENTINEL), "{status}");
    }
    drop(guard);
    for line in logs.events() {
        assert!(!line.event.contains(SENTINEL), "{line:?}");
        assert!(
            line.fields.values().all(|v| !v.contains(SENTINEL)),
            "{line:?}"
        );
    }
}

/// As with Google, a newcomer goes to the form that renders the bot check.
#[tokio::test]
async fn with_a_sign_up_check_a_newcomer_from_apple_is_sent_to_the_create_account_form() {
    let mut f = Fixture::new().await;
    f.resources = with_bot_check(&f.resources, HumanCheckVerdict::Passed);

    let callback = f
        .sign_in(
            |n| AppleIdClaims::issued("001057.apple.newcomer", "apple.newcomer@icloud.com", n),
            None,
        )
        .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    assert_eq!(
        callback.header("location"),
        Some(f.resources.account_service().create_account_url().as_str()),
        "the web app's create-account form"
    );
    assert!(session(&callback).is_none(), "no session cookie");
    assert!(
        f.user("apple.newcomer@icloud.com").await.is_none(),
        "no user row"
    );
}

// ── D: configuration, the page, and the CSRF layer ───────────────────────────

#[tokio::test]
async fn unconfigured_or_off_https_neither_route_answers_and_the_page_has_no_button() {
    let unconfigured = resources_with(OAuth2ServerConfig {
        issuer_url: ISSUER.to_owned(),
        mcp_resource_url: MCP_RESOURCE.to_owned(),
        ..OAuth2ServerConfig::default()
    })
    .await;
    let plain_http = Fixture::with("http://app.example.test", true).await;
    for resources in [&unconfigured, &plain_http.resources] {
        let client_id = register(resources, vec![REDIRECT.to_owned()]).await;
        let query = authorize_query(&client_id);
        let start = AxumTestRequest::get(&format!("/oauth2/login/apple?{query}"))
            .send(oauth2_routes(resources))
            .await;
        let callback = AxumTestRequest::post("/oauth2/login/apple/callback")
            .form(&[("state", "s"), ("code", "c")])
            .send(oauth2_routes(resources))
            .await;
        for response in [start, callback] {
            assert_eq!(response.status(), 404, "{}", response.body_text());
            assert!(response.header("location").is_none());
            assert!(response.body_text().contains("not available"));
        }
        let page = AxumTestRequest::get(&format!("/oauth2/login?{query}"))
            .header("accept-language", "en")
            .send(oauth2_routes(resources))
            .await
            .body_text();
        assert!(!page.contains("<span>Continue with Apple</span>"), "{page}");
        assert!(!page.contains("/oauth2/login/apple"), "{page}");
    }
    assert!(
        plain_http.apple.token_requests().is_empty(),
        "an HTTP deployment never calls Apple"
    );
}

#[tokio::test]
async fn the_login_page_links_apple_on_the_issuer_host_and_hides_it_until_worded() {
    let f = Fixture::new().await;
    let page = AxumTestRequest::get(&format!("/oauth2/login?{}", authorize_query(&f.client_id)))
        .header("accept-language", "en")
        .send(f.routes())
        .await
        .body_text();
    let expected = format!(
        "https://app.example.test/oauth2/login/apple?{}",
        expected_authorize(&f.client_id).split_once('?').unwrap().1
    );
    assert!(
        page.contains(&format!("href=\"{}\"", expected.replace('&', "&amp;"))),
        "{page}"
    );
    assert!(page.contains("<span>Continue with Apple</span>"), "{page}");
    assert!(page.contains("class=\"btn btn-block btn-apple\""), "{page}");

    // The pinned catalogue words the button in every language the page speaks.
    let strings = &f.resources.mcp.messaging_strings_registry;
    for locale in SUPPORTED_LOCALES {
        let title = strings.get_exact(KEY_APPLE, locale).unwrap_or_default();
        assert!(!title.is_empty(), "bug: no Apple button title in {locale}");
        let page =
            AxumTestRequest::get(&format!("/oauth2/login?{}", authorize_query(&f.client_id)))
                .header("accept-language", locale)
                .send(f.routes())
                .await
                .body_text();
        assert!(
            page.contains(&format!("<span>{}</span>", escape_html_attribute(&title))),
            "{locale}: {page}"
        );
    }

    // A catalogue that does not word the button draws none at all.
    let unworded = Fixture::with(ISSUER, false).await;
    let page = AxumTestRequest::get(&format!(
        "/oauth2/login?{}",
        authorize_query(&unworded.client_id)
    ))
    .header("accept-language", "en")
    .send(unworded.routes())
    .await
    .body_text();
    assert!(
        !page.contains("class=\"btn btn-block btn-apple\""),
        "{page}"
    );
    assert!(!page.contains("/oauth2/login/apple"), "{page}");
}

/// Apple names no sign-in time, and none is asked for any more: a step-up's
/// or an agent-write grant's approval is confirmed with a passkey on the
/// consent screen (carnet#1849). So a request that needs one goes to Apple
/// like any other and comes back to its consent screen, which asks for the
/// passkey (here, passkeys being off, says they are not available and offers
/// no Allow), and the step-up's login page offers Apple.
#[tokio::test]
async fn a_step_up_or_agent_write_request_signs_in_with_apple_to_its_consent_screen() {
    let f = Fixture::new().await;
    let strings = &f.resources.mcp.messaging_strings_registry;
    for key in STEP_UP_SCREEN_KEYS
        .iter()
        .chain([&KEY_SIGN_IN_STEP_UP_REASON])
    {
        strings.update(
            key,
            "en",
            format!("{key} (test wording)"),
            "test".to_owned(),
        );
    }
    word_agent_write_in(strings, &["en"]);
    helpers::passkey::word_passkey_lines(&f.resources, &SUPPORTED_LOCALES);
    let athlete = f.account("stepup.athlete@icloud.com", true).await;
    let app = ProviderToolRouter::build_http_app(&f.resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 41_883))));

    let one_off = format!(
        "{}&scope={}",
        authorize_query(&f.client_id),
        urlencoding::encode(&format!(
            "{STEP_UP_PRESET_SCOPE} {STEP_UP_STREAM_SCOPE}labs.summary"
        ))
    );
    let agent_write = format!(
        "{}&authorization_details={}&resource={}&dpop_jkt={}",
        authorize_query(&f.client_id),
        urlencoding::encode(&json!([write_detail("dpop")]).to_string()),
        urlencoding::encode(
            &f.resources
                .common
                .config
                .oauth2_server
                .agent_write_resource_url()
        ),
        urlencoding::encode(&A.thumbprint().unwrap()),
    );
    for (case, query) in [
        ("one-off question", &one_off),
        ("agent-write grant", &agent_write),
    ] {
        let started = started(
            &AxumTestRequest::get(&format!("/oauth2/login/apple?{query}"))
                .send(app.clone())
                .await,
        );
        f.apple.set_id_token(&f.signer.mint(&AppleIdClaims::issued(
            "001234.stepup.0001",
            &athlete.email,
            &started.nonce,
        )));
        let code = fresh_code();
        let callback = AxumTestRequest::post("/oauth2/login/apple/callback")
            .header("cookie", &started.cookie)
            .form(&[("state", started.state.as_str()), ("code", code.as_str())])
            .send(app.clone())
            .await;
        assert_eq!(callback.status(), 303, "{case}: {}", callback.body_text());
        let location = callback.header("location").unwrap().to_owned();
        assert!(
            location.starts_with("/oauth2/authorize?"),
            "bug: {case}: Apple did not return to the request: {location}"
        );
        let jwt = session(&callback).expect("an Apple session");
        let screen = AxumTestRequest::get(&location)
            .header("cookie", &format!("{SESSION}={jwt}"))
            .send(app.clone())
            .await;
        assert_eq!(
            screen.status(),
            200,
            "bug: {case}: an Apple session did not reach the consent screen: {:?}",
            screen.header("location")
        );
        let page = screen.body_text();
        assert!(
            page.contains(r#"action="/oauth2/consent""#),
            "bug: {case}: not the consent screen: {page}"
        );
        assert!(
            page.contains("passkey-unavailable")
                && page.contains("passkeys are not available on this server"),
            "bug: {case}: the screen does not say the passkey it needs is unavailable: {page}"
        );
        assert!(
            !page.contains(r#"value="approve""#),
            "bug: {case}: the screen offers Allow that nothing can confirm: {page}"
        );
    }

    let ordinary =
        AxumTestRequest::get(&format!("/oauth2/login?{}", authorize_query(&f.client_id)))
            .header("accept-language", "en")
            .send(app.clone())
            .await
            .body_text();
    assert!(
        ordinary.contains("/oauth2/login/apple"),
        "an ordinary sign-in offers Apple: {ordinary}"
    );
    let step_up = AxumTestRequest::get(&format!("/oauth2/login?{one_off}&step_up=1"))
        .header("accept-language", "en")
        .send(app.clone())
        .await
        .body_text();
    assert!(
        step_up.contains(&format!("{KEY_SIGN_IN_STEP_UP_REASON} (test wording)")),
        "the page is the step-up's: {step_up}"
    );
    assert!(
        step_up.contains("/oauth2/login/apple"),
        "bug: a step-up page hides Apple, which now reaches its consent screen: {step_up}"
    );
}

/// The whole sign-in through the server's own router: Apple's form POST
/// arrives cross-site with the web app's valid session cookie riding along
/// (`SameSite=None` on HTTPS) and no `X-CSRF-Token`, and still reaches the
/// accept page a new account meets before consent. Without the exemption the
/// CSRF layer answers 401.
#[tokio::test]
async fn the_production_router_takes_apples_cross_site_post_through_to_the_accept_page() {
    let f = Fixture::new().await;
    f.allow("router.athlete@icloud.com").await;
    let app = ProviderToolRouter::build_http_app(&f.resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 41_882))));
    let other = f.account("someone.else@icloud.com", true).await;
    let web_session = f
        .resources
        .auth
        .auth_manager
        .generate_token(&other, &f.resources.auth.jwks_manager)
        .unwrap();

    let started = started(
        &AxumTestRequest::get(&format!(
            "/oauth2/login/apple?{}",
            authorize_query(&f.client_id)
        ))
        .send(app.clone())
        .await,
    );
    f.apple.set_id_token(&f.signer.mint(&AppleIdClaims::issued(
        "001234.router.0007",
        "router.athlete@icloud.com",
        &started.nonce,
    )));
    let code = fresh_code();
    let callback = AxumTestRequest::post("/oauth2/login/apple/callback")
        .header(
            "cookie",
            &format!("{}; {}={web_session}", started.cookie, auth_cookie_name()),
        )
        .form(&[("state", started.state.as_str()), ("code", code.as_str())])
        .send(app.clone())
        .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    let location = callback.header("location").unwrap().to_owned();
    assert_eq!(location, expected_authorize(&f.client_id));
    let jwt = session(&callback).unwrap();

    // A new Apple account accepts the Terms and the Privacy Policy before
    // consent (carnet#1081): the production router serves the accept page.
    let accept = AxumTestRequest::get(&location)
        .header("cookie", &format!("{SESSION}={jwt}"))
        .send(app)
        .await;
    assert_eq!(accept.status(), 200, "{}", accept.body_text());
    let page = accept.body_text();
    assert!(page.contains("action=\"/oauth2/legal-accept\""), "{page}");
    assert!(page.contains("name=\"csrf_token\""), "{page}");
}

// ── E: deleting the account revokes it at Apple ──────────────────────────────

pub(crate) async fn delete(
    f: &Fixture,
    user: User,
    apple: Option<&AppleOidcClient>,
) -> UserRemoval {
    let repos = &f.resources.common.repos;
    remove_user(
        repos,
        None,
        &ExternalIdentities {
            firebase: None,
            apple,
        },
        None,
        None,
        &acting_on(repos, &AccountCaller::account_holder(user.id), user.id).await,
    )
    .await
    .unwrap()
}

pub(crate) async fn apple_account(f: &Fixture, sub: &str, email: &str) -> User {
    f.allow(email).await;
    let callback = f
        .sign_in(|nonce| AppleIdClaims::issued(sub, email, nonce), None)
        .await;
    assert_eq!(callback.status(), 303, "{}", callback.body_text());
    f.user(email).await.unwrap()
}

#[tokio::test]
async fn deleting_the_account_revokes_its_apple_refresh_token_at_apple() {
    let f = Fixture::new().await;
    let user = apple_account(&f, "001234.delete.0008", "leaving@icloud.com").await;
    let client = AppleOidcClient::new(f.apple.config());

    let (logs, guard) = capture_logs();
    let UserRemoval::Removed(report) = delete(&f, user, Some(&client)).await else {
        panic!("the account is removed");
    };
    drop(guard);

    let revocations = f.apple.revocations();
    assert_eq!(revocations.len(), 1);
    assert_eq!(revocations[0]["token"], APPLE_REFRESH_TOKEN);
    assert_eq!(revocations[0]["token_type_hint"], "refresh_token");
    assert_eq!(revocations[0]["client_id"], APPLE_SERVICES_ID);
    assert_eq!(report.apple_sign_in.len(), 1);
    assert!(report.apple_sign_in[0].confirmed());
    assert!(
        report
            .ledger
            .not_deleted
            .iter()
            .all(|line| !line.starts_with("apple_sign_in_grant")),
        "{:?}",
        report.ledger.not_deleted
    );
    assert!(f.user("leaving@icloud.com").await.is_none());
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
}

#[tokio::test]
async fn an_unconfirmed_revocation_never_keeps_the_account_and_the_receipt_says_so() {
    let f = Fixture::new().await;
    let refused = apple_account(&f, "001234.delete.0009", "refused@icloud.com").await;
    f.apple.refuse_revocations();
    let client = AppleOidcClient::new(f.apple.config());
    let UserRemoval::Removed(report) = delete(&f, refused, Some(&client)).await else {
        panic!("the account is removed");
    };
    assert_eq!(report.apple_sign_in[0].outcome, "invalid_request");
    assert!(
        report
            .ledger
            .not_deleted
            .iter()
            .any(|line| line.starts_with(
                "apple_sign_in_grant: Apple did not confirm the revocation (invalid_request)"
            )),
        "{:?}",
        report.ledger.not_deleted
    );
    assert!(f.user("refused@icloud.com").await.is_none());

    // Apple unreachable, and Apple not configured here: deleted all the same.
    let unreachable = apple_account(&f, "001234.delete.0010", "offline@icloud.com").await;
    let mut config: AppleSignInConfig = f.apple.config();
    config.revocation_endpoint = "http://127.0.0.1:9/auth/revoke".to_owned();
    let offline = AppleOidcClient::new(config);
    let UserRemoval::Removed(report) = delete(&f, unreachable, Some(&offline)).await else {
        panic!("the account is removed");
    };
    assert_eq!(report.apple_sign_in[0].outcome, "unreachable");
    assert!(f.user("offline@icloud.com").await.is_none());

    let unconfigured = apple_account(&f, "001234.delete.0011", "noconfig@icloud.com").await;
    let UserRemoval::Removed(report) = delete(&f, unconfigured, None).await else {
        panic!("the account is removed");
    };
    assert_eq!(report.apple_sign_in[0].outcome, "not_configured");
    assert!(f.user("noconfig@icloud.com").await.is_none());
}
