// ABOUTME: The routines a person built with the agent: listed, created from a confirmed draft, changed, deleted
// ABOUTME: One place for the limit, the first slot on the owner's clock and the settings events; REST and the card call it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A person's own routines (carnet#1793, ADR-036).
//!
//! A routine built with the agent is a stored instruction on a schedule, or
//! one that runs each time an activity lands for its owner. It exists only
//! once its owner confirmed it: [`create`] takes a draft that was already
//! validated ([`CustomDraft`]), writes the routine active with its first slot
//! on its owner's own clock, and asks the engine to wake for it. The first
//! slot is the first one strictly after now, so a routine set for 07:00 and
//! confirmed at 07:30 first fires the next morning.
//!
//! A routine an activity fires has no slot and no wake: the engine reads it
//! when an activity lands. What makes a routine fire is fixed when it is
//! created, so [`change`] refuses days or an hour on one an activity fires,
//! and an activity filter on a scheduled one
//! ([`DraftRefusal::TriggerMixed`]).
//!
//! ## Where a routine lives
//!
//! In its owner's home tenant ([`Owner::resolve`]), whatever tenant they were
//! acting in when they confirmed it: that is where their thread and their
//! phone are, and where a coach's morning brief already lives. Someone who
//! belongs to several tenants then has one set of routines, and one limit
//! ([`MAX_ACTIVE_CUSTOM_ROUTINES`] active ones; paused ones and the built-in
//! kinds do not count).
//!
//! ## Routines about someone else
//!
//! A human coach may build one about an athlete on their roster, or about
//! the whole roster ([`About`]). [`create`] checks only what the roster
//! already shows the coach: that the athlete is still on it, or that the
//! coach still reads one. What the athlete shares is never read here; it is
//! read each time the routine fires. Whom a routine is about is fixed when it
//! is created, as its trigger is.
//!
//! ## The count of unanswered posts
//!
//! A routine carries where that count starts and what its owner answered
//! when the platform offered to change it ([`pierre_core::models::Review`]).
//! Every [`change`] restarts it: an edit, a pause and a resume alike. A
//! [`change`] or a [`remove`] also retires the card of an offer still
//! waiting ([`routine_change_cards`]): its buttons then answer that it was
//! already answered.
//!
//! ## Built-in routines
//!
//! The check-in and the morning brief are listed beside what their owner
//! built ([`listed`]). Each is changed by the setting it encodes, the
//! check-in cadence or the brief's own controls, so [`change`] and [`remove`]
//! hand a built-in back ([`Written::Builtin`], [`Removed::Builtin`]) for the
//! caller to route there. A built-in its owner has no control over
//! ([`RoutineKind::listed_to_owner`]: the reaction to a landed workout) is
//! neither listed nor found, so nothing here can change or delete it.
//!
//! ## A change made from outside Dravr
//!
//! An AI tool its owner connected may pause, resume or delete a routine
//! (carnet#1794), through [`change`] and [`remove`] like Settings and the
//! card, so the rules and the retired card are the same. Each call says where
//! it came from ([`ChangeOrigin`]), and the event of a change made from
//! outside names the transport. A built-in is paused or resumed through
//! [`BuiltinRoutines`], which the server implements over the setting each one
//! encodes.
//!
//! ## Without the engine
//!
//! With no scheduler (a build without messaging, or before the engine is
//! installed) the row is still written with its next firing, and the engine's
//! reconcile queues its wake.

use async_trait::async_trait;
use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_core::errors::AppResult;
use pierre_core::models::{
    ActivityFilter, CustomDraft, CustomSettings, DraftRefusal, Routine, RoutineKind, RoutineRun,
    RoutineScope, RoutineState, RoutineTrigger, Schedule, TenantId, Weekdays,
    MAX_ACTIVE_CUSTOM_ROUTINES,
};
use pierre_core::transport::Transport;
use pierre_database::repositories::{
    Activation, CustomChange, NewCustomRoutine, Withdrawal, Withdrawn, CONSENT_SOURCE_SETTINGS,
};
use pierre_database::RepositoryRegistry;
use tracing::info;
use uuid::Uuid;

use crate::break_nudge;
use crate::coach_roster::{roster_access, RosterAccess};
use crate::coached_athlete::on_roster;
use crate::routine_change_cards;

/// Whom a routine is about, as the server resolved it: never an id a model
/// wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    /// Its owner.
    Me,
    /// One athlete on its owner's roster.
    Athlete(Uuid),
    /// Every athlete on its owner's roster.
    Roster,
}

impl About {
    /// The scope a routine about them is stored with.
    #[must_use]
    pub const fn scope(self) -> RoutineScope {
        match self {
            Self::Me => RoutineScope::Me,
            Self::Athlete(_) => RoutineScope::Athlete,
            Self::Roster => RoutineScope::Roster,
        }
    }

    /// The athlete it is about, for a routine about one.
    #[must_use]
    pub const fn subject(self) -> Option<Uuid> {
        match self {
            Self::Athlete(athlete) => Some(athlete),
            Self::Me | Self::Roster => None,
        }
    }

    /// Whether `owner` may have a routine about them right now: the athlete
    /// is on their roster, or they read one. Nobody's consent is read.
    async fn stands(self, repos: &RepositoryRegistry, owner: Uuid) -> AppResult<bool> {
        Ok(match self {
            Self::Me => true,
            Self::Athlete(athlete) => on_roster(repos, owner, athlete).await?.is_some(),
            Self::Roster => matches!(roster_access(repos, owner).await?, RosterAccess::Granted(_)),
        })
    }
}

/// Queues the wake of a routine whose next firing was just written, or of an
/// athlete's own plan change: the routine engine, where one is installed.
#[async_trait]
pub trait RoutineScheduler: Send + Sync {
    /// Queue the wake of `routine_id` for its firing at `fire`. A wake that
    /// cannot be queued is logged, never an error: the reconcile queues it.
    async fn wake_at(&self, tenant_id: TenantId, routine_id: Uuid, fire: Timestamp);

    /// Queue the wake that tells `athlete`'s human coaches of the change they
    /// made to their own plan, for `quiet_at`, when they will have left it
    /// alone long enough. A wake that cannot be queued is logged, never an
    /// error: the hourly sweep tells them.
    async fn own_plan_quiet_at(&self, tenant_id: TenantId, athlete: Uuid, quiet_at: Timestamp);
}

/// Where a change to a routine was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOrigin {
    /// On one of Dravr's own surfaces: Settings, the card in chat.
    Dravr,
    /// Through an AI tool the owner connected, over the transport the call
    /// declared; `None` for a call that declared none.
    Outside(Option<Transport>),
}

impl ChangeOrigin {
    /// The origin of a change made by a call served over `transport`. A call
    /// that declared no transport is read as made from outside, as the AI
    /// gates read it.
    #[must_use]
    pub const fn served_over(transport: Option<Transport>) -> Self {
        match transport {
            Some(served) if served.is_first_party() => Self::Dravr,
            outside => Self::Outside(outside),
        }
    }

    /// The transport's stored label, as a routine event's optional `via`
    /// names it; `None` for a change made in Dravr.
    #[must_use]
    pub const fn via(self) -> Option<&'static str> {
        match self {
            Self::Dravr => None,
            Self::Outside(transport) => Some(Transport::label_of(transport)),
        }
    }
}

/// What pausing or resuming a built-in routine did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltinChange {
    /// The routine as it now stands. Boxed: a routine dwarfs the other
    /// variant.
    Done(Box<Routine>),
    /// Nothing was written: a check-in is resumed by choosing its cadence.
    UseCheckInCadence,
}

/// Pauses or resumes a built-in routine through the setting it encodes.
///
/// That setting is the brief's own change or the check-in's cadence. The
/// server implements it; Settings and the tools an outside AI tool calls
/// both go through it.
#[async_trait]
pub trait BuiltinRoutines: Send + Sync {
    /// Pause (`true`) or resume (`false`) the built-in `routine`. One
    /// already in the asked state is answered as it stands.
    ///
    /// # Errors
    ///
    /// Not found for a routine that is no built-in; the repository error
    /// otherwise.
    async fn set_paused(
        &self,
        routine: &Routine,
        paused: bool,
        origin: ChangeOrigin,
    ) -> AppResult<BuiltinChange>;
}

/// Whose routines a call reads or writes, and the tenants they live in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    /// The owner.
    pub user_id: Uuid,
    /// Their home tenant: where the routines they build, and a coach's
    /// morning brief, live.
    pub home: TenantId,
    /// The tenant they are acting in: where their check-in lives.
    pub acting: TenantId,
}

impl Owner {
    /// `user_id` acting in `acting`, with the home tenant read from their
    /// memberships. Someone with no membership on record is at home where
    /// they act.
    ///
    /// # Errors
    ///
    /// A database error when their memberships cannot be read.
    pub async fn resolve(
        repos: &RepositoryRegistry,
        user_id: Uuid,
        acting: TenantId,
    ) -> AppResult<Self> {
        let home = repos.tenants.first_for_user(user_id).await?;
        Ok(Self {
            user_id,
            home: home.unwrap_or(acting),
            acting,
        })
    }

    /// The tenants their routines live in, each once: home first.
    fn tenants(&self) -> Vec<TenantId> {
        if self.home == self.acting {
            vec![self.home]
        } else {
            vec![self.home, self.acting]
        }
    }
}

/// One routine as its owner's list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The routine.
    pub routine: Routine,
    /// Its latest run; `None` before it first reached an outcome.
    pub last_run: Option<RoutineRun>,
}

/// What its owner asks to change on a routine: each field changes that
/// setting, an absent one keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Change {
    /// Pause (`true`) or resume (`false`) it.
    pub paused: Option<bool>,
    /// The days it fires on.
    pub days: Option<Weekdays>,
    /// The hour of its owner's clock it fires at.
    pub hour: Option<u32>,
    /// Which landed activities fire it, whole: the filter replaces the one
    /// it had.
    pub filter: Option<ActivityFilter>,
    /// What it runs.
    pub instruction: Option<String>,
    /// What its owner calls it.
    pub title: Option<String>,
    /// Whether a reply landing in the app notifies its owner (feed row and
    /// linked chat; device push awaits carnet#1857).
    pub push: Option<bool>,
    /// Whether its job is to ask its owner a question: set by a confirmed
    /// card, which shows it, never by the settings.
    pub asks: Option<bool>,
}

/// What a create or a change did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    /// The routine as it now stands. Boxed: a routine dwarfs the other
    /// variants.
    Done(Box<Routine>),
    /// Nothing was written: its owner already has this many active routines,
    /// the most they may have.
    AtLimit {
        /// How many are active.
        active: u32,
    },
    /// Nothing was written: what was asked for is not a routine.
    Refused(DraftRefusal),
    /// Its owner has no such routine.
    NotFound,
    /// It is a built-in routine, changed by the setting it encodes; nothing
    /// was written here.
    Builtin(Box<Routine>),
    /// It is the unusual-break routine and was asked to resume: it is turned
    /// back on only through a new card, which states what it reads. Nothing
    /// was written.
    NeedsCard,
    /// It is the unusual-break routine and was asked for a setting it does
    /// not have: it takes a pause, an hour and a delete. Nothing was written.
    NoSuchSetting,
}

/// What a delete did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removed {
    /// The routine and its runs are gone.
    Deleted,
    /// Its owner has no such routine.
    NotFound,
    /// It is a built-in routine, which is paused, never deleted (the engine
    /// would give a coach their brief again); nothing was written here.
    Builtin(Box<Routine>),
}

/// The owner's own zone, from their user row; UTC when they have set none.
///
/// # Errors
///
/// A database error when the user cannot be read.
pub async fn owner_zone(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<Zone> {
    let user = repos.users.get_global(user_id).await?;
    Ok(resolve_zone(
        user.as_ref().and_then(|user| user.timezone.as_deref()),
    ))
}

/// Every routine of `owner`'s, built-in and built with the agent, in any
/// state, with its last run: home tenant first, oldest first within a tenant.
///
/// # Errors
///
/// A database error when a routine or a run cannot be read.
pub async fn listed(repos: &RepositoryRegistry, owner: Owner) -> AppResult<Vec<Listed>> {
    let mut listed = Vec::new();
    for tenant_id in owner.tenants() {
        let routines = repos.routines.routines_of(tenant_id, owner.user_id).await?;
        let shown = routines
            .into_iter()
            .filter(|routine| routine.kind.listed_to_owner());
        for routine in shown {
            let last_run = repos.routine_runs.last_run(tenant_id, routine.id).await?;
            listed.push(Listed { routine, last_run });
        }
    }
    Ok(listed)
}

/// How many routines built with the agent `owner` has active, as the limit
/// counts them.
///
/// # Errors
///
/// A database error when they cannot be counted.
pub async fn active_custom(repos: &RepositoryRegistry, owner: Owner) -> AppResult<u32> {
    repos
        .routines
        .count_active_custom(owner.home, owner.user_id)
        .await
}

/// Create the routine `draft` describes for `owner`, about `about`, active,
/// in their home tenant.
///
/// A routine about someone else is refused
/// ([`DraftRefusal::ScopeUnavailable`]) when the draft was validated for
/// another scope, when the athlete has left its owner's roster, or when its
/// owner no longer reads one.
///
/// A scheduled one gets its first slot strictly after `now` on their own
/// clock and its wake queued on `scheduler`; one an activity fires gets
/// neither.
///
/// # Errors
///
/// A database error when the owner's zone cannot be read or the routine
/// cannot be written.
pub async fn create(
    repos: &RepositoryRegistry,
    scheduler: Option<&dyn RoutineScheduler>,
    owner: Owner,
    draft: &CustomDraft,
    about: About,
    now: Timestamp,
) -> AppResult<Written> {
    if draft.scope() != about.scope() || !about.stands(repos, owner.user_id).await? {
        return Ok(Written::Refused(DraftRefusal::ScopeUnavailable));
    }
    let zone = owner_zone(repos, owner.user_id).await?;
    let settings = draft.settings();
    let new = NewCustomRoutine {
        tenant_id: owner.home,
        owner: owner.user_id,
        scope: draft.scope(),
        subject: about.subject(),
        trigger: draft.trigger(),
        instruction: draft.instruction(),
        settings: &settings,
        first_slot: draft
            .trigger()
            .schedule()
            .and_then(|schedule| schedule.next_after(&zone, now)),
        at: now,
    };
    let created = repos
        .routines
        .create_custom_routine(&new, MAX_ACTIVE_CUSTOM_ROUTINES)
        .await?;
    let id = match created {
        Activation::Done(id) => id,
        Activation::AtLimit { active } => return Ok(Written::AtLimit { active }),
    };
    let Some(routine) = repos.routines.routine(owner.home, id).await? else {
        return Ok(Written::NotFound);
    };
    wake(scheduler, &routine).await;
    Ok(Written::Done(Box::new(routine)))
}

/// Apply `change` to `owner`'s routine `id`.
///
/// A changed state, day set or hour moves its next firing to the first slot
/// strictly after `now`; a change of wording alone keeps the firing it was
/// waiting for. A routine an activity fires takes a filter in place of days
/// and an hour, and never has a next firing.
///
/// # Errors
///
/// A database error when the routine cannot be read or written.
pub async fn change(
    repos: &RepositoryRegistry,
    scheduler: Option<&dyn RoutineScheduler>,
    owner: Owner,
    id: Uuid,
    change: &Change,
    origin: ChangeOrigin,
    now: Timestamp,
) -> AppResult<Written> {
    let Some(routine) = find(repos, owner, id).await? else {
        return Ok(Written::NotFound);
    };
    if routine.kind == RoutineKind::BaselineNudge {
        return change_nudge(repos, scheduler, &routine, change, now).await;
    }
    let (Some(custom), Some(trigger)) = (routine.custom.as_ref(), routine.trigger) else {
        return Ok(if routine.kind == RoutineKind::Custom {
            Written::NotFound
        } else {
            Written::Builtin(Box::new(routine))
        });
    };
    let instruction = change.instruction.as_deref().unwrap_or(&custom.instruction);
    let title = Some(change.title.as_deref().unwrap_or(&custom.title));
    let asks = change.asks.unwrap_or(custom.asks);
    let drafted = match trigger {
        RoutineTrigger::Schedule(_) if change.filter.is_some() => Err(DraftRefusal::TriggerMixed),
        RoutineTrigger::Schedule(schedule) => CustomDraft::try_new(
            change.days.unwrap_or_else(|| schedule.days()),
            change.hour.unwrap_or_else(|| schedule.hour()),
            instruction,
            title,
            routine.scope,
            asks,
        ),
        RoutineTrigger::ActivityLanded(_) if change.days.is_some() || change.hour.is_some() => {
            Err(DraftRefusal::TriggerMixed)
        }
        RoutineTrigger::ActivityLanded(filter) => CustomDraft::try_after_activity(
            change.filter.unwrap_or(filter),
            instruction,
            title,
            routine.scope,
            asks,
        ),
    };
    let draft = match drafted {
        Ok(draft) => draft.pushing(change.push.unwrap_or(custom.push)),
        Err(refusal) => return Ok(Written::Refused(refusal)),
    };
    let state = match change.paused {
        Some(true) => RoutineState::Paused,
        Some(false) => RoutineState::Active,
        None => routine.state,
    };
    let zone = owner_zone(repos, owner.user_id).await?;
    // Whatever its owner changes, pauses or resumes, the count of its
    // unanswered posts starts over; a Keep they pressed stays.
    let settings = CustomSettings {
        review: custom.review.restarted(now),
        ..draft.settings()
    };
    let applied = CustomChange {
        trigger: draft.trigger(),
        instruction: draft.instruction(),
        settings: &settings,
        state,
        next: draft
            .trigger()
            .schedule()
            .filter(|_| state == RoutineState::Active)
            .and_then(|schedule| schedule.next_after(&zone, now)),
    };
    let updated = repos
        .routines
        .update_custom_routine(
            routine.tenant_id,
            owner.user_id,
            id,
            &applied,
            MAX_ACTIVE_CUSTOM_ROUTINES,
            now,
        )
        .await?;
    match updated {
        Activation::Done(true) => {}
        Activation::Done(false) => return Ok(Written::NotFound),
        Activation::AtLimit { active } => return Ok(Written::AtLimit { active }),
    }
    // The card that offered to change it was about the routine as it was:
    // whatever its owner changed, that card is answered.
    retire_change_cards(repos, &routine).await?;
    let Some(after) = repos.routines.routine(routine.tenant_id, id).await? else {
        return Ok(Written::NotFound);
    };
    report_changes(&routine, &after, origin);
    if (after.state, after.trigger) != (routine.state, routine.trigger) {
        wake(scheduler, &after).await;
    }
    Ok(Written::Done(Box::new(after)))
}

/// Apply `change` to the unusual-break routine `routine`: a pause, which
/// withdraws its owner's consent, or an hour. A resume is
/// [`Written::NeedsCard`], and any other setting [`Written::NoSuchSetting`].
async fn change_nudge(
    repos: &RepositoryRegistry,
    scheduler: Option<&dyn RoutineScheduler>,
    routine: &Routine,
    change: &Change,
    now: Timestamp,
) -> AppResult<Written> {
    let Change {
        paused,
        days,
        hour,
        filter,
        instruction,
        title,
        push,
        asks,
    } = change;
    let other_setting = days.is_some()
        || filter.is_some()
        || instruction.is_some()
        || title.is_some()
        || push.is_some()
        || asks.is_some();
    if other_setting {
        return Ok(Written::NoSuchSetting);
    }
    if *paused == Some(false) && routine.state != RoutineState::Active {
        return Ok(Written::NeedsCard);
    }
    if hour.is_some_and(|hour| !break_nudge::hour_allowed(hour)) {
        return Ok(Written::Refused(DraftRefusal::HourOutOfRange));
    }
    let mut standing = routine.clone();
    if let (Some(hour), None | Some(false)) = (*hour, *paused) {
        match break_nudge::set_hour(repos, scheduler, routine, hour, now).await? {
            Some(moved) => standing = moved,
            // A paused routine has no hour to move until a card turns it on.
            None => return Ok(Written::NeedsCard),
        }
    }
    if *paused == Some(true) {
        let off = (CONSENT_SOURCE_SETTINGS, None);
        break_nudge::turn_off(repos, routine, Withdrawal::Pause, off, now).await?;
    }
    let after = repos
        .routines
        .routine(standing.tenant_id, standing.id)
        .await?;
    Ok(after.map_or(Written::NotFound, |after| Written::Done(Box::new(after))))
}

/// Delete `owner`'s routine `id` and its runs.
///
/// The unusual-break routine is deleted for real, which withdraws its
/// owner's consent: nothing recreates it, so there is no reason to keep a
/// paused row as there is for a brief.
///
/// # Errors
///
/// A database error when the routine cannot be read or deleted.
pub async fn remove(
    repos: &RepositoryRegistry,
    owner: Owner,
    id: Uuid,
    origin: ChangeOrigin,
) -> AppResult<Removed> {
    let Some(routine) = find(repos, owner, id).await? else {
        return Ok(Removed::NotFound);
    };
    if routine.kind == RoutineKind::BaselineNudge {
        let off = (CONSENT_SOURCE_SETTINGS, None);
        let how = Withdrawal::Delete;
        let withdrawn = break_nudge::turn_off(repos, &routine, how, off, Timestamp::now()).await?;
        return Ok(match withdrawn {
            Withdrawn::Done | Withdrawn::AlreadyOff => Removed::Deleted,
            Withdrawn::NotFound => Removed::NotFound,
        });
    }
    if routine.kind != RoutineKind::Custom {
        return Ok(Removed::Builtin(Box::new(routine)));
    }
    let deleted = repos
        .routines
        .delete_custom_routine(routine.tenant_id, owner.user_id, id)
        .await?;
    if !deleted {
        return Ok(Removed::NotFound);
    }
    // A card that offered to change it has nothing left to pause or delete.
    retire_change_cards(repos, &routine).await?;
    info!(
        target: "notify",
        event = "routine.deleted",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        kind = routine.kind.as_str(),
        scope = routine.scope.as_str(),
        via = origin.via(),
        "routine deleted"
    );
    Ok(Removed::Deleted)
}

/// `owner`'s routine `id` when it is one they built with the agent; `None`
/// for a built-in, another person's, or one that is gone.
///
/// # Errors
///
/// A database error when the routine cannot be read.
pub async fn built(
    repos: &RepositoryRegistry,
    owner: Owner,
    id: Uuid,
) -> AppResult<Option<Routine>> {
    Ok(find(repos, owner, id)
        .await?
        .filter(|routine| routine.kind == RoutineKind::Custom && routine.custom.is_some()))
}

/// `owner`'s routine `id` as an AI tool they connected from outside Dravr is
/// served it ([`RoutineKind::served_outside`]).
///
/// `None` for one that is not theirs, one that is gone, and one that does
/// not exist there, with nothing telling the three apart.
///
/// # Errors
///
/// A database error when the routine cannot be read.
pub async fn served_outside(
    repos: &RepositoryRegistry,
    owner: Owner,
    id: Uuid,
) -> AppResult<Option<Routine>> {
    Ok(find(repos, owner, id)
        .await?
        .filter(|routine| routine.kind.served_outside()))
}

/// Retire the card that offers to change `routine`, if one waits: its owner
/// just changed or deleted the routine themselves, which answers the offer.
/// The card was shown, so nothing is given back, and the change is what is
/// reported.
async fn retire_change_cards(repos: &RepositoryRegistry, routine: &Routine) -> AppResult<()> {
    routine_change_cards::retire(
        repos,
        &routine.owner_user_id.to_string(),
        &routine.tenant_id.to_string(),
        routine.id,
    )
    .await
    .map(|_| ())
}

/// `owner`'s routine `id`, in whichever of their tenants it lives. A routine
/// of that id that belongs to someone else is not theirs, and one they are
/// never shown ([`RoutineKind::listed_to_owner`]) is not theirs to change:
/// `None`.
async fn find(repos: &RepositoryRegistry, owner: Owner, id: Uuid) -> AppResult<Option<Routine>> {
    for tenant_id in owner.tenants() {
        let found = repos.routines.routine(tenant_id, id).await?;
        let theirs = found.filter(|routine| {
            routine.owner_user_id == owner.user_id && routine.kind.listed_to_owner()
        });
        if let Some(routine) = theirs {
            return Ok(Some(routine));
        }
    }
    Ok(None)
}

/// Queue the wake of `routine`'s next firing, when it has one.
async fn wake(scheduler: Option<&dyn RoutineScheduler>, routine: &Routine) {
    if let (Some(scheduler), Some(fire)) = (scheduler, routine.next_fire) {
        scheduler.wake_at(routine.tenant_id, routine.id, fire).await;
    }
}

/// Report what its owner changed between `before` and `after`: paused or
/// resumed, and each setting that moved. A pause or a resume made from
/// outside Dravr names the transport as `via`.
fn report_changes(before: &Routine, after: &Routine, origin: ChangeOrigin) {
    if after.state != before.state {
        info!(
            target: "notify",
            event = "routine.paused",
            user_id = %after.owner_user_id,
            tenant_id = %after.tenant_id,
            kind = after.kind.as_str(),
            paused = after.state == RoutineState::Paused,
            scope = after.scope.as_str(),
            via = origin.via(),
            "routine paused or resumed"
        );
    }
    for field in changed_fields(before, after) {
        info!(
            target: "notify",
            event = "routine.modified",
            user_id = %after.owner_user_id,
            tenant_id = %after.tenant_id,
            kind = after.kind.as_str(),
            field,
            scope = after.scope.as_str(),
            "routine modified"
        );
    }
}

/// The settings that differ between `before` and `after`, as
/// `routine.modified` names them.
fn changed_fields(before: &Routine, after: &Routine) -> Vec<&'static str> {
    let schedule = |routine: &Routine| routine.trigger.and_then(RoutineTrigger::schedule);
    let hour = |routine: &Routine| schedule(routine).map(Schedule::hour);
    let days = |routine: &Routine| schedule(routine).map(Schedule::days);
    let filter = |routine: &Routine| routine.trigger.and_then(RoutineTrigger::filter);
    let custom = |routine: &Routine| routine.custom.clone();
    let checks = [
        ("hour", hour(before) != hour(after)),
        ("days", days(before) != days(after)),
        ("event", filter(before) != filter(after)),
        (
            "instruction",
            custom(before).map(|custom| custom.instruction)
                != custom(after).map(|custom| custom.instruction),
        ),
        (
            "title",
            custom(before).map(|custom| custom.title) != custom(after).map(|custom| custom.title),
        ),
        (
            "push",
            custom(before).map(|custom| custom.push) != custom(after).map(|custom| custom.push),
        ),
        (
            "asks",
            custom(before).map(|custom| custom.asks) != custom(after).map(|custom| custom.asks),
        ),
    ];
    checks
        .into_iter()
        .filter_map(|(field, changed)| changed.then_some(field))
        .collect()
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Weekday;
    use pierre_core::models::{BriefSettings, CustomRoutine, Review, RoutineScope, SportFamily};

    use super::*;

    fn routine(days: Weekdays, hour: u32, custom: CustomRoutine) -> Routine {
        Routine {
            id: Uuid::nil(),
            tenant_id: TenantId::from_uuid(Uuid::nil()),
            owner_user_id: Uuid::nil(),
            kind: RoutineKind::Custom,
            scope: RoutineScope::Me,
            trigger: Schedule::try_new(days, hour).map(RoutineTrigger::Schedule),
            state: RoutineState::Active,
            next_slot: None,
            next_fire: None,
            deferrals: 0,
            last_fired_at: None,
            brief: BriefSettings::default(),
            subject: None,
            group: None,
            custom: Some(custom),
        }
    }

    fn legs_check() -> CustomRoutine {
        CustomRoutine {
            instruction: "Ask me how my legs feel.".to_owned(),
            title: "Legs check".to_owned(),
            asks: true,
            push: true,
            review: Review::default(),
        }
    }

    #[test]
    fn each_setting_that_moved_is_named_once_and_an_untouched_one_is_not() {
        let before = routine(Weekdays::EVERY_DAY, 7, legs_check());
        assert!(
            changed_fields(&before, &before.clone()).is_empty(),
            "bug: a routine nobody changed reports a modified setting"
        );
        let after = routine(
            Weekdays::of(&[Weekday::Mon]),
            6,
            CustomRoutine {
                instruction: "Ask me how my legs feel before the plan.".to_owned(),
                title: "Morning legs".to_owned(),
                asks: false,
                push: false,
                review: Review::default(),
            },
        );
        assert_eq!(
            changed_fields(&before, &after),
            ["hour", "days", "instruction", "title", "push", "asks"],
            "bug: a changed setting was not reported, or one was reported twice"
        );
        let reworded = routine(
            Weekdays::EVERY_DAY,
            7,
            CustomRoutine {
                instruction: "Ask me how my legs feel today.".to_owned(),
                ..legs_check()
            },
        );
        assert_eq!(
            changed_fields(&before, &reworded),
            ["instruction"],
            "bug: a change of wording alone reports another setting"
        );
    }

    #[test]
    fn a_changed_activity_filter_is_named_event_and_nothing_else() {
        let on = |filter: ActivityFilter| Routine {
            trigger: Some(RoutineTrigger::ActivityLanded(filter)),
            ..routine(Weekdays::EVERY_DAY, 7, legs_check())
        };
        let rides = ActivityFilter::try_new(Some(SportFamily::Cycling), None)
            .expect("bug: a filter on rides was refused");
        let long_rides = ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90))
            .expect("bug: a filter on long rides was refused");
        assert_eq!(
            changed_fields(&on(rides), &on(long_rides)),
            ["event"],
            "bug: a changed activity filter is not reported as `event` alone"
        );
        assert!(
            changed_fields(&on(rides), &on(rides)).is_empty(),
            "bug: an untouched activity filter is reported as changed"
        );
    }

    #[test]
    fn only_a_call_from_outside_dravr_names_how_it_came() {
        for transport in Transport::ALL {
            let origin = ChangeOrigin::served_over(Some(transport));
            assert_eq!(
                origin.via().is_none(),
                transport.is_first_party(),
                "bug: a change over {transport:?} is reported as made on the wrong side of Dravr"
            );
        }
        assert_eq!(
            ChangeOrigin::served_over(Some(Transport::McpHttp)).via(),
            Some(Transport::McpHttp.as_str()),
            "bug: a change made over MCP does not name MCP"
        );
        assert!(
            ChangeOrigin::served_over(None).via().is_some(),
            "bug: a call that declared no transport is reported as made in Dravr"
        );
    }

    #[test]
    fn someone_in_one_tenant_reads_it_once_and_home_comes_first_of_two() {
        let (home, acting) = (TenantId::generate(), TenantId::generate());
        let user_id = Uuid::new_v4();
        let single = Owner {
            user_id,
            home,
            acting: home,
        };
        assert_eq!(
            single.tenants(),
            [home],
            "bug: one tenant is read twice, so its routines would be listed twice"
        );
        let several = Owner {
            user_id,
            home,
            acting,
        };
        assert_eq!(
            several.tenants(),
            [home, acting],
            "bug: the home tenant, where built routines live, is not read first"
        );
    }
}
