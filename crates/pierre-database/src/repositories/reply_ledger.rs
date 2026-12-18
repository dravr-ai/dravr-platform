// ABOUTME: Repository trait, statements and shared body for the reply ledger: which stored replies drew on whose allowance (carnet#1062)
// ABOUTME: A counted reply is written with its ledger row in one transaction; the count decides its kind under the payer's lock
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `reply_ledger` records each reply an athlete asked for and Dravr stored,
//! and the account whose monthly allowance it drew on.
//!
//! The table carries no `tenant_id`: an allowance belongs to the payer,
//! whichever tenant the reply was asked in, so a count is scoped by
//! `payer_user_id` and a void by the turn's id.
//!
//! [`ReplyLedgerRepository::store_counted_reply`] is the only writer of a
//! row, and it writes the reply too: a reply stored without its row would be
//! given away, and a row without its reply would be charged for nothing. Every
//! other chat write goes through `ChatRepository` and is never counted.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{AddMessageParams, CarriedReads, MessageRecord, UserTier};
use uuid::Uuid;

use crate::repositories::reply_overage_settings::ExtrasCarrier;
use crate::repositories::resumable_turns::ReplyFence;

/// How a stored reply stands against its payer's allowance, as
/// `reply_ledger.kind` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    /// Drew on the allowance.
    Included,
    /// Not counted: nothing limits the payer's replies right now.
    Lifted,
    /// Stored although the allowance was already spent: another turn took the
    /// last reply between this one's check and its write, or extra replies
    /// were offered and could not be sold. Given away.
    OverLimit,
    /// Sold past the allowance as an extra reply, reported to the billing
    /// provider once it is due.
    Overage,
}

impl ReplyKind {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Included => "included",
            Self::Lifted => "lifted",
            Self::OverLimit => "over_limit",
            Self::Overage => "overage",
        }
    }
}

/// Why a counted reply never reached the person who asked, as
/// `reply_ledger.void_reason` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyVoid {
    /// The connected agent that asked was handed no reply, or cancelled its
    /// task.
    NotHandedOver,
    /// The chat platform took no message of the reply.
    DeadLettered,
}

impl ReplyVoid {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotHandedOver => "not_handed_over",
            Self::DeadLettered => "dead_lettered",
        }
    }
}

/// What a void did to a counted reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoidOutcome {
    /// The turn counted nothing, or was voided before.
    NotCounted,
    /// The reply stopped counting, and nothing of it reached the billing
    /// provider.
    GivenBack,
    /// An extra reply whose report was already attempted: the provider may
    /// bill it, so it needs a manual credit, and it keeps its place under the
    /// payer's cap.
    MayBeBilled,
}

/// What limits a payer's replies in a period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyMetering {
    /// Nothing does, and the reply is not counted.
    Lifted,
    /// The plan has no limit: the reply is counted against none.
    Unlimited,
    /// This many replies a period.
    UpTo(i64),
}

/// The extra replies a payer should be able to buy past the allowance, as
/// admission read them. The write decides whether they can: it holds the
/// payer's lock and reads the settings and the plan again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasOffer {
    /// The catalogue lookup key an extra reply of the payer's tier sells at.
    pub price_key: String,
    /// What the extra replies are billed on.
    pub carrier: ExtrasCarrier,
    /// The latest a sold reply may be reported: shortly before a plan set to
    /// end at its period's end does.
    pub send_by: Option<Timestamp>,
}

/// Whose allowance a reply draws on: what its ledger row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyCount {
    /// The turn the reply answers; one row per turn, however often it runs.
    pub turn_id: Uuid,
    /// Who asked.
    pub asker: Uuid,
    /// Whose allowance it draws on.
    pub payer: Uuid,
    /// The payer's tier when the turn was admitted.
    pub tier: UserTier,
    /// The start of the payer's period the turn was admitted in.
    pub period_start: Timestamp,
    /// What limits the payer's replies in that period.
    pub metering: ReplyMetering,
    /// The extra replies the payer may buy once the allowance is spent;
    /// `None` when none are sold to them.
    pub extras: Option<ExtrasOffer>,
}

/// How a reply was counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountedReply {
    /// How it stands against the allowance.
    pub kind: ReplyKind,
    /// The payer's counted replies this period, this one among them; `None`
    /// when no limit was read.
    pub used: Option<i64>,
    /// When a sold extra reply is due to be reported; `None` for any other
    /// kind.
    pub due_at: Option<Timestamp>,
}

/// A reply as its write left it.
#[derive(Debug, Clone)]
pub struct StoredReply {
    /// The stored row.
    pub message: MessageRecord,
    /// How it was counted; `None` for a write that counts nothing, and for a
    /// turn an earlier run of which was already counted.
    pub counted: Option<CountedReply>,
}

/// An extra reply one sender holds until its lease ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedExtra {
    /// The turn the reply answered: the meter event's identifier.
    pub turn_id: Uuid,
    /// Who pays for it.
    pub payer: Uuid,
    /// This attempt's number; the settles are fenced on it.
    pub attempts: i32,
    /// The first attempt's time, from which the provider's duplicate window
    /// runs.
    pub first_attempt_at: Timestamp,
    /// When the reply was delivered: the meter event's timestamp.
    pub delivered_at: Timestamp,
}

/// How a failed report was settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedOutcome {
    /// It is tried again at this time.
    Retry(Timestamp),
    /// The next try would fall past the duplicate window, so it is not sent
    /// again.
    GivenUp,
    /// Another sender owns the row now, or it was sent, voided, given up or
    /// dropped meanwhile.
    NotOwner,
}

/// A payer's extra replies not reported yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingExtras {
    /// Extra replies waiting or retrying.
    pub unsent: i64,
    /// When the newest one reported was sent, by our clock.
    pub newest_sent_at: Option<Timestamp>,
}

/// Counted replies: their write, their count and their void.
#[async_trait]
pub trait ReplyLedgerRepository: Send + Sync {
    /// Store the reply and its ledger row in one transaction, behind `fence`
    /// when the turn is recorded, as
    /// [`ChatRepository::add_fenced_message_about`] stores one. `None`,
    /// writing nothing, when the run no longer holds the turn.
    ///
    /// A turn counts once: a reply an earlier run stored is returned as it
    /// stands. Past a limit the row says `over_limit`, or `overage` when an
    /// extra reply could be sold, decided under the payer's lock, so two
    /// turns racing for the last reply give one away and never count past
    /// the allowance or the cap.
    ///
    /// [`ChatRepository::add_fenced_message_about`]: super::chat::ChatRepository::add_fenced_message_about
    async fn store_counted_reply(
        &self,
        params: &AddMessageParams<'_>,
        carried: &CarriedReads,
        fence: Option<&ReplyFence<'_>>,
        count: &ReplyCount,
    ) -> AppResult<Option<StoredReply>>;

    /// The replies counted against `payer`'s allowance in the period starting
    /// at `period_start`.
    async fn counted_replies(&self, payer: Uuid, period_start: Timestamp) -> AppResult<i64>;

    /// Whether `turn_id` is on the ledger: an earlier run of it stored a
    /// reply, so running it again takes nothing more from its payer.
    async fn turn_is_counted(&self, turn_id: Uuid) -> AppResult<bool>;

    /// Stop counting the reply of `turn_id`, which never reached who asked.
    /// An extra reply not reported yet is never reported.
    async fn void_reply(
        &self,
        turn_id: Uuid,
        reason: ReplyVoid,
        now: Timestamp,
    ) -> AppResult<VoidOutcome>;

    /// [`Self::void_reply`] as [`ReplyVoid::DeadLettered`], only when every
    /// message `turn_id` sent on a chat platform is dead-lettered: one that
    /// landed, or may still land, keeps the reply counted.
    async fn void_dead_lettered_reply(
        &self,
        turn_id: Uuid,
        now: Timestamp,
    ) -> AppResult<VoidOutcome>;

    /// The extra replies of `payer` delivered in `[from, to)` that count
    /// under a cap: every one not voided, and every one voided after its
    /// report was attempted, which may sit on the invoice until credited.
    async fn overage_replies(&self, payer: Uuid, from: Timestamp, to: Timestamp) -> AppResult<i64>;

    /// Take the extra reply of `turn_id` to report it, when it is due at
    /// `now`: one attempt more, held until `lease_until`. `None` when it is
    /// not due, is held by another sender, was sent or voided, or was first
    /// attempted at or before `first_attempt_after`, past which the
    /// provider's duplicate window may have closed.
    async fn claim_extra_reply(
        &self,
        turn_id: Uuid,
        now: Timestamp,
        lease_until: Timestamp,
        first_attempt_after: Timestamp,
    ) -> AppResult<Option<ClaimedExtra>>;

    /// When turn `turn_id`'s extra reply is next due to be reported, while
    /// it still waits: a time past now is a lease another sender holds, or a
    /// retry already scheduled. `None` once it was sent, voided, given up or
    /// dropped, or for a turn that sold none.
    async fn extra_reply_due_at(&self, turn_id: Uuid) -> AppResult<Option<Timestamp>>;

    /// Record that attempt `attempts` was sent at `at`, by our clock.
    /// `false` when another sender owns the row now. A row voided after its
    /// claim still records it, so the cap and the reconcile see it.
    async fn extra_reply_sent(
        &self,
        turn_id: Uuid,
        attempts: i32,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Record that attempt `attempts` failed with `error`: tried again at
    /// `retry_at`, or given up when that falls at or past `give_up_at`, the
    /// end of the duplicate window.
    async fn extra_reply_failed(
        &self,
        turn_id: Uuid,
        attempts: i32,
        error: &str,
        retry_at: Timestamp,
        give_up_at: Timestamp,
    ) -> AppResult<FailedOutcome>;

    /// Give up every extra reply still waiting whose first attempt was at or
    /// before `first_attempt_before`: it can no longer be reported without
    /// risking a second charge. Returns their turns.
    async fn give_up_extra_replies(&self, first_attempt_before: Timestamp) -> AppResult<Vec<Uuid>>;

    /// Stop reporting every extra reply of `payer` still waiting, for
    /// `why`: what would bill them is gone. Returns their turns.
    async fn drop_unbillable(&self, payer: Uuid, why: &str) -> AppResult<Vec<Uuid>>;

    /// The extra replies due by `due_by`, the earliest first, at most
    /// `limit`.
    async fn due_extra_replies(&self, due_by: Timestamp, limit: i64) -> AppResult<Vec<Uuid>>;

    /// What `payer` has not reported yet.
    async fn pending_extras(&self, payer: Uuid) -> AppResult<PendingExtras>;

    /// Per payer, the extra replies delivered in `[from, to)` that the
    /// provider received: what its meter should have counted over that range.
    async fn extras_sent_between(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<Vec<(Uuid, i64)>>;
}

/// Count a stored reply: `$1` turn, `$2` message, `$3` asker, `$4` payer, `$5`
/// period start, `$6` tier, `$7` now, `$8` kind, `$9` when an extra reply is
/// due to be reported. A turn already counted keeps its row.
pub(crate) const COUNT_REPLY_SQL: &str = r"
            INSERT INTO reply_ledger
                (turn_id, message_id, asker_user_id, payer_user_id, period_start, tier,
                 delivered_at, kind, due_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
            ON CONFLICT (turn_id) DO NOTHING
            ";

/// The replies counted against payer `$1` in the period starting at `$2`.
pub(crate) const COUNTED_REPLIES_SQL: &str = r"
            SELECT COUNT(*)
            FROM reply_ledger
            WHERE payer_user_id = $1 AND period_start = $2
              AND kind = 'included' AND voided_at IS NULL
            ";

/// Turn `$1`'s row, whatever it counts.
pub(crate) const TURN_IS_COUNTED_SQL: &str =
    "SELECT EXISTS (SELECT 1 FROM reply_ledger WHERE turn_id = $1)";

/// Void turn `$3`'s row at `$1`, for reason `$2`. An extra reply not
/// reported yet is due no more; what it was and whether a report was
/// attempted come back.
pub(crate) const VOID_REPLY_SQL: &str = r"
            UPDATE reply_ledger
            SET voided_at = $1, void_reason = $2, due_at = NULL
            WHERE turn_id = $3 AND voided_at IS NULL
            RETURNING kind, attempts
            ";

/// [`VOID_REPLY_SQL`] while a message of the turn is dead-lettered and none
/// landed or may still land.
///
/// The messages are found by the turn's id, which the platform mints, and not
/// by tenant: a room's reply is stored under the athlete's tenant and queued
/// under the bot's, and the retry worker that asks knows only the second. A
/// `failed-`/`retry-` channel id is the one a send that never landed is stored
/// under (`messaging_ingress::outbound_persist`); a retried one that did land
/// keeps it, and its queue row says `sent`.
pub(crate) const VOID_DEAD_LETTERED_REPLY_SQL: &str = r"
            UPDATE reply_ledger
            SET voided_at = $1, void_reason = $2, due_at = NULL
            WHERE turn_id = $3 AND voided_at IS NULL
              AND EXISTS (
                  SELECT 1 FROM messaging_messages m
                  JOIN messaging_outbound_queue q ON q.message_id = m.id
                  WHERE m.correlation_id = $3 AND m.direction = 'outbound'
                    AND q.status = 'dlq')
              AND NOT EXISTS (
                  SELECT 1 FROM messaging_messages m
                  LEFT JOIN messaging_outbound_queue q ON q.message_id = m.id
                  WHERE m.correlation_id = $3 AND m.direction = 'outbound'
                    AND (q.status <> 'dlq'
                         OR (q.id IS NULL
                             AND m.channel_message_id NOT LIKE 'failed-%'
                             AND m.channel_message_id NOT LIKE 'retry-%')))
            RETURNING kind, attempts
            ";

/// The extra replies of payer `$1` delivered in `[$2, $3)` that count under
/// a cap: not voided, or voided after a report was attempted.
pub(crate) const OVERAGE_REPLIES_SQL: &str = r"
            SELECT COUNT(*)
            FROM reply_ledger
            WHERE payer_user_id = $1 AND kind = 'overage'
              AND delivered_at >= $2 AND delivered_at < $3
              AND (voided_at IS NULL OR attempts > 0)
            ";

/// Claim turn `$1`'s extra reply at `$2`, held until `$3`, unless its first
/// attempt was at or before `$4`.
pub(crate) const CLAIM_EXTRA_REPLY_SQL: &str = r"
            UPDATE reply_ledger
            SET attempts = attempts + 1,
                first_attempt_at = COALESCE(first_attempt_at, $2),
                due_at = $3
            WHERE turn_id = $1 AND kind = 'overage' AND voided_at IS NULL AND sent_at IS NULL
              AND due_at <= $2
              AND (first_attempt_at IS NULL OR first_attempt_at > $4)
            RETURNING payer_user_id, attempts, first_attempt_at, delivered_at
            ";

/// When turn `$1`'s extra reply waiting to be reported is next due.
pub(crate) const EXTRA_REPLY_DUE_AT_SQL: &str = r"
            SELECT due_at
            FROM reply_ledger
            WHERE turn_id = $1 AND kind = 'overage' AND sent_at IS NULL
              AND voided_at IS NULL AND due_at IS NOT NULL
            ";

/// Record turn `$1`'s attempt `$2` as sent at `$3`, by our clock. No void
/// condition: a report the provider accepted is recorded whatever happened
/// since.
pub(crate) const EXTRA_REPLY_SENT_SQL: &str = r"
            UPDATE reply_ledger
            SET sent_at = $3, due_at = NULL
            WHERE turn_id = $1 AND kind = 'overage' AND attempts = $2 AND sent_at IS NULL
            ";

/// Record turn `$1`'s attempt `$2` as failed with `$3`, due again at `$4`
/// (NULL: given up). A row given up or dropped while the attempt ran holds
/// no due time, and stays that way: no failure makes it due again.
pub(crate) const EXTRA_REPLY_FAILED_SQL: &str = r"
            UPDATE reply_ledger
            SET last_error = $3, due_at = $4
            WHERE turn_id = $1 AND kind = 'overage' AND attempts = $2
              AND sent_at IS NULL AND voided_at IS NULL AND due_at IS NOT NULL
            ";

/// Give up every waiting extra reply first attempted at or before `$1`,
/// noting `$2` unless an error is already there. A sweep: it names turns by
/// id only.
pub(crate) const GIVE_UP_EXTRA_REPLIES_SQL: &str = r"
            UPDATE reply_ledger
            SET due_at = NULL, last_error = COALESCE(last_error, $2)
            WHERE kind = 'overage' AND sent_at IS NULL AND due_at IS NOT NULL
              AND first_attempt_at IS NOT NULL AND first_attempt_at <= $1
            RETURNING turn_id
            ";

/// Stop reporting every waiting extra reply of payer `$1`, for `$2`.
pub(crate) const DROP_UNBILLABLE_SQL: &str = r"
            UPDATE reply_ledger
            SET due_at = NULL, last_error = $2
            WHERE payer_user_id = $1 AND kind = 'overage' AND sent_at IS NULL
              AND due_at IS NOT NULL
            RETURNING turn_id
            ";

/// The extra replies due by `$1`, earliest first, at most `$2`. A sweep: it
/// names turns by id only, each read back by its own key.
pub(crate) const DUE_EXTRA_REPLIES_SQL: &str = r"
            SELECT turn_id
            FROM reply_ledger
            WHERE due_at IS NOT NULL AND due_at <= $1
              AND kind = 'overage' AND sent_at IS NULL AND voided_at IS NULL
            ORDER BY due_at
            LIMIT $2
            ";

/// Payer `$1`'s extra replies waiting, and when the newest one reported was
/// sent, by our clock.
pub(crate) const PENDING_EXTRAS_SQL: &str = r"
            SELECT
                (SELECT COUNT(*) FROM reply_ledger
                 WHERE payer_user_id = $1 AND kind = 'overage' AND due_at IS NOT NULL)
                    AS unsent,
                (SELECT MAX(sent_at) FROM reply_ledger
                 WHERE payer_user_id = $1 AND kind = 'overage')
                    AS newest_sent_at
            ";

/// Per payer, the extra replies delivered in `[$1, $2)` that were received.
/// A reconcile: it names payers by id only.
pub(crate) const EXTRAS_SENT_BETWEEN_SQL: &str = r"
            SELECT payer_user_id, COUNT(*) AS sent
            FROM reply_ledger
            WHERE kind = 'overage' AND sent_at IS NOT NULL
              AND delivered_at >= $1 AND delivered_at < $2
            GROUP BY payer_user_id
            ";

/// What [`GIVE_UP_EXTRA_REPLIES_SQL`] notes on a row that has no error yet.
pub(crate) const GIVEN_UP_ERROR: &str =
    "not reported within the duplicate window of its first attempt";

/// The most turns one sweep of [`DUE_EXTRA_REPLIES_SQL`] reads.
pub(crate) const MAX_DUE_BATCH: i64 = 500;

/// The turns a statement returned as their stored text.
///
/// # Errors
/// Returns a database error for a stored turn id that is not a uuid.
pub(crate) fn turns_of(turns: &[String]) -> AppResult<Vec<Uuid>> {
    turns
        .iter()
        .map(|turn| Uuid::parse_str(turn).map_err(|e| ledger_error("read a turn of", e)))
        .collect()
}

/// The text a payer's lock is taken on: every count against one payer's
/// allowance waits for the one before it to commit.
#[cfg(feature = "postgresql")]
pub(crate) fn payer_lock_key(payer: Uuid) -> String {
    format!("reply_ledger:{payer}")
}

/// The error for a read or write of this table that failed.
pub(crate) fn ledger_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} the reply ledger: {e}"))
}

/// Emit the whole [`ReplyLedgerRepository`] implementation for one backend
/// type, with the count step `impl_chat_message_write!` runs inside the
/// reply's transaction.
///
/// `$ids` is the codec in [`super::uuid_columns`] for how that backend's two
/// user columns bind. `payer_lock` names the statement taking the payer's
/// lock for the rest of the transaction; `SQLite` passes none, because the
/// message write begins `IMMEDIATE` and so already holds the only write lock.
macro_rules! impl_reply_ledger_repository {
    ($ty:ty, $db:ty, $ids:ident $(, payer_lock = $payer_lock:literal)?) => {
        impl $ty {
            /// Write `count`'s ledger row for the reply `message_id` inside
            /// `tx`, the reply's own transaction.
            ///
            /// Only a limited payer is locked and counted: a lifted or
            /// unlimited reply is a plain insert. Past the limit, a payer
            /// offered extra replies is sold one when the write can sell it
            /// (the rules are `reply_overage_sale`'s). `None` when an earlier
            /// run of the turn was counted: its row stands.
            pub(crate) async fn count_reply(
                tx: &mut sqlx::Transaction<'static, $db>,
                count: &ReplyCount,
                message_id: &str,
                now: Timestamp,
            ) -> AppResult<Option<CountedReply>> {
                let (kind, used, due_at) = match count.metering {
                    ReplyMetering::Lifted => (ReplyKind::Lifted, None, None),
                    ReplyMetering::Unlimited => (ReplyKind::Included, None, None),
                    ReplyMetering::UpTo(limit) => {
                        $(
                            sqlx::query($payer_lock)
                                .bind(payer_lock_key(count.payer))
                                .execute(&mut **tx)
                                .await
                                .map_err(|e| ledger_error("lock", e))?;
                        )?
                        let before: i64 = sqlx::query_scalar(COUNTED_REPLIES_SQL)
                            .bind($ids::bind(count.payer))
                            .bind(count.period_start)
                            .fetch_one(&mut **tx)
                            .await
                            .map_err(|e| ledger_error("count", e))?;
                        if before < limit {
                            (ReplyKind::Included, Some(before + 1), None)
                        } else {
                            let due_at = match &count.extras {
                                Some(offer) => Self::sell_extra(tx, count, offer, now).await?,
                                None => None,
                            };
                            let kind = if due_at.is_some() {
                                ReplyKind::Overage
                            } else {
                                ReplyKind::OverLimit
                            };
                            (kind, Some(before), due_at)
                        }
                    }
                };
                let written = sqlx::query(COUNT_REPLY_SQL)
                    .bind(count.turn_id.to_string())
                    .bind(message_id)
                    .bind($ids::bind(count.asker))
                    .bind($ids::bind(count.payer))
                    .bind(count.period_start)
                    .bind(count.tier.as_str())
                    .bind(now)
                    .bind(kind.as_str())
                    .bind(due_at)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| ledger_error("write", e))?;
                Ok((written.rows_affected() > 0).then_some(CountedReply { kind, used, due_at }))
            }

            /// When the extra reply `offer` names is due to be reported, read
            /// in `tx` under the payer's lock: the payer's settings, their
            /// plan and what their window already holds. `None` gives the
            /// reply away.
            async fn sell_extra(
                tx: &mut sqlx::Transaction<'static, $db>,
                count: &ReplyCount,
                offer: &ExtrasOffer,
                now: Timestamp,
            ) -> AppResult<Option<Timestamp>> {
                let settings = sqlx::query(GET_EXTRAS_SETTINGS_SQL)
                    .bind(UserId::from_uuid(count.payer))
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(|e| ledger_error("read the payer's extra replies beside", e))?;
                let settings = settings.as_ref().map(extras_settings_from_row).transpose()?;
                let plan = sqlx::query(GET_SUBSCRIPTION_BY_USER_SQL)
                    .bind(UserId::from_uuid(count.payer))
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(|e| ledger_error("read the payer's plan beside", e))?;
                let plan = plan.as_ref().map(subscription_from_row).transpose()?;
                let sale = extras_sale(
                    offer,
                    &count.tier,
                    settings.as_ref(),
                    plan.as_ref(),
                    now,
                );
                let Some(sale) = sale else {
                    return Ok(None);
                };
                let sold: i64 = sqlx::query_scalar(OVERAGE_REPLIES_SQL)
                    .bind($ids::bind(count.payer))
                    .bind(sale.window_start)
                    .bind(sale.window_end)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|e| ledger_error("count the extra replies in", e))?;
                Ok(extra_reply_due(&sale, sold, offer, now))
            }

            /// Run a void statement and say what it did.
            async fn void_with(
                &self,
                statement: &'static str,
                turn_id: Uuid,
                reason: ReplyVoid,
                now: Timestamp,
            ) -> AppResult<VoidOutcome> {
                let voided: Option<(String, i32)> = sqlx::query_as(statement)
                    .bind(now)
                    .bind(reason.as_str())
                    .bind(turn_id.to_string())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| ledger_error("void a row of", e))?;
                Ok(void_outcome(
                    voided
                        .as_ref()
                        .map(|(kind, attempts)| (kind.as_str(), *attempts)),
                ))
            }
        }

        #[async_trait::async_trait]
        impl ReplyLedgerRepository for $ty {
            async fn store_counted_reply(
                &self,
                params: &AddMessageParams<'_>,
                carried: &CarriedReads,
                fence: Option<&ReplyFence<'_>>,
                count: &ReplyCount,
            ) -> AppResult<Option<StoredReply>> {
                self.insert_chat_message(
                    fence.and_then(|fence| fence.reply_id),
                    params,
                    carried,
                    fence,
                    Some(count),
                )
                .await
            }

            async fn counted_replies(
                &self,
                payer: Uuid,
                period_start: Timestamp,
            ) -> AppResult<i64> {
                sqlx::query_scalar(COUNTED_REPLIES_SQL)
                    .bind($ids::bind(payer))
                    .bind(period_start)
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| ledger_error("count", e))
            }

            async fn turn_is_counted(&self, turn_id: Uuid) -> AppResult<bool> {
                sqlx::query_scalar(TURN_IS_COUNTED_SQL)
                    .bind(turn_id.to_string())
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| ledger_error("look a turn up in", e))
            }

            async fn void_reply(
                &self,
                turn_id: Uuid,
                reason: ReplyVoid,
                now: Timestamp,
            ) -> AppResult<VoidOutcome> {
                self.void_with(VOID_REPLY_SQL, turn_id, reason, now).await
            }

            async fn void_dead_lettered_reply(
                &self,
                turn_id: Uuid,
                now: Timestamp,
            ) -> AppResult<VoidOutcome> {
                self.void_with(VOID_DEAD_LETTERED_REPLY_SQL, turn_id, ReplyVoid::DeadLettered, now)
                    .await
            }

            async fn overage_replies(
                &self,
                payer: Uuid,
                from: Timestamp,
                to: Timestamp,
            ) -> AppResult<i64> {
                sqlx::query_scalar(OVERAGE_REPLIES_SQL)
                    .bind($ids::bind(payer))
                    .bind(from)
                    .bind(to)
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| ledger_error("count the extra replies in", e))
            }

            async fn claim_extra_reply(
                &self,
                turn_id: Uuid,
                now: Timestamp,
                lease_until: Timestamp,
                first_attempt_after: Timestamp,
            ) -> AppResult<Option<ClaimedExtra>> {
                let row = sqlx::query(CLAIM_EXTRA_REPLY_SQL)
                    .bind(turn_id.to_string())
                    .bind(now)
                    .bind(lease_until)
                    .bind(first_attempt_after)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| ledger_error("claim an extra reply of", e))?;
                let Some(row) = row else {
                    return Ok(None);
                };
                let claimed = |e: sqlx::Error| ledger_error("read a claim of", e);
                Ok(Some(ClaimedExtra {
                    turn_id,
                    payer: $ids::read(&row, "payer_user_id")?,
                    attempts: row.try_get("attempts").map_err(claimed)?,
                    first_attempt_at: row.try_get("first_attempt_at").map_err(claimed)?,
                    delivered_at: row.try_get("delivered_at").map_err(claimed)?,
                }))
            }

            async fn extra_reply_due_at(&self, turn_id: Uuid) -> AppResult<Option<Timestamp>> {
                sqlx::query_scalar(EXTRA_REPLY_DUE_AT_SQL)
                    .bind(turn_id.to_string())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| ledger_error("read when an extra reply is due in", e))
            }

            async fn extra_reply_sent(
                &self,
                turn_id: Uuid,
                attempts: i32,
                at: Timestamp,
            ) -> AppResult<bool> {
                let settled = sqlx::query(EXTRA_REPLY_SENT_SQL)
                    .bind(turn_id.to_string())
                    .bind(attempts)
                    .bind(at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| ledger_error("settle a sent extra reply of", e))?;
                Ok(settled.rows_affected() > 0)
            }

            async fn extra_reply_failed(
                &self,
                turn_id: Uuid,
                attempts: i32,
                error: &str,
                retry_at: Timestamp,
                give_up_at: Timestamp,
            ) -> AppResult<FailedOutcome> {
                let next = retry_or_give_up(retry_at, give_up_at);
                let settled = sqlx::query(EXTRA_REPLY_FAILED_SQL)
                    .bind(turn_id.to_string())
                    .bind(attempts)
                    .bind(error)
                    .bind(next)
                    .execute(self.pool())
                    .await
                    .map_err(|e| ledger_error("settle a failed extra reply of", e))?;
                Ok(match (settled.rows_affected() > 0, next) {
                    (false, _) => FailedOutcome::NotOwner,
                    (true, Some(at)) => FailedOutcome::Retry(at),
                    (true, None) => FailedOutcome::GivenUp,
                })
            }

            async fn give_up_extra_replies(
                &self,
                first_attempt_before: Timestamp,
            ) -> AppResult<Vec<Uuid>> {
                let turns: Vec<String> = sqlx::query_scalar(GIVE_UP_EXTRA_REPLIES_SQL)
                    .bind(first_attempt_before)
                    .bind(GIVEN_UP_ERROR)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| ledger_error("give up extra replies of", e))?;
                turns_of(&turns)
            }

            async fn drop_unbillable(&self, payer: Uuid, why: &str) -> AppResult<Vec<Uuid>> {
                let turns: Vec<String> = sqlx::query_scalar(DROP_UNBILLABLE_SQL)
                    .bind($ids::bind(payer))
                    .bind(why)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| ledger_error("drop extra replies of", e))?;
                turns_of(&turns)
            }

            async fn due_extra_replies(
                &self,
                due_by: Timestamp,
                limit: i64,
            ) -> AppResult<Vec<Uuid>> {
                let turns: Vec<String> = sqlx::query_scalar(DUE_EXTRA_REPLIES_SQL)
                    .bind(due_by)
                    .bind(limit.clamp(1, MAX_DUE_BATCH))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| ledger_error("list the extra replies due in", e))?;
                turns_of(&turns)
            }

            async fn pending_extras(&self, payer: Uuid) -> AppResult<PendingExtras> {
                let row = sqlx::query(PENDING_EXTRAS_SQL)
                    .bind($ids::bind(payer))
                    .fetch_one(self.pool())
                    .await
                    .map_err(|e| ledger_error("read the pending extra replies of", e))?;
                let pending = |e: sqlx::Error| ledger_error("read the pending extra replies of", e);
                Ok(PendingExtras {
                    unsent: row.try_get("unsent").map_err(pending)?,
                    newest_sent_at: row.try_get("newest_sent_at").map_err(pending)?,
                })
            }

            async fn extras_sent_between(
                &self,
                from: Timestamp,
                to: Timestamp,
            ) -> AppResult<Vec<(Uuid, i64)>> {
                let rows = sqlx::query(EXTRAS_SENT_BETWEEN_SQL)
                    .bind(from)
                    .bind(to)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| ledger_error("count the extra replies sent in", e))?;
                rows.iter()
                    .map(|row| {
                        let sent: i64 = row
                            .try_get("sent")
                            .map_err(|e| ledger_error("count the extra replies sent in", e))?;
                        Ok(($ids::read(row, "payer_user_id")?, sent))
                    })
                    .collect()
            }
        }
    };
}
pub(crate) use impl_reply_ledger_repository;
