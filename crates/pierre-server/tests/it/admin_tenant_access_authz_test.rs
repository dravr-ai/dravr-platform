// ABOUTME: Regression tests for cross-tenant authz on web-admin financial endpoints
// ABOUTME: Only an admin reads another tenant's LLM usage or the platform billing export; a tenant owner who is not one is refused (CWE-863)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]

use crate::common;
use crate::helpers;

use anyhow::Result;
use common::{create_test_server_resources, generate_test_token};
use dravr_tronc::dates::Timestamp;
use helpers::axum_test::AxumTestRequest;
use pierre_core::models::{ConversationTurnId, InsertLlmUsage, Tenant, TenantId, User, UserStatus};
use pierre_core::models::{TurnOrigin, UsageAttribution};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_web_admin::WebAdminRoutes;
use pierre_test_support::account::accept_current_terms;
use serial_test::serial;
use std::sync::Arc;
use uuid::Uuid;

/// Build a fresh `WebAdminRoutes` router backed by the given server resources.
/// A router is consumed by each `send`, so callers build one per request.
fn router(resources: &Arc<ServerContext>) -> axum::Router {
    WebAdminRoutes::routes(resources.web_admin_context())
}

/// Create a user with the given role, provision a dedicated tenant, associate
/// the two, and return `(user_id, tenant_id, "Bearer <jwt>")`.
async fn create_user_with_role(
    resources: &Arc<ServerContext>,
    email: &str,
    role: UserRole,
) -> (Uuid, TenantId, String) {
    let password_hash = bcrypt::hash("password123", bcrypt::DEFAULT_COST).unwrap();

    let mut user = User::new(
        email.to_owned(),
        password_hash,
        Some("Test User".to_owned()),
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

/// Seed `count` LLM usage rows for the given tenant/user.
async fn seed_usage(resources: &Arc<ServerContext>, tenant_id: &str, user_id: &str, count: usize) {
    for i in 0..count {
        let offset = i as i64;
        let params = InsertLlmUsage {
            tenant_id,
            user_id,
            conversation_id: None,
            turn_id: ConversationTurnId::new(),
            provider: "openai",
            model: "gpt-4o-mini",
            prompt_tokens: 100 + (offset * 10),
            completion_tokens: 50 + (offset * 5),
            total_tokens: 150 + (offset * 15),
            cached_tokens: 0,
            cached_write_tokens: 0,
            cached_write_1h_tokens: 0,
            reasoning_tokens: 0,
            call_type: "chat",
            tool_calls_count: 0,
            tools_called: "[]",
            execution_time_ms: Some(200),
            cost_usd: 0.0,
            call_sequence: None,
            attribution: UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
        };
        resources
            .common
            .repos
            .llm_usage
            .insert_llm_usage(&params)
            .await
            .unwrap();
    }
}

// ============================================================================
// handle_export_billing — /api/admin/billing/export (platform-wide)
// ============================================================================

/// The platform-wide billing export is an admin's only: the owner of a
/// tenant, who is not an admin, is denied (403). There is one admin role
/// (carnet#1567), so the boundary this pinned between a tenant admin and the
/// tier above it now sits between a user and an admin.
#[tokio::test]
#[serial]
async fn test_billing_export_denied_for_a_tenant_owner_who_is_not_an_admin() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let (_a_id, _a_tenant, a_token) =
        create_user_with_role(&resources, "authz_export_owner@test.com", UserRole::User).await;

    let response = AxumTestRequest::get("/api/admin/billing/export?period=2026-07&format=json")
        .header("authorization", &a_token)
        .send(router(&resources))
        .await;

    assert_eq!(
        response.status(),
        403,
        "platform-wide billing export must be admin only"
    );
    Ok(())
}

/// An admin is allowed the platform-wide billing export (200).
#[tokio::test]
#[serial]
async fn test_billing_export_allowed_for_admin() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let (_s_id, _s_tenant, s_token) =
        create_user_with_role(&resources, "authz_export_super@test.com", UserRole::Admin).await;

    let response = AxumTestRequest::get("/api/admin/billing/export?period=2026-07&format=json")
        .header("authorization", &s_token)
        .send(router(&resources))
        .await;

    assert_eq!(
        response.status(),
        200,
        "an admin must be allowed the platform-wide billing export"
    );
    Ok(())
}

/// The export holds the calls of the month it names and no other: a month with
/// no call is empty, and the current month holds the calls just made.
#[tokio::test]
#[serial]
async fn test_billing_export_holds_only_the_requested_month() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let (s_id, s_tenant, s_token) =
        create_user_with_role(&resources, "authz_export_month@test.com", UserRole::Admin).await;
    seed_usage(&resources, &s_tenant.to_string(), &s_id.to_string(), 3).await;

    let export = |period: String| {
        let token = s_token.clone();
        let resources = Arc::clone(&resources);
        async move {
            let response = AxumTestRequest::get(&format!(
                "/api/admin/billing/export?period={period}&format=json"
            ))
            .header("authorization", &token)
            .send(router(&resources))
            .await;
            assert_eq!(response.status(), 200);
            let rows: Vec<serde_json::Value> = response.json();
            rows.into_iter()
                .filter(|row| row["user_id"] == s_id.to_string())
                .count()
        }
    };

    assert_eq!(
        export("2020-01".to_owned()).await,
        0,
        "bug: a month with no call must export no row"
    );
    assert_eq!(
        export(Timestamp::now().format("%Y-%m").unwrap()).await,
        3,
        "the current month must export the calls made in it"
    );
    Ok(())
}

// ============================================================================
// handle_get_user_usage — /api/admin/users/{user_id}/usage (per-user)
// ============================================================================

/// The owner of one tenant, who is not an admin, must be denied the per-user
/// usage of a user who belongs to a different tenant (403).
#[tokio::test]
#[serial]
async fn test_tenant_owner_denied_cross_tenant_user_usage() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let (_a_id, _a_tenant, a_token) = create_user_with_role(
        &resources,
        "authz_user_usage_owner@test.com",
        UserRole::User,
    )
    .await;
    let (target_id, target_tenant, _t_token) = create_user_with_role(
        &resources,
        "authz_user_usage_target@test.com",
        UserRole::User,
    )
    .await;
    seed_usage(
        &resources,
        &target_tenant.to_string(),
        &target_id.to_string(),
        2,
    )
    .await;

    let response = AxumTestRequest::get(&format!("/api/admin/users/{target_id}/usage"))
        .header("authorization", &a_token)
        .send(router(&resources))
        .await;

    assert_eq!(
        response.status(),
        403,
        "a tenant owner must not read a foreign-tenant user's per-user usage"
    );
    Ok(())
}

/// An admin may read any user's per-user usage (200).
#[tokio::test]
#[serial]
async fn test_admin_allowed_cross_tenant_user_usage() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let (_s_id, _s_tenant, s_token) = create_user_with_role(
        &resources,
        "authz_user_usage_super@test.com",
        UserRole::Admin,
    )
    .await;
    let (target_id, target_tenant, _t_token) = create_user_with_role(
        &resources,
        "authz_user_usage_target2@test.com",
        UserRole::User,
    )
    .await;
    seed_usage(
        &resources,
        &target_tenant.to_string(),
        &target_id.to_string(),
        2,
    )
    .await;

    let response = AxumTestRequest::get(&format!("/api/admin/users/{target_id}/usage"))
        .header("authorization", &s_token)
        .send(router(&resources))
        .await;

    assert_eq!(
        response.status(),
        200,
        "an admin must be allowed any user's per-user usage"
    );
    Ok(())
}
