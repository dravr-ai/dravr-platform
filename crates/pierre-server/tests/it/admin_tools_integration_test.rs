// ABOUTME: Integration tests for admin MCP tool handlers driven through UniversalToolExecutor
// ABOUTME: Covers the 8 admin agent tools end-to-end: happy path, not-found, and non-admin rejection
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Admin Tool Handler Integration Tests
//!
//! Tests the 8 admin MCP tools via the `UniversalToolExecutor`:
//! - `admin_list_system_agents`
//! - `admin_create_system_agent`
//! - `admin_get_system_agent`
//! - `admin_update_system_agent`
//! - `admin_delete_system_agent`
//! - `admin_assign_agent`
//! - `admin_unassign_agent`
//! - `admin_list_agent_assignments`
//!
//! Each tool is exercised with at least: happy path against an admin caller,
//! a failure path (not-found or missing required arg), and the non-admin
//! rejection path the dispatch chokepoint's `ADMIN_ONLY` gate enforces on every
//! handler.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use anyhow::Result;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::agents::CreateAgentRequest;
use pierre_core::models::groups::{GroupDigestMode, GroupRespondMode};
use pierre_core::models::{CoachingGroup, Tenant, TenantId, User, UserStatus};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::permissions::UserRole;
use pierre_tool_runtime::protocols::ProtocolError;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

use crate::common;

// ============================================================================
// Test Setup
// ============================================================================

async fn create_admin_test_executor() -> Result<Arc<UniversalToolExecutor>> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    Ok(Arc::new(
        UniversalToolExecutor::new(resources).with_scopes(OAuthScope::self_grant()),
    ))
}

/// Create an admin user with their own tenant. The user is marked `UserRole::Admin`
/// so the `ADMIN_ONLY` gate and each handler's `ctx.require_admin()` accept them.
async fn create_admin_user(executor: &UniversalToolExecutor) -> Result<(Uuid, String)> {
    let email = format!("admin_test_{}@example.com", Uuid::new_v4());
    let password_hash = bcrypt::hash("password123", bcrypt::DEFAULT_COST)?;
    let mut user = User::new(email.clone(), password_hash, Some("Test Admin".to_owned()));
    user.role = UserRole::Admin;
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());
    let user_id = user.id;
    executor.resources.repos().users.create(&user).await?;

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: format!("Admin Tenant for {email}"),
        slug: format!("admin-tenant-{tenant_id}"),
        domain: None,
        plan: "starter".to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    executor.resources.repos().tenants.create(&tenant).await?;
    executor
        .resources
        .repos()
        .users
        .update_tenant_id(user_id, tenant_id)
        .await?;

    Ok((user_id, tenant_id.to_string()))
}

/// Create a regular (non-admin) user. The dispatch chokepoint's `ADMIN_ONLY` gate
/// refuses this caller with `ProtocolError::PermissionDenied`.
async fn create_regular_user(executor: &UniversalToolExecutor) -> Result<(Uuid, String)> {
    let email = format!("regular_test_{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(executor.resources.database(), &email).await?;
    let tenants = executor.resources.repos().tenants.get_all().await?;
    let user_tenant = tenants
        .iter()
        .find(|t| t.owner_user_id == user_id)
        .ok_or_else(|| anyhow::anyhow!("regular user should have tenant"))?;
    Ok((user_id, user_tenant.id.to_string()))
}

fn make_request(tool: &str, params: Value, user_id: Uuid, tenant_id: &str) -> UniversalRequest {
    UniversalRequest {
        tool_name: tool.to_owned(),
        parameters: params,
        user_id: user_id.to_string(),
        protocol: "test".to_owned(),
        tenant_id: Some(tenant_id.to_owned()),
    }
}

/// Create a system agent via `admin_create_system_agent` and return its id.
async fn create_system_agent(
    executor: &UniversalToolExecutor,
    admin_id: Uuid,
    admin_tenant: &str,
    title: &str,
) -> Result<String> {
    let resp = executor
        .execute_tool(make_request(
            "admin_create_system_agent",
            json!({
                "title": title,
                "system_prompt": "You are a helpful test coach.",
                "category": "training",
            }),
            admin_id,
            admin_tenant,
        ))
        .await?;
    assert!(resp.success, "create system agent should succeed");
    let id = resp.result.as_ref().unwrap()["id"]
        .as_str()
        .expect("created coach must have id")
        .to_owned();
    Ok(id)
}

/// Assert that a non-admin caller is rejected with the canonical authorization
/// refusal: the structured `PermissionDenied` variant naming the tool, rendered
/// as a 403 whose reason survives sanitization — never the input-validation
/// shape (400), which would tell the caller to fix a request that is fine.
fn assert_permission_denied(err: ProtocolError, tool: &str) {
    match &err {
        ProtocolError::PermissionDenied { tool_name, reason } => {
            assert_eq!(tool_name, tool, "the refusal must name the tool refused");
            assert_eq!(reason, "Admin access required", "{tool}: wrong reason");
        }
        other => panic!("{tool}: expected PermissionDenied, got {other:?}"),
    }
    assert_eq!(
        err.to_string(),
        format!("Permission denied for '{tool}': Admin access required")
    );

    let app_error = AppError::from(err);
    assert_eq!(app_error.code, ErrorCode::PermissionDenied);
    assert_eq!(
        app_error.http_status(),
        403,
        "{tool}: a refusal is forbidden, not bad input"
    );
    assert_eq!(
        app_error.sanitized_message(),
        format!("Permission denied for '{tool}': Admin access required"),
        "{tool}: the reason must reach the client, not the code's generic sentence"
    );
}

// ============================================================================
// Tool registration sanity check
// ============================================================================

#[tokio::test]
async fn test_admin_tools_registered() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let names: Vec<String> = executor
        .resources
        .tool_registry()
        .tool_names()
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
    for expected in [
        "admin_list_system_agents",
        "admin_create_system_agent",
        "admin_get_system_agent",
        "admin_update_system_agent",
        "admin_delete_system_agent",
        "admin_assign_agent",
        "admin_unassign_agent",
        "admin_list_agent_assignments",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "tool registry missing {expected}"
        );
    }
    Ok(())
}

// ============================================================================
// admin_list_system_agents
// ============================================================================

#[tokio::test]
async fn test_admin_list_system_agents_empty() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_list_system_agents",
            json!({}),
            admin_id,
            &tenant,
        ))
        .await?;

    assert!(resp.success, "list should succeed: {:?}", resp.error);
    let result = resp.result.unwrap();
    assert_eq!(result["count"].as_u64().unwrap(), 0);
    let leftover = result["agents"].as_array().unwrap();
    assert!(leftover.is_empty(), "expected empty, got {leftover:?}");
    Ok(())
}

#[tokio::test]
async fn test_admin_list_system_agents_after_create() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    create_system_agent(&executor, admin_id, &tenant, "Sample Coach A").await?;
    create_system_agent(&executor, admin_id, &tenant, "Sample Coach B").await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_list_system_agents",
            json!({}),
            admin_id,
            &tenant,
        ))
        .await?;

    assert!(resp.success);
    let result = resp.result.unwrap();
    assert_eq!(result["count"].as_u64().unwrap(), 2);
    let titles: Vec<&str> = result["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    assert!(titles.contains(&"Sample Coach A"));
    assert!(titles.contains(&"Sample Coach B"));
    Ok(())
}

#[tokio::test]
async fn test_admin_list_system_agents_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_list_system_agents",
            json!({}),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin caller must be rejected");
    assert_permission_denied(err, "admin_list_system_agents");
    Ok(())
}

// ============================================================================
// admin_create_system_agent
// ============================================================================

#[tokio::test]
async fn test_admin_create_system_agent_happy_path() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_create_system_agent",
            json!({
                "title": "Marathon Agent",
                "system_prompt": "Periodization expert for marathon runners.",
                "description": "Marathon-focused system agent",
                "category": "training",
                "tags": ["running", "marathon"],
            }),
            admin_id,
            &tenant,
        ))
        .await?;

    assert!(resp.success, "create should succeed: {:?}", resp.error);
    let result = resp.result.unwrap();
    assert_eq!(result["title"].as_str().unwrap(), "Marathon Agent");
    assert!(result["is_system"].as_bool().unwrap());
    assert!(result["id"].as_str().is_some());
    Ok(())
}

#[tokio::test]
async fn test_admin_create_system_agent_missing_title() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_create_system_agent",
            json!({ "system_prompt": "no title here" }),
            admin_id,
            &tenant,
        ))
        .await
        .expect_err("missing title must reject");
    match err {
        ProtocolError::InvalidParameters(_) => {}
        other => panic!("expected InvalidParameters, got {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn test_admin_create_system_agent_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_create_system_agent",
            json!({ "title": "x", "system_prompt": "y" }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_create_system_agent");
    Ok(())
}

// ============================================================================
// admin_get_system_agent
// ============================================================================

#[tokio::test]
async fn test_admin_get_system_agent_happy_path() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "Coach To Fetch").await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_get_system_agent",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await?;

    assert!(resp.success, "get should succeed: {:?}", resp.error);
    let result = resp.result.unwrap();
    assert_eq!(result["title"].as_str().unwrap(), "Coach To Fetch");
    Ok(())
}

#[tokio::test]
async fn test_admin_get_system_agent_not_found() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    let bogus = Uuid::new_v4().to_string();
    let resp = executor
        .execute_tool(make_request(
            "admin_get_system_agent",
            json!({ "agent_id": bogus }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(!resp.success, "unknown coach_id must return success=false");
    let err_msg = resp
        .error
        .as_deref()
        .expect("not-found response must carry an error message");
    assert!(
        err_msg.contains("not found"),
        "expected 'not found' in error message, got: {err_msg}"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_get_system_agent_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_get_system_agent",
            json!({ "agent_id": Uuid::new_v4().to_string() }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_get_system_agent");
    Ok(())
}

// ============================================================================
// admin_update_system_agent
// ============================================================================

#[tokio::test]
async fn test_admin_update_system_agent_happy_path() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "Original Title").await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_update_system_agent",
            json!({
                "agent_id": agent_id,
                "title": "Renamed Title",
                "description": "Updated description",
            }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(resp.success, "update should succeed: {:?}", resp.error);

    // Verify via get
    let get = executor
        .execute_tool(make_request(
            "admin_get_system_agent",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert_eq!(
        get.result.unwrap()["title"].as_str().unwrap(),
        "Renamed Title"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_update_system_agent_not_found() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    let bogus = Uuid::new_v4().to_string();
    let resp = executor
        .execute_tool(make_request(
            "admin_update_system_agent",
            json!({ "agent_id": bogus, "title": "x" }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(!resp.success, "unknown coach_id must return success=false");
    let err_msg = resp.error.as_deref().expect("error message expected");
    assert!(
        err_msg.contains("not found"),
        "expected 'not found' in error, got: {err_msg}"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_update_system_agent_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_update_system_agent",
            json!({ "agent_id": Uuid::new_v4().to_string(), "title": "x" }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_update_system_agent");
    Ok(())
}

// ============================================================================
// admin_delete_system_agent
// ============================================================================

#[tokio::test]
async fn test_admin_delete_system_agent_happy_path() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "To Delete").await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_delete_system_agent",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(resp.success, "delete should succeed: {:?}", resp.error);

    // Subsequent list should be empty
    let list = executor
        .execute_tool(make_request(
            "admin_list_system_agents",
            json!({}),
            admin_id,
            &tenant,
        ))
        .await?;
    assert_eq!(list.result.unwrap()["count"].as_u64().unwrap(), 0);
    Ok(())
}

/// A group runs the agent: the refusal reaches the admin as the request error
/// it is, with its reason, not as an internal failure (carnet#1928).
#[tokio::test]
async fn test_admin_delete_system_agent_a_group_runs_says_why() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "Group's agent").await?;
    let tenant_id = TenantId::parse_str(&tenant)?;
    let now = Timestamp::now();
    executor
        .resources
        .repos()
        .groups
        .create_group(
            tenant_id,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant.clone(),
                name: "Admin crew".to_owned(),
                description: None,
                agent_id: agent_id.clone(),
                owner_id: admin_id,
                coach_user_id: None,
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::default(),
                digest_mode: GroupDigestMode::Off,
                max_members: 10,
                is_active: true,
                channel_type: None,
                channel_chat_id: None,
                chat_connection: None,
                created_at: now,
                updated_at: now,
            },
        )
        .await?;

    let err = executor
        .execute_tool(make_request(
            "admin_delete_system_agent",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await
        .expect_err("a group still runs the agent");
    assert!(
        matches!(&err, ProtocolError::InvalidParameters(reason)
            if reason.contains("A coaching group still runs on this agent")),
        "bug: the refusal lost its reason: {err:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_delete_system_agent_not_found() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;

    let bogus = Uuid::new_v4().to_string();
    let resp = executor
        .execute_tool(make_request(
            "admin_delete_system_agent",
            json!({ "agent_id": bogus }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(!resp.success, "unknown coach_id must return success=false");
    let err_msg = resp.error.as_deref().expect("error message expected");
    assert!(
        err_msg.contains("not found"),
        "expected 'not found' in error, got: {err_msg}"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_delete_system_agent_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_delete_system_agent",
            json!({ "agent_id": Uuid::new_v4().to_string() }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_delete_system_agent");
    Ok(())
}

// ============================================================================
// admin_assign_agent
// ============================================================================

#[tokio::test]
async fn test_admin_assign_agent_happy_path() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, admin_tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &admin_tenant, "Assignable").await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_assign_agent",
            json!({
                "agent_id": agent_id,
                "user_id": admin_id.to_string(),
            }),
            admin_id,
            &admin_tenant,
        ))
        .await?;
    assert!(resp.success, "assign should succeed: {:?}", resp.error);
    Ok(())
}

#[tokio::test]
async fn test_admin_assign_agent_missing_user_id() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "x").await?;

    let result = executor
        .execute_tool(make_request(
            "admin_assign_agent",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await;
    assert!(result.is_err(), "missing user_id must fail");
    Ok(())
}

#[tokio::test]
async fn test_admin_assign_agent_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_assign_agent",
            json!({
                "agent_id": Uuid::new_v4().to_string(),
                "user_id": user_id.to_string(),
            }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_assign_agent");
    Ok(())
}

// ============================================================================
// admin_unassign_agent
// ============================================================================

#[tokio::test]
async fn test_admin_unassign_agent_happy_path() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "Reversible").await?;

    // Assign first
    let assign = executor
        .execute_tool(make_request(
            "admin_assign_agent",
            json!({
                "agent_id": agent_id,
                "user_id": admin_id.to_string(),
            }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(assign.success);

    // Then unassign
    let unassign = executor
        .execute_tool(make_request(
            "admin_unassign_agent",
            json!({
                "agent_id": agent_id,
                "user_id": admin_id.to_string(),
            }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(
        unassign.success,
        "unassign should succeed: {:?}",
        unassign.error
    );
    Ok(())
}

/// The tool ends an access to a system agent of the admin's tenant only, as the
/// console does: an access to a user's own agent is not the admin's to end.
#[tokio::test]
async fn test_admin_unassign_agent_refuses_an_agent_that_is_not_a_system_agent() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let (member_id, _) = create_regular_user(&executor).await?;
    let tenant_id = TenantId::parse_str(&tenant)?;
    let repos = executor.resources.repos();
    repos.users.update_tenant_id(member_id, tenant_id).await?;
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": "Private",
        "system_prompt": "Mine.",
        "category": "training",
        "tags": [],
    }))?;
    let agent_id = repos
        .agents
        .create(admin_id, tenant_id, &request)
        .await?
        .id
        .to_string();
    assert!(
        repos
            .agents
            .assign_agent(&agent_id, member_id, admin_id)
            .await?
    );

    let err = executor
        .execute_tool(make_request(
            "admin_unassign_agent",
            json!({ "agent_id": agent_id, "user_id": member_id.to_string() }),
            admin_id,
            &tenant,
        ))
        .await
        .expect_err("not a system agent");
    assert!(
        matches!(&err, ProtocolError::InvalidParameters(reason)
            if reason.contains("System agent not found")),
        "{err:?}"
    );
    assert!(
        repos
            .agents
            .get_by_id(&agent_id, member_id, tenant_id)
            .await?
            .is_some(),
        "bug: the refused call ended the access"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_unassign_agent_missing_user_id() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "x").await?;

    let result = executor
        .execute_tool(make_request(
            "admin_unassign_agent",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await;
    assert!(result.is_err(), "missing user_id must fail");
    Ok(())
}

#[tokio::test]
async fn test_admin_unassign_agent_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_unassign_agent",
            json!({
                "agent_id": Uuid::new_v4().to_string(),
                "user_id": user_id.to_string(),
            }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_unassign_agent");
    Ok(())
}

// ============================================================================
// admin_list_agent_assignments
// ============================================================================

#[tokio::test]
async fn test_admin_list_agent_assignments_empty() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "Unassigned").await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_list_agent_assignments",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(resp.success, "list should succeed: {:?}", resp.error);
    let result = resp.result.unwrap();
    let assignments = result["assignments"]
        .as_array()
        .or_else(|| result["users"].as_array())
        .unwrap_or(&Vec::new())
        .clone();
    assert!(
        assignments.is_empty(),
        "fresh coach should have no assignments, got {assignments:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_list_agent_assignments_with_assignment() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (admin_id, tenant) = create_admin_user(&executor).await?;
    let agent_id = create_system_agent(&executor, admin_id, &tenant, "Assigned").await?;

    executor
        .execute_tool(make_request(
            "admin_assign_agent",
            json!({
                "agent_id": agent_id,
                "user_id": admin_id.to_string(),
            }),
            admin_id,
            &tenant,
        ))
        .await?;

    let resp = executor
        .execute_tool(make_request(
            "admin_list_agent_assignments",
            json!({ "agent_id": agent_id }),
            admin_id,
            &tenant,
        ))
        .await?;
    assert!(resp.success);
    let result = resp.result.unwrap();
    let assignments = result["assignments"]
        .as_array()
        .or_else(|| result["users"].as_array())
        .expect("list response must contain assignments array");
    assert_eq!(
        assignments.len(),
        1,
        "expected 1 assignment, got {assignments:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_admin_list_agent_assignments_rejects_non_admin() -> Result<()> {
    let executor = create_admin_test_executor().await?;
    let (user_id, tenant) = create_regular_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "admin_list_agent_assignments",
            json!({ "agent_id": Uuid::new_v4().to_string() }),
            user_id,
            &tenant,
        ))
        .await
        .expect_err("non-admin must be rejected");
    assert_permission_denied(err, "admin_list_agent_assignments");
    Ok(())
}
