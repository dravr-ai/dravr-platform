// ABOUTME: Complete multi-tenant MCP server test covering the entire workflow
// ABOUTME: Tests user registration, JWT auth, OAuth integration, and MCP protocol usage
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]
#![allow(clippy::too_many_lines)]

use crate::common;
use crate::helpers;

use anyhow::Result;
use dravr_tronc::dates::Timestamp;
use dravr_tronc::testkit::McpTestClient;
use helpers::first_party_sign_in::{
    authorize_uri, callback_param, fresh_state, FirstPartyClient, Pkce,
};
use pierre_auth::connect_order::{set_connect_order, ConnectOrder};
use pierre_auth::security::cookies::auth_cookie_name;
use pierre_auth::{auth::AuthManager, tenant::TenantOAuthCredentials};
use pierre_cache::{Cache, CacheConfig};
use pierre_config::environment::{
    AppBehaviorConfig, AuthConfig, BackupConfig, DatabaseConfig, DatabaseUrl, Environment,
    ExternalServicesConfig, GarminApiConfig, HttpClientConfig, LogLevel, LoggingConfig,
    OAuth2ServerConfig, OAuthConfig, OAuthProviderConfig, PostgresPoolConfig, ProtocolConfig,
    SciotteServiceConfig, SecurityConfig, SecurityHeadersConfig, ServerConfig, SessionCookieConfig,
    StravaApiConfig, TlsConfig,
};
use pierre_core::models::CoachingPersona;
use pierre_core::models::{Tenant, TenantId, User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::{backends::factory::Database, database::generate_encryption_key};
use pierre_mcp_server::mcp::{
    multitenant::ProviderToolRouter,
    resources::{ServerContext, ServerContextOptions},
};
use pierre_services::legal_acceptance::seed_legal_acceptance;
use pierre_test_support::db::create_test_db_with_key;
use rand::Rng;
use reqwest::{redirect::Policy, Client};
use secrecy::SecretString;
use serde_json::{json, Value};
use serial_test::serial;
use std::{borrow::ToOwned, env, net::TcpListener, path::PathBuf, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const TEST_JWT_SECRET: &str = "test_jwt_secret_for_complete_multitenant_tests";

/// Check if a port is available
fn is_port_available(port: u16) -> bool {
    TcpListener::bind(format!("127.0.0.1:{port}")).is_ok()
}

/// Find an available port using simple random approach
fn find_available_port() -> u16 {
    let mut rng = rand::rng();
    for _ in 0..100 {
        let port = rng.random_range(30000..40000);
        if is_port_available(port) {
            return port;
        }
    }
    panic!("Could not find an available port after 100 attempts");
}

/// Test configuration for multi-tenant MCP server
fn create_test_config(port: u16) -> Arc<ServerConfig> {
    Arc::new(ServerConfig {
        http_port: port,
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
                directory: PathBuf::from("test_backups"),
            },
            postgres_pool: PostgresPoolConfig::default(),
        },
        auth: AuthConfig {
            jwt_expiry_hours: 24,
            refresh_token_expiry_days: 30,
        },
        oauth: OAuthConfig {
            strava: OAuthProviderConfig {
                client_id: Some("test_client_id".to_owned()),
                client_secret: Some(SecretString::from("test_client_secret")),
                redirect_uri: Some("http://localhost:8081/oauth/callback/strava".to_owned()),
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
                mcp_version: "2025-11-25".to_owned(),
                server_name: "pierre-mcp-server-test".to_owned(),
                server_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        },
        session_cookie: SessionCookieConfig::default(),
        oauth2_server: OAuth2ServerConfig::default(),
        ..Default::default()
    })
}

/// Multi-tenant MCP client for testing
struct MultiTenantMcpClient {
    http_client: Client,
    base_url: String,
    jwt_token: Option<String>,
    csrf_token: Option<String>,
    /// What this client presents on `/mcp`: the API key the athlete issued
    /// from the app. `/mcp` refuses the session token itself (carnet#768).
    mcp_credential: Option<String>,
}

impl MultiTenantMcpClient {
    fn new(port: u16) -> Self {
        Self {
            http_client: Client::builder().redirect(Policy::none()).build().unwrap(),
            base_url: format!("http://127.0.0.1:{port}"),
            jwt_token: None,
            csrf_token: None,
            mcp_credential: None,
        }
    }

    /// Register a new user and auto-approve for testing
    async fn register_and_approve_user(
        &self,
        database: &Database,
        email: &str,
        password: &str,
        display_name: &str,
    ) -> Result<String> {
        // Store tenant OAuth credentials for testing
        let tenant_uuid = TenantId::generate();

        // Create the actual test user first (will be tenant owner)
        let user_id = Uuid::new_v4();
        let password_hash = bcrypt::hash(password, bcrypt::DEFAULT_COST)?;
        let test_user = User {
            id: user_id,
            email: email.to_owned(),
            display_name: Some(display_name.to_owned()),
            password_hash,
            tier: UserTier::Starter,
            is_active: true,
            user_status: UserStatus::Active, // Already active
            role: UserRole::User,
            approved_by: Some(user_id), // Self-approved for test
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
        let repos = database.repositories();
        repos.users.create(&test_user).await?;
        // An established account: its acceptance is not what these tests are about.
        seed_legal_acceptance(repos, user_id).await?;

        // Create a test tenant for OAuth credentials with test user as owner
        let test_tenant = Tenant {
            id: tenant_uuid,
            name: "Test Tenant".to_owned(),
            slug: "test-tenant".to_owned(),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user_id, // Test user is the owner
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };
        repos.tenants.create(&test_tenant).await?;

        let strava_credentials = TenantOAuthCredentials {
            tenant_id: tenant_uuid,
            provider: "strava".to_owned(),
            client_id: "test_client_id".to_owned(),
            client_secret: SecretString::from("test_client_secret"),
            redirect_uri: "http://localhost:3000/auth/callback".to_owned(),
            scopes: vec!["read".to_owned(), "activity:read_all".to_owned()],
            rate_limit_per_day: 1000,
        };
        repos
            .tenants
            .store_oauth_credentials(&strava_credentials)
            .await?;

        // User and tenant are already created above

        Ok(user_id.to_string())
    }

    /// The `Location` of a redirect `response`, or the error naming `step`.
    fn redirect_location(response: &reqwest::Response, step: &str) -> Result<String> {
        if !response.status().is_redirection() {
            return Err(anyhow::anyhow!(
                "{step}: expected a redirect, got {}",
                response.status()
            ));
        }
        response
            .headers()
            .get("location")
            .and_then(|location| location.to_str().ok())
            .map(ToOwned::to_owned)
            .ok_or_else(|| anyhow::anyhow!("{step}: redirect without a Location"))
    }

    /// Sign in as Dravr's web app does (carnet#787): `/oauth2/authorize`
    /// sends the signed-out athlete to the hosted login page, the form signs
    /// them in and returns to `/oauth2/authorize` with its session, which
    /// sends the code to the app's callback; the code is redeemed with the
    /// PKCE verifier at `/oauth/token`, whose response carries the session.
    async fn login(&mut self, email: &str, password: &str) -> Result<()> {
        let client_id = FirstPartyClient::Web.client_id();
        // create_test_config serves the default authorization-server config.
        let redirect_uri = FirstPartyClient::Web.redirect_uri(&OAuth2ServerConfig::default());
        let pkce = Pkce::generate();
        let state = fresh_state();

        let signed_out = self
            .http_client
            .get(format!(
                "{}{}",
                self.base_url,
                authorize_uri(client_id, &redirect_uri, &pkce.challenge, &state)
            ))
            .send()
            .await?;
        let login_page = Self::redirect_location(&signed_out, "authorize")?;
        if !login_page.starts_with("/oauth2/login?") {
            return Err(anyhow::anyhow!(
                "authorize sent the athlete to {login_page}"
            ));
        }

        let form = self
            .http_client
            .post(format!("{}/oauth2/login", self.base_url))
            .form(&[
                ("response_type", "code"),
                ("client_id", client_id),
                ("redirect_uri", redirect_uri.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("state", state.as_str()),
                ("email", email),
                ("password", password),
            ])
            .send()
            .await?;
        let resume = Self::redirect_location(&form, "hosted login")?;
        let session = form
            .headers()
            .get("set-cookie")
            .and_then(|cookie| cookie.to_str().ok())
            .and_then(|cookie| cookie.split(';').next())
            .map(ToOwned::to_owned)
            .ok_or_else(|| anyhow::anyhow!("the hosted login set no session"))?;

        let authorized = self
            .http_client
            .get(format!("{}{resume}", self.base_url))
            .header("cookie", session)
            .send()
            .await?;
        let callback = Self::redirect_location(&authorized, "signed-in authorize")?;
        let code = callback_param(&callback, &redirect_uri, "code")
            .ok_or_else(|| anyhow::anyhow!("no code in the callback {callback}"))?;

        let response = timeout(
            Duration::from_secs(10),
            self.http_client
                .post(format!("{}/oauth/token", self.base_url))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("client_id", client_id),
                    ("code", code.as_str()),
                    ("redirect_uri", redirect_uri.as_str()),
                    ("code_verifier", pkce.verifier.as_str()),
                ])
                .send(),
        )
        .await??;

        if response.status().is_success() {
            // Extract JWT token from Set-Cookie header (for Bearer auth in tests)
            let jwt_token = response
                .headers()
                .get("set-cookie")
                .and_then(|cookie| cookie.to_str().ok())
                .and_then(|cookie_str| {
                    // Parse "<auth_cookie_name()>=<jwt>; Max-Age=86400; Path=/; HttpOnly; ..."
                    cookie_str
                        .split(';')
                        .next()
                        .and_then(|pair| pair.strip_prefix(&format!("{}=", auth_cookie_name())))
                })
                .map(ToOwned::to_owned);

            let data: Value = response.json().await?;
            // Extract CSRF token (required for state-changing requests)
            let csrf_token = data["csrf_token"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("csrf_token missing from login response"))?
                .to_owned();

            eprintln!("DEBUG: Received CSRF token from login");
            eprintln!("DEBUG: CSRF token length: {} characters", csrf_token.len());
            eprintln!(
                "DEBUG: JWT token extracted from cookie: {}",
                jwt_token.is_some()
            );

            self.csrf_token = Some(csrf_token);
            self.jwt_token = jwt_token;
            self.mcp_credential = Some(self.issue_api_key().await?);
            Ok(())
        } else {
            Err(anyhow::anyhow!("Login failed: {}", response.status()))
        }
    }

    /// Issue an API key from the signed-in session, as the athlete does in
    /// the app to hand an MCP client a credential of its own.
    async fn issue_api_key(&self) -> Result<String> {
        let jwt = self
            .jwt_token
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("a session is required to issue an API key"))?;
        let response = self
            .http_client
            .post(format!("{}/api/keys", self.base_url))
            .header("Authorization", format!("Bearer {jwt}"))
            .json(&json!({ "name": "multitenant MCP client" }))
            .send()
            .await?;
        if response.status() != 201 {
            return Err(anyhow::anyhow!(
                "API key creation failed: {}",
                response.status()
            ));
        }
        let data: Value = response.json().await?;
        data["api_key"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| anyhow::anyhow!("API key response carried no key"))
    }

    /// Get Strava OAuth URL (requires authentication)
    async fn get_strava_oauth_url(&self) -> Result<String> {
        let url = format!("{}/api/oauth/authorize/strava", self.base_url);
        let jwt = self
            .jwt_token
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("JWT token required for OAuth initiation"))?;
        let response = self
            .http_client
            .get(url)
            .header("Authorization", format!("Bearer {jwt}"))
            .send()
            .await?;

        if response.status() == 302 {
            // Extract URL from Location header for redirect response
            if let Some(location) = response.headers().get("location") {
                let auth_url = location.to_str()?.to_owned();
                Ok(auth_url)
            } else {
                Err(anyhow::anyhow!("OAuth redirect missing Location header"))
            }
        } else if response.status().is_success() {
            // Handle JSON response (if server returns JSON instead of redirect)
            let data: Value = response.json().await?;
            Ok(data["authorization_url"].as_str().unwrap().to_owned())
        } else {
            Err(anyhow::anyhow!(
                "OAuth URL generation failed: {}",
                response.status()
            ))
        }
    }

    /// tronc's MCP test client for `/mcp` on this server (carnet#1000),
    /// presenting this client's own credential — the API key, never the
    /// session — when it holds one.
    fn mcp(&self) -> McpTestClient {
        let client = McpTestClient::http(format!("{}/mcp", self.base_url))
            .with_header("Origin", "http://localhost");
        match &self.mcp_credential {
            Some(token) => client.with_bearer(token.clone()),
            None => client,
        }
    }

    /// Send one JSON-RPC request to `/mcp` and return the whole response,
    /// error included, as JSON. A server that refuses the caller answers with
    /// its own JSON-RPC error body, read as it arrived.
    async fn mcp_request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        let response =
            timeout(Duration::from_secs(10), self.mcp().request(method, params)).await??;
        Ok(serde_json::to_value(response)?)
    }

    /// Initialize MCP connection
    async fn initialize_mcp(&self) -> Result<Value> {
        self.mcp_request(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {
                    "roots": {"listChanged": true},
                    "sampling": {}
                },
                "clientInfo": {
                    "name": "multitenant-test-client",
                    "version": "1.0.0"
                }
            })),
        )
        .await
    }

    /// List available MCP tools
    async fn list_tools(&self) -> Result<Value> {
        self.mcp_request("tools/list", None).await
    }

    /// Call an MCP tool
    async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<Value> {
        self.mcp_request(
            "tools/call",
            Some(json!({ "name": tool_name, "arguments": arguments })),
        )
        .await
    }
}

/// Setup test environment
async fn setup_test_environment() -> Result<(Database, AuthManager, u16, TempDir, String)> {
    common::init_test_http_clients();
    common::init_server_config();
    let encryption_key = generate_encryption_key().to_vec();

    let database = create_test_db_with_key(encryption_key.clone()).await?;

    // Initialize the system secret in the database to match what the server expects
    // First get_or_create to ensure the entry exists, then update with our test value
    let security_repos = database.repositories();
    security_repos
        .security
        .get_or_create_system_secret("admin_jwt_secret")
        .await?;
    security_repos
        .security
        .update_system_secret("admin_jwt_secret", TEST_JWT_SECRET)
        .await?;

    // CRITICAL: Create AuthManager with the exact same secret we just stored in the database
    // This ensures the test AuthManager and any server-created AuthManager use identical secrets
    let auth_manager = AuthManager::new(24);

    // Verify the database contains the expected secret
    let verified_secret = security_repos
        .security
        .get_or_create_system_secret("admin_jwt_secret")
        .await?;
    assert_eq!(
        verified_secret, TEST_JWT_SECRET,
        "Database JWT secret mismatch!"
    );

    // Create temporary directory for test
    let temp_dir = TempDir::new()?;

    // Use unified port allocation strategy
    let port = find_available_port();

    Ok((database, auth_manager, port, temp_dir, verified_secret))
}

/// Test complete multi-tenant MCP server workflow
#[tokio::test]
#[serial]
async fn test_complete_multitenant_workflow() -> Result<()> {
    let (database, auth_manager, server_port, _temp_dir, stored_jwt_secret) =
        setup_test_environment().await?;

    // Clone database for user approval operations
    let database_for_approval = database.clone();

    // Start the server
    // Create cache
    let cache = Cache::new(CacheConfig {
        max_entries: 1000,
        redis_url: None,
        cleanup_interval: Duration::from_mins(1),
        enable_background_cleanup: false,
        ..Default::default()
    })
    .await?;

    let resources = Arc::new(
        ServerContext::new(
            database,
            auth_manager,
            &stored_jwt_secret,
            common::offline_config(create_test_config(server_port)),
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
    // The workflow connects Strava through its authorization: the admin's
    // kill switch puts the OAuth first (the default signs in, carnet#1494).
    set_connect_order(
        resources.common.repos.system_settings.as_ref(),
        "strava",
        ConnectOrder::OAuthFirst,
    )
    .await
    .unwrap();
    let server = ProviderToolRouter::new(resources);
    let server_handle = tokio::spawn(async move {
        tokio::select! {
            result = server.run(server_port) => {
                if let Err(e) = result {
                    eprintln!("Server failed to start: {e}");
                }
            }
            () = sleep(Duration::from_secs(30)) => {
                eprintln!("Server startup timed out after 30 seconds");
            }
        }
    });

    // Give server time to start
    sleep(Duration::from_secs(1)).await;

    // Wait for server to be ready (single-port architecture)
    for _attempt in 0..10 {
        if !is_port_available(server_port) {
            break; // Port is in use, server is likely ready
        }
        sleep(Duration::from_millis(200)).await;
    }

    let mut client = MultiTenantMcpClient::new(server_port);

    // Test 1: User Registration
    let email = "test@example.com";
    let password = "testpassword123";
    let display_name = "Test User";

    let user_id = client
        .register_and_approve_user(&database_for_approval, email, password, display_name)
        .await?;
    assert_ne!(user_id, "");
    assert!(Uuid::parse_str(&user_id).is_ok());

    // Test 2: User Login
    client.login(email, password).await?;
    assert!(client.csrf_token.is_some());

    // Test 3: OAuth URL Generation
    let oauth_url = client.get_strava_oauth_url().await?;
    assert!(oauth_url.contains("strava.com/oauth/authorize"));
    assert!(oauth_url.contains("client_id=test_client_id")); // Verify tenant-specific credentials are used
    assert!(oauth_url.contains("redirect_uri="));
    assert!(oauth_url.contains("response_type=code"));
    assert!(oauth_url.contains("scope="));
    // The state is opaque (carnet#1873): it names no user and carries no
    // return URL, which stay in the server-side state row.
    assert!(
        oauth_url.contains("state="),
        "the authorize URL carries a state"
    );
    assert!(
        !oauth_url.contains(&user_id),
        "the authorize URL never names the user: {oauth_url}"
    );

    // Test 4: MCP Protocol - Initialize
    let init_response = client.initialize_mcp().await?;
    assert_eq!(init_response["jsonrpc"], "2.0");
    assert!(!init_response["result"]["serverInfo"]["name"].is_null());
    assert_eq!(init_response["result"]["protocolVersion"], "2025-11-25");

    // Test 5: MCP Protocol - List Tools
    let tools_response = client.list_tools().await?;
    assert_eq!(tools_response["jsonrpc"], "2.0");

    let tools = tools_response["result"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty(), "expected a non-empty value");

    // Verify essential tools are available
    let tool_names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();

    assert!(tool_names.contains(&"get_connection_status"));
    assert!(tool_names.contains(&"get_activities"));
    assert!(tool_names.contains(&"get_athlete"));
    assert!(tool_names.contains(&"get_stats"));

    // Test 6: MCP Protocol - Call Tool (Connection Status)
    let connection_response = client.call_tool("get_connection_status", json!({})).await?;

    assert_eq!(connection_response["jsonrpc"], "2.0");

    // Check if there's an error in the response
    if connection_response.get("error").is_some() {
        eprintln!(
            "DEBUG: MCP error response: {:?}",
            connection_response["error"]
        );
    }

    // Should return providers status (not connected yet)
    let result = &connection_response["result"];

    // Debug: print the actual result to see what we're getting
    if !result.is_object() {
        eprintln!("DEBUG: Expected result to be object, got: {result:?}");
        eprintln!("DEBUG: Full response: {connection_response:?}");
    }

    // `/mcp` answers this from the registry tool, so `structuredContent.providers`
    // is the map keyed by provider that the whole product reads — not the
    // two-entry `strava`/`fitbit` array a `/mcp`-only carve-out used to shape
    // (carnet#233).
    assert!(result.is_object());
    let structured_content = &result["structuredContent"];
    assert!(structured_content.is_object());
    let providers = structured_content["providers"]
        .as_object()
        .expect("providers is an object keyed by provider name");
    assert!(
        providers.contains_key("strava"),
        "strava is compiled into every build: {providers:?}"
    );
    assert!(
        !providers.contains_key("fitbit"),
        "fitbit is not a provider and must not be offered: {providers:?}"
    );
    // Every entry carries the lifecycle state an MCP client reconnects on.
    for (name, entry) in providers {
        assert_eq!(
            entry["connected"], false,
            "{name} should start disconnected"
        );
        assert_eq!(entry["needs_reauth"], false, "{name} has no dead session");
        assert_eq!(entry["status"], "disconnected", "{name} status");
        assert!(entry["backend"].is_string(), "{name} names its backend");
    }

    // Test 7: MCP Protocol - Call Tool (Get Activities - should work without provider)
    let activities_response = client
        .call_tool("get_activities", json!({"provider": "strava", "limit": 5}))
        .await?;

    assert_eq!(activities_response["jsonrpc"], "2.0");
    // Should return empty array or specific message about no provider connection

    // Test 8: MCP Protocol - Call Tool (Get Athlete - should work without provider)
    let athlete_response = client
        .call_tool("get_athlete", json!({"provider": "strava"}))
        .await?;

    assert_eq!(athlete_response["jsonrpc"], "2.0");
    // Should return appropriate response for unauthenticated provider

    // Test 9: MCP Protocol - Call Tool (Get Stats)
    let stats_response = client
        .call_tool("get_stats", json!({"provider": "strava"}))
        .await?;

    assert_eq!(stats_response["jsonrpc"], "2.0");

    // Test 9b: `connect_provider` over `/mcp` is the registry tool (carnet#552).
    // The carve-out it replaced refused every provider but strava/fitbit and
    // answered "opening browser" text around a relative `authUrl` with no
    // `structuredContent`; the registry tool mints the real authorization URL
    // and returns the structured part its advertised outputSchema requires.
    let connect_response = client
        .call_tool("connect_provider", json!({"provider": "strava"}))
        .await?;
    let connect_result = &connect_response["result"];
    assert_eq!(
        connect_result["isError"], false,
        "connect_provider must succeed: {connect_response}"
    );
    let connect_structured = &connect_result["structuredContent"];
    assert_eq!(connect_structured["provider"], "strava");
    assert_eq!(connect_structured["status"], "pending_authorization");
    let authorization_url = connect_structured["authorization_url"]
        .as_str()
        .expect("the structured part carries the authorization URL");
    assert!(
        authorization_url.starts_with("http"),
        "an absolute URL the athlete can open, not a relative path: {authorization_url}"
    );

    // Test 10: MCP Protocol - Error Handling (Invalid Tool)
    let invalid_tool_response = client.call_tool("invalid_tool", json!({})).await?;

    assert_eq!(invalid_tool_response["jsonrpc"], "2.0");
    // A name no tool is registered under is MCP's unknown-tool protocol error,
    // -32602 (server/tools, Error Handling), not a tool result.
    assert_eq!(invalid_tool_response["error"]["code"], -32602);
    assert!(invalid_tool_response.get("result").is_none());

    println!("All multi-tenant MCP server tests passed!");

    // Clean up server
    server_handle.abort();

    Ok(())
}

/// Test MCP server without authentication (should fail)
#[tokio::test]
#[serial]
async fn test_mcp_authentication_required() -> Result<()> {
    let (database, auth_manager, server_port, _temp_dir, stored_jwt_secret) =
        setup_test_environment().await?;

    // Start the server
    // Create cache
    let cache = Cache::new(CacheConfig {
        max_entries: 1000,
        redis_url: None,
        cleanup_interval: Duration::from_mins(1),
        enable_background_cleanup: false,
        ..Default::default()
    })
    .await?;

    let resources = Arc::new(
        ServerContext::new(
            database,
            auth_manager,
            &stored_jwt_secret,
            common::offline_config(create_test_config(server_port)),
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
    let server = ProviderToolRouter::new(resources);
    let server_handle = tokio::spawn(async move {
        tokio::select! {
            result = server.run(server_port) => {
                if let Err(e) = result {
                    eprintln!("Server failed to start: {e}");
                }
            }
            () = sleep(Duration::from_secs(30)) => {
                eprintln!("Server startup timed out after 30 seconds");
            }
        }
    });

    // Give server time to start
    sleep(Duration::from_secs(1)).await;

    // Wait for server to be ready (using single-port architecture)
    for _attempt in 0..10 {
        if !is_port_available(server_port) {
            break; // Port is in use, server is likely ready
        }
        sleep(Duration::from_millis(200)).await;
    }

    let client = MultiTenantMcpClient::new(server_port);
    // Note: No login, so no JWT token

    // Try to list tools without authentication. Per the MCP authorization spec,
    // a protected resource server rejects unauthenticated requests with a 401
    // whose body is the transport's JSON-RPC auth error (-32001).
    let tools_response = client.list_tools().await?;

    println!(
        "Tools response: {}",
        serde_json::to_string_pretty(&tools_response)?
    );
    assert_eq!(tools_response["jsonrpc"], "2.0");
    assert!(
        !tools_response["error"].is_null(),
        "Unauthenticated tools/list must be rejected"
    );
    assert_eq!(tools_response["error"]["code"], -32001);

    // Try to call a tool without authentication (this should also fail)
    let tool_call_response = client
        .call_tool("get_activities", json!({"provider": "strava", "limit": 10}))
        .await?;

    // Should return an authentication error for tool call
    assert_eq!(tool_call_response["jsonrpc"], "2.0");
    assert!(!tool_call_response["error"].is_null());
    assert_eq!(tool_call_response["error"]["code"], -32001);

    println!(
        "Authentication requirement test passed - both tools/list and tools/call require auth!"
    );

    // Clean up server
    server_handle.abort();

    Ok(())
}

/// Test MCP server initialization without authentication (rejected with 401)
#[tokio::test]
#[serial]
async fn test_mcp_initialization_no_auth_is_rejected() -> Result<()> {
    let (database, auth_manager, server_port, _temp_dir, stored_jwt_secret) =
        setup_test_environment().await?;

    // Start the server
    // Create cache
    let cache = Cache::new(CacheConfig {
        max_entries: 1000,
        redis_url: None,
        cleanup_interval: Duration::from_mins(1),
        enable_background_cleanup: false,
        ..Default::default()
    })
    .await?;

    let resources = Arc::new(
        ServerContext::new(
            database,
            auth_manager,
            &stored_jwt_secret,
            common::offline_config(create_test_config(server_port)),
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
    let server = ProviderToolRouter::new(resources);
    let server_handle = tokio::spawn(async move {
        tokio::select! {
            result = server.run(server_port) => {
                if let Err(e) = result {
                    eprintln!("Server failed to start: {e}");
                }
            }
            () = sleep(Duration::from_secs(30)) => {
                eprintln!("Server startup timed out after 30 seconds");
            }
        }
    });

    // Give server time to start
    sleep(Duration::from_secs(1)).await;

    // Wait for server to be ready (using single-port architecture)
    for _attempt in 0..10 {
        if !is_port_available(server_port) {
            break; // Port is in use, server is likely ready
        }
        sleep(Duration::from_millis(200)).await;
    }

    let client = MultiTenantMcpClient::new(server_port);

    // The server is a protected resource: every request, including the initialize
    // handshake, must carry a valid bearer token. An unauthenticated initialize is
    // rejected with a 401 whose body is the transport's JSON-RPC auth error.
    let init_response = client.initialize_mcp().await?;

    println!(
        "Init response: {}",
        serde_json::to_string_pretty(&init_response)?
    );
    assert_eq!(init_response["jsonrpc"], "2.0");
    assert!(
        !init_response["error"].is_null(),
        "Unauthenticated initialize must be rejected"
    );
    assert_eq!(init_response["error"]["code"], -32001);

    println!("MCP unauthenticated-initialize rejection test passed!");

    // Clean up server
    server_handle.abort();

    Ok(())
}

/// Test that the server publishes RFC 9728 OAuth 2.0 Protected Resource Metadata.
///
/// MCP clients fetch `/.well-known/oauth-protected-resource` (pointed to by the
/// `WWW-Authenticate` challenge on a 401) to discover the authorization server.
#[tokio::test]
#[serial]
async fn test_oauth_protected_resource_metadata_endpoint() -> Result<()> {
    let (database, auth_manager, server_port, _temp_dir, stored_jwt_secret) =
        setup_test_environment().await?;

    let cache = Cache::new(CacheConfig {
        max_entries: 1000,
        redis_url: None,
        cleanup_interval: Duration::from_mins(1),
        enable_background_cleanup: false,
        ..Default::default()
    })
    .await?;

    let resources = Arc::new(
        ServerContext::new(
            database,
            auth_manager,
            &stored_jwt_secret,
            common::offline_config(create_test_config(server_port)),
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
    let server = ProviderToolRouter::new(resources);
    let server_handle = tokio::spawn(async move {
        tokio::select! {
            result = server.run(server_port) => {
                if let Err(e) = result {
                    eprintln!("Server failed to start: {e}");
                }
            }
            () = sleep(Duration::from_secs(30)) => {
                eprintln!("Server startup timed out after 30 seconds");
            }
        }
    });

    sleep(Duration::from_secs(1)).await;
    for _attempt in 0..10 {
        if !is_port_available(server_port) {
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let client = Client::new();
    let url = format!("http://127.0.0.1:{server_port}/.well-known/oauth-protected-resource");
    let response = client.get(&url).send().await?;
    assert_eq!(
        response.status().as_u16(),
        200,
        "protected resource metadata endpoint must return 200"
    );
    let body: Value = response.json().await?;

    assert!(
        body["resource"].as_str().is_some_and(|s| !s.is_empty()),
        "metadata must include a non-empty resource: {body}"
    );
    let auth_servers = body["authorization_servers"]
        .as_array()
        .expect("metadata must include an authorization_servers array");
    assert!(
        !auth_servers.is_empty(),
        "authorization_servers must list at least one server"
    );
    assert!(
        body["jwks_uri"]
            .as_str()
            .is_some_and(|s| s.contains("jwks")),
        "metadata must include a jwks_uri: {body}"
    );

    println!("OAuth protected resource metadata endpoint test passed!");

    server_handle.abort();
    Ok(())
}

/// Test rate limiting and concurrent requests
#[tokio::test]
async fn test_mcp_concurrent_requests() -> Result<()> {
    let (database, auth_manager, server_port, _temp_dir, stored_jwt_secret) =
        setup_test_environment().await?;

    // Clone database for user approval operations
    let database_for_approval = database.clone();

    // Start the server
    // Create cache
    let cache = Cache::new(CacheConfig {
        max_entries: 1000,
        redis_url: None,
        cleanup_interval: Duration::from_mins(1),
        enable_background_cleanup: false,
        ..Default::default()
    })
    .await?;

    let resources = Arc::new(
        ServerContext::new(
            database,
            auth_manager,
            &stored_jwt_secret,
            common::offline_config(create_test_config(server_port)),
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
    let server = ProviderToolRouter::new(resources);
    let server_handle = tokio::spawn(async move {
        tokio::select! {
            result = server.run(server_port) => {
                if let Err(e) = result {
                    eprintln!("Server failed to start: {e}");
                }
            }
            () = sleep(Duration::from_secs(30)) => {
                eprintln!("Server startup timed out after 30 seconds");
            }
        }
    });

    // Give server time to start
    sleep(Duration::from_secs(1)).await;

    // Wait for server to be ready (single-port architecture)
    for _attempt in 0..10 {
        if !is_port_available(server_port) {
            break; // Port is in use, server is likely ready
        }
        sleep(Duration::from_millis(200)).await;
    }

    let mut client = MultiTenantMcpClient::new(server_port);

    // Register and login
    let _user_id = client
        .register_and_approve_user(
            &database_for_approval,
            "concurrent@example.com",
            "password123",
            "Concurrent User",
        )
        .await?;
    client
        .login("concurrent@example.com", "password123")
        .await?;

    // Send multiple concurrent requests
    let mut handles = Vec::new();

    for _i in 0..5 {
        let client_clone = MultiTenantMcpClient {
            http_client: client.http_client.clone(),
            base_url: client.base_url.clone(),
            jwt_token: client.jwt_token.clone(),
            csrf_token: client.csrf_token.clone(),
            mcp_credential: client.mcp_credential.clone(),
        };

        let handle = tokio::spawn(async move {
            client_clone
                .call_tool("get_connection_status", json!({}))
                .await
        });
        handles.push(handle);
    }

    // Wait for all requests to complete
    let mut success_count = 0;
    for handle in handles {
        let result = handle.await.unwrap();
        if result.is_ok() {
            success_count += 1;
        }
    }

    // All requests should succeed
    assert_eq!(success_count, 5);

    println!("Concurrent requests test passed!");

    // Clean up server
    server_handle.abort();

    Ok(())
}

/// Test multi-tenant server configuration creation
#[tokio::test]
async fn test_multitenant_server_config() -> Result<()> {
    let (database, auth_manager, _port, _temp_dir, stored_jwt_secret) =
        setup_test_environment().await?;

    let config = create_test_config(find_available_port());

    // Create cache
    let cache = Cache::new(CacheConfig {
        max_entries: 1000,
        redis_url: None,
        cleanup_interval: Duration::from_mins(1),
        enable_background_cleanup: false,
        ..Default::default()
    })
    .await?;

    // Test server creation
    let resources = Arc::new(
        ServerContext::new(
            database,
            auth_manager,
            &stored_jwt_secret,
            common::offline_config(config.clone()),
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
    let _server = ProviderToolRouter::new(resources);

    // Verify configuration (port is dynamically allocated)
    assert!(config.http_port >= 30000 && config.http_port < 65535);
    assert!(config.oauth.strava.enabled);
    assert_eq!(config.app_behavior.protocol.mcp_version, "2025-11-25");
    assert_eq!(
        config.app_behavior.protocol.server_name,
        "pierre-mcp-server-test"
    );

    println!("Multi-tenant server configuration test passed!");
    Ok(())
}

/// Test MCP client configuration
#[test]
fn test_mcp_client_creation() {
    let client = MultiTenantMcpClient::new(8081);

    assert_eq!(client.base_url, "http://127.0.0.1:8081");
    assert!(client.csrf_token.is_none());

    println!("MCP client creation test passed!");
}
