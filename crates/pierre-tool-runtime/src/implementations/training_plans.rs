// ABOUTME: Training-plan tools — get_training_plan / save_training_plan (explicit agent persistence)
// ABOUTME: The durable home for agent prescriptions; replaces extraction minting plans as user_facts
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Training-Plan Tools
//!
//! The agent persona persists plans it agrees with the athlete via
//! `save_training_plan` — an explicit tool call in the same turn the plan is
//! stated — and re-reads them next conversation via `get_training_plan`.
//! Explicit writes (not post-hoc extraction) are the durable-state pattern:
//! the plan the athlete was promised must survive context loss verbatim.
//!
//! Saving also closes the pillar loop: when the outline's goal race has no
//! linked pillar `Goal` fact, the save upserts one (`FactSource::Coach`,
//! pillar Training & Movement) so `/pillars` onboarding and conversational
//! goal-stating converge on one fact row — see
//! `pierre_services::plan_goal_fact`.
//!
//! A group's human coach saving for a coached athlete writes the coach's
//! draft of the athlete's plan instead, which the athlete never sees until
//! the coach publishes it — see `training_plan_drafts`.
//!
//! Fuelling rates are the athlete's clinician's to set when a medical/PAR-Q
//! flag is on file: the save refuses a payload carrying them and the read
//! withholds stored ones — see `pierre_services::plan_fueling`.

use crate::annotations::{annotations, Effect, Reach};
use crate::tool_data::{ToolData, WriteKind};
use dravr_barrage::Stream;
use pierre_providers::ai_scope;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::CivilDate;
use pierre_core::models::periodization::serde_num::whole_u32_opt;
use pierre_core::models::TenantId;
use pierre_database::repositories::training_plans::PlanAuthor;
use pierre_database::repositories::{
    PlanChangeKind, PlanChangeSource, PlanOutlineInput, PlanWeekInput,
};
use pierre_memory::training_plans::{GoalRace, PlanPhase, PlanWeek, PlannedDay, WeekStatus};
use pierre_services::agent_package::{load_agent_package, PackagedCatalogue};
use pierre_services::athlete_anchors::stored_athlete_anchors;
use pierre_services::athlete_clock::athlete_today;
use pierre_services::coach_plan_draft::CoachDraftTarget;
use pierre_services::memory_tier::MemoryReach;
use pierre_services::own_plan::{write_live_weeks, LiveWrite};
use pierre_services::plan_fueling::FuelingDisclosure;
use pierre_services::plan_goal_fact::{
    converge_goal_fact, fact_belongs_to_user, retire_superseded_goal_facts,
};
use pierre_services::training_plan_render::{self, plan_goal_is_stale, ACTIVE_WEEKS};
use serde::Deserialize;
use serde_json::Value;
use tracing::warn;

mod coach_calls;
mod plan_dates;
mod plan_days;
pub(super) use plan_dates::plan_date;
use plan_days::validate_week;
pub(super) use plan_days::{session_label, validate_date_entries, validate_day};

use super::calendar::{bounded, MAX_SHORT_TEXT_LEN};
use super::plan_scope::{resolve_plan_scope, PlanScope, PlanScopeRequest};
use super::training_plan_authorship::{
    agent_title, load_conversation, plan_authors, season_held_refusal,
};
use super::training_plan_drafts::{draft_section, save_into_draft, DraftSave};
use super::training_plan_push::{calendar_block, own_pending_send, SendBlocked};
use super::training_plan_rails::{run_live_plan_rails, LivePlanWrite};
use super::training_plan_schema::{
    athlete_prop, end_walk_prop, outline_schema, parse_payload_part, replace_season_prop,
    string_prop, unknown_argument_keys, weeks_schema,
};
use super::training_plan_state::plan_state_block;
use super::training_plan_vision::{
    check_phase_indexes, check_template_slugs, instantiate_template_days, resolve_flavour,
    validate_flavour, validate_phase, validate_season_window, FlavourPayload,
};
use crate::context::{PlanAsk, ToolExecutionContext};
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::implementations::training_plans_output::{
    race_summary, saved_weeks, GetTrainingPlanResult, PlanEnvelopeReport, SaveTrainingPlanResult,
};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use crate::turn_end::TurnEnd;
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::{AppError, AppResult};

use crate::implementations::guided_flow::{active_guided_flow, plan_save_under_walk};
use pierre_mcp_schema::PropertySchema;
use pierre_tools_core::ToolResult;

/// Keep the weeks [`select_active_weeks`] picks for `today` — the athlete's
/// fortnight, the same one the prompt block, the plan card and `/plan` show —
/// and return how many it dropped.
fn window_to_active_weeks(weeks: &mut Vec<PlanWeek>, today: CivilDate) -> usize {
    let before = weeks.len();
    let keep: Vec<String> = training_plan_render::select_active_weeks(weeks, today, ACTIVE_WEEKS)
        .weeks
        .iter()
        .map(|selected| selected.week.id.clone())
        .collect();
    weeks.retain(|week| keep.contains(&week.id));
    before - weeks.len()
}

fn optional_string_field(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
}

fn ctx_user_id(context: &ToolExecutionContext) -> String {
    context.user_id.to_string()
}

// ============================================================================
// Save payload deserialization
// ============================================================================

/// Deserialize a stated `races` list, refusing `null`.
///
/// The field offers two states — absent keeps the stored calendar, `[]` clears
/// it — and `null` is neither. Left to `Option`'s own impl it would read as
/// absent, so a model that means "no races" and writes `null` would be handed
/// back the calendar it meant to drop. Refusing it returns the shape hint that
/// teaches the right form instead.
fn stated_races<'de, D>(deserializer: D) -> Result<Option<Vec<GoalRace>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Vec::<GoalRace>::deserialize(deserializer).map(Some)
}

/// Outline half of the save payload.
#[derive(Deserialize)]
struct OutlinePayload {
    goal_race: GoalRace,
    /// The rest of the calendar. Absent means *unchanged* — a re-saved
    /// outline that does not restate the races keeps the ones it had — while
    /// an empty array clears them. The two must stay distinguishable: an
    /// adjustment that only moves a phase would otherwise erase every race
    /// the athlete named, and the plan card would stop showing them.
    #[serde(default, deserialize_with = "stated_races")]
    races: Option<Vec<GoalRace>>,
    strategy: String,
    /// Optional: a short plan ("hold form for two weeks, then taper") has no
    /// mesocycle structure to describe, and requiring one made every such plan
    /// unsaveable until the agent invented phase/start/weeks/intent for it.
    #[serde(default)]
    phases: Vec<PlanPhase>,
    /// The flavour the season runs on, when the agent states one.
    #[serde(default)]
    flavour: Option<FlavourPayload>,
    #[serde(default)]
    season_start: Option<String>,
    #[serde(default)]
    season_end: Option<String>,
}

/// One week entry of the save payload.
#[derive(Deserialize)]
pub(super) struct WeekPayload {
    pub(super) week_start: String,
    #[serde(default)]
    pub(super) focus: String,
    pub(super) days: Vec<PlannedDay>,
    #[serde(default)]
    pub(super) adjustment_reason: String,
    #[serde(default, deserialize_with = "whole_u32_opt")]
    pub(super) phase_index: Option<u32>,
}

/// Upper bounds on free-text and collection sizes in a save payload. A plan is
/// rendered verbatim into every future system prompt, so an unbounded (or
/// adversarial) save would inflate token cost on every turn; these caps keep a
/// single degenerate save from doing that. Generous enough that no real agent
/// plan hits them.
const MAX_STRATEGY_LEN: usize = 4_000;
pub(super) const MAX_TEXT_LEN: usize = 1_000;
const MAX_RACES: usize = 12;
const MAX_PHASES: usize = 24;
/// Two full seasons. The longest real single-payload plan is one season (52
/// weeks to a late-year A race), and `MAX_PHASES` mesocycles of the usual three
/// to four weeks describe roughly 96 weeks — so the two caps agree, and one
/// save can still span a season boundary. Above this the payload is a
/// hallucination, and each week costs two statements in the save transaction.
const MAX_WEEKS: usize = 104;
pub(super) const MAX_TARGET_HOURS: f32 = 60.0;
pub(super) const MAX_DURATION_MIN: u32 = 24 * 60;

/// Validate every date/shape/size constraint BEFORE any write so a rejected
/// payload can never begin a partial save.
fn validate_outline(outline: &OutlinePayload) -> AppResult<()> {
    plan_date("goal_race.date", &outline.goal_race.date)?;
    bounded(
        "goal_race.name",
        &outline.goal_race.name,
        MAX_SHORT_TEXT_LEN,
    )?;
    bounded(
        "goal_race.discipline",
        &outline.goal_race.discipline,
        MAX_SHORT_TEXT_LEN,
    )?;
    let stated_races = outline.races.as_deref().unwrap_or(&[]);
    if stated_races.len() > MAX_RACES {
        return Err(AppError::invalid_input(format!(
            "too many races ({}; max {MAX_RACES})",
            stated_races.len()
        )));
    }
    for race in stated_races {
        plan_date(&format!("race '{}' date", race.name), &race.date)?;
        bounded("race.name", &race.name, MAX_SHORT_TEXT_LEN)?;
        bounded("race.discipline", &race.discipline, MAX_SHORT_TEXT_LEN)?;
    }
    if outline.strategy.trim().is_empty() {
        return Err(AppError::invalid_input(
            "outline.strategy must state the plan in prose",
        ));
    }
    bounded("outline.strategy", &outline.strategy, MAX_STRATEGY_LEN)?;
    // No minimum on phases: a plan can legitimately have no mesocycle
    // structure ("hold form for two weeks, then taper"), and the previous
    // at-least-one rule made such a plan unsaveable until the agent invented
    // one. The upper bound stays — it is the token-cost guard, not a demand.
    if outline.phases.len() > MAX_PHASES {
        return Err(AppError::invalid_input(format!(
            "too many phases ({}; max {MAX_PHASES})",
            outline.phases.len()
        )));
    }
    for phase in &outline.phases {
        validate_phase(phase)?;
    }
    validate_season_window(
        outline.season_start.as_deref(),
        outline.season_end.as_deref(),
    )?;
    if let Some(flavour) = outline.flavour.as_ref() {
        validate_flavour(flavour)?;
    }
    Ok(())
}

// ============================================================================
// GetTrainingPlanTool
// ============================================================================

/// Read the athlete's active training plan (outline + weeks).
#[derive(Debug)]
pub struct GetTrainingPlanTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetTrainingPlanTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "include_history".to_owned(),
            PropertySchema {
                property_type: "boolean".to_owned(),
                description: Some(
                    "Include superseded week versions (the adjustment audit trail).".to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "all_weeks".to_owned(),
            PropertySchema {
                property_type: "boolean".to_owned(),
                description: Some(
                    "Return every stored week. By default only the current and next week come \
                     back, with `weeks_omitted` counting the rest."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert(
            "include_state".to_owned(),
            PropertySchema {
                property_type: "boolean".to_owned(),
                description: Some(
                    "Add the readiness and compliance rails' view of the plan: the readiness \
                     level and its alerts; the days that level no longer allows, each with its \
                     reason (purpose_closed: the level closes the day's purpose; \
                     template_above_level: the purpose is open but the session needs a higher \
                     level, with the bank's easier template or the phase purpose it falls back \
                     to); each week against its phase; where the stored weeks stop covering \
                     the outline. It costs about a dozen extra reads."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        properties.insert("athlete".to_owned(), athlete_prop());
        let schema = object_schema(properties, None);
        answers_with::<GetTrainingPlanResult>(tool_definition(
            "get_training_plan",
            "Fetch the athlete's active training plan: outline (goal race, flavour, phases and their targets) and day-by-day weeks. By default only the current and next week come back. `authors` names who laid it and wrote each week. The calendar block lists what Dravr has on the athlete's calendar and whether a push would change it; `calendar.pushed_by` says when a human coach maintains it, and `calendar.connected` false means no connection backs that calendar, so it is not an active calendar. `plan` is what the athlete sees and, for a human coach, `draft` is their unpublished draft with `draft.state`.",
            schema,
            annotations("Get training plan", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        // READS_DATA: the reply is the athlete's plan, and with `include_state`
        // their readiness, recovery and sleep-derived state — fitness data, so
        // a delegated grant needs `fitness:read` to reach it, the read twin of
        // `save_training_plan`'s WRITES_DATA.
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let requester_tenant = TenantId::from_uuid(context.require_tenant()?);
            let requester = ctx_user_id(&context);
            let athlete = optional_string_field(&args, "athlete");
            let include_history = args
                .get("include_history")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Off by default: reading the rails costs roughly a dozen extra
            // reads across the training-history, recovery, sleep and template
            // stores, and this tool is on the "what am I doing this week" hot
            // path.
            let all_weeks = args
                .get("all_weeks")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_state = args
                .get("include_state")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let repos = context.resources.repos();
            let conv = load_conversation(
                repos,
                context.conversation_id.as_deref(),
                requester_tenant,
                &requester,
            )
            .await?;
            // Whose plan: the caller's own, or — for the group's human coach,
            // from a direct chat, with the athlete's consent — a coached
            // athlete's. Everything below reads under the resolved scope.
            let scope = match resolve_plan_scope(PlanScopeRequest {
                context: &context,
                requester_tenant,
                conversation: conv.as_ref(),
                arg_agent: None,
                athlete: athlete.as_deref(),
                tool_name: "get_training_plan",
            })
            .await?
            {
                Ok(scope) => scope,
                Err(refused) => return Ok(refused),
            };
            // Everything below reads the athlete's plan and state under the
            // athlete's own AI consents (carnet#1419).
            let wanted = PlanRead {
                include_history,
                all_weeks,
                include_state,
            };
            // Boxed: the read would otherwise ride inline in the wrapper's
            // future and in this one.
            let read = Box::pin(read_plan(&context, state, &scope, wanted));
            scope.read_as_athlete(repos, read).await
        }
        .await;
        tool_result_to_response(result)
    }
}

/// What a `get_training_plan` call asked for beyond the athlete's fortnight.
#[derive(Debug, Clone, Copy)]
struct PlanRead {
    /// The audit trail: superseded weeks too.
    include_history: bool,
    /// Every stored week, not only the fortnight.
    all_weeks: bool,
    /// The readiness and compliance rails' view of the plan.
    include_state: bool,
}

/// `get_training_plan`'s answer for the plan `scope` resolved to.
///
/// # Errors
///
/// Returns a repository error from any read, or the refusal of a plan
/// derived from first-party-only data on an external transport.
async fn read_plan(
    context: &ToolExecutionContext,
    state: &Arc<dyn ToolRuntime>,
    scope: &PlanScope,
    wanted: PlanRead,
) -> AppResult<ToolResult> {
    let PlanRead {
        include_history,
        all_weeks,
        include_state,
    } = wanted;
    let repos = context.resources.repos();
    let tenant = scope.tenant;
    let tenant_id = tenant.to_string();
    let user_id = scope.user_id.to_string();
    let today = athlete_today(repos, scope.user_id).await;
    let fueling = FuelingDisclosure::for_athlete(repos, tenant, scope.user_id).await?;
    let active = repos
        .training_plans
        .get_active_plan(&tenant_id, &user_id)
        .await?;
    // A plan derived from first-party-only data is not served over an
    // external transport, and is not reported as absent either: a
    // caller told "no plan" would lay one over it (carnet#769).
    // Served, a stored plan is labelled as what an agent wrote with the athlete.
    if active
        .as_ref()
        .is_some_and(|plan| !ai_scope::admit_agent_written(plan.transport_policy))
    {
        return Err(AppError::unavailable_over_transport(
            "this athlete's training plan is not available over this interface",
        ));
    }
    let Some(plan) = active else {
        // No plan, but the calendar may still hold single prescriptions
        // — and plan entries of a plan since abandoned, which the
        // block's `pending.remove` counts. A coach may hold a draft of
        // the athlete's first season.
        let calendar = calendar_block(context, scope, &[], today).await?;
        let draft = draft_section(repos, scope, &[], &fueling).await?;
        let message = if draft.is_some() {
            "no live training plan yet — the draft below is not published; the \
             athlete sees it once it is published (publish_training_plan)"
        } else {
            "no active training plan; save_training_plan saves one"
        };
        return ok_typed(
            "get_training_plan",
            GetTrainingPlanResult {
                plan: None,
                athlete: scope.acting_for().map(str::to_owned),
                message: Some(message.to_owned()),
                weeks: None,
                weeks_omitted: None,
                fueling_withheld: fueling.redact_weeks(&mut []),
                authors: Vec::new(),
                goal_stale: None,
                calendar,
                state: None,
                draft,
            },
        );
    };
    let mut weeks = repos
        .training_plans
        .list_plan_weeks(&tenant_id, &user_id, &plan.id, include_history)
        .await?;
    let authors = plan_authors(repos, &plan, &weeks, &scope.writer).await?;
    // The plan snapshots the goal at save time; flag it stale if the
    // living goal fact has since expired so the agent re-confirms. Not
    // reported to an outside client: the flag is read from the Goal fact,
    // the agent's memory, which is first-party only (carnet#1982), and on
    // Dravr's own surfaces only under the athlete's `sensitive_t3` (JF
    // 2026-11-25, "Gate on tier consent", carnet#1544).
    let goal_stale = match plan.goal_fact_id.as_deref() {
        Some(fid) if MemoryReach::now().admit_memory_read() => {
            Some(plan_goal_is_stale(repos, tenant, &user_id, fid).await?)
        }
        // Withheld, and tallied once: the plan names a goal the read may not
        // look at. Over an outside transport the tally is counted as data
        // this interface never serves, so the withheld note appears only for
        // a plan that links a Goal fact; that tells the client no more than
        // the `plan.goal_fact_id` the same result already carries.
        Some(_) => None,
        // No goal linked: nothing of the memory is read, so nothing is
        // withheld or tallied. An outside client gets no `goal_stale` here
        // either, as it gets none for a linked plan.
        None => (!ai_scope::memory_withheld_outside()).then_some(false),
    };
    let active_weeks: Vec<PlanWeek> = weeks
        .iter()
        .filter(|week| week.status == WeekStatus::Active)
        .cloned()
        .collect();
    let calendar = calendar_block(context, scope, &active_weeks, today).await?;

    // Both rails have measured every save since they shipped and
    // reported into a log line no agent reads. Asked for, the same
    // verdict comes back to the agent that has to act on it. A coach's read
    // takes the athlete's wellness grant, and goes on their record (carnet#1445).
    let state = if include_state {
        let recorded = scope.record_wellness_read(repos, "get_training_plan");
        recorded.await?;
        Some(plan_state_block(state, repos, scope, &plan, &active_weeks, today).await)
    } else {
        None
    };

    let draft = draft_section(repos, scope, &active_weeks, &fueling).await?;
    let fueling_withheld = fueling.redact_weeks(&mut weeks);
    // The athlete's own edits mark the days they changed on their live plan
    // (carnet#1841); the marks are their editor's, never the agent's read.
    for week in &mut weeks {
        week.drop_coach_marks();
    }
    // The athlete acts on a fortnight, and every week returned here is
    // replayed into each later call of the conversation. The audit trail
    // (`include_history`) and an explicit `all_weeks` keep the full set.
    let weeks_omitted = if include_history || all_weeks {
        None
    } else {
        Some(window_to_active_weeks(&mut weeks, today)).filter(|omitted| *omitted > 0)
    };
    ok_typed(
        "get_training_plan",
        GetTrainingPlanResult {
            plan: Some(plan),
            athlete: scope.acting_for().map(str::to_owned),
            message: None,
            weeks: Some(weeks),
            weeks_omitted,
            fueling_withheld,
            authors,
            goal_stale,
            calendar,
            state,
            draft,
        },
    )
}

// ============================================================================
// SaveTrainingPlanTool
// ============================================================================

/// Persist a plan outline and/or day-by-day weeks, superseding prior
/// versions prospectively.
///
/// A coach's `athlete=` save lands in the coach's draft for that athlete,
/// which the athlete never reads; `publish_training_plan` makes it their live
/// season and notifies them (carnet#1069). The athlete's own agent saves
/// what the athlete asked for onto their live plan and what nobody asked for
/// into their own overlay, as a proposal; neither sends anything to a
/// calendar, which the athlete's « Envoyer » does (carnet#1841).
///
/// Served to an outside client (an API key, an MCP client, A2A), the plan
/// saves but converges no Goal fact and retires none: the agent's memory is
/// first-party only, its writes as its reads (carnet#1966).
#[derive(Debug)]
pub struct SaveTrainingPlanTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for SaveTrainingPlanTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "agent_id".to_owned(),
            string_prop(
                "The authoring agent, read only on a direct MCP call with no conversation; a \
                 chat turn's own agent always wins.",
            ),
        );
        properties.insert("outline".to_owned(), outline_schema());
        properties.insert("replace_season".to_owned(), replace_season_prop());
        properties.insert("end_walk".to_owned(), end_walk_prop());
        properties.insert("weeks".to_owned(), weeks_schema());
        properties.insert(
            "goal_fact_id".to_owned(),
            string_prop("Existing pillar Goal fact this plan serves, when known."),
        );
        properties.insert(
            "conversation_id".to_owned(),
            string_prop("Originating conversation ID for provenance."),
        );
        properties.insert("athlete".to_owned(), athlete_prop());
        let schema = object_schema(properties, None);
        answers_with::<SaveTrainingPlanResult>(tool_definition(
            "save_training_plan",
            "Persist a training plan: the outline and/or day-by-day weeks. The plan is the athlete's one season, shared by every agent they use: weeks saved without an outline attach to it whoever laid it. An outline for a season another agent laid needs replace_season. Adjustments re-save only the changed weeks and supersede prospectively; past weeks are immutable. A save the athlete asked for is live; one nobody asked for (no message of theirs) is proposed instead (draft: true), weeks only. Saving does not send the plan to the athlete's calendar: push_training_plan is what sends it, and its reply says what landed. A group's human coach saving for a consenting athlete writes a draft (the reply says draft: true), unseen by the athlete until the coach publishes it in Dravr; that save works only from Dravr's own app or channels, not over MCP, A2A or an API key.",
            schema,
            // A save overwrites the athlete's live weeks, or a coach's draft
            // of them; it sends nothing to a calendar (carnet#1841).
            annotations("Save training plan", Effect::Destructive, Reach::AthleteAccount),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::WRITES_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        // Computed before anything consumes `args`: a key this tool does not
        // declare is dropped silently by serde, and the caller never learns
        // which one. This is the only point where the whole supplied object
        // is still in hand.
        let ignored_arguments = unknown_argument_keys(&self.definition(), &args);
        let result: AppResult<ToolResult> = async move {
            let requester_tenant = TenantId::from_uuid(context.require_tenant()?);
            let requester = ctx_user_id(&context);
            let arg_agent = optional_string_field(&args, "agent_id");
            let athlete = optional_string_field(&args, "athlete");
            let conversation_id = optional_string_field(&args, "conversation_id");
            let mut goal_fact_id = optional_string_field(&args, "goal_fact_id");
            // Read only with an outline: a weeks-only save attaches to the
            // season whoever laid it and has nothing to replace.
            let replace_season = args
                .get("replace_season")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // The agent's word that the athlete agreed to stop their guided
            // walk for this plan; `plan_save_under_walk` decides whether it
            // counts.
            let end_walk = args
                .get("end_walk")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            // Both halves are parsed before either can reject, so a payload
            // that got outline *and* weeks wrong — which is what a model
            // guessing the shape actually does — learns both in one reply
            // rather than spending a second LLM iteration to discover the
            // next mismatch.
            let mut shape_errors: Vec<String> = Vec::new();
            let outline: Option<OutlinePayload> =
                match parse_payload_part(args.get("outline"), "outline", &outline_schema()) {
                    Ok(parsed) => parsed,
                    Err(message) => {
                        shape_errors.push(message);
                        None
                    }
                };
            let mut weeks: Vec<WeekPayload> =
                match parse_payload_part(args.get("weeks"), "weeks", &weeks_schema()) {
                    Ok(parsed) => parsed.unwrap_or_default(),
                    Err(message) => {
                        shape_errors.push(message);
                        Vec::new()
                    }
                };
            if !shape_errors.is_empty() {
                return Err(AppError::invalid_input(shape_errors.join(" ")));
            }

            if outline.is_none() && weeks.is_empty() {
                return Err(AppError::invalid_input(
                    "nothing to save: provide an outline, weeks, or both",
                ));
            }
            // Validate EVERYTHING before the first write (see validate_week).
            if let Some(o) = &outline {
                validate_outline(o)?;
            }
            if weeks.len() > MAX_WEEKS {
                return Err(AppError::invalid_input(format!(
                    "too many weeks ({}; max {MAX_WEEKS})",
                    weeks.len()
                )));
            }
            for week in &mut weeks {
                validate_week(week)?;
            }

            let repos = context.resources.repos();
            let conv = load_conversation(
                repos,
                context.conversation_id.as_deref(),
                requester_tenant,
                &requester,
            )
            .await?;
            // Whose plan: the caller's own, or — for the group's human coach,
            // from a direct chat, with the athlete's consent — a coached
            // athlete's. Every write below lands under the resolved scope.
            let scope = match resolve_plan_scope(PlanScopeRequest {
                context: &context,
                requester_tenant,
                conversation: conv.as_ref(),
                arg_agent,
                athlete: athlete.as_deref(),
                tool_name: "save_training_plan",
            })
            .await?
            {
                Ok(scope) => scope,
                Err(refused) => return Ok(refused),
            };
            let tenant = scope.tenant;
            let tenant_id = tenant.to_string();
            let user_id = scope.user_id.to_string();

            // The guard that keeps an interview from writing a plan nobody
            // asked for (the 2026-07-24 derail). Every surface advertises this
            // tool during a walk too, so the cached prompt prefix survives the
            // walk starting and ending (carnet#1256); the walk directive tells
            // the model to save only a plan the athlete asks for, and this
            // refuses the call until the athlete agrees, in a later message,
            // to stop the walk for it (carnet#2041). A call over the
            // native-MCP path carries no conversation, so the walk is resolved
            // from the athlete there (see `active_guided_flow`) and the
            // refusal holds on every surface, including a direct MCP call,
            // which never stops a walk. Self scope only: an agent saving for
            // an athlete is not inside that athlete's profile walk.
            // Asks the walk, not merely whether one is running: an interview
            // must not write a plan, and a walk whose purpose is to write one
            // must be allowed to.
            let walk = active_guided_flow(
                repos,
                conv.as_ref(),
                context.conversation_ref(),
                tenant,
                &user_id,
            )
            .await?;
            let walk_stop = if scope.acting_for().is_some() {
                None
            } else {
                let asked_on = context
                    .turn_ask
                    .as_ref()
                    .and_then(|ask| ask.user_message_id.as_deref());
                plan_save_under_walk(repos, walk, asked_on, end_walk, &user_id).await?
            };

            // The athlete's one season, read once: whether this writer may lay
            // an outline over it, and the phases a weeks-only save indexes.
            let writer = &scope.writer;
            let active = repos
                .training_plans
                .get_active_plan(&tenant_id, &user_id)
                .await?;
            // A season derived from first-party-only data is neither read nor
            // written over by an external caller: the save would carry its
            // weeks and echo them back (carnet#769).
            if active
                .as_ref()
                .is_some_and(|plan| !ai_scope::admit_derived(plan.transport_policy))
            {
                return Err(AppError::unavailable_over_transport(
                    "this athlete's training plan is not available over this interface",
                ));
            }
            // A coach writes their own draft of the athlete's plan, never the
            // season itself: read it beside the season, under the same rule.
            // The athlete's own agent writes what nobody asked for into the
            // athlete's own overlay, as a proposal they accept date by date,
            // and what they asked for onto their live plan (carnet#1841).
            let unprompted =
                scope.acting_for().is_none() && context.plan_ask() == PlanAsk::Unprompted;
            if unprompted && outline.is_some() {
                return Err(AppError::invalid_input(
                    "nobody asked for this change, so it is proposed to the athlete date by date, \
                     and an outline is not a date: save only the weeks you propose, or ask the \
                     athlete before re-laying their season",
                ));
            }
            if unprompted && active.is_none() {
                return Err(AppError::invalid_input(
                    "nobody asked for this change and the athlete has no plan to propose it on: \
                     ask them before laying one",
                ));
            }
            let draft_target = if scope.acting_for().is_some() {
                Some(CoachDraftTarget::new(tenant, scope.user_id, writer.user_id))
            } else if unprompted {
                Some(CoachDraftTarget::own(tenant, scope.user_id))
            } else {
                None
            };
            let draft = match draft_target.as_ref() {
                Some(target) => repos.training_plans.get_draft_plan(target.owner()).await?,
                None => None,
            };
            if draft
                .as_ref()
                .is_some_and(|d| !ai_scope::admit_derived(d.plan.transport_policy))
            {
                return Err(AppError::unavailable_over_transport(
                    "this athlete's training plan is not available over this interface",
                ));
            }
            // The outline an outline save replaces: the one the coach already
            // re-laid in their draft, else the athlete's season.
            let replaced = draft
                .as_ref()
                .filter(|d| d.outline_drafted)
                .map(|d| &d.plan)
                .or(active.as_ref());
            let season_author = replaced.and_then(|p| p.author_agent_id.as_deref());
            let author = PlanAuthor::from_agent(writer.agent_id.as_deref());
            // Another agent's season is not re-laid by accident. Refused
            // before anything is written — the goal fact included — and
            // enforced again inside the save's transaction.
            if outline.is_some() && !replace_season && !author.may_resave_outline(season_author) {
                let title = match season_author {
                    Some(id) => agent_title(repos, id, writer.tenant, writer.user_id).await?,
                    None => None,
                };
                return Err(season_held_refusal(title.as_deref(), scope.acting_for()));
            }

            // The vision's catalogue references are checked through the
            // writing agent's package over the live registry before anything
            // is written: a flavour id names a flavour the package or the
            // catalogue carries (its family, sequencing and modifiers are
            // copied from it — provenance, never trusted from the payload), a
            // week's phase_index names a phase the plan will have, and a day's
            // template_slug names a template the agent can actually see; the
            // tier that answered is stamped on the day. The package is the
            // writer's, resolved as the requester.
            let package = load_agent_package(
                repos,
                writer.tenant,
                writer.user_id,
                writer.agent_id.as_deref(),
            )
            .await?;
            let catalogue = PackagedCatalogue::new(state.training_catalogue(), package);
            let flavour_selection = match outline.as_ref().and_then(|o| o.flavour.as_ref()) {
                Some(payload) => Some(resolve_flavour(&catalogue, payload)?),
                None => None,
            };
            // The phases the saved weeks will index: this save's outline, else
            // the coach's draft outline, else the athlete's season.
            let phase_count = outline
                .as_ref()
                .map(|o| &o.phases)
                .or_else(|| draft.as_ref().map(|d| &d.plan.phases))
                .or_else(|| active.as_ref().map(|plan| &plan.phases))
                .map_or(0, Vec::len);
            check_phase_indexes(&weeks, phase_count)?;
            check_template_slugs(&catalogue, repos, tenant, scope.user_id, &mut weeks).await?;
            // Measured on the athlete's own anchors, a coach's save included:
            // the plan is the athlete's, so are the numbers its targets sit on.
            let anchors = stored_athlete_anchors(repos, tenant, scope.user_id).await?;
            instantiate_template_days(&catalogue, &mut weeks, anchors.as_ref())?;
            let envelope = PlanEnvelopeReport::from_days(weeks.iter().flat_map(|w| &w.days));
            let fueling = FuelingDisclosure::for_athlete(repos, tenant, scope.user_id).await?;
            fueling.refuse_figures(weeks.iter().flat_map(|week| &week.days))?;
            // A coach's call on a day survives the save only on a session it
            // writes unchanged, over the week it replaces (carnet#1814). Boxed,
            // like the draft save and the calendar push below, to keep this
            // future small.
            let written_over = Box::pin(coach_calls::weeks_written_over(
                repos,
                active.as_ref(),
                draft_target.as_ref(),
            ))
            .await?;
            coach_calls::carry_onto_weeks(&mut weeks, &written_over);

            // Don't trust an LLM-supplied goal_fact_id that isn't a real fact of
            // this athlete — drop it and let the outline path mint/reuse one.
            //
            // Served to an outside client, the id is dropped unread: the Goal
            // fact is the agent's memory, first-party only, and looking it up
            // would tell the caller whether a fact of that id exists
            // (carnet#1982). The plan saves without a Goal fact, as below.
            if ai_scope::memory_withheld_outside() {
                goal_fact_id = None;
            } else if let Some(fid) = goal_fact_id.clone() {
                if !fact_belongs_to_user(repos, tenant, &user_id, &fid).await? {
                    warn!("save_training_plan: dropping unknown goal_fact_id");
                    goal_fact_id = None;
                }
            }

            let week_inputs: Vec<PlanWeekInput<'_>> = weeks
                .iter()
                .map(|w| PlanWeekInput {
                    week_start: &w.week_start,
                    focus: &w.focus,
                    days: &w.days,
                    adjustment_reason: &w.adjustment_reason,
                    phase_index: w.phase_index,
                })
                .collect();
            // `races` absent reaches the repository as `None`, and the
            // supersede carries the replaced row's calendar across inside its
            // own transaction — the same place, and for the same reason, that
            // the replaced row's weeks are re-parented.
            let outline_input = outline.as_ref().map(|o| PlanOutlineInput {
                goal_race: Some(&o.goal_race),
                races: o.races.as_deref(),
                strategy: &o.strategy,
                flavour: flavour_selection.as_ref(),
                season_start: o.season_start.as_deref(),
                season_end: o.season_end.as_deref(),
                phases: &o.phases,
                source_conversation_id: conversation_id.as_deref(),
            });

            // The athlete agreed to stop their walk for this plan: it ends
            // here, past every check this call makes before writing and ahead
            // of its first write, so a payload refused above never leaves the
            // walk stopped and no plan is written into a running one.
            if let Some(stop) = walk_stop {
                stop.stop(repos).await?;
            }

            // A coach's save lands in their draft: the athlete's season, their
            // goal fact and their calendar are untouched until the coach
            // publishes it, and nothing is reported as a write to their plan.
            // The coach's reply carries the safety findings on the draft view,
            // read from the athlete's load under the athlete's own AI consents
            // (carnet#1419). The athlete's own agent's unasked save lands in
            // their own overlay the same way (carnet#1841).
            if let Some(target) = draft_target.as_ref() {
                let saving = Box::pin(save_into_draft(
                    state,
                    repos,
                    DraftSave {
                        target,
                        athlete: scope.acting_for(),
                        author,
                        goal_fact_id: goal_fact_id.as_deref(),
                        outline: outline_input,
                        weeks: &week_inputs,
                        written_over: &written_over,
                        ignored_arguments,
                    },
                ));
                return scope.read_as_athlete(repos, saving).await;
            }

            // Close the pillar loop: an outline whose goal race has no linked
            // Goal fact converges on one agent-agnostic Goal fact (the athlete's
            // truth, shared across agents and the /pillars walk) — idempotent
            // so a re-save never mints a duplicate. The plan row stores the id,
            // so the fact is written here; the facts it replaces are erased only
            // once the plan is safely stored.
            //
            // Served to an outside client (an API key, an MCP client, A2A),
            // the plan saves without its Goal fact and retires none (nothing
            // is superseded): the agent's memory is first-party only, its
            // writes as its reads (carnet#1966).
            let converged = match (&outline, &goal_fact_id) {
                (Some(o), None) if !ai_scope::memory_withheld_outside() => {
                    Some(converge_goal_fact(repos, tenant, &user_id, &o.goal_race).await?)
                }
                _ => None,
            };
            let superseded_goal_facts: Vec<String> = match converged {
                Some(c) => {
                    goal_fact_id = Some(c.fact_id);
                    c.superseded
                }
                None => Vec::new(),
            };

            // Persist the outline and every week in ONE transaction so a
            // mid-payload failure can't strand a superseded plan with a
            // half-saved successor; the athlete's own overlay is rebased over
            // what it wrote (carnet#1841).
            let bundle = write_live_weeks(
                repos,
                context.resources.routine_scheduler(),
                tenant,
                scope.user_id,
                LiveWrite {
                    author,
                    goal_fact_id: goal_fact_id.as_deref(),
                    outline: outline_input,
                    replace_season,
                    weeks: &week_inputs,
                    transport_policy: ai_scope::derived_policy(),
                    source: PlanChangeSource::Agent,
                    kind: PlanChangeKind::AgentSave,
                    marked: &[],
                },
            )
            .await?;

            // The plan is stored, so the goal facts its goal replaced can go.
            retire_superseded_goal_facts(repos, tenant, &user_id, &superseded_goal_facts).await;

            // The rails every live plan write runs, the same ones a coach's
            // publish runs.
            let rails = run_live_plan_rails(
                state,
                repos,
                &LivePlanWrite {
                    tenant,
                    user_id: scope.user_id,
                    plan: &bundle.plan,
                    weeks: &bundle.weeks,
                    laid_outline: outline.is_some(),
                    flavour: flavour_selection.as_ref(),
                },
            )
            .await;

            // The save is committed and sends nothing: the athlete sends their
            // plan with « Envoyer » (Phil, 2026-11-26). Destroying nothing on a
            // calendar, it gives its destructive charge back in a chat turn.
            if let Some(end) = TurnEnd::here() {
                end.hand_over();
            }
            let message = Box::pin(nothing_sent(&context, &bundle.plan.id, rails.today)).await;

            let week_ids = saved_weeks(&bundle.weeks);
            // Only the two safety-shaped checks, and only when they found
            // something: an empty report would be noise on every save.
            let safety = rails.safety;
            ok_typed(
                "save_training_plan",
                SaveTrainingPlanResult {
                    safety: (!safety.is_empty()).then_some(safety),
                    envelope,
                    ignored_arguments,
                    plan_id: bundle.plan.id.clone(),
                    athlete: scope.acting_for().map(str::to_owned),
                    goal_race: race_summary(bundle.plan.goal_race.as_ref()),
                    superseded_plan_id: bundle.superseded_plan_id.clone(),
                    goal_fact_id,
                    weeks_saved: week_ids.len(),
                    weeks: week_ids,
                    draft: false,
                    message: Some(message),
                },
            )
        }
        .await;
        tool_result_to_response(result)
    }
}

/// What the athlete's own live save tells the agent about their calendar:
/// nothing was sent, and how many dates now wait for their « Envoyer »
/// (carnet#1841). Best-effort: the save is committed, so a calendar that
/// cannot be read leaves the count out, never the save.
async fn nothing_sent(context: &ToolExecutionContext, plan_id: &str, today: CivilDate) -> String {
    const SENT_NOTHING: &str = "Saved to the athlete's plan. Nothing was sent to their calendar";
    let repos = context.resources.repos();
    let tenant = context.tenant_id.map(TenantId::from_uuid);
    let weeks = match tenant {
        Some(tenant) => repos
            .training_plans
            .list_plan_weeks(&tenant.to_string(), &ctx_user_id(context), plan_id, false)
            .await
            .map_err(|error| warn!(error = %error, "save_training_plan: live weeks unread for the waiting count"))
            .ok(),
        None => None,
    };
    let pending = match weeks {
        Some(weeks) => own_pending_send(context, &weeks, today)
            .await
            .map_err(|error| warn!(error = %error, "save_training_plan: pending send unread for the waiting count"))
            .ok(),
        None => None,
    };
    match pending {
        Some(pending) if pending.blocked == Some(SendBlocked::NoProvider) => {
            format!("{SENT_NOTHING}: they connect none Dravr writes.")
        }
        Some(pending) if pending.blocked.is_none() => {
            let mut dates: Vec<CivilDate> = pending.entries.iter().map(|key| key.date).collect();
            dates.sort_unstable();
            dates.dedup();
            format!(
                "{SENT_NOTHING}: {} date(s) wait for them to send with « Envoyer » in their Plan \
                 tab. Offer push_training_plan only if they ask you to send it.",
                dates.len()
            )
        }
        _ => format!("{SENT_NOTHING}: they send it themselves with « Envoyer »."),
    }
}

/// Factory for the training-plan tool set.
#[must_use]
pub fn create_training_plan_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(GetTrainingPlanTool),
        Box::new(SaveTrainingPlanTool),
    ]
}

// It serves the athlete's plan, which only the coach way reads (carnet#1511
// call 23).
crate::declare_security!(
    GetTrainingPlanTool => empty,
    reads: ToolData::own(&[Stream::Workout]).with_beyond_activities(),
);
// A save overwrites the athlete's live weeks, or a coach's draft of them, so it
// is declared destructive and spends the per-turn destructive budget. It sends
// nothing to a calendar (carnet#1841): a refused save refunds the charge, and in
// a chat turn every save gives it back, so a plan written in batches is never
// refused at its fourth (carnet#1702).
crate::declare_security!(
    SaveTrainingPlanTool => IRREVERSIBLE,
    reads: ToolData::own(&[Stream::Workout])
        .writes(WriteKind::FreeText),
);

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;

    fn week(id: &str, week_start: &str) -> PlanWeek {
        PlanWeek {
            id: id.to_owned(),
            tenant_id: "tenant".to_owned(),
            user_id: "user".to_owned(),
            plan_id: "plan".to_owned(),
            week_start: week_start.to_owned(),
            focus: "volume".to_owned(),
            phase_index: None,
            days: Vec::new(),
            status: WeekStatus::Active,
            supersedes_id: None,
            adjustment_reason: String::new(),
            author_agent_id: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    #[test]
    fn window_keeps_the_current_and_next_week_and_counts_the_rest() {
        let today = CivilDate::from_ymd(2026, 11, 4).unwrap();
        let mut weeks = vec![
            week("over", "2026-10-26"),
            week("current", "2026-11-02"),
            week("next", "2026-11-09"),
            week("later-1", "2026-11-16"),
            week("later-2", "2026-11-23"),
        ];

        let omitted = window_to_active_weeks(&mut weeks, today);

        let kept: Vec<&str> = weeks.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(kept, ["current", "next"], "only the fortnight stays");
        assert_eq!(omitted, 3, "the week already over and the two later ones");
    }

    #[test]
    fn window_leaves_a_short_plan_alone() {
        let today = CivilDate::from_ymd(2026, 11, 4).unwrap();
        let mut weeks = vec![week("current", "2026-11-02"), week("next", "2026-11-09")];

        assert_eq!(
            window_to_active_weeks(&mut weeks, today),
            0,
            "a plan inside the fortnight has nothing to omit"
        );
        assert_eq!(weeks.len(), 2, "no week of a short plan is dropped");
    }
}
