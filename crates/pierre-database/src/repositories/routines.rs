// ABOUTME: Repository trait for routines — what makes the platform speak first, and when each fires next
// ABOUTME: The SQL is written once here and both backends emit their impl from it with their own uuid codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Routines (ADR-036, carnet#1790).
//!
//! One row per routine. The engine reads a tenant's active routines when it
//! reconciles, reads one routine when its wake is delivered, and moves its
//! next firing forward ([`RoutineRepository::schedule_routine`]) — deferred
//! while the recipient is mid-conversation, or on to the next slot once it
//! fired.
//!
//! A built-in routine is written by the preference it encodes: setting the
//! athlete's check-in cadence or hour writes their check-in routine in the
//! same transaction ([`INSERT_CHECK_IN_ROUTINE_SQL`] then
//! [`SET_CHECK_IN_ROUTINE_SQL`], used by [`super::check_in_preferences`]),
//! and resets its next firing so the engine schedules it afresh.
//!
//! No write names the unique index that keeps a built-in kind to one row per
//! owner: an insert that may meet it says `ON CONFLICT DO NOTHING` with no
//! target, so the index can be replaced by a later migration without
//! breaking a binary that is still running these statements.
//!
//! A routine an activity fires (carnet#1795) has no next slot and no next
//! firing: the engine reads an owner's ones when an activity lands for them
//! ([`RoutineRepository::event_routines`]).
//!
//! A coaching group's weekly digest (carnet#1795) is a row per group, owned
//! by the group's owner and created by the engine for every group whose
//! digest is on ([`RoutineRepository::ensure_group_routine`]); the engine
//! pauses and resumes it as the group's own digest mode changes
//! ([`RoutineRepository::set_group_routine_state`]).
//!
//! An athlete's commitment verdict (carnet#1795) is a row per athlete,
//! created and resumed in the transaction that records a commitment
//! ([`ENSURE_COMMITMENT_VERDICT_SQL`], [`WAKE_COMMITMENT_VERDICT_SQL`], used
//! by [`super::commitments`]) and by the engine's reconcile
//! ([`RoutineRepository::wake_commitment_verdict`]), and rested once they
//! hold none ([`RoutineRepository::rest_commitment_verdict`]).
//!
//! A coach's morning brief is created by the engine itself, for every coach
//! it finds ([`RoutineRepository::ensure_builtin_routine`]), and its owner
//! changes it from To handle ([`RoutineRepository::update_routine`]). Each
//! firing that reached an outcome is recorded as a run
//! ([`super::routine_runs`]).
//!
//! A routine its owner built with the agent (kind `custom`, carnet#1793) is
//! created active with its first slot
//! ([`RoutineRepository::create_custom_routine`]), changed and deleted by its
//! owner alone. An owner holds at most a set number of active ones: the count
//! and the write that would raise it run in one transaction, behind a lock on
//! the owner's custom rows, so two activations cannot both pass the count.
//!
//! Every statement is keyed by `tenant_id`; the writes of a custom routine
//! also name its owner and its kind, so a built-in's statement can never be
//! pointed at a custom row or the reverse.
//!
//! A row whose kind, scope or trigger this binary does not know — written by
//! a newer one, read here after a rollback or during a rolling deploy — is
//! not a routine of this binary ([`DecodedRoutine::Unknown`]): a list read
//! leaves it out and a read of that one row answers `None`, each with a
//! warning. Every other row of the tenant is still read.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::check_in::CHECK_IN_HOUR;
use pierre_core::models::{
    BriefSettings, CheckInCadence, CustomSettings, Review, Routine, RoutineKind, RoutineScope,
    RoutineState, RoutineTrigger, Schedule, TenantId, Weekdays, COMMITMENT_VERDICT_HOUR,
};
use uuid::Uuid;

/// One routines row decoded into the routine this binary reads.
mod decode;

pub(crate) use decode::{DecodedRoutine, RoutineColumns};

/// The routines the engine reads and schedules.
#[async_trait]
pub trait RoutineRepository: Send + Sync {
    /// Every active routine of `tenant_id` this binary knows, oldest first.
    async fn active_routines(&self, tenant_id: TenantId) -> AppResult<Vec<Routine>>;

    /// One routine of `tenant_id`, or `None` when it is gone or is of a kind,
    /// scope or trigger this binary does not know.
    async fn routine(&self, tenant_id: TenantId, id: Uuid) -> AppResult<Option<Routine>>;

    /// The built-in routine of `kind` that `owner_user_id` has, if any this
    /// binary can read.
    async fn builtin_routine(
        &self,
        tenant_id: TenantId,
        owner_user_id: Uuid,
        kind: RoutineKind,
    ) -> AppResult<Option<Routine>>;

    /// Move the routine's next firing to `next` — its slot, when it fires,
    /// and how many times that firing was deferred — but only while its next
    /// firing is still `expected`. `true` when the row moved; `false` when a
    /// schedule change or another delivery moved it first.
    async fn schedule_routine(
        &self,
        tenant_id: TenantId,
        id: Uuid,
        expected: Option<Timestamp>,
        next: NextFiring,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Record that the routine fired at `fired_at` and move it to `next`,
    /// under the same guard as [`Self::schedule_routine`].
    async fn record_routine_fired(
        &self,
        tenant_id: TenantId,
        id: Uuid,
        expected: Option<Timestamp>,
        fired_at: Timestamp,
        next: NextFiring,
    ) -> AppResult<bool>;

    /// Give its owner the built-in routine `new` describes, active, unless
    /// they already have one of that kind, whatever its state. `true` when it
    /// was created.
    async fn ensure_builtin_routine(&self, new: &NewBuiltinRoutine) -> AppResult<bool>;

    /// Give `new.group` its routine of `new.kind`, active, unless the group
    /// already has one, whatever its state. `true` when it was created.
    async fn ensure_group_routine(&self, new: &NewGroupRoutine) -> AppResult<bool>;

    /// Every routine of `kind` a coaching group has in `tenant_id` that this
    /// binary knows, any state, oldest first.
    async fn group_routines(
        &self,
        tenant_id: TenantId,
        kind: RoutineKind,
    ) -> AppResult<Vec<Routine>>;

    /// Pause or resume the group routine `id`, which the platform manages
    /// from the group's own settings. A change leaves it unscheduled, so a
    /// wake queued before it finds nothing to fire. `true` when it changed.
    async fn set_group_routine_state(
        &self,
        tenant_id: TenantId,
        id: Uuid,
        state: RoutineState,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Give `owner` their commitment verdict routine in `tenant_id`, active:
    /// created unless they have one, and resumed when it rests. One that is
    /// already active keeps its pending firing. Used by the reconcile for an
    /// athlete who holds an unfinished commitment; making a commitment does
    /// the same in the commitment's own transaction.
    async fn wake_commitment_verdict(
        &self,
        tenant_id: TenantId,
        owner: Uuid,
        at: Timestamp,
    ) -> AppResult<()>;

    /// Rest the commitment verdict routine `id` of `owner`: pause it, unless
    /// a committed commitment of theirs is still open or labeled. One made in
    /// a transaction not yet committed is not seen, and can leave the routine
    /// paused until the next reconcile wakes it. `true` when it was paused.
    async fn rest_commitment_verdict(
        &self,
        tenant_id: TenantId,
        id: Uuid,
        owner: Uuid,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Every active routine `owner` has in `tenant_id` that an activity of
    /// `whose` fires and that this binary knows, oldest first: the ones
    /// about its owner for their own activity, the ones about that athlete
    /// or about the roster for an athlete's ([`WhoseActivity`]).
    async fn event_routines(
        &self,
        tenant_id: TenantId,
        owner: Uuid,
        whose: WhoseActivity,
    ) -> AppResult<Vec<Routine>>;

    /// Set the routine's state, hour and brief settings. A changed state or
    /// hour leaves it unscheduled, so a wake queued for the old schedule finds
    /// nothing to fire; the caller schedules it again. `true` when the row
    /// exists.
    async fn update_routine(
        &self,
        tenant_id: TenantId,
        id: Uuid,
        change: &RoutineChange,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Every routine `owner` has in `tenant_id` that this binary knows, any
    /// state, oldest first.
    async fn routines_of(&self, tenant_id: TenantId, owner: Uuid) -> AppResult<Vec<Routine>>;

    /// How many routines built with the agent `owner` has active in
    /// `tenant_id`.
    async fn count_active_custom(&self, tenant_id: TenantId, owner: Uuid) -> AppResult<u32>;

    /// Create the routine active with its first slot, unless its owner
    /// already has `limit` active ones. Its id when it was created.
    async fn create_custom_routine(
        &self,
        new: &NewCustomRoutine<'_>,
        limit: u32,
    ) -> AppResult<Activation<Uuid>>;

    /// Set the days, hour, instruction, settings and state of `owner`'s
    /// routine `id`; what makes it fire, a schedule or an activity, stays as
    /// it was created. A changed state, day set or hour moves its next firing
    /// to `change.next`; an unchanged one keeps its pending firing. Making it
    /// active is refused while its owner already has `limit` active ones.
    /// `false` when `owner` has no such routine built with the agent.
    async fn update_custom_routine(
        &self,
        tenant_id: TenantId,
        owner: Uuid,
        id: Uuid,
        change: &CustomChange<'_>,
        limit: u32,
        at: Timestamp,
    ) -> AppResult<Activation<bool>>;

    /// Delete `owner`'s routine `id`, built with the agent, and its runs.
    /// `false` when `owner` has no such routine.
    async fn delete_custom_routine(
        &self,
        tenant_id: TenantId,
        owner: Uuid,
        id: Uuid,
    ) -> AppResult<bool>;

    /// Set where the count of unanswered posts starts on the routine `id`,
    /// built with the agent, and what its owner answered when asked about
    /// it. The rest of its settings is read and written back as it stands,
    /// in one transaction. `false` when `tenant_id` has no such routine
    /// built with the agent: a built-in's row is never touched.
    async fn note_review(
        &self,
        tenant_id: TenantId,
        id: Uuid,
        review: Review,
        at: Timestamp,
    ) -> AppResult<bool>;
}

/// What a write that may make a routine active did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation<T> {
    /// It was written.
    Done(T),
    /// Nothing was written: its owner already has this many active routines
    /// built with the agent, the most they may have.
    AtLimit {
        /// How many are active.
        active: u32,
    },
}

/// A routine built with the agent, as it is created.
#[derive(Debug, Clone, Copy)]
pub struct NewCustomRoutine<'routine> {
    /// The owner's tenant.
    pub tenant_id: TenantId,
    /// Who it belongs to.
    pub owner: Uuid,
    /// Whom it speaks about.
    pub scope: RoutineScope,
    /// The athlete an [`RoutineScope::Athlete`] routine is about.
    pub subject: Option<Uuid>,
    /// What makes it fire.
    pub trigger: RoutineTrigger,
    /// What it runs.
    pub instruction: &'routine str,
    /// Its title, its flags and, when an activity fires it, its filter.
    pub settings: &'routine CustomSettings,
    /// The first slot it fires for; `None` leaves a scheduled one for the
    /// engine's reconcile to schedule, and is all a routine an activity
    /// fires ever has.
    pub first_slot: Option<Timestamp>,
    /// When it is created.
    pub at: Timestamp,
}

/// What its owner sets on a routine built with the agent.
#[derive(Debug, Clone, Copy)]
pub struct CustomChange<'routine> {
    /// What makes it fire: the schedule it moves to, or the activity trigger
    /// it keeps.
    pub trigger: RoutineTrigger,
    /// What it runs.
    pub instruction: &'routine str,
    /// Its title, its flags and, when an activity fires it, its filter.
    pub settings: &'routine CustomSettings,
    /// Whether it fires.
    pub state: RoutineState,
    /// The slot it fires for next when its state, days or hour changed;
    /// `None` for a paused one, and for a routine an activity fires.
    pub next: Option<Timestamp>,
}

/// A built-in routine, as it is created for its owner.
#[derive(Debug, Clone, Copy)]
pub struct NewBuiltinRoutine {
    /// The owner's tenant.
    pub tenant_id: TenantId,
    /// Who it belongs to.
    pub owner: Uuid,
    /// What it does.
    pub kind: RoutineKind,
    /// Whom it speaks about.
    pub scope: RoutineScope,
    /// What makes it fire.
    pub trigger: RoutineTrigger,
    /// When it is created.
    pub at: Timestamp,
}

/// A coaching group's routine, as the engine creates it.
#[derive(Debug, Clone, Copy)]
pub struct NewGroupRoutine {
    /// The group's tenant.
    pub tenant_id: TenantId,
    /// The group's owner: the person the row belongs to.
    pub owner: Uuid,
    /// What it does.
    pub kind: RoutineKind,
    /// The group it speaks to.
    pub group: Uuid,
    /// When it fires, before the group's own clock is applied.
    pub schedule: Schedule,
    /// When it is created.
    pub at: Timestamp,
}

/// The stored `trigger_kind`, days mask and local hour of `trigger`. A
/// routine an activity fires stores no day and no hour.
pub(crate) fn trigger_columns(trigger: RoutineTrigger) -> (&'static str, i64, i64) {
    let (days, hour) = trigger.schedule().map_or((0, 0), |schedule| {
        (
            i64::from(schedule.days().bits()),
            i64::from(schedule.hour()),
        )
    });
    (trigger.kind().as_str(), days, hour)
}

/// What its owner sets on a routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineChange {
    /// Whether it fires.
    pub state: RoutineState,
    /// The local hour it fires at.
    pub hour: u32,
    /// What a morning brief leaves out.
    pub brief: BriefSettings,
}

/// A routine's next firing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NextFiring {
    /// The schedule slot it fires for; `None` leaves it unscheduled.
    pub slot: Option<Timestamp>,
    /// When it fires: the slot, or later while deferred.
    pub fire: Option<Timestamp>,
    /// How many times that firing was deferred.
    pub deferrals: u32,
}

/// The columns every routine read selects, in the order a row is decoded.
macro_rules! routine_columns {
    () => {
        "id, tenant_id, owner_user_id, kind, scope, scope_ref, trigger_kind, days_mask, \
         local_hour, prompt, state, next_slot_ms, next_fire_ms, deferrals, last_fired_at_ms, \
         settings"
    };
}

/// The routines an activity fires: whose activity, and the read for it.
mod landed;
pub use landed::WhoseActivity;
pub(crate) use landed::EVENT_ROUTINES_SQL;

pub(crate) const ACTIVE_ROUTINES_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM routines WHERE tenant_id = $1 AND state = 'active' ORDER BY created_at_ms, id"
);

pub(crate) const ROUTINE_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM routines WHERE tenant_id = $1 AND id = $2"
);

pub(crate) const BUILTIN_ROUTINE_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM routines WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = $3"
);

/// `$3` is the expected next firing; NULL matches an unscheduled routine.
pub(crate) const SCHEDULE_ROUTINE_SQL: &str = r"
            UPDATE routines
            SET next_slot_ms = $4, next_fire_ms = $5, deferrals = $6, updated_at_ms = $7
            WHERE tenant_id = $1 AND id = $2
              AND (next_fire_ms = $3 OR (next_fire_ms IS NULL AND $3 IS NULL))
            ";

pub(crate) const RECORD_ROUTINE_FIRED_SQL: &str = r"
            UPDATE routines
            SET last_fired_at_ms = $7, next_slot_ms = $4, next_fire_ms = $5, deferrals = $6,
                updated_at_ms = $7
            WHERE tenant_id = $1 AND id = $2
              AND (next_fire_ms = $3 OR (next_fire_ms IS NULL AND $3 IS NULL))
            ";

/// Create an athlete's check-in routine from the cadence and hour they chose, unless
/// they have one: `$4` the days mask, `$5` the local hour, `$6` the state.
/// Run first in the cadence's own transaction, before
/// [`SET_CHECK_IN_ROUTINE_SQL`]. It names no conflict target, so it does not
/// depend on which unique index keeps a check-in to one per athlete.
pub(crate) const INSERT_CHECK_IN_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind,
                                  days_mask, local_hour, state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, 'check_in', 'me', 'schedule', $4, $5, $6, $7, $7)
            ON CONFLICT DO NOTHING
            ";

/// Set an athlete's check-in routine to the cadence they chose: `$3` the days
/// mask, `$4` the local hour, `$5` the state. Run second in the cadence's own
/// transaction, so two racing cadence writes end on the one committed last. A
/// changed schedule is unscheduled until the engine schedules it again, so a
/// wake queued for the old one finds nothing to fire.
pub(crate) const SET_CHECK_IN_ROUTINE_SQL: &str = r"
            UPDATE routines
            SET days_mask = $3, local_hour = $4, state = $5,
                next_slot_ms = NULL, next_fire_ms = NULL, deferrals = 0, updated_at_ms = $6
            WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = 'check_in' AND scope = 'me'
            ";

/// Create a built-in routine unless its owner already has one of that kind:
/// `$4` kind, `$5` scope, `$6` trigger kind, `$7` days mask, `$8` local hour.
/// It names no conflict target, for the reason
/// [`INSERT_CHECK_IN_ROUTINE_SQL`] gives.
pub(crate) const ENSURE_BUILTIN_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind,
                                  days_mask, local_hour, state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'active', $9, $9)
            ON CONFLICT DO NOTHING
            ";

/// Create a group's routine unless the group already has one of that kind:
/// `$4` kind, `$5` the group's id, `$6` days mask, `$7` local hour. It names
/// no conflict target, for the reason [`INSERT_CHECK_IN_ROUTINE_SQL`] gives.
pub(crate) const ENSURE_GROUP_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, scope_ref,
                                  trigger_kind, days_mask, local_hour, state, created_at_ms,
                                  updated_at_ms)
            VALUES ($1, $2, $3, $4, 'group', $5, 'schedule', $6, $7, 'active', $8, $8)
            ON CONFLICT DO NOTHING
            ";

/// A tenant's group routines of one kind, whatever their state.
pub(crate) const GROUP_ROUTINES_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM routines WHERE tenant_id = $1 AND kind = $2 AND scope = 'group' \
     ORDER BY created_at_ms, id"
);

/// `$3` the state it moves to. Only a group's row is changed this way, and
/// only when its state differs, so a row already there keeps its pending
/// firing.
pub(crate) const SET_GROUP_ROUTINE_STATE_SQL: &str = r"
            UPDATE routines
            SET state = $3, next_slot_ms = NULL, next_fire_ms = NULL, deferrals = 0,
                updated_at_ms = $4
            WHERE tenant_id = $1 AND id = $2 AND scope = 'group' AND state <> $3
            ";

/// Create an athlete's commitment verdict routine unless they have one:
/// every day at `$4`, the local hour. Nothing is created for an owner who is
/// not a user, so a commitment filed under ids that name nobody still
/// inserts. It names no conflict target, for the reason
/// [`INSERT_CHECK_IN_ROUTINE_SQL`] gives.
pub(crate) const ENSURE_COMMITMENT_VERDICT_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind,
                                  days_mask, local_hour, state, created_at_ms, updated_at_ms)
            SELECT $1, $2, $3, 'commitment_verdict', 'me', 'schedule', 127, $4, 'active', $5, $5
            WHERE EXISTS (SELECT 1 FROM users WHERE id = $3)
            ON CONFLICT DO NOTHING
            ";

/// Resume an athlete's resting verdict routine, and unschedule an active one
/// that sleeps past `$4`: the engine then schedules it afresh, so a
/// commitment whose window closes before the slot the routine was waiting
/// for is not counted late. `$3` is now.
pub(crate) const WAKE_COMMITMENT_VERDICT_SQL: &str = r"
            UPDATE routines
            SET state = 'active', next_slot_ms = NULL, next_fire_ms = NULL, deferrals = 0,
                updated_at_ms = $3
            WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = 'commitment_verdict'
              AND (state = 'paused' OR next_slot_ms > $4)
            ";

/// Pause an athlete's verdict routine once nothing is left to count or say.
/// `$3` and `$4` are the tenant and the athlete as `athlete_commitments`
/// spells them, `$5` is now.
pub(crate) const REST_COMMITMENT_VERDICT_SQL: &str = r"
            UPDATE routines
            SET state = 'paused', next_slot_ms = NULL, next_fire_ms = NULL, deferrals = 0,
                updated_at_ms = $5
            WHERE tenant_id = $1 AND id = $2 AND kind = 'commitment_verdict'
              AND NOT EXISTS (SELECT 1 FROM athlete_commitments
                              WHERE tenant_id = $3 AND user_id = $4
                                AND status IN ('open', 'labeled'))
            ";

/// The `$4` of [`ENSURE_COMMITMENT_VERDICT_SQL`]: the local hour a verdict
/// routine fires at.
pub(crate) fn commitment_verdict_hour() -> i64 {
    i64::from(COMMITMENT_VERDICT_HOUR)
}

/// How long past a new commitment's window end a verdict routine may be
/// sleeping before it is unscheduled: the routine's first slot after the
/// window is under a day away, so a slot later than this is a later
/// morning's.
const SLEEPING_PAST_MS: i64 = 24 * 60 * 60 * 1000;

/// The `$4` of [`WAKE_COMMITMENT_VERDICT_SQL`] for a commitment whose window
/// ends at `window_end`.
pub(crate) fn sleeping_past(window_end: Timestamp) -> i64 {
    window_end.epoch_millis().saturating_add(SLEEPING_PAST_MS)
}

/// `$3` state, `$4` local hour, `$5` settings. The SET expressions read the
/// row as it was, so a changed state or hour unschedules it and an unchanged
/// one keeps its pending firing. Only a morning brief is changed this way, so
/// the statement can never be pointed at another kind's row.
pub(crate) const UPDATE_ROUTINE_SQL: &str = r"
            UPDATE routines
            SET next_slot_ms = CASE WHEN state = $3 AND local_hour = $4 THEN next_slot_ms END,
                next_fire_ms = CASE WHEN state = $3 AND local_hour = $4 THEN next_fire_ms END,
                deferrals = CASE WHEN state = $3 AND local_hour = $4 THEN deferrals ELSE 0 END,
                state = $3, local_hour = $4, settings = $5, updated_at_ms = $6
            WHERE tenant_id = $1 AND id = $2 AND kind = 'morning_brief'
            ";

pub(crate) const ROUTINES_OF_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM routines WHERE tenant_id = $1 AND owner_user_id = $2 ORDER BY created_at_ms, id"
);

pub(crate) const COUNT_ACTIVE_CUSTOM_SQL: &str = r"
            SELECT COUNT(*) FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = 'custom' AND state = 'active'
            ";

/// Lock the owner's custom rows for the rest of the transaction, so a second
/// activation waits for this one's count and write. It changes nothing.
pub(crate) const LOCK_CUSTOM_ROUTINES_SQL: &str = r"
            UPDATE routines SET updated_at_ms = updated_at_ms
            WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = 'custom'
            ";

/// `$4` scope, `$5` scope ref, `$6` trigger kind, `$7` days mask, `$8` local
/// hour, `$9` the instruction, `$10` settings, `$11` the first slot, `$12`
/// now.
pub(crate) const INSERT_CUSTOM_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, scope_ref,
                                  trigger_kind, days_mask, local_hour, prompt, settings, state,
                                  next_slot_ms, next_fire_ms, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, 'custom', $4, $5, $6, $7, $8, $9, $10, 'active', $11, $11,
                    $12, $12)
            ";

pub(crate) const CUSTOM_ROUTINE_STATE_SQL: &str = r"
            SELECT state FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'custom'
            ";

/// `$4` state, `$5` days mask, `$6` local hour, `$7` the instruction, `$8`
/// settings, `$9` the next slot, `$10` now. The SET expressions read the row
/// as it was, so a changed state, day set or hour moves the next firing to
/// `$9` and an unchanged one keeps its pending firing. `trigger_kind` is not
/// written: what makes a routine fire is fixed when it is created.
pub(crate) const UPDATE_CUSTOM_ROUTINE_SQL: &str = r"
            UPDATE routines
            SET next_slot_ms = CASE WHEN state = $4 AND days_mask = $5 AND local_hour = $6
                                    THEN next_slot_ms ELSE $9 END,
                next_fire_ms = CASE WHEN state = $4 AND days_mask = $5 AND local_hour = $6
                                    THEN next_fire_ms ELSE $9 END,
                deferrals = CASE WHEN state = $4 AND days_mask = $5 AND local_hour = $6
                                 THEN deferrals ELSE 0 END,
                state = $4, days_mask = $5, local_hour = $6, prompt = $7, settings = $8,
                updated_at_ms = $10
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'custom'
            ";

pub(crate) const DELETE_CUSTOM_ROUTINE_SQL: &str = r"
            DELETE FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'custom'
            ";

/// Lock one custom row for the rest of the transaction, so its settings are
/// read and written back with nothing in between. It changes nothing.
pub(crate) const LOCK_CUSTOM_ROUTINE_SQL: &str = r"
            UPDATE routines SET updated_at_ms = updated_at_ms
            WHERE tenant_id = $1 AND id = $2 AND kind = 'custom'
            ";

pub(crate) const CUSTOM_ROUTINE_SETTINGS_SQL: &str = r"
            SELECT settings FROM routines
            WHERE tenant_id = $1 AND id = $2 AND kind = 'custom'
            ";

/// `$3` settings, `$4` now. Nothing of its schedule is written, so its
/// pending firing stays.
pub(crate) const SET_CUSTOM_ROUTINE_SETTINGS_SQL: &str = r"
            UPDATE routines SET settings = $3, updated_at_ms = $4
            WHERE tenant_id = $1 AND id = $2 AND kind = 'custom'
            ";

/// The stored `settings` with `review` in place of the one they carried.
pub(crate) fn reviewed_settings_column(stored: &str, review: Review) -> AppResult<String> {
    let mut settings: CustomSettings = serde_json::from_str(stored).map_err(|e| {
        AppError::database(format!("a custom routine's settings are unreadable: {e}"))
    })?;
    settings.review = review;
    custom_settings_column(&settings)
}

/// The stored `settings` of a routine built with the agent, as JSON.
pub(crate) fn custom_settings_column(settings: &CustomSettings) -> AppResult<String> {
    serde_json::to_string(settings)
        .map_err(|e| AppError::internal(format!("routine settings do not serialise: {e}")))
}

/// A count a `COUNT(*)` returned, as the limit compares it.
pub(crate) fn active_count(count: i64) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// The stored `settings` of a routine: its brief settings as JSON, or NULL
/// when it leaves nothing out.
pub(crate) fn settings_column(brief: &BriefSettings) -> AppResult<Option<String>> {
    if brief == &BriefSettings::default() {
        return Ok(None);
    }
    serde_json::to_string(brief)
        .map(Some)
        .map_err(|e| AppError::internal(format!("routine settings do not serialise: {e}")))
}

/// The check-in routine's stored days mask, local hour and state for
/// `cadence` at the hour the athlete chose (`None`: never chose, which is
/// [`CHECK_IN_HOUR`]): its weekdays at that hour, paused for `off`.
pub(crate) fn check_in_routine_columns(
    cadence: CheckInCadence,
    chosen_hour: Option<u32>,
) -> (i64, i64, &'static str) {
    let state = if Schedule::of_check_in(cadence).is_some() {
        RoutineState::Active
    } else {
        RoutineState::Paused
    };
    (
        i64::from(Weekdays::of_cadence(cadence).bits()),
        i64::from(chosen_hour.unwrap_or(CHECK_IN_HOUR)),
        state.as_str(),
    )
}

macro_rules! impl_routine_repository {
    ($ty:ty, $ids:ident, $row:ty) => {
        fn routine_from_row(
            row: &$row,
        ) -> AppResult<$crate::repositories::routines::DecodedRoutine> {
            fn column<'r, T>(row: &'r $row, name: &str) -> AppResult<T>
            where
                T: sqlx::Decode<'r, <$row as sqlx::Row>::Database>
                    + sqlx::Type<<$row as sqlx::Row>::Database>,
            {
                row.try_get(name)
                    .map_err(|e| AppError::database(format!("Invalid routines.{name} column: {e}")))
            }
            $crate::repositories::routines::RoutineColumns {
                id: $ids::read(row, "id")?,
                tenant_id: $ids::read(row, "tenant_id")?,
                owner_user_id: $ids::read(row, "owner_user_id")?,
                kind: column(row, "kind")?,
                scope: column(row, "scope")?,
                scope_ref: column(row, "scope_ref")?,
                trigger_kind: column(row, "trigger_kind")?,
                days_mask: column(row, "days_mask")?,
                local_hour: column(row, "local_hour")?,
                prompt: column(row, "prompt")?,
                state_label: column(row, "state")?,
                next_slot_ms: column(row, "next_slot_ms")?,
                next_fire_ms: column(row, "next_fire_ms")?,
                deferrals: column(row, "deferrals")?,
                last_fired_at_ms: column(row, "last_fired_at_ms")?,
                settings: column(row, "settings")?,
            }
            .into_routine()
        }

        #[async_trait::async_trait]
        impl RoutineRepository for $ty {
            async fn active_routines(&self, tenant_id: TenantId) -> AppResult<Vec<Routine>> {
                let rows = sqlx::query(ACTIVE_ROUTINES_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("Failed to list routines: {e}")))?;
                let mut routines = Vec::with_capacity(rows.len());
                for row in &rows {
                    routines.extend(routine_from_row(row)?.known());
                }
                Ok(routines)
            }

            async fn routine(&self, tenant_id: TenantId, id: Uuid) -> AppResult<Option<Routine>> {
                let row = sqlx::query(ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("Failed to read a routine: {e}")))?;
                Ok(row
                    .as_ref()
                    .map(routine_from_row)
                    .transpose()?
                    .and_then($crate::repositories::routines::DecodedRoutine::known))
            }

            async fn builtin_routine(
                &self,
                tenant_id: TenantId,
                owner_user_id: Uuid,
                kind: RoutineKind,
            ) -> AppResult<Option<Routine>> {
                let row = sqlx::query(BUILTIN_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner_user_id))
                    .bind(kind.as_str())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a built-in routine: {e}"))
                    })?;
                Ok(row
                    .as_ref()
                    .map(routine_from_row)
                    .transpose()?
                    .and_then($crate::repositories::routines::DecodedRoutine::known))
            }

            async fn schedule_routine(
                &self,
                tenant_id: TenantId,
                id: Uuid,
                expected: Option<Timestamp>,
                next: NextFiring,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(SCHEDULE_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .bind(expected.map(Timestamp::epoch_millis))
                    .bind(next.slot.map(Timestamp::epoch_millis))
                    .bind(next.fire.map(Timestamp::epoch_millis))
                    .bind(i64::from(next.deferrals))
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to schedule a routine: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn record_routine_fired(
                &self,
                tenant_id: TenantId,
                id: Uuid,
                expected: Option<Timestamp>,
                fired_at: Timestamp,
                next: NextFiring,
            ) -> AppResult<bool> {
                let result = sqlx::query(RECORD_ROUTINE_FIRED_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .bind(expected.map(Timestamp::epoch_millis))
                    .bind(next.slot.map(Timestamp::epoch_millis))
                    .bind(next.fire.map(Timestamp::epoch_millis))
                    .bind(i64::from(next.deferrals))
                    .bind(fired_at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to record a routine firing: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn ensure_builtin_routine(&self, new: &NewBuiltinRoutine) -> AppResult<bool> {
                let (trigger_kind, days_mask, local_hour) =
                    $crate::repositories::routines::trigger_columns(new.trigger);
                let result = sqlx::query(ENSURE_BUILTIN_ROUTINE_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.owner))
                    .bind(new.kind.as_str())
                    .bind(new.scope.as_str())
                    .bind(trigger_kind)
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(new.at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to create a built-in routine: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn ensure_group_routine(&self, new: &NewGroupRoutine) -> AppResult<bool> {
                let result = sqlx::query(ENSURE_GROUP_ROUTINE_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.owner))
                    .bind(new.kind.as_str())
                    .bind(new.group.to_string())
                    .bind(i64::from(new.schedule.days().bits()))
                    .bind(i64::from(new.schedule.hour()))
                    .bind(new.at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to create a group's routine: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn group_routines(
                &self,
                tenant_id: TenantId,
                kind: RoutineKind,
            ) -> AppResult<Vec<Routine>> {
                let rows = sqlx::query(GROUP_ROUTINES_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(kind.as_str())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list a tenant's group routines: {e}"))
                    })?;
                let mut routines = Vec::with_capacity(rows.len());
                for row in &rows {
                    routines.extend(routine_from_row(row)?.known());
                }
                Ok(routines)
            }

            async fn set_group_routine_state(
                &self,
                tenant_id: TenantId,
                id: Uuid,
                state: RoutineState,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(SET_GROUP_ROUTINE_STATE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .bind(state.as_str())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to set a group routine's state: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn wake_commitment_verdict(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
                at: Timestamp,
            ) -> AppResult<()> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to wake a verdict routine: {e}"))
                };
                sqlx::query(ENSURE_COMMITMENT_VERDICT_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind($crate::repositories::routines::commitment_verdict_hour())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(failed)?;
                // No slot is later than this: only a resting one is changed.
                sqlx::query(WAKE_COMMITMENT_VERDICT_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind(at.epoch_millis())
                    .bind(i64::MAX)
                    .execute(self.pool())
                    .await
                    .map_err(failed)?;
                Ok(())
            }

            async fn rest_commitment_verdict(
                &self,
                tenant_id: TenantId,
                id: Uuid,
                owner: Uuid,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(REST_COMMITMENT_VERDICT_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .bind(tenant_id.to_string())
                    .bind(owner.to_string())
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to rest a verdict routine: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn event_routines(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
                whose: $crate::repositories::routines::WhoseActivity,
            ) -> AppResult<Vec<Routine>> {
                let rows = sqlx::query(EVENT_ROUTINES_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind(whose.scope_ref())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list an owner's event routines: {e}"))
                    })?;
                let mut routines = Vec::with_capacity(rows.len());
                for row in &rows {
                    routines.extend(routine_from_row(row)?.known());
                }
                Ok(routines)
            }

            async fn update_routine(
                &self,
                tenant_id: TenantId,
                id: Uuid,
                change: &RoutineChange,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(UPDATE_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .bind(change.state.as_str())
                    .bind(i64::from(change.hour))
                    .bind($crate::repositories::routines::settings_column(
                        &change.brief,
                    )?)
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("Failed to update a routine: {e}")))?;
                Ok(result.rows_affected() > 0)
            }

            async fn routines_of(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
            ) -> AppResult<Vec<Routine>> {
                let rows = sqlx::query(ROUTINES_OF_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to list an owner's routines: {e}"))
                    })?;
                let mut routines = Vec::with_capacity(rows.len());
                for row in &rows {
                    routines.extend(routine_from_row(row)?.known());
                }
                Ok(routines)
            }

            async fn count_active_custom(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
            ) -> AppResult<u32> {
                let count: i64 = sqlx::query_scalar(COUNT_ACTIVE_CUSTOM_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to count active routines: {e}"))
                    })?;
                Ok($crate::repositories::routines::active_count(count))
            }

            async fn create_custom_routine(
                &self,
                new: &NewCustomRoutine<'_>,
                limit: u32,
            ) -> AppResult<Activation<Uuid>> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to create a custom routine: {e}"))
                };
                let settings =
                    $crate::repositories::routines::custom_settings_column(new.settings)?;
                let mut tx = self.pool().begin().await.map_err(failed)?;
                sqlx::query(LOCK_CUSTOM_ROUTINES_SQL)
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.owner))
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                let count: i64 = sqlx::query_scalar(COUNT_ACTIVE_CUSTOM_SQL)
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.owner))
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(failed)?;
                let active = $crate::repositories::routines::active_count(count);
                if active >= limit {
                    return Ok(Activation::AtLimit { active });
                }
                let id = Uuid::new_v4();
                let (trigger_kind, days_mask, local_hour) =
                    $crate::repositories::routines::trigger_columns(new.trigger);
                sqlx::query(INSERT_CUSTOM_ROUTINE_SQL)
                    .bind($ids::bind(id))
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.owner))
                    .bind(new.scope.as_str())
                    .bind(new.subject.map(|athlete| athlete.to_string()))
                    .bind(trigger_kind)
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(new.instruction)
                    .bind(settings)
                    .bind(new.first_slot.map(Timestamp::epoch_millis))
                    .bind(new.at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)?;
                Ok(Activation::Done(id))
            }

            async fn update_custom_routine(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
                id: Uuid,
                change: &CustomChange<'_>,
                limit: u32,
                at: Timestamp,
            ) -> AppResult<Activation<bool>> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to update a custom routine: {e}"))
                };
                let settings =
                    $crate::repositories::routines::custom_settings_column(change.settings)?;
                let mut tx = self.pool().begin().await.map_err(failed)?;
                sqlx::query(LOCK_CUSTOM_ROUTINES_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                let stored: Option<String> = sqlx::query_scalar(CUSTOM_ROUTINE_STATE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind($ids::bind(id))
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(failed)?;
                let Some(stored) = stored else {
                    return Ok(Activation::Done(false));
                };
                let activates =
                    change.state == RoutineState::Active && stored != RoutineState::Active.as_str();
                if activates {
                    let count: i64 = sqlx::query_scalar(COUNT_ACTIVE_CUSTOM_SQL)
                        .bind($ids::bind(tenant_id.as_uuid()))
                        .bind($ids::bind(owner))
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(failed)?;
                    let active = $crate::repositories::routines::active_count(count);
                    if active >= limit {
                        return Ok(Activation::AtLimit { active });
                    }
                }
                let (_, days_mask, local_hour) =
                    $crate::repositories::routines::trigger_columns(change.trigger);
                let result = sqlx::query(UPDATE_CUSTOM_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind($ids::bind(id))
                    .bind(change.state.as_str())
                    .bind(days_mask)
                    .bind(local_hour)
                    .bind(change.instruction)
                    .bind(settings)
                    .bind(change.next.map(Timestamp::epoch_millis))
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)?;
                Ok(Activation::Done(result.rows_affected() > 0))
            }

            async fn delete_custom_routine(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
                id: Uuid,
            ) -> AppResult<bool> {
                let result = sqlx::query(DELETE_CUSTOM_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind($ids::bind(id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to delete a custom routine: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn note_review(
                &self,
                tenant_id: TenantId,
                id: Uuid,
                review: Review,
                at: Timestamp,
            ) -> AppResult<bool> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to note a routine's review: {e}"))
                };
                let mut tx = self.pool().begin().await.map_err(failed)?;
                sqlx::query(LOCK_CUSTOM_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                let stored: Option<Option<String>> =
                    sqlx::query_scalar(CUSTOM_ROUTINE_SETTINGS_SQL)
                        .bind($ids::bind(tenant_id.as_uuid()))
                        .bind($ids::bind(id))
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(failed)?;
                let Some(Some(stored)) = stored else {
                    return Ok(false);
                };
                let settings =
                    $crate::repositories::routines::reviewed_settings_column(&stored, review)?;
                let result = sqlx::query(SET_CUSTOM_ROUTINE_SETTINGS_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(id))
                    .bind(settings)
                    .bind(at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)?;
                Ok(result.rows_affected() > 0)
            }
        }
    };
}
pub(crate) use impl_routine_repository;
