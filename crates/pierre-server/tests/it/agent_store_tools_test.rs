// ABOUTME: The Agent Store is reachable from a chat turn — browse, search and install as MCP tools
// ABOUTME: Content-asserting: real published agents through the executor, then a real team membership

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#62: the agent store was invisible to every chat surface.
//!
//! `CHAT_CALLABLE_CATEGORIES` named no store category, so the LLM was never
//! shown a tool that could browse or install an agent — on web, on mobile, and
//! in messaging alike. An athlete asking "what nutrition coaches do you have?"
//! got a truthful refusal from a product whose whole marketplace sat one table
//! away.
//!
//! These assert the fix by value, not by the existence of a registration:
//! the three tools appear in the chat-callable schema set, browse returns the
//! published agent by title, search finds it by a word from that title, and
//! install puts the catalogue agent itself on the athlete's team — no copy.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use anyhow::Result;
use pierre_core::models::agents::Agent;
use pierre_core::models::TenantId;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::database::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
use pierre_mcp_server::tools::registry_builtin::register_builtin_tools;
use pierre_tool_runtime::context::TURN_DIRECT_MESSAGE;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::registry::ToolRegistry;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

use crate::common;
use crate::helpers;

async fn create_executor() -> Result<Arc<UniversalToolExecutor>> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    Ok(Arc::new(
        UniversalToolExecutor::new(resources)
            .with_scopes(OAuthScope::self_grant())
            // These tools run on Dravr's own surfaces only.
            .with_transport(Transport::WebApp),
    ))
}

async fn create_test_user(executor: &UniversalToolExecutor) -> Result<(Uuid, TenantId)> {
    let email = format!("store_tools_{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(executor.resources.database(), &email).await?;
    let tenants = executor.resources.repos().tenants.get_all().await?;
    let tenant = tenants
        .iter()
        .find(|t| t.owner_user_id == user_id)
        .expect("a fresh user owns a tenant");
    Ok((user_id, tenant.id))
}

/// Publish an agent into the Store, exactly as `store_routes_test` does, so the
/// tools read the same rows the REST surface does.
async fn publish_agent(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant_id: TenantId,
    title: &str,
    category: AgentCategory,
) -> Uuid {
    let repos = executor.resources.database().repositories();
    let agents = &repos.agents;
    let listings = &repos.store_listings;

    let agent = agents
        .create_system_agent(
            user_id,
            tenant_id,
            &CreateSystemAgentRequest {
                title: title.to_owned(),
                description: Some(format!("Description for {title}")),
                system_prompt: format!("You are a {title} coach."),
                category,
                tags: vec!["test".to_owned()],
                visibility: AgentVisibility::Tenant,
                sample_prompts: vec!["Sample prompt".to_owned()],
            },
        )
        .await
        .unwrap();

    listings
        .submit_for_review(&agent.id.to_string(), user_id, tenant_id)
        .await
        .unwrap();
    listings
        .approve_agent(&agent.id.to_string(), tenant_id, Some(user_id))
        .await
        .unwrap();
    agent.id
}

fn make_request(tool: &str, params: Value, user_id: Uuid, tenant_id: TenantId) -> UniversalRequest {
    UniversalRequest {
        tool_name: tool.to_owned(),
        parameters: params,
        user_id: user_id.to_string(),
        protocol: "test".to_owned(),
        tenant_id: Some(tenant_id.to_string()),
    }
}

async fn run(
    executor: &UniversalToolExecutor,
    tool: &str,
    params: Value,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Value {
    let response = executor
        .execute_tool(make_request(tool, params, user_id, tenant_id))
        .await
        .unwrap_or_else(|e| panic!("{tool} should have executed: {e}"));
    assert!(
        response.success,
        "{tool} should have succeeded: {:?}",
        response.error
    );
    response.result.expect("tool returns a payload")
}

/// The registration half: all three store tools are on the surface the LLM is
/// offered during a chat turn. This is the exact assertion that would have
/// failed before the `store` category joined `CHAT_CALLABLE_CATEGORIES`.
#[test]
fn store_tools_are_chat_callable() {
    let mut registry = ToolRegistry::new();
    register_builtin_tools(&mut registry);

    let chat_callable: Vec<String> = registry
        .chat_callable_schemas()
        .into_iter()
        .map(|s| s.name)
        .collect();

    for tool in [
        "browse_agent_store",
        "search_agent_store",
        "install_agent_from_store",
        // The install reply sends the model on to this one (carnet#2194).
        "activate_agent",
    ] {
        assert!(
            chat_callable.iter().any(|n| n == tool),
            "{tool} must be chat-callable; chat-callable set was {chat_callable:?}"
        );
    }

    // The store category carries exactly these three. Uninstall is deliberately
    // absent: removing an agent the athlete has history with is a UI gesture,
    // not an inference from a sentence.
    let mut in_category = registry.tools_in_category("store");
    in_category.sort_unstable();
    assert_eq!(
        in_category,
        vec![
            "browse_agent_store",
            "install_agent_from_store",
            "search_agent_store"
        ],
        "the store category must hold exactly the three browse/search/install tools"
    );
}

#[tokio::test]
async fn browse_agent_store_returns_published_agents() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    publish_agent(
        &executor,
        user_id,
        tenant_id,
        "Ultra Trail Fuelling",
        AgentCategory::Nutrition,
    )
    .await;

    let payload = run(
        &executor,
        "browse_agent_store",
        json!({}),
        user_id,
        tenant_id,
    )
    .await;

    assert_eq!(
        payload["count"], 1,
        "one published coach was created, so browse returns exactly one: {payload}"
    );
    assert_eq!(payload["agents"][0]["title"], "Ultra Trail Fuelling");
    assert_eq!(payload["agents"][0]["category"], "nutrition");
    assert_eq!(
        payload["has_more"], false,
        "a single-coach store has no further page"
    );
    Ok(())
}

#[tokio::test]
async fn search_agent_store_matches_published_titles() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    publish_agent(
        &executor,
        user_id,
        tenant_id,
        "Ultra Trail Fuelling",
        AgentCategory::Nutrition,
    )
    .await;
    publish_agent(
        &executor,
        user_id,
        tenant_id,
        "Track Speed Blocks",
        AgentCategory::Training,
    )
    .await;

    let hit = run(
        &executor,
        "search_agent_store",
        json!({ "query": "Fuelling" }),
        user_id,
        tenant_id,
    )
    .await;
    assert_eq!(
        hit["count"], 1,
        "only one of the two published coaches matches 'Fuelling': {hit}"
    );
    assert_eq!(hit["agents"][0]["title"], "Ultra Trail Fuelling");

    let miss = run(
        &executor,
        "search_agent_store",
        json!({ "query": "kayaking" }),
        user_id,
        tenant_id,
    )
    .await;
    assert_eq!(miss["count"], 0, "no published coach matches 'kayaking'");
    Ok(())
}

#[tokio::test]
async fn install_agent_from_store_puts_the_catalogue_agent_on_the_team() -> Result<()> {
    let executor = create_executor().await?;
    let (author_id, tenant_id) = create_test_user(&executor).await?;
    let published = publish_agent(
        &executor,
        author_id,
        tenant_id,
        "Ultra Trail Fuelling",
        AgentCategory::Nutrition,
    )
    .await;

    let installer_email = format!("store_installer_{}@example.com", Uuid::new_v4());
    let (installer_id, _user) =
        common::create_test_user_with_email(executor.resources.database(), &installer_email)
            .await?;
    let repos = executor.resources.database().repositories();
    let owned_before = repos.agents.count(installer_id, tenant_id).await?;

    let (events, _guard) = helpers::notify_capture::capture_notify();
    let payload = run(
        &executor,
        "install_agent_from_store",
        json!({ "agent_id": published.to_string() }),
        installer_id,
        tenant_id,
    )
    .await;

    assert_eq!(payload["installed"], true);
    assert_eq!(payload["agent"]["title"], "Ultra Trail Fuelling");
    assert_eq!(
        payload["message"], "'Ultra Trail Fuelling' is now on your team.",
        "the reply says the agent joined the team, never that a copy was made"
    );

    // `agent.installed` fires once, from the install service this tool
    // shares with the REST route and `/discover install`.
    let installed = helpers::notify_capture::only(&events, "agent.installed");
    assert_eq!(installed.field("agent_slug"), published.to_string());
    assert_eq!(installed.field("user_id"), installer_id.to_string());

    assert_eq!(
        payload["agent"]["id"],
        published.to_string(),
        "a catalogue agent joins the team as itself, never as a copy"
    );
    assert_eq!(
        repos.agents.count(installer_id, tenant_id).await?,
        owned_before,
        "installing a catalogue agent writes no agents row of the athlete's"
    );

    // And the catalogue agent is really on the installer's team.
    let installed = repos
        .store_listings
        .get_installed_agents(installer_id, tenant_id)
        .await?;
    assert_eq!(
        installed.len(),
        1,
        "exactly the one installed coach is on the team"
    );
    assert_eq!(installed[0].id, published);
    assert_eq!(installed[0].title, "Ultra Trail Fuelling");
    Ok(())
}

/// carnet#2194: "add Road Running" from an athlete who already has it used to
/// answer "already installed" as a failure, and the conversation stopped there.
#[tokio::test]
async fn installing_an_agent_already_on_the_team_succeeds_and_installs_nothing() -> Result<()> {
    let executor = create_executor().await?;
    let (author_id, tenant_id) = create_test_user(&executor).await?;
    let (athlete_id, athlete_tenant) = create_test_user(&executor).await?;
    let road = publish_agent(
        &executor,
        author_id,
        tenant_id,
        "Road Running",
        AgentCategory::Training,
    )
    .await;
    let args = json!({ "agent_id": road.to_string() });
    run(
        &executor,
        "install_agent_from_store",
        args.clone(),
        athlete_id,
        athlete_tenant,
    )
    .await;

    let (events, _guard) = helpers::notify_capture::capture_notify();
    let again = run(
        &executor,
        "install_agent_from_store",
        args,
        athlete_id,
        athlete_tenant,
    )
    .await;

    assert_eq!(again["installed"], true);
    assert_eq!(again["agent"]["id"], road.to_string());
    assert_eq!(again["message"], "'Road Running' is already on your team.");
    assert!(
        events.events().iter().all(|e| e.event != "agent.installed"),
        "bug: a repeated install was counted as a second one"
    );
    Ok(())
}

/// An agent the athlete made is on their team without being a Store install:
/// asking for it is still a success, never "already installed" (carnet#2194).
#[tokio::test]
async fn installing_their_own_agent_says_it_is_on_the_team() -> Result<()> {
    let executor = create_executor().await?;
    let (athlete_id, tenant_id) = create_test_user(&executor).await?;
    let created = run(
        &executor,
        "create_agent",
        json!({ "title": "My Hill Agent", "system_prompt": "You coach hills." }),
        athlete_id,
        tenant_id,
    )
    .await;
    let args = json!({ "agent_id": created["id"] });
    run(
        &executor,
        "activate_agent",
        args.clone(),
        athlete_id,
        tenant_id,
    )
    .await;

    let held = run(
        &executor,
        "install_agent_from_store",
        args,
        athlete_id,
        tenant_id,
    )
    .await;

    assert_eq!(held["agent"]["id"], created["id"]);
    assert_eq!(held["message"], "'My Hill Agent' is already on your team.");
    Ok(())
}

/// An athlete whose team holds an agent written for coaches is told nothing of
/// it: it reads as one the Store does not publish.
#[tokio::test]
async fn a_held_coach_tool_still_reads_as_unknown_to_an_athlete() -> Result<()> {
    let executor = create_executor().await?;
    let (author_id, author_tenant) = create_test_user(&executor).await?;
    let (athlete_id, tenant_id) = create_test_user(&executor).await?;
    let repos = executor.resources.database().repositories();
    let roster = helpers::agent_fixtures::publish_catalogue_agent_tagged(
        repos,
        author_id,
        author_tenant,
        "Roster Agent",
        "Test.",
        AgentCategory::Training,
        vec![Agent::COACH_TOOL_TAG.to_owned()],
    )
    .await
    .to_string();
    repos
        .agents
        .activate_agent(&roster, athlete_id, tenant_id)
        .await?
        .expect("fixture precondition: the athlete is a member");

    let answer = executor
        .execute_tool(make_request(
            "install_agent_from_store",
            json!({ "agent_id": roster }),
            athlete_id,
            tenant_id,
        ))
        .await;

    assert!(
        !matches!(&answer, Ok(response) if response.success),
        "bug: an athlete was handed a coach tool: {answer:?}"
    );
    Ok(())
}

/// The agent the conversation runs, and the one the athlete has selected.
async fn answering(
    executor: &UniversalToolExecutor,
    conversation_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> (Option<String>, Option<String>) {
    let repos = executor.resources.repos();
    let conversation = repos
        .chat
        .get_conversation(conversation_id, &user_id.to_string(), tenant_id)
        .await
        .unwrap()
        .expect("the athlete's conversation");
    let selected = repos
        .agents
        .get_active_agent(user_id, tenant_id)
        .await
        .unwrap()
        .map(|agent| agent.id.to_string());
    (conversation.agent_id, selected)
}

/// "Let me talk to the running agent": in a private conversation the open
/// thread changes hands; in a shared one, or composed apart from a coach's
/// thread about an athlete, nothing moves (carnet#2194).
#[tokio::test]
async fn activating_an_agent_from_chat_hands_it_the_private_conversation_only() -> Result<()> {
    let executor = create_executor().await?;
    let (author_id, author_tenant) = create_test_user(&executor).await?;
    let (athlete_id, tenant_id) = create_test_user(&executor).await?;
    let road = publish_agent(
        &executor,
        author_id,
        author_tenant,
        "Road Running",
        AgentCategory::Training,
    )
    .await
    .to_string();
    let conversation = executor
        .resources
        .repos()
        .chat
        .create_conversation(
            &athlete_id.to_string(),
            tenant_id,
            "Home",
            "test",
            None,
            None,
        )
        .await?
        .id;
    // The executor reads whether the turn is a direct message as it is built.
    let activate = |direct: bool| {
        TURN_DIRECT_MESSAGE.scope(Some(direct), async {
            UniversalToolExecutor::new(executor.resources.clone())
                .with_scopes(OAuthScope::self_grant())
                .with_transport(Transport::WebApp)
                .with_conversation_id(conversation.clone())
                .with_conversation_tenant(tenant_id.as_uuid())
                .execute_tool(make_request(
                    "activate_agent",
                    json!({ "agent_id": road }),
                    athlete_id,
                    tenant_id,
                ))
                .await
        })
    };

    let shared = activate(false).await?;
    assert!(
        !shared.success,
        "a room's agent is not one member's to move"
    );
    assert_eq!(
        answering(&executor, &conversation, athlete_id, tenant_id).await,
        (None, None),
        "bug: a refused switch still moved an agent"
    );

    // A write composed apart from a coach's thread runs on a chat turn with no
    // conversation bound: there is no thread to hand over.
    let apart = TURN_DIRECT_MESSAGE
        .scope(Some(true), async {
            UniversalToolExecutor::new(executor.resources.clone())
                .with_scopes(OAuthScope::self_grant())
                .with_transport(Transport::WebApp)
                .execute_tool(make_request(
                    "activate_agent",
                    json!({ "agent_id": road }),
                    athlete_id,
                    tenant_id,
                ))
                .await
        })
        .await?;
    assert!(!apart.success, "no conversation is there to change hands");
    assert_eq!(
        answering(&executor, &conversation, athlete_id, tenant_id).await,
        (None, None),
        "bug: a switch with no thread to hand over still moved the selection"
    );

    let private = activate(true).await?;
    assert!(private.success, "the switch failed: {:?}", private.error);
    let payload = private.result.expect("a payload");
    assert_eq!(payload["title"], "Road Running");
    assert!(
        payload.get("system_prompt").is_none(),
        "bug: the agent's instructions reached a chat turn: {payload}"
    );
    assert_eq!(
        answering(&executor, &conversation, athlete_id, tenant_id).await,
        (Some(road.clone()), Some(road.clone())),
        "the open conversation and the selection both follow the switch"
    );
    Ok(())
}
