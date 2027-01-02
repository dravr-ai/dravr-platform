// ABOUTME: Comprehensive tests for authentication and OAuth route flows
// ABOUTME: Tests authentication, registration, and OAuth functionality
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//! Comprehensive tests for routes.rs - Authentication and OAuth flows
//!
//! This test suite aims to improve coverage from 55.09% to 80%+ by testing
//! all critical authentication, registration, and OAuth functionality.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use anyhow::Result;
use common::placeholder_llm_chain;
use pierre_auth::oauth2_server::first_party::MOBILE_CLIENT_ID;
use pierre_auth::tenant::TenantOAuthCredentials;
use pierre_config::environment::{
    AppBehaviorConfig, AuthConfig, BackupConfig, CacheConfig as EnvCacheConfig, CorsConfig,
    DatabaseConfig, DatabaseUrl, Environment, ExternalServicesConfig, FirebaseConfig,
    GarminApiConfig, GoalManagementConfig, HttpClientConfig, LogLevel, LoggingConfig, McpConfig,
    MonitoringConfig, OAuth2ServerConfig, OAuthConfig, OAuthProviderConfig, PostgresPoolConfig,
    ProtocolConfig, RateLimitConfig, SciotteServiceConfig, SecurityConfig, SecurityHeadersConfig,
    ServerConfig, SessionCookieConfig, SleepToolParamsConfig, StravaApiConfig, TlsConfig,
    TokioRuntimeConfig, TrainingZonesConfig,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::CoachingPersona;
use pierre_core::models::{Tenant, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::Database;
use pierre_mcp_server::mcp::resources::{ServerContext, ServerContextOptions};
use pierre_routes_auth::{AuthService, LoginRequest, OAuthService, RegisterRequest};
use pierre_services::oauth_flow::AuthUrlOptions;
use pierre_services::provider_revocation::DisconnectReason;
use pierre_services::signup_policy::{set_signup_policy, SignupPolicyUpdate};
use secrecy::{ExposeSecret, SecretString};
use serial_test::serial;
use std::sync::Arc;
use uuid::Uuid;

use crate::common;
use dravr_tronc::dates::Timestamp;

// === Test Setup Helpers ===

fn create_minimal_test_config(temp_dir: &tempfile::TempDir) -> Arc<ServerConfig> {
    Arc::new(ServerConfig {
        http_port: 8081,
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            backup: BackupConfig {
                directory: temp_dir.path().to_path_buf(),
                ..Default::default()
            },
            ..Default::default()
        },
        app_behavior: AppBehaviorConfig {
            ci_mode: true,
            auto_approve_users: false,
            ..Default::default()
        },
        security: SecurityConfig {
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
            ..Default::default()
        },
        ..Default::default()
    })
}

async fn create_test_auth_routes() -> Result<AuthService> {
    Ok(create_test_auth_routes_with_database().await?.0)
}

/// The auth service over a fresh database, with the database so a test can
/// set accounts up through the fixtures.
async fn create_test_auth_routes_with_database() -> Result<(AuthService, Arc<Database>)> {
    let database = common::create_test_database().await?;
    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = create_minimal_test_config(&temp_dir);
    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    Ok((
        AuthService::new(
            server_resources.auth.auth_manager.clone(),
            server_resources.auth.jwks_manager.clone(),
            server_resources.common.config.clone(),
            server_resources.data(),
        ),
        database,
    ))
}

async fn create_test_oauth_routes() -> Result<(OAuthService, TenantId, Arc<Database>)> {
    let database = common::create_test_database().await?;

    // Create admin user first
    let admin_user = User {
        id: Uuid::new_v4(),
        email: "admin@example.com".to_owned(),
        display_name: Some("Admin".to_owned()),
        password_hash: "hash".to_owned(),
        tier: UserTier::Starter,
        created_at: Timestamp::now(),
        last_active: Timestamp::now(),
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::User,
        approved_by: None,
        approved_at: None,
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
    let admin_id = database.repositories().users.create(&admin_user).await?;

    // Create tenant
    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: "Test Tenant".to_owned(),
        slug: "test-tenant".to_owned(),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: admin_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    database.repositories().tenants.create(&tenant).await?;

    // Store tenant OAuth credentials
    let strava_credentials = TenantOAuthCredentials {
        tenant_id,
        provider: "strava".to_owned(),
        client_id: "test_client_id".to_owned(),
        client_secret: SecretString::from("test_client_secret"),
        redirect_uri: "http://localhost:8080/oauth/callback/strava".to_owned(),
        scopes: vec!["read".to_owned(), "activity:read_all".to_owned()],
        rate_limit_per_day: 15000,
    };
    database
        .repositories()
        .tenants
        .store_oauth_credentials(&strava_credentials)
        .await?;

    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        log_level: LogLevel::Info,
        logging: LoggingConfig::default(),
        http_client: HttpClientConfig::default(),
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            auto_migrate: true,
            backup: BackupConfig {
                enabled: false,
                interval_seconds: 3600,
                retention_count: 7,
                directory: temp_dir.path().to_path_buf(),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_strava_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_strava_client_secret")),
                redirect_uri: Some("http://localhost:8080/oauth/callback/strava".to_owned()),
                scopes: vec!["read".to_owned(), "activity:read_all".to_owned()],
                enabled: true,
            },
            garmin: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            whoop: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            terra: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            ..OAuthConfig::default()
        },
        security: SecurityConfig {
            key_rotation_days: 0,
            cors_origins: vec!["*".to_owned()],
            allowed_mobile_redirect_origins: vec![],
            tls: TlsConfig {
                enabled: false,
                cert_path: None,
                key_path: None,
            },
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
        },
        external_services: ExternalServicesConfig {
            strava_api: StravaApiConfig::default(),
            garmin_api: GarminApiConfig::default(),
            sciotte: SciotteServiceConfig::default(),
            meta_graph_api_base: None,
            overpass_api_base: None,
            overpass_self_hosted_url: None,
            overpass_self_hosted_audience: None,
            google_calendar_api_base: None,
        },
        app_behavior: AppBehaviorConfig {
            max_activities_fetch: 100,
            default_activities_limit: 20,
            ci_mode: true,
            auto_approve_users: false,
            auto_approve_users_from_env: false,
            auto_approve_domains: vec![],
            protocol: ProtocolConfig {
                mcp_version: "2025-06-18".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        host: "localhost".to_owned(),
        base_url: "http://localhost:8081".to_owned(),
        mcp: McpConfig {
            protocol_version: "2025-06-18".to_owned(),
            server_name: "pierre-mcp-server-test".to_owned(),
            ..Default::default()
        },
        cors: CorsConfig {
            allowed_origins: "*".to_owned(),
            allow_localhost_dev: true,
        },
        cache: EnvCacheConfig {
            redis_url: None,
            max_entries: 10000,
            cleanup_interval_secs: 300,
            ..Default::default()
        },
        usda_api_key: None,
        rate_limiting: RateLimitConfig::default(),
        sleep_tool_params: SleepToolParamsConfig::default(),
        activity_fetch_limit: 100,
        goal_management: GoalManagementConfig::default(),
        training_zones: TrainingZonesConfig::default(),
        firebase: FirebaseConfig::default(),
        tokio_runtime: TokioRuntimeConfig::default(),
        monitoring: MonitoringConfig::default(),
        frontend_url: None,
        resend_api_key: None,
        resend_from_email: None,
        llm_chain: placeholder_llm_chain(),
        website_base_url: "https://dravr.ai".to_owned(),
        ..ServerConfig::default()
    });

    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    Ok((
        OAuthService::new(
            server_resources.data(),
            server_resources.common.config.clone(),
        ),
        tenant_id,
        database,
    ))
}

// === AuthService Registration Tests ===

#[tokio::test]
async fn test_user_registration_success() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "test@example.com".to_owned(),
        password: SecretString::from("securepassword123"),
        display_name: Some("Test User".to_owned()),
        legal_acceptance: None,
    };

    let response = auth_routes.self_register(request).await?;

    assert_ne!(response.user_id, "");
    assert!(response.message.contains("successfully"));

    Ok(())
}

#[tokio::test]
async fn test_user_registration_invalid_email() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "invalid-email".to_owned(),
        password: SecretString::from("securepassword123"),
        display_name: Some("Test User".to_owned()),
        legal_acceptance: None,
    };

    let result = auth_routes.self_register(request).await;

    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Invalid email format"));

    Ok(())
}

#[tokio::test]
async fn test_user_registration_weak_password() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "test@example.com".to_owned(),
        password: SecretString::from("weak"), // Too short
        display_name: Some("Test User".to_owned()),
        legal_acceptance: None,
    };

    let result = auth_routes.self_register(request).await;

    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("8 characters"));

    Ok(())
}

#[tokio::test]
async fn test_user_registration_duplicate_email() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "duplicate@example.com".to_owned(),
        password: SecretString::from("securepassword123"),
        display_name: Some("Test User".to_owned()),
        legal_acceptance: None,
    };

    // First registration should succeed
    auth_routes.self_register(request.clone()).await?;

    // Second registration with same email should fail
    let result = auth_routes.self_register(request).await;

    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("already exists"));

    Ok(())
}

#[tokio::test]
async fn test_user_registration_edge_cases() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    // Test with minimal valid input
    let minimal_request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "minimal@example.com".to_owned(),
        password: SecretString::from("12345678"), // Exactly 8 characters
        display_name: None,
        legal_acceptance: None,
    };

    let response = auth_routes.self_register(minimal_request).await?;
    assert_ne!(response.user_id, "");

    // Test with very long valid email
    let long_email_request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "very.long.email.address.for.testing@example.com".to_owned(),
        password: SecretString::from("securepassword123"),
        display_name: Some("Very Long Display Name For Testing Purposes".to_owned()),
        legal_acceptance: None,
    };

    let response = auth_routes.self_register(long_email_request).await?;
    assert_ne!(response.user_id, "");

    Ok(())
}

// === AuthService Login Tests ===

#[tokio::test]
async fn test_user_login_success() -> Result<()> {
    common::init_server_config();
    let database = common::create_test_database().await?;
    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        log_level: LogLevel::Info,
        logging: LoggingConfig::default(),
        http_client: HttpClientConfig::default(),
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            auto_migrate: true,
            backup: BackupConfig {
                enabled: false,
                interval_seconds: 3600,
                retention_count: 7,
                directory: temp_dir.path().to_path_buf(),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_strava_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_strava_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/strava".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            garmin: OAuthProviderConfig {
                client_id: Some("test_garmin_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_garmin_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/garmin".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            whoop: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            terra: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            ..OAuthConfig::default()
        },
        security: SecurityConfig {
            key_rotation_days: 0,
            cors_origins: vec!["*".to_owned()],
            allowed_mobile_redirect_origins: vec![],
            tls: TlsConfig {
                enabled: false,
                cert_path: None,
                key_path: None,
            },
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
        },
        external_services: ExternalServicesConfig {
            strava_api: StravaApiConfig::default(),
            garmin_api: GarminApiConfig::default(),
            sciotte: SciotteServiceConfig::default(),
            meta_graph_api_base: None,
            overpass_api_base: None,
            overpass_self_hosted_url: None,
            overpass_self_hosted_audience: None,
            google_calendar_api_base: None,
        },
        app_behavior: AppBehaviorConfig {
            max_activities_fetch: 100,
            default_activities_limit: 20,
            ci_mode: true,
            auto_approve_users: false,
            auto_approve_users_from_env: false,
            auto_approve_domains: vec![],
            protocol: ProtocolConfig {
                mcp_version: "2025-06-18".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        host: "localhost".to_owned(),
        base_url: "http://localhost:8081".to_owned(),
        mcp: McpConfig {
            protocol_version: "2025-06-18".to_owned(),
            server_name: "pierre-mcp-server-test".to_owned(),
            ..Default::default()
        },
        cors: CorsConfig {
            allowed_origins: "*".to_owned(),
            allow_localhost_dev: true,
        },
        cache: EnvCacheConfig {
            redis_url: None,
            max_entries: 10000,
            cleanup_interval_secs: 300,
            ..Default::default()
        },
        usda_api_key: None,
        rate_limiting: RateLimitConfig::default(),
        sleep_tool_params: SleepToolParamsConfig::default(),
        activity_fetch_limit: 100,
        goal_management: GoalManagementConfig::default(),
        training_zones: TrainingZonesConfig::default(),
        firebase: FirebaseConfig::default(),
        tokio_runtime: TokioRuntimeConfig::default(),
        monitoring: MonitoringConfig::default(),
        frontend_url: None,
        resend_api_key: None,
        resend_from_email: None,
        llm_chain: placeholder_llm_chain(),
        website_base_url: "https://dravr.ai".to_owned(),
        ..ServerConfig::default()
    });

    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    let auth_routes = AuthService::new(
        server_resources.auth.auth_manager.clone(),
        server_resources.auth.jwks_manager.clone(),
        server_resources.common.config.clone(),
        server_resources.data(),
    );

    // An active account to sign in to
    common::create_test_user_with_email(&database, "login@example.com").await?;

    // Now test login
    let login_request = LoginRequest {
        email: "login@example.com".to_owned(),
        password: SecretString::from("password123"),
        timezone: None,
    };

    let response = auth_routes.login(login_request).await?;

    assert!(response
        .jwt_token
        .as_ref()
        .is_some_and(|t| !t.expose_secret().is_empty()));
    assert_ne!(response.expires_at, "");
    assert_eq!(response.user.email, "login@example.com");
    assert_eq!(response.user.display_name, Some("Test User".to_owned()));

    Ok(())
}

#[tokio::test]
async fn test_user_login_invalid_email() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let login_request = LoginRequest {
        email: "nonexistent@example.com".to_owned(),
        password: SecretString::from("anypassword"),
        timezone: None,
    };

    let result = auth_routes.login(login_request).await;

    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Invalid email or password"));

    Ok(())
}

#[tokio::test]
async fn test_user_login_invalid_password() -> Result<()> {
    common::init_server_config();
    let (auth_routes, database) = create_test_auth_routes_with_database().await?;

    // An account first
    common::create_test_user_with_email(&database, "password_test@example.com").await?;

    // Try to login with wrong password
    let login_request = LoginRequest {
        email: "password_test@example.com".to_owned(),
        password: SecretString::from("wrongpassword"),
        timezone: None,
    };

    let result = auth_routes.login(login_request).await;

    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Invalid credentials provided"));

    Ok(())
}

#[tokio::test]
async fn test_user_login_ignores_email_case() -> Result<()> {
    common::init_server_config();
    let (auth_routes, database) = create_test_auth_routes_with_database().await?;

    // An account stored under its lowercase email
    let (registered_id, _) =
        common::create_test_user_with_email(&database, "case@example.com").await?;

    // Emails are case-insensitive: the uppercase spelling signs in to the
    // same account, which answers with its stored, lowercase address.
    let login_request = LoginRequest {
        email: "CASE@EXAMPLE.COM".to_owned(),
        password: SecretString::from("password123"),
        timezone: None,
    };

    let response = auth_routes.login(login_request).await?;
    assert_eq!(response.user.user_id, registered_id.to_string());
    assert_eq!(response.user.email, "case@example.com");

    Ok(())
}

// === AuthService Token Refresh Tests ===

#[tokio::test]
async fn test_token_refresh_success() -> Result<()> {
    common::init_server_config();
    let database = common::create_test_database().await?;
    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        log_level: LogLevel::Info,
        logging: LoggingConfig::default(),
        http_client: HttpClientConfig::default(),
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            auto_migrate: true,
            backup: BackupConfig {
                enabled: false,
                interval_seconds: 3600,
                retention_count: 7,
                directory: temp_dir.path().to_path_buf(),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_strava_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_strava_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/strava".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            garmin: OAuthProviderConfig {
                client_id: Some("test_garmin_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_garmin_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/garmin".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            whoop: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            terra: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            ..OAuthConfig::default()
        },
        security: SecurityConfig {
            key_rotation_days: 0,
            cors_origins: vec!["*".to_owned()],
            allowed_mobile_redirect_origins: vec![],
            tls: TlsConfig {
                enabled: false,
                cert_path: None,
                key_path: None,
            },
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
        },
        external_services: ExternalServicesConfig {
            strava_api: StravaApiConfig::default(),
            garmin_api: GarminApiConfig::default(),
            sciotte: SciotteServiceConfig::default(),
            meta_graph_api_base: None,
            overpass_api_base: None,
            overpass_self_hosted_url: None,
            overpass_self_hosted_audience: None,
            google_calendar_api_base: None,
        },
        app_behavior: AppBehaviorConfig {
            max_activities_fetch: 100,
            default_activities_limit: 20,
            ci_mode: true,
            auto_approve_users: false,
            auto_approve_users_from_env: false,
            auto_approve_domains: vec![],
            protocol: ProtocolConfig {
                mcp_version: "2025-06-18".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        host: "localhost".to_owned(),
        base_url: "http://localhost:8081".to_owned(),
        mcp: McpConfig {
            protocol_version: "2025-06-18".to_owned(),
            server_name: "pierre-mcp-server-test".to_owned(),
            ..Default::default()
        },
        cors: CorsConfig {
            allowed_origins: "*".to_owned(),
            allow_localhost_dev: true,
        },
        cache: EnvCacheConfig {
            redis_url: None,
            max_entries: 10000,
            cleanup_interval_secs: 300,
            ..Default::default()
        },
        usda_api_key: None,
        rate_limiting: RateLimitConfig::default(),
        sleep_tool_params: SleepToolParamsConfig::default(),
        activity_fetch_limit: 100,
        goal_management: GoalManagementConfig::default(),
        training_zones: TrainingZonesConfig::default(),
        firebase: FirebaseConfig::default(),
        tokio_runtime: TokioRuntimeConfig::default(),
        monitoring: MonitoringConfig::default(),
        frontend_url: None,
        resend_api_key: None,
        resend_from_email: None,
        llm_chain: placeholder_llm_chain(),
        website_base_url: "https://dravr.ai".to_owned(),
        ..ServerConfig::default()
    });

    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    let auth_routes = AuthService::new(
        server_resources.auth.auth_manager.clone(),
        server_resources.auth.jwks_manager.clone(),
        server_resources.common.config.clone(),
        server_resources.data(),
    );

    // An active account, then a login for the initial token
    let (user_uuid, _) =
        common::create_test_user_with_email(&database, "refresh@example.com").await?;

    let login_request = LoginRequest {
        email: "refresh@example.com".to_owned(),
        password: SecretString::from("password123"),
        timezone: None,
    };

    let login_response = auth_routes.login(login_request).await?;
    let original_token = login_response
        .jwt_token
        .ok_or_else(|| anyhow::anyhow!("JWT token not found in login response"))?;

    // The login opens a refresh-token family for the app that signed in;
    // the exchange rotates it.
    let first = auth_routes
        .issue_refresh_token(
            user_uuid,
            login_response.user.tenant_id.clone(),
            MOBILE_CLIENT_ID.to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await?;
    let refreshed = auth_routes.refresh_session(&first).await?;

    let renewed_jwt = refreshed
        .login
        .jwt_token
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .ok_or_else(|| anyhow::anyhow!("JWT token not found in refresh response"))?;
    assert_ne!(renewed_jwt, "");
    assert_ne!(
        renewed_jwt,
        original_token.expose_secret(),
        "a refresh mints a new JWT"
    );
    // The renewed session still names the client the family was signed in to.
    let renewed_claims = common::create_test_auth_manager()
        .validate_session_token(
            renewed_jwt,
            &common::get_shared_test_jwks(),
            database.repositories().admin_audit.as_ref(),
            "sign in to the OAuth consent screen",
        )
        .await?;
    assert_eq!(renewed_claims.client_id.as_deref(), Some(MOBILE_CLIENT_ID));
    assert_eq!(refreshed.login.user.email, "refresh@example.com");
    assert_eq!(refreshed.login.user.user_id, user_uuid.to_string());
    assert_ne!(
        refreshed.refresh_token.expose_secret(),
        first,
        "the exchange rotates the token"
    );

    // The token just exchanged is dead...
    assert!(auth_routes.refresh_session(&first).await.is_err());
    // ...and presenting it again was a replay, which killed its successor too.
    assert!(
        auth_routes
            .refresh_session(refreshed.refresh_token.expose_secret())
            .await
            .is_err(),
        "a replayed token revokes the whole family"
    );

    Ok(())
}

#[tokio::test]
async fn test_token_refresh_invalid_token() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let result = auth_routes.refresh_session("never-issued-token").await;

    assert!(result.is_err());

    Ok(())
}

/// A refresh that cannot mint its JWT fails before the exchange: the
/// presented token stays live, so the client's retry is not read as a replay
/// that would revoke the whole family.
#[tokio::test]
async fn test_token_refresh_failing_before_the_exchange_keeps_the_token() -> Result<()> {
    common::init_server_config();
    let (auth_routes, database) = create_test_auth_routes_with_database().await?;
    let (user_id, _) =
        common::create_test_user_with_email(&database, "unminted@example.com").await?;

    // A family recorded for a client that is not one of Dravr's own apps:
    // the session minter refuses to name it, so the exchange must not run.
    let presented = auth_routes
        .issue_refresh_token(
            user_id,
            None,
            "not-a-dravr-app".to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await?;

    assert_eq!(
        auth_routes
            .refresh_session(&presented)
            .await
            .err()
            .map(|refused| refused.code),
        Some(ErrorCode::InternalError),
        "bug: a refresh for a client that is not Dravr's own was not refused by the minter"
    );
    assert!(
        database
            .repositories()
            .session_refresh_tokens
            .live_token(&presented, Timestamp::now())
            .await?
            .is_some(),
        "bug: a refresh that failed before minting its JWT consumed the presented token"
    );

    Ok(())
}

/// A session opened before its user had a tenant gets a personal one once
/// its exchange has won: the JWT the refresh answers with names it, and the
/// next refresh resolves that same tenant instead of creating another.
#[tokio::test]
async fn test_token_refresh_creates_the_first_tenant_after_the_exchange() -> Result<()> {
    common::init_server_config();
    let (auth_routes, database) = create_test_auth_routes_with_database().await?;
    let repos = database.repositories();
    let mut user = User::new(
        "tenantless@example.com".to_owned(),
        "hash".to_owned(),
        Some("Tenantless".to_owned()),
    );
    user.user_status = UserStatus::Active;
    repos.users.create(&user).await?;
    assert_eq!(
        repos.tenants.first_for_user(user.id).await?,
        None,
        "bug: the test user already belongs to a tenant, so the first-tenant path is not reached"
    );

    let presented = auth_routes
        .issue_refresh_token(
            user.id,
            None,
            MOBILE_CLIENT_ID.to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await?;
    let refreshed = auth_routes.refresh_session(&presented).await?;

    let created = repos
        .tenants
        .first_for_user(user.id)
        .await?
        .map(|tenant_id| tenant_id.to_string());
    assert!(
        created.is_some(),
        "bug: a refresh for a user with no tenant created none"
    );
    assert_eq!(
        refreshed.login.user.tenant_id, created,
        "bug: the refreshed session does not report the tenant it created"
    );
    let jwt = refreshed
        .login
        .jwt_token
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .ok_or_else(|| anyhow::anyhow!("JWT token not found in refresh response"))?;
    let claims = common::create_test_auth_manager()
        .validate_session_token(
            jwt,
            &common::get_shared_test_jwks(),
            repos.admin_audit.as_ref(),
            "sign in to the OAuth consent screen",
        )
        .await?;
    assert_eq!(
        claims.active_tenant_id, created,
        "bug: the refreshed JWT does not name the tenant created after the exchange"
    );

    let again = auth_routes
        .refresh_session(refreshed.refresh_token.expose_secret())
        .await?;
    assert_eq!(
        again.login.user.tenant_id, created,
        "bug: the next refresh resolved another tenant than the one already created"
    );

    Ok(())
}

#[tokio::test]
async fn test_token_refresh_suspended_user() -> Result<()> {
    common::init_server_config();
    let database = common::create_test_database().await?;
    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        log_level: LogLevel::Info,
        logging: LoggingConfig::default(),
        http_client: HttpClientConfig::default(),
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            auto_migrate: true,
            backup: BackupConfig {
                enabled: false,
                interval_seconds: 3600,
                retention_count: 7,
                directory: temp_dir.path().to_path_buf(),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_strava_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_strava_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/strava".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            garmin: OAuthProviderConfig {
                client_id: Some("test_garmin_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_garmin_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/garmin".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            whoop: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            terra: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            ..OAuthConfig::default()
        },
        security: SecurityConfig {
            key_rotation_days: 0,
            cors_origins: vec!["*".to_owned()],
            allowed_mobile_redirect_origins: vec![],
            tls: TlsConfig {
                enabled: false,
                cert_path: None,
                key_path: None,
            },
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
        },
        external_services: ExternalServicesConfig {
            strava_api: StravaApiConfig::default(),
            garmin_api: GarminApiConfig::default(),
            sciotte: SciotteServiceConfig::default(),
            meta_graph_api_base: None,
            overpass_api_base: None,
            overpass_self_hosted_url: None,
            overpass_self_hosted_audience: None,
            google_calendar_api_base: None,
        },
        app_behavior: AppBehaviorConfig {
            max_activities_fetch: 100,
            default_activities_limit: 20,
            ci_mode: true,
            auto_approve_users: false,
            auto_approve_users_from_env: false,
            auto_approve_domains: vec![],
            protocol: ProtocolConfig {
                mcp_version: "2025-06-18".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        host: "localhost".to_owned(),
        base_url: "http://localhost:8081".to_owned(),
        mcp: McpConfig {
            protocol_version: "2025-06-18".to_owned(),
            server_name: "pierre-mcp-server-test".to_owned(),
            ..Default::default()
        },
        cors: CorsConfig {
            allowed_origins: "*".to_owned(),
            allow_localhost_dev: true,
        },
        cache: EnvCacheConfig {
            redis_url: None,
            max_entries: 10000,
            cleanup_interval_secs: 300,
            ..Default::default()
        },
        usda_api_key: None,
        rate_limiting: RateLimitConfig::default(),
        sleep_tool_params: SleepToolParamsConfig::default(),
        activity_fetch_limit: 100,
        goal_management: GoalManagementConfig::default(),
        training_zones: TrainingZonesConfig::default(),
        firebase: FirebaseConfig::default(),
        tokio_runtime: TokioRuntimeConfig::default(),
        monitoring: MonitoringConfig::default(),
        frontend_url: None,
        resend_api_key: None,
        resend_from_email: None,
        llm_chain: placeholder_llm_chain(),
        website_base_url: "https://dravr.ai".to_owned(),
        ..ServerConfig::default()
    });

    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    let auth_routes = AuthService::new(
        server_resources.auth.auth_manager.clone(),
        server_resources.auth.jwks_manager.clone(),
        server_resources.common.config.clone(),
        server_resources.data(),
    );

    // An active account, then a login for a valid token
    let (user_id, _) =
        common::create_test_user_with_email(&database, "mismatch@example.com").await?;

    let login_request = LoginRequest {
        email: "mismatch@example.com".to_owned(),
        password: SecretString::from("password123"),
        timezone: None,
    };

    let login_response = auth_routes.login(login_request).await?;
    let refresh_token = auth_routes
        .issue_refresh_token(
            user_id,
            login_response.user.tenant_id.clone(),
            MOBILE_CLIENT_ID.to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await?;

    // Suspension stops the session at the next exchange, not the next login.
    database
        .repositories()
        .users
        .update_status(user_id, UserStatus::Suspended, None)
        .await?;

    let result = auth_routes.refresh_session(&refresh_token).await;

    assert!(
        result.is_err(),
        "bug: a suspended account extended its session"
    );

    // The refused exchange keeps the sign-in: lifted, the same token
    // refreshes, and the phone registered under it is pushed again.
    database
        .repositories()
        .users
        .update_status(user_id, UserStatus::Active, None)
        .await?;
    assert!(
        auth_routes.refresh_session(&refresh_token).await.is_ok(),
        "bug: a refused exchange during a suspension ended the sign-in"
    );

    Ok(())
}

// === OAuthService Tests ===

#[tokio::test]
async fn test_oauth_get_auth_url_strava() -> Result<()> {
    common::init_server_config();
    let (oauth_routes, tenant_id, _database) = create_test_oauth_routes().await?;
    let user_id = Uuid::new_v4();

    let response = oauth_routes
        .get_auth_url(user_id, tenant_id, "strava", AuthUrlOptions::default())
        .await?;

    assert!(response.authorization_url.contains("strava.com"));
    assert!(response.authorization_url.contains("authorize"));
    assert_ne!(response.state, "");
    assert_ne!(response.instructions, "");
    assert!(response.expires_in_minutes > 0);

    Ok(())
}

// The `unsupported_provider` test below covers the rejection contract for any
// provider this build does not register.

#[tokio::test]
async fn test_oauth_get_auth_url_unsupported_provider() -> Result<()> {
    common::init_server_config();
    let (oauth_routes, tenant_id, _database) = create_test_oauth_routes().await?;
    let user_id = Uuid::new_v4();

    let result = oauth_routes
        .get_auth_url(
            user_id,
            tenant_id,
            "unsupported_provider",
            AuthUrlOptions::default(),
        )
        .await;

    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Unsupported provider"));

    Ok(())
}

#[tokio::test]
async fn test_oauth_connection_status_no_connections() -> Result<()> {
    common::init_server_config();
    let (oauth_routes, _tenant_id, database) = create_test_oauth_routes().await?;
    let user_id = Uuid::new_v4();

    // Create the user in the database first
    let user = User {
        id: user_id,
        email: format!("test_{user_id}@example.com"),
        display_name: Some("Test User".to_owned()),
        password_hash: "test_hash".to_owned(),
        tier: UserTier::Starter,
        created_at: Timestamp::now(),
        last_active: Timestamp::now(),
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::User,
        approved_by: None,
        approved_at: None,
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

    let status = oauth_routes.get_connection_status(user_id).await?;

    // Should return status for all providers
    assert!(status.len() >= 2); // At least Strava and WHOOP

    // All should be disconnected initially
    for connection in status {
        assert!(!connection.connected);
        assert!(connection.expires_at.is_none());
    }

    Ok(())
}

#[tokio::test]
async fn test_oauth_disconnect_provider_success() -> Result<()> {
    common::init_server_config();
    let (oauth_routes, _tenant_id, database) = create_test_oauth_routes().await?;
    let user_id = Uuid::new_v4();

    // Create a test user in the database
    let user = User {
        id: user_id,
        email: format!("test_{user_id}@example.com"),
        display_name: None,
        password_hash: "test_hash".to_owned(),
        tier: UserTier::Starter,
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

    // Create tenant so disconnect_provider can resolve user's tenant
    let tenant = Tenant {
        id: TenantId::generate(),
        name: "Test Tenant".to_owned(),
        slug: "test-disconnect-comprehensive".to_owned(),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    database.repositories().tenants.create(&tenant).await?;

    // Disconnecting a provider that wasn't connected should succeed (idempotent)
    let result = oauth_routes
        .disconnect_provider(
            user_id,
            "strava",
            Some(tenant.id.as_uuid()),
            DisconnectReason::Athlete,
        )
        .await;

    assert!(result.is_ok());

    Ok(())
}

#[tokio::test]
async fn test_oauth_disconnect_invalid_provider() -> Result<()> {
    common::init_server_config();
    let (oauth_routes, _tenant_id, database) = create_test_oauth_routes().await?;
    let user_id = Uuid::new_v4();

    // Create a test user in the database
    let user = User {
        id: user_id,
        email: format!("test_{user_id}@example.com"),
        display_name: None,
        password_hash: "test_hash".to_owned(),
        tier: UserTier::Starter,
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

    let result = oauth_routes
        .disconnect_provider(user_id, "invalid_provider", None, DisconnectReason::Athlete)
        .await;

    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Unsupported provider"));

    Ok(())
}

// === Email and Password Validation Tests ===

#[tokio::test]
async fn test_email_validation_comprehensive() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    // Test obviously invalid email formats that should definitely fail
    let invalid_emails = ["invalid-email", "@example.com", "user@", ""];

    for email in invalid_emails {
        let request = RegisterRequest {
            analytics_consent: None,
            product_updates_email: None,
            email: email.to_owned(),
            password: SecretString::from("validpassword123"),
            display_name: Some("Test User".to_owned()),
            legal_acceptance: None,
        };

        let result = auth_routes.self_register(request).await;
        assert!(result.is_err(), "Email '{email}' should be invalid");
    }

    // Test valid email formats
    let valid_emails = [
        "user@example.com",
        "test.user@example.com",
        "user+tag@example.com",
        "user123@example123.com",
        "a@b.co",
    ];

    for (i, email) in valid_emails.iter().enumerate() {
        let request = RegisterRequest {
            analytics_consent: None,
            product_updates_email: None,
            email: (*email).to_owned(),
            password: SecretString::from("validpassword123"),
            display_name: Some(format!("Test User {i}")),
            legal_acceptance: None,
        };

        let result = auth_routes.self_register(request).await;
        assert!(result.is_ok(), "Email '{email}' should be valid");
    }

    Ok(())
}

#[tokio::test]
async fn test_password_validation_comprehensive() -> Result<()> {
    common::init_server_config();
    let (auth_routes, database) = create_test_auth_routes_with_database().await?;
    // One sign-up per password, more than an hour admits by default.
    set_signup_policy(
        &database,
        SignupPolicyUpdate {
            hourly_limit: Some(0),
            ..Default::default()
        },
        true,
    )
    .await?;

    // Test invalid passwords (too short)
    let invalid_passwords = [
        "", "1", "12", "123", "1234", "12345", "123456",
        "1234567", // 7 characters - should fail
    ];

    for (i, password) in invalid_passwords.iter().enumerate() {
        let request = RegisterRequest {
            analytics_consent: None,
            product_updates_email: None,
            email: format!("test{i}@example.com"),
            password: SecretString::from((*password).to_owned()),
            display_name: Some("Test User".to_owned()),
            legal_acceptance: None,
        };

        let result = auth_routes.self_register(request).await;
        assert!(result.is_err(), "Password '{password}' should be invalid");
    }

    // Test valid passwords (8+ characters)
    let valid_passwords = [
        "12345678", // Exactly 8 characters
        "validpassword",
        "ValidPassword123",
        "very_long_password_that_exceeds_minimum_requirements",
        "P@ssw0rd!",
        "简单密码", // Unicode characters
    ];

    for (i, password) in valid_passwords.iter().enumerate() {
        let request = RegisterRequest {
            analytics_consent: None,
            product_updates_email: None,
            email: format!("valid{i}@example.com"),
            password: SecretString::from((*password).to_owned()),
            display_name: Some("Test User".to_owned()),
            legal_acceptance: None,
        };

        let result = auth_routes.self_register(request).await;
        assert!(result.is_ok(), "Password should be valid");
    }

    Ok(())
}

// === Integration Tests ===

#[tokio::test]
#[serial]
async fn test_complete_auth_flow() -> Result<()> {
    common::init_server_config();
    let database = common::create_test_database().await?;
    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        log_level: LogLevel::Info,
        logging: LoggingConfig::default(),
        http_client: HttpClientConfig::default(),
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            auto_migrate: true,
            backup: BackupConfig {
                enabled: false,
                interval_seconds: 3600,
                retention_count: 7,
                directory: temp_dir.path().to_path_buf(),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_strava_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_strava_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/strava".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            garmin: OAuthProviderConfig {
                client_id: Some("test_garmin_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_garmin_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/garmin".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            whoop: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            terra: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            ..OAuthConfig::default()
        },
        security: SecurityConfig {
            key_rotation_days: 0,
            cors_origins: vec!["*".to_owned()],
            allowed_mobile_redirect_origins: vec![],
            tls: TlsConfig {
                enabled: false,
                cert_path: None,
                key_path: None,
            },
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
        },
        external_services: ExternalServicesConfig {
            strava_api: StravaApiConfig::default(),
            garmin_api: GarminApiConfig::default(),
            sciotte: SciotteServiceConfig::default(),
            meta_graph_api_base: None,
            overpass_api_base: None,
            overpass_self_hosted_url: None,
            overpass_self_hosted_audience: None,
            google_calendar_api_base: None,
        },
        app_behavior: AppBehaviorConfig {
            max_activities_fetch: 100,
            default_activities_limit: 20,
            ci_mode: true,
            auto_approve_users: false,
            auto_approve_users_from_env: false,
            auto_approve_domains: vec![],
            protocol: ProtocolConfig {
                mcp_version: "2025-06-18".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        host: "localhost".to_owned(),
        base_url: "http://localhost:8081".to_owned(),
        mcp: McpConfig {
            protocol_version: "2025-06-18".to_owned(),
            server_name: "pierre-mcp-server-test".to_owned(),
            ..Default::default()
        },
        cors: CorsConfig {
            allowed_origins: "*".to_owned(),
            allow_localhost_dev: true,
        },
        cache: EnvCacheConfig {
            redis_url: None,
            max_entries: 10000,
            cleanup_interval_secs: 300,
            ..Default::default()
        },
        usda_api_key: None,
        rate_limiting: RateLimitConfig::default(),
        sleep_tool_params: SleepToolParamsConfig::default(),
        activity_fetch_limit: 100,
        goal_management: GoalManagementConfig::default(),
        training_zones: TrainingZonesConfig::default(),
        firebase: FirebaseConfig::default(),
        tokio_runtime: TokioRuntimeConfig::default(),
        monitoring: MonitoringConfig::default(),
        frontend_url: None,
        resend_api_key: None,
        resend_from_email: None,
        llm_chain: placeholder_llm_chain(),
        website_base_url: "https://dravr.ai".to_owned(),
        ..ServerConfig::default()
    });

    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    let auth_routes = AuthService::new(
        server_resources.auth.auth_manager.clone(),
        server_resources.auth.jwks_manager.clone(),
        server_resources.common.config.clone(),
        server_resources.data(),
    );
    let oauth_routes = OAuthService::new(
        server_resources.data(),
        server_resources.common.config.clone(),
    );

    // 1. Register user
    let register_request = RegisterRequest {
        analytics_consent: None,
        product_updates_email: None,
        email: "integration@example.com".to_owned(),
        password: SecretString::from("integrationpass123"),
        display_name: Some("Integration User".to_owned()),
        legal_acceptance: None,
    };

    let register_response = auth_routes.self_register(register_request).await?;
    let user_id = Uuid::parse_str(&register_response.user_id)?;

    // Approve the user for testing
    database
        .repositories()
        .users
        .update_status(user_id, UserStatus::Active, None)
        .await?;

    // 2. Login
    let login_request = LoginRequest {
        email: "integration@example.com".to_owned(),
        password: SecretString::from("integrationpass123"),
        timezone: None,
    };

    let login_response = auth_routes.login(login_request).await?;

    // 3. Refresh token
    let refresh_token = auth_routes
        .issue_refresh_token(
            user_id,
            login_response.user.tenant_id.clone(),
            MOBILE_CLIENT_ID.to_owned(),
            Uuid::new_v4().to_string(),
        )
        .await?;
    let refresh_response = auth_routes.refresh_session(&refresh_token).await?.login;

    // 4. Check OAuth connection status
    let connections = oauth_routes.get_connection_status(user_id).await?;

    // 5. Get OAuth authorization URL (need tenant credentials first)
    // Create admin user and tenant for OAuth
    let admin_user = User {
        id: Uuid::new_v4(),
        email: "admin_integration@example.com".to_owned(),
        display_name: Some("Admin".to_owned()),
        password_hash: "hash".to_owned(),
        tier: UserTier::Starter,
        created_at: Timestamp::now(),
        last_active: Timestamp::now(),
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::Admin,
        approved_by: None,
        approved_at: None,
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
    let admin_id = database.repositories().users.create(&admin_user).await?;

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: "Integration Test Tenant".to_owned(),
        slug: "integration-tenant".to_owned(),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: admin_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    database.repositories().tenants.create(&tenant).await?;

    let strava_credentials = TenantOAuthCredentials {
        tenant_id,
        provider: "strava".to_owned(),
        client_id: "test_client_id".to_owned(),
        client_secret: SecretString::from("test_client_secret"),
        redirect_uri: "http://localhost:8080/oauth/callback/strava".to_owned(),
        scopes: vec!["read".to_owned(), "activity:read_all".to_owned()],
        rate_limit_per_day: 15000,
    };
    database
        .repositories()
        .tenants
        .store_oauth_credentials(&strava_credentials)
        .await?;

    let auth_url = oauth_routes
        .get_auth_url(user_id, tenant_id, "strava", AuthUrlOptions::default())
        .await?;

    // Verify everything worked
    assert_ne!(register_response.user_id, "");
    assert!(refresh_response
        .jwt_token
        .as_ref()
        .is_some_and(|t| !t.expose_secret().is_empty()));
    assert!(!connections.is_empty());
    assert_ne!(auth_url.authorization_url, "");

    Ok(())
}

// === Concurrency Tests ===

#[tokio::test]
#[serial]
async fn test_concurrent_registrations() -> Result<()> {
    common::init_server_config();
    let auth_routes = create_test_auth_routes().await?;

    let mut handles = vec![];

    for i in 0..5 {
        let routes = auth_routes.clone();
        handles.push(tokio::spawn(async move {
            let request = RegisterRequest {
                analytics_consent: None,
                product_updates_email: None,
                email: format!("concurrent{i}@example.com"),
                password: SecretString::from("concurrentpass123"),
                display_name: Some(format!("Concurrent User {i}")),
                legal_acceptance: None,
            };

            routes.self_register(request).await
        }));
    }

    // All registrations should succeed
    for handle in handles {
        let result = handle.await?;
        assert!(result.is_ok());
    }

    Ok(())
}

#[tokio::test]
#[serial]
async fn test_concurrent_logins() -> Result<()> {
    common::init_server_config();
    let database = common::create_test_database().await?;
    let auth_manager = common::create_test_auth_manager();
    let temp_dir = tempfile::tempdir()?;
    let config = Arc::new(ServerConfig {
        http_port: 8081,
        log_level: LogLevel::Info,
        logging: LoggingConfig::default(),
        http_client: HttpClientConfig::default(),
        database: DatabaseConfig {
            url: DatabaseUrl::Memory,
            auto_migrate: true,
            backup: BackupConfig {
                enabled: false,
                interval_seconds: 3600,
                retention_count: 7,
                directory: temp_dir.path().to_path_buf(),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_strava_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_strava_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/strava".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            garmin: OAuthProviderConfig {
                client_id: Some("test_garmin_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_garmin_client_secret")),
                redirect_uri: Some("http://localhost:8080/api/oauth/callback/garmin".to_owned()),
                scopes: vec![],
                enabled: true,
            },
            whoop: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            terra: OAuthProviderConfig {
                client_id: None,
                client_secret: None,
                redirect_uri: None,
                scopes: vec![],
                enabled: false,
            },
            ..OAuthConfig::default()
        },
        security: SecurityConfig {
            key_rotation_days: 0,
            cors_origins: vec!["*".to_owned()],
            allowed_mobile_redirect_origins: vec![],
            tls: TlsConfig {
                enabled: false,
                cert_path: None,
                key_path: None,
            },
            headers: SecurityHeadersConfig {
                environment: Environment::Testing,
            },
        },
        external_services: ExternalServicesConfig {
            strava_api: StravaApiConfig::default(),
            garmin_api: GarminApiConfig::default(),
            sciotte: SciotteServiceConfig::default(),
            meta_graph_api_base: None,
            overpass_api_base: None,
            overpass_self_hosted_url: None,
            overpass_self_hosted_audience: None,
            google_calendar_api_base: None,
        },
        app_behavior: AppBehaviorConfig {
            max_activities_fetch: 100,
            default_activities_limit: 20,
            ci_mode: true,
            auto_approve_users: false,
            auto_approve_users_from_env: false,
            auto_approve_domains: vec![],
            protocol: ProtocolConfig {
                mcp_version: "2025-06-18".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        host: "localhost".to_owned(),
        base_url: "http://localhost:8081".to_owned(),
        mcp: McpConfig {
            protocol_version: "2025-06-18".to_owned(),
            server_name: "pierre-mcp-server-test".to_owned(),
            ..Default::default()
        },
        cors: CorsConfig {
            allowed_origins: "*".to_owned(),
            allow_localhost_dev: true,
        },
        cache: EnvCacheConfig {
            redis_url: None,
            max_entries: 10000,
            cleanup_interval_secs: 300,
            ..Default::default()
        },
        usda_api_key: None,
        rate_limiting: RateLimitConfig::default(),
        sleep_tool_params: SleepToolParamsConfig::default(),
        activity_fetch_limit: 100,
        goal_management: GoalManagementConfig::default(),
        training_zones: TrainingZonesConfig::default(),
        firebase: FirebaseConfig::default(),
        tokio_runtime: TokioRuntimeConfig::default(),
        monitoring: MonitoringConfig::default(),
        frontend_url: None,
        resend_api_key: None,
        resend_from_email: None,
        llm_chain: placeholder_llm_chain(),
        website_base_url: "https://dravr.ai".to_owned(),
        ..ServerConfig::default()
    });

    let cache = common::create_test_cache().await.unwrap();

    let server_resources = Arc::new(
        ServerContext::new(
            (*database).clone(),
            (*auth_manager).clone(),
            "test_jwt_secret",
            common::offline_config(config),
            cache,
            ServerContextOptions {
                rsa_key_size_bits: Some(2048),
                jwks_manager: Some(common::get_shared_test_jwks()),
                llm_provider: None,
                chat_provider: None,
                extra_tools: Vec::new(),
                billing_provider: None,
                turn_runner: None,
                archive_imports: None,
                live_records: None,
                blobs: None,
                lab_reader: None,
                pdf_text_bin: None,
                contremaitre: None,
                #[cfg(feature = "client-messaging")]
                channel_adapters: common::offline_adapters(),
            },
        )
        .await
        .unwrap(),
    );

    let auth_routes = AuthService::new(
        server_resources.auth.auth_manager.clone(),
        server_resources.auth.jwks_manager.clone(),
        server_resources.common.config.clone(),
        server_resources.data(),
    );

    // Active accounts first
    for i in 0..3 {
        common::create_test_user_with_email(&database, &format!("login_concurrent{i}@example.com"))
            .await?;
    }

    let mut handles = vec![];

    for i in 0..3 {
        let routes = auth_routes.clone();
        handles.push(tokio::spawn(async move {
            let request = LoginRequest {
                email: format!("login_concurrent{i}@example.com"),
                password: SecretString::from("password123"),
                timezone: None,
            };

            routes.login(request).await
        }));
    }

    // All logins should succeed
    for handle in handles {
        let result = handle.await?;
        assert!(result.is_ok());
    }

    Ok(())
}
