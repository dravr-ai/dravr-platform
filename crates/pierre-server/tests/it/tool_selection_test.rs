// ABOUTME: Integration tests for ToolSelectionService per-tenant tool configuration
// ABOUTME: Tests effective tools computation, tenant fallback, overrides, and caching
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_config::tool_selection::ToolSelectionConfig;
use pierre_core::errors::ErrorCode;
use pierre_core::models::{EffectiveTool, TenantId, TenantPlan, ToolEnablementSource};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_tool_runtime::tool_selection::ToolSelectionService;
use std::sync::Arc;

use crate::common;

/// Create a `ToolSelectionService` with the test database
fn create_test_service(db: &Arc<Database>) -> ToolSelectionService {
    ToolSelectionService::new(&Arc::clone(db.repositories()))
}

/// Create a `ToolSelectionService` with specific disabled tools
fn create_test_service_with_disabled(
    db: &Arc<Database>,
    disabled_tools: Vec<String>,
) -> ToolSelectionService {
    let config = ToolSelectionConfig::with_disabled_tools(disabled_tools);
    ToolSelectionService::with_config(&Arc::clone(db.repositories()), config)
}

#[tokio::test]
async fn test_get_effective_tools_returns_catalog() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let service = create_test_service(&db);

    // Use a random tenant_id: it does not exist, so it is on Starter
    let tenant_id = TenantId::generate();

    let tools = service
        .get_effective_tools(tenant_id)
        .await
        .expect("Failed to get effective tools");

    // Should return all tools from catalog
    assert!(!tools.is_empty(), "Should return tools from catalog");

    // Every seeded tool is a Starter tool
    let all_enabled = tools.iter().all(|t| t.is_enabled);
    assert!(
        all_enabled,
        "Every seeded tool should be enabled on Starter"
    );

    // All should have Default source (no overrides)
    let all_default = tools
        .iter()
        .all(|t| t.source == ToolEnablementSource::Default);
    assert!(all_default, "All tools should have Default source");
}

#[tokio::test]
async fn test_get_effective_tools_handles_missing_tenant() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let service = create_test_service(&db);

    // Use a tenant_id that doesn't exist
    let nonexistent_tenant_id = TenantId::generate();

    // Should NOT return an error - should fallback gracefully
    let result = service.get_effective_tools(nonexistent_tenant_id).await;

    assert!(
        result.is_ok(),
        "Should not error on missing tenant, got: {:?}",
        result.err()
    );

    let tools = result.unwrap();
    assert!(
        !tools.is_empty(),
        "Should return tools even for missing tenant"
    );
}

/// Raise one catalogue tool above Starter, in this test's own database: no
/// seeded tool is, so nothing else shows which plan applied.
async fn gate_at(db: &Arc<Database>, tool_name: &str, min_plan: TenantPlan) {
    let catalog = &db.repositories().tool_selection;
    let mut entry = catalog
        .get_tool_catalog_entry(tool_name)
        .await
        .unwrap()
        .expect("the gated tool has a catalogue row");
    entry.min_plan = min_plan;
    catalog.upsert_tool_catalog_entry(&entry).await.unwrap();
}

#[tokio::test]
async fn a_tenant_that_does_not_exist_gets_starter_tools_only() {
    let db = Arc::new(common::create_test_database().await.unwrap());
    gate_at(&db, "get_stats", TenantPlan::Professional).await;
    gate_at(&db, "analyze_activity", TenantPlan::Enterprise).await;
    let service = create_test_service(&db);
    let tenant_id = TenantId::generate();

    // Asked one tool at a time before the list is cached, then from the list.
    for tool in ["get_stats", "analyze_activity"] {
        assert!(
            !service.is_tool_enabled(tenant_id, tool).await.unwrap(),
            "bug: {tool} is above Starter and a missing tenant may call it"
        );
    }
    let tools = service.get_effective_tools(tenant_id).await.unwrap();
    for tool in ["get_stats", "analyze_activity"] {
        let listed = tools.iter().find(|t| t.tool_name == tool).unwrap();
        assert_eq!(
            (listed.is_enabled, listed.source),
            (false, ToolEnablementSource::PlanRestriction),
            "bug: {tool} is above Starter and a missing tenant is offered it"
        );
    }
    assert!(
        tools
            .iter()
            .any(|t| t.tool_name == "get_activities" && t.is_enabled),
        "bug: a missing tenant lost the Starter tools"
    );
}

/// Run `sql` on this test's own database. Renaming a table away and back is
/// how a test makes the reads of that one table fail, then recover.
async fn run_sql(db: &Database, sql: &'static str) {
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::raw_sql(sql).execute(sqlite.pool()).await.unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::raw_sql(sql).execute(pg.pool()).await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_failed_tenant_read_gives_starter_tools_until_the_next_read_succeeds() {
    let db = common::create_test_database().await.unwrap();
    gate_at(&db, "get_stats", TenantPlan::Professional).await;
    let (_, _, tenant_id) =
        common::create_test_user_with_plan(&db, "failed-read@example.com", "professional")
            .await
            .unwrap();
    let service = create_test_service(&db);

    run_sql(&db, "ALTER TABLE tenants RENAME TO tenants_unreadable").await;
    assert!(
        !service
            .is_tool_enabled(tenant_id, "get_stats")
            .await
            .unwrap(),
        "bug: a plan nobody could read unlocked a Professional tool"
    );
    let get_stats = |tools: Vec<EffectiveTool>| {
        tools
            .into_iter()
            .find(|tool| tool.tool_name == "get_stats")
            .map(|tool| (tool.is_enabled, tool.source))
            .unwrap()
    };
    assert_eq!(
        get_stats(service.get_effective_tools(tenant_id).await.unwrap()),
        (false, ToolEnablementSource::PlanRestriction),
        "bug: a plan nobody could read offered a Professional tool"
    );

    run_sql(&db, "ALTER TABLE tenants_unreadable RENAME TO tenants").await;
    assert_eq!(
        get_stats(service.get_effective_tools(tenant_id).await.unwrap()),
        (true, ToolEnablementSource::Default),
        "bug: one failed read keeps a paying tenant on Starter from the cache"
    );
}

#[tokio::test]
async fn a_failed_override_read_is_an_error_and_not_the_tools_default() {
    let db = common::create_test_database().await.unwrap();
    let (user_id, _, tenant_id) =
        common::create_test_user_with_plan(&db, "failed-override@example.com", "starter")
            .await
            .unwrap();
    let service = create_test_service(&db);
    service
        .set_tool_override(tenant_id, "get_activities", false, user_id, None)
        .await
        .unwrap();

    run_sql(
        &db,
        "ALTER TABLE tenant_tool_overrides RENAME TO overrides_unreadable",
    )
    .await;
    let refusal = service
        .is_tool_enabled(tenant_id, "get_activities")
        .await
        .expect_err("bug: a tool an admin turned off came back on when its row could not be read");
    // The gates read `ResourceNotFound` as a tool outside the catalogue, which
    // they let through.
    assert_ne!(
        refusal.code,
        ErrorCode::ResourceNotFound,
        "bug: the failed read passes for an uncatalogued tool: {refusal}"
    );
}

#[tokio::test]
async fn test_get_enabled_tools_filters_correctly() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    // Create service with one tool globally disabled
    let service = create_test_service_with_disabled(&db, vec!["analyze_activity".to_owned()]);

    let tenant_id = TenantId::generate();

    let enabled_tools = service
        .get_enabled_tools(tenant_id)
        .await
        .expect("Failed to get enabled tools");

    // Should not contain the disabled tool
    let has_disabled = enabled_tools
        .iter()
        .any(|t| t.tool_name == "analyze_activity");
    assert!(
        !has_disabled,
        "Enabled tools should not contain globally disabled tool"
    );
}

#[tokio::test]
async fn test_is_tool_enabled_global_disabled() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    // Create service with specific tool globally disabled
    let service = create_test_service_with_disabled(&db, vec!["get_activities".to_owned()]);

    let tenant_id = TenantId::generate();

    // Check globally disabled tool
    let is_enabled = service
        .is_tool_enabled(tenant_id, "get_activities")
        .await
        .expect("Failed to check tool enablement");

    assert!(!is_enabled, "Globally disabled tool should not be enabled");

    // Check that a non-disabled tool IS enabled
    let other_enabled = service
        .is_tool_enabled(tenant_id, "get_athlete")
        .await
        .expect("Failed to check tool enablement");

    assert!(other_enabled, "Non-disabled tool should be enabled");
}

#[tokio::test]
async fn test_is_tool_enabled_nonexistent_tool() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let service = create_test_service(&db);
    let tenant_id = TenantId::generate();

    // Check a tool that doesn't exist
    let result = service
        .is_tool_enabled(tenant_id, "nonexistent_tool_xyz")
        .await;

    assert!(
        result.is_err(),
        "Should error for nonexistent tool in catalog"
    );
}

#[tokio::test]
async fn test_globally_disabled_tools_getter() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let disabled = vec!["tool_a".to_owned(), "tool_b".to_owned()];
    let service = create_test_service_with_disabled(&db, disabled);

    let returned_disabled = service.get_globally_disabled_tools();

    assert_eq!(returned_disabled.len(), 2);
    assert!(returned_disabled.contains(&"tool_a".to_owned()));
    assert!(returned_disabled.contains(&"tool_b".to_owned()));
}

#[tokio::test]
async fn test_has_globally_disabled_tools() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    // Service with no disabled tools
    let service_none = create_test_service(&db);
    assert!(
        !service_none.has_globally_disabled_tools(),
        "Should return false when no tools disabled"
    );

    // Service with disabled tools
    let service_some = create_test_service_with_disabled(&db, vec!["some_tool".to_owned()]);
    assert!(
        service_some.has_globally_disabled_tools(),
        "Should return true when tools are disabled"
    );
}

#[tokio::test]
async fn test_get_availability_summary() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let service = create_test_service(&db);
    let tenant_id = TenantId::generate();

    let summary = service
        .get_availability_summary(tenant_id)
        .await
        .expect("Failed to get availability summary");

    // Should have tools
    assert!(summary.total_tools > 0, "Should have total tools");

    // Every seeded tool is a Starter tool
    assert_eq!(
        summary.enabled_tools, summary.total_tools,
        "Every seeded tool should be enabled on Starter"
    );

    // No overrides initially
    assert_eq!(summary.overridden_tools, 0, "No overrides initially");

    // No seeded tool is above Starter
    assert_eq!(
        summary.plan_restricted_tools, 0,
        "No seeded tool is above Starter"
    );

    // Should have category breakdown
    assert!(
        !summary.by_category.is_empty(),
        "Should have category breakdown"
    );
}

#[tokio::test]
async fn test_effective_tools_source_for_global_disabled() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let service = create_test_service_with_disabled(&db, vec!["analyze_activity".to_owned()]);

    let tenant_id = TenantId::generate();

    let tools = service
        .get_effective_tools(tenant_id)
        .await
        .expect("Failed to get effective tools");

    // Find the disabled tool
    let disabled_tool = tools
        .iter()
        .find(|t| t.tool_name == "analyze_activity")
        .expect("Should find analyze_activity in catalog");

    assert!(!disabled_tool.is_enabled, "Tool should be disabled");
    assert_eq!(
        disabled_tool.source,
        ToolEnablementSource::GlobalDisabled,
        "Source should be GlobalDisabled"
    );
}

#[tokio::test]
async fn test_cache_invalidation() {
    let db = Arc::new(
        common::create_test_database()
            .await
            .expect("Failed to create test database"),
    );

    let service = create_test_service(&db);
    let tenant_id = TenantId::generate();

    // First call populates cache
    let tools1 = service
        .get_effective_tools(tenant_id)
        .await
        .expect("Failed to get effective tools");

    // Invalidate cache
    service.invalidate_tenant(tenant_id).await;

    // Second call should work (cache miss, recompute)
    let tools2 = service
        .get_effective_tools(tenant_id)
        .await
        .expect("Failed to get effective tools after invalidation");

    assert_eq!(
        tools1.len(),
        tools2.len(),
        "Should return same tools after cache invalidation"
    );
}
