// ABOUTME: The admin Feedback screen's reads: written messages and rated replies as one list, newest first, and one item whole
// ABOUTME: Each read is in one admin scope; the SQL is written once here and both backends emit their impl from it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What athletes told the Dravr team, as an admin reads it (carnet#2203).
//!
//! Feedback lives in two tables: a message written in the athlete's feedback
//! thread (`feedback_messages`), and a thumb on an agent reply
//! (`chat_message_feedback`), where a channel's emoji reaction is stored too.
//! The two spell their tenant and their instant differently, so each is read
//! by its own statement and the pages are merged here on `(instant, id)`.
//!
//! Every statement takes the [`AdminScope`] the caller resolved: one tenant,
//! or every tenant when it binds `NULL`. The only part of a chat read is the
//! agent reply the athlete rated or wrote about, never the conversation around
//! it: a rating stored against a person's own message quotes nothing, and a
//! reply is reached only through a conversation of the feedback's own tenant.

use dravr_tronc::dates::Timestamp;
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::AppResult;
use pierre_core::models::TenantId;
use uuid::Uuid;

use async_trait::async_trait;

use super::feedback_messages::{FeedbackAbout, FeedbackAuthor, FeedbackImage};

/// Which of the two tables a piece of feedback is a row of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminFeedbackKind {
    /// A message the athlete wrote in their feedback thread.
    Message,
    /// A thumb, or a channel reaction, on an agent reply.
    Rating,
}

impl AdminFeedbackKind {
    /// The spelling the admin API and the console's links use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Rating => "rating",
        }
    }

    /// Read the spelling back; `None` for anything else.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "message" => Some(Self::Message),
            "rating" => Some(Self::Rating),
            _ => None,
        }
    }
}

/// What a list read keeps, when it does not keep everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminFeedbackFilter {
    /// Only written messages.
    Messages,
    /// Only replies rated up.
    ThumbsUp,
    /// Only replies rated down.
    ThumbsDown,
}

impl AdminFeedbackFilter {
    /// Read the admin API's spelling; `None` for anything else.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "message" => Some(Self::Messages),
            "up" => Some(Self::ThumbsUp),
            "down" => Some(Self::ThumbsDown),
            _ => None,
        }
    }

    /// The stored rating this filter keeps; `None` when it keeps messages.
    const fn rating(self) -> Option<&'static str> {
        match self {
            Self::Messages => None,
            Self::ThumbsUp => Some("up"),
            Self::ThumbsDown => Some("down"),
        }
    }
}

/// Where a page resumes: after the row `id` given at `at`.
#[derive(Debug, Clone, Copy)]
pub struct AdminFeedbackCursor<'req> {
    /// The previous page's last instant.
    pub at: Timestamp,
    /// The previous page's last row.
    pub id: &'req str,
}

/// One page of the list.
#[derive(Debug, Clone, Copy)]
pub struct AdminFeedbackPage<'req> {
    /// The tenants the read covers.
    pub scope: AdminScope,
    /// What to keep; `None` keeps everything.
    pub filter: Option<AdminFeedbackFilter>,
    /// Keep only athletes whose name or email contains this text.
    pub athlete: Option<&'req str>,
    /// Resume after this row; `None` starts at the newest.
    pub after: Option<AdminFeedbackCursor<'req>>,
    /// At most this many rows.
    pub limit: u32,
}

/// One piece of feedback. A list read cuts `words` and `reply` to their first
/// 400 characters; a read of one item carries them whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminFeedbackItem {
    /// The table it is a row of.
    pub kind: AdminFeedbackKind,
    /// Its row id.
    pub id: String,
    /// The tenant it was given in.
    pub tenant_id: TenantId,
    /// The athlete who gave it.
    pub user_id: Uuid,
    /// Their display name, when they have one.
    pub athlete_name: Option<String>,
    /// Their email, while the account exists.
    pub athlete_email: Option<String>,
    /// `up` or `down` for a rating.
    pub rating: Option<String>,
    /// What they wrote: the message, or a rating's reason.
    pub words: Option<String>,
    /// The agent reply they rated or wrote about.
    pub reply: Option<String>,
    /// The surface that reply was stored under: a messaging channel's name,
    /// `web` or `mobile` for the app; `None` where the row names none.
    pub channel: Option<String>,
    /// Whether a screenshot came with it.
    pub has_image: bool,
    /// Whether the team has written back since.
    pub replied: bool,
    /// When it was given: a rating changed later counts from the change.
    pub at: Timestamp,
}

/// A message that followed a piece of feedback in the athlete's thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminFeedbackReply {
    /// Row id.
    pub id: String,
    /// The team, or the athlete writing again.
    pub author: FeedbackAuthor,
    /// What was written.
    pub body: String,
    /// When it was sent.
    pub at: Timestamp,
}

/// One piece of feedback whole, with what the team needs to follow it up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminFeedbackDetail {
    /// The feedback itself, uncut.
    pub item: AdminFeedbackItem,
    /// The agent behind the reply: the one that answered, or the
    /// conversation's own where the reply does not name one.
    pub agent_name: Option<String>,
    /// The reply the feedback is about.
    pub about: Option<FeedbackAbout>,
    /// The screenshot a message carries.
    pub image: Option<FeedbackImage>,
    /// The web route a message was written from.
    pub screen: Option<String>,
    /// The client's build when a message was sent.
    pub app_version: Option<String>,
    /// The client's language when a message was sent.
    pub locale: Option<String>,
    /// What followed, oldest first: the thread after a message, or the
    /// team's messages about a rated reply.
    pub replies: Vec<AdminFeedbackReply>,
}

/// The admin Feedback screen's reads.
#[async_trait]
pub trait AdminFeedbackRepository: Send + Sync {
    /// One page of feedback of both kinds, newest first by `(instant, id)`.
    async fn list_admin_feedback(
        &self,
        page: &AdminFeedbackPage<'_>,
    ) -> AppResult<Vec<AdminFeedbackItem>>;

    /// The piece of feedback `id` in `scope`; `None` when it is gone, in
    /// another tenant, or a team reply rather than an athlete's message.
    async fn get_admin_feedback(
        &self,
        scope: AdminScope,
        kind: AdminFeedbackKind,
        id: &str,
    ) -> AppResult<Option<AdminFeedbackDetail>>;
}

/// The most messages one item's follow-up carries.
pub(crate) const REPLIES_MAX: i64 = 100;

/// The select list of a message, each long text read between `$open` and
/// `$close`: a `SUBSTR` for a list row, nothing for the whole text.
macro_rules! message_columns {
    ($open:literal, $close:literal) => {
        concat!(
            "SELECT f.id, f.tenant_id, f.user_id, u.display_name AS athlete_name, \
             u.email AS athlete_email, f.about_conversation_id, f.about_message_id, \
             f.image_sha256, f.image_media_type, f.screen, f.app_version, f.locale, \
             f.created_at_ms, a.title AS agent_name, m.channel_type AS channel, ",
            $open,
            "f.body",
            $close,
            " AS words, ",
            $open,
            "m.content",
            $close,
            " AS reply, \
             EXISTS (SELECT 1 FROM feedback_messages r \
                     WHERE r.tenant_id = f.tenant_id AND r.user_id = f.user_id \
                       AND r.author = 'team' AND r.created_at_ms >= f.created_at_ms) AS replied \
             FROM feedback_messages f \
             LEFT JOIN users u ON u.id = f.user_id \
             LEFT JOIN chat_conversations c ON c.id = f.about_conversation_id \
                  AND c.tenant_id = CAST(f.tenant_id AS TEXT) \
             LEFT JOIN chat_messages m ON m.id = f.about_message_id \
                  AND m.conversation_id = c.id AND m.role = 'assistant' \
             LEFT JOIN agents a ON a.id = COALESCE(m.answered_by, c.agent_id) \
             WHERE f.author = 'athlete' "
        )
    };
}

/// The select list of a rating, read as [`message_columns`] reads a message.
/// `$tenant` is the thread's tenant in the text form a rating stores.
macro_rules! rating_columns {
    ($tenant:literal, $open:literal, $close:literal) => {
        concat!(
            "SELECT f.id, f.tenant_id, f.user_id, u.display_name AS athlete_name, \
             u.email AS athlete_email, f.conversation_id, f.message_id, f.rating, \
             f.updated_at, a.title AS agent_name, m.channel_type AS channel, ",
            $open,
            "f.comment",
            $close,
            " AS words, ",
            $open,
            "m.content",
            $close,
            " AS reply, \
             EXISTS (SELECT 1 FROM feedback_messages r \
                     WHERE ",
            $tenant,
            " = f.tenant_id AND r.user_id = f.user_id \
                       AND r.author = 'team' AND r.about_message_id = f.message_id) AS replied \
             FROM chat_message_feedback f \
             LEFT JOIN users u ON u.id = f.user_id \
             LEFT JOIN chat_conversations c ON c.id = f.conversation_id \
                  AND c.tenant_id = f.tenant_id \
             LEFT JOIN chat_messages m ON m.id = f.message_id \
                  AND m.conversation_id = c.id AND m.role = 'assistant' \
             LEFT JOIN agents a ON a.id = COALESCE(m.answered_by, c.agent_id) \
             WHERE "
        )
    };
}

/// The athlete a page keeps, whose name or email holds pattern `$2`.
macro_rules! athlete_clause {
    () => {
        " AND ($2 IS NULL \
               OR LOWER(COALESCE(u.display_name, '') || ' ' || u.email) LIKE $2 ESCAPE '\\') "
    };
}

/// A page of messages in tenant `$1` (every tenant when `NULL`), resuming
/// after the row `$4` of millisecond `$3`.
pub(crate) const LIST_MESSAGES_SQL: &str = concat!(
    message_columns!("SUBSTR(", ", 1, 400)"),
    "AND ($1 IS NULL OR f.tenant_id = $1)",
    athlete_clause!(),
    "AND ($3 IS NULL OR f.created_at_ms < $3 OR (f.created_at_ms = $3 AND f.id < $4)) \
     ORDER BY f.created_at_ms DESC, f.id DESC \
     LIMIT $5"
);

/// One message, whole, in tenant `$1` (every tenant when `NULL`).
pub(crate) const GET_MESSAGE_SQL: &str = concat!(
    message_columns!("", ""),
    "AND ($1 IS NULL OR f.tenant_id = $1) AND f.id = $2"
);

/// A page of ratings in tenant `$1` (every tenant when `NULL`), of rating
/// `$6` when it is given, resuming after the row `$4` of instant `$3`. The
/// thread's `tenant_id` is a uuid on Postgres and a rating's is text, hence
/// the cast, which reads the hyphenated text on both engines.
pub(crate) const LIST_RATINGS_SQL: &str = concat!(
    rating_columns!("CAST(r.tenant_id AS TEXT)", "SUBSTR(", ", 1, 400)"),
    "($1 IS NULL OR f.tenant_id = $1)",
    athlete_clause!(),
    "AND ($3 IS NULL OR f.updated_at < $3 OR (f.updated_at = $3 AND f.id < $4)) \
     AND ($6 IS NULL OR f.rating = $6) \
     ORDER BY f.updated_at DESC, f.id DESC \
     LIMIT $5"
);

/// One rating, whole, in tenant `$1` (every tenant when `NULL`).
pub(crate) const GET_RATING_SQL: &str = concat!(
    rating_columns!("CAST(r.tenant_id AS TEXT)", "", ""),
    "($1 IS NULL OR f.tenant_id = $1) AND f.id = $2"
);

/// What followed message `$4`, sent at millisecond `$3`, in its own thread.
pub(crate) const MESSAGE_REPLIES_SQL: &str = r"
            SELECT id, author, body, created_at_ms
            FROM feedback_messages
            WHERE tenant_id = $1 AND user_id = $2
              AND (created_at_ms > $3 OR (created_at_ms = $3 AND id > $4))
            ORDER BY created_at_ms, id
            LIMIT $5
            ";

/// The team's messages about the rated reply `$3`, in the athlete's thread.
pub(crate) const RATING_REPLIES_SQL: &str = r"
            SELECT id, author, body, created_at_ms
            FROM feedback_messages
            WHERE tenant_id = $1 AND user_id = $2
              AND author = 'team' AND about_message_id = $3
            ORDER BY created_at_ms, id
            LIMIT $4
            ";

/// The `LIKE … ESCAPE '\'` pattern of athletes whose name or email contains
/// `text`, whatever its case; `None` for blank text, which keeps everyone.
pub(crate) fn athlete_pattern(text: Option<&str>) -> Option<String> {
    let text = text.map(str::trim).filter(|text| !text.is_empty())?;
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for c in text.to_lowercase().chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    Some(pattern)
}

/// `cursor` as a message row compares to it. A message's instant is kept to
/// the millisecond and a rating's more finely, so a cursor inside a
/// millisecond comes after every message of it: the read then resumes below
/// the next millisecond, with no id to break a tie.
pub(crate) fn message_cursor(cursor: AdminFeedbackCursor<'_>) -> (i64, Option<&str>) {
    let millis = cursor.at.epoch_millis();
    if cursor.at.epoch_nanos() % 1_000_000 == 0 {
        (millis, Some(cursor.id))
    } else {
        (millis.saturating_add(1), None)
    }
}

/// The newest `limit` rows of both kinds, each already newest first.
pub(crate) fn newest_first(
    mut messages: Vec<AdminFeedbackItem>,
    ratings: Vec<AdminFeedbackItem>,
    limit: u32,
) -> Vec<AdminFeedbackItem> {
    messages.extend(ratings);
    messages.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.id.cmp(&a.id)));
    messages.truncate(limit as usize);
    messages
}

/// Which kinds a page reads.
pub(crate) const fn reads(filter: Option<AdminFeedbackFilter>, kind: AdminFeedbackKind) -> bool {
    match filter {
        None => true,
        Some(AdminFeedbackFilter::Messages) => matches!(kind, AdminFeedbackKind::Message),
        Some(AdminFeedbackFilter::ThumbsUp | AdminFeedbackFilter::ThumbsDown) => {
            matches!(kind, AdminFeedbackKind::Rating)
        }
    }
}

/// The stored rating a page keeps, when it keeps one.
pub(crate) fn kept_rating(filter: Option<AdminFeedbackFilter>) -> Option<&'static str> {
    filter.and_then(AdminFeedbackFilter::rating)
}

/// Emit [`AdminFeedbackRepository`] for one backend type. `$ids` is that
/// backend's uuid codec ([`crate::repositories::uuid_columns`]) and `$row`
/// its row type; the shell brings the types and statements above into scope.
macro_rules! impl_admin_feedback_repository {
    ($ty:ty, $ids:ident, $row:ty) => {
        fn read_error(e: sqlx::Error) -> AppError {
            AppError::database(format!("Failed to read athlete feedback: {e}"))
        }

        fn opt_text(row: &$row, column: &str) -> AppResult<Option<String>> {
            row.try_get(column).map_err(read_error)
        }

        /// One `feedback_messages` row of an athlete.
        fn message_item(row: &$row) -> AppResult<AdminFeedbackItem> {
            Ok(AdminFeedbackItem {
                kind: AdminFeedbackKind::Message,
                id: row.try_get("id").map_err(read_error)?,
                tenant_id: TenantId::from_uuid($ids::read(row, "tenant_id")?),
                user_id: $ids::read(row, "user_id")?,
                athlete_name: opt_text(row, "athlete_name")?,
                athlete_email: opt_text(row, "athlete_email")?,
                rating: None,
                words: opt_text(row, "words")?,
                reply: opt_text(row, "reply")?,
                channel: opt_text(row, "channel")?,
                has_image: opt_text(row, "image_sha256")?.is_some(),
                replied: row.try_get("replied").map_err(read_error)?,
                at: instant_from_millis(row.try_get("created_at_ms").map_err(read_error)?)?,
            })
        }

        /// One `chat_message_feedback` row.
        fn rating_item(row: &$row) -> AppResult<AdminFeedbackItem> {
            let tenant: String = row.try_get("tenant_id").map_err(read_error)?;
            Ok(AdminFeedbackItem {
                kind: AdminFeedbackKind::Rating,
                id: row.try_get("id").map_err(read_error)?,
                tenant_id: TenantId::from_uuid(parse_uuid(&tenant)?),
                user_id: $ids::read(row, "user_id")?,
                athlete_name: opt_text(row, "athlete_name")?,
                athlete_email: opt_text(row, "athlete_email")?,
                rating: opt_text(row, "rating")?,
                words: opt_text(row, "words")?,
                reply: opt_text(row, "reply")?,
                channel: opt_text(row, "channel")?,
                has_image: false,
                replied: row.try_get("replied").map_err(read_error)?,
                at: row.try_get("updated_at").map_err(read_error)?,
            })
        }

        /// One message of the athlete's thread, as a follow-up.
        fn reply_line(row: &$row) -> AppResult<AdminFeedbackReply> {
            let author: String = row.try_get("author").map_err(read_error)?;
            Ok(AdminFeedbackReply {
                id: row.try_get("id").map_err(read_error)?,
                author: FeedbackAuthor::from_stored(&author)?,
                body: row.try_get("body").map_err(read_error)?,
                at: instant_from_millis(row.try_get("created_at_ms").map_err(read_error)?)?,
            })
        }

        impl $ty {
            async fn admin_feedback_message(
                &self,
                scope: AdminScope,
                id: &str,
            ) -> AppResult<Option<AdminFeedbackDetail>> {
                let Some(row) = sqlx::query(GET_MESSAGE_SQL)
                    .bind($ids::bind_opt(scope.tenant_filter().map(|t| t.as_uuid())))
                    .bind(id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(read_error)?
                else {
                    return Ok(None);
                };
                let item = message_item(&row)?;
                let replies = sqlx::query(MESSAGE_REPLIES_SQL)
                    .bind($ids::bind(item.tenant_id.as_uuid()))
                    .bind($ids::bind(item.user_id))
                    .bind(item.at.epoch_millis())
                    .bind(&item.id)
                    .bind(REPLIES_MAX)
                    .fetch_all(self.pool())
                    .await
                    .map_err(read_error)?;
                Ok(Some(AdminFeedbackDetail {
                    agent_name: opt_text(&row, "agent_name")?,
                    about: about_from_columns(
                        opt_text(&row, "about_conversation_id")?,
                        opt_text(&row, "about_message_id")?,
                    ),
                    image: image_from_columns(
                        opt_text(&row, "image_sha256")?,
                        opt_text(&row, "image_media_type")?,
                    ),
                    screen: opt_text(&row, "screen")?,
                    app_version: opt_text(&row, "app_version")?,
                    locale: opt_text(&row, "locale")?,
                    replies: replies.iter().map(reply_line).collect::<AppResult<_>>()?,
                    item,
                }))
            }

            async fn admin_feedback_rating(
                &self,
                scope: AdminScope,
                id: &str,
            ) -> AppResult<Option<AdminFeedbackDetail>> {
                let Some(row) = sqlx::query(GET_RATING_SQL)
                    .bind(scope.tenant_filter().map(|t| t.to_string()))
                    .bind(id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(read_error)?
                else {
                    return Ok(None);
                };
                let item = rating_item(&row)?;
                let about = FeedbackAbout {
                    conversation_id: row.try_get("conversation_id").map_err(read_error)?,
                    message_id: row.try_get("message_id").map_err(read_error)?,
                };
                let replies = sqlx::query(RATING_REPLIES_SQL)
                    .bind($ids::bind(item.tenant_id.as_uuid()))
                    .bind($ids::bind(item.user_id))
                    .bind(&about.message_id)
                    .bind(REPLIES_MAX)
                    .fetch_all(self.pool())
                    .await
                    .map_err(read_error)?;
                Ok(Some(AdminFeedbackDetail {
                    agent_name: opt_text(&row, "agent_name")?,
                    about: Some(about),
                    image: None,
                    screen: None,
                    app_version: None,
                    locale: None,
                    replies: replies.iter().map(reply_line).collect::<AppResult<_>>()?,
                    item,
                }))
            }
        }

        #[async_trait::async_trait]
        impl AdminFeedbackRepository for $ty {
            async fn list_admin_feedback(
                &self,
                page: &AdminFeedbackPage<'_>,
            ) -> AppResult<Vec<AdminFeedbackItem>> {
                let athlete = athlete_pattern(page.athlete);
                let tenant = page.scope.tenant_filter();
                let messages = if reads(page.filter, AdminFeedbackKind::Message) {
                    let after = page.after.map(message_cursor);
                    sqlx::query(LIST_MESSAGES_SQL)
                        .bind($ids::bind_opt(tenant.map(|t| t.as_uuid())))
                        .bind(athlete.as_deref())
                        .bind(after.map(|(millis, _)| millis))
                        .bind(after.and_then(|(_, id)| id))
                        .bind(i64::from(page.limit))
                        .fetch_all(self.pool())
                        .await
                        .map_err(read_error)?
                        .iter()
                        .map(message_item)
                        .collect::<AppResult<_>>()?
                } else {
                    Vec::new()
                };
                let ratings = if reads(page.filter, AdminFeedbackKind::Rating) {
                    sqlx::query(LIST_RATINGS_SQL)
                        .bind(tenant.map(|t| t.to_string()))
                        .bind(athlete.as_deref())
                        .bind(page.after.map(|after| after.at))
                        .bind(page.after.map(|after| after.id))
                        .bind(i64::from(page.limit))
                        .bind(kept_rating(page.filter))
                        .fetch_all(self.pool())
                        .await
                        .map_err(read_error)?
                        .iter()
                        .map(rating_item)
                        .collect::<AppResult<_>>()?
                } else {
                    Vec::new()
                };
                Ok(newest_first(messages, ratings, page.limit))
            }

            async fn get_admin_feedback(
                &self,
                scope: AdminScope,
                kind: AdminFeedbackKind,
                id: &str,
            ) -> AppResult<Option<AdminFeedbackDetail>> {
                match kind {
                    AdminFeedbackKind::Message => self.admin_feedback_message(scope, id).await,
                    AdminFeedbackKind::Rating => self.admin_feedback_rating(scope, id).await,
                }
            }
        }
    };
}
pub(crate) use impl_admin_feedback_repository;

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: AdminFeedbackKind, id: &str, at_micros: i64) -> AdminFeedbackItem {
        AdminFeedbackItem {
            kind,
            id: id.to_owned(),
            tenant_id: TenantId::generate(),
            user_id: Uuid::new_v4(),
            athlete_name: None,
            athlete_email: None,
            rating: None,
            words: None,
            reply: None,
            channel: None,
            has_image: false,
            replied: false,
            at: Timestamp::from_epoch_micros(at_micros).unwrap(),
        }
    }

    #[test]
    fn both_kinds_merge_newest_first_and_ties_break_by_id() {
        let messages = vec![
            item(AdminFeedbackKind::Message, "m2", 5_000),
            item(AdminFeedbackKind::Message, "m1", 1_000),
        ];
        let ratings = vec![
            item(AdminFeedbackKind::Rating, "r3", 5_000),
            item(AdminFeedbackKind::Rating, "r2", 4_321),
        ];
        let ids: Vec<String> = newest_first(messages, ratings, 3)
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(
            ids,
            ["r3", "m2", "r2"],
            "bug: both kinds sort as one list, and the page keeps its newest rows"
        );
    }

    #[test]
    fn a_cursor_inside_a_millisecond_comes_after_every_message_of_it() {
        let whole = AdminFeedbackCursor {
            at: Timestamp::from_epoch_micros(7_000).unwrap(),
            id: "x",
        };
        assert_eq!(
            message_cursor(whole),
            (7, Some("x")),
            "bug: a cursor on a whole millisecond breaks its tie by id"
        );
        let inside = AdminFeedbackCursor {
            at: Timestamp::from_epoch_micros(7_250).unwrap(),
            id: "x",
        };
        assert_eq!(
            message_cursor(inside),
            (8, None),
            "bug: the message sent at 7 ms is older than 7.25 ms and must still be read"
        );
    }

    #[test]
    fn an_athlete_search_matches_its_own_wildcards_as_text() {
        assert_eq!(
            athlete_pattern(Some("  ")),
            None,
            "bug: a blank search keeps every athlete"
        );
        assert_eq!(
            athlete_pattern(Some(" J_Doe%\\ ")).as_deref(),
            Some("%j\\_doe\\%\\\\%"),
            "bug: a wildcard the admin typed must match itself"
        );
    }
}
