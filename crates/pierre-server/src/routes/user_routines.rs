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
//! - `PATCH /api/routines/{id}` — pause or resume it, move its days or hour
//!   (or, for a routine an activity fires, its sport and shortest activity),
//!   reword it, rename it, switch its push. Only the fields given move.
//! - `DELETE /api/routines/{id}` — delete a routine built with the agent,
//!   with its runs. A built-in is paused instead and answers `removed: false`.
//!   The unusual-break routine is deleted for real.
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
//! - **The unusual-break routine** (`baseline_nudge`) exists only once its
//!   owner turned it on from its card in chat, and that active row is their
//!   consent to the pattern it learns. A pause or a delete here withdraws
//!   it; there is no resume: `paused: false` answers `409` with the reason
//!   `needs_card`. Its hour can be moved while it is on. `standing_by` says
//!   it is on and reading nothing, because its owner shares their training
//!   with a human coach; the list's `baseline_available` says the caller has
//!   none and could ask their agent for one.
//!
//! ## What makes a routine fire
//!
//! `trigger` says it per row: `schedule` (days and an hour) or `activity`
//! (after each activity the caller syncs that `event` lets through). It is
//! fixed when the routine is created: days or an hour on an `activity`
//! routine, or `event` on a `schedule` one, answer `400` with the reason
//! `trigger_fixed`. The reaction to a synced workout is not listed: it has no
//! control of its own.
//!
//! ## Whom a routine is about
//!
//! `scope` says it per row: `me`, or, for a routine a human coach built,
//! `athlete` or `roster`. A routine about one athlete carries `subject`, the
//! athlete's id and roster name, while that athlete is a live member of a
//! group the caller coaches; `null` once they are not. Whether they share
//! anything with the caller is never read and never served: the roster
//! already shows who is on it, and nothing here says more. Neither can be
//! changed: a routine keeps whom it is about.
//!
//! ## Refusals
//!
//! `403` with `details.reason` `external_transport` for an outside client, an
//! API key included, on every route here; `400` for a field out of range or one
//! the routine has no such setting for; `404` for a routine that is not the
//! caller's, whoever's it is; `409` with `details.reason` `routine_limit` when
//! a resume would pass the limit (`details.active`, `details.max`), or
//! `use_check_in_cadence` as above.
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
use pierre_auth::auth::AuthResult;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::check_in::CHECK_IN_HOUR;
use pierre_core::models::{
    ActivityFilter, DraftRefusal, Routine, RoutineKind, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, Schedule, SportFamily, Weekdays, BASELINE_NUDGE_HOUR, EVENT_MIN_MINUTES,
    INSTRUCTION_CHARS, MAX_ACTIVE_CUSTOM_ROUTINES, MORNING_BRIEF_HOUR, NO_WAKE_BEFORE_HOUR,
    TITLE_MAX_CHARS,
};
use pierre_database::RepositoryRegistry;
use pierre_middleware::extractors::AuthenticatedUser;
use pierre_runtime_context::require_tenant;
use pierre_services::coach_sharing::self_coached;
use pierre_services::coached_athlete::on_roster;
use pierre_services::user_routines::{
    self, BuiltinChange, BuiltinRoutines, Change, ChangeOrigin, Listed, Owner, Removed,
    RoutineScheduler, Written,
};
use pierre_tool_runtime::first_party_tools::EXTERNAL_TRANSPORT_REASON;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::coach_brief::{change_brief, BriefChange};
use crate::routes::own_screens::served_to_outside_client;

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

/// What makes a routine fire, as the wire spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineTriggerKind {
    /// Days of the week at an hour of its owner's clock.
    Schedule,
    /// Each activity its owner syncs that its filter lets through.
    Activity,
}

/// A sport a routine an activity fires may be about, as the wire spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineSport {
    /// Running, on any surface.
    Running,
    /// Cycling, on any bike.
    Cycling,
    /// Swimming.
    Swimming,
}

impl RoutineSport {
    /// The family the filter reads activities by.
    const fn family(self) -> SportFamily {
        match self {
            Self::Running => SportFamily::Running,
            Self::Cycling => SportFamily::Cycling,
            Self::Swimming => SportFamily::Swimming,
        }
    }

    /// The sport a stored filter names; `None` for a family no filter holds.
    const fn of(family: SportFamily) -> Option<Self> {
        match family {
            SportFamily::Running => Some(Self::Running),
            SportFamily::Cycling => Some(Self::Cycling),
            SportFamily::Swimming => Some(Self::Swimming),
            SportFamily::Other => None,
        }
    }
}

/// Which activities fire a routine an activity fires: both `null` is every
/// one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineEvent {
    /// The sport; `null` for any.
    pub sport: Option<RoutineSport>,
    /// The shortest activity, in minutes: moving time for a ride or a road
    /// run, total time for any other; `null` for any.
    pub min_minutes: Option<u32>,
}

impl RoutineEvent {
    /// The filter as the wire shows it.
    fn of(filter: ActivityFilter) -> Self {
        Self {
            sport: filter.sport().and_then(RoutineSport::of),
            min_minutes: filter.min_minutes(),
        }
    }

    /// The filter it asks for.
    ///
    /// # Errors
    ///
    /// [`DraftRefusal::FilterOutOfRange`] for minutes outside
    /// [`EVENT_MIN_MINUTES`].
    fn filter(self) -> Result<ActivityFilter, DraftRefusal> {
        ActivityFilter::try_new(self.sport.map(RoutineSport::family), self.min_minutes)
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
    /// Its sport and shortest activity can be changed.
    pub event: bool,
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
        let on_activity = routine
            .trigger
            .is_some_and(|trigger| trigger.filter().is_some());
        if routine.kind == RoutineKind::BaselineNudge {
            // Pausing it withdraws its owner's consent, so there is no
            // resume: a new card turns it back on. It is deleted for real.
            return Self {
                pause: active,
                resume: false,
                days: false,
                hour: active,
                event: false,
                instruction: false,
                push: false,
                delete: true,
            };
        }
        Self {
            pause: active,
            resume: !active && (custom || brief),
            days: custom && !on_activity,
            hour: (custom && !on_activity) || brief,
            event: custom && on_activity,
            instruction: custom,
            push: custom,
            delete: custom,
        }
    }
}

/// The athlete a routine a coach built is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutineSubject {
    /// The athlete.
    pub athlete_user_id: Uuid,
    /// Their roster name.
    pub name: String,
}

impl RoutineSubject {
    /// The athlete `routine` is about, named while they are a live member
    /// of a group its owner coaches.
    ///
    /// `None` for a routine about anyone else, and once the athlete is off
    /// the roster. Their consent is not read.
    ///
    /// # Errors
    ///
    /// A database error when the roster or the member cannot be read.
    async fn of(repos: &RepositoryRegistry, routine: &Routine) -> AppResult<Option<Self>> {
        let (RoutineScope::Athlete, Some(athlete)) = (routine.scope, routine.subject) else {
            return Ok(None);
        };
        Ok(on_roster(repos, routine.owner_user_id, athlete)
            .await?
            .map(|seat| Self {
                athlete_user_id: athlete,
                name: seat.display_name,
            }))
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
    /// The athlete a routine about one is about, while they are on the
    /// caller's roster; `null` otherwise. Never whether they share.
    pub subject: Option<RoutineSubject>,
    /// `active` or `paused`.
    pub state: RoutineState,
    /// What makes it fire.
    pub trigger: RoutineTriggerKind,
    /// The activities that fire it; `null` for a scheduled routine.
    pub event: Option<RoutineEvent>,
    /// The days it fires on, Monday first; none for a check-in set to `off`
    /// and for a routine an activity fires.
    pub days: Vec<RoutineDay>,
    /// The hour of its owner's clock it fires at; `null` for a routine an
    /// activity fires.
    pub hour: Option<u32>,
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
    /// When it fires next; `null` while paused or not yet scheduled, and for
    /// a routine an activity fires.
    pub next_run: Option<Timestamp>,
    /// The unusual-break routine is on and standing by: its owner shares
    /// their training with a human coach, so it reads nothing and says
    /// nothing until that sharing ends. `false` for every other routine.
    pub standing_by: bool,
}

impl RoutineItem {
    /// `listed` as its owner, whose clock is `zone`, sees it, about
    /// `subject` when it is about an athlete still on their roster.
    /// `shares_with_coach` says whether its owner shares their training with
    /// a human coach now, which only the unusual-break routine reads.
    fn of(
        listed: Listed,
        zone: &Zone,
        subject: Option<RoutineSubject>,
        shares_with_coach: bool,
    ) -> Self {
        let Listed { routine, last_run } = listed;
        let schedule = routine.trigger.and_then(RoutineTrigger::schedule);
        let filter = routine.trigger.and_then(RoutineTrigger::filter);
        // A built-in with no schedule on its row (a check-in set to `off`)
        // still has the hour it would fire at.
        let default_hour = match routine.kind {
            RoutineKind::MorningBrief => MORNING_BRIEF_HOUR,
            RoutineKind::BaselineNudge => BASELINE_NUDGE_HOUR,
            // A group's digest and a commitment verdict are never listed.
            RoutineKind::CheckIn
            | RoutineKind::Custom
            | RoutineKind::ActivityLanded
            | RoutineKind::GroupDigest
            | RoutineKind::CommitmentVerdict => CHECK_IN_HOUR,
        };
        let days = schedule.map_or(Weekdays::NONE, Schedule::days);
        Self {
            id: routine.id,
            kind: routine.kind,
            title: routine.custom.as_ref().map(|custom| custom.title.clone()),
            scope: routine.scope,
            subject,
            state: routine.state,
            trigger: if filter.is_some() {
                RoutineTriggerKind::Activity
            } else {
                RoutineTriggerKind::Schedule
            },
            event: filter.map(RoutineEvent::of),
            days: RoutineDay::WEEK
                .into_iter()
                .filter(|day| days.contains(day.weekday()))
                .collect(),
            hour: filter
                .is_none()
                .then(|| schedule.map_or(default_hour, Schedule::hour)),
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
            standing_by: routine.kind == RoutineKind::BaselineNudge
                && routine.state == RoutineState::Active
                && shares_with_coach,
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
    /// The caller could turn the unusual-break routine on by asking their
    /// agent: they have none, and no human coach receives their training.
    /// Nothing of their training is read to say so.
    pub baseline_available: bool,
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
    /// The activities that fire it, whole: for a routine an activity fires.
    pub event: Option<RoutineEvent>,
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
            || self.event.is_some()
            || (days && self.days.is_some())
    }

    /// The change as the routines service applies it.
    ///
    /// # Errors
    ///
    /// [`DraftRefusal::FilterOutOfRange`] when `event` asks for a shortest
    /// activity outside [`EVENT_MIN_MINUTES`].
    fn change(&self) -> Result<Change, DraftRefusal> {
        Ok(Change {
            paused: self.paused,
            days: self.days.as_ref().map(|days| {
                let weekdays: Vec<Weekday> = days.iter().map(|day| day.weekday()).collect();
                Weekdays::of(&weekdays)
            }),
            hour: self.hour,
            filter: self.event.map(RoutineEvent::filter).transpose()?,
            instruction: self.instruction.clone(),
            title: self.title.clone(),
            push: self.push,
            asks: None,
        })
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
    /// The routines routes, served on Dravr's own screens; a caller reads and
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

/// Refuse an outside client. A routine carries its owner's own words, when
/// each check on them runs and, for a coach, the athlete it is about: Dravr's
/// own screens show it, and an AI tool its owner connected reads the ones it
/// may through the MCP tools.
///
/// # Errors
///
/// `PermissionDenied`, with the reason `external_transport`.
fn refuse_outside(auth: &AuthResult) -> AppResult<()> {
    if !served_to_outside_client(auth) {
        return Ok(());
    }
    let mut error = AppError::new(
        ErrorCode::PermissionDenied,
        "Your routines are read and changed in Dravr's own app or channels, not over this interface.",
    );
    error.details = Some(Box::new(json!({ "reason": EXTERNAL_TRANSPORT_REASON })));
    Err(error)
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
    refuse_outside(&auth)?;
    let owner = owner_of(&resources, &auth).await?;
    let zone = user_routines::owner_zone(repos, owner.user_id).await?;
    let mut listed = user_routines::listed(repos, owner).await?;
    // Stable: what the owner built stays oldest first under the built-ins,
    // which keep one order whenever each was created.
    listed.sort_by_key(|listed| listed.routine.kind.list_rank());
    // One membership read for the list: it says whether the unusual-break
    // routine stands by, and whether the caller could turn one on.
    let shares_with_coach = self_coached(repos, owner.user_id).await?.is_none();
    let has_nudge = listed
        .iter()
        .any(|listed| listed.routine.kind == RoutineKind::BaselineNudge);
    let mut routines = Vec::with_capacity(listed.len());
    for listed in listed {
        let subject = RoutineSubject::of(repos, &listed.routine).await?;
        routines.push(RoutineItem::of(listed, &zone, subject, shares_with_coach));
    }
    Ok(Json(RoutineList {
        routines,
        active_custom: user_routines::active_custom(repos, owner).await?,
        max_active_custom: MAX_ACTIVE_CUSTOM_ROUTINES,
        baseline_available: !has_nudge && !shares_with_coach,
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
    refuse_outside(&auth)?;
    let owner = owner_of(&resources, &auth).await?;
    let change = update.change().map_err(refused)?;
    let written = user_routines::change(
        repos,
        scheduler(&resources),
        owner,
        id,
        &change,
        ChangeOrigin::Dravr,
        Timestamp::now(),
    )
    .await?;
    let routine = match written {
        Written::Done(routine) => *routine,
        // Handed back untouched: a built-in is changed by the setting it encodes.
        Written::Builtin(routine) => change_builtin(&resources, &routine, &update).await?,
        Written::AtLimit { active } => return Err(at_limit(active)),
        Written::Refused(refusal) => return Err(refused(refusal)),
        Written::NeedsCard => return Err(needs_card()),
        Written::NoSuchSetting => return Err(AppError::invalid_input(
            "the unusual-break routine takes a pause, an hour and a delete; it checks every day",
        )),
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
    refuse_outside(&auth)?;
    let owner = owner_of(&resources, &auth).await?;
    let removed =
        user_routines::remove(&resources.common.repos, owner, id, ChangeOrigin::Dravr).await?;
    match removed {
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
    let subject = RoutineSubject::of(repos, &routine).await?;
    let shares_with_coach = routine.kind == RoutineKind::BaselineNudge
        && self_coached(repos, routine.owner_user_id).await?.is_none();
    Ok(RoutineItem::of(
        Listed { routine, last_run },
        &zone,
        subject,
        shares_with_coach,
    ))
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
                    "the morning brief takes a pause and an hour; it runs every day, on a schedule",
                ));
            }
            let change = BriefChange {
                paused: update.paused,
                hour: update.hour,
                reasons_off: None,
                muted: None,
            };
            change_brief(resources, routine, &change, ChangeOrigin::Dravr).await
        }
        RoutineKind::CheckIn => {
            if update.names_custom_setting(false) {
                return Err(AppError::invalid_input(
                    "the check-in has no instruction, title, push or activity trigger to change",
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
        // None is handed here: a custom routine and the unusual-break routine
        // are changed by the service, and the reaction to a synced workout,
        // a group's digest and a commitment verdict are never found for
        // their owner.
        RoutineKind::Custom
        | RoutineKind::ActivityLanded
        | RoutineKind::BaselineNudge
        | RoutineKind::GroupDigest
        | RoutineKind::CommitmentVerdict => Err(AppError::not_found("Routine")),
    }
}

/// Pause the built-in `routine` through the setting it encodes
/// ([`BuiltinRoutines::set_paused`], the path an AI tool its owner connected
/// pauses it by too). The routine as it now stands.
async fn pause_builtin(resources: &ServerContext, routine: &Routine) -> AppResult<Routine> {
    match resources
        .set_paused(routine, true, ChangeOrigin::Dravr)
        .await?
    {
        BuiltinChange::Done(paused) => Ok(*paused),
        // Only a resume is sent to the cadence.
        BuiltinChange::UseCheckInCadence => Err(use_check_in_cadence()),
    }
}

/// 409: the unusual-break routine is turned back on, or given an hour while
/// paused, only through a new card in chat, which states what it reads.
fn needs_card() -> AppError {
    let mut error = AppError::new(
        ErrorCode::ResourceLocked,
        "the unusual-break routine is turned back on from its card: ask your agent for it",
    );
    error.details = Some(Box::new(json!({ "reason": "needs_card" })));
    error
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

/// 400: what was asked for is not a routine, and which rule it breaks. A
/// setting of the trigger the routine does not have carries the reason
/// `trigger_fixed`.
fn refused(refusal: DraftRefusal) -> AppError {
    let (min, max) = (INSTRUCTION_CHARS.start(), INSTRUCTION_CHARS.end());
    let mut error = AppError::invalid_input(match refusal {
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
        DraftRefusal::FilterOutOfRange => format!(
            "the shortest activity must be {} to {} minutes",
            EVENT_MIN_MINUTES.start(),
            EVENT_MIN_MINUTES.end()
        ),
        DraftRefusal::TriggerMixed => {
            "a routine runs on a schedule or after an activity, set when it is created: \
             days and an hour belong to a scheduled one, a sport and a shortest activity to the other"
                .to_owned()
        }
        DraftRefusal::AsksAboutOthers => {
            "a routine about athletes reports to its owner: it cannot be one that asks a question"
                .to_owned()
        }
    });
    if refusal == DraftRefusal::TriggerMixed {
        error.details = Some(Box::new(json!({ "reason": "trigger_fixed" })));
    }
    error
}
