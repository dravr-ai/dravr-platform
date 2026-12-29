// ABOUTME: The coach's morning brief as To handle controls it: read and change it, and say an athlete was opened
// ABOUTME: A change records routine.paused, .modified or .dismissed; an open of a listed athlete records routine.acted

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach morning brief's routes (Routines P2, carnet#1791).
//!
//! - `GET /api/coach/brief` — the brief: whether it fires, its hour, what it
//!   leaves out, its last run and its next.
//! - `PUT /api/coach/brief` — pause or resume it, move its hour, switch
//!   reasons off, leave athletes out.
//! - `POST /api/coach/brief/opened` — the coach opened an athlete: counted as
//!   acting on that athlete's item when a brief in the last 24 hours listed
//!   them. Marking an item Handled counts the same way, from
//!   `POST /api/coach/attention/dismiss`.
//! - `GET /api/coach/brief/digest` — the morning digest as it stands now
//!   (carnet#1856): the day's check-ins and each proposal waiting on the
//!   coach, with its evidence and its « Valider » / « Garder » labels.
//! - `POST /api/coach/brief/decisions` — the coach's call on one athlete's
//!   proposal: `validate` publishes it, `keep` keeps their plan on every
//!   proposed date.
//!
//! Only a coach who may read a roster reaches any of them, and an outside
//! client, an API key included, reaches none. The brief is the
//! built-in routine the engine gives every coach; a coach the engine has not
//! reconciled yet gets theirs on first read.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_auth::auth::AuthResult;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{
    BriefSettings, Routine, RoutineKind, RoutineRun, RoutineScope, RoutineState, RoutineTrigger,
    RunOutcome, Schedule, TenantId, Weekdays, MORNING_BRIEF_HOUR, NO_WAKE_BEFORE_HOUR,
};
use pierre_database::repositories::{CoachReadSurface, NewBuiltinRoutine, RoutineChange};
use pierre_middleware::AuthenticatedUser;
use pierre_services::coach_attention::AttentionKind;
use pierre_services::coach_plan_draft::DraftState;
use pierre_services::locale::resolve_user_locale;
use pierre_services::user_routines::ChangeOrigin;
use pierre_tool_runtime::first_party_tools::EXTERNAL_TRANSPORT_REASON;
use pierre_tool_runtime::implementations::training_plans_output::CalendarPushOutcome;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::info;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::coach_roster::{roster_groups, RosterReader, RosterWindow};
use crate::routes::own_screens::served_to_outside_client;
use crate::services::coach_digest::{
    decide, read_digest, Decided, Decision, DigestView, DigestWords,
};
use crate::services::morning_brief::{record_acted, ActedOn};

/// The brief as To handle shows it.
#[derive(Debug, Serialize)]
pub struct BriefResponse {
    /// `active` or `paused`.
    pub state: RoutineState,
    /// The local hour it fires at (5–23).
    pub hour: u32,
    /// Attention reasons it does not check.
    pub reasons_off: Vec<String>,
    /// Athletes it does not list.
    pub muted: Vec<Uuid>,
    /// Its latest run; `None` before it first ran.
    pub last_run: Option<BriefRun>,
    /// When it fires next; `None` while paused or not yet scheduled.
    pub next_run: Option<Timestamp>,
}

/// One run of the brief.
#[derive(Debug, Serialize)]
pub struct BriefRun {
    /// When it ran.
    pub ran_at: Timestamp,
    /// What it did: `posted`, `withheld`, `empty`, `held` or `skipped`.
    pub outcome: RunOutcome,
    /// How many athletes it listed.
    pub items: u32,
    /// How many it left out because they don't share with the coach.
    pub not_sharing: u32,
    /// How many it left out because their data could not be read.
    pub unreadable: u32,
    /// How many it did not check for missed sessions (carnet#1792): one
    /// count, never split by why, so the coach cannot tell an athlete who
    /// switched the check off from one whose calendar could not be read.
    pub missed_unchecked: u32,
}

impl From<RoutineRun> for BriefRun {
    fn from(run: RoutineRun) -> Self {
        Self {
            ran_at: run.ran_at,
            outcome: run.outcome,
            items: run.items,
            not_sharing: run.left_out.not_sharing,
            unreadable: run.left_out.unreadable,
            missed_unchecked: run.left_out.missed_unchecked(),
        }
    }
}

/// `PUT /api/coach/brief`: each field changes that setting; an absent one
/// keeps it.
#[derive(Debug, Deserialize)]
pub struct BriefChange {
    /// Pause (`true`) or resume (`false`) it.
    pub paused: Option<bool>,
    /// The local hour it fires at, 5–23.
    pub hour: Option<u32>,
    /// The attention reasons it does not check, in full.
    pub reasons_off: Option<Vec<AttentionKind>>,
    /// The athletes it does not list, in full.
    pub muted: Option<Vec<Uuid>>,
}

/// `POST /api/coach/brief/opened`.
#[derive(Debug, Deserialize)]
pub struct OpenedRequest {
    /// The athlete the coach opened.
    pub athlete_user_id: Uuid,
}

/// `POST /api/coach/brief/decisions`.
#[derive(Debug, Deserialize)]
pub struct DecisionRequest {
    /// The athlete whose proposal the coach decides.
    pub athlete_user_id: Uuid,
    /// `validate` or `keep`.
    pub decision: Decision,
    /// The version of the proposal decided, as a lock-screen push named it
    /// (`dravr.proposal`): a proposal the coach saved again since is refused
    /// `409 proposal_changed`. Absent, the proposal waiting is decided.
    #[serde(default)]
    pub proposal: Option<String>,
}

/// What a decision did.
#[derive(Debug, Serialize)]
pub struct DecisionResponse {
    /// The decision as it landed: `validate` or `keep`.
    pub decision: Decision,
    /// The dates the proposal named, ascending.
    pub dates: Vec<CivilDate>,
    /// For `validate`: whether the athlete was told of the published plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub athlete_notified: Option<bool>,
    /// For `validate`: whether the athlete's room was told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_in_room: Option<bool>,
    /// For `validate`: the plan put on the athlete's calendar, or why not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calendar_push: Option<CalendarPushOutcome>,
    /// The digest as it stands after the decision.
    pub digest: DigestView,
}

/// The 409 of a validation the athlete's plan moved under.
#[derive(Debug, Serialize)]
struct DecisionConflict {
    /// `plan_publish_conflict`.
    error_code: &'static str,
    /// The refusal for an API caller.
    message: &'static str,
    /// The same code, as every refusal's `details.reason`.
    details: ConflictReason,
    /// The draft's standing, as the workspace's publish reports it.
    #[serde(flatten)]
    state: DraftState,
}

/// The `details` of a [`DecisionConflict`].
#[derive(Debug, Serialize)]
struct ConflictReason {
    /// `plan_publish_conflict`.
    reason: &'static str,
}

/// The code of a validation refused because the athlete's plan moved under
/// the draft: the workspace publish's own code.
const PLAN_PUBLISH_CONFLICT: &str = "plan_publish_conflict";

/// The reason of a decision refused because the proposal it names is not the
/// version waiting: the coach saved the draft again after the push.
const PROPOSAL_CHANGED: &str = "proposal_changed";

/// The refusal of the digest to an outside client: it carries athletes'
/// check-ins, wellness and the coach's drafts, read on Dravr's own surfaces.
fn digest_outside() -> AppError {
    let mut error = AppError::new(
        ErrorCode::PermissionDenied,
        "The morning digest is read in Dravr's own app or channels, not over this interface.",
    );
    error.details = Some(Box::new(json!({ "reason": EXTERNAL_TRANSPORT_REASON })));
    error
}

/// Refuse an outside client on the brief: its settings and its last run say
/// which athletes the coach leaves out and how many needed them.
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
        "The morning brief is read and changed in Dravr's own app or channels, not over this interface.",
    );
    error.details = Some(Box::new(json!({ "reason": EXTERNAL_TRANSPORT_REASON })));
    Err(error)
}

/// Mount-helper for the brief's routes.
#[derive(Debug)]
pub struct CoachBriefRoutes;

impl CoachBriefRoutes {
    /// The brief's routes, served on Dravr's own screens; only a coach who may
    /// read a roster reaches them.
    pub fn routes(resources: Arc<ServerContext>) -> Router {
        Router::new()
            .route("/api/coach/brief", get(handle_get).put(handle_put))
            .route("/api/coach/brief/opened", post(handle_opened))
            // LIMITATION(registre#1902): /api/coach/brief/digest has no caller in this tree until the native coach shell reads it
            .route("/api/coach/brief/digest", get(handle_digest))
            // LIMITATION(registre#1902): /api/coach/brief/decisions has no caller in this tree until the native coach shell sends it
            .route("/api/coach/brief/decisions", post(handle_decision))
            .with_state(resources)
    }
}

/// `GET /api/coach/brief`.
///
/// # Errors
///
/// 403 when the caller may not read a roster or is an outside client; the
/// repository error otherwise.
pub async fn handle_get(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    refuse_outside(&auth)?;
    let coach = auth.user_id;
    roster_groups(&resources.common.repos, coach).await?;
    let routine = coach_brief(&resources, coach).await?;
    let body = respond(&resources, &routine).await?;
    Ok((StatusCode::OK, Json(body)).into_response())
}

/// `PUT /api/coach/brief`.
///
/// # Errors
///
/// 403 when the caller may not read a roster or is an outside client, invalid
/// input for an hour before 05:00 or past 23; the repository error otherwise.
pub async fn handle_put(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(change): Json<BriefChange>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    refuse_outside(&auth)?;
    let coach = auth.user_id;
    roster_groups(&resources.common.repos, coach).await?;
    let routine = coach_brief(&resources, coach).await?;
    let updated = change_brief(&resources, &routine, &change, ChangeOrigin::Dravr).await?;
    let body = respond(&resources, &updated).await?;
    Ok((StatusCode::OK, Json(body)).into_response())
}

/// Apply `change` to the brief `routine` and schedule it afresh when its
/// state or hour moved: the one path a brief is changed by, from To handle,
/// from the Routines list and from an AI tool its coach connected alike
/// (`origin` says which). The brief as it now stands.
///
/// # Errors
///
/// Invalid input for an hour before 05:00 or past 23; the repository error
/// otherwise.
pub(crate) async fn change_brief(
    resources: &ServerContext,
    routine: &Routine,
    change: &BriefChange,
    origin: ChangeOrigin,
) -> AppResult<Routine> {
    if let Some(hour) = change.hour {
        if !(NO_WAKE_BEFORE_HOUR..24).contains(&hour) {
            return Err(AppError::invalid_input(format!(
                "hour must be {NO_WAKE_BEFORE_HOUR} to 23: nothing fires earlier"
            )));
        }
    }
    let repos = &resources.common.repos;
    let before = Current::of(routine);
    let after = before.changed_by(change);
    let now = Timestamp::now();
    let applied = RoutineChange {
        state: after.state,
        hour: after.hour,
        brief: after.brief.clone(),
    };
    repos
        .routines
        .update_routine(routine.tenant_id, routine.id, &applied, now)
        .await?;
    report_changes(routine, &before, &after, origin);
    if (after.state, after.hour) != (before.state, before.hour) {
        if let Some(engine) = resources.mcp.routines.get() {
            engine
                .reschedule(
                    routine.tenant_id,
                    routine.owner_user_id,
                    RoutineKind::MorningBrief,
                    now,
                )
                .await;
        }
    }
    repos
        .routines
        .routine(routine.tenant_id, routine.id)
        .await?
        .ok_or_else(|| AppError::not_found("Morning brief"))
}

/// `POST /api/coach/brief/opened` — 204 whether or not a brief listed them.
///
/// # Errors
///
/// 403 when the caller may not read a roster or is an outside client.
pub async fn handle_opened(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(body): Json<OpenedRequest>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    refuse_outside(&auth)?;
    let coach = auth.user_id;
    roster_groups(&resources.common.repos, coach).await?;
    record_acted(&resources, coach, body.athlete_user_id, ActedOn::Opened).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/coach/brief/digest`: the digest as the brief would carry it
/// now, in the coach's locale.
///
/// # Errors
///
/// 403 when the caller may not read a roster or is an outside client; the
/// repository error otherwise.
pub async fn handle_digest(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    if auth.acts_for_outside_client() {
        return Err(digest_outside());
    }
    let digest = current_digest(&resources, auth.user_id).await?;
    Ok((StatusCode::OK, Json(digest)).into_response())
}

/// `POST /api/coach/brief/decisions`: the coach's call on one athlete's
/// proposal, answered with the digest as it stands after it.
///
/// # Errors
///
/// 403 when the caller may not read a roster, may not act for the athlete,
/// or is an outside client; 404 `nothing_pending` when no proposal of the
/// athlete's waits on the coach; 409 `plan_publish_conflict` when the
/// athlete's plan moved under the draft (nothing published); 409
/// `proposal_changed` when the request names a `proposal` version that is no
/// longer the one waiting (nothing decided); the repository and publish
/// errors otherwise.
pub async fn handle_decision(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    Json(request): Json<DecisionRequest>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    roster_groups(&resources.common.repos, auth.user_id).await?;
    let decided = decide(
        &resources,
        &auth,
        request.athlete_user_id,
        request.decision,
        request.proposal.as_deref(),
    )
    .await?;
    let (dates, published) = match decided {
        Decided::Validated { dates, report } => (dates, Some(report)),
        Decided::Kept { dates } => (dates, None),
        Decided::Conflict(state) => {
            let body = DecisionConflict {
                error_code: PLAN_PUBLISH_CONFLICT,
                message: "The athlete's plan changed under this draft; open their workspace to \
                          publish over their changes",
                details: ConflictReason {
                    reason: PLAN_PUBLISH_CONFLICT,
                },
                state,
            };
            return Ok((StatusCode::CONFLICT, Json(body)).into_response());
        }
        Decided::ProposalChanged => {
            let mut error = AppError::new(
                ErrorCode::ResourceLocked,
                "This proposal changed since you were notified; open the brief to see it",
            );
            error.details = Some(Box::new(json!({ "reason": PROPOSAL_CHANGED })));
            return Err(error);
        }
        Decided::NothingPending => {
            let mut error = AppError::not_found("A proposal waiting on you for this athlete");
            error.details = Some(Box::new(json!({ "reason": "nothing_pending" })));
            return Err(error);
        }
        Decided::NotCoached => {
            let mut error = AppError::new(
                ErrorCode::PermissionDenied,
                "You do not coach this athlete, or they do not share their training with you",
            );
            error.details = Some(Box::new(json!({ "reason": "not_coached" })));
            return Err(error);
        }
    };
    let digest = current_digest(&resources, auth.user_id).await?;
    let response = DecisionResponse {
        decision: request.decision,
        dates,
        athlete_notified: published.as_ref().map(|r| r.published.athlete_notified),
        posted_in_room: published.as_ref().map(|r| r.room_post.in_room),
        calendar_push: published.map(|r| r.calendar_push),
        digest,
    };
    Ok((StatusCode::OK, Json(response)).into_response())
}

/// The digest of `coach`'s roster now, in their locale: the roster read as
/// To handle reads it, under the coach-read gate, recorded on each sharer's
/// log as Coach Home's.
async fn current_digest(resources: &Arc<ServerContext>, coach: Uuid) -> AppResult<DigestView> {
    let repos = &resources.common.repos;
    let groups = roster_groups(repos, coach).await?;
    let reader = RosterReader {
        coach,
        outside: false,
        surface: CoachReadSurface::Roster,
        for_model: false,
    };
    let roster = reader.read(resources, &groups, RosterWindow::ALL).await?;
    let now = Timestamp::now();
    let findings = read_digest(
        resources,
        coach,
        &roster.athletes,
        &roster.refused,
        CoachReadSurface::Roster,
        now,
    )
    .await;
    let locale = resolve_user_locale(repos.users.as_ref(), coach).await;
    let words = DigestWords {
        strings: &resources.mcp.messaging_strings_registry,
        locale: &locale,
    };
    Ok(findings.view(words))
}

/// What a brief's settings are, before or after a change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Current {
    state: RoutineState,
    hour: u32,
    brief: BriefSettings,
}

impl Current {
    /// What `routine` holds now. A brief always has a schedule; a stored row
    /// with none reads as the default hour.
    fn of(routine: &Routine) -> Self {
        let hour = routine
            .trigger
            .and_then(RoutineTrigger::schedule)
            .map_or(MORNING_BRIEF_HOUR, Schedule::hour);
        Self {
            state: routine.state,
            hour,
            brief: routine.brief.clone(),
        }
    }

    /// The settings once `change` is applied.
    fn changed_by(&self, change: &BriefChange) -> Self {
        let mut next = self.clone();
        if let Some(paused) = change.paused {
            next.state = if paused {
                RoutineState::Paused
            } else {
                RoutineState::Active
            };
        }
        if let Some(hour) = change.hour {
            next.hour = hour;
        }
        if let Some(reasons) = &change.reasons_off {
            // The brief never lists a stop (it only counts it), so switching
            // the stop off would be a setting that does nothing: it is dropped.
            let unique: BTreeSet<&str> = reasons
                .iter()
                .filter(|kind| **kind != AttentionKind::ConsentRevoked)
                .map(|kind| kind.as_str())
                .collect();
            next.brief.reasons_off = unique.into_iter().map(str::to_owned).collect();
        }
        if let Some(muted) = &change.muted {
            let unique: BTreeSet<Uuid> = muted.iter().copied().collect();
            next.brief.muted = unique.into_iter().collect();
        }
        next
    }
}

/// The coach's brief in their home tenant, created now when the engine has
/// not given them one yet.
async fn coach_brief(resources: &ServerContext, coach: Uuid) -> AppResult<Routine> {
    let repos = &resources.common.repos;
    let home: TenantId = repos
        .tenants
        .first_for_user(coach)
        .await?
        .ok_or_else(|| AppError::not_found("Your tenant"))?;
    if let Some(routine) = repos
        .routines
        .builtin_routine(home, coach, RoutineKind::MorningBrief)
        .await?
    {
        return Ok(routine);
    }
    let schedule = Schedule::try_new(Weekdays::EVERY_DAY, MORNING_BRIEF_HOUR)
        .ok_or_else(|| AppError::internal("the morning brief's default schedule is invalid"))?;
    let now = Timestamp::now();
    repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: home,
            owner: coach,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(schedule),
            at: now,
        })
        .await?;
    if let Some(engine) = resources.mcp.routines.get() {
        engine
            .reschedule(home, coach, RoutineKind::MorningBrief, now)
            .await;
    }
    repos
        .routines
        .builtin_routine(home, coach, RoutineKind::MorningBrief)
        .await?
        .ok_or_else(|| AppError::not_found("Morning brief"))
}

/// The response for `routine`, with its last run.
async fn respond(resources: &ServerContext, routine: &Routine) -> AppResult<BriefResponse> {
    let current = Current::of(routine);
    let last_run = resources
        .common
        .repos
        .routine_runs
        .last_run(routine.tenant_id, routine.id)
        .await?;
    Ok(BriefResponse {
        state: current.state,
        hour: current.hour,
        reasons_off: current.brief.reasons_off,
        muted: current.brief.muted,
        last_run: last_run.map(BriefRun::from),
        next_run: (current.state == RoutineState::Active)
            .then_some(routine.next_fire)
            .flatten(),
    })
}

/// Report what the coach changed: paused or resumed, a new hour, and each
/// athlete newly left out or reason newly switched off.
fn report_changes(routine: &Routine, before: &Current, after: &Current, origin: ChangeOrigin) {
    if after.state != before.state {
        info!(
            target: "notify",
            event = "routine.paused",
            user_id = %routine.owner_user_id,
            tenant_id = %routine.tenant_id,
            kind = routine.kind.as_str(),
            paused = after.state == RoutineState::Paused,
            via = origin.via(),
            "routine paused or resumed"
        );
    }
    if after.hour != before.hour {
        info!(
            target: "notify",
            event = "routine.modified",
            user_id = %routine.owner_user_id,
            tenant_id = %routine.tenant_id,
            kind = routine.kind.as_str(),
            field = "hour",
            "routine modified"
        );
    }
    let newly_muted = after
        .brief
        .muted
        .iter()
        .filter(|athlete| !before.brief.muted.contains(athlete))
        .count();
    let newly_off = after
        .brief
        .reasons_off
        .iter()
        .filter(|reason| !before.brief.reasons_off.contains(reason))
        .count();
    report_dismissed(routine, "athlete_muted", newly_muted);
    report_dismissed(routine, "reason_off", newly_off);
}

/// Report `count` parts of the brief's content the coach turned away, `what`.
fn report_dismissed(routine: &Routine, what: &str, count: usize) {
    for _ in 0..count {
        info!(
            target: "notify",
            event = "routine.dismissed",
            user_id = %routine.owner_user_id,
            tenant_id = %routine.tenant_id,
            kind = routine.kind.as_str(),
            what,
            "routine content turned away"
        );
    }
}
