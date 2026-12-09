// ABOUTME: Integration tests for get/save_training_plan MCP tools + prompt injection
// ABOUTME: Content-asserting: real plan payloads through the executor, goal-fact write-back, prompt text
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use anyhow::Result;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::TrainingCatalogueRegistry;
use pierre_core::llm::tool_simulation::generate_tool_catalog;
use pierre_core::models::{
    Activity, ActivityBuilder, AddMessageParams, GuidedFlow, GuidedWindow, OnboardingState, Pillar,
    SportType, TenantId, WalkEnd,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::repositories::UpsertUserFactParams;
use pierre_llm::FunctionDeclaration;
use pierre_memory::{FactKind, FactSource, MemoryScope, PredicateCode};
use pierre_services::agent_package::PackagedCatalogue;
use pierre_services::plan_fueling::FuelingDisclosure;
use pierre_services::training_plan_render::render_training_plan_block;
use pierre_test_support::log_capture::{self, CapturedEvent};
use pierre_tool_runtime::context::{TurnAsk, TURN_ASK};
use pierre_tool_runtime::implementations::training_plans::{
    GetTrainingPlanTool, SaveTrainingPlanTool,
};
use pierre_tool_runtime::protocol::{state_block, UniversalExecutor, UniversalResponse};
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use pierre_tool_runtime::scopes::{missing_scope, required_scopes};
use pierre_tool_runtime::McpTool;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use uuid::Uuid;

use crate::common;
use crate::tier_consent_test::allow_memory_to_ai;
use dravr_tronc::dates::{CivilDate, Elapsed};

async fn create_executor() -> Result<Arc<UniversalToolExecutor>> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    // The athlete's own app: the baseline rides are Strava's, which no
    // external transport serves (carnet#765).
    Ok(Arc::new(
        UniversalToolExecutor::new(resources)
            .with_scopes(OAuthScope::self_grant())
            .with_transport(Transport::WebApp),
    ))
}

async fn create_test_user(executor: &UniversalToolExecutor) -> Result<(Uuid, String)> {
    let email = format!("plan_test_{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(executor.resources.database(), &email).await?;
    let tenants = executor.resources.repos().tenants.get_all().await?;
    let user_tenant = tenants
        .iter()
        .find(|t| t.owner_user_id == user_id)
        .ok_or_else(|| anyhow::anyhow!("user should have tenant"))?;
    Ok((user_id, user_tenant.id.to_string()))
}

fn make_request(
    tool: &str,
    params: Value,
    user_id: Uuid,
    tenant_id: Option<&str>,
) -> UniversalRequest {
    UniversalRequest {
        tool_name: tool.to_owned(),
        parameters: params,
        user_id: user_id.to_string(),
        protocol: "test".to_owned(),
        tenant_id: tenant_id.map(str::to_owned),
    }
}

/// The plan Raph asked for on 2026-07-11: outline to Aug 8 + two detailed
/// weeks. Day content is concrete so a returns-empty stub cannot pass.
fn full_plan_payload() -> Value {
    json!({
        "agent_id": "endurance-coach",
        "outline": {
            "goal_race": {
                "name": "Big Red",
                "date": "2026-08-08",
                "discipline": "gravel",
                "priority": "A"
            },
            "strategy": "rest week done after Buckland; rebuild volume 2 weeks, race-specific tempo, taper into Aug 8",
            "phases": [
                {"kind": "build", "start": "2026-07-13", "weeks": 3, "intent": "volume back up, one moderate day/week", "target_hours": 9.0},
                {"kind": "taper", "start": "2026-08-03", "weeks": 1, "intent": "shorter, sharper, more rest"}
            ]
        },
        "weeks": [
            {
                "week_start": "2026-07-13",
                "focus": "volume back up",
                "days": [
                    {"date": "2026-07-13", "sport": "rest", "workout": "off — legs up"},
                    {"date": "2026-07-14", "sport": "gravel", "workout": "tempo 3x8min", "duration_min": 60, "intensity": "3x8min @ 88-93% FTP"},
                    {"date": "2026-07-15", "sport": "mtb", "workout": "endurance, low HR on climbs", "duration_min": 105, "intensity": "Z2"}
                ]
            },
            {
                "week_start": "2026-07-20",
                "focus": "moderate build",
                "days": [
                    {"date": "2026-07-20", "sport": "rest", "workout": "off"},
                    {"date": "2026-07-22", "sport": "gravel", "workout": "long endurance", "duration_min": 150, "intensity": "Z2"}
                ]
            }
        ]
    })
}

/// A threshold session as an agent states it in steps: 15 min warm-up,
/// 3 × (8 min at 88-93 % / 4 min easy), 10 min cool-down — 61 minutes.
fn structured_day(date: &str) -> Value {
    json!({
        "date": date,
        "sport": "gravel",
        "workout": "Threshold 3x8. Keep the recoveries easy",
        "intensity": "Z4",
        "steps": [
            {"label": "Warm-up", "duration_seconds": 900, "target_zone": "Z1"},
            {"label": "Work", "duration_seconds": 480, "target_zone": "88-93% FTP", "repeat": 3, "note": "seated, steady cadence"},
            {"label": "Recovery", "duration_seconds": 240, "target_zone": "Z1", "repeat": 3},
            {"label": "Cool-down", "duration_seconds": 600, "target_zone": "Z1"}
        ]
    })
}

/// The full plan with Thursday of week one stated as steps.
fn plan_with_a_structured_day() -> Value {
    let mut payload = full_plan_payload();
    payload["weeks"][0]["days"]
        .as_array_mut()
        .expect("days")
        .push(structured_day("2026-07-16"));
    payload
}

/// The whole save was refused: not even the valid outline landed.
async fn assert_no_plan(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant_id: &str,
) -> Result<()> {
    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    assert!(
        fetched["plan"].is_null(),
        "no partial plan may survive a rejected save: {fetched}"
    );
    Ok(())
}

/// `weeks` consecutive weeks from the Monday of this week, one rest day each.
fn season_from_this_week(weeks: i64) -> Value {
    let monday = Timestamp::now().utc_date()
        - Elapsed::days(i64::from(
            Timestamp::now().utc_date().weekday().num_days_from_monday(),
        ));
    let weeks: Vec<Value> = (0..weeks)
        .map(|n| {
            let start = (monday + Elapsed::weeks(n)).to_string();
            json!({
                "week_start": start,
                "focus": format!("week {n}"),
                "days": [{"date": start, "sport": "rest", "workout": "off"}],
            })
        })
        .collect();
    json!({
        "agent_id": "endurance-coach",
        "outline": {
            "goal_race": {
                "name": "Season opener",
                "date": (monday + Elapsed::weeks(6)).to_string(),
                "discipline": "gravel",
                "priority": "A"
            },
            "strategy": "five weeks of base before the opener",
            "phases": [
                {"kind": "build", "start": monday.to_string(), "weeks": 5, "intent": "steady volume"}
            ]
        },
        "weeks": weeks,
    })
}

#[tokio::test]
async fn get_training_plan_returns_the_fortnight_and_counts_the_rest() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            season_from_this_week(5),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "the season must save: {:?}", save.error);

    let read = |args: Value| {
        let executor = &executor;
        let tenant_id = tenant_id.clone();
        async move {
            let response = executor
                .execute_tool(make_request(
                    "get_training_plan",
                    args,
                    user_id,
                    Some(&tenant_id),
                ))
                .await?;
            Ok::<Value, anyhow::Error>(response.result.expect("get result"))
        }
    };

    let windowed = read(json!({"agent_id": "endurance-coach"})).await?;
    assert_eq!(
        windowed["weeks"].as_array().expect("weeks").len(),
        2,
        "the current and next week: the fortnight the athlete acts on"
    );
    assert_eq!(windowed["weeks_omitted"], 3);

    let everything = read(json!({"agent_id": "endurance-coach", "all_weeks": true})).await?;
    assert_eq!(everything["weeks"].as_array().expect("weeks").len(), 5);
    assert!(
        everything.get("weeks_omitted").is_none(),
        "nothing left out, nothing to mark"
    );
    Ok(())
}

#[tokio::test]
async fn a_structured_day_saves_and_reads_back() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            plan_with_a_structured_day(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "a structured day must save: {:?}", save.error);

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    let thursday = &fetched["weeks"][0]["days"][3];
    assert_eq!(thursday["date"], "2026-07-16");
    let steps = thursday["steps"].as_array().expect("the steps come back");
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[1]["label"], "Work");
    assert_eq!(steps[1]["duration_seconds"], 480);
    assert_eq!(steps[1]["target_zone"], "88-93% FTP");
    assert_eq!(steps[1]["repeat"], 3);
    assert_eq!(steps[1]["note"], "seated, steady cadence");
    assert_eq!(
        steps[0]["repeat"], 1,
        "a single block reads back as one repeat"
    );
    assert_eq!(
        thursday["duration_min"], 61,
        "omitted on save, so summed from the steps: 15 + 3×8 + 3×4 + 10"
    );
    // A day stated in prose carries no steps key at all — which is also how
    // every row stored before the field existed reads back.
    let tuesday = &fetched["weeks"][0]["days"][1];
    assert!(tuesday.get("steps").is_none(), "got: {tuesday}");
    Ok(())
}

#[tokio::test]
async fn a_step_outside_the_zone_grammar_is_rejected_with_no_write() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    payload["weeks"][0]["days"][3]["steps"][1]["target_zone"] = json!("comfortably hard");

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("day 2026-07-16 session 1 steps[1].target_zone"),
        "the rejection names the step: {message}"
    );
    assert!(
        message.contains("sweet spot"),
        "and the vocabulary the calendar resolves: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_day_whose_duration_contradicts_its_steps_is_rejected() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    payload["weeks"][0]["days"][3]["duration_min"] = json!(45);

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains(
            "day 2026-07-16 session 1 duration_min 45 contradicts its steps, which total 61"
        ),
        "the rejection names the total: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

/// The schema bounds what an agent may emit; nothing bounded what a plan could
/// store, so a rate no gut can absorb reached the athlete's calendar unchecked.
#[tokio::test]
async fn a_fuelling_rate_past_absorption_is_rejected() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    payload["weeks"][0]["days"][3]["fueling"] = json!({
        "carbs_g_per_h": 400.0,
        "fluid_ml_per_h": 700.0
    });

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("fueling.carbs_g_per_h 400 is outside 0..=150"),
        "the rejection names the field and its ceiling: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

/// Fluid and sodium have no save-time ceiling (carnet#1801): a heavy sweater's
/// measured loss and a hot race's fluid plan save and read back as written.
#[tokio::test]
async fn fluid_and_sodium_have_no_save_time_ceiling() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    payload["weeks"][0]["days"][3]["fueling"] = json!({
        "carbs_g_per_h": 90.0,
        "fluid_ml_per_h": 2000.0,
        "sodium_mg_per_h": 9000.0
    });

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "the rates must save: {:?}", save.error);

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    let fueling = &fetched["weeks"][0]["days"][3]["fueling"];
    assert_eq!(fueling["fluid_ml_per_h"], 2000.0, "{fetched}");
    assert_eq!(fueling["sodium_mg_per_h"], 9000.0, "{fetched}");
    Ok(())
}

/// A rate per hour cannot be negative, ceiling or not.
#[tokio::test]
async fn a_negative_sodium_loss_is_rejected() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    payload["weeks"][0]["days"][3]["fueling"] = json!({
        "carbs_g_per_h": 90.0,
        "fluid_ml_per_h": 700.0,
        "sodium_mg_per_h": -100.0
    });

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("fueling.sodium_mg_per_h -100 is not a rate of 0 or more"),
        "the rejection names the field: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

/// A rest day has no session to fuel.
#[tokio::test]
async fn a_rest_day_cannot_carry_a_fuelling_protocol() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    let days = payload["weeks"][0]["days"]
        .as_array_mut()
        .expect("the fixture week carries days");
    days.push(json!({
        "date": "2026-07-19",
        "sport": "rest",
        "workout": "off",
        "fueling": { "carbs_g_per_h": 60.0, "fluid_ml_per_h": 500.0 }
    }));

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("rest day and carries a fuelling protocol"),
        "the rejection says why: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_rest_day_cannot_carry_steps() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    payload["weeks"][0]["days"][3]["sport"] = json!("rest");

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("day 2026-07-16 session 1 is a rest day and carries steps"),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn float_shaped_step_numbers_from_the_llm_are_accepted() -> Result<()> {
    // The same model that sends duration_min as 60.0 sends duration_seconds
    // as 480.0 and repeat as 3.0; a stated duration that matches the steps
    // is accepted alongside them.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = plan_with_a_structured_day();
    let day = &mut payload["weeks"][0]["days"][3];
    day["duration_min"] = json!(61.0);
    day["steps"][1]["duration_seconds"] = json!(480.0);
    day["steps"][1]["repeat"] = json!(3.0);

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        save.success,
        "float-shaped step numbers must save: {:?}",
        save.error
    );

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    let thursday = &fetched["weeks"][0]["days"][3];
    assert_eq!(thursday["steps"][1]["duration_seconds"], 480);
    assert_eq!(thursday["steps"][1]["repeat"], 3);
    assert_eq!(thursday["duration_min"], 61);
    Ok(())
}

#[tokio::test]
async fn a_structured_day_shows_its_steps_in_the_prompt() -> Result<()> {
    // The plan is re-injected into every turn, and the agent re-saves a week
    // from what it sees there. Without the structure in the prompt, the
    // re-save would carry the prose and drop the steps — and the next push
    // would put the calendar back to a timed entry with no planned load.
    use pierre_chat_pipeline::stages::memory::{inject_training_plan, PlanPromptSources};

    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut payload = plan_with_a_structured_day();
    // A session longer than the prompt shows in full: 20 one-minute reps.
    let reps: Vec<Value> = (1..=20)
        .map(|n| json!({"label": format!("Rep {n}"), "duration_seconds": 60, "target_zone": "Z5"}))
        .collect();
    payload["weeks"][0]["days"]
        .as_array_mut()
        .expect("days")
        .push(json!({
            "date": "2026-07-17",
            "sport": "run",
            "workout": "Hill reps",
            "steps": reps,
        }));
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "save failed: {:?}", save.error);

    let today = CivilDate::from_ymd(2026, 7, 14).expect("valid date");
    let prompt = inject_training_plan(
        PlanPromptSources {
            repos: executor.resources.repos(),
            catalogue: &TrainingCatalogueRegistry::new(),
        },
        &tenant_id,
        &user_id.to_string(),
        Some("endurance-coach"),
        today,
        false,
        "BASE PROMPT".to_owned(),
    )
    .await;

    assert!(
        prompt.contains(
            "- 2026-07-16: gravel 61min [Z4] — Threshold 3x8. Keep the recoveries easy · steps: \
             Warm-up 15min Z1; Work 8min 88-93% FTP ×3; Recovery 4min Z1 ×3; Cool-down 10min Z1"
        ),
        "the structure follows the prose:\n{prompt}"
    );
    let prose_day = prompt
        .lines()
        .find(|line| line.contains("2026-07-15"))
        .expect("Wednesday is rendered");
    assert!(
        !prose_day.contains("steps:"),
        "a prose day has no structure clause: {prose_day}"
    );
    let long_day = prompt
        .lines()
        .find(|line| line.contains("2026-07-17"))
        .expect("Friday is rendered");
    assert_eq!(
        long_day.matches("Rep ").count(),
        12,
        "the prompt shows at most twelve steps: {long_day}"
    );
    assert!(
        long_day.ends_with("+8 more"),
        "and says how many it left out: {long_day}"
    );
    Ok(())
}

#[tokio::test]
async fn save_full_plan_then_get_roundtrip_with_goal_fact_writeback() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "save failed: {:?}", save.error);
    let result = save.result.expect("save result");
    assert_eq!(result["weeks_saved"], 2);
    let plan_id = result["plan_id"].as_str().expect("plan_id").to_owned();
    let goal_fact_id = result["goal_fact_id"]
        .as_str()
        .expect("goal-fact write-back must link a fact id")
        .to_owned();
    assert_ne!(goal_fact_id, "");

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(get.success, "get failed: {:?}", get.error);
    let fetched = get.result.expect("get result");
    assert_eq!(fetched["plan"]["id"].as_str(), Some(plan_id.as_str()));
    assert_eq!(fetched["plan"]["goal_race"]["name"], "Big Red");
    assert_eq!(fetched["plan"]["goal_race"]["date"], "2026-08-08");
    assert_eq!(fetched["plan"]["phases"][0]["kind"], "build");
    assert_eq!(
        fetched["plan"]["goal_fact_id"].as_str(),
        Some(goal_fact_id.as_str())
    );
    let weeks = fetched["weeks"].as_array().expect("weeks array");
    assert_eq!(weeks.len(), 2);
    assert_eq!(weeks[0]["days"][1]["intensity"], "3x8min @ 88-93% FTP");
    assert_eq!(weeks[1]["days"][1]["duration_min"], 150);

    // §3b write-back: the goal race became a pillar Goal fact.
    let dossier = executor
        .resources
        .repos()
        .dossier
        .compose_dossier(
            TenantId::from_uuid(Uuid::parse_str(&tenant_id)?),
            user_id,
            TransportPolicy::FirstPartyOnly,
            &|_| true,
            &|_, _| true,
        )
        .await?;
    let has_goal = format!("{dossier:?}").contains("Big Red");
    assert!(
        has_goal,
        "goal race must be written back as a pillar Goal fact"
    );
    Ok(())
}

#[tokio::test]
async fn adjust_single_week_without_outline_supersedes_that_week() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;

    // "Move Tuesday's tempo to Wednesday" — week-only re-save, no outline.
    let adjust = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                "weeks": [{
                    "week_start": "2026-07-13",
                    "focus": "volume back up",
                    "adjustment_reason": "legs heavy Tuesday — tempo moved to Wednesday",
                    "days": [
                        {"date": "2026-07-13", "sport": "rest", "workout": "off — legs up"},
                        {"date": "2026-07-15", "sport": "gravel", "workout": "tempo 3x8min", "duration_min": 60, "intensity": "3x8min @ 88-93% FTP"},
                        {"date": "2026-07-14", "sport": "mtb", "workout": "endurance easy", "duration_min": 90, "intensity": "Z2"}
                    ]
                }]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(adjust.success, "adjust failed: {:?}", adjust.error);
    let result = adjust.result.expect("adjust result");
    assert_eq!(result["weeks_saved"], 1);
    assert_eq!(result["weeks"][0]["superseded"], true);

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    let weeks = fetched["weeks"].as_array().expect("weeks");
    assert_eq!(weeks.len(), 2, "still one active row per week");
    assert_eq!(
        weeks[0]["adjustment_reason"],
        "legs heavy Tuesday — tempo moved to Wednesday",
    );
    let days: Vec<(&str, &str)> = weeks[0]["days"]
        .as_array()
        .expect("days")
        .iter()
        .map(|day| {
            (
                day["date"].as_str().unwrap_or_default(),
                day["workout"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        days,
        [
            ("2026-07-13", "off — legs up"),
            ("2026-07-14", "endurance easy"),
            ("2026-07-15", "tempo 3x8min"),
        ],
        "the save stores the week in date order, the tempo on Wednesday (carnet#1716)"
    );
    assert_eq!(weeks[1]["focus"], "moderate build", "week 2 untouched");
    Ok(())
}

#[tokio::test]
async fn float_shaped_numbers_from_the_llm_are_accepted() -> Result<()> {
    // Live QA 2026-07-12 (conv 79ca0840): seven save_training_plan calls
    // failed in 22-67ms — validation-layer rejections. The schema declares
    // duration_min/weeks/target_hours as "number", and LLMs routinely emit
    // 60.0 for a number; serde rejects floats for u32/u8. The tool must
    // accept whole-valued floats wherever the schema says "number".
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut payload = full_plan_payload();
    payload["outline"]["phases"][0]["weeks"] = json!(3.0);
    payload["weeks"][0]["days"][1]["duration_min"] = json!(60.0);
    payload["weeks"][1]["days"][1]["duration_min"] = json!(150.0);

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        save.success,
        "float-shaped numbers must save: {:?}",
        save.error
    );
    let result = save.result.expect("save result");
    assert_eq!(result["weeks_saved"], 2);

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    assert_eq!(fetched["plan"]["phases"][0]["weeks"], 3);
    assert_eq!(fetched["weeks"][0]["days"][1]["duration_min"], 60);
    Ok(())
}

#[tokio::test]
async fn invalid_week_date_rejects_whole_save_with_no_partial_writes() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut payload = full_plan_payload();
    payload["weeks"][1]["days"][1]["date"] = json!("2026-7-22"); // non-canonical

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await;
    let refused = match save {
        Err(_) => true,
        Ok(resp) => !resp.success,
    };
    assert!(refused, "malformed date must reject the save");

    // Validation runs before any write: not even the (valid) outline landed.
    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    assert!(
        fetched["plan"].is_null(),
        "no partial plan may survive a rejected save"
    );
    Ok(())
}

#[tokio::test]
async fn saved_plan_is_injected_into_the_system_prompt() -> Result<()> {
    use pierre_chat_pipeline::stages::memory::{inject_training_plan, PlanPromptSources};

    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;

    let today = CivilDate::from_ymd(2026, 7, 14).expect("valid date");
    let prompt = inject_training_plan(
        PlanPromptSources {
            repos: executor.resources.repos(),
            catalogue: &TrainingCatalogueRegistry::new(),
        },
        &tenant_id,
        &user_id.to_string(),
        Some("endurance-coach"),
        today,
        false,
        "BASE PROMPT".to_owned(),
    )
    .await;

    assert!(prompt.starts_with("BASE PROMPT"));
    assert!(prompt.contains("## Current training plan"));
    assert!(prompt.contains("Big Red (gravel) on 2026-08-08 — 25 days out"));
    assert!(prompt.contains("[current] build × 3wk from 2026-07-13"));
    assert!(prompt.contains("This week (starting 2026-07-13) — focus: volume back up"));
    assert!(prompt.contains("tempo 3x8min"));
    assert!(prompt.contains("Next week (starting 2026-07-20)"));

    // The plan is the athlete's one season: a turn answering as another
    // agent is shown the same plan, not an empty section.
    let other_agent = inject_training_plan(
        PlanPromptSources {
            repos: executor.resources.repos(),
            catalogue: &TrainingCatalogueRegistry::new(),
        },
        &tenant_id,
        &user_id.to_string(),
        Some("taper-builder-agent"),
        today,
        false,
        "BASE PROMPT".to_owned(),
    )
    .await;
    assert!(other_agent.contains("Big Red (gravel) on 2026-08-08 — 25 days out"));

    // A user with no plan gets the prompt back untouched — no empty section.
    let other_user = Uuid::new_v4();
    let untouched = inject_training_plan(
        PlanPromptSources {
            repos: executor.resources.repos(),
            catalogue: &TrainingCatalogueRegistry::new(),
        },
        &tenant_id,
        &other_user.to_string(),
        Some("endurance-coach"),
        today,
        false,
        "BASE PROMPT".to_owned(),
    )
    .await;
    assert_eq!(untouched, "BASE PROMPT");

    // Mid pillar-walk the section is suppressed even WITH a saved plan: the
    // onboarding directive says "do not deliver a full coaching plan yet",
    // and a trailing plan block overriding it is exactly how the 2026-07-12
    // QA walk lost its remaining pillars.
    let during_walk = inject_training_plan(
        PlanPromptSources {
            repos: executor.resources.repos(),
            catalogue: &TrainingCatalogueRegistry::new(),
        },
        &tenant_id,
        &user_id.to_string(),
        Some("endurance-coach"),
        today,
        true,
        "BASE PROMPT".to_owned(),
    )
    .await;
    assert_eq!(during_walk, "BASE PROMPT");
    Ok(())
}

/// Count the athlete's agent-agnostic `target race` Goal facts — the row the
/// pillar loop is supposed to converge on exactly one of.
async fn agnostic_goal_facts(
    executor: &UniversalToolExecutor,
    tenant_id: &str,
    user_id: Uuid,
) -> Result<Vec<(String, String)>> {
    let tenant = TenantId::from_uuid(Uuid::parse_str(tenant_id)?);
    let facts = executor
        .resources
        .repos()
        .memory
        .list_user_facts(
            tenant,
            &user_id.to_string(),
            None,
            Some(FactKind::Goal),
            200,
            TransportPolicy::FirstPartyOnly,
        )
        .await?;
    Ok(facts
        .into_iter()
        .filter(|f| f.agent_id.is_none() && f.predicate_code == PredicateCode::TargetRace)
        .map(|f| (f.id, f.object))
        .collect())
}

#[tokio::test]
async fn resaving_an_outline_does_not_duplicate_the_goal_fact() -> Result<()> {
    // F3: re-sending the same outline (the documented normal flow) without
    // echoing goal_fact_id back must NOT mint a second Goal fact.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let first = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let first_fact = first.result.expect("result")["goal_fact_id"]
        .as_str()
        .expect("goal fact")
        .to_owned();

    // Re-save the identical outline — no goal_fact_id supplied.
    let second = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let second_fact = second.result.expect("result")["goal_fact_id"]
        .as_str()
        .expect("goal fact")
        .to_owned();

    assert_eq!(
        first_fact, second_fact,
        "an identical re-save must reuse the same goal fact"
    );
    let facts = agnostic_goal_facts(&executor, &tenant_id, user_id).await?;
    assert_eq!(
        facts.len(),
        1,
        "exactly one coach-agnostic goal fact, got {facts:?}"
    );
    Ok(())
}

#[tokio::test]
async fn changing_the_goal_race_keeps_one_current_goal_fact() -> Result<()> {
    // F3: a genuinely different goal race replaces the prior agnostic goal
    // fact — still exactly one row, now reflecting the new race.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;

    let mut changed = full_plan_payload();
    changed["outline"]["goal_race"]["name"] = json!("Autumn Gravel");
    changed["outline"]["goal_race"]["date"] = json!("2026-09-19");
    executor
        .execute_tool(make_request(
            "save_training_plan",
            changed,
            user_id,
            Some(&tenant_id),
        ))
        .await?;

    let facts = agnostic_goal_facts(&executor, &tenant_id, user_id).await?;
    assert_eq!(facts.len(), 1, "still exactly one goal fact, got {facts:?}");
    assert!(
        facts[0].1.contains("Autumn Gravel"),
        "goal fact must reflect the new race: {facts:?}"
    );
    Ok(())
}

/// carnet#1966: a plan saved over an outside transport (an API key, an A2A
/// agent) still saves, but writes no Goal fact and retires none.
///
/// The agent's memory is first-party only, its writes as its reads. The
/// control is the app's own save, which converges the athlete's Goal fact.
#[tokio::test]
async fn a_plan_saved_from_outside_writes_and_retires_no_goal_fact() -> Result<()> {
    let app = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&app).await?;

    let saved = app
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(saved.success, "the app saves the plan: {:?}", saved.error);
    let before = agnostic_goal_facts(&app, &tenant_id, user_id).await?;
    assert_eq!(
        before.len(),
        1,
        "premise: the app's save converges one Goal fact: {before:?}"
    );

    for transport in [Transport::ApiKey, Transport::A2a] {
        let outside = UniversalToolExecutor::new(app.resources.clone())
            .with_scopes(OAuthScope::self_grant())
            .with_transport(transport);
        // A new goal race: over the app it would mint a new Goal fact and
        // retire the old one.
        let mut changed = full_plan_payload();
        changed["outline"]["goal_race"]["name"] = json!("Autumn Gravel");
        changed["outline"]["goal_race"]["date"] = json!("2026-09-19");
        let save = outside
            .execute_tool(make_request(
                "save_training_plan",
                changed,
                user_id,
                Some(&tenant_id),
            ))
            .await?;
        assert!(
            save.success,
            "the plan itself saves over {transport:?}: {:?}",
            save.error
        );
        let result = save.result.expect("save result");
        assert!(
            result["plan_id"].as_str().is_some(),
            "the plan is stored over {transport:?}: {result}"
        );
        assert!(
            result["goal_fact_id"].is_null(),
            "bug: a save over {transport:?} linked a Goal fact: {result}"
        );
        assert_eq!(
            agnostic_goal_facts(&app, &tenant_id, user_id).await?,
            before,
            "bug: a save over {transport:?} wrote or retired a Goal fact"
        );
    }
    Ok(())
}

/// The stored plan as `get_training_plan` returns it to the endurance coach.
async fn read_plan(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant_id: &str,
) -> Result<Value> {
    let read = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach"}),
            user_id,
            Some(tenant_id),
        ))
        .await?;
    Ok(read.result.expect("get_training_plan result"))
}

/// carnet#1982: an outside client learns nothing of the athlete's Goal fact.
///
/// A `goal_fact_id` it names is dropped unread, so a real fact's id and a made
/// up one save the same plan; and `get_training_plan` reports no `goal_stale`,
/// which is read from that fact. The control is the app, which links the
/// fact and reports the flag.
#[tokio::test]
async fn an_outside_client_reads_nothing_of_the_goal_fact() -> Result<()> {
    let app = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&app).await?;
    // The app reads the flag under the athlete's `sensitive_t3` (carnet#1544),
    // which opens nothing to an outside client (carnet#1966).
    allow_memory_to_ai(app.resources.repos(), Uuid::parse_str(&tenant_id)?, user_id).await;

    let saved = app
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let real_fact = saved.result.expect("save result")["goal_fact_id"]
        .as_str()
        .expect("premise: the app's save links a Goal fact")
        .to_owned();
    assert_eq!(
        read_plan(&app, user_id, &tenant_id).await?["goal_stale"],
        false,
        "premise: the app reads the flag"
    );

    for transport in [Transport::ApiKey, Transport::A2a] {
        let outside = UniversalToolExecutor::new(app.resources.clone())
            .with_scopes(OAuthScope::self_grant())
            .with_transport(transport);
        for named in [real_fact.as_str(), "no-such-fact"] {
            let mut payload = full_plan_payload();
            payload["goal_fact_id"] = json!(named);
            let save = outside
                .execute_tool(make_request(
                    "save_training_plan",
                    payload,
                    user_id,
                    Some(&tenant_id),
                ))
                .await?;
            assert!(save.success, "saves over {transport:?}: {:?}", save.error);
            assert!(
                save.result.expect("save result")["goal_fact_id"].is_null(),
                "bug: over {transport:?} the named fact {named} was looked up and linked"
            );
        }
        let result = read_plan(&outside, user_id, &tenant_id).await?;
        assert!(
            result.get("goal_stale").is_none(),
            "bug: over {transport:?} the plan reported a flag read from the Goal fact: {result}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn oversized_strategy_is_rejected_with_no_write() -> Result<()> {
    // F6: an unbounded field would inflate every future system prompt.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut payload = full_plan_payload();
    payload["outline"]["strategy"] = json!("x".repeat(5_000));
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await;
    let refused = match save {
        Err(_) => true,
        Ok(resp) => !resp.success,
    };
    assert!(refused, "an oversized strategy must be rejected");

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        get.result.expect("result")["plan"].is_null(),
        "no plan may survive a rejected oversized save"
    );
    Ok(())
}

#[tokio::test]
async fn unknown_goal_fact_id_is_dropped_and_replaced() -> Result<()> {
    // F7: an LLM-supplied goal_fact_id that isn't a real fact of this athlete
    // must not be persisted as a link; a real one is minted instead.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut payload = full_plan_payload();
    payload["goal_fact_id"] = json!("00000000-0000-0000-0000-000000000000");
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "save failed: {:?}", save.error);
    let linked = save.result.expect("result")["goal_fact_id"]
        .as_str()
        .expect("goal fact")
        .to_owned();
    assert_ne!(
        linked, "00000000-0000-0000-0000-000000000000",
        "a bogus goal_fact_id must be dropped, not stored"
    );
    let facts = agnostic_goal_facts(&executor, &tenant_id, user_id).await?;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].0, linked, "the linked fact must be the minted one");
    Ok(())
}

#[tokio::test]
async fn a_real_but_non_goal_fact_id_is_not_linked() -> Result<()> {
    // F7 regression: a plan links only to a Goal fact, and the staleness read
    // sees only Goal facts. An LLM-supplied goal_fact_id that is a real but
    // NON-Goal fact of this athlete must be dropped (else the plan would read
    // stale forever), and a real Goal fact minted in its place.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let tenant = TenantId::from_uuid(Uuid::parse_str(&tenant_id)?);
    // The staleness read is the agent's memory, reported under the athlete's
    // `sensitive_t3` (carnet#1544).
    allow_memory_to_ai(executor.resources.repos(), tenant.as_uuid(), user_id).await;

    // A genuine non-Goal fact the LLM could echo back from recalled memory.
    let schedule_fact = executor
        .resources
        .repos()
        .memory
        .upsert_user_fact(&UpsertUserFactParams {
            tenant_id: tenant,
            user_id: &user_id.to_string(),
            agent_id: None,
            scope: MemoryScope::User,
            kind: FactKind::Schedule,
            pillar: Some(Pillar::TrainingAndMovement),
            predicate_code: PredicateCode::CanTrainOn,
            object: "Tuesday and Thursday evenings",
            confidence: 0.9,
            source: FactSource::Conversation,
            valid_until: None,
            source_msg_id: None,
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &[],
        })
        .await?;

    let mut payload = full_plan_payload();
    payload["goal_fact_id"] = json!(schedule_fact.id);
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "save failed: {:?}", save.error);
    let linked = save.result.expect("result")["goal_fact_id"]
        .as_str()
        .expect("goal fact")
        .to_owned();
    assert_ne!(
        linked, schedule_fact.id,
        "a non-Goal fact id must not be linked as the plan's goal"
    );

    // The plan is fresh, so the read must NOT flag it stale.
    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert_eq!(
        get.result.expect("result")["goal_stale"],
        false,
        "a plan linked to a real minted Goal fact must not read stale"
    );
    Ok(())
}

#[tokio::test]
async fn get_flags_goal_stale_when_the_linked_goal_is_gone() -> Result<()> {
    // F7: the plan snapshots the goal; when the living goal fact disappears
    // the read flags the snapshot stale so the agent re-confirms. The flag is
    // read from the agent's memory, under the athlete's `sensitive_t3`
    // (carnet#1544).
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    allow_memory_to_ai(
        executor.resources.repos(),
        Uuid::parse_str(&tenant_id)?,
        user_id,
    )
    .await;

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let goal_fact_id = save.result.expect("result")["goal_fact_id"]
        .as_str()
        .expect("goal fact")
        .to_owned();

    // A fresh plan is not stale.
    let fresh = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert_eq!(fresh.result.expect("result")["goal_stale"], false);

    // Remove the living goal fact, then the snapshot reads stale.
    let tenant = TenantId::from_uuid(Uuid::parse_str(&tenant_id)?);
    let removed = executor
        .resources
        .repos()
        .memory
        .delete_user_fact(&goal_fact_id, tenant, &user_id.to_string())
        .await?;
    assert!(removed, "goal fact should have been deleted");

    let stale = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert_eq!(
        stale.result.expect("result")["goal_stale"],
        true,
        "a plan whose goal fact is gone must read stale"
    );
    Ok(())
}

/// An athlete mid guided walk, in a conversation of their own.
struct MidWalk {
    executor: Arc<UniversalToolExecutor>,
    user_id: Uuid,
    tenant_id: String,
    tenant: TenantId,
    conversation_id: String,
}

/// An athlete whose conversation runs `state` as its walk.
async fn mid_walk(state: &OnboardingState) -> Result<MidWalk> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let tenant = TenantId::from_uuid(Uuid::parse_str(&tenant_id)?);
    let repos = executor.resources.repos();
    let conversation = repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            "profile walk",
            "gemini-2.0-flash",
            // No agent row is seeded in this fixture; the walk gate keys on the
            // conversation's onboarding_state, not on which agent is bound.
            None,
            None,
        )
        .await?;
    let activated = repos
        .chat
        .set_conversation_onboarding_state(&conversation.id, Some(&state.to_column()?), tenant)
        .await?;
    assert!(activated, "fixture: the walk must be running");
    Ok(MidWalk {
        executor,
        user_id,
        tenant_id,
        tenant,
        conversation_id: conversation.id,
    })
}

/// Store a message of the athlete's in the walk's conversation, as the chat
/// pipeline does before a turn answers it, and return its id.
async fn athlete_says(walk: &MidWalk, text: &str) -> Result<String> {
    let message = walk
        .executor
        .resources
        .repos()
        .chat
        .add_message(&AddMessageParams {
            tenant_id: walk.tenant,
            conversation_id: &walk.conversation_id,
            user_id: &walk.user_id.to_string(),
            role: "user",
            content: text,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web"),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await?;
    Ok(message.id)
}

/// The executor of a chat turn in the walk's conversation answering the
/// athlete's stored message `message_id`, scoped the way the chat pipeline
/// scopes one.
fn chat_turn(walk: &MidWalk, message_id: &str) -> Arc<UniversalExecutor> {
    let turn = format!("walk-turn-{}", Uuid::new_v4());
    let ask = TurnAsk {
        turn_id: turn.clone(),
        user_message_id: Some(message_id.to_owned()),
        asked_privately: false,
    };
    TURN_ASK.sync_scope(Some(ask), || {
        Arc::new(
            UniversalExecutor::new(Arc::clone(&walk.executor.resources))
                .with_scopes(OAuthScope::self_grant())
                .with_conversation_id(walk.conversation_id.clone())
                .with_turn_token(turn),
        )
    })
}

/// The reason a chat turn's save the walk refused was answered with: in band,
/// not run, and stamped as a refusal the conversation's state caused, so its
/// row never replays into a later turn as a fact (carnet#2041).
fn walk_refusal(refused: &UniversalResponse) -> String {
    assert!(
        !refused.success,
        "the walk holds the save, got: {:?}",
        refused.result
    );
    assert!(
        state_block(refused),
        "a walk's refusal is stamped as one the conversation's state caused, got: {:?}",
        refused.metadata
    );
    refused.error.clone().unwrap_or_default()
}

/// `full_plan_payload` with `end_walk: true`.
fn plan_ending_the_walk() -> Value {
    let mut payload = full_plan_payload();
    payload["end_walk"] = json!(true);
    payload
}

/// The walk's conversation column as stored now.
async fn walk_column(walk: &MidWalk) -> Result<Option<String>> {
    Ok(walk
        .executor
        .resources
        .repos()
        .chat
        .get_conversation(
            &walk.conversation_id,
            &walk.user_id.to_string(),
            walk.tenant,
        )
        .await?
        .expect("the walk's conversation")
        .onboarding_state)
}

/// Whether the athlete has a live plan.
async fn has_plan(walk: &MidWalk) -> Result<bool> {
    Ok(walk
        .executor
        .resources
        .repos()
        .training_plans
        .get_active_plan(&walk.tenant_id, &walk.user_id.to_string())
        .await?
        .is_some())
}

/// A conversation mid guided pillar walk refuses `save_training_plan` on the
/// athlete's turn, and asks the agent to put the question to them.
///
/// Every surface advertises the tool during a walk, so the cached prompt prefix
/// survives the walk starting and ending (carnet#1256). This refusal is what
/// keeps an interview from writing a plan nobody asked for (the 2026-07-24
/// derail): no plan is written, the walk records the message it asked on, and
/// the same call succeeds once the walk ends.
#[tokio::test]
async fn save_refuses_while_the_conversation_is_mid_profile_walk() -> Result<()> {
    let walk = mid_walk(&OnboardingState::start(
        Timestamp::now().to_rfc3339(),
        GuidedFlow::Pillars,
    ))
    .await?;
    let asked = athlete_says(&walk, "Can you build me a plan for Big Red?").await?;
    let turn = chat_turn(&walk, &asked);

    let refused = turn
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            walk.user_id,
            Some(&walk.tenant_id),
        ))
        .await
        .expect("a chat turn's walk refusal is answered in band");
    let error = walk_refusal(&refused);
    assert!(
        error.contains("profile walk")
            && error.contains("Ask them whether to stop the walk and save this plan now")
            && error.contains("end_walk: true"),
        "refusal must tell the model why and how the athlete confirms, got: {error}"
    );
    assert!(
        !has_plan(&walk).await?,
        "the refused save must not have written a plan"
    );

    // The refusal remembers it asked, and on which message: what a later
    // `end_walk` is measured against.
    let column = walk_column(&walk).await?;
    let state = OnboardingState::from_column(column.as_deref())
        .expect("a refused save leaves the walk running");
    assert_eq!(
        state.save_confirmation_asked_on.as_deref(),
        Some(asked.as_str()),
        "the refusal must record the athlete message it asked on"
    );
    assert_eq!(
        state.flow,
        GuidedFlow::Pillars,
        "the walk itself is unchanged"
    );

    // Walk over → the identical call goes through.
    walk.executor
        .resources
        .repos()
        .chat
        .set_conversation_onboarding_state(&walk.conversation_id, None, walk.tenant)
        .await?;
    let saved = turn
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            walk.user_id,
            Some(&walk.tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "save must succeed once the walk is over, got: {:?}",
        saved.result
    );
    assert_eq!(
        saved.result.expect("result")["goal_race"],
        "Big Red on 2026-08-08"
    );
    Ok(())
}

/// `end_walk` is the athlete's agreement, and only a later message of theirs
/// can carry it: not the turn the save was refused on, and not a walk the
/// agent never asked about.
#[tokio::test]
async fn end_walk_on_the_turn_it_was_refused_stops_nothing() -> Result<()> {
    let walk = mid_walk(&OnboardingState::start(
        Timestamp::now().to_rfc3339(),
        GuidedFlow::Pillars,
    ))
    .await?;
    let asked = athlete_says(&walk, "Build me a plan for Big Red").await?;
    let turn = chat_turn(&walk, &asked);

    // Unasked: the walk never put the question, so the flag counts for nothing
    // and this call is the one that asks.
    let unasked = walk_refusal(
        &turn
            .execute_tool(make_request(
                "save_training_plan",
                plan_ending_the_walk(),
                walk.user_id,
                Some(&walk.tenant_id),
            ))
            .await
            .expect("end_walk on a walk that never asked is answered in band"),
    );
    assert!(
        unasked.contains("Ask them whether to stop the walk"),
        "an unasked end_walk is answered with the question to put, got: {unasked}"
    );

    // Same turn, now asked: the agent cannot confirm for the athlete.
    let same_turn = walk_refusal(
        &turn
            .execute_tool(make_request(
                "save_training_plan",
                plan_ending_the_walk(),
                walk.user_id,
                Some(&walk.tenant_id),
            ))
            .await
            .expect("end_walk on the turn the save was refused is answered in band"),
    );
    assert!(
        same_turn.contains("Only if they agree in their next message"),
        "the refusal must send the agent back to the athlete, got: {same_turn}"
    );

    assert!(!has_plan(&walk).await?, "no plan is written into the walk");
    let column = walk_column(&walk).await?;
    let state =
        OnboardingState::from_column(column.as_deref()).expect("the walk must still be running");
    assert_eq!(
        state.save_confirmation_asked_on.as_deref(),
        Some(asked.as_str()),
        "the walk still waits for the athlete's answer to the question on this message"
    );
    Ok(())
}

/// The athlete agrees in their next message: `end_walk` stops the walk the way
/// every walk ends — retired, never cleared, keeping what it parked for its end
/// (carnet#1938), its profile window closed — and the plan saves.
#[tokio::test]
async fn end_walk_on_the_athletes_next_message_retires_the_walk_and_saves() -> Result<()> {
    let started_at = Timestamp::now().to_rfc3339();
    let walk = mid_walk(
        &OnboardingState::start(started_at.clone(), GuidedFlow::Calibration)
            .with_parked_request("a look at Saturday's ride"),
    )
    .await?;
    let repos = walk.executor.resources.repos();
    repos
        .profiles
        .upsert_profile(
            walk.user_id,
            GuidedWindow::record_start(None, GuidedFlow::Calibration, &started_at),
        )
        .await?;

    let asked = athlete_says(&walk, "Build me a plan for Big Red").await?;
    walk_refusal(
        &chat_turn(&walk, &asked)
            .execute_tool(make_request(
                "save_training_plan",
                full_plan_payload(),
                walk.user_id,
                Some(&walk.tenant_id),
            ))
            .await
            .expect("the first save, which asks to stop the walk, is answered in band"),
    );

    let agreed = athlete_says(&walk, "Yes, stop the questions and save it").await?;
    let saved = chat_turn(&walk, &agreed)
        .execute_tool(make_request(
            "save_training_plan",
            plan_ending_the_walk(),
            walk.user_id,
            Some(&walk.tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "the athlete agreed in their next message: the plan saves, got: {:?}",
        saved.result
    );
    assert_eq!(
        saved.result.expect("result")["goal_race"],
        "Big Red on 2026-08-08"
    );
    assert!(
        has_plan(&walk).await?,
        "the plan is the athlete's live plan"
    );

    let column = walk_column(&walk).await?;
    assert!(
        OnboardingState::from_column(column.as_deref()).is_none(),
        "the walk no longer owns the conversation, got: {column:?}"
    );
    assert_eq!(
        OnboardingState::retired_flow(column.as_deref()),
        Some(GuidedFlow::Calibration),
        "the walk is retired, never cleared, got: {column:?}"
    );
    assert!(
        OnboardingState::just_completed(column.as_deref(), Timestamp::now()),
        "the retired marker releases the next turn from the walk's rules"
    );
    assert_eq!(
        OnboardingState::retired_parked(column.as_deref()),
        ["a look at Saturday's ride"],
        "the request the walk parked is still owed at its end"
    );
    assert_eq!(
        OnboardingState::retired_end(column.as_deref()),
        Some(WalkEnd::StoppedForPlanSave),
        "bug: the retired marker reads as a walk that ran out of questions, so the next turn \
         is told its wrap-up's request is still owed and saves the plan again, got: {column:?}"
    );

    let profile = repos.profiles.get_profile(walk.user_id).await?;
    let window = GuidedWindow::last(profile.as_ref(), GuidedFlow::Calibration)
        .expect("the calibration window was opened");
    assert!(
        window.completed_at.is_some(),
        "stopping the walk closes its profile window, got: {profile:?}"
    );
    Ok(())
}

/// An athlete whose walk sits in a thread `/reset` archived: archiving leaves
/// the walk on the row.
async fn walk_left_in_an_archived_thread() -> Result<MidWalk> {
    let walk = mid_walk(&OnboardingState::start(
        Timestamp::now().to_rfc3339(),
        GuidedFlow::Pillars,
    ))
    .await?;
    let archived = walk
        .executor
        .resources
        .repos()
        .chat
        .archive_conversation(
            &walk.conversation_id,
            &walk.user_id.to_string(),
            walk.tenant,
        )
        .await?;
    assert!(archived, "fixture: the walk's thread is archived");
    assert!(
        OnboardingState::from_column(walk_column(&walk).await?.as_deref()).is_some(),
        "fixture: archiving leaves the walk on the row, as /reset does"
    );
    Ok(walk)
}

/// A walk left in an archived thread holds nothing over `/mcp`, whose call
/// has no conversation in scope and scans the athlete's conversations.
#[tokio::test]
async fn a_walk_in_an_archived_thread_never_refuses_a_mcp_save() -> Result<()> {
    let walk = walk_left_in_an_archived_thread().await?;
    let saved = walk
        .executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            walk.user_id,
            Some(&walk.tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "an archived walk must not refuse a /mcp save, got: {:?}",
        saved.error
    );
    assert!(has_plan(&walk).await?, "the plan is saved");
    Ok(())
}

/// A walk left in an archived thread holds nothing over a chat turn in the
/// thread that replaced it.
#[tokio::test]
async fn a_walk_in_an_archived_thread_never_refuses_a_chat_save() -> Result<()> {
    let walk = walk_left_in_an_archived_thread().await?;
    let next = walk
        .executor
        .resources
        .repos()
        .chat
        .create_conversation(
            &walk.user_id.to_string(),
            walk.tenant,
            "after reset",
            "gemini-2.0-flash",
            None,
            None,
        )
        .await?;
    let in_next = MidWalk {
        executor: Arc::clone(&walk.executor),
        user_id: walk.user_id,
        tenant_id: walk.tenant_id.clone(),
        tenant: walk.tenant,
        conversation_id: next.id,
    };
    let asked = athlete_says(&in_next, "Build me a plan for Big Red").await?;
    let saved = chat_turn(&in_next, &asked)
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            walk.user_id,
            Some(&walk.tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "an archived walk must not refuse a chat save, got: {:?}",
        saved.error
    );
    assert!(has_plan(&walk).await?, "the plan is saved");
    Ok(())
}

/// The exact payload the agent emitted on 2026-07-28 (conversation
/// 043fdd88…): `goal_race` as free text, no `blocks`, and weeks keyed by
/// `week_label` / `day` / `session`. Every field name is invented, because the
/// text tool catalog rendered only `outline (object)` / `weeks (array)` and
/// never showed the nested schema.
fn freeform_payload_from_the_2026_07_28_failure() -> Value {
    json!({
        "outline": {
            "goal_race": "Big Red (140km gravel, 1800m D+) le 8 août",
            "strategy": "Remontée de forme vélo montagne/gravel + trail"
        },
        "weeks": [{
            "week_label": "Semaine 1 (jusqu'au 4 août)",
            "days": [
                {"day": "Lundi", "session": "Vélo Z1 45min facile"},
                {"day": "Mardi", "session": "Sub-seuil 3x10min @85-90% FTP"}
            ]
        }]
    })
}

#[tokio::test]
async fn freeform_shape_is_rejected_with_the_real_shape_attached() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    // The rejection has to teach the shape, not just name the failure: the
    // tool loop runs another LLM turn on the error, so the field names the
    // model got wrong must be in the message for a retry to land. Both halves
    // were wrong here, so both skeletons must come back in the one reply.
    let message = outcome_text(
        &executor,
        make_request(
            "save_training_plan",
            freeform_payload_from_the_2026_07_28_failure(),
            user_id,
            Some(&tenant_id),
        ),
    )
    .await;
    for field in [
        "goal_race",
        "discipline",
        "priority",
        "week_start",
        "sport",
        "workout",
    ] {
        assert!(
            message.contains(field),
            "rejection must name `{field}` so the retry can fix it: {message}"
        );
    }
    // Format hints ride along on the leaves — a bare field name is not enough
    // to know a date is wanted where a French week label was sent.
    assert!(
        message.contains("YYYY-MM-DD"),
        "rejection must carry the date format: {message}"
    );

    // Nothing was written — a rejected shape must not leave a half-plan.
    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        get.result.expect("get result")["plan"].is_null(),
        "a rejected payload must persist nothing"
    );
    Ok(())
}

/// Text of a tool outcome, however the executor surfaces it — a transport-level
/// `Err` or an `Ok` carrying `success: false`.
async fn outcome_text(executor: &UniversalToolExecutor, request: UniversalRequest) -> String {
    match executor.execute_tool(request).await {
        Err(e) => e.to_string(),
        Ok(response) => format!("{:?}{:?}", response.error, response.result),
    }
}

#[tokio::test]
async fn outline_without_blocks_saves_and_reads_back() -> Result<()> {
    // Phil's real case: "two weeks to Big Red, hold form then taper" has no
    // mesocycle structure. Requiring at least one block made such a plan
    // unsaveable until the agent invented one.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                "outline": {
                    "goal_race": {
                        "name": "Big Red",
                        "date": "2026-08-08",
                        "discipline": "gravel",
                        "priority": "A"
                    },
                    "strategy": "Remise en forme gravel/MTB + trail, densité modérée-forte, pas de focus perf"
                },
                "weeks": [{
                    "week_start": "2026-08-03",
                    "focus": "décharge avant Big Red",
                    "days": [
                        {"date": "2026-08-04", "sport": "gravel", "workout": "sub-seuil 2x8min", "duration_min": 60, "intensity": "2x8min @ 85% FTP"},
                        {"date": "2026-08-07", "sport": "rest", "workout": "repos complet, veille de course"}
                    ]
                }]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "a blockless outline must save: {:?}",
        saved.error
    );

    let fetched = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?
        .result
        .expect("get result");
    assert_eq!(fetched["plan"]["goal_race"]["name"], "Big Red");
    assert_eq!(
        fetched["plan"]["phases"].as_array().map(Vec::len),
        Some(0),
        "no blocks were sent, so none are stored"
    );
    // The prescription itself survived — the point of saving at all.
    assert_eq!(
        fetched["weeks"][0]["days"][0]["intensity"],
        "2x8min @ 85% FTP"
    );
    assert_eq!(fetched["weeks"][0]["days"][1]["sport"], "rest");
    Ok(())
}

/// Write one agent-agnostic `target race` Goal fact directly, the way an
/// earlier save (or a `/pillars` walk) leaves one behind.
async fn seed_agnostic_goal_fact(
    executor: &UniversalToolExecutor,
    tenant: TenantId,
    user_id: Uuid,
    object: &str,
) -> Result<String> {
    let fact = executor
        .resources
        .repos()
        .memory
        .upsert_user_fact(&UpsertUserFactParams {
            tenant_id: tenant,
            user_id: &user_id.to_string(),
            agent_id: None,
            scope: MemoryScope::User,
            kind: FactKind::Goal,
            pillar: Some(Pillar::TrainingAndMovement),
            predicate_code: PredicateCode::TargetRace,
            object,
            confidence: 0.95,
            source: FactSource::Coach,
            valid_until: None,
            source_msg_id: None,
            transport_policy: TransportPolicy::AnyTransport,
            ai_consent_sources: &[],
        })
        .await?;
    Ok(fact.id)
}

#[tokio::test]
async fn goal_convergence_retires_leftovers_even_when_the_goal_is_unchanged() -> Result<()> {
    // F10: the goal fact is written before the plan bundle (the plan row stores
    // its id) and the facts it replaces are erased only after the bundle
    // commits — so a bundle that fails leaves an extra agnostic goal fact
    // behind. The next save has to converge anyway, including the case where
    // the athlete's goal did not change and the matching fact already exists.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let tenant = TenantId::from_uuid(Uuid::parse_str(&tenant_id)?);

    // The fact this payload's goal race converges on, already stored…
    let matching = seed_agnostic_goal_fact(
        &executor,
        tenant,
        user_id,
        "Big Red (gravel) on 2026-08-08 — priority A",
    )
    .await?;
    // …alongside the goal it replaced, which an interrupted save left behind.
    let leftover = seed_agnostic_goal_fact(
        &executor,
        tenant,
        user_id,
        "Spring Classic (road) on 2026-04-11 — priority A",
    )
    .await?;

    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "save failed: {:?}", save.error);
    assert_eq!(
        save.result.expect("result")["goal_fact_id"].as_str(),
        Some(matching.as_str()),
        "an unchanged goal must reuse the fact already stored"
    );

    let facts = agnostic_goal_facts(&executor, &tenant_id, user_id).await?;
    assert_eq!(
        facts.len(),
        1,
        "the superseded goal fact must be retired, got {facts:?}"
    );
    assert_eq!(facts[0].0, matching, "the linked fact is the surviving one");
    assert!(
        !facts.iter().any(|(id, _)| id == &leftover),
        "the replaced goal fact must not survive convergence: {facts:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_goal_fact_ranked_below_the_list_cap_is_still_the_athletes_own() -> Result<()> {
    // F22: ownership of an LLM-supplied goal_fact_id used to be decided by
    // listing the athlete's Goal facts and scanning. An athlete with more Goal
    // facts than the cap had legitimate ids below the cut read as foreign,
    // dropped, and silently replaced by a freshly minted fact. The check is a
    // point lookup, so rank cannot decide ownership.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let tenant = TenantId::from_uuid(Uuid::parse_str(&tenant_id)?);

    // The athlete's real goal fact, written first so every later fact outranks
    // it in the newest-first ordering the list read uses.
    let owned = seed_agnostic_goal_fact(
        &executor,
        tenant,
        user_id,
        "Big Red (gravel) on 2026-08-08 — priority A",
    )
    .await?;
    for i in 0..520 {
        executor
            .resources
            .repos()
            .memory
            .upsert_user_fact(&UpsertUserFactParams {
                tenant_id: tenant,
                user_id: &user_id.to_string(),
                agent_id: None,
                scope: MemoryScope::User,
                kind: FactKind::Goal,
                pillar: Some(Pillar::TrainingAndMovement),
                predicate_code: PredicateCode::WorkingToward,
                object: &format!("hit checkpoint {i}"),
                confidence: 0.8,
                source: FactSource::Conversation,
                valid_until: None,
                source_msg_id: None,
                transport_policy: TransportPolicy::AnyTransport,
                ai_consent_sources: &[],
            })
            .await?;
    }

    let mut payload = full_plan_payload();
    payload["goal_fact_id"] = json!(owned);
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(save.success, "save failed: {:?}", save.error);
    assert_eq!(
        save.result.expect("result")["goal_fact_id"].as_str(),
        Some(owned.as_str()),
        "the athlete's own goal fact must be linked, not replaced"
    );

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert_eq!(
        get.result.expect("result")["plan"]["goal_fact_id"].as_str(),
        Some(owned.as_str()),
        "the stored plan must carry the supplied fact id"
    );
    Ok(())
}

/// Six one-hour rides inside the six-week snapshot window: a baseline of
/// exactly one hour a week, so a planned week's verdict is arithmetic rather
/// than a guess.
async fn seed_one_hour_per_week_baseline(
    executor: &UniversalToolExecutor,
    tenant_id: &str,
    user_id: Uuid,
) -> Result<()> {
    let tenant = TenantId::from_uuid(Uuid::parse_str(tenant_id)?);
    let rides: Vec<Activity> = (0..6)
        .map(|i| {
            ActivityBuilder::new(
                format!("baseline-{i}"),
                format!("baseline ride {i}"),
                SportType::Ride,
                Timestamp::now() - Elapsed::days(2 + i * 7),
                3_600,
                "strava",
            )
            .build()
        })
        .collect();
    executor
        .resources
        .repos()
        .activity_cache
        .upsert_activities(user_id, &tenant, "strava", &rides)
        .await?;
    Ok(())
}

/// An outline plus two weeks sent NEWEST FIRST: a five-hour week ahead of the
/// one-hour week the athlete actually starts on.
fn plan_with_the_heavy_week_first() -> Value {
    json!({
        "agent_id": "endurance-coach",
        "outline": {
            "goal_race": {
                "name": "Big Red",
                "date": "2026-08-08",
                "discipline": "gravel",
                "priority": "A"
            },
            "strategy": "ease back in, then one big week before the taper"
        },
        "weeks": [
            {
                "week_start": "2026-07-20",
                "focus": "big week",
                "days": [
                    {"date": "2026-07-21", "sport": "gravel", "workout": "long endurance", "duration_min": 300, "intensity": "Z2"}
                ]
            },
            {
                "week_start": "2026-07-13",
                "focus": "ease back in",
                "days": [
                    {"date": "2026-07-14", "sport": "gravel", "workout": "easy hour", "duration_min": 60, "intensity": "Z2"}
                ]
            }
        ]
    })
}

/// The `notify` events a captured run emitted for `event`.
fn notify_events<'a>(events: &'a [CapturedEvent], event: &str) -> Vec<&'a CapturedEvent> {
    events
        .iter()
        .filter(|e| e.field("event").is_some_and(|v| v.contains(event)))
        .collect()
}

#[tokio::test]
async fn the_ramp_check_grades_the_earliest_week_not_the_first_in_the_payload() -> Result<()> {
    // F12: the check used to measure `weeks[0]`, the first element of the
    // payload array. Nothing sorts the weeks and the schema documents
    // single-week adjustment saves, so a plan sent newest-first was graded on
    // an arbitrary mid-plan week — here it would warn "planned opening week
    // exceeds recent weekly load" about a week five weeks in, while the week
    // the athlete actually starts on matches their baseline exactly.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    seed_one_hour_per_week_baseline(&executor, &tenant_id, user_id).await?;

    let (events, guard) = log_capture::capture_events();
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            plan_with_the_heavy_week_first(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);

    assert!(save.success, "save failed: {:?}", save.error);
    assert!(
        notify_events(&captured, "training_plan.ramp_warning").is_empty(),
        "the opening week matches the baseline — no warning is owed: {captured:?}"
    );
    let checked = notify_events(&captured, "training_plan.ramp_checked");
    assert_eq!(
        checked.len(),
        1,
        "exactly one ramp verdict per save: {captured:?}"
    );
    let planned = checked[0].field("planned_hours").unwrap_or_default();
    assert!(
        planned.contains("1.0"),
        "the earliest week (1.0 h) must be the one measured, got {planned}"
    );
    assert_eq!(
        checked[0].field("baseline_hours"),
        Some("<3"),
        "the seeded one-hour baseline is the comparison, reported as its band \
         and never as the athlete's exact weekly hours: {captured:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_week_only_adjustment_is_not_graded_as_an_opening_week() -> Result<()> {
    // F12: a save with no outline adjusts one week of a plan whose opening week
    // was measured when it was created. Grading it as an opening week reports a
    // ramp the athlete was never asked to make — a big mid-plan week is the
    // point of a big mid-plan week.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    seed_one_hour_per_week_baseline(&executor, &tenant_id, user_id).await?;

    executor
        .execute_tool(make_request(
            "save_training_plan",
            plan_with_the_heavy_week_first(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;

    let (events, guard) = log_capture::capture_events();
    let adjust = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                "weeks": [{
                    "week_start": "2026-07-20",
                    "focus": "big week",
                    "adjustment_reason": "feeling strong — keeping the volume",
                    "days": [
                        {"date": "2026-07-21", "sport": "gravel", "workout": "long endurance", "duration_min": 300, "intensity": "Z2"},
                        {"date": "2026-07-23", "sport": "mtb", "workout": "long endurance", "duration_min": 300, "intensity": "Z2"}
                    ]
                }]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);

    assert!(adjust.success, "adjust failed: {:?}", adjust.error);
    let result = adjust.result.expect("adjust result");
    assert_eq!(result["weeks_saved"], 1);
    assert_eq!(result["weeks"][0]["superseded"], true);
    for verdict in [
        "training_plan.ramp_warning",
        "training_plan.ramp_checked",
        "training_plan.ramp_unmeasurable",
    ] {
        assert!(
            notify_events(&captured, verdict).is_empty(),
            "a week-only adjustment must emit no {verdict}: {captured:?}"
        );
    }

    // The adjustment itself still landed.
    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    let weeks = fetched["weeks"].as_array().expect("weeks");
    assert_eq!(weeks.len(), 2, "still one active row per week");
    assert_eq!(weeks[1]["days"][1]["duration_min"], 300);
    assert_eq!(weeks[0]["focus"], "ease back in", "week 1 untouched");
    Ok(())
}

#[tokio::test]
async fn a_date_outside_the_calendar_domain_is_rejected_with_no_write() -> Result<()> {
    // F17: a plan is re-rendered into the system prompt for the rest of the
    // athlete's chat history, so every date the payload carries is bounded at
    // save time. "+262142-12-31" lies past the years the date types hold and
    // must still be refused for its year, as "0999-08-08" is.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    for (pointer, value) in [
        ("/outline/goal_race/date", "+262142-12-31"),
        ("/outline/phases/0/start", "+262142-01-05"),
        ("/weeks/0/week_start", "+262142-07-13"),
        ("/weeks/0/days/0/date", "+262142-07-13"),
        ("/outline/goal_race/date", "0999-08-08"),
        // Year 9999 holds weeks that cannot be closed inside the calendar.
        ("/weeks/0/week_start", "9999-12-27"),
    ] {
        let mut payload = full_plan_payload();
        *payload
            .pointer_mut(pointer)
            .unwrap_or_else(|| panic!("{pointer} exists in the fixture")) = json!(value);
        let message = outcome_text(
            &executor,
            make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
        )
        .await;
        assert!(
            message.contains("is outside 1000-9998"),
            "the rejection of {pointer} must name the calendar bound it broke, \
             not a shape it satisfies: {message}"
        );
        assert!(
            message.contains(value),
            "the rejection of {pointer} must name the offending date: {message}"
        );

        let get = executor
            .execute_tool(make_request(
                "get_training_plan",
                json!({"agent_id": "endurance-coach", "all_weeks": true}),
                user_id,
                Some(&tenant_id),
            ))
            .await?;
        assert!(
            get.result.expect("get result")["plan"].is_null(),
            "a plan carrying an out-of-range {pointer} must persist nothing"
        );
    }
    Ok(())
}

/// The latest week the save path accepts reaches the prompt. Its start,
/// `9998-12-31`, is the last day of the last plan year, and the week closes on
/// `9999-01-06`, inside the calendar. Were year 9999 accepted, a week starting
/// after `9999-12-25` would save and then be silently skipped by every render.
#[tokio::test]
async fn the_latest_accepted_week_is_saved_and_rendered() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let payload = json!({
        "agent_id": "endurance-coach",
        "outline": {
            "goal_race": {
                "name": "Last Light",
                "date": "9998-12-31",
                "discipline": "gravel",
                "priority": "A"
            },
            "strategy": "one week at the far edge of the plan calendar",
            "phases": [
                {"kind": "taper", "start": "9998-12-31", "weeks": 1, "intent": "edge of the plan years"}
            ]
        },
        "weeks": [{
            "week_start": "9998-12-31",
            "focus": "the last plan week",
            "days": [
                {"date": "9998-12-31", "sport": "gravel", "workout": "edge-of-calendar ride", "duration_min": 60, "intensity": "Z2"}
            ]
        }]
    });
    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "the latest week must save: {:?}",
        saved.error
    );

    // Read back as the chat pipeline reads it, and render as it renders.
    let plans = executor.resources.repos().training_plans.clone();
    let plan = plans
        .get_active_plan(&tenant_id, &user_id.to_string())
        .await?
        .expect("an active plan");
    let weeks = plans
        .list_plan_weeks(&tenant_id, &user_id.to_string(), &plan.id, false)
        .await?;
    assert_eq!(weeks.len(), 1, "the week is stored");
    let block = render_training_plan_block(
        &plan,
        &weeks,
        CivilDate::from_ymd(9998, 12, 31)?,
        &PackagedCatalogue::catalogue_only(&TrainingCatalogueRegistry::new()),
        &FuelingDisclosure::Shown,
    )
    .expect("an active plan renders a block");
    assert!(
        block.contains("This week (starting 9998-12-31) — focus: the last plan week"),
        "the latest accepted week must render, not be skipped: {block}"
    );
    assert!(
        block.contains("9998-12-31") && block.contains("edge-of-calendar ride"),
        "its day must render: {block}"
    );
    Ok(())
}

#[tokio::test]
async fn a_hallucinated_week_count_is_rejected_with_no_write() -> Result<()> {
    // F25: every other collection in the payload is capped. An unbounded weeks
    // array turns one hallucinated call into thousands of statements in a
    // single transaction, and a plan that is re-rendered into every later
    // prompt.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut week_start = CivilDate::from_ymd(2026, 7, 13).expect("valid date");
    let mut weeks = Vec::new();
    for _ in 0..105 {
        weeks.push(json!({
            "week_start": week_start.to_string(),
            "focus": "endurance",
            "days": [{
                "date": week_start.to_string(),
                "sport": "gravel",
                "workout": "endurance",
                "duration_min": 90,
                "intensity": "Z2"
            }]
        }));
        week_start += Elapsed::days(7);
    }
    let mut payload = full_plan_payload();
    payload["weeks"] = Value::Array(weeks);

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("too many weeks"),
        "the rejection must say the week count is the problem: {message}"
    );

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        get.result.expect("get result")["plan"].is_null(),
        "an over-long weeks array must persist nothing"
    );
    Ok(())
}

#[tokio::test]
async fn save_refuses_mid_walk_even_with_no_conversation_in_scope() -> Result<()> {
    // F27: the withhold used to key on the conversation the chat pipeline puts
    // in a task-local. A `tools/call` arriving on the `/mcp` endpoint has none,
    // so the guard was skipped there and a plan could be written mid-interview
    // — on the very surface the server-side refusal exists to cover. The flow
    // is resolved from the athlete when no conversation is in scope.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let tenant = TenantId::from_uuid(Uuid::parse_str(&tenant_id)?);
    let repos = executor.resources.repos();

    let conversation = repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            "profile walk",
            "gemini-2.0-flash",
            None,
            None,
        )
        .await?;
    repos
        .chat
        .set_conversation_onboarding_state(
            &conversation.id,
            Some(&OnboardingState::start_now_column(GuidedFlow::Pillars)),
            tenant,
        )
        .await?;

    // No conversation id in scope — the MCP-direct shape.
    let refused = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await;
    let error = refused
        .expect_err("an MCP-direct save must be refused during the walk")
        .to_string();
    assert!(
        error.contains("profile walk") && !error.contains("end_walk"),
        "refusal must tell the model why, and offer no way to stop the walk over MCP, \
         got: {error}"
    );
    // The payload names its agent, and with no conversation in scope that
    // argument is the slug the plan would be saved under — so that is the slug
    // the "nothing was written" check has to look at.
    assert!(
        repos
            .training_plans
            .get_active_plan(&tenant_id, &user_id.to_string(),)
            .await?
            .is_none(),
        "the refused save must not have written a plan"
    );

    // An MCP client never stops an athlete's chat walk, not even one whose
    // chat already asked the athlete to stop it.
    let asked_in_chat = OnboardingState::start(Timestamp::now().to_rfc3339(), GuidedFlow::Pillars)
        .with_save_confirmation_asked(Uuid::new_v4().to_string())
        .to_column()?;
    repos
        .chat
        .set_conversation_onboarding_state(&conversation.id, Some(&asked_in_chat), tenant)
        .await?;
    let mut ending = full_plan_payload();
    ending["end_walk"] = json!(true);
    let end_over_mcp = executor
        .execute_tool(make_request(
            "save_training_plan",
            ending,
            user_id,
            Some(&tenant_id),
        ))
        .await
        .expect_err("end_walk over MCP must be refused with the save")
        .to_string();
    assert!(
        end_over_mcp.contains("profile walk"),
        "end_walk over MCP is refused as the save is, got: {end_over_mcp}"
    );
    let still = repos
        .chat
        .get_conversation(&conversation.id, &user_id.to_string(), tenant)
        .await?
        .expect("the walk's conversation")
        .onboarding_state;
    assert_eq!(
        still.as_deref(),
        Some(asked_in_chat.as_str()),
        "end_walk over MCP must leave the athlete's walk exactly as it was"
    );
    assert!(
        repos
            .training_plans
            .get_active_plan(&tenant_id, &user_id.to_string())
            .await?
            .is_none(),
        "end_walk over MCP must not have written a plan"
    );

    // A finished interview is not an active one: the marker the release
    // directive leaves behind must not keep refusing saves.
    repos
        .chat
        .set_conversation_onboarding_state(
            &conversation.id,
            Some(
                &OnboardingState::start(Timestamp::now().to_rfc3339(), GuidedFlow::Pillars)
                    .completed(Timestamp::now().to_rfc3339())
                    .to_column()?,
            ),
            tenant,
        )
        .await?;
    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            full_plan_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        saved.success,
        "a completed interview must not withhold the tool, got: {:?}",
        saved.error
    );
    assert_eq!(
        saved.result.expect("result")["goal_race"],
        "Big Red on 2026-08-08"
    );
    Ok(())
}

#[tokio::test]
async fn advertised_schema_is_the_schema_the_tool_accepts() -> Result<()> {
    // The invariant nobody was testing: every field name save_training_plan
    // advertises is a field its deserializer knows, and every field the
    // deserializer requires is advertised. Fill the published schema in and
    // serde must never answer "missing field" or "unknown field".
    //
    // Scoped to field *names* on purpose. The generated values are generic
    // placeholders, so a value-level complaint (a `priority` of "placeholder"
    // is not one of A/B/C) is expected and is not schema drift; a name-level
    // complaint always is. Renaming a payload field without updating the
    // schema — the drift that would silently recreate this whole outage —
    // reds this test.
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let schema = SaveTrainingPlanTool.definition().input_schema;
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .expect("advertised properties");
    let payload = json!({
        "outline": filled_from_schema(props.get("outline").expect("outline advertised")),
        "weeks": filled_from_schema(props.get("weeks").expect("weeks advertised")),
    });

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    for drift in ["missing field", "unknown field"] {
        assert!(
            !message.contains(drift),
            "advertised schema and payload struct disagree on field names ({drift}): {message}"
        );
    }
    Ok(())
}

/// Build a value matching an advertised JSON-Schema node, so a test can fill
/// in the schema the tool publishes without hand-copying its field names.
fn filled_from_schema(node: &Value) -> Value {
    match node.get("type").and_then(Value::as_str) {
        Some("object") => {
            let mut map = serde_json::Map::new();
            if let Some(props) = node.get("properties").and_then(Value::as_object) {
                for (name, child) in props {
                    map.insert(name.clone(), filled_from_schema(child));
                }
            }
            Value::Object(map)
        }
        Some("array") => node
            .get("items")
            .map_or_else(|| json!([]), |item| json!([filled_from_schema(item)])),
        Some("integer") => json!(1),
        Some("number") => json!(1.0),
        Some("boolean") => json!(false),
        _ => json!("placeholder"),
    }
}

#[tokio::test]
async fn rendered_tool_catalog_exposes_the_nested_field_names() {
    // End-to-end guard on the 2026-07-28 root cause. On copilot_headless there
    // is no native function calling, so this catalog text is the ONLY schema
    // the model ever sees. It rendered `outline (object)` / `weeks (array)`
    // and stopped, hiding every inner field — 24 of 24 live saves rejected.
    let definition = SaveTrainingPlanTool.definition();
    let catalog = generate_tool_catalog(&[FunctionDeclaration::new(
        definition.name,
        definition.description,
        Some(definition.input_schema),
    )]);

    for field in [
        "week_start",
        "goal_race",
        "discipline",
        "priority",
        "sport",
        "workout",
        "duration_min",
        "intensity",
        "kind",
        "flavour",
        "phase_index",
        "template_slug",
        "steps",
        "label",
        "duration_seconds",
        "target_zone",
        "repeat",
        "distance_meters",
        "note",
    ] {
        assert!(
            catalog.contains(&format!("`{field}`")),
            "the model must see `{field}` in the catalog:\n{catalog}"
        );
    }
    // A step field sits at `weeks[].days[].steps[]` — three levels down, two
    // spaces of indent per level. embacle renders nested parameters to
    // `MAX_PARAM_DEPTH` (8 in 0.22); this is the depth the plan-day steps
    // need, and a later embacle that lowered the cap would fail here rather
    // than in a live save loop (2026-07-27).
    for field in ["label", "duration_seconds", "target_zone", "repeat"] {
        assert!(
            catalog.contains(&format!("      - `{field}`")),
            "step field `{field}` must render at depth 3:\n{catalog}"
        );
    }
    // The format hints that make those names fillable.
    assert!(catalog.contains("YYYY-MM-DD"), "catalog:\n{catalog}");
    assert!(
        catalog.contains(
            "prep | base | build | specialty | peak | taper | race | transition | recovery"
        ),
        "catalog:\n{catalog}"
    );
    // Arrays of objects announce themselves as such, and nesting is legible.
    assert!(catalog.contains("(array of object)"), "catalog:\n{catalog}");
    assert!(catalog.contains("  - `"), "catalog:\n{catalog}");
}

// ---------------------------------------------------------------------------
// Save telemetry — training_plan.saved and training_plan.coverage_gap
//
// Dates are derived from the clock, not hardcoded: coverage is judged against
// the athlete's today, so a fixed fixture would drift into (or out of) a gap
// and the assertions would silently start testing a different case.
// ---------------------------------------------------------------------------

/// `YYYY-MM-DD`, `offset` days from today.
fn day_offset(offset: i64) -> String {
    let today = Timestamp::now().utc_date();
    let d = if offset >= 0 {
        today + Elapsed::days(offset.abs())
    } else {
        today - Elapsed::days(offset.abs())
    };
    d.to_string()
}

/// One week of two real sessions starting `offset` days from today.
fn week_at(offset: i64, focus: &str) -> Value {
    json!({
        "week_start": day_offset(offset),
        "focus": focus,
        "days": [
            {"date": day_offset(offset), "sport": "rest", "workout": "off — legs up"},
            {"date": day_offset(offset + 1), "sport": "gravel", "workout": "tempo 3x8min", "duration_min": 60, "intensity": "Z3"}
        ]
    })
}

/// An outline whose single block starts at `block_offset` and runs `weeks`.
fn outline_with(block_offset: i64, weeks: u32) -> Value {
    json!({
        "goal_race": {
            "name": "Harricana",
            "date": day_offset(120),
            "discipline": "trail run",
            "priority": "A"
        },
        "strategy": "rebuild volume, then sharpen into the goal race",
        "phases": [
            {"kind": "build", "start": day_offset(block_offset), "weeks": weeks, "intent": "volume up", "target_hours": 9.0}
        ]
    })
}

/// Every committed write reports itself — including a weeks-only adjustment,
/// which emitted nothing at all before this existed because the ramp events are
/// gated on an outline being present. Two of one athlete's five successful
/// saves were invisible in Cloud Logging as a result.
#[tokio::test]
async fn every_save_reports_itself_including_a_weeks_only_adjustment() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    // Outline save: covers today and matches its block exactly.
    let (events, guard) = log_capture::capture_events();
    let first = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                "outline": outline_with(-2, 1),
                "weeks": [week_at(-2, "current week")]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);
    assert!(first.success, "outline save failed: {:?}", first.error);

    let saved = notify_events(&captured, "training_plan.saved");
    assert_eq!(saved.len(), 1, "one saved event per write: {captured:?}");
    assert_eq!(
        saved[0].field("has_outline"),
        Some("true"),
        "an outline save must say so: {captured:?}"
    );
    assert_eq!(
        saved[0].field("weeks_saved"),
        Some("1"),
        "weeks_saved must count the write: {captured:?}"
    );
    assert!(
        saved[0]
            .field("week_starts")
            .is_some_and(|w| w.contains(&day_offset(-2))),
        "week_starts must name the week written: {captured:?}"
    );

    // Weeks-only adjustment: the case that used to be silent.
    let (events2, guard2) = log_capture::capture_events();
    let second = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                "weeks": [week_at(5, "next week")]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured2 = events2.events();
    drop(guard2);
    assert!(second.success, "weeks-only save failed: {:?}", second.error);

    let saved2 = notify_events(&captured2, "training_plan.saved");
    assert_eq!(
        saved2.len(),
        1,
        "a weeks-only adjustment must report itself: {captured2:?}"
    );
    assert_eq!(
        saved2[0].field("has_outline"),
        Some("false"),
        "no outline in this payload: {captured2:?}"
    );
    assert!(
        saved2[0]
            .field("week_starts")
            .is_some_and(|w| w.contains(&day_offset(5))),
        "week_starts must name the adjusted week: {captured2:?}"
    );
    Ok(())
}

/// A plan the athlete was following that no longer reaches today — the state
/// that went unreported while a real athlete's build, peak and taper sat
/// stranded on a superseded plan. A week has already ended and the outline says
/// a block is running now, so the plan claims to be covering an athlete it is
/// not.
#[tokio::test]
async fn a_plan_that_stopped_covering_the_athlete_reports_an_uncovered_gap() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let (events, guard) = log_capture::capture_events();
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                // The block spans today; the weeks behind it do not — one ended
                // last week and the next has not started.
                "outline": outline_with(-14, 3),
                "weeks": [week_at(-14, "base"), week_at(7, "build")]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);
    assert!(save.success, "save failed: {:?}", save.error);

    let gaps = notify_events(&captured, "training_plan.coverage_gap");
    let kinds: Vec<&str> = gaps.iter().filter_map(|e| e.field("kind")).collect();
    assert!(
        kinds.contains(&"uncovered_today"),
        "a plan that was running and no longer reaches today is a hole: {captured:?}"
    );
    assert!(
        !kinds.contains(&"short_of_outline"),
        "the weeks outlast the block — the outline is not outrun: {captured:?}"
    );
    assert!(
        gaps[0]
            .field("last_week_start")
            .is_some_and(|w| w == day_offset(7)),
        "last_week_start must be the latest stored week: {captured:?}"
    );
    Ok(())
}

/// A plan written before it starts is not a gap. An agent who lays out next
/// week's schedule on a Wednesday, or saves an outline ahead of its weeks, has
/// produced a perfectly good plan — reporting those would fire the signal on
/// ordinary coaching and bury the case above.
#[tokio::test]
async fn a_plan_that_has_not_started_yet_reports_no_gap() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let (events, guard) = log_capture::capture_events();
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                // Block and weeks agree with each other; both start next week.
                "outline": outline_with(7, 2),
                "weeks": [week_at(7, "reintroduction"), week_at(14, "build")]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);
    assert!(save.success, "save failed: {:?}", save.error);

    let gaps = notify_events(&captured, "training_plan.coverage_gap");
    assert!(
        gaps.is_empty(),
        "a plan that starts next week has no gap to report: {captured:?}"
    );
    Ok(())
}

/// The outline promises phases the day-by-day weeks never reach — the shape
/// that left a real athlete's build, peak and taper with no sessions behind
/// them while `/plan` still advertised the phase.
#[tokio::test]
async fn weeks_that_stop_before_the_outline_ends_report_a_short_gap() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let (events, guard) = log_capture::capture_events();
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                // Four weeks of block, two weeks of actual sessions.
                "outline": outline_with(-2, 4),
                "weeks": [week_at(-2, "current week"), week_at(5, "next week")]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);
    assert!(save.success, "save failed: {:?}", save.error);

    let gaps = notify_events(&captured, "training_plan.coverage_gap");
    let kinds: Vec<&str> = gaps.iter().filter_map(|e| e.field("kind")).collect();
    assert!(
        kinds.contains(&"short_of_outline"),
        "a 4-week block behind 2 weeks of sessions is short: {captured:?}"
    );
    assert!(
        !kinds.contains(&"uncovered_today"),
        "today sits inside the first week — it is covered: {captured:?}"
    );
    Ok(())
}

/// The negative case that keeps the signal worth reading: a plan that covers
/// today and whose weeks reach the end of its outline reports nothing. Without
/// this, an off-by-one between a block's exclusive span and a week's inclusive
/// end would fire on every save and the event would be noise.
#[tokio::test]
async fn a_plan_that_covers_today_and_matches_its_outline_reports_no_gap() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let (events, guard) = log_capture::capture_events();
    let save = executor
        .execute_tool(make_request(
            "save_training_plan",
            json!({
                "agent_id": "endurance-coach",
                "outline": outline_with(-2, 1),
                "weeks": [week_at(-2, "current week")]
            }),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let captured = events.events();
    drop(guard);
    assert!(save.success, "save failed: {:?}", save.error);

    let gaps = notify_events(&captured, "training_plan.coverage_gap");
    assert!(
        gaps.is_empty(),
        "a plan covering today and reaching its block's last day owes no gap: {gaps:?}"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// The vision: flavour with provenance, season window, phase targets, and the
// week and day references that make template use measurable.
// ---------------------------------------------------------------------------

/// The full plan payload with the vision stated: an agent-chosen flavour, a
/// season window, a build phase carrying its targets, the first week naming
/// that phase, and a day built from a catalogue template with its values.
fn vision_payload() -> Value {
    let mut payload = full_plan_payload();
    payload["outline"]["flavour"] = json!({
        "id": "polarized-classic",
        "selected_by": "coach",
        "override_reason": "she thrives on two hard days and hates tempo"
    });
    payload["outline"]["season_start"] = json!("2026-07-13");
    payload["outline"]["season_end"] = json!("2026-08-09");
    payload["outline"]["phases"][0]["purpose"] = json!("Race-specific intensity on a held base.");
    payload["outline"]["phases"][0]["tid_target"] = json!({
        "z1": {"min": 0.75, "max": 0.85},
        "z2": {"min": 0.0, "max": 0.05},
        "z3": {"min": 0.15, "max": 0.20}
    });
    payload["outline"]["phases"][0]["hard_sessions_max"] = json!(2);
    payload["outline"]["phases"][0]["session_mix"] = json!({"vo2max_long": 2, "endurance": 4});
    payload["outline"]["phases"][0]["loading_pattern"] = json!("3:1");
    payload["outline"]["phases"][0]["volume_share_of_peak"] = json!({"min": 0.8, "max": 1.0});
    payload["weeks"][0]["phase_index"] = json!(0);
    payload["weeks"][0]["days"][1]["template_slug"] = json!("threshold_4x8");
    payload["weeks"][0]["days"][1]["template_params"] =
        json!({"reps": 4, "work_seconds": 480, "rest_seconds": 120});
    payload
}

#[tokio::test]
async fn a_vision_saves_with_its_flavour_and_reads_back() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            vision_payload(),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(saved.success, "save failed: {:?}", saved.error);

    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    let fetched = get.result.expect("get result");
    let plan = &fetched["plan"];
    assert_eq!(plan["flavour"]["id"], "polarized-classic");
    assert_eq!(
        plan["flavour"]["family"], "polarized",
        "family is copied from the catalogue, never trusted from the payload"
    );
    assert_eq!(plan["flavour"]["sequencing"], "linear");
    assert_eq!(plan["flavour"]["selected_by"], "coach");
    assert_eq!(
        plan["flavour"]["override_reason"],
        "she thrives on two hard days and hates tempo"
    );
    assert_eq!(plan["season_start"], "2026-07-13");
    assert_eq!(plan["season_end"], "2026-08-09");
    assert_eq!(plan["phases"][0]["kind"], "build");
    assert_eq!(
        plan["phases"][0]["purpose"],
        "Race-specific intensity on a held base."
    );
    let z3_max = plan["phases"][0]["tid_target"]["z3"]["max"]
        .as_f64()
        .unwrap_or_default();
    assert!(
        (z3_max - 0.2).abs() < 1e-6,
        "the share round-trips as a float: {z3_max}"
    );
    assert_eq!(plan["phases"][0]["hard_sessions_max"], 2);
    assert_eq!(plan["phases"][0]["session_mix"]["vo2max_long"], 2);
    assert_eq!(plan["phases"][0]["loading_pattern"], "3:1");
    assert_eq!(plan["phases"][1]["kind"], "taper");
    assert!(
        plan["phases"][1].get("tid_target").is_none(),
        "a phase stating no target stores none"
    );
    let weeks = fetched["weeks"].as_array().expect("weeks");
    assert_eq!(weeks[0]["phase_index"], 0);
    assert!(weeks[1].get("phase_index").is_none());
    assert_eq!(weeks[0]["days"][1]["template_slug"], "threshold_4x8");
    assert_eq!(weeks[0]["days"][1]["template_params"]["work_seconds"], 480);
    assert!(weeks[0]["days"][0].get("template_slug").is_none());
    Ok(())
}

#[tokio::test]
async fn an_unknown_flavour_is_refused_and_the_catalogue_is_named() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["outline"]["flavour"]["id"] = json!("keto-max");

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("flavour 'keto-max' is not in the training catalogue; one of:"),
        "got: {message}"
    );
    assert!(
        message.contains("polarized-classic") && message.contains("hvlit-foundation"),
        "the refusal names the catalogue's flavours: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_coach_choice_needs_its_reason() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["outline"]["flavour"] = json!({"id": "polarized-classic", "selected_by": "coach"});

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("flavour.override_reason is required when selected_by is coach"),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_rule_selection_carries_no_override_reason() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["outline"]["flavour"] = json!({
        "id": "polarized-classic",
        "selected_by": "rule",
        "override_reason": "because"
    });

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("flavour.override_reason is only for a coach or athlete choice"),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_week_cannot_name_a_phase_the_plan_lacks() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["weeks"][0]["phase_index"] = json!(5);

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("week 2026-07-13 names phase_index 5 but the plan has 2 phase(s)"),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_day_cannot_name_a_template_nobody_can_read() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["weeks"][0]["days"][1]["template_slug"] = json!("hill_repeats_9x9");

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains(
            "day 2026-07-14 session 1 names template 'hill_repeats_9x9', which is neither in \
             the catalogue nor among this athlete's saved sessions"
        ),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn a_rest_day_cannot_name_a_template() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["weeks"][0]["days"][0]["template_slug"] = json!("recovery_30min");

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message
            .contains("day 2026-07-13 session 1 is a rest day and names template recovery_30min"),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

#[tokio::test]
async fn an_infeasible_time_in_zone_target_is_refused() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let mut payload = vision_payload();
    payload["outline"]["phases"][0]["tid_target"] = json!({
        "z1": {"min": 0.7, "max": 0.8},
        "z2": {"min": 0.3, "max": 0.4},
        "z3": {"min": 0.2, "max": 0.3}
    });

    let message = outcome_text(
        &executor,
        make_request("save_training_plan", payload, user_id, Some(&tenant_id)),
    )
    .await;
    assert!(
        message.contains("phase.tid_target cannot be met: the three minimums sum to 1.2"),
        "got: {message}"
    );
    assert_no_plan(&executor, user_id, &tenant_id).await
}

// ---------------------------------------------------------------------------
// The race calendar across a re-save
// ---------------------------------------------------------------------------

/// Read the active plan's race names, in stored order.
///
/// Read from storage rather than through `get_training_plan`: the read tool
/// does not project the calendar, so it could not tell a carried list from a
/// dropped one.
async fn stored_race_names(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant_id: &str,
) -> Result<Vec<String>> {
    let plan = executor
        .resources
        .repos()
        .training_plans
        .get_active_plan(tenant_id, &user_id.to_string())
        .await?
        .expect("an active plan");
    Ok(plan.races.into_iter().map(|race| race.name).collect())
}

#[tokio::test]
async fn an_adjustment_that_restates_no_races_keeps_the_calendar() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    // The first save names the calendar.
    let mut first = vision_payload();
    first["outline"]["races"] = json!([
        {"name": "Club 10k", "date": "2026-07-20", "discipline": "run_10k", "priority": "B"},
        {"name": "Summer half", "date": "2026-08-02", "discipline": "half_marathon", "priority": "B"}
    ]);
    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            first,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(saved.success, "first save failed: {:?}", saved.error);
    assert_eq!(
        stored_race_names(&executor, user_id, &tenant_id).await?,
        vec!["Club 10k".to_owned(), "Summer half".to_owned()],
        "the calendar is stored as given"
    );

    // The adjustment restates the outline without the calendar. It supersedes
    // the plan row, so the races have to be carried across or they are gone —
    // and the athlete's card would quietly stop showing them.
    let mut adjusted = vision_payload();
    adjusted["outline"]["strategy"] = json!("hold the base a week longer, then build");
    assert!(
        adjusted["outline"].get("races").is_none(),
        "the fixture must not restate the calendar for this test to mean anything"
    );
    let resaved = executor
        .execute_tool(make_request(
            "save_training_plan",
            adjusted,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(resaved.success, "re-save failed: {:?}", resaved.error);

    assert_eq!(
        stored_race_names(&executor, user_id, &tenant_id).await?,
        vec!["Club 10k".to_owned(), "Summer half".to_owned()],
        "an outline that says nothing about races keeps the ones it had"
    );
    Ok(())
}

#[tokio::test]
async fn an_empty_race_list_clears_the_calendar() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut first = vision_payload();
    first["outline"]["races"] = json!([
        {"name": "Club 10k", "date": "2026-07-20", "discipline": "run_10k", "priority": "B"}
    ]);
    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            first,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(saved.success, "first save failed: {:?}", saved.error);
    assert_eq!(
        stored_race_names(&executor, user_id, &tenant_id)
            .await?
            .len(),
        1
    );

    // Absent means unchanged; empty means the athlete cancelled them. The two
    // have to stay tellable apart or a cancellation is unexpressible.
    let mut cleared = vision_payload();
    cleared["outline"]["races"] = json!([]);
    let resaved = executor
        .execute_tool(make_request(
            "save_training_plan",
            cleared,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(resaved.success, "re-save failed: {:?}", resaved.error);

    assert!(
        stored_race_names(&executor, user_id, &tenant_id)
            .await?
            .is_empty(),
        "an explicit empty list clears the calendar"
    );
    Ok(())
}

#[tokio::test]
async fn a_null_race_list_is_refused_rather_than_read_as_keep() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let mut first = vision_payload();
    first["outline"]["races"] = json!([
        {"name": "Club 10k", "date": "2026-07-20", "discipline": "run_10k", "priority": "B"}
    ]);
    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            first,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(saved.success, "first save failed: {:?}", saved.error);

    // `null` is neither of the two states the field offers. Read as "absent"
    // it would hand back the calendar the model meant to drop, so it is a
    // shape error the model can act on instead.
    let mut nulled = vision_payload();
    nulled["outline"]["races"] = Value::Null;
    let refused = executor
        .execute_tool(make_request(
            "save_training_plan",
            nulled,
            user_id,
            Some(&tenant_id),
        ))
        .await;
    let complaint = match refused {
        Err(e) => e.to_string(),
        Ok(response) => {
            assert!(
                !response.success,
                "a null race list is not a save: {:?}",
                response.result
            );
            format!("{:?}", response.error)
        }
    };
    assert!(
        complaint.contains("races"),
        "the refusal names the field that was wrong: {complaint}"
    );

    // And the calendar it would have dropped is untouched.
    assert_eq!(
        stored_race_names(&executor, user_id, &tenant_id).await?,
        vec!["Club 10k".to_owned()],
        "a refused save writes nothing"
    );
    Ok(())
}

// ============================================================================
// The plan read is scope-gated
// ============================================================================

/// The reply is the athlete's plan, and with `include_state` their readiness,
/// recovery and sleep-derived state. Declaring only the runtime requirements
/// derived an empty scope list, so a delegated grant of any width — the empty
/// grant included — read it, while `save_training_plan` next to it demanded
/// `fitness:write`.
#[test]
fn get_training_plan_declares_the_fitness_read_it_performs() {
    let caps = GetTrainingPlanTool.capabilities();

    assert_eq!(
        required_scopes(caps),
        vec![OAuthScope::FitnessRead],
        "reading the plan requires fitness:read, the read twin of save_training_plan"
    );
    assert_eq!(
        missing_scope(&[], caps),
        Some(OAuthScope::FitnessRead),
        "the empty grant must be refused and told what it needed"
    );
    assert_eq!(
        missing_scope(&[OAuthScope::ProfileRead], caps),
        Some(OAuthScope::FitnessRead),
        "a profile grant does not reach fitness data"
    );
    assert_eq!(missing_scope(&OAuthScope::self_grant(), caps), None);
}

#[tokio::test]
async fn a_grant_without_fitness_read_is_refused_the_plan_at_the_chokepoint() -> Result<()> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;

    for grant in [Vec::new(), vec![OAuthScope::ProfileRead]] {
        let executor = UniversalToolExecutor::new(resources.clone()).with_scopes(grant.clone());
        let (user_id, tenant_id) = create_test_user(&executor).await?;
        let refused = executor
            .execute_tool(make_request(
                "get_training_plan",
                json!({ "include_state": true }),
                user_id,
                Some(&tenant_id),
            ))
            .await
            .expect_err("a grant without fitness:read must not reach the plan");
        let message = refused.to_string();
        assert!(
            message.contains("fitness:read"),
            "the refusal for {grant:?} names the grant that was needed: {message}"
        );
    }

    // The grant that covers it still reads: no plan yet, and that answer.
    let executor =
        UniversalToolExecutor::new(resources.clone()).with_scopes(vec![OAuthScope::FitnessRead]);
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let response = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(
        response.success,
        "fitness:read reads the plan: {:?}",
        response.error
    );
    let result = response.result.expect("the read returns a payload");
    assert_eq!(result["plan"], Value::Null);
    Ok(())
}

// ============================================================================
// Parametric workout families (carnet#1465)
// ============================================================================

/// Save `payload`, then read every week back.
async fn save_and_read(payload: Value) -> Result<(Value, Value)> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let saved = executor
        .execute_tool(make_request(
            "save_training_plan",
            payload,
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    assert!(saved.success, "save failed: {:?}", saved.error);
    let get = executor
        .execute_tool(make_request(
            "get_training_plan",
            json!({"agent_id": "endurance-coach", "all_weeks": true}),
            user_id,
            Some(&tenant_id),
        ))
        .await?;
    Ok((
        saved.result.expect("save result"),
        get.result.expect("get result"),
    ))
}

/// A cyclist's week built from families, with no steps written.
fn family_payload() -> Value {
    let mut payload = full_plan_payload();
    let days = &mut payload["weeks"][0]["days"];
    days[1]["template_slug"] = json!("vo2max_short");
    days[1]["template_preset"] = json!("30_15");
    days[1]["template_params"] = json!({"sets": 4});
    days[2]["template_slug"] = json!("endurance");
    days[2]["template_preset"] = json!("end_spinups");
    payload
}

#[tokio::test]
async fn a_family_day_without_steps_gets_its_presets_ride_session() -> Result<()> {
    let (saved, fetched) = save_and_read(family_payload()).await?;
    assert!(
        saved.get("envelope").is_none(),
        "default instances sit inside their envelope: {saved:#}"
    );
    let days = &fetched["weeks"][0]["days"];

    let vo2 = &days[1];
    assert_eq!(
        vo2["template_preset"], "30_15",
        "the preset the day named is stored"
    );
    let steps = vo2["steps"].as_array().expect("generated steps");
    let groups: BTreeSet<u64> = steps
        .iter()
        .filter_map(|step| step["repeat_group"].as_u64())
        .collect();
    assert_eq!(groups.len(), 4, "sets = 4 is four real sets");
    assert!(
        steps
            .iter()
            .any(|step| step["target_zone"] == "100-110% MAP"),
        "the ride form anchors on MAP: {steps:#?}"
    );
    assert_eq!(
        vo2["envelope"]["generated"], true,
        "steps the platform built are marked generated"
    );
    assert_eq!(
        vo2["envelope"]["badge"]["status"], "trialled",
        "the ride form of 30/15 carries its trial badge"
    );

    // carnet#1465: a cyclist's easy day resolves to a ride session, sized by
    // the day's own duration, instead of an improvised one.
    let easy = &days[2];
    assert_eq!(easy["duration_min"], 105, "the day keeps its own duration");
    let easy_steps = easy["steps"].as_array().expect("generated steps");
    assert!(
        easy_steps
            .iter()
            .any(|step| step["target_zone"] == "56-75% FTP"),
        "the ride form's easy base anchors on FTP: {easy_steps:#?}"
    );
    assert!(
        easy_steps.iter().all(|step| {
            let zone = step["target_zone"].as_str().unwrap_or_default();
            !zone.contains("pace") && !zone.contains("HRmax")
        }),
        "a bike day carries no run targets: {easy_steps:#?}"
    );
    let easy_seconds: u64 = easy_steps
        .iter()
        .map(|step| {
            step["duration_seconds"].as_u64().unwrap_or_default()
                * step["repeat"].as_u64().unwrap_or(1).max(1)
        })
        .sum();
    assert_eq!(
        easy_seconds,
        105 * 60,
        "the session fills the day's 105 minutes: {easy_steps:#?}"
    );
    assert!(
        easy["envelope"].get("findings").is_none(),
        "a default instance raises no envelope finding"
    );
    Ok(())
}

/// A plan whose 2026-07-14 is Zwift's "Tabata Style" written over the
/// short-interval family: 3 × 8 × 20/10 at 119/50 % FTP. On reps this short
/// the body follows the average, about 72 % of MAP: threshold work, so the save
/// warns on the day and relabels it.
pub(crate) fn tabata_style_plan() -> Value {
    let mut payload = full_plan_payload();
    let day = &mut payload["weeks"][0]["days"][1];
    day["template_slug"] = json!("vo2max_short");
    day["template_preset"] = json!("20_10_submax");
    day["duration_min"] = Value::Null;
    let mut steps = vec![json!({"label": "Warm-up", "duration_seconds": 900, "target_zone": "Z2"})];
    for set in 1..=3 {
        steps.push(json!({"label": "Work", "duration_seconds": 20, "target_zone": "119% FTP", "repeat": 8, "repeat_group": set}));
        steps.push(json!({"label": "Float", "duration_seconds": 10, "target_zone": "50% FTP", "repeat": 8, "repeat_group": set}));
        if set < 3 {
            steps.push(
                json!({"label": "Between sets", "duration_seconds": 180, "target_zone": "Z1"}),
            );
        }
    }
    steps.push(json!({"label": "Cool-down", "duration_seconds": 600, "target_zone": "Z1"}));
    day["steps"] = json!(steps);
    payload
}

#[tokio::test]
async fn an_edited_family_day_warns_and_is_relabelled() -> Result<()> {
    let (saved, fetched) = save_and_read(tabata_style_plan()).await?;
    let notice = &saved["envelope"]["days"][0];
    assert_eq!(
        notice["date"], "2026-07-14",
        "the notice names the edited day: {saved:#}"
    );
    assert_eq!(notice["relabelled_purpose"], "threshold", "{saved:#}");
    let stored = &fetched["weeks"][0]["days"][1]["envelope"];
    assert_eq!(
        stored["relabelled_purpose"], "threshold",
        "the relabel is stored on the day, not only warned"
    );
    assert_eq!(
        stored["generated"], false,
        "steps the coach wrote are not marked generated"
    );
    assert_eq!(
        fetched["weeks"][0]["days"][1]["steps"]
            .as_array()
            .map(Vec::len),
        Some(10),
        "the coach's own steps are kept as written"
    );
    Ok(())
}

#[tokio::test]
async fn a_legacy_slug_on_a_day_saves_as_its_family_preset() -> Result<()> {
    let mut payload = full_plan_payload();
    payload["weeks"][0]["days"][1]["template_slug"] = json!("vo2max_30_15");
    let (_, fetched) = save_and_read(payload).await?;
    let day = &fetched["weeks"][0]["days"][1];
    assert_eq!(
        day["template_slug"], "vo2max_30_15",
        "the slug the day named is kept"
    );
    assert_eq!(
        day["template_preset"], "30_15",
        "the legacy slug resolves to the family preset that absorbed it"
    );
    assert_eq!(
        day["steps"].as_array().map(Vec::len),
        Some(10),
        "warm-up, three series of work and float with two rests between, cool-down"
    );
    Ok(())
}

/// carnet#2041: a refusal the conversation's state caused never replays into
/// a later turn as a fact about what the agent can do, and the read its round
/// made still does. Driven through the real tool loop, its round recorder and
/// the replay a later turn builds from the rows.
mod refusals_on_state_do_not_replay {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use embacle::types::ToolCallRequest;
    use futures_util::stream;
    use pierre_chat_pipeline::recorders::ChatRepoToolMessageRecorder;
    use pierre_chat_pipeline::stages::prompt_builder::build_llm_messages;
    use pierre_chat_pipeline::TurnOrigin;
    use pierre_core::errors::AppError;
    use pierre_core::models::{MessageRecord, UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON};
    use pierre_llm::{
        ChatMessage, ChatProvider, ChatRequest, ChatResponse, ChatStream, LlmCapabilities,
        LlmProvider, StreamChunk, Tool,
    };
    use pierre_tool_runtime::tool_execution::run_tool_loop;
    use pierre_tool_runtime::tool_loop_io::{ToolLoopParams, ToolMessageRecorder};

    use super::*;

    const MODEL: &str = "one-batch-model";

    /// What the athlete asks mid-walk.
    const ASK: &str = "Can you build me a plan for Big Red?";

    /// What the model answers once its one batch is answered.
    const ANSWER: &str = "Shall I stop the questions and save your plan now?";

    /// The read the batch makes, which needs no provider connection.
    const READ: &str = "get_connection_status";

    /// A tool the turn does not offer, called anyway.
    const NOT_OFFERED: &str = "list_agents";

    /// Asks, in one batch, for the save the walk holds, a read, and a tool
    /// the turn did not offer; then answers.
    struct OneBatch {
        asked: Mutex<bool>,
        models: Vec<String>,
    }

    #[async_trait]
    impl LlmProvider for OneBatch {
        fn name(&self) -> &'static str {
            "one_batch"
        }
        fn display_name(&self) -> &'static str {
            "One batch (carnet#2041)"
        }
        fn capabilities(&self) -> LlmCapabilities {
            LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
        }
        fn default_model(&self) -> &'static str {
            MODEL
        }
        fn available_models(&self) -> &[String] {
            &self.models
        }

        async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
            let mut asked = self.asked.lock().unwrap();
            let tool_calls: Option<Vec<ToolCallRequest>> = (!*asked).then(|| {
                [
                    ("save_training_plan", full_plan_payload()),
                    (READ, json!({})),
                    (NOT_OFFERED, json!({})),
                ]
                .into_iter()
                .map(|(name, arguments)| ToolCallRequest {
                    id: format!("call-{name}"),
                    function_name: name.to_owned(),
                    arguments,
                })
                .collect()
            });
            *asked = true;
            Ok(ChatResponse {
                replay_blocks: None,
                content: if tool_calls.is_some() {
                    String::new()
                } else {
                    ANSWER.to_owned()
                },
                model: MODEL.to_owned(),
                usage: None,
                finish_reason: Some("stop".to_owned()),
                warnings: None,
                tool_calls,
            })
        }

        async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
            let response = self.complete(request).await?;
            let chunk = StreamChunk {
                delta: response.content,
                is_final: true,
                finish_reason: response.finish_reason,
            };
            Ok(Box::pin(stream::once(async move { Ok(chunk) })))
        }

        async fn health_check(&self) -> Result<bool, AppError> {
            Ok(true)
        }
    }

    /// The tools the turn offers: the save and the read, never
    /// [`NOT_OFFERED`].
    fn offered() -> Tool {
        Tool {
            function_declarations: ["save_training_plan", READ]
                .into_iter()
                .map(|name| {
                    FunctionDeclaration::new(
                        name.to_owned(),
                        String::new(),
                        Some(json!({ "type": "object", "properties": {} })),
                    )
                })
                .collect(),
        }
    }

    /// The `tool_result` rows of the walk's conversation.
    fn tool_results(rows: &[MessageRecord]) -> Vec<&MessageRecord> {
        rows.iter()
            .filter(|row| row.role == "tool_result")
            .collect()
    }

    /// A save the walk holds and a call the turn did not offer are written
    /// in a row of their own, stamped so the replay drops it; the read their
    /// round made is written as evidence and replays.
    #[tokio::test]
    async fn a_walk_refused_save_never_replays_and_its_rounds_read_does() -> Result<()> {
        let walk = mid_walk(&OnboardingState::start(
            Timestamp::now().to_rfc3339(),
            GuidedFlow::Pillars,
        ))
        .await?;
        let asked = athlete_says(&walk, ASK).await?;
        let provider = ChatProvider::Custom(Arc::new(OneBatch {
            asked: Mutex::new(false),
            models: vec![MODEL.to_owned()],
        }));
        let recorder: Arc<dyn ToolMessageRecorder> = Arc::new(ChatRepoToolMessageRecorder::new(
            Arc::clone(&walk.executor.resources.repos().chat),
            walk.conversation_id.clone(),
            walk.user_id.to_string(),
            walk.tenant,
            TurnOrigin::Athlete,
        ));
        let tools = offered();
        let user_id = walk.user_id.to_string();
        let params = ToolLoopParams {
            provider: &provider,
            executor: chat_turn(&walk, &asked),
            tools: &tools,
            model: MODEL,
            user_id: &user_id,
            tenant_id: walk.tenant,
            max_iterations: 3,
            call_recorder: None,
            tool_message_recorder: Some(recorder),
            temperature: None,
            stream_sink: None,
            mcp_servers: Vec::new(),
        };

        let result = run_tool_loop(
            &params,
            &mut vec![
                ChatMessage::system("You are a test coach."),
                ChatMessage::user(ASK),
            ],
        )
        .await
        .expect("the loop answers");

        assert_eq!(result.content, ANSWER, "the model answered the batch");
        assert_eq!(
            result.tools_called,
            vec![READ.to_owned()],
            "only the read ran: the walk held the save, and the turn never offered {NOT_OFFERED}"
        );
        assert!(!has_plan(&walk).await?, "the walk held the save");

        let rows = walk
            .executor
            .resources
            .repos()
            .chat
            .get_messages(&walk.conversation_id, &user_id, walk.tenant)
            .await?;
        let results = tool_results(&rows);
        assert_eq!(
            results.len(),
            2,
            "the round is written as its evidence and, apart, its refusals: {results:?}"
        );
        let kept = results
            .iter()
            .find(|row| row.finish_reason.is_none())
            .expect("the round's evidence is written unstamped");
        assert!(
            kept.content.contains(&format!("[Tool Result for {READ}]"))
                && !kept.content.contains("save_training_plan")
                && !kept.content.contains(NOT_OFFERED),
            "the evidence row holds the read alone: {}",
            kept.content
        );
        let refused = results
            .iter()
            .find(|row| {
                row.finish_reason.as_deref() == Some(UNVERIFIED_CAPABILITY_CLAIM_FINISH_REASON)
            })
            .expect("the refusals are written stamped");
        assert!(
            refused.content.contains("profile walk")
                && refused.content.contains(NOT_OFFERED)
                && !refused.content.contains(READ),
            "the refused row holds the walk's refusal and the call not offered: {}",
            refused.content
        );

        let (replayed, _) = build_llm_messages(Some("sys"), &rows);
        let replayed = replayed
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !replayed.contains("profile walk"),
            "the walk's refusal never replays into a later turn: {replayed}"
        );
        assert!(
            !replayed.contains("not found"),
            "a tool the turn did not offer never replays as missing: {replayed}"
        );
        assert!(
            replayed.contains(&format!("[Tool Result for {READ}]")),
            "the read the round made still replays: {replayed}"
        );
        Ok(())
    }
}
