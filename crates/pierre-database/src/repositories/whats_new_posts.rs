// ABOUTME: Repository trait, statements and shared body for the published What's New posts, newest first
// ABOUTME: Product-wide content with a unique slug: an insert under a slug already taken is a conflict (carnet#2016)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The published What's New posts (carnet#2016).
//!
//! A post is the same for every tenant and every person — product-wide
//! content, like the admin's system settings — so the table carries neither a
//! `tenant_id` nor a user key, and its statements are scoped by neither. What a
//! person reads of a post (their language, the coach-only entries) is decided
//! where it is served, never here.
//!
//! Posts read newest first, a page at a time, behind an opaque cursor on
//! `(published_at, id)`. `published_at` is stored at microsecond precision,
//! the precision the cursor carries, so a page boundary never drops or repeats
//! a post.

use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    IsoWeek, WhatsNewBroadcast, WhatsNewContent, WhatsNewPost, WhatsNewPostKind,
};
use pierre_core::pagination::{Cursor, CursorPage};
use sqlx::{ColumnIndex, Decode, Row, Type};
use uuid::Uuid;

/// A post as an admin publishes it.
#[derive(Debug, Clone, Copy)]
pub struct NewWhatsNewPost<'post> {
    /// Its unique slug, already checked.
    pub slug: &'post str,
    /// The week's digest or a launch.
    pub kind: WhatsNewPostKind,
    /// The ISO week it belongs to.
    pub week: IsoWeek,
    /// Its words, already validated.
    pub content: &'post WhatsNewContent,
    /// The admin who publishes it; `None` for a service token.
    pub published_by: Option<Uuid>,
}

/// The published What's New posts.
#[async_trait]
pub trait WhatsNewPostsRepository: Send + Sync {
    /// Store a post, published now, and answer with the stored post.
    ///
    /// # Errors
    /// A conflict (`ResourceAlreadyExists`, 409) when a post already holds
    /// the slug; a database error for any other failure.
    async fn insert(&self, post: &NewWhatsNewPost<'_>) -> AppResult<WhatsNewPost>;

    /// Up to `limit` posts, newest first, after `cursor` (the `next_cursor`
    /// of the previous page); the first page without one.
    ///
    /// # Errors
    /// An invalid-input error for a cursor this list did not hand out; a
    /// database error for a read or a row that cannot be decoded.
    async fn list(
        &self,
        cursor: Option<&Cursor>,
        limit: usize,
    ) -> AppResult<CursorPage<WhatsNewPost>>;

    /// The post holding `slug`, if one does.
    ///
    /// # Errors
    /// A database error for a read or a row that cannot be decoded.
    async fn get_by_slug(&self, slug: &str) -> AppResult<Option<WhatsNewPost>>;

    /// Record the email broadcasts the publish of `post_id` created.
    ///
    /// # Errors
    /// A not-found error when no post has the id; a database error for any
    /// other failure.
    async fn record_email_broadcasts(
        &self,
        post_id: Uuid,
        broadcasts: &[WhatsNewBroadcast],
    ) -> AppResult<()>;
}

/// The columns every read selects. The ids are read as text so one decoder
/// ([`post_from_row`]) serves both engines.
macro_rules! post_columns {
    () => {
        "CAST(id AS TEXT) AS id, slug, kind, week, content, published_at, \
         CAST(published_by AS TEXT) AS published_by, created_at, email_broadcasts"
    };
}

/// Store a post; a slug already taken inserts nothing.
pub(crate) const INSERT_WHATS_NEW_POST_SQL: &str = r"
            INSERT INTO whats_new_posts
                (id, slug, kind, week, content, published_at, published_by, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
            ON CONFLICT (slug) DO NOTHING
            ";

/// The first page: `$1` the rows to read.
pub(crate) const LIST_WHATS_NEW_POSTS_SQL: &str = concat!(
    "SELECT ",
    post_columns!(),
    " FROM whats_new_posts ORDER BY published_at DESC, id DESC LIMIT $1"
);

/// A later page: `$1` and `$2` the last post's `published_at` and id, `$3` the
/// rows to read.
pub(crate) const LIST_WHATS_NEW_POSTS_AFTER_SQL: &str = concat!(
    "SELECT ",
    post_columns!(),
    " FROM whats_new_posts",
    " WHERE published_at < $1 OR (published_at = $1 AND id < $2)",
    " ORDER BY published_at DESC, id DESC LIMIT $3"
);

/// The post holding `$1`.
pub(crate) const WHATS_NEW_POST_BY_SLUG_SQL: &str = concat!(
    "SELECT ",
    post_columns!(),
    " FROM whats_new_posts WHERE slug = $1"
);

/// Record a post's email broadcasts: `$1` the JSON list, `$2` the post.
pub(crate) const RECORD_EMAIL_BROADCASTS_SQL: &str =
    "UPDATE whats_new_posts SET email_broadcasts = $1 WHERE id = $2";

/// One `whats_new_posts` row, column by column.
#[derive(Debug)]
pub(crate) struct PostColumns {
    pub id: String,
    pub slug: String,
    pub kind: String,
    pub week: String,
    pub content: String,
    pub published_at: Timestamp,
    pub published_by: Option<String>,
    pub created_at: Timestamp,
    pub email_broadcasts: Option<String>,
}

/// The error for a read or write of the posts that failed.
pub(crate) fn posts_error(action: &str, e: impl Display) -> AppError {
    AppError::database(format!("Failed to {action} What's New posts: {e}"))
}

/// One post, from a row selected with the `post_columns!` list.
///
/// # Errors
/// A database error for a column that cannot be decoded, and whatever
/// [`post_from_columns`] refuses.
pub(crate) fn post_from_row<R>(row: &R) -> AppResult<WhatsNewPost>
where
    R: Row,
    for<'c> &'c str: ColumnIndex<R>,
    for<'r> String: Decode<'r, R::Database> + Type<R::Database>,
    for<'r> Timestamp: Decode<'r, R::Database> + Type<R::Database>,
{
    let decode = |e| posts_error("decode", e);
    post_from_columns(PostColumns {
        id: row.try_get("id").map_err(decode)?,
        slug: row.try_get("slug").map_err(decode)?,
        kind: row.try_get("kind").map_err(decode)?,
        week: row.try_get("week").map_err(decode)?,
        content: row.try_get("content").map_err(decode)?,
        published_at: row.try_get("published_at").map_err(decode)?,
        published_by: row.try_get("published_by").map_err(decode)?,
        created_at: row.try_get("created_at").map_err(decode)?,
        email_broadcasts: row.try_get("email_broadcasts").map_err(decode)?,
    })
}

/// One post, from its columns.
///
/// # Errors
/// A database error for an id that is not a uuid, a kind or week the table
/// should not hold, or content that is not a post.
pub(crate) fn post_from_columns(columns: PostColumns) -> AppResult<WhatsNewPost> {
    let id = Uuid::parse_str(&columns.id).map_err(|e| posts_error("decode the id of", e))?;
    let published_by = columns
        .published_by
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|e| posts_error("decode the publisher of", e))?;
    let kind = WhatsNewPostKind::parse(&columns.kind).ok_or_else(|| {
        AppError::database(format!(
            "whats_new_posts.kind {:?} is not readable",
            columns.kind
        ))
    })?;
    let week = IsoWeek::parse(&columns.week).map_err(|e| posts_error("decode the week of", e))?;
    let content: WhatsNewContent = serde_json::from_str(&columns.content)
        .map_err(|e| posts_error("decode the content of", e))?;
    let email_broadcasts: Vec<WhatsNewBroadcast> = columns
        .email_broadcasts
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| posts_error("decode the email broadcasts of", e))?
        .unwrap_or_default();
    Ok(WhatsNewPost {
        id,
        slug: columns.slug,
        kind,
        week,
        content,
        published_at: columns.published_at,
        published_by,
        created_at: columns.created_at,
        email_broadcasts,
    })
}

/// Now, at the microsecond precision a page cursor carries.
///
/// # Errors
/// An internal error should the clock read outside the representable range.
pub(crate) fn published_now() -> AppResult<Timestamp> {
    Timestamp::from_epoch_micros(Timestamp::now().epoch_micros())
        .map_err(|e| AppError::internal(format!("The clock is out of range: {e}")))
}

/// One page of `posts`, which hold up to one more post than `limit` asked
/// for: that extra post, when present, says a next page exists.
pub(crate) fn page_of(mut posts: Vec<WhatsNewPost>, limit: usize) -> CursorPage<WhatsNewPost> {
    let has_more = posts.len() > limit;
    posts.truncate(limit);
    let next_cursor = if has_more {
        posts
            .last()
            .map(|post| Cursor::new(post.published_at, &post.id.to_string()))
    } else {
        None
    };
    CursorPage::new(posts, next_cursor, None, has_more)
}

/// Emit the whole [`WhatsNewPostsRepository`] implementation for one backend
/// type.
///
/// `$ids` is the codec in [`super::uuid_columns`] for how that backend's id
/// columns bind. The invoking shell must `use` every statement and helper
/// named here.
macro_rules! impl_whats_new_posts_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl WhatsNewPostsRepository for $ty {
            async fn insert(&self, post: &NewWhatsNewPost<'_>) -> AppResult<WhatsNewPost> {
                let id = Uuid::new_v4();
                let published_at = published_now()?;
                let content = serde_json::to_string(post.content)
                    .map_err(|e| posts_error("encode the content of", e))?;
                let inserted = sqlx::query(INSERT_WHATS_NEW_POST_SQL)
                    .bind($ids::bind(id))
                    .bind(post.slug)
                    .bind(post.kind.as_str())
                    .bind(post.week.to_string())
                    .bind(content)
                    .bind(published_at)
                    .bind($ids::bind_opt(post.published_by))
                    .bind(published_at)
                    .execute(self.pool())
                    .await
                    .map_err(|e| posts_error("store", e))?
                    .rows_affected();
                if inserted == 0 {
                    return Err(AppError::already_exists(format!(
                        "What's New post {}",
                        post.slug
                    )));
                }
                Ok(WhatsNewPost {
                    id,
                    slug: post.slug.to_owned(),
                    kind: post.kind,
                    week: post.week,
                    content: post.content.clone(),
                    published_at,
                    published_by: post.published_by,
                    created_at: published_at,
                    email_broadcasts: Vec::new(),
                })
            }

            async fn list(
                &self,
                cursor: Option<&Cursor>,
                limit: usize,
            ) -> AppResult<CursorPage<WhatsNewPost>> {
                // One more than asked for tells whether a next page exists.
                let fetch = i64::try_from(limit.saturating_add(1))
                    .map_err(|_| AppError::invalid_input("Pagination limit too large"))?;
                let rows = match cursor {
                    Some(cursor) => {
                        let (published_at, id) = cursor
                            .decode()
                            .ok_or_else(|| AppError::invalid_input("Invalid cursor format"))?;
                        sqlx::query(LIST_WHATS_NEW_POSTS_AFTER_SQL)
                            .bind(published_at)
                            .bind($ids::bind_text(&id)?)
                            .bind(fetch)
                            .fetch_all(self.pool())
                            .await
                    }
                    None => {
                        sqlx::query(LIST_WHATS_NEW_POSTS_SQL)
                            .bind(fetch)
                            .fetch_all(self.pool())
                            .await
                    }
                }
                .map_err(|e| posts_error("list", e))?;
                let posts = rows
                    .iter()
                    .map(post_from_row)
                    .collect::<AppResult<Vec<WhatsNewPost>>>()?;
                Ok(page_of(posts, limit))
            }

            async fn get_by_slug(&self, slug: &str) -> AppResult<Option<WhatsNewPost>> {
                let row = sqlx::query(WHATS_NEW_POST_BY_SLUG_SQL)
                    .bind(slug)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| posts_error("read", e))?;
                row.as_ref().map(post_from_row).transpose()
            }

            async fn record_email_broadcasts(
                &self,
                post_id: Uuid,
                broadcasts: &[WhatsNewBroadcast],
            ) -> AppResult<()> {
                let encoded = serde_json::to_string(broadcasts)
                    .map_err(|e| posts_error("encode the email broadcasts of", e))?;
                let updated = sqlx::query(RECORD_EMAIL_BROADCASTS_SQL)
                    .bind(encoded)
                    .bind($ids::bind(post_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| posts_error("record the email broadcasts of", e))?
                    .rows_affected();
                if updated == 0 {
                    return Err(AppError::not_found(format!("What's New post {post_id}")));
                }
                Ok(())
            }
        }
    };
}
pub(crate) use impl_whats_new_posts_repository;

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::WhatsNewLocaleContent;

    fn post(id: Uuid, published_at: Timestamp) -> WhatsNewPost {
        let locale = WhatsNewLocaleContent {
            subject: "s".to_owned(),
            preview: "p".to_owned(),
            notice: "n".to_owned(),
            intro: "i".to_owned(),
            signoff: "o".to_owned(),
            entries: Vec::new(),
        };
        WhatsNewPost {
            id,
            slug: id.to_string(),
            kind: WhatsNewPostKind::Weekly,
            week: IsoWeek::parse("2026-W49").expect("a well-formed week"),
            content: WhatsNewContent {
                fr: locale.clone(),
                en: locale,
                es: None,
                de: None,
                pt: None,
            },
            published_at,
            published_by: None,
            created_at: published_at,
            email_broadcasts: Vec::new(),
        }
    }

    #[test]
    fn a_page_with_one_post_more_than_asked_hands_out_a_cursor_on_its_last() {
        let now = published_now().expect("the clock is in range");
        let (first, second, third) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let page = page_of(
            vec![post(first, now), post(second, now), post(third, now)],
            2,
        );
        assert_eq!(page.items.len(), 2, "bug: the page holds more than asked");
        assert!(
            page.has_more,
            "bug: the extra post did not mark a next page"
        );
        let (at, id) = page
            .next_cursor
            .as_ref()
            .and_then(Cursor::decode)
            .expect("a next page has a cursor");
        assert_eq!(
            (at, id),
            (now, second.to_string()),
            "bug: the cursor does not name the page's last post at full precision"
        );

        let last = page_of(vec![post(first, now)], 2);
        assert!(
            last.next_cursor.is_none() && !last.has_more,
            "bug: the last page hands out a cursor"
        );
    }

    #[test]
    fn a_row_whose_kind_or_content_the_table_should_not_hold_is_refused() {
        let now = Timestamp::now();
        let columns = |kind: &str, content: &str| PostColumns {
            id: Uuid::new_v4().to_string(),
            slug: "2026-W49".to_owned(),
            kind: kind.to_owned(),
            week: "2026-W49".to_owned(),
            content: content.to_owned(),
            published_at: now,
            published_by: None,
            created_at: now,
            email_broadcasts: None,
        };
        let stored =
            serde_json::to_string(&post(Uuid::new_v4(), now).content).expect("a post serializes");
        assert!(
            post_from_columns(columns("weekly", &stored)).is_ok(),
            "bug: a stored post does not read back"
        );
        assert!(
            post_from_columns(columns("monthly", &stored)).is_err(),
            "bug: a kind the CHECK refuses was read"
        );
        assert!(
            post_from_columns(columns("weekly", "{}")).is_err(),
            "bug: content that is not a post was read"
        );
        let mut bad_id = columns("weekly", &stored);
        bad_id.id = "not-a-uuid".to_owned();
        assert!(
            post_from_columns(bad_id).is_err(),
            "bug: an id that is not a uuid was read"
        );
    }
}
