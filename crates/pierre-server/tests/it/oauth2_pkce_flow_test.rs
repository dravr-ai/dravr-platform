// ABOUTME: Comprehensive OAuth 2.0 PKCE and authorization flow security tests
// ABOUTME: Validates PKCE enforcement, state replay protection, and auth code security
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_test_support::account::accept_current_terms;

use crate::common;
use secrecy::{ExposeSecret, SecretString};

use base64::{engine::general_purpose, Engine as _};
use dravr_tronc::dates::Timestamp;
use pierre_auth::config::OAuth2ServerConfig;
use pierre_auth::{
    auth::AuthManager,
    oauth2_server::{
        client_registration::ClientRegistrationManager,
        endpoints::OAuth2AuthorizationServer,
        models::{AuthorizeRequest, ClientRegistrationRequest, TokenRequest},
    },
};
use pierre_core::constants::oauth2_client_retention::MAX_PENDING_REGISTRATIONS;
use pierre_core::models::{Tenant, TenantId, User};
use pierre_database::{
    backends::{factory::Database, DatabaseProvider},
    database::generate_encryption_key,
};
use pierre_test_support::db::create_test_db_with_key;
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The refresh-token lifetime the test server is configured with; not the
/// 30-day default, so a hard-coded lifetime would show.
const REFRESH_TOKEN_EXPIRY_DAYS: i64 = 7;

/// Helper to create test database and auth manager
async fn setup_test_env() -> (
    Arc<Database>,
    Arc<AuthManager>,
    OAuth2AuthorizationServer,
    String,
    String,
) {
    let encryption_key = generate_encryption_key().to_vec();

    let database = Arc::new(create_test_db_with_key(encryption_key).await.unwrap());
    database.migrate().await.unwrap();

    let auth_manager = Arc::new(AuthManager::new(24));

    // Create JWKS manager for RS256 token signing
    let jwks_manager = common::get_shared_test_jwks();

    let repos = database.repositories();
    let oauth_server = OAuth2AuthorizationServer::new(
        repos.oauth2_server.clone(),
        repos.tenants.clone(),
        repos.users.clone(),
        repos.legal_acceptances.clone(),
        auth_manager.clone(),
        jwks_manager,
        REFRESH_TOKEN_EXPIRY_DAYS,
        vec![OAuth2ServerConfig::default().mcp_resource_url],
    );
    let registration_manager = ClientRegistrationManager::new(repos.oauth2_server.clone());
    let registration_request = ClientRegistrationRequest {
        redirect_uris: vec!["https://example.com/callback".to_owned()],
        client_name: Some("Test Client".to_owned()),
        client_uri: None,
        grant_types: None,
        response_types: None,
        scope: None,
    };

    let registration_response = registration_manager
        .register_client(registration_request, MAX_PENDING_REGISTRATIONS)
        .await
        .unwrap();

    (
        database,
        auth_manager,
        oauth_server,
        registration_response.client_id,
        registration_response
            .client_secret
            .expose_secret()
            .to_owned(),
    )
}

/// Generate PKCE `code_verifier` (43-128 characters, base64url-encoded random bytes)
fn generate_code_verifier() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut random_bytes = [0u8; 32];
    rng.fill(&mut random_bytes).unwrap();
    general_purpose::URL_SAFE_NO_PAD.encode(random_bytes)
}

/// Generate PKCE `code_challenge` from `code_verifier` using S256 method
fn generate_code_challenge(code_verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    let hash = hasher.finalize();
    general_purpose::URL_SAFE_NO_PAD.encode(hash)
}

/// Create a test user with an associated tenant (required for OAuth authorization)
async fn create_test_user_with_tenant(database: &Database, email: &str) -> User {
    let user = User::new(
        email.to_owned(),
        "hash".to_owned(),
        Some("Test User".to_owned()),
    );
    let repos = database.repositories();
    repos.users.create(&user).await.unwrap();
    accept_current_terms(repos, user.id).await.unwrap();

    // Create tenant with user as owner - this adds user to tenant_users table
    let tenant = Tenant {
        id: TenantId::generate(),
        name: "Test Tenant".to_owned(),
        slug: format!("tenant-{}", user.id),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user.id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    repos.tenants.create(&tenant).await.unwrap();

    user
}

/// Test PKCE enforcement - authorization without `code_challenge` should fail
#[tokio::test]
async fn test_pkce_enforcement_no_code_challenge() {
    let (database, _auth_manager, oauth_server, client_id, _client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Attempt authorization WITHOUT code_challenge (PKCE required)
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id,
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: None, // No PKCE
        code_challenge_method: None,
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let result = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_request");
    assert!(error
        .error_description
        .unwrap()
        .contains("code_challenge is required"));
}

/// Test PKCE enforcement - valid authorization with S256 `code_challenge`
#[tokio::test]
async fn test_pkce_valid_s256_flow() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Authorization with PKCE
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();
    assert_ne!(auth_response.code, "");

    // Token exchange with valid code_verifier
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: None,
        code_verifier: Some(code_verifier),
        resource: None,
    };

    let token_response = oauth_server.token(token_request).await;
    assert!(token_response.is_ok());
}

/// Test PKCE verification - wrong `code_verifier` should fail
#[tokio::test]
async fn test_pkce_invalid_code_verifier() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Authorization with PKCE
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // Token exchange with WRONG code_verifier
    let wrong_verifier = generate_code_verifier(); // Different verifier
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: None,
        code_verifier: Some(wrong_verifier),
        resource: None,
    };

    let result = oauth_server.token(token_request).await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
    assert!(error.error_description.unwrap().contains("code_verifier"));
}

/// Test PKCE - a `code_verifier` of valid length carrying a character outside
/// the RFC 7636 unreserved set is refused on its format, before any challenge
/// comparison
#[tokio::test]
async fn test_pkce_code_verifier_with_invalid_characters() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // 43 characters, the minimum length, ending in '+', which is not unreserved
    let malformed_verifier = format!("{}+", "a".repeat(42));
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: None,
        code_verifier: Some(malformed_verifier),
        resource: None,
    };

    let error = oauth_server.token(token_request).await.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
    assert_eq!(
        error.error_description.as_deref(),
        Some(
            "code_verifier contains invalid characters (RFC 7636: only [A-Z], [a-z], [0-9], -, ., _, ~ allowed)"
        )
    );
}

/// Test PKCE - missing `code_verifier` when `code_challenge` was provided
#[tokio::test]
async fn test_pkce_missing_code_verifier() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Authorization with PKCE
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // Token exchange WITHOUT code_verifier (should fail)
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: None,
        code_verifier: None, // Missing verifier
        resource: None,
    };

    let result = oauth_server.token(token_request).await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
    assert!(error.error_description.unwrap().contains("code_verifier"));
}

/// Test authorization code replay attack - code can only be used once
#[tokio::test]
async fn test_auth_code_replay_prevention() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Authorization with PKCE
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // First token exchange - should succeed
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code.clone()),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id: client_id.clone(),
        client_secret: SecretString::from(client_secret.clone()),
        scope: None,
        refresh_token: None,
        code_verifier: Some(code_verifier.clone()),
        resource: None,
    };

    let first_result = oauth_server.token(token_request).await;
    assert!(first_result.is_ok());

    // Second token exchange with SAME code - should fail (replay attack)
    let replay_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: None,
        code_verifier: Some(code_verifier),
        resource: None,
    };

    let result = oauth_server.token(replay_request).await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
    assert!(error
        .error_description
        .unwrap()
        .contains("Invalid or expired"));
}

/// Test authorization code bound to specific client - cross-client attack prevention
#[tokio::test]
async fn test_auth_code_client_binding() {
    let (database, _auth_manager, oauth_server, client_id, _client_secret) = setup_test_env().await;

    // Register a SECOND client
    let repos = database.repositories();
    let registration_manager = ClientRegistrationManager::new(repos.oauth2_server.clone());
    let second_client_request = ClientRegistrationRequest {
        redirect_uris: vec!["https://example2.com/callback".to_owned()],
        client_name: Some("Second Client".to_owned()),
        client_uri: None,
        grant_types: None,
        response_types: None,
        scope: None,
    };
    let second_client_response = registration_manager
        .register_client(second_client_request, MAX_PENDING_REGISTRATIONS)
        .await
        .unwrap();

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Authorization for FIRST client
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // Attempt token exchange with SECOND client (should fail - cross-client attack)
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example2.com/callback".to_owned()),
        client_id: second_client_response.client_id,
        client_secret: second_client_response.client_secret,
        scope: None,
        refresh_token: None,
        code_verifier: Some(code_verifier),
        resource: None,
    };

    let result = oauth_server.token(token_request).await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
    assert!(error
        .error_description
        .unwrap()
        .contains("Invalid or expired"));
}

/// Test `redirect_uri` exact match requirement
#[tokio::test]
async fn test_redirect_uri_exact_match() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Authorization with exact redirect_uri
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // Token exchange with DIFFERENT redirect_uri (should fail - must match exactly)
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback2".to_owned()), // Different path
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: None,
        code_verifier: Some(code_verifier),
        resource: None,
    };

    let result = oauth_server.token(token_request).await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
    assert!(error
        .error_description
        .unwrap()
        .contains("Invalid or expired"));
}

/// Test refresh token rotation - old token cannot be reused
#[tokio::test]
async fn test_refresh_token_rotation() {
    let (database, _auth_manager, oauth_server, client_id, client_secret) = setup_test_env().await;

    // Create test user with tenant
    let user = create_test_user_with_tenant(&database, "test@example.com").await;

    // Generate PKCE parameters
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);

    // Get authorization code
    let auth_request = AuthorizeRequest {
        response_type: "code".to_owned(),
        client_id: client_id.clone(),
        redirect_uri: "https://example.com/callback".to_owned(),
        scope: Some("fitness:read".to_owned()),
        state: Some("test_state".to_owned()),
        code_challenge: Some(code_challenge),
        code_challenge_method: Some("S256".to_owned()),
        resource: None,
        request_uri: None,
        authorization_details: None,
        dpop_jkt: None,
    };

    let auth_response = oauth_server
        .authorize(auth_request, Some(user.id), None)
        .await
        .unwrap();

    // Exchange for initial token
    let token_request = TokenRequest {
        grant_type: "authorization_code".to_owned(),
        code: Some(auth_response.code),
        redirect_uri: Some("https://example.com/callback".to_owned()),
        client_id: client_id.clone(),
        client_secret: SecretString::from(client_secret.clone()),
        scope: None,
        refresh_token: None,
        code_verifier: Some(code_verifier),
        resource: None,
    };

    let token_response = oauth_server.token(token_request).await.unwrap();
    let old_refresh_token = token_response.refresh_token.unwrap();

    // The token lives the configured lifetime, not a constant of its own.
    let stored = database
        .repositories()
        .oauth2_server
        .get_refresh_token_by_value(old_refresh_token.expose_secret())
        .await
        .unwrap()
        .expect("the issued refresh token is on record");
    let lifetime = stored.expires_at - stored.created_at;
    assert_eq!(lifetime.num_days(), REFRESH_TOKEN_EXPIRY_DAYS);

    // Use refresh token to get new tokens (first refresh - should succeed)
    let refresh_request = TokenRequest {
        grant_type: "refresh_token".to_owned(),
        code: None,
        redirect_uri: None,
        client_id: client_id.clone(),
        client_secret: SecretString::from(client_secret.clone()),
        scope: None,
        refresh_token: Some(old_refresh_token.clone()),
        code_verifier: None,
        resource: None,
    };

    let refresh_response = oauth_server.token(refresh_request).await.unwrap();
    let successor = refresh_response
        .refresh_token
        .expect("a refresh exchange issues a successor");
    assert_ne!(
        successor.expose_secret(),
        old_refresh_token.expose_secret(),
        "the exchange rotates the token"
    );

    // Attempt to reuse OLD refresh token (should fail - token rotation)
    let replay_refresh_request = TokenRequest {
        grant_type: "refresh_token".to_owned(),
        code: None,
        redirect_uri: None,
        client_id: client_id.clone(),
        client_secret: SecretString::from(client_secret.clone()),
        scope: None,
        refresh_token: Some(old_refresh_token),
        code_verifier: None,
        resource: None,
    };

    let result = oauth_server.token(replay_refresh_request).await;
    assert!(result.is_err());
    let error = result.unwrap_err();
    assert_eq!(error.error, "invalid_grant");

    // The replay revoked the whole rotation chain: the successor the
    // legitimate client holds no longer exchanges either.
    let successor_request = TokenRequest {
        grant_type: "refresh_token".to_owned(),
        code: None,
        redirect_uri: None,
        client_id,
        client_secret: SecretString::from(client_secret),
        scope: None,
        refresh_token: Some(successor),
        code_verifier: None,
        resource: None,
    };
    let error = oauth_server.token(successor_request).await.unwrap_err();
    assert_eq!(error.error, "invalid_grant");
}
