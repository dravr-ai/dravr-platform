// ABOUTME: Strict E2E regression tests for MCP tools/list exact tool counts per auth tier.
// ABOUTME: Spawns real HTTP server, asserts exact tool-set parity to prevent silent tool loss.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//
// Why this exists
// ===============
// We shipped a regression where MCP `tools/list` responses dropped from 80+ tools to 15
// without any existing E2E test failing. The pre-existing e2e suites either:
//   - mocked the tool list in-process (mcp_comprehensive_client_e2e_test.rs),
//   - asserted only `!tools.is_empty()` (mcp_sse_real_server_e2e_test.rs), or
//   - used loose `>=` comparisons between auth tiers (routes_mcp_http_test.rs).
//
// None of them pinned the *exact* public set, nor asserted a count floor for the
// authenticated tier. This file closes that gap by driving a real HTTP MCP server
// end-to-end and comparing the wire response against concrete tool sets/thresholds.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use anyhow::Result;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::TenantPlan;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::{
    mcp::resources::ServerContext, tools::registry_builtin::register_builtin_tools,
};
use pierre_tool_runtime::registry::ToolRegistry;
use pierre_tool_runtime::tool_access::{self, Caller, CallerRole};
use reqwest::Client;
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc};
use uuid::Uuid;

/// Floor for the admin/owner authenticated tool set. Used to catch silent regressions.
///
/// The full registry currently exposes 73+ tools (see `mcp_tools_unit_test::test_total_tool_count`).
/// This threshold sits well below that to avoid flaking on legitimate additions while still
/// catching catastrophic drops (e.g. the 15-tool regression).
const MIN_AUTHENTICATED_TOOLS: usize = 60;

/// Floor for a non-admin tenant member on a freshly seeded tenant (empty tool catalog).
///
/// Non-admin members flow through `tenant_filtered_tools` which combines catalog-enabled
/// tools with feature-flag "uncatalogued" tools. An empty catalog must still yield a
/// healthy set via the uncatalogued merge. This threshold is the exact regression
/// guard: when the merge broke, this set collapsed to ~15 tools.
const MIN_MEMBER_TOOLS: usize = 40;

/// Add an existing user to a tenant as a Member in the `tenant_users` junction table.
///
/// We cannot just downgrade the tenant owner's role because `list_for_user` joins
/// against a row with `role='owner'` — removing the last owner makes the tenant
/// invisible. Instead we add a second user with role='member' to an existing
/// owner-backed tenant, so both the owner and member rows coexist.
async fn add_user_to_tenant_as_member(
    resources: &Arc<ServerContext>,
    tenant_id: &str,
    user_id: Uuid,
) -> Result<()> {
    const INSERT: &str = "INSERT INTO tenant_users \
                          (id, tenant_id, user_id, role, invited_at, joined_at) \
                          VALUES ($1, $2, $3, 'member', $4, $5)";
    let row_id = Uuid::new_v4();
    let now = Timestamp::now();
    match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(INSERT)
                .bind(row_id.to_string())
                .bind(tenant_id)
                .bind(user_id.to_string())
                .bind(now.to_rfc3339())
                .bind(now.to_rfc3339())
                .execute(db.pool())
                .await?;
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(INSERT)
                .bind(row_id)
                .bind(Uuid::parse_str(tenant_id)?)
                .bind(user_id)
                .bind(now)
                .bind(now)
                .execute(db.pool())
                .await?;
        }
    }
    Ok(())
}

/// POST a JSON-RPC `tools/list` request to the MCP HTTP endpoint.
async fn post_tools_list(
    client: &Client,
    base_url: &str,
    auth_header: Option<&str>,
) -> Result<Value> {
    let mut req = client
        .post(format!("{base_url}/mcp"))
        .header("Content-Type", "application/json")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        }));
    if let Some(header) = auth_header {
        req = req.header("authorization", header);
    }
    let response = req.send().await?;
    assert_eq!(
        response.status().as_u16(),
        200,
        "tools/list should return 200"
    );
    let body: Value = response.json().await?;
    Ok(body)
}

/// POST a JSON-RPC `tools/list` and return `(status, www-authenticate, body)` without
/// asserting the status — for tests that expect a 401 challenge.
async fn post_tools_list_raw(
    client: &Client,
    base_url: &str,
    auth_header: Option<&str>,
) -> Result<(u16, Option<String>, Value)> {
    let mut req = client
        .post(format!("{base_url}/mcp"))
        .header("Content-Type", "application/json")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        }));
    if let Some(header) = auth_header {
        req = req.header("authorization", header);
    }
    let response = req.send().await?;
    let status = response.status().as_u16();
    let www_authenticate = response
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let body: Value = response.json().await?;
    Ok((status, www_authenticate, body))
}

/// Extract the `result.tools` array as a set of tool names.
fn extract_tool_names(body: &Value) -> HashSet<String> {
    body["result"]["tools"]
        .as_array()
        .expect("tools/list response must contain result.tools array")
        .iter()
        .filter_map(|t| t["name"].as_str().map(ToOwned::to_owned))
        .collect()
}

/// Validate that every tool entry has a valid, non-empty schema shape.
fn assert_every_tool_has_valid_schema(body: &Value) {
    let tools = body["result"]["tools"]
        .as_array()
        .expect("result.tools must be an array");
    for tool in tools {
        let name = tool["name"].as_str().expect("tool must have a string name");
        assert!(!name.is_empty(), "tool name must not be empty");
        let desc = tool["description"]
            .as_str()
            .unwrap_or_else(|| panic!("tool {name} must have a string description"));
        assert!(
            desc.len() >= 10,
            "tool {name} description too short ({} chars): {desc}",
            desc.len()
        );
        let schema = tool
            .get("inputSchema")
            .unwrap_or_else(|| panic!("tool {name} must have an inputSchema"));
        assert!(
            schema.is_object(),
            "tool {name} inputSchema must be an object"
        );
        assert_eq!(
            schema["type"].as_str(),
            Some("object"),
            "tool {name} inputSchema.type must be 'object'"
        );
    }
}

/// Unauthenticated `tools/list` MUST be rejected with a 401 + WWW-Authenticate (RFC 9728).
///
/// A protected MCP resource server does not disclose any tools to anonymous callers;
/// it returns a challenge pointing at the protected resource metadata instead.
#[tokio::test]
async fn test_tools_list_unauthenticated_returns_401() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    let (status, www_authenticate, body) =
        post_tools_list_raw(&client, &server.base_url(), None).await?;

    assert_eq!(status, 401, "unauthenticated tools/list must be 401");
    let challenge = www_authenticate.expect("401 must carry a WWW-Authenticate header");
    assert!(
        challenge.contains("resource_metadata=") && challenge.contains("oauth-protected-resource"),
        "WWW-Authenticate must point at the protected resource metadata: {challenge}"
    );
    assert!(
        body["result"].get("tools").is_none(),
        "Unauthenticated tools/list must not disclose any tools"
    );

    println!("✓ Unauthenticated tools/list: 401 + WWW-Authenticate");
    Ok(())
}

/// A present-but-invalid bearer token MUST be rejected with a 401, not downgraded to
/// a public tool subset (MCP authorization spec / RFC 6750 `invalid_token`).
#[tokio::test]
async fn test_tools_list_invalid_token_returns_401() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    let (status, www_authenticate, body) =
        post_tools_list_raw(&client, &server.base_url(), Some("Bearer bogus_token_xyz")).await?;

    assert_eq!(status, 401, "invalid-token tools/list must be 401");
    let challenge = www_authenticate.expect("401 must carry a WWW-Authenticate header");
    assert!(
        challenge.contains("error=\"invalid_token\""),
        "Invalid-token challenge must carry error=invalid_token: {challenge}"
    );
    assert!(
        body["result"].get("tools").is_none(),
        "Invalid-token tools/list must not disclose any tools"
    );

    println!("✓ Invalid-token tools/list: 401 + WWW-Authenticate (invalid_token)");
    Ok(())
}

/// Authenticated tenant owner sees the full *non-admin* authenticated tool set.
///
/// A tenant owner is admin *of their tenant* but is NOT a global admin, so the wire gate
/// (global `User.role`) correctly withholds `admin_*` tools. The floor assertion still
/// covers the tool-loss regression path: when the `tenant_filtered` branch returned a
/// depleted set (e.g. 15 tools from an empty catalog), it fails.
#[tokio::test]
async fn test_tools_list_authenticated_owner_exceeds_floor() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    let (_user, token) =
        common::create_test_mcp_tenant(&resources, "owner-tools-list@example.com").await?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    let body = post_tools_list(
        &client,
        &server.base_url(),
        Some(&format!("Bearer {token}")),
    )
    .await?;
    let returned = extract_tool_names(&body);

    assert!(
        returned.len() >= MIN_AUTHENTICATED_TOOLS,
        "Authenticated tool count {} below regression floor {MIN_AUTHENTICATED_TOOLS}. \
         If this is intentional, update MIN_AUTHENTICATED_TOOLS. \
         Returned: {:?}",
        returned.len(),
        returned
    );

    // A tenant owner is NOT a global admin: the wire gate (global `User.role`) must
    // withhold `admin_*` tools. A tenant-role Owner must not escalate to system admin.
    let admin_tools: Vec<&String> = returned
        .iter()
        .filter(|n| n.starts_with("admin_"))
        .collect();
    assert!(
        admin_tools.is_empty(),
        "Tenant owner (not a global admin) must NOT see admin_* tools, leaked: {admin_tools:?}"
    );

    // Core read tools must be present for an authenticated user.
    for core in &["get_activities", "get_athlete", "get_stats"] {
        assert!(
            returned.contains(*core),
            "Authenticated owner missing core read tool '{core}'"
        );
    }

    // Sensitive non-public tools that must only appear once authenticated.
    for expected_auth_only in &[
        "connect_provider",
        "disconnect_provider",
        "set_goal",
        "save_recipe",
    ] {
        assert!(
            returned.contains(*expected_auth_only),
            "Authenticated owner is missing sensitive tool '{expected_auth_only}'"
        );
    }

    assert_every_tool_has_valid_schema(&body);

    println!(
        "✓ Authenticated owner tools/list: {} tools (0 admin_*, wire gate withholds them)",
        returned.len()
    );
    Ok(())
}

/// `GET /mcp/tools` must refuse an anonymous caller over real HTTP.
///
/// The endpoint used to answer 200 with `tool_registry.all_schemas()` — every admin
/// tool's name, description and input schema — to anyone who asked. It was reachable
/// only because `mcp` was missing from the deployed nginx alternation; once that
/// routing was fixed the dump became publicly reachable (registre#12). This asserts
/// the tier on the wire, where the deployment actually lives.
#[tokio::test]
async fn test_discovery_endpoint_unauthenticated_returns_401() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    for auth in [None, Some("Bearer bogus_token_xyz")] {
        let mut request = client.get(format!("{}/mcp/tools", server.base_url()));
        if let Some(header) = auth {
            request = request.header("authorization", header);
        }
        let response = request.send().await?;

        assert_eq!(
            response.status().as_u16(),
            401,
            "GET /mcp/tools with auth={auth:?} must be 401"
        );
        let challenge = response
            .headers()
            .get("www-authenticate")
            .expect("401 must carry a WWW-Authenticate header")
            .to_str()?
            .to_owned();
        assert!(
            challenge.contains("resource_metadata=")
                && challenge.contains("oauth-protected-resource"),
            "WWW-Authenticate must point at the protected resource metadata: {challenge}"
        );

        let body: Value = response.json().await?;
        assert!(
            body.get("tools").is_none(),
            "rejected discovery must not disclose any tools: {body}"
        );
    }

    println!("✓ GET /mcp/tools: 401 + WWW-Authenticate for missing and invalid bearers");
    Ok(())
}

/// HTTP parity: `POST /mcp` (admin) and `GET /mcp/tools` must expose the same tool set.
///
/// `GET /mcp/tools` is the REST-shaped twin of JSON-RPC `tools/list`: it runs the same
/// auth hook and tool dispatcher, so the same admin bearer must yield the same set from
/// both — otherwise a branch has diverged from the registry source of truth.
#[tokio::test]
async fn test_tools_list_admin_matches_registry_discovery_endpoint() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    let (user, _session) =
        common::create_test_tenant(&resources, "parity-admin@example.com").await?;
    // Both surfaces answer one profile for a genuine GLOBAL admin
    // (`User.role`) as for anyone; parity is asserted at that tier all the same.
    // The wire gate resolves the flag from the DB at request time, so flipping it here
    // makes the admin's API key an admin caller. An API key, because `admin` is never
    // delegated and `/mcp` refuses a first-party session token (carnet#768).
    let token =
        common::issue_test_api_key(&resources.agent.database, user.id, "parity admin").await?;
    resources
        .agent
        .database
        .repositories()
        .users
        .set_admin_status(user.id, true)
        .await
        .map_err(|e| anyhow::anyhow!("promote parity user to global admin failed: {e}"))?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    // Admin path via JSON-RPC.
    let rpc_body = post_tools_list(
        &client,
        &server.base_url(),
        Some(&format!("Bearer {token}")),
    )
    .await?;
    let rpc_tools = extract_tool_names(&rpc_body);

    // Discovery endpoint, same admin bearer.
    let discovery_resp = client
        .get(format!("{}/mcp/tools", server.base_url()))
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await?;
    assert_eq!(discovery_resp.status().as_u16(), 200);
    let discovery_body: Value = discovery_resp.json().await?;
    let discovery_tools: HashSet<String> = discovery_body["tools"]
        .as_array()
        .expect("GET /mcp/tools must return tools array")
        .iter()
        .filter_map(|t| t["name"].as_str().map(ToOwned::to_owned))
        .collect();

    let only_rpc: Vec<&String> = rpc_tools.difference(&discovery_tools).collect();
    let only_discovery: Vec<&String> = discovery_tools.difference(&rpc_tools).collect();

    assert!(
        only_rpc.is_empty() && only_discovery.is_empty(),
        "tools/list (admin) and GET /mcp/tools diverged.\n\
         Only in JSON-RPC response: {only_rpc:?}\n\
         Only in discovery endpoint: {only_discovery:?}"
    );

    println!(
        "✓ JSON-RPC admin tools/list == GET /mcp/tools ({} tools)",
        rpc_tools.len()
    );
    Ok(())
}

/// The on-the-wire HTTP response must match what an in-process `ToolRegistry` exposes.
///
/// This is the ultimate regression guard: if the HTTP server and a fresh registry
/// disagree, a transport layer is silently dropping tools.
#[tokio::test]
async fn test_tools_list_http_matches_in_process_registry() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    let (user, _session) =
        common::create_test_tenant(&resources, "wire-parity-admin@example.com").await?;
    // The wire response must match the in-process registry as the access predicate
    // narrows it for a global admin (`User.role`) on the top plan: every tool but the
    // app-only one, on an API key whose grant holds `admin` (carnet#1511).
    // Flipping the flag in the DB makes the admin's API key authenticate as an admin — an
    // API key, because `admin` is never delegated and `/mcp` refuses a session token
    // (carnet#768).
    let token =
        common::issue_test_api_key(&resources.agent.database, user.id, "wire parity admin").await?;
    resources
        .agent
        .database
        .repositories()
        .users
        .set_admin_status(user.id, true)
        .await
        .map_err(|e| anyhow::anyhow!("promote wire-parity user to global admin failed: {e}"))?;
    let repositories = resources.agent.database.repositories();
    let tenant = repositories
        .tenants
        .list_for_user(user.id)
        .await
        .map_err(|e| anyhow::anyhow!("tenant lookup failed: {e}"))?
        .remove(0);
    repositories
        .tenants
        .set_plan(tenant.id, "enterprise")
        .await
        .map_err(|e| anyhow::anyhow!("set plan failed: {e}"))?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    // Wire: admin JSON-RPC tools/list.
    let body = post_tools_list(
        &client,
        &server.base_url(),
        Some(&format!("Bearer {token}")),
    )
    .await?;
    let wire: HashSet<String> = extract_tool_names(&body);

    // In-process: rebuild a registry and compare.
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    // `/mcp` is an external transport; the admin's key holds every scope.
    let mut schemas = registry.all_schemas();
    let grant = OAuthScope::self_grant();
    let admin = Caller {
        role: CallerRole {
            admin: true,
            coach: false,
        },
        grant: &grant,
        transport: Some(Transport::McpHttp),
        support_session: false,
        ceiling: None,
        package: None,
    };
    tool_access::retain_offered(&registry, &mut schemas, &admin);
    assert!(
        !schemas.iter().any(|s| s.name == "publish_training_plan"),
        "an app-only tool is listed to no one externally"
    );
    let in_process: HashSet<String> = schemas.into_iter().map(|s| s.name).collect();

    let only_wire: Vec<&String> = wire.difference(&in_process).collect();
    let only_reg: Vec<&String> = in_process.difference(&wire).collect();

    assert!(
        only_wire.is_empty() && only_reg.is_empty(),
        "HTTP tools/list and in-process ToolRegistry diverged ({} wire vs {} registry).\n\
         Only on the wire: {only_wire:?}\n\
         Only in registry: {only_reg:?}",
        wire.len(),
        in_process.len()
    );

    println!(
        "✓ HTTP tools/list matches in-process registry exactly ({} tools)",
        wire.len()
    );
    Ok(())
}

/// Non-admin tenant member on an empty-catalog tenant — the actual regression path.
///
/// When the tenant's `tool_catalog` is empty/unseeded, `tenant_filtered_tools()` must
/// still return a meaningful set via the `uncatalogued_user_schemas()` merge (feature-flag
/// tools like agents, mobility, nutrition, etc.). The regression that shipped collapsed
/// this path to ~15 tools; this test pins a floor so that collapse fails CI.
///
/// The test deliberately:
/// - Runs `get_effective_tools` on an empty `tool_catalog` (no seeding).
/// - Routes through `is_admin()==false` by using a second user added as Member.
/// - Validates that `admin_*` tools are NOT exposed (leak guard).
/// - Validates that uncatalogued feature-flag tools are present (no collapse).
#[tokio::test]
async fn test_tools_list_tenant_member_non_admin_path_no_collapse() -> Result<()> {
    let resources = common::create_test_server_resources().await?;

    // Owner user O creates tenant T_owner. Member user M has their own (unused) tenant
    // but is added to T_owner as a 'member'. Using T_owner as active tenant makes
    // is_admin() == false in the request path.
    let (owner, _owner_token) =
        common::create_test_tenant(&resources, "member-path-owner@example.com").await?;
    let (member, _member_own_token) =
        common::create_test_tenant(&resources, "member-path-member@example.com").await?;

    // Fetch T_owner's id (O is owner here, so list_for_user returns it).
    let repos = resources.agent.database.repositories();
    let owner_tenants = repos
        .tenants
        .list_for_user(owner.id)
        .await
        .map_err(|e| anyhow::anyhow!("list_for_user(owner) failed: {e}"))?;
    let owner_tenant_id = owner_tenants
        .first()
        .expect("owner must have a tenant")
        .id
        .to_string();

    // Add M to T_owner with role='member'.
    add_user_to_tenant_as_member(&resources, &owner_tenant_id, member.id).await?;

    // Mint M's MCP grant with T_owner as active_tenant_id. The request's
    // TenantContext will resolve to TenantRole::Member → is_admin()==false.
    let token = common::delegated_test_token_for_tenant(
        &resources,
        member.id,
        Some(owner_tenant_id.clone()),
    );

    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();

    let body = post_tools_list(
        &client,
        &server.base_url(),
        Some(&format!("Bearer {token}")),
    )
    .await?;
    let returned = extract_tool_names(&body);

    // Floor: member path on an empty-catalog tenant must not collapse.
    assert!(
        returned.len() >= MIN_MEMBER_TOOLS,
        "Tenant member tool count {} below regression floor {MIN_MEMBER_TOOLS} \
         (empty-catalog uncatalogued-merge regression). Returned: {returned:?}",
        returned.len()
    );

    // Admin tools must NEVER leak to a non-admin member.
    let admin_leaks: Vec<&String> = returned
        .iter()
        .filter(|n| n.starts_with("admin_"))
        .collect();
    assert!(
        admin_leaks.is_empty(),
        "admin_* tools leaked to non-admin tenant member: {admin_leaks:?}"
    );

    // Uncatalogued-merge sanity check: specific feature-flag tool categories
    // must be present (these come from the uncatalogued branch).
    assert!(
        returned.contains("get_connection_status"),
        "Tenant member missing uncatalogued feature-flag tool 'get_connection_status'. \
         Returned: {returned:?}"
    );
    // The agent reads are kept to Dravr's own surfaces (carnet#1565).
    assert!(
        !returned.contains("list_agents"),
        "list_agents is offered over /mcp: {returned:?}"
    );

    assert_every_tool_has_valid_schema(&body);

    println!(
        "✓ Tenant member (non-admin) tools/list: {} tools, no admin leaks",
        returned.len()
    );
    Ok(())
}

/// The catalogued tools the plan-gate test raises to `min_plan` professional,
/// so a `starter` tenant's plan does not cover them.
const PLAN_GATED_TOOLS: [&str; 8] = [
    "analyze_goal_feasibility",
    "analyze_performance_trends",
    "analyze_training_load",
    "analyze_weather_impact",
    "detect_patterns",
    "generate_recommendations",
    "get_nutrient_timing",
    "predict_performance",
];

/// `tools/list` offers what `tools/call` runs: a tool the tenant's plan does not
/// cover is left out, by the same check that refuses it to a client naming it
/// anyway.
#[tokio::test]
async fn test_plan_gated_tools_are_not_listed_and_refused_at_call_time() -> Result<()> {
    let resources = common::create_test_server_resources().await?;
    // No seeded catalog row sits above `starter` (plans differ by usage limits,
    // not by tool, carnet#1587), so the test gates these in its own database,
    // before the first lookup caches the tenant's tools.
    let catalog = &resources.common.repos.tool_selection;
    for tool in PLAN_GATED_TOOLS {
        let mut entry = catalog
            .get_tool_catalog_entry(tool)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("'{tool}' has no tool_catalog row"));
        entry.min_plan = TenantPlan::Professional;
        catalog.upsert_tool_catalog_entry(&entry).await.unwrap();
    }
    let (_user, token) =
        common::create_test_mcp_tenant(&resources, "starter-plan-listing@example.com").await?;
    let server = common::spawn_http_mcp_server(&resources).await?;
    let client = Client::new();
    let bearer = format!("Bearer {token}");

    let listed =
        extract_tool_names(&post_tools_list(&client, &server.base_url(), Some(&bearer)).await?);
    for tool in PLAN_GATED_TOOLS {
        assert!(
            !listed.contains(tool),
            "'{tool}' is outside the starter plan: tools/list must not offer what tools/call refuses"
        );
    }

    let call: Value = client
        .post(format!("{}/mcp", server.base_url()))
        .header("Content-Type", "application/json")
        .header("authorization", &bearer)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "predict_performance", "arguments": {}}
        }))
        .send()
        .await?
        .json()
        .await?;
    let refusal = call["error"]["message"]
        .as_str()
        .or_else(|| call["result"]["content"][0]["text"].as_str())
        .unwrap_or_default();
    assert!(
        refusal.contains("not available for your tenant"),
        "a starter tenant calling predict_performance must be refused: {call}"
    );
    Ok(())
}
