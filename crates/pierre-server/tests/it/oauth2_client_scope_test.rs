// ABOUTME: Pins the scope a dynamically registered OAuth client may be granted, from registration to minted token
// ABOUTME: The defaulted scope is persisted, names are checked against the vocabulary, and admin is never delegated
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # What an anonymously registered client can be granted
//!
//! Registration used to store `scope = NULL` while telling the client its
//! grant was the default, and the authorization endpoint read NULL as "no
//! restriction" — so any client registered anonymously could be authorized
//! for `fitness:write profile:write admin`, although `admin` is documented as
//! never delegated. Every test below asserts the granted scope itself: on the
//! old code each one reads a wider grant than it pins.

use pierre_test_support::account::accept_current_terms;

use crate::common;
use secrecy::{ExposeSecret, SecretString};

use base64::{engine::general_purpose, Engine as _};
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::auth::AuthManager;
use pierre_auth::config::OAuth2ServerConfig;
use pierre_auth::oauth2_server::client_registration::ClientRegistrationManager;
use pierre_auth::oauth2_server::endpoints::{OAuth2AuthorizationServer, OAuth2Repositories};
use pierre_auth::oauth2_server::models::{
    AuthorizeRequest, ClientRegistrationRequest, ClientRegistrationResponse, OAuth2Client,
    OAuth2RefreshToken, TokenRequest,
};
use pierre_core::constants::oauth2_client_retention::MAX_PENDING_REGISTRATIONS;
use pierre_core::models::{PendingClientLimits, PendingClientStore, Tenant, TenantId, User};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_database::backends::{factory::Database, DatabaseProvider};
use pierre_database::database::generate_encryption_key;
use pierre_test_support::db::create_test_db_with_key;
use sha2::{Digest, Sha256};
use std::sync::Arc;

const REDIRECT: &str = "https://app.example.com/callback";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

struct Env {
    database: Arc<Database>,
    auth_manager: Arc<AuthManager>,
    server: OAuth2AuthorizationServer,
    registration: ClientRegistrationManager,
}

async fn env() -> Env {
    let database = Arc::new(
        create_test_db_with_key(generate_encryption_key().to_vec())
            .await
            .unwrap(),
    );
    database.migrate().await.unwrap();
    let auth_manager = Arc::new(AuthManager::new(24));
    let repos = database.repositories();
    let server = OAuth2AuthorizationServer::new(
        OAuth2Repositories::from(&**repos),
        auth_manager.clone(),
        common::get_shared_test_jwks(),
        30,
        vec![OAuth2ServerConfig::default().mcp_resource_url],
    );
    let registration = ClientRegistrationManager::new(repos.oauth2_server.clone());
    Env {
        database,
        auth_manager,
        server,
        registration,
    }
}

fn registration_request(scope: Option<&str>) -> ClientRegistrationRequest {
    ClientRegistrationRequest {
        redirect_uris: vec![REDIRECT.to_owned()],
        client_name: Some("Scope Test Client".to_owned()),
        client_uri: None,
        grant_types: None,
        response_types: None,
        scope: scope.map(str::to_owned),
    }
}

async fn register(env: &Env, scope: Option<&str>) -> ClientRegistrationResponse {
    env.registration
        .register_client(registration_request(scope), MAX_PENDING_REGISTRATIONS)
        .await
        .unwrap()
}

async fn stored_scope(env: &Env, client_id: &str) -> Option<String> {
    env.database
        .repositories()
        .oauth2_server
        .get_client(client_id)
        .await
        .unwrap()
        .expect("the client row exists")
        .scope
}

async fn athlete(env: &Env, email: &str) -> User {
    let user = User::new(
        email.to_owned(),
        "hash".to_owned(),
        Some("Scoped".to_owned()),
    );
    let repos = env.database.repositories();
    repos.users.create(&user).await.unwrap();
    accept_current_terms(repos, user.id).await.unwrap();
    repos
        .tenants
        .create(&Tenant {
            id: TenantId::generate(),
            name: "Scope Tenant".to_owned(),
            slug: format!("tenant-{}", user.id),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user.id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    user
}

fn challenge() -> String {
    general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER.as_bytes()))
}

fn authorize_request(client_id: &str, scope: Option<&str>) -> AuthorizeRequest {
    AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.to_owned(),
        redirect_uri: REDIRECT.to_owned(),
        scope: scope.map(str::to_owned),
        state: None,
        code_challenge: Some(challenge()),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    }
}

/// The `scope` claim of a minted access token, as the resource server reads it.
fn token_grant(env: &Env, access_token: &str) -> Vec<OAuthScope> {
    let claims = env
        .auth_manager
        .validate_token(access_token, &common::get_shared_test_jwks())
        .unwrap();
    OAuthScope::parse_granted(&claims.scope)
}

// ============================================================================
// Registration
// ============================================================================

#[tokio::test]
async fn registration_without_a_scope_persists_every_delegable_scope_as_its_ceiling() {
    let env = env().await;
    let client = register(&env, None).await;

    let every = "fitness:read fitness:write profile:read profile:write";
    assert_eq!(client.scope.as_deref(), Some(every));
    assert_eq!(
        stored_scope(&env, &client.client_id).await.as_deref(),
        Some(every),
        "the row holds what the response promised, not NULL"
    );
    assert!(
        !every.contains("admin"),
        "the unscoped ceiling never holds admin"
    );
}

#[tokio::test]
async fn registration_stores_a_requested_scope_in_canonical_form() {
    let env = env().await;
    let client = register(&env, Some("profile:write fitness:read fitness:read")).await;

    assert_eq!(client.scope.as_deref(), Some("fitness:read profile:write"));
    assert_eq!(
        stored_scope(&env, &client.client_id).await.as_deref(),
        Some("fitness:read profile:write")
    );
}

/// A spec-following client asks for everything `scopes_supported` lists plus
/// `offline_access`, the OIDC name for "I will refresh". The name is accepted
/// and grants nothing: the stored and minted grant is the four real scopes.
#[tokio::test]
async fn a_client_asking_for_every_published_scope_is_granted_the_real_ones() {
    let env = env().await;
    let user = athlete(&env, "offline-access@example.com").await;
    let everything = "fitness:read fitness:write profile:read profile:write offline_access";

    let client = register(&env, Some(everything)).await;
    let real = "fitness:read fitness:write profile:read profile:write";
    assert_eq!(client.scope.as_deref(), Some(real));

    let code = env
        .server
        .authorize(
            authorize_request(&client.client_id, Some(everything)),
            Some(user.id),
            None,
        )
        .await
        .unwrap()
        .code;
    let token = env
        .server
        .token(TokenRequest {
            grant_type: "authorization_code".to_owned(),
            code: Some(code),
            redirect_uri: Some(REDIRECT.to_owned()),
            client_id: client.client_id,
            client_secret: client.client_secret,
            scope: None,
            refresh_token: None,
            code_verifier: Some(VERIFIER.to_owned()),
            resource: None,
        })
        .await
        .unwrap();
    assert_eq!(token.scope.as_deref(), Some(real));
    assert!(token.refresh_token.is_some(), "a refresh token is issued");
}

#[tokio::test]
async fn registration_refuses_admin_and_names_outside_the_vocabulary() {
    let env = env().await;

    for (scope, named) in [
        ("fitness:read admin", "'admin' scope is never delegated"),
        (
            "read:fitness write:fitness",
            "unknown OAuth scope 'read:fitness'",
        ),
    ] {
        let refused = env
            .registration
            .register_client(registration_request(Some(scope)), MAX_PENDING_REGISTRATIONS)
            .await
            .expect_err("the registration must be refused");
        assert_eq!(refused.error, "invalid_client_metadata", "for {scope}");
        let description = refused.error_description.unwrap_or_default();
        assert!(description.contains(named), "for {scope}: {description}");
    }
}

// ============================================================================
// Authorization
// ============================================================================

#[tokio::test]
async fn an_unscoped_client_may_be_authorized_for_a_write_scope_it_asks_for() {
    let env = env().await;
    let user = athlete(&env, "scope-unscoped@example.com").await;
    let client = register(&env, None).await;

    env.server
        .authorize(
            authorize_request(&client.client_id, Some("fitness:read fitness:write")),
            Some(user.id),
            None,
        )
        .await
        .expect("an unscoped client's ceiling covers every delegable scope");
}

#[tokio::test]
async fn a_client_is_refused_a_grant_outside_the_scope_it_registered() {
    let env = env().await;
    let user = athlete(&env, "scope-default@example.com").await;
    let client = register(&env, Some("fitness:read")).await;

    let refused = env
        .server
        .authorize(
            authorize_request(&client.client_id, Some("fitness:read fitness:write")),
            Some(user.id),
            None,
        )
        .await
        .expect_err("fitness:write is outside the registered scope");
    assert_eq!(refused.error, "invalid_scope");
    assert!(refused
        .error_description
        .unwrap_or_default()
        .contains("'fitness:write'"));
}

#[tokio::test]
async fn admin_is_never_authorized_even_for_a_row_registered_before_the_check() {
    let env = env().await;
    let user = athlete(&env, "scope-legacy@example.com").await;
    let repos = env.database.repositories();

    // Rows the old registration wrote: NULL, and every published scope
    // including `admin` (what a spec-following MCP client asked for).
    for (client_id, scope) in [
        ("legacy_null_client", None),
        (
            "legacy_admin_client",
            Some("fitness:read fitness:write profile:read profile:write admin"),
        ),
    ] {
        let stored = repos
            .oauth2_server
            .store_pending_client(
                &OAuth2Client {
                    id: uuid::Uuid::new_v4().to_string(),
                    client_id: client_id.to_owned(),
                    client_secret_hash: "unused".to_owned(),
                    redirect_uris: vec![REDIRECT.to_owned()],
                    grant_types: vec!["authorization_code".to_owned()],
                    response_types: vec!["code".to_owned()],
                    client_name: None,
                    client_uri: None,
                    scope: scope.map(str::to_owned),
                    created_at: Timestamp::now(),
                    expires_at: None,
                },
                &PendingClientLimits::ceiling(u64::MAX),
            )
            .await
            .unwrap();
        assert_eq!(
            stored,
            PendingClientStore::Stored { evicted: 0 },
            "no ceiling can refuse a client under u64::MAX"
        );

        // A request naming admin is checked without it (carnet#1511, Q20):
        // admin is granted only by an admin ticking Admin access at consent,
        // never by a request, whatever the client registered.
        let code = env
            .server
            .authorize(
                authorize_request(client_id, Some("fitness:read admin")),
                Some(user.id),
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("the rest of the request is authorized: {e:?}"))
            .code;
        let minted = env
            .database
            .repositories()
            .oauth2_server
            .peek_auth_code(&code, client_id, REDIRECT, Timestamp::now())
            .await
            .unwrap()
            .expect("the code is live");
        assert_eq!(
            minted.scope.as_deref(),
            Some("fitness:read"),
            "admin never reaches the code, for {client_id}"
        );
    }

    // NULL reads as the default the client was told it had: read and write,
    // never `admin`.
    let code = env
        .server
        .authorize(
            authorize_request("legacy_null_client", None),
            Some(user.id),
            None,
        )
        .await
        .expect("a NULL row is the default grant")
        .code;
    let minted = repos
        .oauth2_server
        .peek_auth_code(&code, "legacy_null_client", REDIRECT, Timestamp::now())
        .await
        .unwrap()
        .expect("the code is live");
    assert_eq!(
        minted.scope.as_deref(),
        Some("fitness:read fitness:write profile:read profile:write"),
        "a NULL row grants the read-and-write default, never admin"
    );
}

#[tokio::test]
async fn an_authorization_without_a_scope_carries_the_default_grant_into_the_token() {
    let env = env().await;
    let user = athlete(&env, "scope-omitted@example.com").await;
    let client = register(&env, None).await;

    let code = env
        .server
        .authorize(
            authorize_request(&client.client_id, None),
            Some(user.id),
            None,
        )
        .await
        .unwrap()
        .code;
    let token = env
        .server
        .token(TokenRequest {
            grant_type: "authorization_code".to_owned(),
            code: Some(code),
            redirect_uri: Some(REDIRECT.to_owned()),
            client_id: client.client_id,
            client_secret: client.client_secret,
            scope: None,
            refresh_token: None,
            code_verifier: Some(VERIFIER.to_owned()),
            resource: None,
        })
        .await
        .unwrap();

    assert_eq!(
        token.scope.as_deref(),
        Some("fitness:read fitness:write profile:read profile:write")
    );
    assert_eq!(
        token_grant(&env, token.access_token.expose_secret()),
        OAuthScope::default_grant(),
        "the token carries the grant the consent screen showed, not an empty one"
    );
}

#[tokio::test]
async fn a_refresh_token_holding_admin_mints_a_token_without_it() {
    let env = env().await;
    let user = athlete(&env, "scope-refresh@example.com").await;
    let client = register(&env, None).await;
    let tenant = env
        .database
        .repositories()
        .tenants
        .list_for_user(user.id)
        .await
        .unwrap();

    // A refresh token holding `admin`, for an athlete who is no admin and a
    // grant bound to no platform resource: the mint reads both live.
    env.database
        .repositories()
        .oauth2_server
        .store_refresh_token(&OAuth2RefreshToken {
            token: SecretString::from("legacy-refresh-token-with-admin"),
            client_id: client.client_id.clone(),
            user_id: user.id,
            tenant_id: tenant[0].id.to_string(),
            scope: Some("fitness:read admin".to_owned()),
            expires_at: Timestamp::now() + Elapsed::days(30),
            created_at: Timestamp::now(),
            revoked: false,
            family_id: "test-family".to_owned(),
            family_created_at: Some(Timestamp::now()),
            resource: None,
            client_grant_id: None,
            dpop_jkt: None,
        })
        .await
        .unwrap();

    let token = env
        .server
        .token(TokenRequest {
            grant_type: "refresh_token".to_owned(),
            code: None,
            redirect_uri: None,
            client_id: client.client_id,
            client_secret: client.client_secret,
            scope: None,
            refresh_token: Some(SecretString::from("legacy-refresh-token-with-admin")),
            code_verifier: None,
            resource: None,
        })
        .await
        .unwrap();

    assert_eq!(token.scope.as_deref(), Some("fitness:read"));
    let grant = token_grant(&env, token.access_token.expose_secret());
    assert_eq!(grant, vec![OAuthScope::FitnessRead]);
    assert!(
        !OAuthScope::is_self_grant(&grant),
        "every delegated token stays narrower than the athlete's own grant"
    );
}

/// A family holding `admin` with no recorded start has no day to keep, so it
/// is not continued at all (carnet#1511, Q20): nothing is minted.
#[tokio::test]
async fn a_refresh_family_holding_admin_with_no_recorded_start_mints_nothing() {
    let env = env().await;
    let user = athlete(&env, "scope-refresh-legacy@example.com").await;
    let client = register(&env, None).await;
    let tenant = env
        .database
        .repositories()
        .tenants
        .list_for_user(user.id)
        .await
        .unwrap();
    env.database
        .repositories()
        .oauth2_server
        .store_refresh_token(&OAuth2RefreshToken {
            token: SecretString::from("legacy-refresh-token-with-admin-no-start"),
            client_id: client.client_id.clone(),
            user_id: user.id,
            tenant_id: tenant[0].id.to_string(),
            scope: Some("fitness:read admin".to_owned()),
            expires_at: Timestamp::now() + Elapsed::days(30),
            created_at: Timestamp::now(),
            revoked: false,
            family_id: "test-family-no-start".to_owned(),
            family_created_at: None,
            resource: None,
            client_grant_id: None,
            dpop_jkt: None,
        })
        .await
        .unwrap();

    let refused = env
        .server
        .token(TokenRequest {
            grant_type: "refresh_token".to_owned(),
            code: None,
            redirect_uri: None,
            client_id: client.client_id,
            client_secret: client.client_secret,
            scope: None,
            refresh_token: Some(SecretString::from(
                "legacy-refresh-token-with-admin-no-start",
            )),
            code_verifier: None,
            resource: None,
        })
        .await
        .expect_err("an admin family with no start is not continued");
    assert_eq!(
        refused.error, "invalid_grant",
        "bug: a refused admin family is not invalid_grant"
    );
}

// ============================================================================
// Client credentials
// ============================================================================

/// A client the server provisioned for the `client_credentials` grant with
/// `scope`. Self-service registration refuses that grant, so the row is stored
/// the way the server stores its own machine clients.
async fn machine_client(env: &Env, scope: &str) -> ClientRegistrationResponse {
    use argon2::password_hash::{rand_core::OsRng, PasswordHasher, SaltString};

    let secret = "machine-client-secret";
    let hash = argon2::Argon2::default()
        .hash_password(secret.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string();
    let client_id = format!("machine_{}", uuid::Uuid::new_v4().simple());
    env.database
        .repositories()
        .oauth2_server
        .store_client(&OAuth2Client {
            id: uuid::Uuid::new_v4().to_string(),
            client_id: client_id.clone(),
            client_secret_hash: hash,
            redirect_uris: Vec::new(),
            grant_types: vec!["client_credentials".to_owned()],
            response_types: Vec::new(),
            client_name: Some("Machine".to_owned()),
            client_uri: None,
            scope: Some(scope.to_owned()),
            created_at: Timestamp::now(),
            expires_at: None,
        })
        .await
        .unwrap();
    ClientRegistrationResponse {
        client_id,
        client_secret: SecretString::from(secret),
        client_id_issued_at: None,
        client_secret_expires_at: None,
        auth_method: "client_secret_post".to_owned(),
        redirect_uris: Vec::new(),
        grant_types: vec!["client_credentials".to_owned()],
        response_types: Vec::new(),
        client_name: None,
        client_uri: None,
        scope: Some(scope.to_owned()),
    }
}

fn client_credentials_request(
    client: &ClientRegistrationResponse,
    scope: Option<&str>,
) -> TokenRequest {
    TokenRequest {
        grant_type: "client_credentials".to_owned(),
        code: None,
        redirect_uri: None,
        client_id: client.client_id.clone(),
        client_secret: client.client_secret.clone(),
        scope: scope.map(str::to_owned),
        refresh_token: None,
        code_verifier: None,
        resource: None,
    }
}

#[tokio::test]
async fn client_credentials_refuses_a_scope_outside_the_vocabulary() {
    let env = env().await;
    let client = machine_client(&env, "fitness:read fitness:write").await;

    // `goals:write` is the name the A2A card used to advertise. It used to be
    // dropped silently and the rest minted, so the caller never learned why
    // its write tools were refused.
    let refusal = env
        .server
        .token(client_credentials_request(
            &client,
            Some("fitness:read goals:write"),
        ))
        .await
        .unwrap_err();

    assert_eq!(refusal.error, "invalid_scope");
    assert!(
        refusal
            .error_description
            .as_deref()
            .is_some_and(|description| description.contains("goals:write")),
        "the refusal names the unknown scope: {refusal:?}"
    );
}

#[tokio::test]
async fn client_credentials_refuses_a_scope_the_client_never_registered() {
    let env = env().await;
    let client = machine_client(&env, "fitness:read").await;

    let refusal = env
        .server
        .token(client_credentials_request(
            &client,
            Some("fitness:read fitness:write"),
        ))
        .await
        .unwrap_err();

    assert_eq!(refusal.error, "invalid_scope");
    assert!(refusal
        .error_description
        .as_deref()
        .is_some_and(|description| description.contains("fitness:write")));
}

#[tokio::test]
async fn client_credentials_mints_exactly_the_registered_scope_it_asked_for() {
    let env = env().await;
    let client = machine_client(&env, "fitness:read fitness:write").await;

    let token = env
        .server
        .token(client_credentials_request(
            &client,
            Some("fitness:write fitness:read"),
        ))
        .await
        .unwrap();

    assert_eq!(token.scope.as_deref(), Some("fitness:read fitness:write"));
    assert_eq!(
        token_grant(&env, token.access_token.expose_secret()),
        vec![OAuthScope::FitnessRead, OAuthScope::FitnessWrite]
    );
}

#[tokio::test]
async fn client_credentials_naming_no_scope_gets_read_access_only() {
    let env = env().await;
    let client = machine_client(
        &env,
        "fitness:read fitness:write profile:read profile:write",
    )
    .await;

    // No athlete consented to writing for a client acting for itself, so the
    // read-and-write default an assistant is issued is not what it gets,
    // whatever its registered ceiling allows.
    for scope in [None, Some(""), Some("offline_access")] {
        let token = env
            .server
            .token(client_credentials_request(&client, scope))
            .await
            .unwrap();
        assert_eq!(
            token.scope.as_deref(),
            Some("fitness:read profile:read"),
            "bug: a client_credentials request naming {scope:?} was granted more than read"
        );
        assert_eq!(
            token_grant(&env, token.access_token.expose_secret()),
            OAuthScope::read_only_grant(),
            "bug: the token for {scope:?} carries a grant other than read-only"
        );
    }
}

// ============================================================================
// Metadata
// ============================================================================

#[test]
fn scopes_supported_publishes_only_what_a_client_can_be_granted() {
    // A spec-following MCP client registers and authorizes with exactly this
    // list, so a name the server refuses here would fail every connection.
    assert_eq!(
        OAuthScope::advertised_as_str(),
        vec![
            "fitness:read",
            "fitness:write",
            "profile:read",
            "profile:write",
            "offline_access"
        ]
    );
}

#[tokio::test]
async fn a_read_only_client_naming_no_scope_still_signs_in_read_only() {
    let env = env().await;
    let user = athlete(&env, "scope-narrowed@example.com").await;
    let client = register(&env, Some("fitness:read profile:read")).await;

    let code = env
        .server
        .authorize(
            authorize_request(&client.client_id, None),
            Some(user.id),
            None,
        )
        .await
        .expect("the default is narrowed to the registration, not refused")
        .code;
    let minted = env
        .database
        .repositories()
        .oauth2_server
        .peek_auth_code(&code, &client.client_id, REDIRECT, Timestamp::now())
        .await
        .unwrap()
        .expect("the code is live");
    assert_eq!(minted.scope.as_deref(), Some("fitness:read profile:read"));

    // A scope the client names itself is refused, never narrowed.
    let refused = env
        .server
        .authorize(
            authorize_request(&client.client_id, Some("fitness:write")),
            Some(user.id),
            None,
        )
        .await
        .expect_err("a named scope outside the registration is refused");
    assert_eq!(refused.error, "invalid_scope");
}
