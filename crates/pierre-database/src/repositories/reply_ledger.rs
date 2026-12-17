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
    /// last reply between this one's check and its write. Given away.
    OverLimit,
}

impl ReplyKind {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Included => "included",
            Self::Lifted => "lifted",
            Self::OverLimit => "over_limit",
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
}

/// How a reply was counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CountedReply {
    /// How it stands against the allowance.
    pub kind: ReplyKind,
    /// The payer's counted replies this period, this one among them; `None`
    /// when no limit was read.
    pub used: Option<i64>,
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

/// Counted replies: their write, their count and their void.
#[async_trait]
pub trait ReplyLedgerRepository: Send + Sync {
    /// Store the reply and its ledger row in one transaction, behind `fence`
    /// when the turn is recorded, as
    /// [`ChatRepository::add_fenced_message_about`] stores one. `None`,
    /// writing nothing, when the run no longer holds the turn.
    ///
    /// A turn counts once: a reply an earlier run stored is returned as it
    /// stands. Past a limit the row says `over_limit`, decided under the
    /// payer's lock, so two turns racing for the last reply give one away and
    /// never count past the allowance.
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
    /// `false` when the turn counted nothing or was voided before.
    async fn void_reply(&self, turn_id: Uuid, reason: ReplyVoid, now: Timestamp)
        -> AppResult<bool>;

    /// [`Self::void_reply`] as [`ReplyVoid::DeadLettered`], only when every
    /// message `turn_id` sent on a chat platform is dead-lettered: one that
    /// landed, or may still land, keeps the reply counted.
    async fn void_dead_lettered_reply(&self, turn_id: Uuid, now: Timestamp) -> AppResult<bool>;
}

/// Count a stored reply: `$1` turn, `$2` message, `$3` asker, `$4` payer, `$5`
/// period start, `$6` tier, `$7` now, `$8` kind. A turn already counted keeps
/// its row.
pub(crate) const COUNT_REPLY_SQL: &str = r"
            INSERT INTO reply_ledger
                (turn_id, message_id, asker_user_id, payer_user_id, period_start, tier,
                 delivered_at, kind)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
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

/// Void turn `$3`'s row at `$1`, for reason `$2`.
pub(crate) const VOID_REPLY_SQL: &str = r"
            UPDATE reply_ledger
            SET voided_at = $1, void_reason = $2
            WHERE turn_id = $3 AND voided_at IS NULL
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
            SET voided_at = $1, void_reason = $2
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
            ";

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
            /// unlimited reply is a plain insert. `None` when an earlier run
            /// of the turn was counted: its row stands.
            pub(crate) async fn count_reply(
                tx: &mut sqlx::Transaction<'static, $db>,
                count: &ReplyCount,
                message_id: &str,
                now: Timestamp,
            ) -> AppResult<Option<CountedReply>> {
                let (kind, used) = match count.metering {
                    ReplyMetering::Lifted => (ReplyKind::Lifted, None),
                    ReplyMetering::Unlimited => (ReplyKind::Included, None),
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
                            (ReplyKind::Included, Some(before + 1))
                        } else {
                            (ReplyKind::OverLimit, Some(before))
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
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| ledger_error("write", e))?;
                Ok((written.rows_affected() > 0).then_some(CountedReply { kind, used }))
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
            ) -> AppResult<bool> {
                let voided = sqlx::query(VOID_REPLY_SQL)
                    .bind(now)
                    .bind(reason.as_str())
                    .bind(turn_id.to_string())
                    .execute(self.pool())
                    .await
                    .map_err(|e| ledger_error("void a row of", e))?;
                Ok(voided.rows_affected() > 0)
            }

            async fn void_dead_lettered_reply(
                &self,
                turn_id: Uuid,
                now: Timestamp,
            ) -> AppResult<bool> {
                let voided = sqlx::query(VOID_DEAD_LETTERED_REPLY_SQL)
                    .bind(now)
                    .bind(ReplyVoid::DeadLettered.as_str())
                    .bind(turn_id.to_string())
                    .execute(self.pool())
                    .await
                    .map_err(|e| ledger_error("void a row of", e))?;
                Ok(voided.rows_affected() > 0)
            }
        }
    };
}
pub(crate) use impl_reply_ledger_repository;
