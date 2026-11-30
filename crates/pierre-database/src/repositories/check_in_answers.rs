// ABOUTME: Repository trait for the check-in's tap answers — one per athlete and local day, editable for fifteen minutes
// ABOUTME: The SQL is written once here and both backends emit their impl from it with their own uuid codec

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The check-in's tap answers (carnet#1855).
//!
//! One row per athlete, tenant and local day: the typed answer next to the
//! day's free-text reply. The first answer of a day inserts it
//! ([`CheckInAnswerRepository::insert_answer`]); a second one for the same
//! day finds it taken. The card the answer posts into the athlete's thread
//! is attached once it is written ([`CheckInAnswerRepository::attach_card`]).
//!
//! The answer stays editable for
//! [`CHECK_IN_EDIT_WINDOW`](pierre_core::models::check_in_answer::CHECK_IN_EDIT_WINDOW)
//! from the first answer. An edit rewrites the row and the card's `user` row
//! in one transaction, and only while the window is open: the statement
//! itself reads the clock it was given, so two edits racing the window's end
//! cannot both land past it.
//!
//! The human coach is told at most once a day
//! ([`CheckInAnswerRepository::mark_coach_alerted`] stamps the row only while
//! it is unstamped).
//!
//! Every statement is keyed by `tenant_id` and `user_id`.

use async_trait::async_trait;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::check_in_answer::CHECK_IN_EDIT_WINDOW;
use pierre_core::models::{
    CheckInAnswer, CheckInAnswerKind, CheckInDetail, CheckInPause, Energy, Legs, PainLevel,
    TenantId,
};
use uuid::Uuid;

/// One stored answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCheckInAnswer {
    /// The answer's id.
    pub id: Uuid,
    /// The tenant whose thread its card lands in.
    pub tenant_id: TenantId,
    /// The athlete who answered.
    pub user_id: Uuid,
    /// The athlete's local day it answers.
    pub date: CivilDate,
    /// The answer.
    pub answer: CheckInAnswer,
    /// The thread its card was posted into; `None` until posted.
    pub conversation_id: Option<String>,
    /// The card's `user` row; `None` until posted.
    pub message_id: Option<String>,
    /// When the human coach was told; `None` while never told.
    pub coach_alerted_at: Option<Timestamp>,
    /// When it was first given.
    pub answered_at: Timestamp,
    /// When it was last changed.
    pub updated_at: Timestamp,
}

impl StoredCheckInAnswer {
    /// Until when it can be changed.
    #[must_use]
    pub fn editable_until(&self) -> Timestamp {
        self.answered_at + CHECK_IN_EDIT_WINDOW
    }
}

/// A day's first answer, as it is inserted.
#[derive(Debug, Clone, Copy)]
pub struct NewCheckInAnswer<'answer> {
    /// The tenant whose thread its card lands in.
    pub tenant_id: TenantId,
    /// The athlete who answered.
    pub user_id: Uuid,
    /// The athlete's local day it answers.
    pub date: CivilDate,
    /// The answer.
    pub answer: &'answer CheckInAnswer,
    /// When it was given.
    pub at: Timestamp,
}

/// The card's `user` row as an edit rewrites it.
#[derive(Debug, Clone, Copy)]
pub struct CardText<'card> {
    /// The answer in the athlete's words.
    pub content: &'card str,
    /// The row's `content_blocks`, the card among them.
    pub content_blocks: &'card str,
}

/// What an edit did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerEdit {
    /// The answer, and its card when it has one, were rewritten.
    Edited(StoredCheckInAnswer),
    /// The edit window has closed; nothing changed.
    Closed,
    /// The athlete has no such answer.
    NotFound,
}

/// The check-in answers each athlete gave.
#[async_trait]
pub trait CheckInAnswerRepository: Send + Sync {
    /// `user_id`'s answer for `date` of their calendar, if they gave one.
    async fn answer_on(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        date: CivilDate,
    ) -> AppResult<Option<StoredCheckInAnswer>>;

    /// `user_id`'s answer `id`, if it is theirs.
    async fn answer(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        id: Uuid,
    ) -> AppResult<Option<StoredCheckInAnswer>>;

    /// `user_id`'s answer for the latest day they answered, if any.
    async fn latest_answer(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
    ) -> AppResult<Option<StoredCheckInAnswer>>;

    /// `user_id`'s answers for `since` of their calendar and every day after
    /// it, oldest first.
    async fn answers_since(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        since: CivilDate,
    ) -> AppResult<Vec<StoredCheckInAnswer>>;

    /// Store the day's first answer. `None` when the day already has one.
    async fn insert_answer(
        &self,
        new: &NewCheckInAnswer<'_>,
    ) -> AppResult<Option<StoredCheckInAnswer>>;

    /// Record the card the answer `id` posted. `false` when the athlete has
    /// no such answer.
    async fn attach_card(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        id: Uuid,
        conversation_id: &str,
        message_id: &str,
    ) -> AppResult<bool>;

    /// Change `user_id`'s answer `id` to `answer` at `now`, and its card's
    /// row to `card` when it has one, while the edit window is open.
    async fn edit_answer(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        id: Uuid,
        answer: &CheckInAnswer,
        card: Option<CardText<'_>>,
        now: Timestamp,
    ) -> AppResult<AnswerEdit>;

    /// Stamp the answer `id` as having told the human coach, at `at`. `true`
    /// only for the call that stamped it: a day tells the coach once.
    async fn mark_coach_alerted(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        id: Uuid,
        at: Timestamp,
    ) -> AppResult<bool>;
}

/// The columns every answer read selects.
macro_rules! answer_columns {
    () => {
        "id, tenant_id, user_id, local_date, answer, legs, energy, pain, note, pause, \
         conversation_id, message_id, coach_alerted_at_ms, answered_at_ms, updated_at_ms"
    };
}

pub(crate) const ANSWER_ON_SQL: &str = concat!(
    "SELECT ",
    answer_columns!(),
    " FROM check_in_answers WHERE tenant_id = $1 AND user_id = $2 AND local_date = $3"
);

pub(crate) const ANSWER_SQL: &str = concat!(
    "SELECT ",
    answer_columns!(),
    " FROM check_in_answers WHERE tenant_id = $1 AND user_id = $2 AND id = $3"
);

pub(crate) const LATEST_ANSWER_SQL: &str = concat!(
    "SELECT ",
    answer_columns!(),
    " FROM check_in_answers WHERE tenant_id = $1 AND user_id = $2",
    " ORDER BY local_date DESC LIMIT 1"
);

/// `$3` the first local day read. `local_date` is an ISO day, so it orders as
/// text.
pub(crate) const ANSWERS_SINCE_SQL: &str = concat!(
    "SELECT ",
    answer_columns!(),
    " FROM check_in_answers WHERE tenant_id = $1 AND user_id = $2 AND local_date >= $3",
    " ORDER BY local_date"
);

/// `$4` the local day, `$5`–`$10` the answer's columns, `$11` now. The day's
/// unique key makes a second answer a no-op, which `RETURNING` reports as no
/// row.
pub(crate) const INSERT_ANSWER_SQL: &str = concat!(
    "INSERT INTO check_in_answers (id, tenant_id, user_id, local_date, answer, legs, energy, ",
    "pain, note, pause, answered_at_ms, updated_at_ms) ",
    "VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11) ",
    "ON CONFLICT (tenant_id, user_id, local_date) DO NOTHING RETURNING ",
    answer_columns!()
);

pub(crate) const ATTACH_CARD_SQL: &str = r"
            UPDATE check_in_answers SET conversation_id = $4, message_id = $5
            WHERE tenant_id = $1 AND user_id = $2 AND id = $3
            ";

/// `$4`–`$9` the answer's columns, `$10` now, `$11` the earliest first answer
/// still inside the edit window.
pub(crate) const EDIT_ANSWER_SQL: &str = concat!(
    "UPDATE check_in_answers SET answer = $4, legs = $5, energy = $6, pain = $7, note = $8, ",
    "pause = $9, updated_at_ms = $10 ",
    "WHERE tenant_id = $1 AND user_id = $2 AND id = $3 AND answered_at_ms > $11 RETURNING ",
    answer_columns!()
);

/// Rewrite the card's `user` row: `$1` content, `$2` blocks, `$3` the row,
/// `$4` its conversation, `$5` the tenant as text, `$6` the athlete. Only a
/// `user` row of a conversation the athlete takes part in within the tenant
/// matches.
pub(crate) const REWRITE_CARD_SQL: &str = r"
    UPDATE chat_messages
    SET content = $1, content_blocks = $2
    WHERE id = $3 AND conversation_id = $4 AND role = 'user'
      AND EXISTS (
        SELECT 1 FROM chat_conversations c
        JOIN conversation_participants p ON p.conversation_id = c.id
        WHERE c.id = $4 AND c.tenant_id = $5 AND p.user_id = $6 AND p.tenant_id = $5
      )";

pub(crate) const MARK_COACH_ALERTED_SQL: &str = r"
            UPDATE check_in_answers SET coach_alerted_at_ms = $4
            WHERE tenant_id = $1 AND user_id = $2 AND id = $3 AND coach_alerted_at_ms IS NULL
            ";

/// An answer's stored columns, in the order [`INSERT_ANSWER_SQL`] and
/// [`EDIT_ANSWER_SQL`] bind them: answer, legs, energy, pain, note, pause.
pub(crate) type AnswerColumns<'note> = (
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'note str>,
    Option<&'static str>,
);

/// The earliest first answer, in epoch milliseconds, still editable at
/// `now`: [`EDIT_ANSWER_SQL`] changes only an answer given after it.
pub(crate) fn earliest_editable(now: Timestamp) -> i64 {
    (now - CHECK_IN_EDIT_WINDOW).epoch_millis()
}

/// The stored columns of `answer`.
pub(crate) fn answer_columns(answer: &CheckInAnswer) -> AnswerColumns<'_> {
    let detail = answer.detail();
    (
        answer.kind().as_str(),
        detail.map(|detail| detail.legs.as_str()),
        detail.map(|detail| detail.energy.as_str()),
        detail.map(|detail| detail.pain.as_str()),
        detail.and_then(|detail| detail.note.as_deref()),
        detail.and_then(|detail| detail.pause.map(CheckInPause::as_str)),
    )
}

/// One answer row, decoded column by column by the backend that read it.
#[derive(Debug)]
pub(crate) struct AnswerRow {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub local_date: String,
    pub answer: String,
    pub legs: Option<String>,
    pub energy: Option<String>,
    pub pain: Option<String>,
    pub note: Option<String>,
    pub pause: Option<String>,
    pub conversation_id: Option<String>,
    pub message_id: Option<String>,
    pub coach_alerted_at_ms: Option<i64>,
    pub answered_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A stored spelling the schema's checks should have refused.
fn bad_column(column: &str, stored: &str) -> AppError {
    AppError::database(format!(
        "check_in_answers.{column} {stored:?} is not a value this binary knows"
    ))
}

/// Read one optional stored choice with `parse`.
fn choice<T>(
    column: &str,
    stored: Option<&str>,
    parse: fn(&str) -> Option<T>,
) -> AppResult<Option<T>> {
    stored
        .map(|value| parse(value).ok_or_else(|| bad_column(column, value)))
        .transpose()
}

/// A stored epoch-millisecond column as a timestamp.
fn millis(column: &str, value: i64) -> AppResult<Timestamp> {
    Timestamp::from_epoch_millis(value)
        .map_err(|e| AppError::database(format!("check_in_answers.{column} out of range: {e}")))
}

impl AnswerRow {
    /// The answer the row stores.
    ///
    /// # Errors
    /// A database error for a value the schema's checks should have refused.
    pub(crate) fn into_answer(self) -> AppResult<StoredCheckInAnswer> {
        let kind = CheckInAnswerKind::parse(&self.answer)
            .ok_or_else(|| bad_column("answer", &self.answer))?;
        let legs = choice("legs", self.legs.as_deref(), Legs::parse)?;
        let energy = choice("energy", self.energy.as_deref(), Energy::parse)?;
        let pain = choice("pain", self.pain.as_deref(), PainLevel::parse)?;
        let pause = choice("pause", self.pause.as_deref(), CheckInPause::parse)?;
        let detail = match (legs, energy, pain) {
            (Some(legs), Some(energy), Some(pain)) => Some(CheckInDetail {
                legs,
                energy,
                pain,
                note: self.note,
                pause,
            }),
            (None, None, None) => None,
            _ => return Err(bad_column("legs/energy/pain", "partly set")),
        };
        let answer = CheckInAnswer::try_new(kind, detail)
            .map_err(|e| AppError::database(format!("check_in_answers row {}: {e}", self.id)))?;
        let date: CivilDate = self
            .local_date
            .parse()
            .map_err(|_| bad_column("local_date", &self.local_date))?;
        Ok(StoredCheckInAnswer {
            id: self.id,
            tenant_id: TenantId::from_uuid(self.tenant_id),
            user_id: self.user_id,
            date,
            answer,
            conversation_id: self.conversation_id,
            message_id: self.message_id,
            coach_alerted_at: self
                .coach_alerted_at_ms
                .map(|ms| millis("coach_alerted_at_ms", ms))
                .transpose()?,
            answered_at: millis("answered_at_ms", self.answered_at_ms)?,
            updated_at: millis("updated_at_ms", self.updated_at_ms)?,
        })
    }
}

/// Emit the whole [`CheckInAnswerRepository`] implementation for one backend
/// type. `$ids` is that backend's uuid codec
/// ([`crate::repositories::uuid_columns`]): `TEXT` ids on `SQLite`, native
/// `uuid` on Postgres; `$row` its row type.
macro_rules! impl_check_in_answer_repository {
    ($ty:ty, $ids:ident, $row:ty) => {
        fn check_in_answer_from_row(
            row: &$row,
        ) -> AppResult<$crate::repositories::check_in_answers::StoredCheckInAnswer> {
            fn column<'r, T>(row: &'r $row, name: &str) -> AppResult<T>
            where
                T: sqlx::Decode<'r, <$row as sqlx::Row>::Database>
                    + sqlx::Type<<$row as sqlx::Row>::Database>,
            {
                row.try_get(name).map_err(|e| {
                    AppError::database(format!("Invalid check_in_answers.{name} column: {e}"))
                })
            }
            $crate::repositories::check_in_answers::AnswerRow {
                id: $ids::read(row, "id")?,
                tenant_id: $ids::read(row, "tenant_id")?,
                user_id: $ids::read(row, "user_id")?,
                local_date: column(row, "local_date")?,
                answer: column(row, "answer")?,
                legs: column(row, "legs")?,
                energy: column(row, "energy")?,
                pain: column(row, "pain")?,
                note: column(row, "note")?,
                pause: column(row, "pause")?,
                conversation_id: column(row, "conversation_id")?,
                message_id: column(row, "message_id")?,
                coach_alerted_at_ms: column(row, "coach_alerted_at_ms")?,
                answered_at_ms: column(row, "answered_at_ms")?,
                updated_at_ms: column(row, "updated_at_ms")?,
            }
            .into_answer()
        }

        #[async_trait::async_trait]
        impl CheckInAnswerRepository for $ty {
            async fn answer_on(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                date: CivilDate,
            ) -> AppResult<Option<StoredCheckInAnswer>> {
                sqlx::query(ANSWER_ON_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(date.to_string())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read the day's check-in answer: {e}"))
                    })?
                    .as_ref()
                    .map(check_in_answer_from_row)
                    .transpose()
            }

            async fn answer(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                id: Uuid,
            ) -> AppResult<Option<StoredCheckInAnswer>> {
                sqlx::query(ANSWER_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind($ids::bind(id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a check-in answer: {e}"))
                    })?
                    .as_ref()
                    .map(check_in_answer_from_row)
                    .transpose()
            }

            async fn latest_answer(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
            ) -> AppResult<Option<StoredCheckInAnswer>> {
                sqlx::query(LATEST_ANSWER_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to read the latest check-in answer: {e}"
                        ))
                    })?
                    .as_ref()
                    .map(check_in_answer_from_row)
                    .transpose()
            }

            async fn answers_since(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                since: CivilDate,
            ) -> AppResult<Vec<StoredCheckInAnswer>> {
                sqlx::query(ANSWERS_SINCE_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind(since.to_string())
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to read the check-in answers since a day: {e}"
                        ))
                    })?
                    .iter()
                    .map(check_in_answer_from_row)
                    .collect()
            }

            async fn insert_answer(
                &self,
                new: &NewCheckInAnswer<'_>,
            ) -> AppResult<Option<StoredCheckInAnswer>> {
                let (answer, legs, energy, pain, note, pause) =
                    $crate::repositories::check_in_answers::answer_columns(new.answer);
                sqlx::query(INSERT_ANSWER_SQL)
                    .bind($ids::bind(Uuid::new_v4()))
                    .bind($ids::bind(new.tenant_id.as_uuid()))
                    .bind($ids::bind(new.user_id))
                    .bind(new.date.to_string())
                    .bind(answer)
                    .bind(legs)
                    .bind(energy)
                    .bind(pain)
                    .bind(note)
                    .bind(pause)
                    .bind(new.at.epoch_millis())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to store a check-in answer: {e}"))
                    })?
                    .as_ref()
                    .map(check_in_answer_from_row)
                    .transpose()
            }

            async fn attach_card(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                id: Uuid,
                conversation_id: &str,
                message_id: &str,
            ) -> AppResult<bool> {
                sqlx::query(ATTACH_CARD_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind($ids::bind(id))
                    .bind(conversation_id)
                    .bind(message_id)
                    .execute(self.pool())
                    .await
                    .map(|done| done.rows_affected() > 0)
                    .map_err(|e| {
                        AppError::database(format!("Failed to attach a check-in card: {e}"))
                    })
            }

            async fn edit_answer(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                id: Uuid,
                answer: &CheckInAnswer,
                card: Option<$crate::repositories::check_in_answers::CardText<'_>>,
                now: Timestamp,
            ) -> AppResult<$crate::repositories::check_in_answers::AnswerEdit> {
                use $crate::repositories::check_in_answers::AnswerEdit;
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to change a check-in answer: {e}"))
                };
                let opened_after = $crate::repositories::check_in_answers::earliest_editable(now);
                let (kind, legs, energy, pain, note, pause) =
                    $crate::repositories::check_in_answers::answer_columns(answer);
                // The answer and its card move together, or neither does.
                let mut tx = self.pool().begin().await.map_err(failed)?;
                let edited = sqlx::query(EDIT_ANSWER_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind($ids::bind(id))
                    .bind(kind)
                    .bind(legs)
                    .bind(energy)
                    .bind(pain)
                    .bind(note)
                    .bind(pause)
                    .bind(now.epoch_millis())
                    .bind(opened_after)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(failed)?;
                let Some(row) = edited else {
                    drop(tx);
                    return Ok(if self.answer(tenant_id, user_id, id).await?.is_some() {
                        AnswerEdit::Closed
                    } else {
                        AnswerEdit::NotFound
                    });
                };
                let stored = check_in_answer_from_row(&row)?;
                if let (Some(card), Some(conversation_id), Some(message_id)) = (
                    card,
                    stored.conversation_id.as_deref(),
                    stored.message_id.as_deref(),
                ) {
                    sqlx::query(REWRITE_CARD_SQL)
                        .bind(card.content)
                        .bind(card.content_blocks)
                        .bind(message_id)
                        .bind(conversation_id)
                        .bind(tenant_id.to_string())
                        .bind($ids::bind(user_id))
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }
                tx.commit().await.map_err(failed)?;
                Ok(AnswerEdit::Edited(stored))
            }

            async fn mark_coach_alerted(
                &self,
                tenant_id: TenantId,
                user_id: Uuid,
                id: Uuid,
                at: Timestamp,
            ) -> AppResult<bool> {
                sqlx::query(MARK_COACH_ALERTED_SQL)
                    .bind($ids::bind(tenant_id.as_uuid()))
                    .bind($ids::bind(user_id))
                    .bind($ids::bind(id))
                    .bind(at.epoch_millis())
                    .execute(self.pool())
                    .await
                    .map(|done| done.rows_affected() > 0)
                    .map_err(|e| {
                        AppError::database(format!("Failed to record the human coach's alert: {e}"))
                    })
            }
        }
    };
}
pub(crate) use impl_check_in_answer_repository;
