// ABOUTME: Repository trait, statements and shared body for a payer's extra replies: whether they sell, where they bill, over which period
// ABOUTME: One row per payer, written under the payer's lock so a reply being counted never reads a half-moved row (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `reply_overage_settings` holds one row per payer's extra replies.
//!
//! The row says whether replies past the allowance may be sold, the
//! subscription they are billed on, the price they were opened at and that
//! subscription's billing period.
//!
//! It never lives in `subscriptions`: that table is unique on provider and
//! customer, so a row for the extras subscription would overwrite the plan's.
//! The row keeps the extras subscription's own status; whether a sale is held
//! is computed from it and the plan's, never stored.
//!
//! The table carries no `tenant_id`: extra replies are the payer's, whichever
//! tenant a reply was asked in, as on `reply_ledger`, so every statement is
//! scoped by `user_id`, or is a sweep naming payers by id only.
//!
//! Every write takes the payer's lock, the one the reply ledger's count takes
//! (`SQLite`: `BEGIN IMMEDIATE`; Postgres: the same advisory key), so a reply
//! is counted either before a write or after it. The caller holds the
//! payer's billing lock (`SubscriptionsRepository::lock_billing`), which is
//! not re-entrant, so no write here takes it.

use std::fmt;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::billing::ExtrasRefusal;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{SubscriptionStatus, UserCohort, UserId, UserTier};
use uuid::Uuid;

/// Where a payer's extra replies stand, as `reply_overage_settings.state`
/// holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtrasState {
    /// None are sold.
    Off,
    /// The billing provider was asked to bill them, and its answer is not
    /// stored yet.
    Opening,
    /// They sell.
    Live,
    /// They sell no more; the subscription ends once every reply already
    /// sold is reported.
    Closing,
}

impl ExtrasState {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Opening => "opening",
            Self::Live => "live",
            Self::Closing => "closing",
        }
    }

    /// The state a stored value names.
    ///
    /// # Errors
    /// Returns an internal error for a value the table's CHECK does not
    /// allow: the statement and the enum drifted apart.
    pub(crate) fn parse(stored: &str) -> AppResult<Self> {
        match stored {
            "off" => Ok(Self::Off),
            "opening" => Ok(Self::Opening),
            "live" => Ok(Self::Live),
            "closing" => Ok(Self::Closing),
            other => Err(AppError::internal(format!(
                "unknown extra replies state '{other}'"
            ))),
        }
    }
}

impl fmt::Display for ExtrasState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a payer's extra replies are billed on, as
/// `reply_overage_settings.carrier` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtrasCarrier {
    /// A monthly subscription of their own, beside a Plus or Pro plan.
    Extras,
    /// A metered line on the coach's plan subscription.
    Seat,
}

impl ExtrasCarrier {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Extras => "extras",
            Self::Seat => "seat",
        }
    }

    /// The carrier a stored value names.
    ///
    /// # Errors
    /// Returns an internal error for a value the table's CHECK does not
    /// allow.
    pub(crate) fn parse(stored: &str) -> AppResult<Self> {
        match stored {
            "extras" => Ok(Self::Extras),
            "seat" => Ok(Self::Seat),
            other => Err(AppError::internal(format!(
                "unknown extra replies carrier '{other}'"
            ))),
        }
    }
}

/// One payer's row of `reply_overage_settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasSettings {
    /// The payer.
    pub user_id: Uuid,
    /// A Plus or Pro payer's opt-in. A coach seat never reads or writes it.
    pub enabled: bool,
    /// The most extra replies one billing period may hold. Required while
    /// the carrier is [`ExtrasCarrier::Extras`]; optional on a seat.
    pub monthly_cap_units: Option<i64>,
    /// Where they stand.
    pub state: ExtrasState,
    /// What they are billed on; `None` once the row is off.
    pub carrier: Option<ExtrasCarrier>,
    /// The billing provider's slug.
    pub provider: Option<String>,
    /// The payer's customer at the provider.
    pub provider_customer_id: Option<String>,
    /// The extras subscription, or the seat's plan subscription.
    pub provider_subscription_id: Option<String>,
    /// The extras subscription's own status; `None` on a seat.
    pub subscription_status: Option<String>,
    /// The catalogue lookup key they were opened at.
    pub price_key: Option<String>,
    /// Start of the extras subscription's current period; `None` on a seat.
    pub period_start: Option<Timestamp>,
    /// End of the extras subscription's current period; `None` on a seat.
    pub period_end: Option<Timestamp>,
    /// The idempotency key of the open, stored before the provider is asked.
    pub decision_id: Option<String>,
    /// The last extras subscription ended here, whose deletion event is
    /// expected and changes nothing.
    pub closed_subscription_id: Option<String>,
    /// When sales stopped, while the row is closing.
    pub closing_since: Option<Timestamp>,
    /// When the provider was asked to end the subscription the row names.
    ///
    /// Only an end the provider dates at or after it is our own close.
    pub close_requested_at: Option<Timestamp>,
    /// When the last change applied to the row happened: the provider's time
    /// for a webhook event, our clock for a reconcile.
    pub last_event_at: Option<Timestamp>,
    /// Why the last change failed.
    pub last_error: Option<String>,
    /// Why the provider last refused to open them, while that refusal
    /// stands; `None` once anything else was asked or answered.
    pub refused_for: Option<ExtrasRefusal>,
    /// When the row was last written.
    pub updated_at: Timestamp,
}

impl ExtrasSettings {
    /// The row of a payer whose extra replies were never opened: nothing
    /// sells, nothing is billed.
    #[must_use]
    pub const fn off(user_id: Uuid, now: Timestamp) -> Self {
        Self {
            user_id,
            enabled: false,
            monthly_cap_units: None,
            state: ExtrasState::Off,
            carrier: None,
            provider: None,
            provider_customer_id: None,
            provider_subscription_id: None,
            subscription_status: None,
            price_key: None,
            period_start: None,
            period_end: None,
            decision_id: None,
            closed_subscription_id: None,
            closing_since: None,
            close_requested_at: None,
            last_event_at: None,
            last_error: None,
            refused_for: None,
            updated_at: now,
        }
    }
}

/// A payer's extra replies: their settings row and the sweeps over it.
#[async_trait]
pub trait ReplyOverageSettingsRepository: Send + Sync {
    /// The payer's row; `None` when their extra replies were never touched.
    async fn get(&self, user_id: Uuid) -> AppResult<Option<ExtrasSettings>>;

    /// The row naming the provider subscription `id`.
    async fn find_by_subscription(
        &self,
        provider: &str,
        id: &str,
    ) -> AppResult<Option<ExtrasSettings>>;

    /// Write the row whole, under the payer's lock. The caller holds the
    /// payer's billing lock.
    async fn save(&self, row: &ExtrasSettings) -> AppResult<()>;

    /// Stop selling, in one transaction under the payer's lock.
    ///
    /// A live row turns `closing` from `now`, and every extra reply of the
    /// payer still waiting is due at `now`, so it is reported before the
    /// subscription ends; one a sender holds under a lease ending by
    /// `lease_end` is left to it. A row in any other state is left as it is.
    /// The caller holds the payer's billing lock.
    async fn begin_closing(
        &self,
        user_id: Uuid,
        now: Timestamp,
        lease_end: Timestamp,
    ) -> AppResult<()>;

    /// Make every extra reply of the payer still waiting due at `now`.
    ///
    /// Sales go on: what a coach seat whose payment failed has sold is
    /// reported before the provider may end it. One a sender holds under a
    /// lease ending by `lease_end` is left to it. Returns how many moved.
    async fn flush_extra_replies(
        &self,
        user_id: Uuid,
        now: Timestamp,
        lease_end: Timestamp,
    ) -> AppResult<u64>;

    /// The payers the sweep moves on, those still moving first.
    ///
    /// A row opening or closing, and a live row that no longer sells as its
    /// account calls for: the account's tier does not sell what it sells
    /// (`sold`, from the price catalogue), as after an admin pinned the
    /// tier, or a grant barring extra replies is in force at `now`. No
    /// webhook announces either. A live row converge leaves as it is, its
    /// plan past due, is not listed.
    async fn list_unsettled(
        &self,
        limit: i64,
        sold: &[SoldAs],
        now: Timestamp,
    ) -> AppResult<Vec<Uuid>>;

    /// Every payer the reconcile looks at for `provider`: each row of that
    /// provider or of none yet, in any state, and every coach on an active
    /// seat of that provider with no live row.
    ///
    /// `off` rows are included, as an open whose answer was lost can leave a
    /// subscription behind it. A seat with no row yet, as every seat has
    /// when extra replies ship, is listed so the reconcile opens it.
    async fn list_to_reconcile(&self, provider: &str) -> AppResult<Vec<Uuid>>;
}

/// The column list every read projects, in the order
/// [`extras_settings_from_row`] names them.
macro_rules! extras_settings_columns {
    () => {
        "user_id, enabled, monthly_cap_units, state, carrier, provider, provider_customer_id, \
         provider_subscription_id, subscription_status, price_key, period_start, period_end, \
         decision_id, closed_subscription_id, closing_since, close_requested_at, last_event_at, \
         last_error, refused_for, updated_at"
    };
}

/// Payer `$1`'s row.
pub(crate) const GET_EXTRAS_SETTINGS_SQL: &str = concat!(
    "SELECT ",
    extras_settings_columns!(),
    " FROM reply_overage_settings WHERE user_id = $1"
);

/// The row naming provider `$1`'s subscription `$2`.
pub(crate) const FIND_EXTRAS_BY_SUBSCRIPTION_SQL: &str = concat!(
    "SELECT ",
    extras_settings_columns!(),
    " FROM reply_overage_settings WHERE provider = $1 AND provider_subscription_id = $2"
);

/// Write a whole row, inserting it or replacing the payer's.
pub(crate) const SAVE_EXTRAS_SETTINGS_SQL: &str = concat!(
    "INSERT INTO reply_overage_settings (",
    extras_settings_columns!(),
    ") VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19,
                $20)
            ON CONFLICT (user_id) DO UPDATE SET
                enabled = EXCLUDED.enabled,
                monthly_cap_units = EXCLUDED.monthly_cap_units,
                state = EXCLUDED.state,
                carrier = EXCLUDED.carrier,
                provider = EXCLUDED.provider,
                provider_customer_id = EXCLUDED.provider_customer_id,
                provider_subscription_id = EXCLUDED.provider_subscription_id,
                subscription_status = EXCLUDED.subscription_status,
                price_key = EXCLUDED.price_key,
                period_start = EXCLUDED.period_start,
                period_end = EXCLUDED.period_end,
                decision_id = EXCLUDED.decision_id,
                closed_subscription_id = EXCLUDED.closed_subscription_id,
                closing_since = EXCLUDED.closing_since,
                close_requested_at = EXCLUDED.close_requested_at,
                last_event_at = EXCLUDED.last_event_at,
                last_error = EXCLUDED.last_error,
                refused_for = EXCLUDED.refused_for,
                updated_at = EXCLUDED.updated_at
            "
);

/// Turn payer `$1`'s live row `closing` at `$2`.
pub(crate) const BEGIN_CLOSING_SQL: &str = r"
            UPDATE reply_overage_settings
            SET state = 'closing', closing_since = $2, updated_at = $2
            WHERE user_id = $1 AND state = 'live'
            ";

/// Make every extra reply of payer `$1` still waiting due at `$2`; one due
/// earlier keeps its time, and one a sender claimed (`attempts > 0`) whose
/// lease ends by `$3` is left to that sender.
pub(crate) const FLUSH_EXTRA_REPLIES_SQL: &str = r"
            UPDATE reply_ledger
            SET due_at = $2
            WHERE payer_user_id = $1 AND kind = 'overage' AND due_at > $2
              AND NOT (attempts > 0 AND due_at <= $3)
            ";

/// The payers the sweep moves on, at most `$1`, the rows still moving first,
/// then the oldest write. A sweep: it names payers by id only.
///
/// Listed: a row opening or closing, and a live row that no longer sells as
/// its account calls for. Its account's tier, carrier and price key are not
/// one of `$2` to `$6` (one bind per tier, spelled `tier:carrier:key`, empty
/// for a tier that sells none; see [`sold_slots`]), or the account holds a
/// grant of a cohort in `$7` to `$9` (one bind per cohort, empty for one that
/// bars nothing) still in force at `$10`.
///
/// A live row converge leaves as it is is not listed, or it would be read
/// on every sweep: its latest plan is past due (`$11`), at the account's
/// tier, a tier that sells (one of `$13` to `$17`, see [`selling_tier_slots`]),
/// and a seat (`$12`) or opted in with a cap. A grant still lists it.
///
/// `users` is read by its key, the row's `user_id`: it is the payer's own
/// account row, which no tenant scopes. The plan is the row
/// `get_subscription_by_user` reads (the latest of the user's, by user id,
/// a tie on `updated_at` broken by the greater `id` as that read orders),
/// the one converge decides from; a tenant filter could pick another.
pub(crate) const LIST_UNSETTLED_EXTRAS_SQL: &str = r"
            SELECT r.user_id AS user_id
            FROM reply_overage_settings r
            WHERE r.state IN ('opening', 'closing')
               OR (r.state = 'live' AND (
                   (NOT EXISTS (
                        SELECT 1 FROM users u
                        WHERE u.id = r.user_id
                          AND (u.tier || ':' || r.carrier || ':' || r.price_key)
                              IN ($2, $3, $4, $5, $6))
                    AND NOT EXISTS (
                        SELECT 1 FROM users u
                        JOIN subscriptions s ON s.user_id = u.id
                        WHERE u.id = r.user_id
                          AND s.status = $11
                          AND s.plan_tier = u.tier
                          AND u.tier IN ($13, $14, $15, $16, $17)
                          AND (s.plan_tier = $12
                               OR (r.enabled AND r.monthly_cap_units IS NOT NULL))
                          AND NOT EXISTS (
                              SELECT 1 FROM subscriptions newer
                              WHERE newer.user_id = s.user_id
                                AND (newer.updated_at > s.updated_at
                                     OR (newer.updated_at = s.updated_at
                                         AND newer.id > s.id)))))
                   OR EXISTS (
                       SELECT 1 FROM user_cohorts c
                       WHERE c.user_id = r.user_id
                         AND c.cohort IN ($7, $8, $9)
                         AND (c.until_at IS NULL OR c.until_at > $10))))
            ORDER BY CASE WHEN r.state = 'live' THEN 1 ELSE 0 END, r.updated_at
            LIMIT $1
            ";

/// The binds of [`LIST_UNSETTLED_EXTRAS_SQL`] naming what each tier sells.
pub(crate) const SOLD_SLOTS: usize = UserTier::ALL.len();

/// The binds of [`LIST_UNSETTLED_EXTRAS_SQL`] naming the cohorts that bar
/// extra replies.
pub(crate) const BARRING_SLOTS: usize = UserCohort::ALL.len();

/// The tier of a coach seat, whose extra replies need no opt-in.
pub(crate) const SEAT_TIER: &str = UserTier::Professional.as_str();

/// A plan paid for.
pub(crate) const ACTIVE_STATUS: &str = SubscriptionStatus::Active.as_str();

/// A plan past due, which converge leaves a live row as it is for.
pub(crate) const PAST_DUE_STATUS: &str = SubscriptionStatus::PastDue.as_str();

/// Every payer the reconcile looks at for provider `$1`. A sweep: it names
/// payers by id only.
///
/// Each row of that provider or of none yet, in any state, and every coach
/// on an active seat (`$2` the seat's tier, `$3` the active status) of that
/// provider with no live row, so a seat that existed before extra replies
/// did is opened without waiting for a reply.
///
/// `subscriptions` carries `tenant_id`: a seat is read in the tenant its
/// plan bills, joined to the coach's own membership of that tenant.
pub(crate) const LIST_EXTRAS_TO_RECONCILE_SQL: &str = r"
            SELECT r.user_id AS user_id
            FROM reply_overage_settings r
            WHERE r.provider IS NULL OR r.provider = $1
            UNION
            SELECT s.user_id AS user_id
            FROM subscriptions s
            JOIN tenant_users tu ON tu.tenant_id = s.tenant_id AND tu.user_id = s.user_id
            WHERE s.provider = $1 AND s.plan_tier = $2 AND s.status = $3
              AND NOT EXISTS (
                  SELECT 1 FROM reply_overage_settings live
                  WHERE live.user_id = s.user_id AND live.state = 'live')
            ";

/// What a live row of an account on `tier` sells as, from the price
/// catalogue: the tiers left out sell none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoldAs {
    /// The account's tier.
    pub tier: UserTier,
    /// What bills its extra replies.
    pub carrier: ExtrasCarrier,
    /// The catalogue lookup key they sell at.
    pub price_key: String,
}

/// One bind per tier of [`UserTier::ALL`]: what a live row of that tier
/// sells as, spelled as [`LIST_UNSETTLED_EXTRAS_SQL`] joins it, or empty for a
/// tier that sells none (never equal to a joined value, which holds `:`).
pub(crate) fn sold_slots(sold: &[SoldAs]) -> [String; SOLD_SLOTS] {
    UserTier::ALL.map(|tier| {
        sold.iter()
            .find(|entry| entry.tier == tier)
            .map_or_else(String::new, |entry| {
                format!(
                    "{}:{}:{}",
                    tier.as_str(),
                    entry.carrier.as_str(),
                    entry.price_key
                )
            })
    })
}

/// One bind per tier of [`UserTier::ALL`]: its stored value when it sells
/// extra replies (`sold` names it), else empty, which no tier equals.
pub(crate) fn selling_tier_slots(sold: &[SoldAs]) -> [&'static str; SOLD_SLOTS] {
    UserTier::ALL.map(|tier| {
        if sold.iter().any(|entry| entry.tier == tier) {
            tier.as_str()
        } else {
            ""
        }
    })
}

/// One bind per cohort of [`UserCohort::ALL`]: its stored value when a grant
/// of it bars extra replies, else empty.
pub(crate) fn barring_slots() -> [&'static str; BARRING_SLOTS] {
    UserCohort::ALL.map(|cohort| {
        if cohort.bars_extras() {
            cohort.stored()
        } else {
            ""
        }
    })
}

/// The most rows one sweep of [`LIST_UNSETTLED_EXTRAS_SQL`] reads.
pub(crate) const MAX_UNSETTLED_BATCH: i64 = 500;

/// The error for a read or write of this table that failed.
pub(crate) fn settings_error(action: &str, e: impl fmt::Display) -> AppError {
    AppError::database(format!(
        "Failed to {action} the extra replies settings: {e}"
    ))
}

/// Rebuild an [`ExtrasSettings`] from one row of [`extras_settings_columns`].
///
/// # Errors
/// Returns a database error when a column cannot be decoded, and an internal
/// error for a state, carrier or refusal the application does not know.
pub(crate) fn extras_settings_from_row<R>(row: &R) -> AppResult<ExtrasSettings>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    bool: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    i64: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Timestamp: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    UserId: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let decode = |e: sqlx::Error| settings_error("decode a row of", e);
    let state: String = row.try_get("state").map_err(decode)?;
    let carrier: Option<String> = row.try_get("carrier").map_err(decode)?;
    let refused_for: Option<String> = row.try_get("refused_for").map_err(decode)?;
    Ok(ExtrasSettings {
        user_id: user_id_from_row(row)?,
        enabled: row.try_get("enabled").map_err(decode)?,
        monthly_cap_units: row.try_get("monthly_cap_units").map_err(decode)?,
        state: ExtrasState::parse(&state)?,
        carrier: carrier.as_deref().map(ExtrasCarrier::parse).transpose()?,
        provider: row.try_get("provider").map_err(decode)?,
        provider_customer_id: row.try_get("provider_customer_id").map_err(decode)?,
        provider_subscription_id: row.try_get("provider_subscription_id").map_err(decode)?,
        subscription_status: row.try_get("subscription_status").map_err(decode)?,
        price_key: row.try_get("price_key").map_err(decode)?,
        period_start: row.try_get("period_start").map_err(decode)?,
        period_end: row.try_get("period_end").map_err(decode)?,
        decision_id: row.try_get("decision_id").map_err(decode)?,
        closed_subscription_id: row.try_get("closed_subscription_id").map_err(decode)?,
        closing_since: row.try_get("closing_since").map_err(decode)?,
        close_requested_at: row.try_get("close_requested_at").map_err(decode)?,
        last_event_at: row.try_get("last_event_at").map_err(decode)?,
        last_error: row.try_get("last_error").map_err(decode)?,
        refused_for: refused_for
            .as_deref()
            .map(ExtrasRefusal::parse)
            .transpose()?,
        updated_at: row.try_get("updated_at").map_err(decode)?,
    })
}

/// The payer a row names, in its `user_id` column.
///
/// # Errors
/// Returns a database error when the column cannot be decoded.
pub(crate) fn user_id_from_row<R>(row: &R) -> AppResult<Uuid>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    UserId: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    row.try_get::<UserId, _>("user_id")
        .map(|id| id.as_uuid())
        .map_err(|e| settings_error("decode a payer of", e))
}

/// Emit the whole [`ReplyOverageSettingsRepository`] implementation for one
/// backend type.
///
/// `$begin` opens a write transaction (`SQLite`: `BEGIN IMMEDIATE`, which
/// already holds the only write lock). `payer_lock` names the statement
/// taking the payer's lock for the rest of the transaction, on the key the
/// reply ledger's count takes; `SQLite` passes none.
macro_rules! impl_reply_overage_settings_repository {
    ($ty:ty, $begin:literal $(, payer_lock = $payer_lock:literal)?) => {
        #[async_trait::async_trait]
        impl ReplyOverageSettingsRepository for $ty {
            async fn get(&self, user_id: Uuid) -> AppResult<Option<ExtrasSettings>> {
                let row = sqlx::query(GET_EXTRAS_SETTINGS_SQL)
                    .bind(UserId::from_uuid(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| settings_error("read", e))?;
                row.as_ref().map(extras_settings_from_row).transpose()
            }

            async fn find_by_subscription(
                &self,
                provider: &str,
                id: &str,
            ) -> AppResult<Option<ExtrasSettings>> {
                let row = sqlx::query(FIND_EXTRAS_BY_SUBSCRIPTION_SQL)
                    .bind(provider)
                    .bind(id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| settings_error("find a subscription in", e))?;
                row.as_ref().map(extras_settings_from_row).transpose()
            }

            async fn save(&self, row: &ExtrasSettings) -> AppResult<()> {
                let mut tx = self
                    .pool()
                    .begin_with($begin)
                    .await
                    .map_err(|e| settings_error("open a write of", e))?;
                $(
                    sqlx::query($payer_lock)
                        .bind(payer_lock_key(row.user_id))
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| settings_error("lock the payer of", e))?;
                )?
                sqlx::query(SAVE_EXTRAS_SETTINGS_SQL)
                    .bind(UserId::from_uuid(row.user_id))
                    .bind(row.enabled)
                    .bind(row.monthly_cap_units)
                    .bind(row.state.as_str())
                    .bind(row.carrier.map(ExtrasCarrier::as_str))
                    .bind(row.provider.as_deref())
                    .bind(row.provider_customer_id.as_deref())
                    .bind(row.provider_subscription_id.as_deref())
                    .bind(row.subscription_status.as_deref())
                    .bind(row.price_key.as_deref())
                    .bind(row.period_start)
                    .bind(row.period_end)
                    .bind(row.decision_id.as_deref())
                    .bind(row.closed_subscription_id.as_deref())
                    .bind(row.closing_since)
                    .bind(row.close_requested_at)
                    .bind(row.last_event_at)
                    .bind(row.last_error.as_deref())
                    .bind(row.refused_for.map(ExtrasRefusal::as_str))
                    .bind(row.updated_at)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| settings_error("write", e))?;
                tx.commit()
                    .await
                    .map_err(|e| settings_error("commit a write of", e))
            }

            async fn begin_closing(
                &self,
                user_id: Uuid,
                now: Timestamp,
                lease_end: Timestamp,
            ) -> AppResult<()> {
                let mut tx = self
                    .pool()
                    .begin_with($begin)
                    .await
                    .map_err(|e| settings_error("open a write of", e))?;
                $(
                    sqlx::query($payer_lock)
                        .bind(payer_lock_key(user_id))
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| settings_error("lock the payer of", e))?;
                )?
                let closed = sqlx::query(BEGIN_CLOSING_SQL)
                    .bind(UserId::from_uuid(user_id))
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| settings_error("close", e))?;
                if closed.rows_affected() > 0 {
                    sqlx::query(FLUSH_EXTRA_REPLIES_SQL)
                        .bind(UserId::from_uuid(user_id))
                        .bind(now)
                        .bind(lease_end)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| settings_error("flush the extra replies of", e))?;
                }
                tx.commit()
                    .await
                    .map_err(|e| settings_error("commit the close of", e))
            }

            async fn flush_extra_replies(
                &self,
                user_id: Uuid,
                now: Timestamp,
                lease_end: Timestamp,
            ) -> AppResult<u64> {
                sqlx::query(FLUSH_EXTRA_REPLIES_SQL)
                    .bind(UserId::from_uuid(user_id))
                    .bind(now)
                    .bind(lease_end)
                    .execute(self.pool())
                    .await
                    .map(|done| done.rows_affected())
                    .map_err(|e| settings_error("flush the extra replies of", e))
            }

            async fn list_unsettled(
                &self,
                limit: i64,
                sold: &[SoldAs],
                now: Timestamp,
            ) -> AppResult<Vec<Uuid>> {
                let mut query = sqlx::query(LIST_UNSETTLED_EXTRAS_SQL)
                    .bind(limit.clamp(1, MAX_UNSETTLED_BATCH));
                for slot in sold_slots(sold) {
                    query = query.bind(slot);
                }
                for cohort in barring_slots() {
                    query = query.bind(cohort);
                }
                query = query.bind(now).bind(PAST_DUE_STATUS).bind(SEAT_TIER);
                for tier in selling_tier_slots(sold) {
                    query = query.bind(tier);
                }
                let rows = query
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| settings_error("list the unsettled rows of", e))?;
                rows.iter().map(user_id_from_row).collect()
            }

            async fn list_to_reconcile(&self, provider: &str) -> AppResult<Vec<Uuid>> {
                let rows = sqlx::query(LIST_EXTRAS_TO_RECONCILE_SQL)
                    .bind(provider)
                    .bind(SEAT_TIER)
                    .bind(ACTIVE_STATUS)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| settings_error("list the payers to reconcile in", e))?;
                rows.iter().map(user_id_from_row).collect()
            }
        }
    };
}
pub(crate) use impl_reply_overage_settings_repository;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unsettled_sweep_has_one_bind_per_tier_and_cohort() {
        let last = 1 + SOLD_SLOTS + BARRING_SLOTS + 1 + 2 + SOLD_SLOTS;
        assert!(
            LIST_UNSETTLED_EXTRAS_SQL.contains(&format!("${last}")),
            "bug: the sweep's statement binds fewer slots than tiers and cohorts"
        );
        assert!(
            !LIST_UNSETTLED_EXTRAS_SQL.contains(&format!("${}", last + 1)),
            "bug: the sweep's statement binds more slots than tiers and cohorts"
        );
    }

    #[test]
    fn a_tier_that_sells_none_binds_a_slot_no_row_matches() {
        let slots = sold_slots(&[SoldAs {
            tier: UserTier::AthletePlus,
            carrier: ExtrasCarrier::Extras,
            price_key: "reply_overage_plus".to_owned(),
        }]);
        let tiers_and_slots = UserTier::ALL.iter().zip(&slots);
        for (tier, slot) in tiers_and_slots {
            if *tier == UserTier::AthletePlus {
                assert_eq!(
                    slot.as_str(),
                    format!("{}:extras:reply_overage_plus", tier.as_str()),
                    "bug: a Plus row selling as it should is swept"
                );
            } else {
                assert!(
                    slot.is_empty(),
                    "bug: {tier:?}, which sells none, matches a live row"
                );
            }
        }
        let barring = barring_slots();
        assert!(
            barring.contains(&"alpha") && barring.contains(&"staff"),
            "bug: an alpha or staff grant leaves extra replies selling"
        );
        assert!(
            !barring.contains(&"founding_coach"),
            "bug: a founding coach's grant stops their extra replies"
        );
    }
}
