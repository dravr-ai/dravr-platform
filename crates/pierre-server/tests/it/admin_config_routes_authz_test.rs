// ABOUTME: Authorization tests for /api/admin/config — the global admin model, pinned
// ABOUTME: An admin reads and writes every scope and the audit row names the client; non-admins are refused
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # `/api/admin/config/*` is the admin's surface
//!
//! The admin console is a global model and there is one admin role
//! (carnet#1567). So `require_admin` — the global role — is the whole gate:
//! an `Admin` reads and writes the system-wide document, any tenant's
//! overrides and any user's, and the integration suite drives exactly that
//! with `pierre-cli user create` accounts. What the handlers owe on top is
//! an honest audit row: the client address and agent the request carried,
//! read back from `admin_config_audit` itself.
//!
//! Every assertion pins a status AND the written value or the refusal
//! text, so a gate that refuses an admin (or admits an athlete) fails
//! the test rather than reading as "still 200".

use crate::common;
use crate::helpers;

use axum::extract::connect_info::MockConnectInfo;
use common::{create_test_server_resources, generate_test_token};
use dravr_tronc::dates::Timestamp;
use helpers::axum_test::AxumTestRequest;
use pierre_core::models::{Tenant, TenantId, User, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::config::routes::{admin_config_router, AdminConfigState};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_admin::auth::service::AdminAuthService;
use pierre_test_support::account::accept_current_terms;
use serde_json::{json, Value};
use sqlx::Row;
use std::net::SocketAddr;
use std::sync::Arc;
use uuid::Uuid;

/// A real catalogued, runtime-configurable integer parameter (range 1..=20).
const PARAMETER: &str = "usage_quotas.max_coaches_per_user";

/// Build the `/api/admin/config` router exactly as `multitenant.rs` nests it.
/// A router is consumed by each `send`, so callers build one per request.
fn router(resources: &Arc<ServerContext>) -> axum::Router {
    let service = resources
        .agent
        .admin_config
        .as_ref()
        .expect("test resources initialise the admin config service");
    let admin_auth = AdminAuthService::new(
        Arc::clone(&resources.common.repos.admin),
        Arc::clone(&resources.common.repos.users),
        Arc::clone(&resources.auth.jwks_manager),
    );
    let state = Arc::new(AdminConfigState::new(
        Arc::clone(service),
        Arc::clone(resources),
        admin_auth,
    ));
    axum::Router::new().nest("/api/admin/config", admin_config_router(state))
}

/// Create a user with the given role owning a dedicated tenant, and return
/// `(user_id, tenant_id, "Bearer <jwt>")` — the JWT carries that tenant as
/// `active_tenant_id`, the tenant the session acts in.
async fn create_user_with_role(
    resources: &Arc<ServerContext>,
    email: &str,
    role: UserRole,
) -> (Uuid, TenantId, String) {
    let password_hash = bcrypt::hash("password123", bcrypt::DEFAULT_COST).unwrap();

    let mut user = User::new(
        email.to_owned(),
        password_hash,
        Some("Config Admin".to_owned()),
    );
    user.role = role;
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());

    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    accept_current_terms(&resources.common.repos, user.id)
        .await
        .unwrap();

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Tenant for {email}"),
        slug: format!("tenant-{tenant_id}"),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    resources
        .common
        .repos
        .tenants
        .create(&tenant)
        .await
        .unwrap();
    resources
        .common
        .repos
        .users
        .update_tenant_id(user_id, tenant_id)
        .await
        .unwrap();

    let token = generate_test_token(resources, &user).await;
    (user_id, tenant_id, format!("Bearer {token}"))
}

fn update_body(value: i64) -> Value {
    json!({
        "parameters": { PARAMETER: value },
        "reason": "authz test"
    })
}

/// The effective value of [`PARAMETER`] as the catalog reports it for `query`.
async fn effective_value(resources: &Arc<ServerContext>, auth: &str, query: &str) -> i64 {
    let response = AxumTestRequest::get(&format!("/api/admin/config/catalog{query}"))
        .header("authorization", auth)
        .send(router(resources))
        .await;
    assert_eq!(response.status(), 200, "catalog read must succeed");
    let body: Value = response.json();
    body["data"]["categories"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|category| category["parameters"].as_array().unwrap())
        .find(|parameter| parameter["key"] == PARAMETER)
        .and_then(|parameter| parameter["current_value"].as_i64())
        .expect("the catalog lists the parameter with an integer current value")
}

/// The audit row the last write of [`PARAMETER`] left: `(ip_address,
/// user_agent, new_value)`, read from the table the handler writes.
async fn audit_row(resources: &Arc<ServerContext>) -> (Option<String>, Option<String>, String) {
    const SELECT: &str = "SELECT ip_address, user_agent, new_value FROM admin_config_audit \
                          WHERE config_key = $1 ORDER BY timestamp DESC LIMIT 1";
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            let row = sqlx::query(SELECT)
                .bind(PARAMETER)
                .fetch_one(db.pool())
                .await
                .expect("the write must leave an audit entry");
            (row.get(0), row.get(1), row.get(2))
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            let row = sqlx::query(SELECT)
                .bind(PARAMETER)
                .fetch_one(db.pool())
                .await
                .expect("the write must leave an audit entry");
            (row.get(0), row.get(1), row.get(2))
        }
    }
}

// ============================================================================
// The admin writes and reads every scope
// ============================================================================

#[tokio::test]
async fn an_admin_writes_a_system_wide_override_and_the_audit_row_names_the_client() {
    let resources = create_test_server_resources().await.unwrap();
    let (_, _, auth) =
        create_user_with_role(&resources, "config-admin@authz.test", UserRole::Admin).await;

    let response = AxumTestRequest::put("/api/admin/config")
        .header("authorization", &auth)
        // A client that wrote its own forged entry, forwarded by the load
        // balancer (10.0.0.1) to the proxy that reaches this server (the
        // internal TCP peer 10.0.0.2).
        .header("x-forwarded-for", "192.0.2.66, 203.0.113.7, 10.0.0.1")
        .header("user-agent", "authz-test/1.0")
        .json(&update_body(5))
        .send(router(&resources).layer(MockConnectInfo(SocketAddr::from(([10, 0, 0, 2], 44_300)))))
        .await;
    assert_eq!(response.status(), 200, "an admin writes the configuration");
    let body: Value = response.json();
    assert_eq!(body["success"], true, "write must apply: {body}");
    assert_eq!(
        body["data"]["updated_count"], 1,
        "one parameter written: {body}"
    );

    assert_eq!(
        effective_value(&resources, &auth, "").await,
        5,
        "the system-wide override must be the value just written"
    );

    // The audit row carries the client address and agent the handler read
    // from the request. The address is the rightmost entry no trusted proxy
    // wrote — the one the OAuth2 limits key on — never the forged leftmost
    // entry.
    let (ip_address, user_agent, new_value) = audit_row(&resources).await;
    assert_eq!(
        ip_address.as_deref(),
        Some("203.0.113.7"),
        "the client the trusted proxies saw, not the forged 192.0.2.66"
    );
    assert_eq!(user_agent.as_deref(), Some("authz-test/1.0"));
    assert_eq!(new_value, "5");
}

/// A request that reached the server from outside every trusted network came
/// from its own TCP peer, so the `X-Forwarded-For` it carries is the caller's
/// own words and is never recorded as its address.
#[tokio::test]
async fn an_untrusted_peers_forwarded_for_never_becomes_the_audit_address() {
    let resources = create_test_server_resources().await.unwrap();
    let (_, _, auth) =
        create_user_with_role(&resources, "config-direct@authz.test", UserRole::Admin).await;

    let response = AxumTestRequest::put("/api/admin/config")
        .header("authorization", &auth)
        .header("x-forwarded-for", "192.0.2.66")
        .json(&update_body(4))
        .send(router(&resources).layer(MockConnectInfo(SocketAddr::from((
            [198, 51, 100, 20],
            44_300,
        )))))
        .await;
    assert_eq!(response.status(), 200);

    let (ip_address, _, _) = audit_row(&resources).await;
    assert_eq!(
        ip_address.as_deref(),
        Some("198.51.100.20"),
        "the untrusted peer itself, not the entry it wrote"
    );
}

#[tokio::test]
async fn an_admin_reads_and_writes_another_tenants_scope() {
    let resources = create_test_server_resources().await.unwrap();
    let (_, _, admin_auth) =
        create_user_with_role(&resources, "config-admin-a@authz.test", UserRole::Admin).await;
    let (_, other_tenant, _) =
        create_user_with_role(&resources, "config-owner-b@authz.test", UserRole::Admin).await;

    let query = format!("?tenant_id={other_tenant}");
    for path in [
        format!("/api/admin/config/catalog{query}"),
        format!("/api/admin/config{query}"),
    ] {
        let response = AxumTestRequest::get(&path)
            .header("authorization", &admin_auth)
            .send(router(&resources))
            .await;
        assert_eq!(response.status(), 200, "{path}: the admin reads any tenant");
    }

    let response = AxumTestRequest::put(&format!("/api/admin/config{query}"))
        .header("authorization", &admin_auth)
        .json(&update_body(9))
        .send(router(&resources))
        .await;
    assert_eq!(response.status(), 200, "the admin writes any tenant");
    let body: Value = response.json();
    assert_eq!(body["data"]["updated_count"], 1, "{body}");

    assert_eq!(
        effective_value(&resources, &admin_auth, &query).await,
        9,
        "the tenant override must resolve for that tenant"
    );
    assert_eq!(
        effective_value(&resources, &admin_auth, "").await,
        3,
        "a tenant override must leave the system-wide default alone"
    );
}

// ============================================================================
// Authentication
// ============================================================================

#[tokio::test]
async fn unauthenticated_and_non_admin_callers_are_refused() {
    let resources = create_test_server_resources().await.unwrap();

    let anonymous = AxumTestRequest::get("/api/admin/config/catalog")
        .send(router(&resources))
        .await;
    assert_eq!(anonymous.status(), 401);

    let (_, _, user_auth) =
        create_user_with_role(&resources, "config-athlete@authz.test", UserRole::User).await;
    for (method, path) in [
        ("get", "/api/admin/config/catalog"),
        ("put", "/api/admin/config"),
        ("post", "/api/admin/config/reset"),
    ] {
        let request = match method {
            "get" => AxumTestRequest::get(path),
            "put" => AxumTestRequest::put(path).json(&update_body(4)),
            _ => AxumTestRequest::post(path).json(&json!({ "category": "usage_quotas" })),
        };
        let athlete = request
            .header("authorization", &user_auth)
            .send(router(&resources))
            .await;
        assert_eq!(athlete.status(), 403, "{method} {path}");
        let body: Value = athlete.json();
        assert_eq!(body["message"], "Admin privileges required", "{body}");
    }
}
