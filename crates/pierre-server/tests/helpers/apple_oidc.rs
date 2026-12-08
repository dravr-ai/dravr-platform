// ABOUTME: A local stand-in for Sign in with Apple's token, key and revocation endpoints, for the hosted Apple sign-in
// ABOUTME: Checks every client secret against the test key as Apple does, spends each code once, and records each revocation
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(dead_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! The authorization server talks to Apple three ways: it exchanges the code
//! at `/auth/token`, fetches the keys the ID token is signed with from
//! `/auth/keys`, and revokes a refresh token at `/auth/revoke` when the
//! account is deleted. [`AppleStub`] serves all three from one local
//! listener. Apple's sign-in page is never contacted — a test reads the
//! `state` and `nonce` from the redirect to it and posts the callback itself.
//!
//! Both endpoints Apple authenticates refuse a client secret that is not
//! what Apple accepts: an ES256 JWT, raw R‖S signature, under the Services
//! ID's key id, issued by the team to `https://appleid.apple.com` about the
//! Services ID, valid at most six months. The key is a P-256 key generated
//! for each stub, so no private key is committed.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use pierre_auth::admin::jwks::{JsonWebKey, JsonWebKeySet};
use pierre_auth::config::AppleSignInConfig;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;

use super::google_token::now_secs;

/// Where the start sends the athlete in tests; never contacted.
pub(crate) const APPLE_AUTHORIZE: &str = "https://appleid.apple.test/auth/authorize";
/// The Services ID the tests configure (Apple's `client_id`).
pub(crate) const APPLE_SERVICES_ID: &str = "ai.dravr.test.signin";
/// The primary App ID (the iOS bundle id) the tests configure for
/// notifications.
pub(crate) const APPLE_APP_ID: &str = "ai.dravr.test.app";
/// The Apple Developer Team ID.
pub(crate) const APPLE_TEAM_ID: &str = "TESTTEAM01";
/// The Sign in with Apple key id.
pub(crate) const APPLE_KEY_ID: &str = "TESTKEY001";
/// The issuer Apple's ID tokens carry.
pub(crate) const APPLE_ISSUER: &str = "https://appleid.apple.com";
/// The refresh token the stub issues with each code, unless told otherwise.
pub(crate) const APPLE_REFRESH_TOKEN: &str = "r.apple-test-refresh-token-6c1f";

/// Apple's longest client secret lifetime: six months, in seconds.
const MAX_CLIENT_SECRET_SECS: u64 = 15_777_000;

/// The claims of an Apple ID token, every one optional so a test can leave
/// any of them out; the two booleans as raw JSON, since Apple sends them as
/// booleans or as strings.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct AppleIdClaims {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email_verified: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_private_email: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce_supported: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<u64>,
}

impl AppleIdClaims {
    /// What Apple issues our Services ID for `email` (verified, sent as the
    /// string `"true"` as Apple often does) under account `sub`, for the
    /// sign-in that minted `nonce`, valid for ten minutes.
    #[must_use]
    pub(crate) fn issued(sub: &str, email: &str, nonce: &str) -> Self {
        let now = now_secs();
        Self {
            iss: Some(APPLE_ISSUER.to_owned()),
            aud: Some(APPLE_SERVICES_ID.to_owned()),
            sub: Some(sub.to_owned()),
            email: Some(email.to_owned()),
            email_verified: Some(json!("true")),
            is_private_email: Some(json!("false")),
            nonce: Some(nonce.to_owned()),
            nonce_supported: Some(true),
            exp: Some(now + 600),
            iat: Some(now),
        }
    }
}

/// What the token endpoint answers next.
#[derive(Clone)]
enum Answer {
    /// 200 with this ID token, and this refresh token when given
    Tokens(String, Option<String>),
    /// This status and raw body
    Error(u16, String),
}

/// What the revocation endpoint answers.
#[derive(Clone, Copy)]
enum Revoke {
    /// 200, empty body: revoked or already invalid
    Ok,
    /// 400 `{"error":"invalid_request"}`
    Refuse,
}

struct StubState {
    token_requests: Vec<HashMap<String, String>>,
    revocations: Vec<HashMap<String, String>>,
    spent_codes: HashSet<String>,
    answer: Option<Answer>,
    revoke: Revoke,
    keys: Vec<JsonWebKey>,
    client_secret_key: DecodingKey,
}

/// Apple's token, key and revocation endpoints, on a local listener.
pub(crate) struct AppleStub {
    /// `http://127.0.0.1:<port>`
    pub base: String,
    /// The Sign in with Apple key, as the `.p8` file holds it
    pub private_key_pem: String,
    state: Arc<Mutex<StubState>>,
}

/// A fresh P-256 key: its PKCS#8 PEM, and the key that verifies what it signs.
fn generate_key() -> (String, DecodingKey) {
    let rng = SystemRandom::new();
    let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der.as_ref(), &rng).unwrap();
    let point = pair.public_key().as_ref();
    assert_eq!(point.len(), 65, "an uncompressed P-256 point");
    let decoding = DecodingKey::from_ec_components(
        &URL_SAFE_NO_PAD.encode(&point[1..33]),
        &URL_SAFE_NO_PAD.encode(&point[33..65]),
    )
    .unwrap();
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(der.as_ref())
    );
    (pem, decoding)
}

impl AppleStub {
    /// Serve the three endpoints, `keys` as Apple's ID token signing keys.
    pub(crate) async fn serve(keys: Vec<JsonWebKey>) -> Self {
        let (private_key_pem, client_secret_key) = generate_key();
        let state = Arc::new(Mutex::new(StubState {
            token_requests: Vec::new(),
            revocations: Vec::new(),
            spent_codes: HashSet::new(),
            answer: None,
            revoke: Revoke::Ok,
            keys,
            client_secret_key,
        }));
        let app = Router::new()
            .route("/auth/token", post(token))
            .route("/auth/keys", get(certs))
            .route("/auth/revoke", post(revoke))
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        Self {
            base: format!("http://{addr}"),
            private_key_pem,
            state,
        }
    }

    /// The Services ID the authorization server is configured with, pointed
    /// at this stub.
    #[must_use]
    pub(crate) fn config(&self) -> AppleSignInConfig {
        let mut config = AppleSignInConfig::from_values(
            Some(APPLE_SERVICES_ID),
            Some(APPLE_TEAM_ID),
            Some(APPLE_KEY_ID),
            Some(&self.private_key_pem),
        )
        .expect("the generated key signs");
        APPLE_AUTHORIZE.clone_into(&mut config.authorization_endpoint);
        config.token_endpoint = format!("{}/auth/token", self.base);
        config.revocation_endpoint = format!("{}/auth/revoke", self.base);
        config.jwks_url = format!("{}/auth/keys", self.base);
        config
    }

    /// Answer the next code exchanges with `id_token` and the stub's refresh token.
    pub(crate) fn set_id_token(&self, id_token: &str) {
        self.state.lock().unwrap().answer = Some(Answer::Tokens(
            id_token.to_owned(),
            Some(APPLE_REFRESH_TOKEN.to_owned()),
        ));
    }

    /// Answer the next code exchanges with `id_token` and `refresh_token`.
    pub(crate) fn set_tokens(&self, id_token: &str, refresh_token: Option<&str>) {
        self.state.lock().unwrap().answer = Some(Answer::Tokens(
            id_token.to_owned(),
            refresh_token.map(str::to_owned),
        ));
    }

    /// Answer the next code exchanges with `status` and `body`.
    pub(crate) fn set_error(&self, status: u16, body: &str) {
        self.state.lock().unwrap().answer = Some(Answer::Error(status, body.to_owned()));
    }

    /// Refuse every revocation from now on with a 400.
    pub(crate) fn refuse_revocations(&self) {
        self.state.lock().unwrap().revoke = Revoke::Refuse;
    }

    /// Accept every revocation from now on, as Apple does once it is back.
    pub(crate) fn accept_revocations(&self) {
        self.state.lock().unwrap().revoke = Revoke::Ok;
    }

    /// Every form the token endpoint received, in order.
    #[must_use]
    pub(crate) fn token_requests(&self) -> Vec<HashMap<String, String>> {
        self.state.lock().unwrap().token_requests.clone()
    }

    /// Every form the revocation endpoint accepted, in order.
    #[must_use]
    pub(crate) fn revocations(&self) -> Vec<HashMap<String, String>> {
        self.state.lock().unwrap().revocations.clone()
    }
}

/// The claims of a client secret, as Apple reads them.
#[derive(Deserialize)]
struct ClientSecretClaims {
    iss: String,
    sub: String,
    iat: u64,
    exp: u64,
}

/// Whether `form` authenticates our Services ID as Apple requires.
fn authenticates(form: &HashMap<String, String>, key: &DecodingKey) -> bool {
    let (Some(client_id), Some(secret)) = (form.get("client_id"), form.get("client_secret")) else {
        return false;
    };
    if client_id != APPLE_SERVICES_ID {
        return false;
    }
    let Ok(header) = decode_header(secret) else {
        return false;
    };
    if header.alg != Algorithm::ES256 || header.kid.as_deref() != Some(APPLE_KEY_ID) {
        return false;
    }
    let signature = secret.rsplit('.').next().unwrap_or_default();
    if URL_SAFE_NO_PAD.decode(signature).map(|s| s.len()) != Ok(64) {
        return false;
    }
    let mut validation = Validation::new(Algorithm::ES256);
    validation.set_audience(&["https://appleid.apple.com"]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    let Ok(data) = decode::<ClientSecretClaims>(secret, key, &validation) else {
        return false;
    };
    let claims = data.claims;
    claims.iss == APPLE_TEAM_ID
        && claims.sub == APPLE_SERVICES_ID
        && claims.exp > claims.iat
        && claims.exp - claims.iat <= MAX_CLIENT_SECRET_SECS
}

fn invalid_client() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": "invalid_client"})),
    )
        .into_response()
}

async fn token(
    State(state): State<Arc<Mutex<StubState>>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let mut state = state.lock().unwrap();
    state.token_requests.push(form.clone());
    if !authenticates(&form, &state.client_secret_key) {
        return invalid_client();
    }
    let code = form.get("code").cloned().unwrap_or_default();
    // Apple spends a code on its first exchange.
    if !state.spent_codes.insert(code) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    }
    match state.answer.clone() {
        Some(Answer::Tokens(id_token, refresh_token)) => {
            let mut body = json!({
                "access_token": "a.apple-test-access-token",
                "token_type": "Bearer",
                "expires_in": 3600,
                "id_token": id_token,
            });
            if let Some(refresh_token) = refresh_token {
                body["refresh_token"] = json!(refresh_token);
            }
            Json(body).into_response()
        }
        Some(Answer::Error(status, body)) => (
            StatusCode::from_u16(status).unwrap(),
            [("content-type", "application/json")],
            body,
        )
            .into_response(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "no answer configured").into_response(),
    }
}

async fn revoke(
    State(state): State<Arc<Mutex<StubState>>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let mut state = state.lock().unwrap();
    if !authenticates(&form, &state.client_secret_key) {
        return invalid_client();
    }
    state.revocations.push(form);
    match state.revoke {
        Revoke::Ok => StatusCode::OK.into_response(),
        Revoke::Refuse => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_request"})),
        )
            .into_response(),
    }
}

async fn certs(State(state): State<Arc<Mutex<StubState>>>) -> Json<JsonWebKeySet> {
    Json(JsonWebKeySet {
        keys: state.lock().unwrap().keys.clone(),
    })
}
