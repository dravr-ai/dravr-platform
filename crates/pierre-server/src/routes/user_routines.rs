// ABOUTME: GET, PATCH and DELETE /api/routines — every routine a person has, built in or built with the agent
// ABOUTME: No create: a routine exists only once its card is confirmed in chat; a built-in is paused, never deleted

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A person's routines, as Settings lists them (carnet#1793).
//!
//! - `GET /api/routines` — every routine the caller has: the check-in and
//!   the morning brief beside the routines they built with the agent, each
//!   with when it last ran and how that ended, and where they stand against
//!   the limit on active ones.
//! - `PATCH /api/routines/{id}` — pause or resume it, move its days or hour,
//!   reword it, rename it, switch its push. Only the fields given move.
//! - `DELETE /api/routines/{id}` — delete a routine built with the agent,
//!   with its runs. A built-in is paused instead and answers `removed: false`.
//!
//! There is no `POST`: a routine is created only by the card its owner
//! confirms in chat.
//!
//! ## What each routine allows
//!
//! [`RoutineControls`] says it per row, so a client never decides from the
//! kind. A built-in is changed through the setting it encodes:
//!
//! - **The morning brief** takes a pause, a resume and an hour, through the
//!   path To handle changes it by.
//! - **The check-in** takes a pause, which sets its cadence to `off`. Its
//!   days, its hour and resuming it belong to the cadence setting: asked for
//!   here they answer `409` with the reason `use_check_in_cadence`.
//!
//! ## Refusals
//!
//! `400` for a field out of range or one the routine has no such setting
//! for; `404` for a routine that is not the caller's, whoever's it is; `409`
//! with `details.reason` `routine_limit` when a resume would pass the limit
//! (`details.active`, `details.max`), or `use_check_in_cadence` as above.
//!
//! ## Tenants
//!
//! Routines built with the agent and the brief live in the caller's home
//! tenant; the check-in lives in the tenant they act in. Both are read.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, patch};
use axum::{Json, Router};
use dravr_tronc::dates::{Timestamp, Weekday, Zone};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::check_in::CHECK_IN_HOUR;
use pierre_core::models::{
    CheckInCadence, DraftRefusal, Routine, RoutineKind, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, Weekdays, INSTRUCTION_CHARS, MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR,
    NO_WAKE_BEFORE_HOUR, TITLE_MAX_CHARS,
};
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::require_tenant;
use pierre_services::user_routines::{
    self, Change, Listed, Owner, Removed, RoutineScheduler, Written,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::check_in::store_cadence;
use crate::routes::coach_brief::{change_brief, BriefChange};

/// A day of the week, as the wire spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineDay {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

impl RoutineDay {
    /// Every day, Monday first: the order a routine's days are listed in.
    const WEEK: [Self; 7] = [
        Self::Mon,
        Self::Tue,
        Self::Wed,
        Self::Thu,
        Self::Fri,
        Self::Sat,
        Self::Sun,
    ];

    /// The weekday it names.
    const fn weekday(self) -> Weekday {
        match self {
            Self::Mon => Weekday::Mon,
            Self::Tue => Weekday::Tue,
            Self::Wed => Weekday::Wed,
            Self::Thu => Weekday::Thu,
            Self::Fri => Weekday::Fri,
            Self::Sat => Weekday::Sat,
            Self::Sun => Weekday::Sun,
        }
    }
}

/// A routine's last run.
#[derive(Debug, Serialize)]
pub struct RoutineLastRun {
    /// When it ran.
    pub ran_at: Timestamp,
    /// What it did: `posted`, `withheld`, `empty`, `held` or `skipped`.
    pub outcome: RunOutcome,
}

/// What the caller may do to one routine.
// One flag per control the client draws: a set of independent switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RoutineControls {
    /// It can be paused.
    pub pause: bool,
    /// It can be resumed.
    pub resume: bool,
    /// Its days can be changed.
    pub days: bool,
    /// Its hour can be changed.
    pub hour: bool,
    /// Its instruction and title can be changed.
    pub instruction: bool,
    /// Its push can be switched.
    pub push: bool,
    /// It can be deleted; a built-in is paused instead.
    pub delete: bool,
}

impl RoutineControls {
    /// What `routine` allows.
    fn of(routine: &Routine) -> Self {
        let active = routine.state == RoutineState::Active;
        let (custom, brief) = (
            routine.kind == RoutineKind::Custom,
            routine.kind == RoutineKind::MorningBrief,
        );
        Self {
            pause: active,
            resume: !active && (custom || brief),
            days: custom,
            hour: custom || brief,
            instruction: custom,
            push: custom,
            delete: custom,
        }
    }
}

/// One routine of the caller's.
#[derive(Debug, Serialize)]
pub struct RoutineItem {
    /// The routine's id.
    pub id: Uuid,
    /// What it is.
    pub kind: RoutineKind,
    /// What its owner calls it; `null` for a built-in, named from its kind.
    pub title: Option<String>,
    /// Whom it speaks about.
    pub scope: RoutineScope,
    /// `active` or `paused`.
    pub state: RoutineState,
    /// The days it fires on, Monday first; none for a check-in set to `off`.
    pub days: Vec<RoutineDay>,
    /// The hour of its owner's clock it fires at.
    pub hour: u32,
    /// The IANA zone that hour is read on; `UTC` when its owner has set none.
    pub zone: String,
    /// What a routine built with the agent runs; `null` for a built-in.
    pub instruction: Option<String>,
    /// It asks its owner a question, so it always posts.
    pub asks: bool,
    /// Its reply pushes its owner's phone when it lands in the app.
    pub push: bool,
    /// What the caller may do to it.
    pub controls: RoutineControls,
    /// Its latest run; `null` before it first ran.
    pub last_run: Option<RoutineLastRun>,
    /// When it fires next; `null` while paused or not yet scheduled.
    pub next_run: Option<Timestamp>,
}

impl RoutineItem {
    /// `listed` as its owner, whose clock is `zone`, sees it.
    fn of(listed: Listed, zone: &Zone) -> Self {
        let Listed { routine, last_run } = listed;
        let schedule = routine.trigger.map(|trigger| match trigger {
            RoutineTrigger::Schedule(schedule) => schedule,
        });
        // A built-in with no schedule on its row (a check-in set to `off`)
        // still has the hour it would fire at.
        let default_hour = match routine.kind {
            RoutineKind::MorningBrief => MORNING_BRIEF_HOUR,
            RoutineKind::CheckIn | RoutineKind::Custom => CHECK_IN_HOUR,
        };
        let days = schedule.map_or(Weekdays::NONE, |schedule| schedule.days());
        Self {
            id: routine.id,
            kind: routine.kind,
            title: routine.custom.as_ref().map(|custom| custom.title.clone()),
            scope: routine.scope,
            state: routine.state,
            days: RoutineDay::WEEK
                .into_iter()
                .filter(|day| days.contains(day.weekday()))
                .collect(),
            hour: schedule.map_or(default_hour, |schedule| schedule.hour()),
            zone: zone.name().to_owned(),
            instruction: routine
                .custom
                .as_ref()
                .map(|custom| custom.instruction.clone()),
            asks: routine.custom.as_ref().is_some_and(|custom| custom.asks),
            // A brief pushes its coach; a check-in never does.
            push: routine
                .custom
                .as_ref()
                .map_or(routine.kind == RoutineKind::MorningBrief, |custom| {
                    custom.push
                }),
            controls: RoutineControls::of(&routine),
            last_run: last_run.map(|run| RoutineLastRun {
                ran_at: run.ran_at,
                outcome: run.outcome,
            }),
            next_run: (routine.state == RoutineState::Active)
                .then_some(routine.next_fire)
                .flatten(),
        }
    }
}

/// `GET /api/routines`.
#[derive(Debug, Serialize)]
pub struct RoutineList {
    /// Every routine the caller has: the built-ins first, then what they
    /// built, oldest first.
    pub routines: Vec<RoutineItem>,
    /// How many routines built with the agent they have active.
    pub active_custom: u32,
    /// The most that may be active at once.
    pub max_active_custom: u32,
}

/// `PATCH /api/routines/{id}`: each field changes that setting; an absent
/// one keeps it.
#[derive(Debug, Deserialize)]
pub struct RoutineUpdate {
    /// Pause (`true`) or resume (`false`) it.
    pub paused: Option<bool>,
    /// The days it fires on.
    pub days: Option<Vec<RoutineDay>>,
    /// The hour of its owner's clock it fires at, 5 to 23.
    pub hour: Option<u32>,
    /// What it runs.
    pub instruction: Option<String>,
    /// What its owner calls it.
    pub title: Option<String>,
    /// Whether its reply pushes its owner's phone.
    pub push: Option<bool>,
}

impl RoutineUpdate {
    /// Whether it asks for a setting only a routine built with the agent
    /// has, or, with `days`, its days too.
    const fn names_custom_setting(&self, days: bool) -> bool {
        self.instruction.is_some()
            || self.title.is_some()
            || self.push.is_some()
            || (days && self.days.is_some())
    }

    /// The change as the routines service applies it.
    fn change(&self) -> Change {
        Change {
            paused: self.paused,
            days: self.days.as_ref().map(|days| {
                let weekdays: Vec<Weekday> = days.iter().map(|day| day.weekday()).collect();
                Weekdays::of(&weekdays)
            }),
            hour: self.hour,
            instruction: self.instruction.clone(),
            title: self.title.clone(),
            push: self.push,
            asks: None,
        }
    }
}

/// `DELETE /api/routines/{id}`.
#[derive(Debug, Serialize)]
pub struct RoutineRemoval {
    /// Whether the routine is gone. `false` for a built-in, which was paused.
    pub removed: bool,
    /// The built-in as it now stands, paused; `null` for a deleted routine.
    pub routine: Option<RoutineItem>,
}

/// Mount-helper for the routines routes.
#[derive(Debug)]
pub struct UserRoutinesRoutes;

impl UserRoutinesRoutes {
    /// The routines routes. Each requires a session; a caller reads and
    /// changes only their own routines.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route("/api/routines", get(handle_list))
            .route(
                "/api/routines/{id}",
                patch(handle_update).delete(handle_remove),
            )
            .with_state(resources)
    }
}

/// The caller as the routines service knows them: acting in the request's
/// tenant, at home in their first.
async fn owner_of(resources: &Arc<ServerContext>, auth: &AuthenticatedUser) -> AppResult<Owner> {
    let acting = require_tenant(resources, auth).await?;
    Owner::resolve(&resources.common.repos, auth.user_id, acting).await
}

/// The engine as the routines service wakes through it, once installed.
fn scheduler(resources: &ServerContext) -> Option<&dyn RoutineScheduler> {
    resources
        .mcp
        .routines
        .get()
        .map(|engine| -> &dyn RoutineScheduler { engine.as_ref() })
}

/// `GET /api/routines`.
async fn handle_list(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> AppResult<Json<RoutineList>> {
    let repos = &resources.common.repos;
    let owner = owner_of(&resources, &auth).await?;
    let zone = user_routines::owner_zone(repos, owner.user_id).await?;
    let mut listed = user_routines::listed(repos, owner).await?;
    // Stable: what the owner built stays oldest first under the built-ins.
    listed.sort_by_key(|listed| listed.routine.kind == RoutineKind::Custom);
    Ok(Json(RoutineList {
        routines: listed
            .into_iter()
            .map(|listed| RoutineItem::of(listed, &zone))
            .collect(),
        active_custom: user_routines::active_custom(repos, owner).await?,
        max_active_custom: MAX_ACTIVE_CUSTOM_ROUTINES,
    }))
}

/// `PATCH /api/routines/{id}`.
async fn handle_update(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(id): Path<Uuid>,
    Json(update): Json<RoutineUpdate>,
) -> AppResult<Json<RoutineItem>> {
    let repos = &resources.common.repos;
    let owner = owner_of(&resources, &auth).await?;
    let written = user_routines::change(
        repos,
        scheduler(&resources),
        owner,
        id,
        &update.change(),
        Timestamp::now(),
    )
    .await?;
    let routine = match written {
        Written::Done(routine) => *routine,
        // Handed back untouched: a built-in is changed by the setting it encodes.
        Written::Builtin(routine) => change_builtin(&resources, &routine, &update).await?,
        Written::AtLimit { active } => return Err(at_limit(active)),
        Written::Refused(refusal) => return Err(refused(refusal)),
        Written::NotFound => return Err(AppError::not_found("Routine")),
    };
    Ok(Json(item(&resources, routine).await?))
}

/// `DELETE /api/routines/{id}`.
async fn handle_remove(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<RoutineRemoval>> {
    let owner = owner_of(&resources, &auth).await?;
    match user_routines::remove(&resources.common.repos, owner, id).await? {
        Removed::Deleted => Ok(Json(RoutineRemoval {
            removed: true,
            routine: None,
        })),
        Removed::Builtin(routine) => {
            let paused = pause_builtin(&resources, &routine).await?;
            Ok(Json(RoutineRemoval {
                removed: false,
                routine: Some(item(&resources, paused).await?),
            }))
        }
        Removed::NotFound => Err(AppError::not_found("Routine")),
    }
}

/// `routine` as the list shows it, with its last run.
async fn item(resources: &ServerContext, routine: Routine) -> AppResult<RoutineItem> {
    let repos = &resources.common.repos;
    let zone = user_routines::owner_zone(repos, routine.owner_user_id).await?;
    let last_run = repos
        .routine_runs
        .last_run(routine.tenant_id, routine.id)
        .await?;
    Ok(RoutineItem::of(Listed { routine, last_run }, &zone))
}

/// Apply `update` to the built-in `routine` through the setting it encodes.
async fn change_builtin(
    resources: &ServerContext,
    routine: &Routine,
    update: &RoutineUpdate,
) -> AppResult<Routine> {
    match routine.kind {
        RoutineKind::MorningBrief => {
            if update.names_custom_setting(true) {
                return Err(AppError::invalid_input(
                    "the morning brief takes a pause and an hour; it runs every day",
                ));
            }
            let change = BriefChange {
                paused: update.paused,
                hour: update.hour,
                reasons_off: None,
                muted: None,
            };
            change_brief(resources, routine, &change).await
        }
        RoutineKind::CheckIn => {
            if update.names_custom_setting(false) {
                return Err(AppError::invalid_input(
                    "the check-in has no instruction, title or push to change",
                ));
            }
            if update.paused == Some(false) || update.days.is_some() || update.hour.is_some() {
                return Err(use_check_in_cadence());
            }
            if update.paused == Some(true) {
                return pause_builtin(resources, routine).await;
            }
            Ok(routine.clone())
        }
        RoutineKind::Custom => Err(AppError::not_found("Routine")),
    }
}

/// Pause the built-in `routine` through the setting it encodes: the brief's
/// own change, or a check-in cadence of `off`. The routine as it now stands.
async fn pause_builtin(resources: &ServerContext, routine: &Routine) -> AppResult<Routine> {
    if routine.state == RoutineState::Paused {
        return Ok(routine.clone());
    }
    match routine.kind {
        RoutineKind::MorningBrief => {
            let pause = BriefChange {
                paused: Some(true),
                hour: None,
                reasons_off: None,
                muted: None,
            };
            change_brief(resources, routine, &pause).await
        }
        RoutineKind::CheckIn => {
            store_cadence(
                resources,
                routine.tenant_id,
                routine.owner_user_id,
                CheckInCadence::Off,
            )
            .await?;
            info!(
                target: "notify",
                event = "routine.paused",
                user_id = %routine.owner_user_id,
                tenant_id = %routine.tenant_id,
                kind = routine.kind.as_str(),
                paused = true,
                "routine paused or resumed"
            );
            resources
                .common
                .repos
                .routines
                .routine(routine.tenant_id, routine.id)
                .await?
                .ok_or_else(|| AppError::not_found("Routine"))
        }
        RoutineKind::Custom => Err(AppError::not_found("Routine")),
    }
}

/// 409: resuming would pass the limit on active routines.
fn at_limit(active: u32) -> AppError {
    let mut error = AppError::new(
        ErrorCode::ResourceLocked,
        format!(
            "{active} routines are already active, the most allowed: pause or delete one first"
        ),
    );
    error.details = Some(Box::new(json!({
        "reason": "routine_limit",
        "active": active,
        "max": MAX_ACTIVE_CUSTOM_ROUTINES,
    })));
    error
}

/// 409: the check-in's days, hour and resume belong to its cadence setting.
fn use_check_in_cadence() -> AppError {
    let mut error = AppError::new(
        ErrorCode::ResourceLocked,
        "the check-in's days and hour follow its cadence: change the cadence to resume or move it",
    );
    error.details = Some(Box::new(json!({ "reason": "use_check_in_cadence" })));
    error
}

/// 400: what was asked for is not a routine, and which rule it breaks.
fn refused(refusal: DraftRefusal) -> AppError {
    let (min, max) = (INSTRUCTION_CHARS.start(), INSTRUCTION_CHARS.end());
    AppError::invalid_input(match refusal {
        DraftRefusal::NoDay => "days must name at least one day of the week".to_owned(),
        DraftRefusal::HourOutOfRange => {
            format!("hour must be {NO_WAKE_BEFORE_HOUR} to 23: nothing fires earlier")
        }
        DraftRefusal::InstructionTooShort | DraftRefusal::InstructionTooLong => {
            format!("instruction must be {min} to {max} characters")
        }
        DraftRefusal::NotPlainText => {
            "instruction and title must be plain text, with no code fence".to_owned()
        }
        DraftRefusal::TitleTooLong => {
            format!("title must be at most {TITLE_MAX_CHARS} characters")
        }
        DraftRefusal::ScopeUnavailable => {
            "routines about other people are not available".to_owned()
        }
    })
}
