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
//! same transaction ([`UPSERT_CHECK_IN_ROUTINE_SQL`], used by
//! [`super::check_in_preferences`]), and resets its next firing so the engine
//! schedules it afresh.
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

use std::fmt;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::check_in::CHECK_IN_HOUR;
use pierre_core::models::{
    BriefSettings, CheckInCadence, CustomRoutine, CustomSettings, Routine, RoutineKind,
    RoutineScope, RoutineState, RoutineTrigger, Schedule, TenantId, Weekdays,
};
use tracing::warn;
use uuid::Uuid;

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

    /// Give `owner_user_id` the built-in routine of `kind` over `scope`,
    /// active on `schedule`, unless they already have one, whatever its state.
    /// `true` when it was created.
    async fn ensure_builtin_routine(
        &self,
        tenant_id: TenantId,
        owner_user_id: Uuid,
        kind: RoutineKind,
        scope: RoutineScope,
        schedule: Schedule,
        at: Timestamp,
    ) -> AppResult<bool>;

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
    /// routine `id`. A changed state, day set or hour moves its next firing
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
    /// When it fires.
    pub schedule: Schedule,
    /// What it runs.
    pub instruction: &'routine str,
    /// Its title and flags.
    pub settings: &'routine CustomSettings,
    /// The first slot it fires for; `None` leaves it for the engine's
    /// reconcile to schedule.
    pub first_slot: Option<Timestamp>,
    /// When it is created.
    pub at: Timestamp,
}

/// What its owner sets on a routine built with the agent.
#[derive(Debug, Clone, Copy)]
pub struct CustomChange<'routine> {
    /// When it fires.
    pub schedule: Schedule,
    /// What it runs.
    pub instruction: &'routine str,
    /// Its title and flags.
    pub settings: &'routine CustomSettings,
    /// Whether it fires.
    pub state: RoutineState,
    /// The slot it fires for next when its state, days or hour changed;
    /// `None` for a paused one.
    pub next: Option<Timestamp>,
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

/// Write an athlete's check-in routine from the cadence and hour they chose:
/// `$4` the days mask, `$5` the local hour, `$6` the state. Run in the cadence's own
/// transaction. A changed schedule is unscheduled until the engine schedules
/// it again, so a wake queued for the old one finds nothing to fire.
pub(crate) const UPSERT_CHECK_IN_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind,
                                  days_mask, local_hour, state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, 'check_in', 'me', 'schedule', $4, $5, $6, $7, $7)
            ON CONFLICT (tenant_id, owner_user_id, kind) WHERE kind <> 'custom' DO UPDATE SET
                days_mask = excluded.days_mask,
                local_hour = excluded.local_hour,
                state = excluded.state,
                next_slot_ms = NULL,
                next_fire_ms = NULL,
                deferrals = 0,
                updated_at_ms = excluded.updated_at_ms
            ";

/// Create a built-in routine unless its owner already has one of that kind:
/// `$4` kind, `$5` scope, `$6` days mask, `$7` local hour.
pub(crate) const ENSURE_BUILTIN_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind,
                                  days_mask, local_hour, state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $5, 'schedule', $6, $7, 'active', $8, $8)
            ON CONFLICT (tenant_id, owner_user_id, kind) WHERE kind <> 'custom' DO NOTHING
            ";

/// `$3` state, `$4` local hour, `$5` settings. The SET expressions read the
/// row as it was, so a changed state or hour unschedules it and an unchanged
/// one keeps its pending firing.
pub(crate) const UPDATE_ROUTINE_SQL: &str = r"
            UPDATE routines
            SET next_slot_ms = CASE WHEN state = $3 AND local_hour = $4 THEN next_slot_ms END,
                next_fire_ms = CASE WHEN state = $3 AND local_hour = $4 THEN next_fire_ms END,
                deferrals = CASE WHEN state = $3 AND local_hour = $4 THEN deferrals ELSE 0 END,
                state = $3, local_hour = $4, settings = $5, updated_at_ms = $6
            WHERE tenant_id = $1 AND id = $2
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

/// `$4` scope, `$5` scope ref, `$6` days mask, `$7` local hour, `$8` the
/// instruction, `$9` settings, `$10` the first slot, `$11` now.
pub(crate) const INSERT_CUSTOM_ROUTINE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, scope_ref,
                                  trigger_kind, days_mask, local_hour, prompt, settings, state,
                                  next_slot_ms, next_fire_ms, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, 'custom', $4, $5, 'schedule', $6, $7, $8, $9, 'active', $10, $10,
                    $11, $11)
            ";

pub(crate) const CUSTOM_ROUTINE_STATE_SQL: &str = r"
            SELECT state FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'custom'
            ";

/// `$4` state, `$5` days mask, `$6` local hour, `$7` the instruction, `$8`
/// settings, `$9` the next slot, `$10` now. The SET expressions read the row
/// as it was, so a changed state, day set or hour moves the next firing to
/// `$9` and an unchanged one keeps its pending firing.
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

/// The stored `trigger_kind` of the one trigger this binary reads.
const SCHEDULE_TRIGGER: &str = "schedule";

/// One routine row, decoded column by column by the backend that read it.
#[derive(Debug)]
pub(crate) struct RoutineColumns {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid,
    pub kind: String,
    pub scope: String,
    pub scope_ref: Option<String>,
    pub trigger_kind: String,
    pub days_mask: i64,
    pub local_hour: i64,
    pub prompt: Option<String>,
    pub state_label: String,
    pub next_slot_ms: Option<i64>,
    pub next_fire_ms: Option<i64>,
    pub deferrals: i64,
    pub last_fired_at_ms: Option<i64>,
    pub settings: Option<String>,
}

/// What a routine row decodes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DecodedRoutine {
    /// A routine this binary reads.
    Known(Routine),
    /// A row this binary cannot read as a routine: its kind, scope or trigger
    /// is one a newer binary wrote, or it is a routine built with the agent
    /// whose instruction, title or subject is missing or unreadable.
    Unknown(UnknownRoutine),
}

/// A routine row this binary cannot read, and the stored value it stopped at.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnknownRoutine {
    /// The routine's id.
    pub id: Uuid,
    /// The owner's tenant.
    pub tenant_id: Uuid,
    /// The column holding the value: `kind`, `scope`, `trigger_kind`, or a
    /// custom routine's `prompt`, `settings` or `scope_ref`.
    pub column: &'static str,
    /// The stored spelling this binary does not know; for a custom routine's
    /// instruction or settings, only whether the column was `missing` or
    /// `unreadable`, never its text.
    pub value: String,
}

impl DecodedRoutine {
    /// The routine, or `None` with a warning for a row this binary does not
    /// know.
    pub(crate) fn known(self) -> Option<Routine> {
        match self {
            Self::Known(routine) => Some(routine),
            Self::Unknown(unknown) => {
                warn!(
                    routine_id = %unknown.id,
                    tenant_id = %unknown.tenant_id,
                    column = unknown.column,
                    value = %unknown.value,
                    "Routines: a row this binary does not know was left out of the read"
                );
                None
            }
        }
    }
}

impl RoutineColumns {
    /// The routine the columns describe, or the row as
    /// [`DecodedRoutine::Unknown`] when its kind, scope or trigger is a
    /// spelling this binary does not know. Those three are read before
    /// anything else: the other columns of a row a newer binary wrote mean
    /// what that binary says, so nothing here judges them.
    ///
    /// A routine built with the agent with no instruction, unreadable
    /// settings, or an athlete scope naming no athlete is `Unknown` too: one
    /// such row is left out, never fatal to its tenant's read.
    ///
    /// # Errors
    ///
    /// A database error naming the column when a known routine's state, days,
    /// hour or a built-in's settings is not readable, or a timestamp is out
    /// of range.
    pub(crate) fn into_routine(self) -> AppResult<DecodedRoutine> {
        let bad = |column: &str, value: &dyn fmt::Debug| {
            AppError::database(format!("routines.{column} {value:?} is not readable"))
        };
        let (id, tenant_id) = (self.id, self.tenant_id);
        let unknown = |column: &'static str, value: String| {
            Ok(DecodedRoutine::Unknown(UnknownRoutine {
                id,
                tenant_id,
                column,
                value,
            }))
        };
        let Some(kind) = RoutineKind::parse(&self.kind) else {
            return unknown("kind", self.kind);
        };
        let Some(scope) = RoutineScope::parse(&self.scope) else {
            return unknown("scope", self.scope);
        };
        if self.trigger_kind != SCHEDULE_TRIGGER {
            return unknown("trigger_kind", self.trigger_kind);
        }
        let state = RoutineState::parse(&self.state_label)
            .ok_or_else(|| bad("state", &self.state_label))?;
        let days = u8::try_from(self.days_mask)
            .ok()
            .and_then(Weekdays::from_bits)
            .ok_or_else(|| bad("days_mask", &self.days_mask))?;
        let hour =
            u32::try_from(self.local_hour).map_err(|_| bad("local_hour", &self.local_hour))?;
        // A schedule with no day is a paused check-in's: no trigger to read.
        let trigger = Schedule::try_new(days, hour).map(RoutineTrigger::Schedule);
        let at = |column: &str, ms: Option<i64>| {
            ms.map(|ms| Timestamp::from_epoch_millis(ms).map_err(|_| bad(column, &ms)))
                .transpose()
        };
        let subject = match (scope, self.scope_ref.as_deref().map(Uuid::parse_str)) {
            (RoutineScope::Athlete, Some(Ok(athlete))) => Some(athlete),
            (RoutineScope::Athlete, _) => {
                return unknown("scope_ref", self.scope_ref.unwrap_or_default())
            }
            (RoutineScope::Me | RoutineScope::Roster, _) => None,
        };
        let (custom, brief) = if kind == RoutineKind::Custom {
            let Some(instruction) = self.prompt.filter(|prompt| !prompt.trim().is_empty()) else {
                return unknown("prompt", "missing".to_owned());
            };
            let Some(settings) = self.settings.as_deref() else {
                return unknown("settings", "missing".to_owned());
            };
            let Ok(settings) = serde_json::from_str::<CustomSettings>(settings) else {
                return unknown("settings", "unreadable".to_owned());
            };
            let custom = CustomRoutine {
                instruction,
                title: settings.title,
                asks: settings.asks,
                push: settings.push,
            };
            (Some(custom), BriefSettings::default())
        } else {
            let brief = self
                .settings
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| bad("settings", &self.settings))?
                .unwrap_or_default();
            (None, brief)
        };
        Ok(DecodedRoutine::Known(Routine {
            id,
            tenant_id: TenantId::from_uuid(tenant_id),
            owner_user_id: self.owner_user_id,
            kind,
            scope,
            trigger,
            state,
            next_slot: at("next_slot_ms", self.next_slot_ms)?,
            next_fire: at("next_fire_ms", self.next_fire_ms)?,
            deferrals: u32::try_from(self.deferrals)
                .map_err(|_| bad("deferrals", &self.deferrals))?,
            last_fired_at: at("last_fired_at_ms", self.last_fired_at_ms)?,
            brief,
            subject,
            custom,
        }))
    }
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

            async fn ensure_builtin_routine(
                &self,
                tenant_id: TenantId,
                owner_user_id: Uuid,
                kind: RoutineKind,
                scope: RoutineScope,
                schedule: Schedule,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(ENSURE_BUILTIN_ROUTINE_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner_user_id))
                    .bind(kind.as_str())
                    .bind(scope.as_str())
                    .bind(i64::from(schedule.days().bits()))
                    .bind(i64::from(schedule.hour()))
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to create a built-in routine: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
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
                sqlx::query(INSERT_CUSTOM_ROUTINE_SQL)
                    .bind($ids::bind(id))
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.owner))
                    .bind(new.scope.as_str())
                    .bind(new.subject.map(|athlete| athlete.to_string()))
                    .bind(i64::from(new.schedule.days().bits()))
                    .bind(i64::from(new.schedule.hour()))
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
                let result = sqlx::query(UPDATE_CUSTOM_ROUTINE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind($ids::bind(id))
                    .bind(change.state.as_str())
                    .bind(i64::from(change.schedule.days().bits()))
                    .bind(i64::from(change.schedule.hour()))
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
        }
    };
}
pub(crate) use impl_routine_repository;

#[cfg(test)]
mod tests {
    use super::*;

    /// An active daily check-in at 08:00, as its columns are stored.
    fn check_in_columns() -> RoutineColumns {
        RoutineColumns {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            owner_user_id: Uuid::new_v4(),
            kind: "check_in".to_owned(),
            scope: "me".to_owned(),
            scope_ref: None,
            trigger_kind: "schedule".to_owned(),
            days_mask: 127,
            local_hour: 8,
            prompt: None,
            state_label: "active".to_owned(),
            next_slot_ms: None,
            next_fire_ms: None,
            deferrals: 0,
            last_fired_at_ms: None,
            settings: None,
        }
    }

    #[test]
    fn a_known_row_decodes_to_its_routine() {
        let decoded = check_in_columns().into_routine().unwrap();
        let DecodedRoutine::Known(routine) = decoded else {
            panic!("bug: a check-in row this binary wrote decoded as unknown: {decoded:?}");
        };
        assert_eq!(
            routine.kind,
            RoutineKind::CheckIn,
            "bug: a check-in row reads back as another kind"
        );
        assert!(
            routine.schedule().is_some(),
            "bug: a daily 08:00 check-in reads back with no schedule"
        );
    }

    #[test]
    fn a_kind_scope_or_trigger_from_a_newer_binary_decodes_as_unknown() {
        type Set = fn(&mut RoutineColumns, String);
        let cases: [(&str, &str, Set); 3] = [
            ("kind", "digest", |columns, value| columns.kind = value),
            ("scope", "group", |columns, value| columns.scope = value),
            ("trigger_kind", "event", |columns, value| {
                columns.trigger_kind = value;
            }),
        ];
        for (column, value, set) in cases {
            let mut columns = check_in_columns();
            // A newer binary's row need not carry an hour this one accepts.
            columns.local_hour = -1;
            set(&mut columns, value.to_owned());
            let (id, tenant_id) = (columns.id, columns.tenant_id);
            assert_eq!(
                columns.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    id,
                    tenant_id,
                    column,
                    value: value.to_owned(),
                }),
                "bug: a row with {column} {value:?} is not reported as unknown by that column"
            );
        }
    }

    /// A daily 08:00 routine built with the agent, as its columns are stored.
    fn custom_columns() -> RoutineColumns {
        RoutineColumns {
            kind: "custom".to_owned(),
            prompt: Some("Ask me how my legs feel this morning.".to_owned()),
            settings: Some(r#"{"title":"Legs check","asks":true}"#.to_owned()),
            ..check_in_columns()
        }
    }

    #[test]
    fn a_custom_row_decodes_to_its_instruction_title_and_flags() {
        let decoded = custom_columns().into_routine().unwrap();
        let DecodedRoutine::Known(routine) = decoded else {
            panic!("bug: a custom row this binary wrote decoded as unknown: {decoded:?}");
        };
        assert_eq!(
            routine.custom,
            Some(CustomRoutine {
                instruction: "Ask me how my legs feel this morning.".to_owned(),
                title: "Legs check".to_owned(),
                asks: true,
                push: true,
            }),
            "bug: a custom routine does not read back what its row stores"
        );
        assert_eq!(
            routine.brief,
            BriefSettings::default(),
            "bug: a custom routine's settings were read as a brief's"
        );
    }

    #[test]
    fn a_custom_row_with_no_instruction_is_left_out_not_fatal() {
        type Corrupt = fn(&mut RoutineColumns);
        let cases: [(&str, &str, Corrupt); 4] = [
            ("prompt", "missing", |columns| columns.prompt = None),
            ("prompt", "missing", |columns| {
                columns.prompt = Some("  ".to_owned());
            }),
            ("settings", "missing", |columns| columns.settings = None),
            ("settings", "unreadable", |columns| {
                columns.settings = Some("not json".to_owned());
            }),
        ];
        for (column, value, corrupt) in cases {
            let mut columns = custom_columns();
            corrupt(&mut columns);
            let (id, tenant_id) = (columns.id, columns.tenant_id);
            assert_eq!(
                columns.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    id,
                    tenant_id,
                    column,
                    value: value.to_owned(),
                }),
                "bug: a custom row with a {value} {column} is not left out by that column"
            );
        }
    }

    #[test]
    fn an_athlete_scope_reads_its_athlete_and_one_naming_nobody_is_left_out() {
        let athlete = Uuid::new_v4();
        let mut columns = custom_columns();
        "athlete".clone_into(&mut columns.scope);
        columns.scope_ref = Some(athlete.to_string());
        let DecodedRoutine::Known(routine) = columns.into_routine().unwrap() else {
            panic!("bug: a routine about one athlete decoded as unknown");
        };
        assert_eq!(
            routine.subject,
            Some(athlete),
            "bug: an athlete-scoped routine does not name its athlete"
        );
        let mut nobody = custom_columns();
        "athlete".clone_into(&mut nobody.scope);
        assert!(
            matches!(
                nobody.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    column: "scope_ref",
                    ..
                })
            ),
            "bug: an athlete-scoped routine naming nobody was read as a routine"
        );
    }

    #[test]
    fn a_corrupt_known_row_still_fails() {
        type Corrupt = fn(&mut RoutineColumns);
        let cases: [(&str, Corrupt); 5] = [
            ("state", |columns| {
                "archived".clone_into(&mut columns.state_label);
            }),
            ("days_mask", |columns| columns.days_mask = 255),
            ("local_hour", |columns| columns.local_hour = -1),
            ("deferrals", |columns| columns.deferrals = -1),
            ("settings", |columns| {
                columns.settings = Some("not json".to_owned());
            }),
        ];
        for (column, corrupt) in cases {
            let mut columns = check_in_columns();
            corrupt(&mut columns);
            let error = columns
                .into_routine()
                .expect_err("bug: a known row with an unreadable column was tolerated");
            assert!(
                format!("{error:?}").contains(&format!("routines.{column}")),
                "bug: a known row with an unreadable {column} failed on another column: {error:?}"
            );
        }
    }
}
