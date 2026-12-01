// ABOUTME: Repository trait for the unusual-break routine's consent: the row that is the switch and the receipt that outlives it
// ABOUTME: A grant or a withdrawal moves the routine row and appends its receipt in one transaction, on both backends

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The athlete's own break baseline consent (carnet#1793, carnet#1797).
//!
//! **The routine row is the switch, the receipt table is the proof, and they
//! move in one transaction.**
//!
//! - An active `baseline_nudge` row is the grant
//!   ([`pierre_core::models::BaselineGrant`]). Turning the routine on inserts
//!   the row, or makes a paused one active again
//!   ([`RoutineConsentRepository::grant_baseline_nudge`]).
//! - Pausing or deleting the row withdraws it
//!   ([`RoutineConsentRepository::withdraw_baseline_nudge`]). A delete also
//!   takes the routine's runs and its per-break claims.
//! - Each change that moved the row appends one row to
//!   `routine_consent_events`: `granted`, with the language and the full text
//!   of the card the athlete confirmed, or `withdrawn`. A second pause, or a
//!   grant on a row already on, moves nothing and appends nothing.
//!
//! Nothing reads the receipts to decide whether the routine runs: the engine
//! fires only an active row. They are append-only and outlive the routine; an
//! account reset keeps them ([`super::account_reset`]).
//!
//! A binary from before this kind wipes the row on an account reset without
//! appending a withdrawal, leaving a history that ends on `granted` with no
//! row. [`RoutineConsentRepository::close_orphan_grants`] ends such a history
//! on what stands.
//!
//! Every statement is keyed by `tenant_id` and by the athlete.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use uuid::Uuid;

/// How a grant was given: a press on the card's Turn on. Persisted.
pub const CONSENT_SOURCE_CARD: &str = "card";
/// How a withdrawal was given: a press on Turn off in chat. Persisted.
pub const CONSENT_SOURCE_CHAT_CARD: &str = "chat_card";
/// How a withdrawal was given: a pause or a delete in Settings. Persisted.
pub const CONSENT_SOURCE_SETTINGS: &str = "settings";
/// A withdrawal an account reset recorded before it wiped the row. Persisted.
pub const CONSENT_SOURCE_ACCOUNT_RESET: &str = "account_reset";
/// A withdrawal the reconcile recorded for a grant whose row is gone.
/// Persisted.
pub const CONSENT_SOURCE_RECONCILE: &str = "reconcile";

/// Whether a receipt records a grant or a withdrawal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentEventKind {
    /// The athlete turned it on.
    Granted,
    /// It was turned off, by the athlete or with their account's data.
    Withdrawn,
}

impl ConsentEventKind {
    /// The stored spelling. Persisted: rows carry it, and the table's CHECK
    /// names both.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Withdrawn => "withdrawn",
        }
    }

    /// Read the stored spelling back; anything else is `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Granted, Self::Withdrawn]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

/// One receipt: a grant or a withdrawal, as it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentEvent {
    /// A grant or a withdrawal.
    pub event: ConsentEventKind,
    /// How it was given: one of the `CONSENT_SOURCE_*` spellings.
    pub source: String,
    /// Where a card's button was pressed; `None` for a pause or a delete in
    /// Settings, which names no surface, and for a write no person made.
    pub surface: Option<String>,
    /// The language of the card confirmed; `None` on a withdrawal.
    pub locale: Option<String>,
    /// The full text of the card confirmed; `None` on a withdrawal.
    pub wording: Option<String>,
    /// When it happened.
    pub occurred_at: Timestamp,
}

/// The unusual-break routine, as its owner turns it on.
#[derive(Debug, Clone, Copy)]
pub struct NewBaselineGrant<'grant> {
    /// The owner's home tenant, where the routine lives.
    pub tenant_id: TenantId,
    /// The athlete who turns it on.
    pub owner: Uuid,
    /// The hour of their own clock it checks at.
    pub hour: u32,
    /// The first slot it checks for; `None` leaves it for the engine's
    /// reconcile to schedule.
    pub first_slot: Option<Timestamp>,
    /// How the grant was given.
    pub source: &'grant str,
    /// Where the button was pressed.
    pub surface: Option<&'grant str>,
    /// The language of the card they confirmed.
    pub locale: &'grant str,
    /// The full text of the card they confirmed, as it was drawn.
    pub wording: &'grant str,
    /// When they confirmed it.
    pub at: Timestamp,
}

/// What a grant did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granted {
    /// The routine was created, active, and the grant recorded.
    Created(Uuid),
    /// A paused routine was made active again, and the grant recorded.
    Resumed(Uuid),
    /// It was already on: nothing moved and nothing was recorded.
    AlreadyOn(Uuid),
}

impl Granted {
    /// The routine that now stands active.
    #[must_use]
    pub const fn routine_id(self) -> Uuid {
        match self {
            Self::Created(id) | Self::Resumed(id) | Self::AlreadyOn(id) => id,
        }
    }
}

/// How the routine is withdrawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    /// The row stays, paused: turning it back on mid-break does not repeat
    /// the message its claims already account for.
    Pause,
    /// The row goes, with its runs and its per-break claims.
    Delete,
}

/// A withdrawal of the unusual-break routine.
#[derive(Debug, Clone, Copy)]
pub struct BaselineWithdrawal<'withdrawal> {
    /// The owner's home tenant.
    pub tenant_id: TenantId,
    /// The athlete who withdraws.
    pub owner: Uuid,
    /// The routine.
    pub routine_id: Uuid,
    /// Pause it or delete it.
    pub how: Withdrawal,
    /// How the withdrawal was given.
    pub source: &'withdrawal str,
    /// Where the card's button was pressed; `None` from Settings.
    pub surface: Option<&'withdrawal str>,
    /// When.
    pub at: Timestamp,
}

/// What a withdrawal did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawn {
    /// The routine was on: it is now paused or gone, and the withdrawal is
    /// recorded.
    Done,
    /// The routine was already paused: a pause changed nothing, a delete
    /// removed the row; no second withdrawal is recorded either way.
    AlreadyOff,
    /// The athlete has no such routine.
    NotFound,
}

/// The unusual-break routine's switch and its receipts.
#[async_trait]
pub trait RoutineConsentRepository: Send + Sync {
    /// Insert the routine, or make a paused one active again at the hour
    /// asked, and append `granted`. One transaction.
    async fn grant_baseline_nudge(&self, grant: &NewBaselineGrant<'_>) -> AppResult<Granted>;

    /// Pause or delete the routine and append `withdrawn` when it was on.
    /// One transaction.
    async fn withdraw_baseline_nudge(
        &self,
        withdrawal: &BaselineWithdrawal<'_>,
    ) -> AppResult<Withdrawn>;

    /// Move an active routine to `hour`, with `next` as its next slot.
    /// `false` when `owner` has no such active routine. The grant is
    /// untouched: the hour is not what was consented to.
    async fn set_baseline_hour(
        &self,
        tenant_id: TenantId,
        owner: Uuid,
        routine_id: Uuid,
        hour: u32,
        next: Option<Timestamp>,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Append `withdrawn` (source `reconcile`) for every athlete of
    /// `tenant_id` whose history ends on a grant and who has no active
    /// routine. How many were closed.
    async fn close_orphan_grants(&self, tenant_id: TenantId, at: Timestamp) -> AppResult<u64>;

    /// The athlete's receipts for `purpose`, oldest first.
    async fn consent_events(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        purpose: &str,
    ) -> AppResult<Vec<ConsentEvent>>;
}

/// `$4` the local hour, `$5` the first slot, `$6` now.
///
/// It names no conflict target, for the reason
/// [`super::routines::INSERT_CHECK_IN_ROUTINE_SQL`] gives: the index that
/// keeps a built-in kind to one row per owner may be replaced.
pub(crate) const INSERT_BASELINE_NUDGE_SQL: &str = r"
            INSERT INTO routines (id, tenant_id, owner_user_id, kind, scope, trigger_kind,
                                  days_mask, local_hour, state, next_slot_ms, next_fire_ms,
                                  created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, 'baseline_nudge', 'me', 'schedule', 127, $4, 'active', $5, $5,
                    $6, $6)
            ON CONFLICT DO NOTHING
            ";

/// `$3` the local hour, `$4` the next slot, `$5` now. Only a paused row
/// moves.
pub(crate) const RESUME_BASELINE_NUDGE_SQL: &str = r"
            UPDATE routines
            SET state = 'active', local_hour = $3, next_slot_ms = $4, next_fire_ms = $4,
                deferrals = 0, updated_at_ms = $5
            WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = 'baseline_nudge'
              AND state = 'paused'
            ";

pub(crate) const BASELINE_NUDGE_OF_SQL: &str = r"
            SELECT id, state FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND kind = 'baseline_nudge'
            ";

pub(crate) const BASELINE_NUDGE_STATE_SQL: &str = r"
            SELECT state FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'baseline_nudge'
            ";

/// Only an active row moves, so a second pause changes nothing. A paused
/// row is unscheduled: a wake queued before the pause finds nothing to fire.
pub(crate) const PAUSE_BASELINE_NUDGE_SQL: &str = r"
            UPDATE routines
            SET state = 'paused', next_slot_ms = NULL, next_fire_ms = NULL, deferrals = 0,
                updated_at_ms = $4
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'baseline_nudge'
              AND state = 'active'
            ";

/// `$3` is `<routine id>:break:%`: the claims of the breaks it told.
pub(crate) const DELETE_BREAK_CLAIMS_SQL: &str = r"
            DELETE FROM platform_post_claims
            WHERE tenant_id = $1 AND user_id = $2 AND purpose = 'routine' AND subject LIKE $3
            ";

pub(crate) const DELETE_BASELINE_NUDGE_SQL: &str = r"
            DELETE FROM routines
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'baseline_nudge'
            ";

/// `$4` the local hour, `$5` the next slot, `$6` now. Only an active row
/// moves: a paused one has no hour to check at until a new card turns it on.
pub(crate) const SET_BASELINE_HOUR_SQL: &str = r"
            UPDATE routines
            SET local_hour = $4, next_slot_ms = $5, next_fire_ms = $5, deferrals = 0,
                updated_at_ms = $6
            WHERE tenant_id = $1 AND owner_user_id = $2 AND id = $3 AND kind = 'baseline_nudge'
              AND state = 'active'
            ";

/// `$3` purpose, `$4` event, `$5` source, `$6` surface, `$7` locale, `$8`
/// wording, `$9` when.
pub(crate) const INSERT_CONSENT_EVENT_SQL: &str = r"
            INSERT INTO routine_consent_events (tenant_id, user_id, purpose, event, source,
                                                surface, locale, wording, occurred_at_ms)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ";

/// `$2` purpose, `$3` source, `$4` when. An athlete whose latest receipt is
/// a grant, with no active routine of the kind, gets a withdrawal.
pub(crate) const CLOSE_ORPHAN_GRANTS_SQL: &str = r"
            INSERT INTO routine_consent_events (tenant_id, user_id, purpose, event, source,
                                                occurred_at_ms)
            SELECT e.tenant_id, e.user_id, e.purpose, 'withdrawn', $3, $4
            FROM routine_consent_events e
            WHERE e.tenant_id = $1 AND e.purpose = $2 AND e.event = 'granted'
              AND e.id = (SELECT MAX(l.id) FROM routine_consent_events l
                          WHERE l.tenant_id = e.tenant_id AND l.user_id = e.user_id
                            AND l.purpose = e.purpose)
              AND NOT EXISTS (SELECT 1 FROM routines r
                              WHERE r.tenant_id = e.tenant_id AND r.owner_user_id = e.user_id
                                AND r.kind = 'baseline_nudge' AND r.state = 'active')
            ";

pub(crate) const CONSENT_EVENTS_SQL: &str = r"
            SELECT event, source, surface, locale, wording, occurred_at_ms
            FROM routine_consent_events
            WHERE tenant_id = $1 AND user_id = $2 AND purpose = $3
            ORDER BY id
            ";

/// The `LIKE` pattern that matches every per-break claim of `routine_id`. A
/// uuid holds no `%` or `_`, so the pattern matches nothing else.
pub(crate) fn break_claims_pattern(routine_id: Uuid) -> String {
    format!("{routine_id}:break:%")
}

/// One receipt, from its columns.
///
/// # Errors
/// A database error for an event the table's CHECK should have refused, or a
/// stamp out of range.
pub(crate) fn consent_event(columns: ConsentColumns) -> AppResult<ConsentEvent> {
    let event = ConsentEventKind::parse(&columns.event).ok_or_else(|| {
        AppError::database(format!(
            "routine_consent_events.event {:?} is not readable",
            columns.event
        ))
    })?;
    let occurred_at = Timestamp::from_epoch_millis(columns.occurred_at_ms).map_err(|e| {
        AppError::database(format!(
            "routine_consent_events.occurred_at_ms {} is out of range: {e}",
            columns.occurred_at_ms
        ))
    })?;
    Ok(ConsentEvent {
        event,
        source: columns.source,
        surface: columns.surface,
        locale: columns.locale,
        wording: columns.wording,
        occurred_at,
    })
}

/// One `routine_consent_events` row, decoded column by column by the backend
/// that read it.
#[derive(Debug)]
pub(crate) struct ConsentColumns {
    pub event: String,
    pub source: String,
    pub surface: Option<String>,
    pub locale: Option<String>,
    pub wording: Option<String>,
    pub occurred_at_ms: i64,
}

macro_rules! impl_routine_consent_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl RoutineConsentRepository for $ty {
            async fn grant_baseline_nudge(
                &self,
                grant: &NewBaselineGrant<'_>,
            ) -> AppResult<Granted> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to turn the unusual-break routine on: {e}"))
                };
                let (tenant, owner) = (grant.tenant_id.as_uuid(), grant.owner);
                let slot = grant.first_slot.map(Timestamp::epoch_millis);
                let mut tx = self.pool().begin().await.map_err(failed)?;
                let id = Uuid::new_v4();
                let created = sqlx::query(INSERT_BASELINE_NUDGE_SQL)
                    .bind($ids::bind(id))
                    .bind($ids::bind(tenant))
                    .bind($ids::bind(owner))
                    .bind(i64::from(grant.hour))
                    .bind(slot)
                    .bind(grant.at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?
                    .rows_affected()
                    > 0;
                let granted = if created {
                    Granted::Created(id)
                } else {
                    let resumed = sqlx::query(RESUME_BASELINE_NUDGE_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .bind(i64::from(grant.hour))
                        .bind(slot)
                        .bind(grant.at.epoch_millis())
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?
                        .rows_affected()
                        > 0;
                    let row = sqlx::query(BASELINE_NUDGE_OF_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(failed)?
                        .ok_or_else(|| {
                            AppError::database(
                                "the unusual-break routine was neither created nor found",
                            )
                        })?;
                    let existing = $ids::read(&row, "id")?;
                    if resumed {
                        Granted::Resumed(existing)
                    } else {
                        Granted::AlreadyOn(existing)
                    }
                };
                if !matches!(granted, Granted::AlreadyOn(_)) {
                    sqlx::query(INSERT_CONSENT_EVENT_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .bind(BREAK_BASELINE_PURPOSE)
                        .bind(ConsentEventKind::Granted.as_str())
                        .bind(grant.source)
                        .bind(grant.surface)
                        .bind(Some(grant.locale))
                        .bind(Some(grant.wording))
                        .bind(grant.at.epoch_millis())
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }
                tx.commit().await.map_err(failed)?;
                Ok(granted)
            }

            async fn withdraw_baseline_nudge(
                &self,
                withdrawal: &BaselineWithdrawal<'_>,
            ) -> AppResult<Withdrawn> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to turn the unusual-break routine off: {e}"))
                };
                let (tenant, owner) = (withdrawal.tenant_id.as_uuid(), withdrawal.owner);
                let id = withdrawal.routine_id;
                let mut tx = self.pool().begin().await.map_err(failed)?;
                // The pause is the row lock: it runs first, so two
                // withdrawals racing each other record one receipt.
                let was_active = sqlx::query(PAUSE_BASELINE_NUDGE_SQL)
                    .bind($ids::bind(tenant))
                    .bind($ids::bind(owner))
                    .bind($ids::bind(id))
                    .bind(withdrawal.at.epoch_millis())
                    .execute(&mut *tx)
                    .await
                    .map_err(failed)?
                    .rows_affected()
                    > 0;
                if !was_active {
                    let stored: Option<String> = sqlx::query_scalar(BASELINE_NUDGE_STATE_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .bind($ids::bind(id))
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(failed)?;
                    if stored.is_none() {
                        return Ok(Withdrawn::NotFound);
                    }
                }
                if was_active {
                    sqlx::query(INSERT_CONSENT_EVENT_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .bind(BREAK_BASELINE_PURPOSE)
                        .bind(ConsentEventKind::Withdrawn.as_str())
                        .bind(withdrawal.source)
                        .bind(withdrawal.surface)
                        .bind(None::<&str>)
                        .bind(None::<&str>)
                        .bind(withdrawal.at.epoch_millis())
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }
                if withdrawal.how == Withdrawal::Delete {
                    sqlx::query(DELETE_BREAK_CLAIMS_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .bind($crate::repositories::routine_consent::break_claims_pattern(
                            id,
                        ))
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                    sqlx::query(DELETE_BASELINE_NUDGE_SQL)
                        .bind($ids::bind(tenant))
                        .bind($ids::bind(owner))
                        .bind($ids::bind(id))
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }
                tx.commit().await.map_err(failed)?;
                Ok(if was_active {
                    Withdrawn::Done
                } else {
                    Withdrawn::AlreadyOff
                })
            }

            async fn set_baseline_hour(
                &self,
                tenant_id: TenantId,
                owner: Uuid,
                routine_id: Uuid,
                hour: u32,
                next: Option<Timestamp>,
                at: Timestamp,
            ) -> AppResult<bool> {
                let result = sqlx::query(SET_BASELINE_HOUR_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(owner))
                    .bind($ids::bind(routine_id))
                    .bind(i64::from(hour))
                    .bind(next.map(Timestamp::epoch_millis))
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to move the unusual-break routine's hour: {e}"
                        ))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn close_orphan_grants(
                &self,
                tenant_id: TenantId,
                at: Timestamp,
            ) -> AppResult<u64> {
                let result = sqlx::query(CLOSE_ORPHAN_GRANTS_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind(BREAK_BASELINE_PURPOSE)
                    .bind($crate::repositories::routine_consent::CONSENT_SOURCE_RECONCILE)
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to close orphaned grants: {e}"))
                    })?;
                Ok(result.rows_affected())
            }

            async fn consent_events(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                purpose: &str,
            ) -> AppResult<Vec<ConsentEvent>> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to read consent receipts: {e}"))
                };
                let rows = sqlx::query(CONSENT_EVENTS_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(purpose)
                    .fetch_all(self.pool())
                    .await
                    .map_err(failed)?;
                rows.iter()
                    .map(|row| {
                        $crate::repositories::routine_consent::consent_event(
                            $crate::repositories::routine_consent::ConsentColumns {
                                event: row.try_get("event").map_err(failed)?,
                                source: row.try_get("source").map_err(failed)?,
                                surface: row.try_get("surface").map_err(failed)?,
                                locale: row.try_get("locale").map_err(failed)?,
                                wording: row.try_get("wording").map_err(failed)?,
                                occurred_at_ms: row.try_get("occurred_at_ms").map_err(failed)?,
                            },
                        )
                    })
                    .collect()
            }
        }
    };
}
pub(crate) use impl_routine_consent_repository;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receipt_reads_back_its_event_and_refuses_an_unknown_one() {
        let columns = |event: &str| ConsentColumns {
            event: event.to_owned(),
            source: CONSENT_SOURCE_CARD.to_owned(),
            surface: Some("web".to_owned()),
            locale: Some("fr".to_owned()),
            wording: Some("la carte".to_owned()),
            occurred_at_ms: 1_800_000_000_000,
        };
        let granted = consent_event(columns("granted")).expect("bug: a grant does not read back");
        assert_eq!(
            (granted.event, granted.wording.as_deref()),
            (ConsentEventKind::Granted, Some("la carte")),
            "bug: a grant lost its event or the card text the athlete confirmed"
        );
        assert_eq!(
            consent_event(columns("withdrawn"))
                .ok()
                .map(|event| event.event),
            Some(ConsentEventKind::Withdrawn),
            "bug: a withdrawal does not read back"
        );
        assert!(
            consent_event(columns("paused")).is_err(),
            "bug: an event the table never stores was read as a receipt"
        );
    }

    #[test]
    fn the_claims_pattern_matches_only_that_routines_breaks() {
        let id = Uuid::new_v4();
        let pattern = break_claims_pattern(id);
        assert_eq!(
            pattern,
            format!("{id}:break:%"),
            "bug: the pattern no longer opens with the routine and its break marker"
        );
        assert_eq!(
            pattern.matches(['%', '_']).count(),
            1,
            "bug: the pattern carries a wildcard beyond its trailing one"
        );
    }
}
