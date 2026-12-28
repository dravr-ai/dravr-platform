// ABOUTME: Integration tests for GET /api/agents?personalize=true end-to-end
// ABOUTME: Verifies match_score/recommended wiring, cold start, the rule-picked team, and its catalogue handles
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use crate::llm_usage_ledger_test::charges_of;
use crate::tier_consent_test::allow_memory_to_ai;

use common::{
    create_test_server_resources, create_test_server_resources_with_llm, create_test_user,
    generate_test_token,
};
use helpers::agent_fixtures::{publish_catalogue_agent, publish_catalogue_agent_tagged};
use helpers::axum_test::AxumTestRequest;
use helpers::contremaitre_checkout::contremaitre_tree;
use helpers::recording_llm::RecordingProvider;
use pierre_agent_parser::{parse_frontmatter, AgentFrontmatter};
use pierre_cache::{CacheKey, CacheResource};
use pierre_core::models::agents::{Agent, AgentCategory, CreateAgentRequest};
use pierre_core::models::{SportProfile, TenantId, UserOAuthToken};
use pierre_database::seed_models::SeedAgent;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_routes_agents::agents::{AgentProposalResponse, ListAgentsResponse};
use pierre_routes_agents::build_agents_router;
use pierre_services::about_you::{persist_about_you, AboutYouAnswers};
use pierre_services::default_agent::{
    FUELLING_AGENT_HANDLE, MOBILITY_AGENT_HANDLE, RECOVERY_AGENT_HANDLE,
};
use pierre_services::team_rules::{
    rule_context, TeamRule, COLD_START_LEAD_ORDER, RED_S_AGENT_HANDLE,
};

use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Build the agents router for a fresh user with no connected provider
/// (the cold-start case for personalization), and store one agent for it.
async fn setup_with_agent(title: &str) -> (axum::Router, String) {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, user) = create_test_user(&resources.agent.database).await.unwrap();
    let token = generate_test_token(&resources, &user).await;
    seed_agent(
        &resources,
        user_id,
        json!({ "title": title, "system_prompt": "You are a fitness coach." }),
    )
    .await;
    let router = build_agents_router::<ServerContext>().with_state(resources);
    (router, format!("Bearer {token}"))
}

/// Store an agent for `user_id` in their tenant, through the repository every
/// creation surface writes with.
async fn seed_agent(resources: &Arc<ServerContext>, user_id: Uuid, body: serde_json::Value) {
    let repos = resources.agent.database.repositories();
    let tenant_id = repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()
        .first()
        .map(|t| t.id)
        .expect("test user owns a tenant");
    let request: CreateAgentRequest = serde_json::from_value(body).unwrap();
    repos
        .agents
        .create(user_id, tenant_id, &request)
        .await
        .unwrap();
}

/// With `personalize=true`, every agent is tagged with `match_score` and
/// `recommended`. For a fresh user (no provider, no activities) an
/// empty-prerequisite agent is a provider-free starter, so it is recommended
/// at the sport-agnostic base score.
#[tokio::test]
async fn personalize_true_tags_agents_with_score_and_recommended() {
    let (router, auth) = setup_with_agent("Personalize Coach").await;

    let response = AxumTestRequest::get("/api/agents?personalize=true")
        .header("authorization", &auth)
        .send(router)
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);

    let list: ListAgentsResponse = response.json();
    let agent = list
        .agents
        .iter()
        .find(|c| c.title == "Personalize Coach")
        .expect("created coach should be listed");

    assert_eq!(
        agent.recommended,
        Some(true),
        "empty-prereq coach is a cold-start starter"
    );
    let score = agent.match_score.expect("personalize sets match_score");
    // Sport-agnostic base score (COACH_REC_SPORT_AGNOSTIC_BASE_SCORE default).
    assert!(
        (score - 0.5).abs() < f32::EPSILON,
        "expected starter base score 0.5, got {score}"
    );
}

/// Without `personalize`, the recommendation fields are omitted entirely
/// (serde skips `None`), so the default agent list is unchanged.
#[tokio::test]
async fn personalize_absent_omits_recommendation_fields() {
    let (router, auth) = setup_with_agent("Plain Coach").await;

    let response = AxumTestRequest::get("/api/agents")
        .header("authorization", &auth)
        .send(router)
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);

    let list: ListAgentsResponse = response.json();
    let agent = list
        .agents
        .iter()
        .find(|c| c.title == "Plain Coach")
        .expect("created coach should be listed");

    assert!(agent.match_score.is_none(), "no score without personalize");
    assert!(agent.recommended.is_none(), "no flag without personalize");
}

/// An agent carrying the `coach-tool` tag is a coach-facing builder: it stays
/// hidden from a default (athlete) user's library and only appears once the
/// user switches to the Coach persona. Gates the library list for both the
/// `/api/agents` and `/api/agents/proposal` paths, which share the same
/// `user_sees_coach_tools` filter.
#[tokio::test]
async fn coach_tool_tagged_coach_hidden_from_athletes_shown_to_coaches() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, user) = create_test_user(&resources.agent.database).await.unwrap();
    let token = generate_test_token(&resources, &user).await;
    let auth = format!("Bearer {token}");
    let db = resources.agent.database.clone();

    // A coach-facing builder (carries the coach-tool tag).
    seed_agent(
        &resources,
        user_id,
        json!({
            "title": "Taper Builder",
            "system_prompt": "You are a taper builder.",
            "tags": ["coach-tool", "taper"],
        }),
    )
    .await;
    let router = build_agents_router::<ServerContext>().with_state(resources);

    // Athlete (default Casual persona) must not see the agent-facing builder.
    let list: ListAgentsResponse = AxumTestRequest::get("/api/agents")
        .header("authorization", &auth)
        .send(router.clone())
        .await
        .json();
    assert!(
        !list.agents.iter().any(|c| c.title == "Taper Builder"),
        "athlete must not see a coach-facing builder"
    );

    // Recording the coach role surfaces the builder.
    db.repositories()
        .users
        .set_coaches_others(user_id, true)
        .await
        .unwrap();
    let list: ListAgentsResponse = AxumTestRequest::get("/api/agents")
        .header("authorization", &auth)
        .send(router)
        .await
        .json();
    assert!(
        list.agents.iter().any(|c| c.title == "Taper Builder"),
        "a user who coaches others should see the coach-facing builder"
    );
}

// ============================================================================
// The proposal's team (carnet#1097)
// ============================================================================

/// A fresh athlete with no provider, and their tenant.
async fn athlete(resources: &Arc<ServerContext>) -> (Uuid, TenantId, String) {
    let (user_id, user) = create_test_user(&resources.agent.database).await.unwrap();
    let token = generate_test_token(resources, &user).await;
    let tenant = resources
        .agent
        .database
        .repositories()
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id;
    (user_id, tenant, format!("Bearer {token}"))
}

/// Publish a catalogue agent and check it took `handle`, which the team rules
/// key on.
async fn catalogue_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    title: &str,
    handle: &str,
) -> String {
    let repos = resources.agent.database.repositories();
    let id = publish_catalogue_agent(repos, user_id, tenant, title, "Test.").await;
    let published = repos
        .store_listings
        .get_published_agent(&id.to_string())
        .await
        .unwrap()
        .expect("published");
    assert_eq!(
        published.agent.handle.as_deref(),
        Some(handle),
        "fixture precondition"
    );
    id.to_string()
}

/// The three rule-table agents, published in reverse of the cold-start order
/// so the lead cannot be an accident of creation order.
async fn rule_agents(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
) -> (String, String, String) {
    let mobility = catalogue_agent(
        resources,
        user_id,
        tenant,
        "Mobility Agent",
        MOBILITY_AGENT_HANDLE,
    )
    .await;
    let recovery = catalogue_agent(
        resources,
        user_id,
        tenant,
        "Recovery Agent",
        RECOVERY_AGENT_HANDLE,
    )
    .await;
    let fuelling = catalogue_agent(
        resources,
        user_id,
        tenant,
        "Fuelling Agent",
        FUELLING_AGENT_HANDLE,
    )
    .await;
    (fuelling, recovery, mobility)
}

async fn set_goal(resources: &Arc<ServerContext>, user_id: Uuid, tenant: TenantId, goal: &str) {
    let written = persist_about_you(
        resources.agent.database.repositories().memory.as_ref(),
        tenant,
        &user_id.to_string(),
        &AboutYouAnswers {
            goal: Some(goal.to_owned()),
            ..AboutYouAnswers::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(written, 1);
}

async fn proposal(resources: &Arc<ServerContext>, auth: &str) -> AgentProposalResponse {
    let router = build_agents_router::<ServerContext>().with_state(Arc::clone(resources));
    let response = AxumTestRequest::get("/api/agents/proposal")
        .header("authorization", auth)
        .send(router)
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);
    response.json()
}

/// An athlete the proposal knows nothing about is led by Fuelling — not by
/// whichever starter has the smallest id. With no signal — and no provider,
/// so no sleep source — nobody joins beside the lead.
#[tokio::test]
async fn a_cold_start_is_led_by_fuelling_and_earns_no_member() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, _, _) = rule_agents(&resources, user_id, tenant).await;

    let body = proposal(&resources, &auth).await;
    let team = body.team.expect("a team is proposed");
    assert_eq!(
        team.lead.agent.id, fuelling,
        "a cold start leads with Fuelling"
    );
    assert_eq!(body.agents[0].agent.id, fuelling, "the lead is agents[0]");
    assert!(
        team.members.is_empty(),
        "no signal earns a member, and without a provider there is no sleep source"
    );
    assert!(body.goal.is_none());
}

/// A goal puts Fuelling on the team, ticked, with its rule's reason; the lead
/// is then the next in the cold-start order, and never repeated as a member.
/// No provider means no Recovery member.
#[tokio::test]
async fn a_goal_puts_fuelling_on_the_team_beside_the_lead() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, recovery, _) = rule_agents(&resources, user_id, tenant).await;
    set_goal(&resources, user_id, tenant, "A gran fondo in June").await;

    let body = proposal(&resources, &auth).await;
    let team = body.team.expect("a team is proposed");
    assert_eq!(team.lead.agent.id, recovery);
    assert_eq!(team.members.len(), 1, "{:?}", team.members);
    let member = &team.members[0];
    assert_eq!(member.agent.id, fuelling);
    assert_eq!(member.rule, TeamRule::Goal);
    assert!(member.preselected);
    assert!(member.source.is_none());
    assert!(
        !member.reason.trim().is_empty(),
        "the rule's own reason is rendered"
    );
    assert!(
        team.members
            .iter()
            .all(|m| m.agent.id != team.lead.agent.id),
        "the lead is never a member"
    );
    assert_eq!(body.goal.as_deref(), Some("A gran fondo in June"));
}

/// The re-rank call writes the members' reasons and never makes a member the
/// lead, even when it lists the member first.
#[tokio::test]
async fn the_llm_writes_member_reasons_and_never_leads_with_a_member() {
    let llm = Arc::new(RecordingProvider::answering("[]"));
    let resources = create_test_server_resources_with_llm(llm.clone())
        .await
        .unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, recovery, _) = rule_agents(&resources, user_id, tenant).await;
    set_goal(&resources, user_id, tenant, "A gran fondo in June").await;
    // The goal's pillar is what makes the re-rank run, and it reaches the
    // model only under the athlete's sensitive_t3 (carnet#1544).
    allow_memory_to_ai(&resources.common.repos, tenant.as_uuid(), user_id).await;
    llm.answer_with(
        &json!([
            { "id": fuelling, "reason": "Plans what you eat on long days." },
            { "id": recovery, "reason": "Reads how you recover." },
        ])
        .to_string(),
    );

    let body = proposal(&resources, &auth).await;
    let team = body.team.expect("a team is proposed");
    assert_eq!(team.lead.agent.id, recovery);
    assert_eq!(team.lead.reason, "Reads how you recover.");
    assert_eq!(team.members.len(), 1);
    assert_eq!(team.members[0].agent.id, fuelling);
    assert_eq!(team.members[0].reason, "Plans what you eat on long days.");
    let asked = llm.requests_since(0);
    assert!(
        asked
            .iter()
            .any(|request| request.conversation.contains("Team members already chosen")),
        "one re-rank call lists the members"
    );
}

/// A coach-facing agent is never put on an athlete's team, whatever rule
/// would pick it.
#[tokio::test]
async fn a_coach_facing_agent_is_never_a_team_member() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let repos = resources.agent.database.repositories();
    let coach_tool = publish_catalogue_agent_tagged(
        repos,
        user_id,
        tenant,
        "Fuelling Agent",
        "Test.",
        AgentCategory::Nutrition,
        vec![Agent::COACH_TOOL_TAG.to_owned()],
    )
    .await
    .to_string();
    catalogue_agent(
        &resources,
        user_id,
        tenant,
        "Recovery Agent",
        RECOVERY_AGENT_HANDLE,
    )
    .await;
    set_goal(&resources, user_id, tenant, "A gran fondo in June").await;

    let body = proposal(&resources, &auth).await;
    let team = body.team.expect("a team is proposed");
    assert!(
        team.members.iter().all(|m| m.agent.id != coach_tool),
        "a coach tool never joins an athlete's team"
    );
    assert_ne!(team.lead.agent.id, coach_tool);
    assert!(!body.agents.iter().any(|a| a.agent.id == coach_tool));
}

/// A coach who also trains sees the coach tools, but the lead answers their
/// own training: the roster agent led one on dev, greeting them as a coach
/// with no training of their own (carnet#1149). Even ranked first by the
/// model, a coach tool is offered beside the team, never as its lead.
#[tokio::test]
async fn a_coach_who_trains_is_never_led_by_a_coach_tool() {
    let llm = Arc::new(RecordingProvider::answering("[]"));
    let resources = create_test_server_resources_with_llm(llm.clone())
        .await
        .unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let repos = resources.agent.database.repositories();
    repos.users.set_coaches_others(user_id, true).await.unwrap();
    let roster = publish_catalogue_agent_tagged(
        repos,
        user_id,
        tenant,
        "Roster Agent",
        "Test.",
        AgentCategory::Custom,
        vec![Agent::COACH_TOOL_TAG.to_owned()],
    )
    .await
    .to_string();
    let (fuelling, recovery, _) = rule_agents(&resources, user_id, tenant).await;
    set_goal(&resources, user_id, tenant, "An Ironman 70.3 in June").await;
    llm.answer_with(
        &json!([
            { "id": roster, "reason": "Runs your coaching practice." },
            { "id": recovery, "reason": "Reads how you recover." },
        ])
        .to_string(),
    );

    let body = proposal(&resources, &auth).await;
    let team = body.team.expect("a team is proposed");
    assert_ne!(team.lead.agent.id, roster, "a coach tool never leads");
    assert_eq!(
        team.lead.agent.id, recovery,
        "bug: the first agent that may lead was not rotated to the front"
    );
    assert!(
        body.agents.iter().any(|a| a.agent.id == roster),
        "a coach who coaches still sees the coach tool in the proposal"
    );
    assert!(
        team.members.iter().any(|m| m.agent.id == fuelling),
        "bug: Fuelling is missing from the team"
    );
    assert!(
        team.members.iter().all(|m| m.agent.id != roster),
        "bug: a coach tool became a team member"
    );
}

/// Seed a catalogue agent for a sport: it needs a fitness provider and
/// `min_activities`, and trains `activity_types`.
async fn sport_agent(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    handle: &str,
    min_activities: u32,
    activity_types: &[&str],
) -> String {
    let id = Uuid::new_v4().to_string();
    let now = Timestamp::now();
    resources
        .agent
        .database
        .repositories()
        .seeder
        .seed_insert_agent(&SeedAgent {
            id: id.clone(),
            user_id,
            tenant_id: tenant,
            title: handle.to_owned(),
            description: format!("Description for {handle}"),
            system_prompt: "Test.".to_owned(),
            category: "training".to_owned(),
            tags_json: "[]".to_owned(),
            sample_prompts_json: "[]".to_owned(),
            token_count: 10,
            visibility: "tenant".to_owned(),
            slug: handle.to_owned(),
            purpose: None,
            when_to_use: None,
            instructions: None,
            example_inputs: None,
            example_outputs: None,
            success_criteria: None,
            prerequisites_json: json!({
                "providers": ["strava", "garmin"],
                "min_activities": min_activities,
                "activity_types": activity_types,
            })
            .to_string(),
            source_file: None,
            content_hash: None,
            startup_query: None,
            data_requirements: None,
            visuals: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    id
}

/// carnet#1151, as dev showed it: a runner ("Course à pied", a sub-1h45
/// half marathon) with Garmin connected and no activity synced yet was led by
/// Mobility, with Fuelling and Recovery beside it. The sport they declared
/// makes the running agents eligible, and the road-running one leads — not
/// the ultra one, not the multi-sport one, and not a cycling agent.
#[tokio::test]
async fn a_declared_runner_with_no_activities_is_led_by_the_road_running_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, _, mobility) = rule_agents(&resources, user_id, tenant).await;
    let ultra = sport_agent(
        &resources,
        user_id,
        tenant,
        "ultra-trail-agent",
        14,
        &["Run"],
    )
    .await;
    let endurance = sport_agent(
        &resources,
        user_id,
        tenant,
        "endurance-agent",
        14,
        &["Run", "Ride"],
    )
    .await;
    let road = sport_agent(
        &resources,
        user_id,
        tenant,
        "road-running-agent",
        5,
        &["Run"],
    )
    .await;
    let cycling = sport_agent(&resources, user_id, tenant, "cycling-agent", 5, &["Ride"]).await;
    // A connected watch with nothing synced: a token, no activity.
    resources
        .agent
        .database
        .repositories()
        .oauth_tokens
        .upsert_token(&UserOAuthToken::new(
            user_id,
            tenant.to_string(),
            "garmin".to_owned(),
            "access".to_owned(),
            None,
            None,
            None,
        ))
        .await
        .unwrap();
    let written = persist_about_you(
        resources.agent.database.repositories().memory.as_ref(),
        tenant,
        &user_id.to_string(),
        &AboutYouAnswers {
            primary_sport: Some("Course à pied".to_owned()),
            goal: Some("Un demi-marathon en avril sous 1h45".to_owned()),
            ..AboutYouAnswers::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        written, 2,
        "bug: the sport and the goal were not both stored"
    );

    let body = proposal(&resources, &auth).await;
    let team = body.team.expect("a team is proposed");
    assert_eq!(
        team.lead.agent.id, road,
        "the declared runner is led by the road-running agent, not {}",
        team.lead.agent.title
    );
    assert_ne!(
        team.lead.agent.id, mobility,
        "bug: Mobility led a declared runner"
    );
    assert!(
        team.members.iter().any(|m| m.agent.id == fuelling),
        "bug: Fuelling is missing from the runner's team"
    );
    let offered: Vec<&str> = body.agents.iter().map(|a| a.agent.id.as_str()).collect();
    assert!(
        !offered.contains(&cycling.as_str()),
        "a runner is not offered the cycling agent"
    );
    let rank = |id: &str| offered.iter().position(|o| *o == id);
    if let (Some(road_at), Some(other)) = (rank(&road), rank(&ultra).or_else(|| rank(&endurance))) {
        assert!(
            road_at < other,
            "bug: an agent asking more activities ranked above the road-running one"
        );
    }
}

/// carnet#2193: an athlete who connected nothing and answers only the team
/// step's sport question is led by that sport's agent, not by the first
/// starter.
#[tokio::test]
async fn a_declared_runner_with_no_provider_is_led_by_the_road_running_agent() {
    let resources = create_test_server_resources().await.unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, _, _) = rule_agents(&resources, user_id, tenant).await;
    let road = sport_agent(
        &resources,
        user_id,
        tenant,
        "road-running-agent",
        5,
        &["Run"],
    )
    .await;
    let before = proposal(&resources, &auth).await;
    assert_eq!(
        before.team.expect("a team is proposed").lead.agent.id,
        fuelling,
        "with no sport known the first starter leads"
    );

    persist_about_you(
        resources.agent.database.repositories().memory.as_ref(),
        tenant,
        &user_id.to_string(),
        &AboutYouAnswers {
            primary_sport: Some("Running".to_owned()),
            ..AboutYouAnswers::default()
        },
    )
    .await
    .unwrap();

    let after = proposal(&resources, &auth).await;
    assert!(
        !after.profile.has_profile,
        "bug: a declared sport read as synced training"
    );
    let lead = after.team.expect("a team is proposed").lead;
    assert_eq!(
        lead.agent.id, road,
        "bug: a declared runner with no provider was led by {}",
        lead.agent.title
    );
}

/// Every agent in the contremaitre catalogue, by handle: the `en.md`
/// frontmatter of each `prompts/agents/<category>/<slug>/`.
fn catalogue_agents() -> HashMap<String, AgentFrontmatter> {
    // A catalogue scan: the agent catalogue is files in contremaitre that the
    // seeder reads at deploy time, never compiled into a build, so the files
    // are the data under test.
    let agents_dir = contremaitre_tree().join("prompts/agents");
    let mut agents = HashMap::new();
    for category in fs::read_dir(&agents_dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", agents_dir.display()))
        .filter_map(Result::ok)
    {
        let Ok(slugs) = fs::read_dir(category.path()) else {
            continue;
        };
        for slug in slugs.filter_map(Result::ok) {
            let en = slug.path().join("en.md");
            let Ok(text) = fs::read_to_string(&en) else {
                continue;
            };
            let frontmatter =
                parse_frontmatter(&text).unwrap_or_else(|e| panic!("{} parses: {e}", en.display()));
            agents.insert(frontmatter.name.clone(), frontmatter);
        }
    }
    agents
}

/// The rule table and the cold start name catalogue agents by handle
/// (carnet#1097): a contremaitre rename must fail here, on the bump lane,
/// instead of silently dropping a member. Every cold-start lead is
/// provider-free, so an athlete with nothing connected can be given it; RED-S,
/// which never leads one, is catalogued under the handle the rules exclude.
#[test]
fn the_catalogue_holds_the_team_agents_and_each_needs_no_provider() {
    let agents = catalogue_agents();
    for handle in [
        FUELLING_AGENT_HANDLE,
        RECOVERY_AGENT_HANDLE,
        MOBILITY_AGENT_HANDLE,
        RED_S_AGENT_HANDLE,
    ] {
        assert!(
            agents.contains_key(handle),
            "the contremaitre catalogue holds {handle}"
        );
    }
    for handle in COLD_START_LEAD_ORDER {
        let agent = agents
            .get(handle)
            .unwrap_or_else(|| panic!("the contremaitre catalogue holds {handle}"));
        assert!(
            agent.prerequisites.providers.is_empty(),
            "{handle} needs no provider, so a cold start can be given it: {:?}",
            agent.prerequisites.providers
        );
    }
}

/// JF 2026-11-25 ("Gate on tier consent", carnet#1544): the re-rank is a
/// model call, and its pillar context is the agent's memory (T3). Without the
/// athlete's `sensitive_t3` none reaches the model — with nothing else to
/// reason about the proposal takes the deterministic order — and the team
/// rules beside it still read the goal, as the platform's own logic.
#[tokio::test]
async fn the_re_rank_reads_the_pillar_context_only_under_sensitive_t3() {
    const CONTEXT: &str = "Has shared context on";
    let llm = Arc::new(RecordingProvider::answering("[]"));
    let resources = create_test_server_resources_with_llm(llm.clone())
        .await
        .unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, _, _) = rule_agents(&resources, user_id, tenant).await;
    set_goal(&resources, user_id, tenant, "A gran fondo in June").await;

    let withheld = proposal(&resources, &auth).await;
    assert!(
        !llm.requests_since(0).iter().any(|request| format!(
            "{}{}",
            request.system, request.conversation
        )
        .contains(CONTEXT)),
        "bug: the pillar context reached the re-rank without sensitive_t3"
    );
    let team = withheld.team.expect("a team is proposed");
    assert!(
        team.members
            .iter()
            .any(|member| member.agent.id == fuelling),
        "the goal rule still picks its member"
    );

    allow_memory_to_ai(&resources.common.repos, tenant.as_uuid(), user_id).await;
    let before = llm.calls_so_far();
    proposal(&resources, &auth).await;
    assert!(
        llm.requests_since(before).iter().any(|request| format!(
            "{}{}",
            request.system, request.conversation
        )
        .contains(CONTEXT)),
        "sensitive_t3 given: the re-rank reads the pillar context"
    );
}

/// A recent sport profile for the athlete, where the proposal reads it: ten
/// runs in the window, none of three hours. With it the re-rank runs whatever
/// the athlete consented to, so what it is told is the gate under test.
async fn runner_profile(resources: &Arc<ServerContext>, user_id: Uuid, tenant: TenantId) {
    let profile = SportProfile {
        total_activities: 10,
        window_days: 90,
        sport_counts: HashMap::from([("run".to_owned(), 10)]),
        longest_session_min: 60,
    };
    // The key `load_sport_profile` caches a profile under for the athlete's
    // own session.
    let key = CacheKey::new(
        tenant,
        user_id,
        "coach_recs".to_owned(),
        CacheResource::Custom("sport_profile".to_owned()),
    );
    resources
        .common
        .cache
        .set(&key, &profile, Duration::from_mins(10))
        .await
        .unwrap();
}

/// JF 2026-11-25 ("Gate on tier consent", carnet#1544): a member the Goal
/// rule picked is picked from the Goal fact, the agent's memory (T3). The
/// re-rank names it to the model ("the athlete named a goal") only under the
/// athlete's `sensitive_t3`; without it the member stays on the team with its
/// rule's own reason, and the model writes none for it.
#[tokio::test]
async fn the_re_rank_names_a_goal_member_only_under_sensitive_t3() {
    const WRITTEN: &str = "Fuels the gran fondo you are training for.";
    let llm = Arc::new(RecordingProvider::answering("[]"));
    let resources = create_test_server_resources_with_llm(llm.clone())
        .await
        .unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    let (fuelling, recovery, _) = rule_agents(&resources, user_id, tenant).await;
    set_goal(&resources, user_id, tenant, "A gran fondo in June").await;
    runner_profile(&resources, user_id, tenant).await;
    let scripted = json!([{ "id": fuelling, "reason": WRITTEN }]).to_string();
    let goal_named = |from: usize| {
        llm.requests_since(from)
            .iter()
            .any(|request| request.conversation.contains(rule_context(TeamRule::Goal)))
    };

    llm.answer_with(&scripted);
    let withheld = proposal(&resources, &auth).await;
    assert!(
        llm.requests_since(0)
            .iter()
            .any(|request| request.conversation.contains(&recovery)),
        "test setup bug: the sport profile makes the re-rank offer the model its candidates"
    );
    assert!(
        !goal_named(0),
        "bug: the re-rank named the goal member to the model without sensitive_t3"
    );
    let team = withheld.team.expect("a team is proposed");
    let member = team
        .members
        .iter()
        .find(|member| member.agent.id == fuelling)
        .expect("the goal rule still picks its member, as the platform's own logic");
    assert_eq!(member.rule, TeamRule::Goal);
    assert!(
        member.reason != WRITTEN && !member.reason.trim().is_empty(),
        "bug: without sensitive_t3 the member takes its rule's own reason, got {:?}",
        member.reason
    );

    allow_memory_to_ai(&resources.common.repos, tenant.as_uuid(), user_id).await;
    let before = llm.calls_so_far();
    llm.answer_with(&scripted);
    let given = proposal(&resources, &auth).await;
    assert!(
        goal_named(before),
        "sensitive_t3 given: the re-rank names the goal member to the model"
    );
    let team = given.team.expect("a team is proposed");
    let member = team
        .members
        .iter()
        .find(|member| member.agent.id == fuelling)
        .expect("the goal rule picks its member");
    assert_eq!(
        member.reason, WRITTEN,
        "sensitive_t3 given: the model writes the goal member's reason"
    );
}

/// The re-rank is a model call the proposal makes for the athlete, with its
/// own row: background work, charged to the seat paying for their usage and
/// written under their own tenant (carnet#2025).
#[tokio::test]
async fn the_re_rank_writes_a_background_row_for_the_athlete() {
    let llm = Arc::new(RecordingProvider::answering("[]"));
    let resources = create_test_server_resources_with_llm(llm.clone())
        .await
        .unwrap();
    let (user_id, tenant, auth) = athlete(&resources).await;
    rule_agents(&resources, user_id, tenant).await;
    runner_profile(&resources, user_id, tenant).await;

    proposal(&resources, &auth).await;

    assert!(
        llm.calls_so_far() > 0,
        "test setup bug: the sport profile makes the proposal ask the model"
    );
    let user = user_id.to_string();
    let charges = charges_of(&resources.agent.database, &user).await;
    let rerank: Vec<_> = charges
        .iter()
        .filter(|charge| charge.call_type == "agent_proposal_rerank")
        .collect();
    let [charge] = rerank.as_slice() else {
        panic!("bug: one re-rank, one row: {charges:?}");
    };
    assert_eq!(
        (
            charge.origin.as_deref(),
            charge.purpose.as_deref(),
            charge.payer_user_id.as_deref(),
            charge.tenant_id.clone(),
        ),
        (
            Some("background"),
            Some("agent_proposal_rerank"),
            Some(user.as_str()),
            tenant.to_string(),
        ),
        "bug: the re-rank is background work charged to the athlete's seat"
    );
}
