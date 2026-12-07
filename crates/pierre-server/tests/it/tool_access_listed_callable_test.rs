// ABOUTME: For every registered tool and every role, what /mcp lists is exactly what the dispatcher lets through
// ABOUTME: Athlete, coach, and admin with and without Admin access: listed means not refused on access, unlisted means refused
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Listed equals callable (carnet#1511)
//!
//! The `/mcp` listing and the dispatch chokepoint both read the one access
//! predicate (`tool_access::withheld`), each building its own caller: the
//! listing from the request's context, the executor from the request it
//! dispatches. This suite holds the two paths to one answer for every
//! registered tool, without calling the predicate itself on either side.
//!
//! "Listed" is the real `tools/list` answer. "Callable" is the executor
//! built as `/mcp` builds it (the grant, `McpHttp`, the caller writing its
//! own reply). Every tool is switched off for the caller's tenant after the
//! listing, so a call that passes the access check stops at the tenant gate,
//! which sits right after it, and no tool body runs: that answer means
//! "not refused on access grounds".

use crate::common;
use crate::helpers::coach_roster_fixtures::{coach, coached_group, group_agent, person, Person};

use std::collections::BTreeSet;
use std::sync::Arc;

use dravr_tronc::mcp::protocol::JsonRpcRequest;
use dravr_tronc::mcp::server::McpServer;
use dravr_tronc::mcp::tool::ToolContext;
use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_mcp_server::mcp::host_seams::build_mcp_server;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_tool_runtime::first_party_tools::FIRST_PARTY_SURFACE_ERROR_CODE;
use pierre_tool_runtime::guardian::TENANT_DISABLED_ERROR_CODE;
use pierre_tool_runtime::protocol::executor::agent_write::AGENT_WRITE_PACKAGE_REQUIRED;
use pierre_tool_runtime::protocols::{ProtocolError, UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::support_session::CALLER_CREDENTIAL;
use pierre_tool_runtime::tool_access::{COACH_ROLE_REQUIRED, SENSITIVE_TIER_WITHHELD};
use serde_json::{json, Value};

/// How the dispatcher answered a call.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// Past the access check: stopped at the tenant gate.
    PassedAccess,
    /// Refused on access grounds: scope, transport, role or support session.
    RefusedAccess(String),
    /// Anything else, which this suite does not expect.
    Other(String),
}

/// One caller this suite decides for.
struct Seat {
    label: &'static str,
    person: Person,
    grant: Vec<OAuthScope>,
}

async fn on_top_plan(res: &Arc<ServerContext>, who: &Person) {
    res.agent
        .database
        .repositories()
        .tenants
        .set_plan(who.tenant, "enterprise")
        .await
        .unwrap();
}

async fn seats(res: &Arc<ServerContext>) -> Vec<Seat> {
    let athlete = person(res, "athlete@listed-callable.test", "Ana Athlete").await;
    let coaching = coach(res, "coach@listed-callable.test", "Cole Coach").await;
    let agent = group_agent(res, &coaching).await;
    coached_group(res, coaching.tenant, coaching.id, &agent, "Listed squad").await;
    let admin = person(res, "admin@listed-callable.test", "Ada Admin").await;
    let narrow_admin = person(res, "admin2@listed-callable.test", "Abe Admin").await;
    for who in [&admin, &narrow_admin] {
        res.common
            .repos
            .users
            .set_admin_status(who.id, true)
            .await
            .unwrap();
    }
    for who in [&athlete, &coaching, &admin, &narrow_admin] {
        on_top_plan(res, who).await;
    }
    vec![
        Seat {
            label: "athlete",
            person: athlete,
            grant: OAuthScope::self_grant(),
        },
        Seat {
            label: "coach",
            person: coaching,
            grant: OAuthScope::self_grant(),
        },
        Seat {
            label: "admin with Admin access",
            person: admin,
            grant: OAuthScope::self_grant(),
        },
        Seat {
            label: "admin without Admin access",
            person: narrow_admin,
            grant: OAuthScope::delegable_grant(),
        },
    ]
}

async fn listed(server: &McpServer<dyn ToolRuntime>, seat: &Seat) -> BTreeSet<String> {
    let mut ctx = ToolContext::new()
        .with_user(seat.person.id.to_string())
        .with_tenant(seat.person.tenant.to_string());
    ctx.scopes = seat
        .grant
        .iter()
        .map(|scope| scope.as_str().to_owned())
        .collect();
    let request: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}
    }))
    .unwrap();
    let response = server
        .handle_request_with_context(request, &ctx)
        .await
        .expect("an answer");
    let response = serde_json::to_value(response).unwrap();
    response["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("a list: {response}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

/// Switch every catalogued tool off for `seat`'s tenant.
async fn switch_off_every_tool(res: &Arc<ServerContext>, seat: &Seat, tools: &[String]) {
    for tool in tools {
        res.mcp
            .tool_selection
            .set_tool_override(seat.person.tenant, tool, false, seat.person.id, None)
            .await
            .unwrap_or_else(|e| panic!("{tool} is catalogued, so it can be switched off: {e}"));
    }
}

fn error_code(result: Option<&Value>) -> Option<&str> {
    result.and_then(|result| result["error_code"].as_str())
}

async fn answer(res: &Arc<ServerContext>, seat: &Seat, tool: &str) -> Answer {
    let executor = UniversalToolExecutor::new(res.clone())
        .with_scopes(seat.grant.clone())
        .with_transport(Transport::McpHttp)
        .with_caller_writing_reply();
    let called = executor
        .execute_tool(UniversalRequest {
            tool_name: tool.to_owned(),
            parameters: json!({}),
            user_id: seat.person.id.to_string(),
            protocol: "mcp".to_owned(),
            tenant_id: Some(seat.person.tenant.to_string()),
        })
        .await;
    match called {
        Ok(response) => match error_code(response.result.as_ref()) {
            Some(TENANT_DISABLED_ERROR_CODE) => Answer::PassedAccess,
            Some(
                code @ (FIRST_PARTY_SURFACE_ERROR_CODE
                | COACH_ROLE_REQUIRED
                | SENSITIVE_TIER_WITHHELD
                | AGENT_WRITE_PACKAGE_REQUIRED),
            ) => Answer::RefusedAccess(code.to_owned()),
            _ => Answer::Other(format!("{response:?}")),
        },
        Err(ProtocolError::PermissionDenied { reason, .. }) => Answer::RefusedAccess(reason),
        Err(other) => Answer::Other(other.to_string()),
    }
}

#[tokio::test]
async fn every_tool_is_listed_exactly_when_the_dispatcher_lets_it_through() {
    common::init_server_config();
    let res = common::create_test_server_resources().await.unwrap();
    let server: Arc<McpServer<dyn ToolRuntime>> = build_mcp_server(res.clone());
    let registered: Vec<String> = res
        .mcp
        .tool_registry
        .tool_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(registered.len() > 100, "the whole registry: {registered:?}");

    let mut mismatches = Vec::new();
    let mut counts = Vec::new();
    for seat in seats(&res).await {
        let offered = listed(&server, &seat).await;
        switch_off_every_tool(&res, &seat, &registered).await;
        let mut passed = 0_usize;
        for tool in &registered {
            let answer = answer(&res, &seat, tool).await;
            match (offered.contains(tool), &answer) {
                (true, Answer::PassedAccess) => passed += 1,
                (false, Answer::RefusedAccess(_)) => {}
                (is_listed, _) => mismatches.push(format!(
                    "{}: {tool} listed={is_listed} answered {answer:?}",
                    seat.label
                )),
            }
        }
        counts.push((seat.label, offered.len(), passed));
    }
    assert!(
        mismatches.is_empty(),
        "bug: list and call disagree:\n{}",
        mismatches.join("\n")
    );

    // The roles' lists nest as JF set them: athlete < coach, and an admin
    // with Admin access is offered more than one without it.
    let listed_of = |label: &str| {
        counts
            .iter()
            .find(|(seat, ..)| *seat == label)
            .map(|(_, listed, _)| *listed)
            .unwrap()
    };
    assert!(listed_of("athlete") < listed_of("coach"), "{counts:?}");
    assert!(
        listed_of("admin without Admin access") < listed_of("admin with Admin access"),
        "{counts:?}"
    );
}

// ============================================================================
// Under a preset grant (owl phase 5, slice 3): list = card = dispatch
// ============================================================================

/// What `/mcp` lists, A2A's extended card offers and the dispatcher lets
/// through under a preset grant's token, for every registered tool: one
/// predicate read three ways, the ceiling from the token's own grant.
#[tokio::test]
async fn under_a_preset_grant_list_card_and_dispatch_agree() {
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::oauth2_grant_details_test::{
        approve_with, code_of, exchange, register, tokens, world,
    };
    use pierre_auth::oauth2_server::authorization_details::athlete_zone;
    use pierre_auth::oauth2_server::grant_ceiling::GrantCeiling;
    use pierre_core::models::TenantId;
    use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;

    let world = world().await;
    let res = world.resources.clone();
    let tenant = TenantId::from_uuid(world.tenant_id.parse().unwrap());
    res.agent
        .database
        .repositories()
        .tenants
        .set_plan(tenant, "enterprise")
        .await
        .unwrap();
    let registered: Vec<String> = res
        .mcp
        .tool_registry
        .tool_names()
        .into_iter()
        .map(str::to_owned)
        .collect();

    let mut mismatches = Vec::new();
    for preset in ["training_coach", "sleep_coach"] {
        let client = register(&world).await;
        let approved = approve_with(
            &world,
            &client,
            &[(
                "scope",
                "fitness:read fitness:write profile:read profile:write",
            )],
            Some(preset),
        )
        .await;
        let (token, _) = tokens(&exchange(&world, &client, &code_of(&approved)).await);
        let grant = res
            .common
            .repos
            .oauth2_server
            .list_client_grants(&world.user.id.to_string(), &world.tenant_id)
            .await
            .unwrap()
            .into_iter()
            .find(|grant| grant.client_id == client.id)
            .unwrap();
        let ceiling = GrantCeiling::from_document(
            &grant.tenant_id,
            &grant.id,
            grant.authorization_details.as_deref().unwrap(),
            &athlete_zone(None),
        )
        .unwrap();

        let listing: Value = AxumTestRequest::post("/mcp")
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
            .send(ProviderToolRouter::build_http_app(&res))
            .await
            .json();
        let offered: BTreeSet<String> = listing["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{listing}"))
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect();
        let card: Value = AxumTestRequest::post("/a2a/jsonrpc")
            .header("A2A-Version", "1.0")
            .header("authorization", &format!("Bearer {token}"))
            .json(&json!({"jsonrpc": "2.0", "method": "GetExtendedAgentCard", "id": 1}))
            .send(ProviderToolRouter::build_http_app(&res))
            .await
            .json();
        let carded: BTreeSet<String> = card["result"]["skills"]
            .as_array()
            .unwrap_or_else(|| panic!("{card}"))
            .iter()
            .map(|skill| skill["id"].as_str().unwrap().to_owned())
            .filter(|id| registered.contains(id))
            .collect();
        assert_eq!(offered, carded, "{preset}: the listing and the A2A card");
        assert!(!offered.is_empty(), "{preset} offers its tools");
        // What the server's instructions say to call first reads connection
        // metadata, no stream: every preset is offered it, and the dispatch
        // loop below proves it is callable too.
        for connections in [
            "get_connection_status",
            "list_data_sources",
            "get_data_freshness",
        ] {
            assert!(
                offered.contains(connections),
                "bug: {preset} withheld {connections}: {offered:?}"
            );
        }

        let scopes = OAuthScope::parse_granted(&grant.scope);
        for tool in &registered {
            res.mcp
                .tool_selection
                .set_tool_override(tenant, tool, false, world.user.id, None)
                .await
                .ok();
        }
        // The credential the token is, its package named, as `/mcp` scopes it.
        let credential = CallerCredential {
            kind: CredentialKind::OAuthGrant,
            client_id: Some(grant.client_id.clone()),
            binding: None,
            package_grant_id: Some(grant.id.clone()),
        };
        for tool in &registered {
            let called = CALLER_CREDENTIAL
                .scope(Some(credential.clone()), async {
                    UniversalToolExecutor::new(res.clone())
                        .with_scopes(scopes.clone())
                        .with_ceiling(Some(ceiling.clone()))
                        .with_transport(Transport::McpHttp)
                        .with_caller_writing_reply()
                        .execute_tool(UniversalRequest {
                            tool_name: tool.clone(),
                            parameters: json!({}),
                            user_id: world.user.id.to_string(),
                            protocol: "mcp".to_owned(),
                            tenant_id: Some(world.tenant_id.clone()),
                        })
                        .await
                })
                .await;
            let passed = matches!(
                &called,
                Ok(response) if error_code(response.result.as_ref()) == Some(TENANT_DISABLED_ERROR_CODE)
            );
            if passed != offered.contains(tool) {
                mismatches.push(format!(
                    "{preset}: {tool} listed={} answered {called:?}",
                    offered.contains(tool)
                ));
            }
        }
        for tool in &registered {
            res.mcp
                .tool_selection
                .set_tool_override(tenant, tool, true, world.user.id, None)
                .await
                .ok();
        }
    }
    assert!(
        mismatches.is_empty(),
        "bug: list and call disagree under a preset:\n{}",
        mismatches.join("\n")
    );
}

/// A tool every call of which reads T3 (the agent's memory and playbooks,
/// the dossier that carries the durable facts) is not offered over `/mcp`,
/// the A2A card or an API key, where the tier gate would refuse each call,
/// and stays offered on Dravr's own surfaces. A tool one of whose calls
/// stays below T3 (`get_health_records`' `labs`) is still offered outside.
#[test]
fn a_tool_every_call_of_which_reads_t3_is_offered_only_on_dravrs_own_surfaces() {
    use pierre_mcp_server::tools::registry_builtin::register_builtin_tools;
    use pierre_tool_runtime::registry::ToolRegistry;
    use pierre_tool_runtime::tool_access::{retain_offered, Caller, CallerRole};

    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);
    let grant = OAuthScope::self_grant();
    let offered = |transport: Transport| {
        let mut schemas = registry.all_schemas();
        let caller = Caller {
            role: CallerRole {
                admin: true,
                coach: false,
            },
            grant: &grant,
            transport: Some(transport),
            support_session: false,
            ceiling: None,
            package: None,
        };
        retain_offered(&registry, &mut schemas, &caller);
        schemas
            .into_iter()
            .map(|schema| schema.name)
            .collect::<BTreeSet<_>>()
    };
    let in_app = offered(Transport::WebApp);
    for transport in [Transport::McpHttp, Transport::A2a, Transport::ApiKey] {
        let outside = offered(transport);
        let hidden: BTreeSet<&String> = in_app.difference(&outside).collect();
        for t3_only in ["recall_user_memory", "remember_fact", "export_dossier"] {
            assert!(
                in_app.contains(t3_only),
                "premise: Dravr's own surfaces offer {t3_only}"
            );
            assert!(
                hidden.contains(&t3_only.to_owned()),
                "bug: {t3_only} is offered over {transport:?}, where every call is refused"
            );
        }
        assert!(
            outside.contains("get_health_records"),
            "bug: get_health_records, whose labs read a step-up opens, is hidden over {transport:?}"
        );
    }
}
