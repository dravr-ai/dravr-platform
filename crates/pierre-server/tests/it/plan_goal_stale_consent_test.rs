// ABOUTME: A plan's stale-goal flag reaches a model only under the athlete's sensitive_t3 (get_training_plan's goal_stale)
// ABOUTME: /plan's note, read by the athlete alone, stays without it; /plan share's, posted to a room, does not (carnet#1544)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! JF 2026-11-25, "Gate on tier consent" (carnet#1544): whether a plan's goal
//! is stale is read from the athlete's Goal fact, the agent's memory (T3).
//! `get_training_plan` reports `goal_stale` to Dravr's own agent only under
//! the athlete's `sensitive_t3`. Bare `/plan` keeps its "your goal has
//! changed" note without it: the reply answers the athlete alone, and its
//! rows carry the command stamp that keeps them out of every later prompt.
//! `/plan share` in a messaging room posts the reply to every member and
//! copies it into the room's transcript, which a later turn's ambient block
//! sends the model, so there the note is said only under `sensitive_t3`. An
//! outside client never reads it (carnet#1982, `training_plan_tools_test`).
//!
//! The plan links a Goal fact that no longer exists, which the staleness
//! predicate reads as stale: with the consent given, each surface flags it,
//! which is the control for the half without it.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::{
    dispatch_slash, CommandPersistence, InputSource, SlashRequest, SurfaceId, TurnOrigin,
};
use pierre_contremaitre::messaging_strings::KEY_PLAN_STALE_GOAL;
use pierre_core::models::periodization::PhaseKind;
use pierre_core::models::TenantId;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{PlanOutlineInput, PlanWeekInput, SavePlanBundleParams};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlannedDay, RacePriority};
use pierre_runtime_context::AgentsCtx;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common;
use crate::tier_consent_test::allow_memory_to_ai;

/// The Goal fact the plan was saved against, since gone from the athlete's
/// memory: the plan reads stale.
const GONE_GOAL_FACT: &str = "goal-fact-since-dropped";

struct Athlete {
    resources: Arc<ServerContext>,
    user_id: Uuid,
    tenant: TenantId,
    conversation: String,
}

/// An athlete with a live plan whose Goal fact is gone, and their own thread.
async fn athlete_with_a_stale_plan() -> Result<Athlete> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    let email = format!("stale-goal-{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(resources.database(), &email).await?;
    let tenant = resources
        .common
        .repos
        .tenants
        .get_all()
        .await?
        .iter()
        .find(|t| t.owner_user_id == user_id)
        .map(|t| t.id)
        .expect("the athlete owns a tenant");
    let conversation = resources
        .common
        .repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant,
            "plan",
            "gemini-2.0-flash",
            None,
            None,
        )
        .await?
        .id;
    let athlete = Athlete {
        resources,
        user_id,
        tenant,
        conversation,
    };
    athlete.save_plan().await?;
    Ok(athlete)
}

impl Athlete {
    /// One build block and a week straddling today, saved against
    /// [`GONE_GOAL_FACT`].
    async fn save_plan(&self) -> Result<()> {
        let start = Timestamp::now().utc_date() - Elapsed::days(2);
        let goal = GoalRace {
            name: "Unbound XL".to_owned(),
            date: (start + Elapsed::days(60)).to_string(),
            discipline: "gravel".to_owned(),
            priority: RacePriority::A,
        };
        let blocks = [PlanPhase {
            kind: PhaseKind::Build,
            start: start.to_string(),
            weeks: 4,
            intent: "volume up, one moderate day".to_owned(),
            target_hours: Some(10.0),
            purpose: String::new(),
            volume_share_of_peak: None,
            tid_target: None,
            hard_sessions_max: None,
            session_mix: BTreeMap::new(),
            flavour_override: None,
            loading_pattern: None,
            skeleton_id: None,
        }];
        let days: Vec<PlannedDay> = (0..7)
            .map(|offset| day(&(start + Elapsed::days(offset)).to_string()))
            .collect();
        let week_start = start.to_string();
        let weeks = [PlanWeekInput {
            week_start: &week_start,
            focus: "build volume",
            days: &days,
            adjustment_reason: "",
            phase_index: None,
        }];
        self.resources
            .common
            .repos
            .training_plans
            .save_plan_bundle(&SavePlanBundleParams {
                tenant_id: &self.tenant.to_string(),
                user_id: &self.user_id.to_string(),
                author: PlanAuthor::from_agent(None),
                goal_fact_id: Some(GONE_GOAL_FACT),
                replace_season: false,
                outline: Some(PlanOutlineInput {
                    goal_race: Some(&goal),
                    races: Some(&[]),
                    strategy: "rebuild volume then sharpen",
                    phases: &blocks,
                    source_conversation_id: None,
                    flavour: None,
                    season_start: None,
                    season_end: None,
                }),
                weeks: &weeks,
                transport_policy: TransportPolicy::AnyTransport,
            })
            .await?;
        Ok(())
    }

    /// The athlete gives `sensitive_t3`.
    async fn allow_memory(&self) {
        allow_memory_to_ai(
            &self.resources.common.repos,
            self.tenant.as_uuid(),
            self.user_id,
        )
        .await;
    }

    /// `get_training_plan` as the athlete's in-app agent reads it.
    async fn plan_tool(&self) -> Result<Value> {
        let executor = UniversalToolExecutor::new(self.resources.clone())
            .with_scopes(OAuthScope::self_grant())
            .with_transport(Transport::WebApp);
        let response = executor
            .execute_tool(UniversalRequest {
                tool_name: "get_training_plan".to_owned(),
                parameters: json!({}),
                user_id: self.user_id.to_string(),
                protocol: "test".to_owned(),
                tenant_id: Some(self.tenant.to_string()),
            })
            .await?;
        assert!(response.success, "the plan is read: {:?}", response.error);
        Ok(response.result.expect("a plan payload"))
    }

    /// `/plan` typed in the athlete's own messaging DM, dispatched as every
    /// surface dispatches it: under the athlete's AI consents.
    async fn plan_command(&self) -> Result<String> {
        let pipeline = self.resources.chat_pipeline_context();
        let command = dispatch_slash(
            &pipeline,
            &SlashRequest {
                user_id: self.user_id,
                tenant_id: self.tenant,
                conversation_id: &self.conversation,
                conversation_tenant_id: self.tenant,
                channel_type: "telegram",
                transport: Transport::Messaging,
                surface: SurfaceId::Telegram,
                renders_buttons: true,
                locale: "en",
                is_direct_message: true,
                ambient_group_fallback: true,
                persistence: CommandPersistence::Always,
                sender_id: None,
                text: "/plan",
                input_source: InputSource::Typed,
                origin: TurnOrigin::Athlete,
            },
        )
        .await?
        .expect("/plan is a catalogued command");
        assert_eq!(command.command_name.as_deref(), Some("plan"));
        Ok(command.text)
    }

    /// `/plan share` typed in a messaging group chat: the reply is posted to
    /// the room, as the ingress decides for a group chat with a sender.
    async fn plan_share_in_a_room(&self) -> Result<String> {
        let pipeline = self.resources.chat_pipeline_context();
        let command = dispatch_slash(
            &pipeline,
            &SlashRequest {
                user_id: self.user_id,
                tenant_id: self.tenant,
                conversation_id: &self.conversation,
                conversation_tenant_id: self.tenant,
                channel_type: "telegram",
                transport: Transport::Messaging,
                surface: SurfaceId::Telegram,
                renders_buttons: true,
                locale: "en",
                is_direct_message: false,
                ambient_group_fallback: true,
                persistence: CommandPersistence::RoomVisibleOnly,
                sender_id: Some("telegram-user-stale-goal"),
                text: "/plan share",
                input_source: InputSource::Typed,
                origin: TurnOrigin::Athlete,
            },
        )
        .await?
        .expect("/plan share is a catalogued command");
        assert_eq!(command.command_name.as_deref(), Some("plan-share"));
        Ok(command.text)
    }

    /// The stale-goal note `/plan` adds, in English.
    fn stale_note(&self) -> String {
        let note = self
            .resources
            .mcp
            .messaging_strings_registry
            .get(KEY_PLAN_STALE_GOAL, "en");
        let note = note.trim().to_owned();
        assert!(!note.is_empty(), "the catalogue holds the stale-goal note");
        note
    }
}

fn day(date: &str) -> PlannedDay {
    PlannedDay {
        date: date.to_owned(),
        title: None,
        sport: "gravel".to_owned(),
        workout: "endurance ride".to_owned(),
        duration_min: Some(90),
        intensity: "Z2".to_owned(),
        steps: Vec::new(),
        fueling: None,
        template_slug: None,
        template_params: None,
        template_source: None,
        template_preset: None,
        envelope: None,
        coach_original: None,
        coach_added: false,
        coach_call: None,
    }
}

#[tokio::test]
async fn get_training_plan_reports_goal_stale_only_under_sensitive_t3() -> Result<()> {
    let athlete = athlete_with_a_stale_plan().await?;

    let withheld = athlete.plan_tool().await?;
    assert!(
        withheld["plan"].is_object(),
        "test setup bug: the plan is served: {withheld}"
    );
    assert!(
        withheld.get("goal_stale").is_none(),
        "bug: goal_stale, read from the Goal fact, reached the agent without sensitive_t3: \
         {withheld}"
    );
    assert!(
        withheld["_withheld"]["reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.iter().any(|reason| reason == "sensitive_tier")),
        "bug: the result does not say the athlete's choice withheld something: {withheld}"
    );

    athlete.allow_memory().await;
    let given = athlete.plan_tool().await?;
    assert_eq!(
        given["goal_stale"], true,
        "sensitive_t3 given: the agent is told the plan's goal is stale: {given}"
    );
    Ok(())
}

#[tokio::test]
async fn plan_command_notes_a_stale_goal_without_sensitive_t3() -> Result<()> {
    let athlete = athlete_with_a_stale_plan().await?;
    let note = athlete.stale_note();

    // `/plan` answers the athlete alone: its rows are stamped never to
    // replay into a prompt (turn_service::dispatch_slash), so no AI reads
    // the note and the tier consent does not withhold it from them.
    let reply = athlete.plan_command().await?;
    assert!(
        reply.contains("endurance ride"),
        "test setup bug: /plan renders the plan: {reply}"
    );
    assert!(
        reply.contains(&note),
        "bug: /plan hid the stale goal from the athlete's own screen without sensitive_t3: \
         {reply}"
    );
    Ok(())
}

#[tokio::test]
async fn plan_share_in_a_room_notes_a_stale_goal_only_under_sensitive_t3() -> Result<()> {
    let athlete = athlete_with_a_stale_plan().await?;
    let note = athlete.stale_note();

    // Posted to the room, the reply is read by every member and copied into
    // the group transcript a later turn's prompt reads, so the note drawn
    // from the agent's memory needs the athlete's sensitive_t3.
    let withheld = athlete.plan_share_in_a_room().await?;
    assert!(
        withheld.contains("shared with the room") && withheld.contains("endurance ride"),
        "test setup bug: /plan share posts the plan to the room: {withheld}"
    );
    assert!(
        !withheld.contains(&note),
        "bug: /plan share posted the stale-goal note to the room without sensitive_t3: \
         {withheld}"
    );

    athlete.allow_memory().await;
    let given = athlete.plan_share_in_a_room().await?;
    assert!(
        given.contains(&note),
        "sensitive_t3 given: the shared plan says its goal is stale: {given}"
    );
    Ok(())
}
