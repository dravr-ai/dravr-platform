// ABOUTME: The athlete's notices of their plan and their watch — proposal approved, coach silent at 15 h, push failed, nothing synced
// ABOUTME: Each claims its row before it sends, so it is told once without nagging; the push failure also tells the athlete's human coaches

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # What happened, told once (carnet#1858)
//!
//! Four things happen to an athlete's plan without the athlete doing anything:
//!
//! - **The coach approved a proposal** ([`tell_proposal_approved`]): the
//!   session they validated, and whether the watch already holds it.
//! - **The coach did not answer by 15 h** ([`tell_coach_silent`]): the plan
//!   stays as it was, and the athlete is told once, with what to do if the
//!   session does not go well.
//! - **The session did not reach the watch** ([`tell_watch_push_failed`]):
//!   the cause (sign in again, or the provider refused), what the watch
//!   keeps, and each human coach the athlete shares with is told. A push that
//!   lands re-arms it ([`watch_push_landed`]).
//! - **Nothing synced after a planned session by the evening**
//!   ([`ask_unsynced_sessions`]): one question, asked once per planned day,
//!   with the athlete's answer recorded once ([`record_session_sync_answer`]).
//!
//! Each notice claims a row in `athlete_notice_claims` before it is sent, and
//! only the claim's winner sends it: a restart, a second instance or two paths
//! reaching the same event never tell the athlete twice. Each is best-effort;
//! what it reports has already happened and stands.
//!
//! The words are the catalogue's, rendered in the athlete's locale; nothing
//! here writes a sentence, and nothing of the athlete's health goes in one.

use std::sync::Arc;

use dravr_tronc::dates::civil_clock::{clock_date, day_start_utc};
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{NotificationRoom, TenantId};
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::parse_plan_date;
use pierre_notifications::events::{WATCH_PUSH_CAUSE_RECONNECT, WATCH_PUSH_CAUSE_REFUSED};
use pierre_notifications::triggers::{
    trigger_plan_proposal_approved, trigger_plan_proposal_coach_silent, trigger_session_not_synced,
    trigger_watch_push_failed, trigger_watch_push_failed_coach, LinkPlatform, ProposalApproval,
};
use pierre_notifications::{NotificationService, TenantId as NoticeTenantId};
use pierre_providers::backend_resolver::{brand_name, user_facing_name};
use pierre_providers::ProviderRegistry;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::athlete_clock::athlete_zone;
use crate::coach_plan_notice::{coach_name, notice_tenant};
use crate::coach_sharing::sharing_coaches;
use crate::delegated_connections::person_name;

/// The claim kind of a proposal's approval; its subject is the proposal's id.
pub const KIND_PROPOSAL_APPROVED: &str = "plan_proposal_approved";
/// The claim kind of a coach's silence; its subject is the proposal's id.
pub const KIND_COACH_SILENT: &str = "plan_proposal_coach_silent";
/// The claim kind of a failed watch push; its subject is the provider.
pub const KIND_WATCH_PUSH_FAILED: &str = "watch_push_failed";
/// The claim kind of the unsynced-session question; its subject is the
/// planned day, `YYYY-MM-DD`.
pub const KIND_SESSION_NOT_SYNCED: &str = "session_not_synced";

/// The hour of the athlete's own day from which a session that never synced
/// is asked about: the evening.
pub const EVENING_HOUR: i64 = 20;

/// Answer to the unsynced-session question: they did not do it.
pub const ANSWER_NOT_DONE: &str = "not_done";
/// Answer: they did it without the watch.
pub const ANSWER_DONE_WITHOUT_WATCH: &str = "done_without_watch";
/// Answer: they went to look in the watch's own app.
pub const ANSWER_OPENED_PROVIDER_APP: &str = "opened_provider_app";

/// The answers the question takes, as the notification's buttons spell them.
pub const SESSION_SYNC_ANSWERS: [&str; 3] = [
    ANSWER_NOT_DONE,
    ANSWER_DONE_WITHOUT_WATCH,
    ANSWER_OPENED_PROVIDER_APP,
];

const MS_PER_HOUR: i64 = 3_600_000;

/// What a coach's decision on a proposal tells the athlete.
#[derive(Debug, Clone, Copy)]
pub struct ProposalNotice<'a> {
    /// The athlete's own tenant.
    pub tenant: TenantId,
    /// The athlete.
    pub athlete: Uuid,
    /// The proposal; the notice is told once per proposal.
    pub proposal_id: &'a str,
    /// The human coach who decided, or whose silence is told.
    pub coach: Uuid,
    /// The session the proposal was about, as it wrote it (`3 × 8`).
    pub session: &'a str,
    /// The athlete's watch already holds the session.
    pub watch_updated: bool,
    /// The thread whose proposal card the decision updated.
    pub conversation_id: &'a str,
    /// The room the thread belongs to: its door decides where the notice goes.
    pub room: NotificationRoom,
}

/// Claim (`kind`, `subject`) for the athlete: `true` for the one caller whose
/// claim stands. A claim that cannot be written sends nothing (logged).
async fn claim(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    athlete: Uuid,
    kind: &str,
    subject: &str,
) -> bool {
    match repos
        .athlete_notice_claims
        .claim(tenant, athlete, kind, subject, Timestamp::now())
        .await
    {
        Ok(claimed) => claimed,
        Err(e) => {
            warn!(user_id = %athlete, kind, error = %e, "Failed to claim an athlete notice");
            false
        }
    }
}

/// Tell the athlete their human coach approved the proposal in `notice`.
///
/// Told once per proposal. Returns whether the notice was dispatched: `false`
/// with no notification service, for a proposal already told, or when the
/// coach's account cannot be read.
///
/// LIMITATION(registre#1899): the pending proposal and the coach's « Valider »
/// land with carnet#1856, which is what calls this; no path decides a
/// proposal yet.
pub async fn tell_proposal_approved(
    repos: &RepositoryRegistry,
    notifications: Option<&Arc<NotificationService>>,
    notice: &ProposalNotice<'_>,
) -> bool {
    let Some(service) = notifications else {
        return false;
    };
    let Some(name) = coach_name(repos, notice.coach).await else {
        return false;
    };
    if !claim(
        repos,
        notice.tenant,
        notice.athlete,
        KIND_PROPOSAL_APPROVED,
        notice.proposal_id,
    )
    .await
    {
        return false;
    }
    trigger_plan_proposal_approved(
        service,
        notice.athlete,
        notice_tenant(notice.tenant),
        &ProposalApproval {
            coach_name: &name,
            session: notice.session,
            watch_updated: notice.watch_updated,
            conversation_id: notice.conversation_id,
        },
        notice.room,
    );
    true
}

/// Tell the athlete their human coach had not answered the proposal in
/// `notice` by the default hour, so the plan stays as it was.
///
/// Told once per proposal; a proposal the coach approved before is told no
/// silence. Returns whether the notice was dispatched.
///
/// LIMITATION(registre#1899): the 15 h default lands with carnet#1856, which
/// is what calls this; no path times a proposal out yet.
pub async fn tell_coach_silent(
    repos: &RepositoryRegistry,
    notifications: Option<&Arc<NotificationService>>,
    notice: &ProposalNotice<'_>,
) -> bool {
    let Some(service) = notifications else {
        return false;
    };
    let Some(name) = coach_name(repos, notice.coach).await else {
        return false;
    };
    if !claim(
        repos,
        notice.tenant,
        notice.athlete,
        KIND_COACH_SILENT,
        notice.proposal_id,
    )
    .await
    {
        return false;
    }
    trigger_plan_proposal_coach_silent(
        service,
        notice.athlete,
        notice_tenant(notice.tenant),
        &name,
        notice.conversation_id,
        notice.room,
    );
    true
}

/// Why a session did not reach the watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushFailure {
    /// The connection needs the athlete to sign in again.
    Reconnect,
    /// The provider refused the write.
    Refused,
}

impl PushFailure {
    /// The cause as the notice carries it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reconnect => WATCH_PUSH_CAUSE_RECONNECT,
            Self::Refused => WATCH_PUSH_CAUSE_REFUSED,
        }
    }
}

/// A plan push that did not reach the athlete's watch.
#[derive(Debug, Clone, Copy)]
pub struct FailedPush<'a> {
    /// The athlete's own tenant.
    pub tenant: TenantId,
    /// The athlete whose watch missed the session.
    pub athlete: Uuid,
    /// The backend the push wrote, as the ledger files it.
    pub backend: &'a str,
    /// Why it did not land.
    pub cause: PushFailure,
}

/// Whether `backend` is a watch's own service: a push-only provider, the one
/// the watch pulls its workouts from (Garmin).
fn is_watch_service(registry: &ProviderRegistry, backend: &str) -> bool {
    registry
        .get_capabilities(backend)
        .is_some_and(|caps| caps.is_push_only())
}

/// Tell the athlete the session did not reach their watch, and each human
/// coach they share their training with.
///
/// Told once per provider until a push lands again ([`watch_push_landed`]).
/// Only a watch's own service is told: a calendar that is not a watch carries
/// no promise about the watch. Returns whether the athlete was told.
///
/// LIMITATION(registre#1900): the resend on reconnection — the notice says the
/// next update of the plan sends the session again, because no reconnect path
/// re-runs the push yet.
pub async fn tell_watch_push_failed(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    notifications: Option<&Arc<NotificationService>>,
    push: &FailedPush<'_>,
) -> bool {
    let provider = user_facing_name(push.backend);
    if !is_watch_service(registry, push.backend) {
        return false;
    }
    let Some(service) = notifications else {
        return false;
    };
    if !claim(
        repos,
        push.tenant,
        push.athlete,
        KIND_WATCH_PUSH_FAILED,
        provider,
    )
    .await
    {
        return false;
    }
    let brand = brand_name(registry, push.backend).unwrap_or(provider);
    trigger_watch_push_failed(
        service,
        push.athlete,
        notice_tenant(push.tenant),
        LinkPlatform {
            provider,
            name: brand,
        },
        push.cause.as_str(),
    );
    tell_coaches_of_failed_push(repos, service, push, brand).await;
    true
}

/// One notice to each human coach the athlete shares with.
async fn tell_coaches_of_failed_push(
    repos: &RepositoryRegistry,
    service: &Arc<NotificationService>,
    push: &FailedPush<'_>,
    brand: &str,
) {
    let coaches = sharing_coaches(repos, push.athlete, push.tenant).await;
    if coaches.is_empty() {
        return;
    }
    let athlete_name = match repos.users.get_global(push.athlete).await {
        Ok(Some(user)) => person_name(&user),
        Ok(None) => return,
        Err(e) => {
            warn!(user_id = %push.athlete, error = %e, "Watch push notice: the athlete is unreadable; the coaches are not told");
            return;
        }
    };
    let mut told: Vec<Uuid> = Vec::new();
    for sharing in &coaches {
        if told.contains(&sharing.coach.id) {
            continue;
        }
        let Ok(tenant) = Uuid::parse_str(&sharing.group.tenant_id) else {
            warn!(group_id = %sharing.group.id, "Watch push notice: the group's tenant is not an id; its coach is not told");
            continue;
        };
        told.push(sharing.coach.id);
        trigger_watch_push_failed_coach(
            service,
            sharing.coach.id,
            NoticeTenantId(tenant),
            push.athlete,
            &athlete_name,
            brand,
        );
    }
}

/// A push of the athlete's plan through `backend` landed: re-arm the notice,
/// so the next failure is told. Best-effort.
pub async fn watch_push_landed(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    athlete: Uuid,
    backend: &str,
) {
    if let Err(e) = repos
        .athlete_notice_claims
        .release(
            tenant,
            athlete,
            KIND_WATCH_PUSH_FAILED,
            user_facing_name(backend),
        )
        .await
    {
        warn!(user_id = %athlete, provider = backend, error = %e, "Failed to re-arm the watch push notice");
    }
}

/// What one pass of [`ask_unsynced_sessions`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SessionSyncSweep {
    /// Athletes holding a planned session near today.
    pub candidates: usize,
    /// Athletes asked the question.
    pub asked: usize,
}

/// The name of the watch's own app: where a session that never synced would
/// show.
fn watch_app_name(registry: &ProviderRegistry, backend: &str) -> String {
    let brand = brand_name(registry, backend).unwrap_or_else(|| user_facing_name(backend));
    if user_facing_name(backend) == "garmin" {
        "Garmin Connect".to_owned()
    } else {
        brand.to_owned()
    }
}

/// Ask each athlete once whose planned session of today left nothing synced
/// by the evening of their own day.
///
/// An athlete is asked when all of these hold: a session of theirs is on a
/// watch's service for today; their own clock reads [`EVENING_HOUR`] or
/// later; no activity of theirs is stored since their day began; and the
/// question was not asked for that day. The question names the watch's app
/// and offers three answers — open it, « not tonight », « done without the
/// watch » — and is never repeated.
///
/// Run hourly: the claim makes a second pass for the same day send nothing.
pub async fn ask_unsynced_sessions(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    notifications: Option<&Arc<NotificationService>>,
    now: Timestamp,
) -> SessionSyncSweep {
    let mut sweep = SessionSyncSweep::default();
    let Some(service) = notifications else {
        return sweep;
    };
    let today_utc = now.utc_date();
    let (Some(from), Some(to)) = (today_utc.checked_sub_days(1), today_utc.checked_add_days(1))
    else {
        return sweep;
    };
    let candidates = match repos
        .prescribed_workouts
        .list_athletes_with_live_between(from, to)
        .await
    {
        Ok(candidates) => candidates,
        Err(e) => {
            warn!(error = %e, "Session sync: the athletes with a planned session could not be listed");
            return sweep;
        }
    };
    sweep.candidates = candidates.len();
    for (tenant, athlete) in candidates {
        if ask_one(repos, registry, service, (tenant, athlete), now).await {
            sweep.asked += 1;
        }
    }
    sweep
}

/// The backend of a watch's service the athlete holds a live session on for
/// `today`, or `None` when they hold none (or their sessions are unreadable,
/// logged).
async fn planned_on_a_watch(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    (tenant, athlete): (TenantId, Uuid),
    today: CivilDate,
) -> Option<String> {
    let planned = repos
        .prescribed_workouts
        .list_live_on_date(tenant, athlete, today)
        .await
        .inspect_err(|e| {
            warn!(user_id = %athlete, error = %e, "Session sync: the athlete's planned sessions are unreadable");
        })
        .ok()?;
    planned
        .iter()
        .map(|row| row.provider.as_str())
        .find(|backend| is_watch_service(registry, backend))
        .map(str::to_owned)
}

/// Whether the athlete has no activity stored between `day_start` and `now`.
/// A read that failed is never "nothing synced" (logged).
async fn nothing_synced(
    repos: &RepositoryRegistry,
    (tenant, athlete): (TenantId, Uuid),
    (day_start, now): (Timestamp, Timestamp),
) -> bool {
    repos
        .activity_cache
        .get_cached_activities(athlete, &tenant, None, day_start, now, 1)
        .await
        .inspect_err(|e| {
            warn!(user_id = %athlete, error = %e, "Session sync: the athlete's activities are unreadable");
        })
        .is_ok_and(|stored| stored.is_empty())
}

/// The question for one athlete, when it is due; whether it was asked.
async fn ask_one(
    repos: &RepositoryRegistry,
    registry: &ProviderRegistry,
    service: &Arc<NotificationService>,
    athlete: (TenantId, Uuid),
    now: Timestamp,
) -> bool {
    let (tenant, user) = athlete;
    let zone = athlete_zone(repos, user).await;
    let today = clock_date(now, &zone);
    let day_start = day_start_utc(today, &zone);
    if (now.epoch_millis() - day_start.epoch_millis()) / MS_PER_HOUR < EVENING_HOUR {
        return false;
    }
    let Some(backend) = planned_on_a_watch(repos, registry, athlete, today).await else {
        return false;
    };
    if !nothing_synced(repos, athlete, (day_start, now)).await {
        return false;
    }
    let planned_on = today.to_string();
    if !claim(repos, tenant, user, KIND_SESSION_NOT_SYNCED, &planned_on).await {
        debug!(user_id = %user, "Session sync: the question was already asked for today");
        return false;
    }
    let provider = user_facing_name(&backend);
    let app = watch_app_name(registry, &backend);
    trigger_session_not_synced(
        service,
        user,
        notice_tenant(tenant),
        LinkPlatform {
            provider,
            name: &app,
        },
        &planned_on,
    );
    true
}

/// Record the athlete's `answer` to the question asked for `planned_on`.
///
/// Recorded once: `Ok(true)` for the call that recorded it, `Ok(false)` when
/// the question was never asked for that day or was answered already.
///
/// # Errors
///
/// An invalid-input error for an `answer` the question does not take or a
/// `planned_on` that is not a canonical date; the repository's errors.
pub async fn record_session_sync_answer(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    athlete: Uuid,
    planned_on: &str,
    answer: &str,
    now: Timestamp,
) -> AppResult<bool> {
    if !SESSION_SYNC_ANSWERS.contains(&answer) {
        return Err(AppError::invalid_input(format!(
            "answer must be one of {}",
            SESSION_SYNC_ANSWERS.join(", ")
        )));
    }
    let date: CivilDate = parse_plan_date(planned_on).ok_or_else(|| {
        AppError::invalid_input("the planned day must be a canonical YYYY-MM-DD date")
    })?;
    repos
        .athlete_notice_claims
        .answer(
            tenant,
            athlete,
            KIND_SESSION_NOT_SYNCED,
            &date.to_string(),
            answer,
            now,
        )
        .await
}
