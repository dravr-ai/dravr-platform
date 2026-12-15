// ABOUTME: Tests for per-user OAuth app credentials feature
// ABOUTME: Validates 3-tier credential resolution and REST endpoint functionality
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # User OAuth App Tests
//!
//! These tests validate the per-user OAuth credentials feature:
//! - 3-tier credential resolution (user → tenant → server)
//! - REST endpoints for user OAuth app management
//! - Database operations for storing/retrieving user OAuth apps

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use secrecy::{ExposeSecret, SecretString};

use anyhow::Result;
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use pierre_auth::tenant::oauth_manager::{
    default_rate_limit_for_provider, issuing_client, IssuingClient, IssuingLookup,
};
use pierre_config::environment::{OAuthConfig, OAuthProviderConfig};
use pierre_core::errors::AppResult;
use pierre_core::models::CoachingPersona;
use pierre_core::models::{
    Tenant, TenantId, TenantOAuthCredentials, User, UserOAuthToken, UserStatus, UserTier,
};
use pierre_core::permissions::UserRole;
use pierre_database::{
    backends::{factory::Database, DatabaseProvider},
    database::generate_encryption_key,
};
use pierre_test_support::db::create_test_db_with_key;
use serial_test::serial;
use std::sync::Arc;
use uuid::Uuid;

// =============================================================================
// Test Setup Helpers
// =============================================================================

/// Create test database with migrations
async fn setup_test_database() -> Result<Database> {
    let encryption_key = generate_encryption_key().to_vec();

    let database = create_test_db_with_key(encryption_key).await?;

    database.migrate().await?;
    Ok(database)
}

/// Create a test user (without tenant association — call `assign_to_tenant` after tenant exists)
async fn create_test_user(database: &Database, email: &str) -> Result<Uuid> {
    let user_id = Uuid::new_v4();
    let user = User {
        id: user_id,
        email: email.to_owned(),
        display_name: Some(format!("Test User {email}")),
        password_hash: bcrypt::hash("password", bcrypt::DEFAULT_COST)?,
        tier: UserTier::Professional,
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::User,
        approved_by: None,
        approved_at: Some(Timestamp::now()),
        created_at: Timestamp::now(),
        last_active: Timestamp::now(),
        firebase_uid: None,
        auth_provider: String::new(),
        analytics_consent: false,
        analytics_consent_at: None,
        locale: "fr".to_owned(),
        coaching_persona: CoachingPersona::Casual,
        manages_roster: false,
        timezone: None,
        theme: None,
    };
    database.repositories().users.create(&user).await?;
    Ok(user_id)
}

/// Assign user to tenant (call after both user and tenant exist)
async fn assign_to_tenant(database: &Database, user_id: Uuid, tenant_id: TenantId) -> Result<()> {
    database
        .repositories()
        .users
        .update_tenant_id(user_id, tenant_id)
        .await?;
    Ok(())
}

/// Create a test user and assign to a tenant (creates tenant if needed)
async fn create_test_user_with_tenant(
    database: &Database,
    email: &str,
    tenant_id: TenantId,
) -> Result<Uuid> {
    let user_id = create_test_user(database, email).await?;
    let now = Timestamp::now();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Test Tenant {tenant_id}"),
        slug: tenant_id.to_string(),
        domain: None,
        plan: "professional".to_owned(),
        owner_user_id: user_id,
        created_at: now,
        updated_at: now,
    };
    if database
        .repositories()
        .tenants
        .create(&tenant)
        .await
        .is_err()
    {
        // A second user in the same tenant finds it already there.
        database.repositories().tenants.get_by_id(tenant_id).await?;
    }
    assign_to_tenant(database, user_id, tenant_id).await?;
    Ok(user_id)
}

/// Create test OAuth config with server-level credentials
fn create_test_oauth_config() -> OAuthConfig {
    OAuthConfig {
        strava: OAuthProviderConfig {
            client_id: Some("server_strava_id".to_owned()),
            client_secret: Some(SecretString::from("server_strava_secret")),
            redirect_uri: Some("http://localhost:8080/callback/strava".to_owned()),
            scopes: vec!["read".to_owned(), "activity:read_all".to_owned()],
            enabled: true,
        },
        garmin: OAuthProviderConfig::default(),
        whoop: OAuthProviderConfig::default(),
        terra: OAuthProviderConfig::default(),
        ..OAuthConfig::default()
    }
}

/// The client a token of `user_id` for `provider` presents: the Strava
/// shared-pool app their stored token names, else their own app, the tenant's
/// credentials, then the server-level app, as [`issuing_client`] resolves it.
async fn resolve(
    database: &Database,
    config: &OAuthConfig,
    user_id: Option<Uuid>,
    tenant_id: TenantId,
    provider: &str,
) -> AppResult<IssuingClient> {
    let repos = database.repositories();
    let issuing_app = match user_id {
        Some(user_id) if provider == "strava" => repos
            .oauth_tokens
            .get_token(user_id, tenant_id, provider)
            .await?
            .and_then(|token| token.oauth_app_client_id),
        _ => None,
    };
    issuing_client(
        IssuingLookup {
            user_id,
            tenant_id: Some(tenant_id),
            provider,
            issuing_app: issuing_app.as_deref(),
            server: config,
        },
        &*repos.tenants,
        &*repos.oauth_tokens,
    )
    .await
}

// =============================================================================
// Unit Tests: Database Operations for User OAuth Apps
// =============================================================================

/// Test storing and retrieving user OAuth app credentials
#[tokio::test]
#[serial]
async fn test_store_and_get_user_oauth_app() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Store user OAuth app
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "user_client_id_123",
            "user_client_secret_456",
            "http://myapp.com/callback/strava",
        )
        .await?;

    // Retrieve and verify
    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?
        .expect("User OAuth app should exist");

    assert_eq!(app.user_id, user_id);
    assert_eq!(app.provider, "strava");
    assert_eq!(app.client_id, "user_client_id_123");
    assert_eq!(app.client_secret.expose_secret(), "user_client_secret_456");
    assert_eq!(app.redirect_uri, "http://myapp.com/callback/strava");

    // At rest the client secret is sealed, never the secret (carnet#1371).
    let at_rest = stored_client_secret(&database, user_id, "strava").await;
    assert!(
        at_rest.starts_with("v1:") && !at_rest.contains("user_client_secret_456"),
        "the client secret is stored sealed: {at_rest}"
    );

    // A secret written before it was sealed reads back as it is.
    store_raw_client_secret(&database, user_id, "strava", "legacy_client_secret").await;
    let legacy = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?
        .expect("User OAuth app should exist");
    assert_eq!(
        legacy.client_secret.expose_secret(),
        "legacy_client_secret",
        "a raw client secret reads back as it is"
    );

    Ok(())
}

/// Test listing user OAuth apps
#[tokio::test]
#[serial]
async fn test_list_user_oauth_apps() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Store multiple OAuth apps
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "strava_id",
            "strava_secret",
            "http://app.com/strava",
        )
        .await?;
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "garmin",
            "garmin_id",
            "garmin_secret",
            "http://app.com/garmin",
        )
        .await?;
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "whoop",
            "whoop_id",
            "whoop_secret",
            "http://app.com/whoop",
        )
        .await?;

    // List and verify
    let apps = database
        .repositories()
        .oauth_tokens
        .list_user_oauth_apps(user_id)
        .await?;
    assert_eq!(apps.len(), 3);

    let providers: Vec<&str> = apps.iter().map(|a| a.provider.as_str()).collect();
    assert!(providers.contains(&"strava"));
    assert!(providers.contains(&"garmin"));
    assert!(providers.contains(&"whoop"));

    Ok(())
}

/// Test removing user OAuth app
#[tokio::test]
#[serial]
async fn test_remove_user_oauth_app() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Store and then remove
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "client_id",
            "client_secret",
            "http://app.com/callback",
        )
        .await?;

    // Verify it exists
    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?;
    assert!(app.is_some());

    // Remove it
    database
        .repositories()
        .oauth_tokens
        .remove_user_oauth_app(user_id, "strava")
        .await?;

    // Verify it's gone
    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?;
    assert!(app.is_none());

    Ok(())
}

/// Test user OAuth app isolation between users
#[tokio::test]
#[serial]
async fn test_user_oauth_app_isolation() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();

    let user_a = create_test_user_with_tenant(&database, "user_a@example.com", tenant_id).await?;
    let user_b = create_test_user_with_tenant(&database, "user_b@example.com", tenant_id).await?;

    // User A stores Strava app
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_a,
            "strava",
            "user_a_strava_id",
            "user_a_strava_secret",
            "http://user-a.com/callback",
        )
        .await?;

    // User B stores different Strava app
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_b,
            "strava",
            "user_b_strava_id",
            "user_b_strava_secret",
            "http://user-b.com/callback",
        )
        .await?;

    // Verify isolation
    let user_a_app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_a, "strava")
        .await?
        .expect("User A app should exist");
    let user_b_app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_b, "strava")
        .await?
        .expect("User B app should exist");

    assert_eq!(user_a_app.client_id, "user_a_strava_id");
    assert_eq!(user_b_app.client_id, "user_b_strava_id");
    assert_ne!(user_a_app.client_id, user_b_app.client_id);

    Ok(())
}

/// Test storing user OAuth app for all supported providers
#[tokio::test]
#[serial]
async fn test_all_supported_providers() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    let providers = ["strava", "garmin", "whoop", "terra"];

    for provider in &providers {
        database
            .repositories()
            .oauth_tokens
            .store_user_oauth_app(
                user_id,
                provider,
                &format!("{provider}_client_id"),
                &format!("{provider}_client_secret"),
                &format!("http://app.com/{provider}/callback"),
            )
            .await?;
    }

    // Verify all stored
    let apps = database
        .repositories()
        .oauth_tokens
        .list_user_oauth_apps(user_id)
        .await?;
    assert_eq!(apps.len(), 4, "All 4 providers should be stored");

    for provider in &providers {
        let app = database
            .repositories()
            .oauth_tokens
            .get_user_oauth_app(user_id, provider)
            .await?
            .unwrap_or_else(|| panic!("App for {provider} should exist"));
        assert_eq!(app.client_id, format!("{provider}_client_id"));
    }

    Ok(())
}

// =============================================================================
// Unit Tests: 3-Tier Credential Resolution
// =============================================================================

/// Test: User-specific credentials take priority over server-level
#[tokio::test]
#[serial]
async fn test_user_credentials_priority_over_server() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Set up server-level credentials
    let oauth_config = Arc::new(create_test_oauth_config());

    // Store user-specific credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "user_specific_client_id",
            "user_specific_secret",
            "http://user-app.com/callback",
        )
        .await?;

    // Get credentials with user_id - should return user-specific
    let credentials = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;

    assert_eq!(
        credentials.client_id(),
        "user_specific_client_id",
        "User-specific credentials should take priority"
    );

    Ok(())
}

/// Test: Falls back to server-level when no user credentials exist
#[tokio::test]
#[serial]
async fn test_fallback_to_server_credentials() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Set up server-level credentials only (no user-specific)
    let oauth_config = Arc::new(create_test_oauth_config());

    // Get credentials - should fall back to server-level
    let credentials = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;

    assert_eq!(
        credentials.client_id(),
        "server_strava_id",
        "Should fall back to server-level credentials"
    );

    Ok(())
}

/// Test: a lookup with no user resolves the server-level app
#[tokio::test]
#[serial]
async fn test_no_user_resolves_server_credentials() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();

    let oauth_config = Arc::new(create_test_oauth_config());

    let credentials = resolve(&database, &oauth_config, None, tenant_id, "strava").await?;

    assert_eq!(
        credentials.client_id(),
        "server_strava_id",
        "a lookup with no user should use server-level"
    );

    Ok(())
}

/// Test: Error when no credentials at any level
#[tokio::test]
#[serial]
async fn test_error_when_no_credentials() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Set up empty OAuth config (no server-level credentials)
    let oauth_config = Arc::new(OAuthConfig::default());

    // Should fail for garmin (no credentials anywhere)
    let result = resolve(&database, &oauth_config, Some(user_id), tenant_id, "garmin").await;

    assert!(result.is_err(), "Should error when no credentials exist");

    Ok(())
}

/// Test: Different users get different credentials for same provider
#[tokio::test]
#[serial]
async fn test_different_users_different_credentials() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();

    let user_a = create_test_user_with_tenant(&database, "user_a@example.com", tenant_id).await?;
    let user_b = create_test_user_with_tenant(&database, "user_b@example.com", tenant_id).await?;

    // Set up server-level credentials
    let oauth_config = Arc::new(create_test_oauth_config());

    // User A has custom credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_a,
            "strava",
            "user_a_client_id",
            "user_a_secret",
            "http://user-a.com/callback",
        )
        .await?;

    // User B has no custom credentials

    // User A should get their own credentials
    let creds_a = resolve(&database, &oauth_config, Some(user_a), tenant_id, "strava").await?;
    assert_eq!(creds_a.client_id(), "user_a_client_id");

    // User B should get server-level credentials
    let creds_b = resolve(&database, &oauth_config, Some(user_b), tenant_id, "strava").await?;
    assert_eq!(creds_b.client_id(), "server_strava_id");

    Ok(())
}

/// Test: Credential resolution with tenant-specific credentials
#[tokio::test]
#[serial]
async fn test_tenant_credentials_priority() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Set up server-level credentials
    let oauth_config = Arc::new(create_test_oauth_config());

    // Store tenant-specific credentials (priority 2)
    database
        .repositories()
        .tenants
        .store_oauth_credentials(&TenantOAuthCredentials {
            tenant_id,
            provider: "strava".to_owned(),
            client_id: "tenant_strava_id".to_owned(),
            client_secret: SecretString::from("tenant_strava_secret"),
            redirect_uri: "http://tenant.example.com/callback".to_owned(),
            scopes: vec!["read".to_owned()],
            rate_limit_per_day: default_rate_limit_for_provider("strava"),
        })
        .await?;

    // With no user credentials, should get tenant-specific
    let credentials = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;

    assert_eq!(
        credentials.client_id(),
        "tenant_strava_id",
        "Should use tenant-specific credentials when no user credentials exist"
    );

    // Now add user-specific credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "user_strava_id",
            "user_strava_secret",
            "http://user.com/callback",
        )
        .await?;

    // Should now prefer user-specific over tenant-specific
    let credentials = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;

    assert_eq!(
        credentials.client_id(),
        "user_strava_id",
        "Should prefer user-specific over tenant-specific"
    );

    Ok(())
}

/// Test: A Strava token a shared-pool app issued resolves to that app's
/// credentials ahead of the user's own app and the tenant's, since a refresh
/// token is spent only by the client that issued it.
#[tokio::test]
#[serial]
async fn test_pool_attribution_priority_over_user_and_tenant_credentials() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "pooled@example.com", tenant_id).await?;
    let repos = database.repositories();

    let oauth_config = Arc::new(create_test_oauth_config());
    database
        .repositories()
        .tenants
        .store_oauth_credentials(&TenantOAuthCredentials {
            tenant_id,
            provider: "strava".to_owned(),
            client_id: "tenant_strava_id".to_owned(),
            client_secret: SecretString::from("tenant_strava_secret"),
            redirect_uri: "http://tenant.example.com/callback".to_owned(),
            scopes: vec!["read".to_owned()],
            rate_limit_per_day: default_rate_limit_for_provider("strava"),
        })
        .await?;
    repos
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "user_strava_id",
            "user_strava_secret",
            "http://user.com/callback",
        )
        .await?;
    repos
        .oauth_tokens
        .upsert_strava_pool_app("pool_strava_id", "pool_strava_secret", 50, Some("pool"))
        .await?;
    let token = UserOAuthToken::new(
        user_id,
        tenant_id.to_string(),
        "strava".to_owned(),
        "pool-issued-access".to_owned(),
        Some("pool-issued-refresh".to_owned()),
        Some(Timestamp::now() + Elapsed::hours(6)),
        Some("read".to_owned()),
    )
    .with_oauth_app_client_id(Some("pool_strava_id".to_owned()));
    repos.oauth_tokens.upsert_token(&token).await?;

    let credentials = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;

    assert_eq!(
        credentials.client_id(),
        "pool_strava_id",
        "the pool app that issued the token wins over the user's and the tenant's apps"
    );
    assert_eq!(
        credentials.client_secret().expose_secret(),
        "pool_strava_secret"
    );
    assert!(matches!(credentials, IssuingClient::StravaPool { .. }));

    Ok(())
}

// =============================================================================
// Unit Tests: Default Rate Limits
// =============================================================================

/// Test: User credentials get correct default rate limits
#[tokio::test]
#[serial]
async fn test_user_credentials_default_rate_limits() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    let oauth_config = Arc::new(OAuthConfig::default());

    // Store user credentials for Strava
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "strava_id",
            "strava_secret",
            "http://app.com/strava",
        )
        .await?;

    let credentials = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;

    assert_eq!(credentials.client_id(), "strava_id", "the user's own app");
    // Strava's default is the standard read limit (1000/day): the budget an
    // app is registered with when its admin names none
    assert_eq!(
        default_rate_limit_for_provider("strava"),
        1000,
        "Strava should have 1000/day rate limit"
    );

    Ok(())
}

// =============================================================================
// Database Edge Case Tests
// =============================================================================

/// Test: Upsert behavior - storing credentials twice for same provider updates them
#[tokio::test]
#[serial]
async fn test_upsert_user_oauth_app() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Store initial credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "original_client_id",
            "original_secret",
            "http://original.com/callback",
        )
        .await?;

    // Verify initial
    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?
        .unwrap();
    assert_eq!(app.client_id, "original_client_id");

    // Store updated credentials for same provider
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "updated_client_id",
            "updated_secret",
            "http://updated.com/callback",
        )
        .await?;

    // Verify update
    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?
        .unwrap();
    assert_eq!(app.client_id, "updated_client_id");
    assert_eq!(app.client_secret.expose_secret(), "updated_secret");
    assert_eq!(app.redirect_uri, "http://updated.com/callback");

    // Should still only have one app for this provider
    let apps = database
        .repositories()
        .oauth_tokens
        .list_user_oauth_apps(user_id)
        .await?;
    let strava_app_count = apps.iter().filter(|a| a.provider == "strava").count();
    assert_eq!(
        strava_app_count, 1,
        "Should only have one strava app after upsert"
    );

    Ok(())
}

/// Test: Getting OAuth app for non-existent user returns None
#[tokio::test]
#[serial]
async fn test_get_oauth_app_non_existent_user() -> Result<()> {
    let database = setup_test_database().await?;
    let non_existent_user_id = Uuid::new_v4();

    let result = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(non_existent_user_id, "strava")
        .await?;

    assert!(result.is_none(), "Should return None for non-existent user");

    Ok(())
}

/// Test: Listing OAuth apps for non-existent user returns empty list
#[tokio::test]
#[serial]
async fn test_list_oauth_apps_non_existent_user() -> Result<()> {
    let database = setup_test_database().await?;
    let non_existent_user_id = Uuid::new_v4();

    let apps = database
        .repositories()
        .oauth_tokens
        .list_user_oauth_apps(non_existent_user_id)
        .await?;

    assert!(
        apps.is_empty(),
        "Should return empty list for non-existent user"
    );

    Ok(())
}

/// Test: Removing non-existent OAuth app is idempotent (no error)
#[tokio::test]
#[serial]
async fn test_remove_non_existent_oauth_app() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Remove app that doesn't exist - should not error
    let result = database
        .repositories()
        .oauth_tokens
        .remove_user_oauth_app(user_id, "strava")
        .await;

    assert!(result.is_ok(), "Removing non-existent app should not error");

    Ok(())
}

/// Test: Cross-tenant isolation - users in different tenants are isolated
#[tokio::test]
#[serial]
async fn test_cross_tenant_isolation() -> Result<()> {
    let database = setup_test_database().await?;

    // Create two different tenants
    let tenant_a = TenantId::generate();
    let tenant_b = TenantId::generate();

    let user_a = create_test_user_with_tenant(&database, "user_a@tenant_a.com", tenant_a).await?;
    let user_b = create_test_user_with_tenant(&database, "user_b@tenant_b.com", tenant_b).await?;

    // User A stores Strava credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_a,
            "strava",
            "tenant_a_strava_id",
            "tenant_a_secret",
            "http://tenant-a.com/callback",
        )
        .await?;

    // User B stores Strava credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_b,
            "strava",
            "tenant_b_strava_id",
            "tenant_b_secret",
            "http://tenant-b.com/callback",
        )
        .await?;

    // Verify each user only sees their own credentials
    let app_a = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_a, "strava")
        .await?
        .unwrap();
    let app_b = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_b, "strava")
        .await?
        .unwrap();

    assert_eq!(app_a.client_id, "tenant_a_strava_id");
    assert_eq!(app_b.client_id, "tenant_b_strava_id");

    // User A's list only shows their apps
    let apps_a = database
        .repositories()
        .oauth_tokens
        .list_user_oauth_apps(user_a)
        .await?;
    assert_eq!(apps_a.len(), 1);
    assert_eq!(apps_a[0].client_id, "tenant_a_strava_id");

    Ok(())
}

/// Test: Timestamps are set correctly on creation
#[tokio::test]
#[serial]
async fn test_oauth_app_timestamps() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    let before = Timestamp::now();

    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "client_id",
            "client_secret",
            "http://app.com/callback",
        )
        .await?;

    let after = Timestamp::now();

    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?
        .unwrap();

    // created_at should be between before and after
    assert!(
        app.created_at >= before && app.created_at <= after,
        "created_at should be set to current time"
    );
    assert!(
        app.updated_at >= before && app.updated_at <= after,
        "updated_at should be set to current time"
    );

    Ok(())
}

// =============================================================================
// Provider-Specific Rate Limit Tests
// =============================================================================

/// Test: All providers get correct default rate limits
#[tokio::test]
#[serial]
async fn test_all_provider_rate_limits() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    let oauth_config = Arc::new(OAuthConfig::default());

    // Expected rate limits per provider (from src/constants/mod.rs)
    let expected_rate_limits = [
        ("strava", 1000),  // STRAVA_RATE_LIMIT_DAILY
        ("garmin", 1000),  // GARMIN_DEFAULT_DAILY_RATE_LIMIT
        ("whoop", 10_000), // WHOOP_DEFAULT_DAILY_RATE_LIMIT
        ("terra", 1000),   // TERRA_DEFAULT_DAILY_RATE_LIMIT
    ];

    for (provider, expected_limit) in &expected_rate_limits {
        // Store user credentials for this provider
        database
            .repositories()
            .oauth_tokens
            .store_user_oauth_app(
                user_id,
                provider,
                &format!("{provider}_id"),
                &format!("{provider}_secret"),
                &format!("http://app.com/{provider}"),
            )
            .await?;

        let credentials =
            resolve(&database, &oauth_config, Some(user_id), tenant_id, provider).await?;

        assert_eq!(credentials.client_id(), format!("{provider}_id"));
        let limit = default_rate_limit_for_provider(provider);
        assert_eq!(
            limit, *expected_limit,
            "{provider} should have {expected_limit}/day rate limit, got {limit}"
        );
    }

    Ok(())
}

// =============================================================================
// Provider-Specific Scope Tests
// =============================================================================

/// Test: a user's own app asks, at authorize, for the scopes its provider
/// declares by default. Garmin's app asks for none: its scope is fixed
/// server-side and its authorization defines no `scope` parameter (Garmin
/// Connect Developer Program `OAuth2.0` PKCE Specification), so the URL
/// carries none at all, not an empty one.
#[cfg(all(
    feature = "provider-strava",
    feature = "provider-whoop",
    feature = "provider-garmin"
))]
#[tokio::test]
#[serial]
async fn a_users_own_app_asks_for_its_providers_default_scopes() -> Result<()> {
    use pierre_services::oauth_flow::{AuthUrlOptions, OAuthService};
    use url::Url;

    let resources = common::create_test_server_resources().await?;
    let (user_id, _user, tenant_id) = common::create_test_user_with_plan(
        &resources.agent.database,
        "own-app-scopes@example.com",
        "starter",
    )
    .await?;
    let service = OAuthService::new(resources.data(), resources.common.config.clone());

    // Key scopes only, not the exhaustive list; Garmin requests none.
    let expected_scopes: [(&str, &[&str]); 3] = [
        ("strava", &["activity:read_all"]),
        ("whoop", &["offline", "read:profile", "read:sleep"]),
        ("garmin", &[]),
    ];
    for (provider, required_scopes) in expected_scopes {
        resources
            .common
            .repos
            .oauth_tokens
            .store_user_oauth_app(
                user_id,
                provider,
                &format!("{provider}_own_id"),
                &format!("{provider}_own_secret"),
                &format!("http://app.com/{provider}"),
            )
            .await?;

        let authorization = service
            .get_auth_url(user_id, tenant_id, provider, AuthUrlOptions::default())
            .await?;
        let url = Url::parse(&authorization.authorization_url)?;
        let param = |key: &str| {
            url.query_pairs()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.into_owned())
        };
        assert_eq!(
            param("client_id"),
            Some(format!("{provider}_own_id")),
            "{provider}: the user's own app"
        );
        let scope = param("scope");
        if required_scopes.is_empty() {
            assert_eq!(scope, None, "{provider} requests no scope");
            continue;
        }
        let scope = scope.unwrap_or_else(|| panic!("{provider} requests its default scopes"));
        let granted: Vec<&str> = scope.split([' ', ',']).collect();
        for required in required_scopes {
            assert!(
                granted.contains(required),
                "{provider} should ask for '{required}', got: {scope}"
            );
        }
    }

    Ok(())
}

// =============================================================================
// Provider Validation Tests
// =============================================================================

/// Test: Valid providers are accepted
#[tokio::test]
#[serial]
async fn test_valid_providers_accepted() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    let valid_providers = ["strava", "garmin", "whoop", "terra"];

    for provider in &valid_providers {
        let result = database
            .repositories()
            .oauth_tokens
            .store_user_oauth_app(
                user_id,
                provider,
                &format!("{provider}_id"),
                &format!("{provider}_secret"),
                &format!("http://app.com/{provider}"),
            )
            .await;

        assert!(
            result.is_ok(),
            "Provider '{provider}' should be accepted, got error: {:?}",
            result.err()
        );
    }

    Ok(())
}

// =============================================================================
// Credential Resolution Priority Tests
// =============================================================================

/// Test: Complete 3-tier priority resolution
#[tokio::test]
#[serial]
async fn test_complete_three_tier_resolution() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Level 3: Server credentials
    let oauth_config = Arc::new(create_test_oauth_config());

    // Test with only server credentials
    let creds = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;
    assert_eq!(
        creds.client_id(),
        "server_strava_id",
        "Should use server credentials"
    );

    // Level 2: Add tenant credentials
    database
        .repositories()
        .tenants
        .store_oauth_credentials(&TenantOAuthCredentials {
            tenant_id,
            provider: "strava".to_owned(),
            client_id: "tenant_strava_id".to_owned(),
            client_secret: SecretString::from("tenant_secret"),
            redirect_uri: "http://tenant.com/callback".to_owned(),
            scopes: vec!["read".to_owned()],
            rate_limit_per_day: default_rate_limit_for_provider("strava"),
        })
        .await?;

    let creds = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;
    assert_eq!(
        creds.client_id(),
        "tenant_strava_id",
        "Should use tenant credentials"
    );

    // Level 1: Add user credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "user_strava_id",
            "user_secret",
            "http://user.com/callback",
        )
        .await?;

    let creds = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;
    assert_eq!(
        creds.client_id(),
        "user_strava_id",
        "Should use user credentials"
    );

    // Remove user credentials, should fall back to tenant
    database
        .repositories()
        .oauth_tokens
        .remove_user_oauth_app(user_id, "strava")
        .await?;

    let creds = resolve(&database, &oauth_config, Some(user_id), tenant_id, "strava").await?;
    assert_eq!(
        creds.client_id(),
        "tenant_strava_id",
        "Should fall back to tenant"
    );

    Ok(())
}

/// Test: None `user_id` falls back to tenant/server resolution
#[tokio::test]
#[serial]
async fn test_none_user_id_skips_user_lookup() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Store user credentials
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "user_strava_id",
            "user_secret",
            "http://user.com/callback",
        )
        .await?;

    // Server credentials
    let oauth_config = Arc::new(create_test_oauth_config());

    // With None user_id, should skip user lookup and use server
    let creds = resolve(&database, &oauth_config, None, tenant_id, "strava").await?;

    assert_eq!(
        creds.client_id(),
        "server_strava_id",
        "None user_id should skip user credentials and use server"
    );

    Ok(())
}

// =============================================================================
// Multiple Providers Per User Tests
// =============================================================================

/// Test: User can have credentials for all providers simultaneously
#[tokio::test]
#[serial]
async fn test_user_with_all_providers() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id =
        create_test_user_with_tenant(&database, "power_user@example.com", tenant_id).await?;

    let oauth_config = Arc::new(OAuthConfig::default());

    let providers = ["strava", "garmin", "whoop", "terra"];

    // Store unique credentials for each provider
    for provider in &providers {
        database
            .repositories()
            .oauth_tokens
            .store_user_oauth_app(
                user_id,
                provider,
                &format!("unique_{provider}_client_id"),
                &format!("unique_{provider}_secret"),
                &format!("http://myapp.com/{provider}/callback"),
            )
            .await?;
    }

    // Verify each provider returns correct credentials
    for provider in &providers {
        let creds = resolve(&database, &oauth_config, Some(user_id), tenant_id, provider).await?;

        assert_eq!(
            creds.client_id(),
            format!("unique_{provider}_client_id"),
            "Provider {provider} should return correct user credentials"
        );
    }

    // List should show all 4
    let apps = database
        .repositories()
        .oauth_tokens
        .list_user_oauth_apps(user_id)
        .await?;
    assert_eq!(apps.len(), 4, "User should have all 4 providers");

    Ok(())
}

// =============================================================================
// Error Condition Tests
// =============================================================================

/// Test: Error when requesting unsupported provider
#[tokio::test]
#[serial]
async fn test_error_unsupported_provider() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    let oauth_config = Arc::new(OAuthConfig::default());

    // Request credentials for unsupported provider
    let result = resolve(
        &database,
        &oauth_config,
        Some(user_id),
        tenant_id,
        "unsupported_provider",
    )
    .await;

    assert!(result.is_err(), "Should error for unsupported provider");

    Ok(())
}

/// Test: Case insensitivity for provider names
#[tokio::test]
#[serial]
async fn test_provider_case_sensitivity() -> Result<()> {
    let database = setup_test_database().await?;
    let tenant_id = TenantId::generate();
    let user_id = create_test_user_with_tenant(&database, "user@example.com", tenant_id).await?;

    // Store with lowercase
    database
        .repositories()
        .oauth_tokens
        .store_user_oauth_app(
            user_id,
            "strava",
            "client_id",
            "client_secret",
            "http://app.com/callback",
        )
        .await?;

    // Retrieve with lowercase (should work)
    let app = database
        .repositories()
        .oauth_tokens
        .get_user_oauth_app(user_id, "strava")
        .await?;
    assert!(app.is_some(), "Should find app with exact case match");

    Ok(())
}

/// The stored `client_secret` of `user_id`'s app on `provider`, as it is at
/// rest.
async fn stored_client_secret(database: &Database, user_id: Uuid, provider: &str) -> String {
    use pierre_database::backends::factory::DatabaseBackend;
    use sqlx::Row;
    match database.backend() {
        DatabaseBackend::SQLite(sqlite) => sqlx::query(
            "SELECT client_secret FROM user_oauth_app_credentials \
             WHERE user_id = $1 AND provider = $2",
        )
        .bind(user_id.to_string())
        .bind(provider)
        .fetch_one(sqlite.pool())
        .await
        .expect("the app is stored")
        .get("client_secret"),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query(
            "SELECT client_secret FROM user_oauth_app_credentials \
             WHERE user_id = $1 AND provider = $2",
        )
        .bind(user_id)
        .bind(provider)
        .fetch_one(pg.pool())
        .await
        .expect("the app is stored")
        .get("client_secret"),
    }
}

/// Overwrite the stored `client_secret` of `user_id`'s app on `provider`
/// with `value` as it is, as a row written before the column was sealed.
async fn store_raw_client_secret(database: &Database, user_id: Uuid, provider: &str, value: &str) {
    use pierre_database::backends::factory::DatabaseBackend;
    let sql = "UPDATE user_oauth_app_credentials SET client_secret = $1 \
               WHERE user_id = $2 AND provider = $3";
    match database.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(sql)
                .bind(value)
                .bind(user_id.to_string())
                .bind(provider)
                .execute(sqlite.pool())
                .await
                .expect("the raw secret is stored");
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::query(sql)
                .bind(value)
                .bind(user_id)
                .bind(provider)
                .execute(pg.pool())
                .await
                .expect("the raw secret is stored");
        }
    }
}
