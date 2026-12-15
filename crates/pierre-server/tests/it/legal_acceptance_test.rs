// ABOUTME: Terms and privacy acceptance with the 16+ confirmation, end to end: the doors that record it, the accept screen, the hosted page
// ABOUTME: Every receipt is read back from its table, and a deleted account's receipts are shown to outlive it (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! What an acceptance does, and what it never does:
//!
//! 1. the web sign-up records the standing row and its receipt; a stale
//!    version or an unconfirmed age refuses with `accept_legal_terms` and
//!    creates nothing;
//! 2. a door with no box records nothing, and the session says the account
//!    owes an acceptance;
//! 3. the accept screen's `POST /api/user/legal-acceptance` records it and
//!    clears what is owed, a Pending account included;
//! 4. an acceptance of other versions than the current ones is owed again;
//! 5. the hosted sign-in shows its accept page before any code, and issues
//!    one only after the acceptance;
//! 6. the account's deletion takes the standing row and leaves the receipts,
//!    and its deletion receipt says so.

use crate::common;
use crate::held_group_invite_test::{auth_routes, bearer, body_of};
use crate::helpers;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use base64::{engine::general_purpose, Engine as _};
use common::{acting_on, create_test_server_resources, create_test_tenant};
use helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use helpers::consent_form::review_digest;
use pierre_auth::dto::auth::LoginRequest;
use pierre_auth::oauth2_server::client_registration::ClientRegistrationManager;
use pierre_auth::oauth2_server::models::ClientRegistrationRequest;
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_core::constants::legal::{
    LEGAL_EFFECTIVE_AT, PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION,
};
use pierre_core::constants::oauth2_client_retention::MAX_PENDING_REGISTRATIONS;
use pierre_core::models::{
    LegalAcceptanceSource, LegalAcceptanceSurface, LegalRequirement, User, UserStatus,
    LEGAL_ACCEPTANCE_ACTION,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::admin_ops::AccountCaller;
use pierre_services::user_removal::{remove_user, ExternalIdentities, UserRemoval};
use secrecy::SecretString;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

const PASSWORD: &str = "securePassword123";
const STALE: &str = "2000-01-01";

/// One stored receipt, as its columns hold it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Receipt {
    pub terms_version: String,
    pub privacy_version: String,
    pub source: String,
    pub surface: String,
    pub locale: Option<String>,
}

const RECEIPTS_SQL: &str = "SELECT terms_version, privacy_version, source, surface, locale \
     FROM legal_acceptance_events WHERE CAST(user_id AS TEXT) = $1 ORDER BY id";

/// Every receipt of `user_id`, oldest first, read straight from the table:
/// the proof of acceptance is what the table holds, not what a route answers.
pub(crate) async fn receipts(resources: &ServerContext, user_id: Uuid) -> Vec<Receipt> {
    use sqlx::Row;
    macro_rules! read {
        ($pool:expr) => {
            sqlx::query(RECEIPTS_SQL)
                .bind(user_id.to_string())
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| Receipt {
                    terms_version: row.get("terms_version"),
                    privacy_version: row.get("privacy_version"),
                    source: row.get("source"),
                    surface: row.get("surface"),
                    locale: row.get("locale"),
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

const STANDING_ROWS_SQL: &str =
    "SELECT COUNT(*) AS n FROM legal_acceptances WHERE CAST(user_id AS TEXT) = $1";

/// How many standing rows `user_id` has, read straight from the table: a
/// missing account reads as owing whatever the table still holds.
async fn standing_rows(resources: &ServerContext, user_id: Uuid) -> i64 {
    use sqlx::Row;
    macro_rules! count {
        ($pool:expr) => {
            sqlx::query(STANDING_ROWS_SQL)
                .bind(user_id.to_string())
                .fetch_one($pool)
                .await
                .unwrap()
                .get::<i64, _>("n")
        };
    }
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => count!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => count!(db.pool()),
    }
}

/// A receipt of the current versions from `source` in `surface`.
pub(crate) fn current_receipt(
    source: LegalAcceptanceSource,
    surface: LegalAcceptanceSurface,
    locale: Option<&str>,
) -> Receipt {
    Receipt {
        terms_version: TERMS_ACCEPTANCE_VERSION.to_owned(),
        privacy_version: PRIVACY_ACCEPTANCE_VERSION.to_owned(),
        source: source.as_str().to_owned(),
        surface: surface.as_str().to_owned(),
        locale: locale.map(str::to_owned),
    }
}

/// What a form sends for the current versions with the age confirmed: the
/// web app's sign-up box, ticked.
pub(crate) fn current_box() -> Value {
    json!({
        "terms_version": TERMS_ACCEPTANCE_VERSION,
        "privacy_version": PRIVACY_ACCEPTANCE_VERSION,
        "age_16_plus": true,
        "locale": "fr",
    })
}

/// `POST /api/auth/register` with `legal` as the form's box, when given.
async fn register(
    resources: &Arc<ServerContext>,
    email: &str,
    legal: Option<Value>,
) -> AxumTestResponse {
    let mut body = json!({ "email": email, "password": PASSWORD });
    if let Some(legal) = legal {
        body["legal_acceptance"] = legal;
    }
    AxumTestRequest::post("/api/auth/register")
        .json(&body)
        .send(auth_routes(resources))
        .await
}

async fn account(resources: &ServerContext, email: &str) -> Option<User> {
    resources
        .common
        .repos
        .users
        .get_by_email(email)
        .await
        .unwrap()
}

/// The `legal` object a sign-in answers with. A freshly registered account
/// is Pending, which `/api/auth/session` refuses, while a sign-in still
/// answers it (as the waiting screen reads it).
async fn signed_in_legal(resources: &ServerContext, email: &str, password: &str) -> Value {
    let login = resources
        .auth_routes_context()
        .account_service()
        .login(LoginRequest {
            email: email.to_owned(),
            password: SecretString::from(password),
            timezone: None,
        })
        .await
        .unwrap();
    serde_json::to_value(login.user).unwrap()["legal"].clone()
}

/// The session's `legal` object, as `GET /api/auth/session` answers an
/// active account.
async fn session_legal(resources: &Arc<ServerContext>, user: &User) -> Value {
    let response = AxumTestRequest::get("/api/auth/session")
        .header("authorization", &bearer(resources, user).await)
        .send(auth_routes(resources))
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());
    body_of(&response.body_text())["user"]["legal"].clone()
}

/// `POST /api/user/legal-acceptance` as `user`'s app.
async fn accept(resources: &Arc<ServerContext>, user: &User, body: Value) -> (u16, Value) {
    let response = AxumTestRequest::post("/api/user/legal-acceptance")
        .header("authorization", &bearer(resources, user).await)
        .json(&body)
        .send(auth_routes(resources))
        .await;
    (response.status(), body_of(&response.body_text()))
}

/// Make `user_id`'s standing acceptance one of other versions, as it stands
/// after a version bump.
async fn accepted_stale(resources: &ServerContext, user_id: Uuid) {
    resources
        .common
        .repos
        .legal_acceptances
        .record_legal_acceptance(
            user_id,
            STALE,
            PRIVACY_ACCEPTANCE_VERSION,
            LegalAcceptanceSource::Gate,
            LegalAcceptanceSurface::Web,
            None,
        )
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// 1. The web sign-up
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_web_sign_up_records_the_standing_row_and_its_receipt() {
    let resources = create_test_server_resources().await.unwrap();
    let email = "signs-up@legal.test";
    let response = register(&resources, email, Some(current_box())).await;
    assert_eq!(response.status(), 201, "{}", response.body_text());

    let user = account(&resources, email)
        .await
        .expect("the account exists");
    let standing = resources
        .common
        .repos
        .legal_acceptances
        .get_legal_standing(user.id)
        .await
        .unwrap()
        .accepted
        .expect("bug: the sign-up's acceptance must be stored");
    assert!(
        LegalRequirement::CURRENT.is_met_by(&standing),
        "bug: the sign-up must store the current versions: {standing:?}"
    );
    assert_eq!(
        receipts(&resources, user.id).await,
        vec![current_receipt(
            LegalAcceptanceSource::Signup,
            LegalAcceptanceSurface::Web,
            Some("fr"),
        )],
        "bug: one receipt from the web sign-up"
    );
    let legal = signed_in_legal(&resources, email, PASSWORD).await;
    assert_eq!(legal["outstanding"], false, "{legal}");
    assert_eq!(
        legal["accepted"]["terms_version"], TERMS_ACCEPTANCE_VERSION,
        "{legal}"
    );
}

#[tokio::test]
async fn a_stale_form_or_an_unconfirmed_age_refuses_and_creates_nothing() {
    let resources = create_test_server_resources().await.unwrap();
    let mut stale = current_box();
    stale["terms_version"] = json!(STALE);
    let mut underage = current_box();
    underage["age_16_plus"] = json!(false);

    for (email, legal) in [
        ("stale@legal.test", stale),
        ("underage@legal.test", underage),
    ] {
        let response = register(&resources, email, Some(legal)).await;
        assert_eq!(response.status(), 400, "{}", response.body_text());
        let body = body_of(&response.body_text());
        assert_eq!(
            body["details"]["action"], LEGAL_ACCEPTANCE_ACTION,
            "bug: the refusal tells the client to show the accept screen: {body}"
        );
        assert_eq!(
            body["details"]["required"]["privacy_version"], PRIVACY_ACCEPTANCE_VERSION,
            "{body}"
        );
        assert!(
            account(&resources, email).await.is_none(),
            "bug: a refused acceptance must create no account"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. A door with no box
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sign_up_without_the_box_records_nothing_and_owes_it() {
    let resources = create_test_server_resources().await.unwrap();
    let email = "no-box@legal.test";
    let response = register(&resources, email, None).await;
    assert_eq!(response.status(), 201, "{}", response.body_text());
    let user = account(&resources, email).await.unwrap();

    assert!(
        receipts(&resources, user.id).await.is_empty(),
        "bug: an acceptance nobody gave must never be recorded"
    );
    let legal = signed_in_legal(&resources, email, PASSWORD).await;
    assert_eq!(legal["outstanding"], true, "{legal}");
    assert_eq!(
        legal["blocking"], true,
        "bug: an account that never accepted has no acceptance in force: {legal}"
    );
    assert_eq!(legal["accepted"], Value::Null, "{legal}");
    assert_eq!(
        legal["required"],
        json!({
            "terms_version": TERMS_ACCEPTANCE_VERSION,
            "privacy_version": PRIVACY_ACCEPTANCE_VERSION,
            "min_age": 16,
            "terms_url": "https://dravr.ai/terms",
            "privacy_url": "https://dravr.ai/privacy",
            "effective_at": LEGAL_EFFECTIVE_AT,
        }),
        "{legal}"
    );
}

// ---------------------------------------------------------------------------
// 3. The accept screen
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_accept_screen_records_and_clears_what_is_owed() {
    let resources = create_test_server_resources().await.unwrap();
    let email = "accepts-later@legal.test";
    register(&resources, email, None).await;
    let user = account(&resources, email).await.unwrap();

    let mut body = current_box();
    body["surface"] = json!("ios");
    let (status, legal) = accept(&resources, &user, body).await;
    assert_eq!(status, 200, "{legal}");
    assert_eq!(legal["outstanding"], false, "{legal}");
    assert_eq!(
        receipts(&resources, user.id).await,
        vec![current_receipt(
            LegalAcceptanceSource::Gate,
            LegalAcceptanceSurface::Ios,
            Some("fr"),
        )]
    );
    assert_eq!(
        signed_in_legal(&resources, email, PASSWORD).await["outstanding"],
        false,
        "bug: the sign-in must no longer ask"
    );
}

#[tokio::test]
async fn a_pending_account_reaches_the_accept_screen() {
    let resources = create_test_server_resources().await.unwrap();
    let mut user = User::new(
        "pending@legal.test".to_owned(),
        "hash".to_owned(),
        Some("Pending".to_owned()),
    );
    user.user_status = UserStatus::Pending;
    resources.common.repos.users.create(&user).await.unwrap();

    let mut body = current_box();
    body["surface"] = json!("web");
    let (status, legal) = accept(&resources, &user, body).await;
    assert_eq!(
        status, 200,
        "bug: a Pending account accepts before it is approved: {legal}"
    );
    assert_eq!(legal["outstanding"], false, "{legal}");
}

#[tokio::test]
async fn the_accept_screen_refuses_a_stale_form_and_the_server_surface() {
    let resources = create_test_server_resources().await.unwrap();
    let email = "refused@legal.test";
    register(&resources, email, None).await;
    let user = account(&resources, email).await.unwrap();

    let mut stale = current_box();
    stale["privacy_version"] = json!(STALE);
    stale["surface"] = json!("web");
    let (status, body) = accept(&resources, &user, stale).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["details"]["action"], LEGAL_ACCEPTANCE_ACTION, "{body}");

    let mut server = current_box();
    server["surface"] = json!("server");
    let (status, body) = accept(&resources, &user, server).await;
    assert_eq!(status, 400, "bug: no person accepts as the server: {body}");

    assert!(
        receipts(&resources, user.id).await.is_empty(),
        "bug: a refused acceptance must record nothing"
    );
}

// ---------------------------------------------------------------------------
// 4. A version bump
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_acceptance_of_other_versions_is_owed_again() {
    let resources = create_test_server_resources().await.unwrap();
    let (user, _) = create_test_tenant(&resources, "bumped@legal.test")
        .await
        .unwrap();
    assert_eq!(
        session_legal(&resources, &user).await["outstanding"],
        false,
        "the fixture accepted the current versions"
    );

    accepted_stale(&resources, user.id).await;
    let legal = session_legal(&resources, &user).await;
    assert_eq!(
        legal["outstanding"], true,
        "bug: a bumped version must be asked again: {legal}"
    );
    assert_eq!(legal["accepted"]["terms_version"], STALE, "{legal}");
}

// ---------------------------------------------------------------------------
// 5. The hosted sign-in
// ---------------------------------------------------------------------------

const REDIRECT: &str = "https://client.example.test/callback";
const STATE: &str = "legal-accept-state";
const VERIFIER: &str = "legal-accept-pkce-verifier-0123456789-abcdefghijklmnopqrst";

/// The server's own HTTP composition, CSRF layer included.
pub(crate) fn app(resources: &Arc<ServerContext>) -> axum::Router {
    ProviderToolRouter::build_http_app(resources)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_647))))
}

pub(crate) async fn register_client(resources: &Arc<ServerContext>) -> String {
    ClientRegistrationManager::new(resources.common.repos.oauth2_server.clone())
        .register_client(
            ClientRegistrationRequest {
                redirect_uris: vec![REDIRECT.to_owned()],
                client_name: Some("Legal accept client".to_owned()),
                client_uri: None,
                grant_types: None,
                response_types: None,
                scope: None,
            },
            MAX_PENDING_REGISTRATIONS,
        )
        .await
        .unwrap()
        .client_id
}

fn challenge() -> String {
    general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()))
}

pub(crate) fn authorize_uri(client_id: &str) -> String {
    format!(
        "/oauth2/authorize?response_type=code&client_id={}&redirect_uri={}&state={STATE}&code_challenge={}&code_challenge_method=S256",
        urlencoding::encode(client_id),
        urlencoding::encode(REDIRECT),
        challenge(),
    )
}

fn csrf_token(page: &str) -> String {
    page.split("name=\"csrf_token\" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("the form carries its token: {page}"))
        .to_owned()
}

/// Post the accept page's form, ticked or not, with `token`, naming
/// `terms_version` as the Terms version the page showed.
async fn submit_accept(
    resources: &Arc<ServerContext>,
    client_id: &str,
    cookie: &str,
    token: &str,
    ticked: bool,
    terms_version: &str,
) -> AxumTestResponse {
    let challenge = challenge();
    let mut form = vec![
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT),
        ("state", STATE),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("csrf_token", token),
        ("terms_version", terms_version),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
    ];
    if ticked {
        form.push(("legal_accept", "yes"));
    }
    AxumTestRequest::post("/oauth2/legal-accept")
        .header("cookie", cookie)
        .form(&form)
        .send(app(resources))
        .await
}

#[tokio::test]
async fn the_hosted_sign_in_withholds_the_code_until_the_acceptance() {
    common::init_server_config();
    let resources = create_test_server_resources().await.unwrap();
    let client_id = register_client(&resources).await;
    let (user, session) = create_test_tenant(&resources, "hosted@legal.test")
        .await
        .unwrap();
    accepted_stale(&resources, user.id).await;
    let cookie = format!("{}={session}", auth_cookie_name());

    // The accept page, not the consent screen, and no redirect to the client.
    let page = AxumTestRequest::get(&authorize_uri(&client_id))
        .header("cookie", &cookie)
        .send(app(&resources))
        .await;
    assert_eq!(page.status(), 200, "{}", page.text());
    let html = page.text();
    assert!(
        html.contains("action=\"/oauth2/legal-accept\""),
        "bug: an account that owes an acceptance meets the accept page: {html}"
    );
    assert!(
        !html.contains("action=\"/oauth2/consent\""),
        "bug: the consent screen must wait for the acceptance"
    );
    let token = csrf_token(&html);
    // The fixture's seeded receipt and the stale one.
    let before = receipts(&resources, user.id).await.len();

    // A form from another page, and a form without its box, record nothing.
    let forged = submit_accept(
        &resources,
        &client_id,
        &cookie,
        "forged",
        true,
        TERMS_ACCEPTANCE_VERSION,
    )
    .await;
    assert!(
        forged
            .header("location")
            .is_none_or(|l| !l.contains("code=")),
        "bug: a forged form must not lead to a code"
    );
    let unticked = submit_accept(
        &resources,
        &client_id,
        &cookie,
        &token,
        false,
        TERMS_ACCEPTANCE_VERSION,
    )
    .await;
    assert_eq!(unticked.status(), 200, "{}", unticked.text());
    assert!(
        unticked.text().contains("action=\"/oauth2/legal-accept\""),
        "bug: an unticked box shows the page again"
    );
    // A page rendered before a version moved is shown again with the
    // current version, and records nothing.
    let stale_page = submit_accept(&resources, &client_id, &cookie, &token, true, STALE).await;
    assert_eq!(stale_page.status(), 200, "{}", stale_page.text());
    let stale_html = stale_page.text();
    assert!(
        stale_html.contains(&format!(
            "name=\"terms_version\" value=\"{TERMS_ACCEPTANCE_VERSION}\""
        )),
        "bug: a stale page is shown again naming the current version: {stale_html}"
    );
    assert_eq!(
        receipts(&resources, user.id).await.len(),
        before,
        "bug: a forged, unticked or stale form must record nothing"
    );

    // An approval posted straight to the consent form, with the accept
    // page's token, meets the accept page and no code.
    let challenge_value = challenge();
    let skipped = AxumTestRequest::post("/oauth2/consent")
        .header("cookie", &cookie)
        .form(&[
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", REDIRECT),
            ("state", STATE),
            ("code_challenge", challenge_value.as_str()),
            ("code_challenge_method", "S256"),
            ("decision", "approve"),
            ("csrf_token", token.as_str()),
        ])
        .send(app(&resources))
        .await;
    assert!(
        skipped
            .header("location")
            .is_none_or(|l| !l.contains("code=")),
        "bug: the consent form must not issue a code before the acceptance"
    );
    let skipped_html = skipped.text();
    assert!(
        skipped_html.contains("action=\"/oauth2/legal-accept\""),
        "bug: an approval that skipped the accept page meets it: {skipped_html}"
    );

    // The ticked form records the acceptance and goes back to authorize.
    let accepted = submit_accept(
        &resources,
        &client_id,
        &cookie,
        &token,
        true,
        TERMS_ACCEPTANCE_VERSION,
    )
    .await;
    assert_eq!(accepted.status(), 303, "{}", accepted.text());
    let back = accepted.header("location").expect("a redirect").to_owned();
    assert!(back.starts_with("/oauth2/authorize?"), "{back}");
    assert!(!back.contains("code="), "{back}");
    let mut after = receipts(&resources, user.id).await;
    assert_eq!(after.len(), before + 1, "{after:?}");
    let hosted = after.pop().unwrap();
    assert_eq!(
        (hosted.source.as_str(), hosted.surface.as_str()),
        ("hosted_gate", "mcp_client"),
        "{hosted:?}"
    );
    assert_eq!(hosted.terms_version, TERMS_ACCEPTANCE_VERSION);

    // The same request now reaches the consent screen, and its approval the
    // code.
    let consent = AxumTestRequest::get(&back)
        .header("cookie", &cookie)
        .send(app(&resources))
        .await;
    assert_eq!(consent.status(), 200, "{}", consent.text());
    let consent_html = consent.text();
    assert!(
        consent_html.contains("action=\"/oauth2/consent\""),
        "{consent_html}"
    );
    let consent_token = csrf_token(&consent_html);
    let (digest_field, digest) = review_digest(&consent_html);
    let challenge = challenge();
    let approved = AxumTestRequest::post("/oauth2/consent")
        .header("cookie", &cookie)
        .form(&[
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", REDIRECT),
            ("state", STATE),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("decision", "approve"),
            ("csrf_token", consent_token.as_str()),
            (digest_field, digest.as_str()),
        ])
        .send(app(&resources))
        .await;
    assert_eq!(approved.status(), 303, "{}", approved.text());
    let location = Url::parse(approved.header("location").unwrap()).unwrap();
    assert!(
        location.query_pairs().any(|(key, _)| key == "code"),
        "the accepted account is issued its code: {location}"
    );
}

// ---------------------------------------------------------------------------
// 6. Deletion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_deleted_accounts_receipts_outlive_it_and_its_standing_row_goes() {
    let resources = create_test_server_resources().await.unwrap();
    let email = "deleted@legal.test";
    register(&resources, email, Some(current_box())).await;
    let user = account(&resources, email).await.unwrap();
    let repos = &resources.common.repos;

    let removal = remove_user(
        repos,
        None,
        &ExternalIdentities::default(),
        None,
        None,
        &acting_on(repos, &AccountCaller::account_holder(user.id), user.id).await,
    )
    .await
    .unwrap();
    let UserRemoval::Removed(report) = removal else {
        panic!("the account is removed: {removal:?}");
    };

    assert!(repos.users.get_global(user.id).await.unwrap().is_none());
    assert_eq!(
        standing_rows(&resources, user.id).await,
        0,
        "bug: the standing row goes with the account"
    );
    assert_eq!(
        receipts(&resources, user.id).await,
        vec![current_receipt(
            LegalAcceptanceSource::Signup,
            LegalAcceptanceSurface::Web,
            Some("fr"),
        )],
        "bug: the receipts are the proof of acceptance and must outlive the account"
    );
    assert!(
        report
            .ledger
            .not_deleted
            .iter()
            .any(|copy| copy.starts_with("legal_acceptance_events:")),
        "bug: the deletion receipt must name the receipts it kept: {:?}",
        report.ledger.not_deleted
    );
}
