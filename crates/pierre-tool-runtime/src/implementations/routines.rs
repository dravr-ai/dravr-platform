// ABOUTME: Routines for an AI tool a person connected from outside Dravr: list them, pause or resume one, delete one
// ABOUTME: No create and no reword: a call that asks for either is sent to Dravr, in a fixed text the model relays

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Routines over MCP (carnet#1794)
//!
//! A person who brings their own model reads and steers their routines from
//! it: [`ListRoutinesTool`], [`SetRoutineStateTool`], [`DeleteRoutineTool`],
//! and what the routines did ([`findings::GetRoutineFindingsTool`]). The
//! routines keep firing and posting in Dravr as they do today.
//!
//! 1. **Nothing is created or reworded here.** A routine exists only once
//!    its owner confirmed its card in Dravr. The list's description, the
//!    `how_to_create` field of every list, and the refusal of a call that
//!    asks for either all say so in one fixed English text
//!    ([`SET_UP_IN_DRAVR`]), which the model relays in the person's
//!    language. A tool that writes refuses every argument it does not take
//!    ([`unsupported_arguments`]); a tool that only reads ignores one it
//!    does not know, and refuses one that names a create or a reword
//!    ([`asks_to_create_or_reword`]).
//! 2. **One path with Settings.** A pause, a resume and a delete go through
//!    [`user_routines::change`] and [`user_routines::remove`], and a built-in
//!    through the runtime's [`BuiltinRoutines`](pierre_services::user_routines::BuiltinRoutines)
//!    seam, so the limit on active routines, the retired change card and the
//!    events are the ones a tap in Settings gets.
//! 3. **Some routines do not exist here** ([`RoutineKind::served_outside`]):
//!    the unusual-break routine, whose card told the athlete that only they
//!    see it, and the kinds their owner is never shown. One of those, another
//!    person's routine and an id that is nobody's are answered alike.
//! 4. **A run has three outcomes here** ([`outside_outcome`]): it posted, it
//!    posted nothing, or the owner's own gates held it. "Nothing to report"
//!    and "nothing could be read" are one value, so a human coach's model
//!    cannot tell an athlete who stopped sharing from a quiet week.
//! 5. **Dravr names no athlete in a list.** A human coach's routine about
//!    one athlete says it is about an athlete, and nothing of the athlete is
//!    read. Its title and instruction are the coach's own words and go out
//!    as written, a name in them included (owner's ruling, 2026-12-02).
//!
//! The tools sit in the registry's `routines` category, which no chat turn
//! is offered: in Dravr's own conversation the routine card stays the way.

pub mod findings;

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::{Timestamp, Weekday, Zone};
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ActivityFilter, Routine, RoutineKind, RoutineRun, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, Schedule, SportFamily, TenantId, MAX_ACTIVE_CUSTOM_ROUTINES,
};
use pierre_mcp_schema::PropertySchema;
use pierre_providers::ai_scope;
use pierre_services::coach_roster::{roster_access, RosterAccess};
use pierre_services::user_routines::{
    self, BuiltinChange, Change, ChangeOrigin, Listed, Owner, Removed, Written,
};
use pierre_tools_core::ToolResult;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::annotations::{annotations, Effect, Reach};
use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use crate::tool_data::{ToolData, WriteKind};

use findings::GetRoutineFindingsTool;

/// How a routine is set up, for a model that was asked to add or change one.
///
/// Fixed English, as every note to an outside assistant is: the model reads
/// it and answers the person in their language. The example is the one the
/// Routines list in Settings shows while it is empty.
pub const SET_UP_IN_DRAVR: &str = "Routines are created and reworded only inside Dravr, never \
     from here. To add or change one, the person opens the Dravr app, or their Dravr chat on a \
     messaging app, and asks Dravr in their own words, for example: \"Every Sunday evening, \
     review my week.\" Dravr shows a card with when it runs and what it does. Nothing is active \
     until they confirm that card. From here you can list routines, pause or resume one, delete \
     one, and read what they did.";

/// What [`SET_UP_IN_DRAVR`] adds for a caller who reads a roster.
pub const SET_UP_IN_DRAVR_COACH: &str = "A human coach can also ask Dravr for one about their \
     athletes, for example: \"Every Monday morning, tell me who trained less than usual.\"";

/// The `error_code` of a call that asked to create or reword a routine.
pub const SET_UP_IN_DRAVR_CODE: &str = "set_up_in_dravr";

/// The `reason` beside [`SET_UP_IN_DRAVR_CODE`].
const CREATED_IN_DRAVR_REASON: &str = "routines_are_created_in_dravr";

/// The `error_code` of a call for a routine the caller does not have here.
pub const NOT_FOUND_CODE: &str = "not_found";

/// What a call for a routine the caller does not have here reads: the same
/// words for another person's, one that does not exist over this surface,
/// and an id that is nobody's.
const NOT_FOUND: &str = "You have no routine with that id here. `list_routines` gives the ids.";

/// The days of a week as a list spells them, Monday first.
const WEEK: [(Weekday, &str); 7] = [
    (Weekday::Mon, "mon"),
    (Weekday::Tue, "tue"),
    (Weekday::Wed, "wed"),
    (Weekday::Thu, "thu"),
    (Weekday::Fri, "fri"),
    (Weekday::Sat, "sat"),
    (Weekday::Sun, "sun"),
];

/// Factory for the routine tools, registered under the `tools-groups`
/// feature in the `routines` category.
#[must_use]
pub fn create_routine_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(ListRoutinesTool),
        Box::new(SetRoutineStateTool),
        Box::new(DeleteRoutineTool),
        Box::new(GetRoutineFindingsTool),
    ]
}

/// What one run did, as an AI tool outside Dravr is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutsideOutcome {
    /// It posted: the reply is in the person's Dravr conversation.
    Posted,
    /// It ran and posted nothing. Never a statement about why.
    NothingPosted,
    /// The person's own gates held it: quiet hours, a conversation under
    /// way, the daily cap.
    Held,
}

/// `outcome` as an AI tool outside Dravr is told it.
///
/// "Nothing to report", "nothing to work from" and a withheld reply are one
/// value: the difference between them can say that an athlete stopped
/// sharing. It applies to every routine, the caller's own included, so no
/// branch on whom a routine is about can get it wrong.
#[must_use]
pub const fn outside_outcome(outcome: RunOutcome) -> OutsideOutcome {
    match outcome {
        RunOutcome::Posted => OutsideOutcome::Posted,
        RunOutcome::Empty | RunOutcome::Skipped | RunOutcome::Withheld => {
            OutsideOutcome::NothingPosted
        }
        RunOutcome::Held => OutsideOutcome::Held,
    }
}

/// Whom a routine is about, as a list says it: never who.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AboutView {
    /// The person themselves.
    Me,
    /// One athlete a human coach coaches. The athlete is not named.
    Athlete,
    /// Every athlete a human coach coaches.
    Roster,
}

impl AboutView {
    /// Whom a routine of `scope` is about; `None` for a group's own routine,
    /// which is never served here.
    const fn of(scope: RoutineScope) -> Option<Self> {
        match scope {
            RoutineScope::Me => Some(Self::Me),
            RoutineScope::Athlete => Some(Self::Athlete),
            RoutineScope::Roster => Some(Self::Roster),
            RoutineScope::Group => None,
        }
    }
}

/// Whether a routine fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateView {
    /// It fires on its trigger.
    Active,
    /// It does not fire until resumed.
    Paused,
}

impl StateView {
    const fn of(state: RoutineState) -> Self {
        match state {
            RoutineState::Active => Self::Active,
            RoutineState::Paused => Self::Paused,
        }
    }
}

/// What makes a routine fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TriggerView {
    /// Days of the week at an hour of the person's clock.
    Schedule,
    /// Each activity the person syncs that its filter lets through.
    Activity,
}

/// One routine, as an AI tool outside Dravr is shown it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RoutineView {
    /// The routine's id: what `set_routine_state` and `delete_routine` take.
    pub id: String,
    /// `check_in`, `morning_brief` (a human coach's), or `custom` for one
    /// the person built with Dravr.
    pub kind: String,
    /// What the person calls it; absent for a built-in.
    pub title: Option<String>,
    /// Whom it is about. A routine about one athlete never says who.
    pub about: AboutView,
    /// Whether it fires.
    pub state: StateView,
    /// What makes it fire.
    pub trigger: TriggerView,
    /// The days it fires on, Monday first; none for a routine an activity
    /// fires and for a paused check-in.
    pub days: Vec<String>,
    /// The hour of the person's clock it fires at; absent when it has no
    /// schedule.
    pub hour: Option<u32>,
    /// The IANA zone that hour is read on.
    pub zone: String,
    /// The sport of the activities that fire it; absent for any sport and
    /// for a scheduled routine.
    pub event_sport: Option<SportFamily>,
    /// The shortest activity that fires it, in minutes moved; absent for any
    /// and for a scheduled routine.
    pub event_min_minutes: Option<u32>,
    /// What a routine built with Dravr runs, in its owner's words; absent
    /// for a built-in.
    pub instruction: Option<String>,
    /// When it fires next (RFC 3339); absent while paused and for a routine
    /// an activity fires.
    pub next_run: Option<String>,
    /// When it last ran (RFC 3339); absent before its first run.
    pub last_run_at: Option<String>,
    /// What that run did; absent before its first run.
    pub last_run_outcome: Option<OutsideOutcome>,
    /// `set_routine_state` can pause it.
    pub can_pause: bool,
    /// `set_routine_state` can resume it.
    pub can_resume: bool,
    /// `delete_routine` can delete it; a built-in is paused instead.
    pub can_delete: bool,
}

impl RoutineView {
    /// `routine` and its `last_run` on its owner's clock `zone`; `None` for
    /// a routine that is not served outside Dravr.
    fn of(routine: &Routine, last_run: Option<&RoutineRun>, zone: &Zone) -> Option<Self> {
        if !routine.kind.served_outside() {
            return None;
        }
        let about = AboutView::of(routine.scope)?;
        let schedule = routine.trigger.and_then(RoutineTrigger::schedule);
        let filter = routine.trigger.and_then(RoutineTrigger::filter);
        let active = routine.state == RoutineState::Active;
        let custom = routine.kind == RoutineKind::Custom;
        let brief = routine.kind == RoutineKind::MorningBrief;
        let days = schedule.map(Schedule::days);
        Some(Self {
            id: routine.id.to_string(),
            kind: routine.kind.as_str().to_owned(),
            title: routine.custom.as_ref().map(|custom| custom.title.clone()),
            about,
            state: StateView::of(routine.state),
            trigger: if filter.is_some() {
                TriggerView::Activity
            } else {
                TriggerView::Schedule
            },
            days: WEEK
                .iter()
                .filter(|(day, _)| days.is_some_and(|days| days.contains(*day)))
                .map(|(_, name)| (*name).to_owned())
                .collect(),
            hour: schedule.map(Schedule::hour),
            zone: zone.name().to_owned(),
            event_sport: filter.and_then(ActivityFilter::sport),
            event_min_minutes: filter.and_then(ActivityFilter::min_minutes),
            instruction: routine
                .custom
                .as_ref()
                .map(|custom| custom.instruction.clone()),
            next_run: routine
                .next_fire
                .filter(|_| active)
                .map(Timestamp::to_rfc3339),
            last_run_at: last_run.map(|run| run.ran_at.to_rfc3339()),
            last_run_outcome: last_run.map(|run| outside_outcome(run.outcome)),
            can_pause: active,
            // A check-in is resumed by choosing its cadence, in Dravr.
            can_resume: !active && (custom || brief),
            can_delete: custom,
        })
    }
}

/// What `list_routines` answers with.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ListRoutinesResult {
    /// The person's routines: the built-ins first, then what they built with
    /// Dravr, oldest first.
    pub routines: Vec<RoutineView>,
    /// How many routines built with Dravr are active.
    pub active_custom: u32,
    /// The most that may be active at once.
    pub max_active_custom: u32,
    /// How a routine is added or changed: only inside Dravr. Relay it when
    /// the person asks for either.
    pub how_to_create: String,
}

/// What `delete_routine` answers with.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeleteRoutineResult {
    /// Always true: a routine that could not be deleted is refused instead.
    pub deleted: bool,
    /// The id that was deleted.
    pub routine_id: String,
}

/// Whether `args` carries a key the tool does not take.
///
/// That is anything that looks like a create or a reword (`instruction`,
/// `title`, `days`, `hour`, …). Arguments that are no object at all are read
/// the same way.
pub(crate) fn unsupported_arguments(args: &Value, allowed: &[&str]) -> bool {
    match args {
        Value::Null => false,
        Value::Object(given) => given.keys().any(|key| !allowed.contains(&key.as_str())),
        _ => true,
    }
}

/// The argument names that ask a read tool to create or reword a routine.
const CREATE_OR_REWORD_ARGUMENTS: [&str; 10] = [
    "create",
    "do",
    "edit",
    "hour",
    "instruction",
    "prompt",
    "reword",
    "schedule",
    "title",
    "update",
];

/// Whether `args` ask a tool that only reads to create or reword a routine.
///
/// A read tool ignores an argument it does not know (`limit`, `format`,
/// `until`): clients add those, and answering them with the way into Dravr
/// would hide the list. Only an argument that names a create or a reword
/// ([`CREATE_OR_REWORD_ARGUMENTS`], in any ASCII case) is answered with it,
/// as are arguments that are no object at all. The two tools that write refuse every argument
/// they do not take ([`unsupported_arguments`]).
pub(crate) fn asks_to_create_or_reword(args: &Value) -> bool {
    match args {
        Value::Null => false,
        Value::Object(given) => given.keys().any(|key| {
            CREATE_OR_REWORD_ARGUMENTS
                .iter()
                .any(|named| key.eq_ignore_ascii_case(named))
        }),
        _ => true,
    }
}

/// A refusal in the tool's error shape: a stable code, a reason and the
/// words to relay.
fn refused(code: &str, reason: &str, message: &str) -> ToolResult {
    ToolResult::error(json!({ "error_code": code, "reason": reason, "error": message }))
}

/// The one answer for a routine the caller does not have here.
fn not_found() -> ToolResult {
    refused(NOT_FOUND_CODE, NOT_FOUND_CODE, NOT_FOUND)
}

/// The words that send a person to Dravr, with the coach's sentence for a
/// caller who reads a roster.
#[must_use]
pub fn how_to_create(reads_roster: bool) -> String {
    if reads_roster {
        format!("{SET_UP_IN_DRAVR} {SET_UP_IN_DRAVR_COACH}")
    } else {
        SET_UP_IN_DRAVR.to_owned()
    }
}

/// Whether the caller reads a roster by the one coach rule.
async fn reads_roster(context: &ToolExecutionContext) -> AppResult<bool> {
    let access = roster_access(context.resources.repos(), context.user_id).await?;
    Ok(matches!(access, RosterAccess::Granted(_)))
}

/// The refusal of a call that asked to create or reword a routine: nothing
/// is written, and the answer is the way into Dravr.
pub(crate) async fn set_up_in_dravr(context: &ToolExecutionContext) -> AppResult<ToolResult> {
    let guidance = how_to_create(reads_roster(context).await?);
    Ok(refused(
        SET_UP_IN_DRAVR_CODE,
        CREATED_IN_DRAVR_REASON,
        &guidance,
    ))
}

/// The caller as the routines service knows them: acting in the call's
/// tenant, at home in their first.
pub(crate) async fn owner_of(context: &ToolExecutionContext) -> AppResult<Owner> {
    let acting = TenantId::from_uuid(context.require_tenant()?);
    Owner::resolve(context.resources.repos(), context.user_id, acting).await
}

/// Where the call running now was made from.
fn origin() -> ChangeOrigin {
    ChangeOrigin::served_over(ai_scope::declared_transport())
}

/// The routine id `args` name; `None` when it is no id at all, which is
/// answered as an id that is nobody's.
fn routine_id(args: &Value) -> AppResult<Option<Uuid>> {
    let given = args
        .get("routine_id")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::invalid_input("missing required 'routine_id' field"))?;
    Ok(Uuid::parse_str(given.trim()).ok())
}

/// `routine` as the list shows it, with its latest run.
async fn view(context: &ToolExecutionContext, routine: &Routine) -> AppResult<Option<RoutineView>> {
    let repos = context.resources.repos();
    let zone = user_routines::owner_zone(repos, routine.owner_user_id).await?;
    let last_run = repos
        .routine_runs
        .last_run(routine.tenant_id, routine.id)
        .await?;
    Ok(RoutineView::of(routine, last_run.as_ref(), &zone))
}

/// `routine` answered as `tool`'s result, or as not found when it is not
/// served here.
async fn answer_with(
    context: &ToolExecutionContext,
    tool: &str,
    routine: &Routine,
) -> AppResult<ToolResult> {
    view(context, routine)
        .await?
        .map_or_else(|| Ok(not_found()), |shown| ok_typed(tool, shown))
}

// ============================================================================
// list_routines
// ============================================================================

/// Lists the caller's routines, and says how one is set up in Dravr.
#[derive(Debug)]
pub struct ListRoutinesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ListRoutinesTool {
    fn definition(&self) -> Tool {
        let schema = object_schema(HashMap::<String, PropertySchema>::new(), None);
        answers_with::<ListRoutinesResult>(tool_definition(
            "list_routines",
            "List this person's Dravr routines: what Dravr does on its own, on a schedule or \
             after an activity, with each one's state, schedule, instruction and last run. \
             Routines are created and reworded only inside Dravr: `how_to_create` says how, so \
             relay it when asked to add or change one. Pause or resume with \
             `set_routine_state`; delete with `delete_routine`.",
            schema,
            annotations("List routines", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::READS_DATA
            | ToolCapabilities::PROFILE
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        tool_result_to_response(list_routines(&context, &args).await)
    }
}

async fn list_routines(context: &ToolExecutionContext, args: &Value) -> AppResult<ToolResult> {
    if asks_to_create_or_reword(args) {
        return set_up_in_dravr(context).await;
    }
    let repos = context.resources.repos();
    let owner = owner_of(context).await?;
    let zone = user_routines::owner_zone(repos, owner.user_id).await?;
    let mut listed = user_routines::listed(repos, owner).await?;
    // Stable: what the owner built stays oldest first under the built-ins.
    listed.sort_by_key(|listed| listed.routine.kind == RoutineKind::Custom);
    let routines: Vec<RoutineView> = listed
        .iter()
        .filter_map(|Listed { routine, last_run }| {
            RoutineView::of(routine, last_run.as_ref(), &zone)
        })
        .collect();
    ok_typed(
        "list_routines",
        ListRoutinesResult {
            routines,
            active_custom: user_routines::active_custom(repos, owner).await?,
            max_active_custom: MAX_ACTIVE_CUSTOM_ROUTINES,
            how_to_create: how_to_create(reads_roster(context).await?),
        },
    )
}

// ============================================================================
// set_routine_state
// ============================================================================

/// Pauses or resumes one routine of the caller's.
#[derive(Debug)]
pub struct SetRoutineStateTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for SetRoutineStateTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "routine_id".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("The routine's `id`, as `list_routines` gives it.".to_owned()),
                ..Default::default()
            },
        );
        properties.insert(
            "state".to_owned(),
            // No `enum`: the SDK type check reads every quoted lowercase word
            // of the generated types as a tool name. The two values are
            // named here, and any other is refused in band.
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Exactly `paused` to pause the routine, or `active` to resume it.".to_owned(),
                ),
                ..Default::default()
            },
        );
        let schema = object_schema(
            properties,
            Some(vec!["routine_id".to_owned(), "state".to_owned()]),
        );
        answers_with::<RoutineView>(tool_definition(
            "set_routine_state",
            "Pause or resume one routine, by the `id` `list_routines` gives. It changes nothing \
             else: a routine's wording, days and hour are changed only inside Dravr. At most 3 \
             routines built with Dravr may be active at once.",
            schema,
            annotations(
                "Pause or resume a routine",
                Effect::IdempotentWrite,
                Reach::Internal,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::WRITES_DATA
            | ToolCapabilities::PROFILE
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        tool_result_to_response(set_routine_state(&context, &args).await)
    }
}

/// The state `args` ask for; `None` for anything that is neither, which is
/// read as a request this surface does not serve.
fn asked_state(args: &Value) -> AppResult<Option<RoutineState>> {
    let given = args
        .get("state")
        .ok_or_else(|| AppError::invalid_input("missing required 'state' field"))?;
    Ok(match given.as_str() {
        Some("active") => Some(RoutineState::Active),
        Some("paused") => Some(RoutineState::Paused),
        _ => None,
    })
}

async fn set_routine_state(context: &ToolExecutionContext, args: &Value) -> AppResult<ToolResult> {
    const TOOL: &str = "set_routine_state";
    if unsupported_arguments(args, &["routine_id", "state"]) {
        return set_up_in_dravr(context).await;
    }
    let Some(asked) = asked_state(args)? else {
        return set_up_in_dravr(context).await;
    };
    let Some(id) = routine_id(args)? else {
        return Ok(not_found());
    };
    let repos = context.resources.repos();
    let owner = owner_of(context).await?;
    let Some(routine) = user_routines::served_outside(repos, owner, id).await? else {
        return Ok(not_found());
    };
    if routine.state == asked {
        // Nothing to do: nothing is written and nothing is reported.
        return answer_with(context, TOOL, &routine).await;
    }
    let paused = asked == RoutineState::Paused;
    let change = Change {
        paused: Some(paused),
        ..Change::default()
    };
    let written = user_routines::change(
        repos,
        context.resources.routine_scheduler(),
        owner,
        id,
        &change,
        origin(),
        Timestamp::now(),
    )
    .await?;
    match written {
        Written::Done(changed) => answer_with(context, TOOL, &changed).await,
        Written::Builtin(builtin) => set_builtin_state(context, &builtin, paused).await,
        Written::AtLimit { active } => Ok(at_limit(active)),
        // Only the unusual-break routine answers these two, and it is not
        // served here: it was not found above.
        Written::NotFound | Written::NeedsCard | Written::NoSuchSetting => Ok(not_found()),
        Written::Refused(refusal) => Err(AppError::internal(format!(
            "routine {id} no longer holds as a routine: {refusal:?}"
        ))),
    }
}

/// Pause or resume the built-in `routine` through the setting it encodes.
async fn set_builtin_state(
    context: &ToolExecutionContext,
    routine: &Routine,
    paused: bool,
) -> AppResult<ToolResult> {
    let Some(builtins) = context.resources.builtin_routines() else {
        return Ok(refused(
            "not_available_here",
            "not_available_here",
            "Built-in routines do not run on this server, so there is nothing to pause or \
             resume.",
        ));
    };
    match builtins.set_paused(routine, paused, origin()).await? {
        BuiltinChange::Done(changed) => answer_with(context, "set_routine_state", &changed).await,
        BuiltinChange::UseCheckInCadence => Ok(refused(
            "use_check_in_cadence",
            "use_check_in_cadence",
            "The check-in's rhythm is chosen in Dravr, in Settings under Routines.",
        )),
    }
}

/// The refusal of a resume that would pass the limit on active routines.
fn at_limit(active: u32) -> ToolResult {
    ToolResult::error(json!({
        "error_code": "routine_limit",
        "reason": "routine_limit",
        "error": format!(
            "{active} routines are already active, the most allowed: pause or delete one first."
        ),
        "active": active,
        "max": MAX_ACTIVE_CUSTOM_ROUTINES,
    }))
}

// ============================================================================
// delete_routine
// ============================================================================

/// Deletes one routine the caller built with Dravr, with its run history.
#[derive(Debug)]
pub struct DeleteRoutineTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for DeleteRoutineTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "routine_id".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some("The routine's `id`, as `list_routines` gives it.".to_owned()),
                ..Default::default()
            },
        );
        let schema = object_schema(properties, Some(vec!["routine_id".to_owned()]));
        answers_with::<DeleteRoutineResult>(tool_definition(
            "delete_routine",
            "Delete one routine the person built with Dravr, with its run history. This cannot \
             be undone: ask the person first. A built-in routine (the check-in, a human coach's \
             morning brief) is paused with `set_routine_state` instead.",
            schema,
            annotations("Delete a routine", Effect::Destructive, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::WRITES_DATA
            | ToolCapabilities::PROFILE
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        tool_result_to_response(delete_routine(&context, &args).await)
    }
}

async fn delete_routine(context: &ToolExecutionContext, args: &Value) -> AppResult<ToolResult> {
    if unsupported_arguments(args, &["routine_id"]) {
        return set_up_in_dravr(context).await;
    }
    let Some(id) = routine_id(args)? else {
        return Ok(not_found());
    };
    let repos = context.resources.repos();
    let owner = owner_of(context).await?;
    // Asked first: the service would delete the unusual-break routine, which
    // does not exist here.
    if user_routines::served_outside(repos, owner, id)
        .await?
        .is_none()
    {
        return Ok(not_found());
    }
    match user_routines::remove(repos, owner, id, origin()).await? {
        Removed::Deleted => ok_typed(
            "delete_routine",
            DeleteRoutineResult {
                deleted: true,
                routine_id: id.to_string(),
            },
        ),
        Removed::NotFound => Ok(not_found()),
        // Settings pauses a built-in in place of deleting it. A destructive
        // tool that quietly did something else would mislead, so this one
        // says where the pause is.
        Removed::Builtin(_) => Ok(refused(
            "built_in",
            "built_in",
            "A built-in routine is paused, not deleted: use `set_routine_state`.",
        )),
    }
}

// The list reads its caller's own routines and passes the title and the
// instruction they wrote through, and a pause or a resume answers with the
// same view. The two writes store no text: a state and a deletion, so a
// connection that read another member is still let through them.
crate::declare_security!(
    ListRoutinesTool => empty,
    reads: ToolData::own(&[]).with_athlete_text(),
);
crate::declare_security!(
    SetRoutineStateTool => empty,
    reads: ToolData::own(&[])
        .with_athlete_text()
        .writes(WriteKind::Structured),
);
crate::declare_security!(
    DeleteRoutineTool => IRREVERSIBLE,
    reads: ToolData::own(&[]).writes(WriteKind::Structured),
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outside_tool_is_told_three_outcomes_and_never_why_nothing_was_posted() {
        let told: Vec<(RunOutcome, OutsideOutcome)> = RunOutcome::ALL
            .into_iter()
            .map(|outcome| (outcome, outside_outcome(outcome)))
            .collect();
        assert_eq!(
            told,
            [
                (RunOutcome::Posted, OutsideOutcome::Posted),
                (RunOutcome::Withheld, OutsideOutcome::NothingPosted),
                (RunOutcome::Empty, OutsideOutcome::NothingPosted),
                (RunOutcome::Held, OutsideOutcome::Held),
                (RunOutcome::Skipped, OutsideOutcome::NothingPosted),
            ],
            "bug: an outcome is served in a way that tells nothing to report from nothing \
             readable"
        );
        assert_eq!(
            serde_json::to_value(outside_outcome(RunOutcome::Skipped)).ok(),
            Some(json!("nothing_posted")),
            "bug: the spelling an outside client was given changed"
        );
    }

    #[test]
    fn a_key_the_tool_does_not_take_is_a_request_it_does_not_serve() {
        let allowed = ["routine_id", "state"];
        assert!(
            !unsupported_arguments(&json!({ "routine_id": "x", "state": "paused" }), &allowed),
            "bug: the tool's own arguments are refused"
        );
        assert!(
            !unsupported_arguments(&Value::Null, &[]),
            "bug: a call with no arguments is refused"
        );
        for extra in ["instruction", "title", "days", "hour", "action", "prompt"] {
            assert!(
                unsupported_arguments(&json!({ "routine_id": "x", extra: "anything" }), &allowed),
                "bug: a call carrying `{extra}` is taken as a pause or a resume"
            );
        }
        assert!(
            unsupported_arguments(&json!("create a routine"), &allowed),
            "bug: arguments that are no object are taken as the tool's own"
        );
    }

    #[test]
    fn a_read_tool_ignores_an_argument_it_does_not_know_and_not_a_create() {
        for ignored in [
            "limit", "format", "until", "cursor", "since", "days", "action",
        ] {
            assert!(
                !asks_to_create_or_reword(&json!({ ignored: "anything" })),
                "bug: a read tool answers `{ignored}` with the way into Dravr"
            );
        }
        assert!(
            !asks_to_create_or_reword(&Value::Null),
            "bug: a read with no arguments is refused"
        );
        for asked in CREATE_OR_REWORD_ARGUMENTS {
            assert!(
                asks_to_create_or_reword(&json!({ "limit": 5, asked: "Sunday review" })),
                "bug: a read tool takes `{asked}` as if it could create or reword a routine"
            );
        }
        for cased in ["Title", "INSTRUCTION", "Hour"] {
            assert!(
                asks_to_create_or_reword(&json!({ cased: "Sunday review" })),
                "bug: `{cased}` gets past the read tool because of its case"
            );
        }
        assert!(
            asks_to_create_or_reword(&json!("create a routine")),
            "bug: arguments that are no object are read as a plain list"
        );
    }

    #[test]
    fn only_a_caller_who_reads_a_roster_is_told_the_coach_example() {
        let athlete = how_to_create(false);
        let coach = how_to_create(true);
        assert_eq!(
            athlete, SET_UP_IN_DRAVR,
            "bug: an athlete is told something other than the fixed text"
        );
        assert!(
            coach.starts_with(SET_UP_IN_DRAVR) && coach.ends_with(SET_UP_IN_DRAVR_COACH),
            "bug: a human coach is not told the fixed text followed by their own example"
        );
        assert!(
            !athlete.contains("human coach"),
            "bug: an athlete is told what a human coach can ask for"
        );
    }
}
