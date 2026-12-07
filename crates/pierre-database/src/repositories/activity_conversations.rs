// ABOUTME: ActivityConversationRepository trait plus the one shared implementation both backends emit
// ABOUTME: The thread an activity's view opened, per (tenant, user, provider, activity), only ever the owner's own conversation
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Activity conversations.
//!
//! An activity's view carries a chat about the activity: its first question
//! opens a conversation, and every later one — on the same visit, a return,
//! another device — belongs in that thread. The link is kept in
//! `activity_conversations`, keyed by the provider key the cached activity is
//! stored under, like `activity_route_tracks`.
//!
//! Both statements reach the conversation through its owner: a link is
//! written only when the conversation is the caller's own, in the caller's
//! tenant, and read back only while it still is. A conversation deleted takes
//! its link along (`ON DELETE CASCADE`); a link whose conversation changed
//! hands would read as none.
//!
//! Writing a link also marks the conversation itself (carnet#769): it was
//! opened from an activity (`opened_from_activity`), and, when the activity
//! is first-party-only, it is held to those terms (`first_party_only`). The
//! marks are never cleared, so every way a link goes — the activity erased,
//! replaced, unlinked, re-targeted, or its provider's data purged — leaves
//! the thread what it was: never read more widely than when it was opened,
//! never adopted as the athlete's personal thread.
//!
//! Every reader takes the stricter of the marks and the live links
//! (`first_party_only_thread!`, `opened_from_activity_thread!`): the
//! marks keep a thread strict once its link is gone, and a link keeps it
//! strict when its writer left no mark — a writer that predates the marks
//! (one still serving while a rollout migrates the schema) writes the link
//! alone. So every path that removes or re-targets a link first raises the
//! marks of the conversation it holds from the link itself, in the same
//! transaction (`raise_marks_from_links!`): an unmarked link's thread stays
//! what it was once that link is gone.
//!
//! `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
//! Postgres. The link's own id columns are `TEXT` on both engines;
//! `chat_conversations.user_id` is `uuid` on Postgres, so it is compared as
//! text.

use async_trait::async_trait;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_core::transport::TransportPolicy;
use uuid::Uuid;

/// Persistence for the thread each activity's view opened.
#[async_trait]
pub trait ActivityConversationRepository: Send + Sync {
    /// The conversation linked to one activity, or `None` when none is linked
    /// or the linked one is no longer the caller's own.
    ///
    /// # Errors
    /// Returns a database error when the read fails.
    async fn get_activity_conversation(
        &self,
        tenant_id: &TenantId,
        user_id: Uuid,
        provider: &str,
        activity_id: &str,
    ) -> AppResult<Option<String>>;

    /// Link `conversation_id` to one activity, replacing any earlier link.
    ///
    /// `transport_policy` is the activity's terms: the thread is about it
    /// throughout, so a first-party-only activity keeps the whole thread off
    /// external readers (carnet#769). The conversation is marked opened from
    /// an activity, and first-party-only when the terms are, in the same
    /// transaction; a later link never lowers either mark.
    ///
    /// Returns `false`, writing nothing, when the conversation is not one the
    /// caller owns in this tenant.
    ///
    /// # Errors
    /// Returns a database error when the write fails.
    async fn link_activity_conversation(
        &self,
        tenant_id: &TenantId,
        user_id: Uuid,
        provider: &str,
        activity_id: &str,
        conversation_id: &str,
        transport_policy: TransportPolicy,
    ) -> AppResult<bool>;

    /// The terms a conversation of `tenant_id` is held to.
    ///
    /// First-party-only once any first-party-only activity's link was written
    /// to it, whatever became of that link since, or while one is live,
    /// whether or not its writer marked the conversation; and
    /// [`TransportPolicy::AnyTransport`] otherwise, a conversation not found
    /// included.
    ///
    /// A thread opened from an activity is derived from it, title and all, so
    /// a reader holds it to that provider's terms (carnet#769).
    ///
    /// # Errors
    /// Returns a database error when the read fails.
    async fn conversation_transport_policy(
        &self,
        tenant_id: &TenantId,
        conversation_id: &str,
    ) -> AppResult<TransportPolicy>;

    /// Remove one activity's link; the conversation itself stays, with its
    /// marks first raised from the link, in the same transaction.
    ///
    /// # Errors
    /// Returns a database error when the write fails.
    async fn unlink_activity_conversation(
        &self,
        tenant_id: &TenantId,
        user_id: Uuid,
        provider: &str,
        activity_id: &str,
    ) -> AppResult<()>;
}

/// Whether conversation `$c` (an alias, or the unaliased table name) is held
/// to a first-party-only activity's terms: its own mark, or any live link of
/// its owner's in its tenant that is first-party-only. Either one holds it;
/// neither alone is trusted to be there.
macro_rules! first_party_only_thread {
    ($c:literal) => {
        concat!(
            "(",
            $c,
            ".first_party_only = TRUE OR EXISTS (SELECT 1 FROM activity_conversations l \
             WHERE l.conversation_id = ",
            $c,
            ".id AND l.tenant_id = ",
            $c,
            ".tenant_id AND l.user_id = CAST(",
            $c,
            ".user_id AS TEXT) AND l.first_party_only = TRUE))"
        )
    };
}
pub(crate) use first_party_only_thread;

/// Whether conversation `$c` (an alias, or the unaliased table name) was
/// opened from an activity's view: its own mark, or any live link of its
/// owner's in its tenant. Either one holds it; neither alone is trusted to be
/// there.
macro_rules! opened_from_activity_thread {
    ($c:literal) => {
        concat!(
            "(",
            $c,
            ".opened_from_activity = TRUE OR EXISTS (SELECT 1 FROM activity_conversations l \
             WHERE l.conversation_id = ",
            $c,
            ".id AND l.tenant_id = ",
            $c,
            ".tenant_id AND l.user_id = CAST(",
            $c,
            ".user_id AS TEXT)))"
        )
    };
}
pub(crate) use opened_from_activity_thread;

/// Mark conversation `$1` opened from an activity, when it is `$3`'s own.
///
/// The conversation must be in tenant `$2`, and it is marked first-party-only
/// too when `$4` is. A mark once set stays: an any-transport link never
/// lowers a first-party-only one.
pub(crate) const MARK_ACTIVITY_CONVERSATION_SQL: &str = r"
    UPDATE chat_conversations
    SET opened_from_activity = TRUE,
        first_party_only = CASE WHEN $4 THEN $4 ELSE first_party_only END
    WHERE id = $1 AND tenant_id = $2 AND CAST(user_id AS TEXT) = $3";

/// The links of `activity_conversations l` that belong to conversation
/// `chat_conversations`: its own id, owner and tenant.
macro_rules! link_of_conversation {
    () => {
        "l.conversation_id = chat_conversations.id \
         AND l.tenant_id = chat_conversations.tenant_id \
         AND l.user_id = CAST(chat_conversations.user_id AS TEXT)"
    };
}

/// Raise the marks of every conversation that a link of
/// `activity_conversations l` in `$scope` holds, from those links: opened
/// from an activity always, and first-party-only when any of them is.
///
/// Run in the transaction that removes or re-targets those links, before it
/// does: a link written by a revision that predates the marks (a rollout's
/// overlap, a rollback) left its conversation unmarked, and holds the thread
/// only while it lives (`first_party_only_thread!`,
/// `opened_from_activity_thread!`). A mark is never lowered.
macro_rules! raise_marks_from_links {
    ($scope:literal) => {
        concat!(
            "UPDATE chat_conversations SET opened_from_activity = TRUE, \
             first_party_only = CASE WHEN EXISTS (SELECT 1 FROM activity_conversations l WHERE ",
            link_of_conversation!(),
            " AND ",
            $scope,
            " AND l.first_party_only = TRUE) THEN TRUE ELSE first_party_only END \
             WHERE EXISTS (SELECT 1 FROM activity_conversations l WHERE ",
            link_of_conversation!(),
            " AND ",
            $scope,
            ")"
        )
    };
}

/// Raise the marks of the conversation one activity's link holds, before
/// that link goes or is re-targeted (`raise_marks_from_links!`). Binds `$1`
/// user id, `$2` tenant id, `$3` provider and `$4` the activity's id.
pub(crate) const RAISE_ACTIVITY_LINK_MARKS_SQL: &str = raise_marks_from_links!(
    "l.user_id = $1 AND l.tenant_id = $2 AND l.provider = $3 AND l.activity_id = $4 \
     AND chat_conversations.tenant_id = $2"
);

/// Raise the marks of every conversation one user's links of one provider
/// hold, before a purge of that provider's data takes them
/// (`raise_marks_from_links!`). Binds `$1` user id, `$2` tenant id and `$3`
/// provider.
pub(crate) const RAISE_USER_LINK_MARKS_SQL: &str = raise_marks_from_links!(
    "l.user_id = $1 AND l.tenant_id = $2 AND l.provider = $3 \
     AND chat_conversations.tenant_id = $2"
);

/// Raise the marks of every conversation a provider's links hold, across
/// every user and tenant, before the whole-provider purge takes them
/// (`raise_marks_from_links!`). Binds `$1` provider.
///
/// ISOLATION EXEMPTION: no `tenant_id` or `user_id` filter, on purpose, as
/// for the whole-provider purge it runs inside (`PROVIDER_PURGE_SQL`), which
/// only the audited super-admin route reaches. Each conversation is raised
/// from its own owner's links in its own tenant only (`link_of_conversation!`).
pub(crate) const RAISE_PROVIDER_LINK_MARKS_SQL: &str = raise_marks_from_links!("l.provider = $1");

/// Raise the marks of every conversation an account's links hold, in every
/// tenant, before an account reset wipes those links
/// (`raise_marks_from_links!`): a thread the account shared with someone
/// else outlives the reset. Binds `$1` the account's id as text.
///
/// ISOLATION EXEMPTION: no `tenant_id` filter, on purpose, as for the reset's
/// own wipe (`account_reset`), which reaches the account's rows in every
/// tenant. Each conversation is raised from its own owner's links in its own
/// tenant only (`link_of_conversation!`).
pub(crate) const RAISE_ACCOUNT_LINK_MARKS_SQL: &str = raise_marks_from_links!("l.user_id = $1");

/// Raise, on `$tx`, the marks of the conversations the conversation links
/// about to be deleted hold, from those links: `$statement` is one of
/// this module's `RAISE_*_LINK_MARKS_SQL`, bound with `$bind`s
/// in its order. Run right before every statement on [`LINKS_TABLE`] that
/// deletes links: a link written by a revision that
/// predates the marks holds its thread only while it lives.
macro_rules! raise_link_marks {
    ($tx:expr, $statement:expr, $($bind:expr),+ $(,)?) => {
        sqlx::query($statement)
            $(.bind($bind))+
            .execute(&mut *$tx)
            .await
            .map_err(|e| $crate::repositories::activity_conversations::link_marks_error(&e))
    };
}

/// The error of a failed [`raise_link_marks!`] statement.
pub(crate) fn link_marks_error(e: &sqlx::Error) -> AppError {
    AppError::database(format!(
        "Failed to keep the marks of the conversation links about to go: {e}"
    ))
}
pub(crate) use raise_link_marks;

/// The table whose deleted rows are conversation links: each statement on it
/// runs after one of the `RAISE_*_LINK_MARKS_SQL`, in the same transaction.
pub(crate) const LINKS_TABLE: &str = "activity_conversations";

/// Link a conversation to an activity when, and only when, the conversation
/// is `$2`'s own in tenant `$1`: the `SELECT` yields no row otherwise, so
/// nothing is written.
///
/// A link already held by the activity is re-targeted, so the conversation it
/// held first has its marks raised from it
/// ([`RAISE_ACTIVITY_LINK_MARKS_SQL`]), in the same transaction.
pub(crate) const LINK_ACTIVITY_CONVERSATION_SQL: &str = r"
    INSERT INTO activity_conversations (
        tenant_id, user_id, provider, activity_id, conversation_id, created_at,
        first_party_only
    )
    SELECT $1, $2, $3, $4, c.id, $6, $7
    FROM chat_conversations c
    WHERE c.id = $5 AND c.tenant_id = $1 AND CAST(c.user_id AS TEXT) = $2
    ON CONFLICT (tenant_id, user_id, provider, activity_id) DO UPDATE SET
        conversation_id = EXCLUDED.conversation_id,
        created_at = EXCLUDED.created_at,
        first_party_only = EXCLUDED.first_party_only";

/// The linked conversation, joined back to its owner and tenant.
pub(crate) const GET_ACTIVITY_CONVERSATION_SQL: &str = r"
    SELECT l.conversation_id
    FROM activity_conversations l
    JOIN chat_conversations c
      ON c.id = l.conversation_id
     AND c.tenant_id = l.tenant_id
     AND CAST(c.user_id AS TEXT) = l.user_id
    WHERE l.tenant_id = $1 AND l.user_id = $2 AND l.provider = $3 AND l.activity_id = $4";

/// A row when, and only when, conversation `$2` in tenant `$1` is held to a
/// first-party-only activity's terms (`first_party_only_thread!`).
pub(crate) const CONVERSATION_FIRST_PARTY_ONLY_SQL: &str = concat!(
    "SELECT 1 AS held FROM chat_conversations c WHERE c.tenant_id = $1 AND c.id = $2 AND ",
    first_party_only_thread!("c"),
);

/// Remove one activity's link.
pub(crate) const UNLINK_ACTIVITY_CONVERSATION_SQL: &str = r"
    DELETE FROM activity_conversations
    WHERE tenant_id = $1 AND user_id = $2 AND provider = $3 AND activity_id = $4";

/// Emit the whole [`ActivityConversationRepository`] implementation for one
/// backend type. The body is written once here; each backend's shell invokes
/// it with its own type, and sqlx resolves the driver from `self.pool()` per
/// expansion. The body names its consts and types unqualified, so the
/// invoking shell must `use` every one of them.
macro_rules! impl_activity_conversation_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl ActivityConversationRepository for $ty {
            async fn get_activity_conversation(
                &self,
                tenant_id: &TenantId,
                user_id: Uuid,
                provider: &str,
                activity_id: &str,
            ) -> AppResult<Option<String>> {
                let row = sqlx::query(GET_ACTIVITY_CONVERSATION_SQL)
                    .bind(tenant_id.to_string())
                    .bind(user_id.to_string())
                    .bind(provider)
                    .bind(activity_id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| AppError::database(format!("get_activity_conversation: {e}")))?;
                row.map(|row| {
                    row.try_get::<String, _>("conversation_id")
                        .map_err(|e| AppError::database(format!("activity conversation id: {e}")))
                })
                .transpose()
            }

            async fn link_activity_conversation(
                &self,
                tenant_id: &TenantId,
                user_id: Uuid,
                provider: &str,
                activity_id: &str,
                conversation_id: &str,
                transport_policy: TransportPolicy,
            ) -> AppResult<bool> {
                let mut tx = self.pool().begin().await.map_err(|e| {
                    AppError::database(format!("link_activity_conversation begin: {e}"))
                })?;
                let marked = sqlx::query(MARK_ACTIVITY_CONVERSATION_SQL)
                    .bind(conversation_id)
                    .bind(tenant_id.to_string())
                    .bind(user_id.to_string())
                    .bind(transport_policy.is_first_party_only())
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("link_activity_conversation mark: {e}"))
                    })?;
                if marked.rows_affected() == 0 {
                    return Ok(false);
                }
                // A link the activity already holds is re-targeted below: the
                // conversation it held keeps what that link held it to.
                sqlx::query(
                    $crate::repositories::activity_conversations::RAISE_ACTIVITY_LINK_MARKS_SQL,
                )
                .bind(user_id.to_string())
                .bind(tenant_id.to_string())
                .bind(provider)
                .bind(activity_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    AppError::database(format!(
                        "link_activity_conversation raise the re-targeted link's marks: {e}"
                    ))
                })?;
                let written = sqlx::query(LINK_ACTIVITY_CONVERSATION_SQL)
                    .bind(tenant_id.to_string())
                    .bind(user_id.to_string())
                    .bind(provider)
                    .bind(activity_id)
                    .bind(conversation_id)
                    .bind(Timestamp::now())
                    .bind(transport_policy.is_first_party_only())
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| AppError::database(format!("link_activity_conversation: {e}")))?;
                if written.rows_affected() == 0 {
                    return Ok(false);
                }
                tx.commit().await.map_err(|e| {
                    AppError::database(format!("link_activity_conversation commit: {e}"))
                })?;
                Ok(true)
            }

            async fn conversation_transport_policy(
                &self,
                tenant_id: &TenantId,
                conversation_id: &str,
            ) -> AppResult<TransportPolicy> {
                let row = sqlx::query(CONVERSATION_FIRST_PARTY_ONLY_SQL)
                    .bind(tenant_id.to_string())
                    .bind(conversation_id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("conversation_transport_policy: {e}"))
                    })?;
                Ok(TransportPolicy::from_first_party_only(row.is_some()))
            }

            async fn unlink_activity_conversation(
                &self,
                tenant_id: &TenantId,
                user_id: Uuid,
                provider: &str,
                activity_id: &str,
            ) -> AppResult<()> {
                let mut tx = self.pool().begin().await.map_err(|e| {
                    AppError::database(format!("unlink_activity_conversation begin: {e}"))
                })?;
                sqlx::query(
                    $crate::repositories::activity_conversations::RAISE_ACTIVITY_LINK_MARKS_SQL,
                )
                .bind(user_id.to_string())
                .bind(tenant_id.to_string())
                .bind(provider)
                .bind(activity_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    AppError::database(format!("unlink_activity_conversation marks: {e}"))
                })?;
                sqlx::query(UNLINK_ACTIVITY_CONVERSATION_SQL)
                    .bind(tenant_id.to_string())
                    .bind(user_id.to_string())
                    .bind(provider)
                    .bind(activity_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("unlink_activity_conversation: {e}"))
                    })?;
                tx.commit().await.map_err(|e| {
                    AppError::database(format!("unlink_activity_conversation commit: {e}"))
                })?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_activity_conversation_repository;
