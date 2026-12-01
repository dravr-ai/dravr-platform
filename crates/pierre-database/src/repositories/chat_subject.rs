// ABOUTME: A human coach's thread bound to one athlete (carnet#1070): the row it opens, the statements, and the attempt they run in
// ABOUTME: Emitted per backend inside impl_chat_repository!, like chat_rows; one thread per coach per athlete, settled by a unique index

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::{ConversationRecord, ConversationSubject, TenantId};
use uuid::Uuid;

use super::chat::conversation_columns;

/// Which coach threads bound to one athlete a conversation list holds.
///
/// A coach's outside client (an API key, an OAuth application, an MCP
/// token) is never told the name of a member who does not share their
/// training with the coach, and such a thread is titled with that name: it is
/// left out of the list such a client reads (EFVP 2026-11-17, decision 9.4c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectThreads {
    /// Every thread, as Dravr's own apps list them.
    All,
    /// A thread bound to an athlete only while that athlete is a live member
    /// of its group who shares their training with the coach.
    SharedOnly,
}

impl SubjectThreads {
    /// Whether every thread is listed: the list statements' bound flag.
    #[must_use]
    pub const fn lists_every_subject(self) -> bool {
        matches!(self, Self::All)
    }
}

/// The thread [`ChatRepository::open_subject_conversation`] opens: a group's
/// human coach's own thread about one athlete they coach.
///
/// [`ChatRepository::open_subject_conversation`]: super::chat::ChatRepository::open_subject_conversation
#[derive(Debug, Clone, Copy)]
pub struct NewSubjectConversation<'a> {
    /// The coach, written as the `owner` participant too.
    pub user_id: &'a str,
    /// The coach's tenant, which owns the row.
    pub tenant_id: TenantId,
    /// Title a created thread starts with; a reopened one keeps its own.
    pub title: &'a str,
    /// Model a created thread runs on.
    pub model: &'a str,
    /// The agent of the group the coach opened the thread from.
    pub agent_id: &'a str,
    /// The athlete and the group that lets the coach act for them.
    pub subject: ConversationSubject,
}

/// The binding [`ChatRepository::bind_subject_conversation`] writes on a
/// coach's thread about one athlete: the thread bound to `from_group_id` now
/// is bound to `group_id` and that group's agent.
///
/// Nothing else of the thread moves: it keeps its place in the coach's list
/// and stays archived when it was. No thread is bound when the coach holds
/// none about that athlete bound to `from_group_id` in the tenant.
///
/// [`ChatRepository::bind_subject_conversation`]: super::chat::ChatRepository::bind_subject_conversation
#[derive(Debug, Clone, Copy)]
pub struct SubjectBinding<'a> {
    /// The coach who owns the thread.
    pub user_id: &'a str,
    /// The coach's tenant, which owns the row.
    pub tenant_id: TenantId,
    /// The athlete the thread is about.
    pub athlete_user_id: Uuid,
    /// The group the thread is bound to now.
    pub from_group_id: Uuid,
    /// The group to bind it to.
    pub group_id: Uuid,
    /// That group's agent.
    pub agent_id: Option<&'a str>,
}

/// What [`ChatRepository::open_subject_conversation`] did.
///
/// [`ChatRepository::open_subject_conversation`]: super::chat::ChatRepository::open_subject_conversation
#[derive(Debug, Clone)]
pub struct OpenedSubjectThread {
    /// The thread, as it stands now: active, and bound to the group and agent
    /// it was opened with.
    pub conversation: ConversationRecord,
    /// Whether this call created it rather than reopening the one the coach
    /// already had about this athlete.
    pub created: bool,
}

/// A coach's thread about one athlete, in a tenant. `$1` is the tenant, `$2`
/// the coach, `$3` the athlete.
pub(crate) const SUBJECT_CONVERSATION_SQL: &str = concat!(
    "SELECT ",
    conversation_columns!(),
    " FROM chat_conversations c \
     WHERE c.tenant_id = $1 AND c.user_id = $2 AND c.subject_user_id = $3"
);

/// Reopen a coach's thread about one athlete: active again, and bound to the
/// group the coach opened it from and that group's agent. `$1` is the group,
/// `$2` the agent, `$3` the tenant, `$4` the coach, `$5` the athlete, `$6`
/// the instant of the open.
///
/// The thread is touched at `$6`, live or archived, so the list — newest
/// `updated_at` first — draws it at the top, where the coach looks for what
/// they just opened, rather than where it sat when it went quiet.
pub(crate) const REOPEN_SUBJECT_CONVERSATION_SQL: &str = r"
    UPDATE chat_conversations
    SET updated_at = $6, archived_at = NULL, subject_group_id = $1, agent_id = $2
    WHERE tenant_id = $3 AND user_id = $4 AND subject_user_id = $5";

/// Bind a coach's thread about one athlete to a group and that group's agent,
/// and touch nothing else: it keeps its place in the coach's list, and stays
/// archived when it was. `$1` is the group, `$2` the agent, `$3` the tenant,
/// `$4` the coach, `$5` the athlete, `$6` the group it is bound to now, so a
/// thread its coach opened from another group meanwhile stays as they bound
/// it.
pub(crate) const BIND_SUBJECT_CONVERSATION_SQL: &str = r"
    UPDATE chat_conversations
    SET subject_group_id = $1, agent_id = $2
    WHERE tenant_id = $3 AND user_id = $4 AND subject_user_id = $5
      AND subject_group_id = $6";

/// Insert a coach's thread about one athlete. It is bound to no room and is
/// not the coach's personal thread, which is what keeps the row inside the
/// invariant `PostgreSQL` checks and `SQLite` does not.
pub(crate) const CREATE_SUBJECT_CONVERSATION_SQL: &str = r"
    INSERT INTO chat_conversations
        (id, user_id, tenant_id, title, model, agent_id, subject_user_id, subject_group_id,
         total_tokens, created_at, updated_at)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, $9, $9)";

/// Emit `open_subject_once` on one backend's repository type, with its uuid
/// codec and the statement its transaction opens with.
///
/// Invoked from inside [`impl_chat_repository!`](super::chat_backend::impl_chat_repository),
/// which names its helpers and types unqualified, so the invoking shell must
/// `use` every one of them.
macro_rules! impl_chat_subject_open {
    ($ty:ty, $ids:ident, $begin:literal) => {
        impl $ty {
            /// One attempt at
            /// [`ChatRepository::open_subject_conversation`], in one
            /// transaction: reopen the coach's thread about the athlete, or
            /// create it with its owner row. `None` when a racing open
            /// created it between this attempt's reopen and its insert — the
            /// unique index refused the second row — so the caller tries once
            /// more and reopens the winner.
            async fn open_subject_once(
                &self,
                new: &NewSubjectConversation<'_>,
            ) -> AppResult<Option<OpenedSubjectThread>> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to open the athlete's thread: {e}"))
                };
                let refused = |e: sqlx::Error| {
                    agent_reference_error("open the athlete's thread", new.agent_id, &e)
                };
                let tenant = new.tenant_id.to_string();
                let user = $ids::bind_text(new.user_id)?;
                let athlete = $ids::bind(new.subject.athlete_user_id);
                let group = $ids::bind(new.subject.group_id);
                let mut tx = self.pool().begin_with($begin).await.map_err(failed)?;
                let now = Timestamp::now();

                let reopened = sqlx::query(REOPEN_SUBJECT_CONVERSATION_SQL)
                    .bind(&group)
                    .bind(new.agent_id)
                    .bind(&tenant)
                    .bind(&user)
                    .bind(&athlete)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(refused)?
                    .rows_affected()
                    > 0;
                if !reopened {
                    let id = Uuid::new_v4().to_string();
                    let inserted = sqlx::query(CREATE_SUBJECT_CONVERSATION_SQL)
                        .bind(&id)
                        .bind(&user)
                        .bind(&tenant)
                        .bind(new.title)
                        .bind(new.model)
                        .bind(new.agent_id)
                        .bind(&athlete)
                        .bind(&group)
                        .bind(now)
                        .execute(&mut *tx)
                        .await;
                    match inserted {
                        Ok(_) => {}
                        // Dropping the transaction rolls it back.
                        Err(e)
                            if e.as_database_error()
                                .is_some_and(|db| db.is_unique_violation()) =>
                        {
                            return Ok(None);
                        }
                        Err(e) => return Err(refused(e)),
                    }
                    sqlx::query(CREATE_OWNER_PARTICIPANT_SQL)
                        .bind(&id)
                        .bind(&user)
                        .bind(&tenant)
                        .bind(ParticipantRole::Owner.as_str())
                        .bind(now)
                        .execute(&mut *tx)
                        .await
                        .map_err(failed)?;
                }

                let row = sqlx::query(SUBJECT_CONVERSATION_SQL)
                    .bind(&tenant)
                    .bind(&user)
                    .bind(&athlete)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(failed)?;
                let conversation = conversation_from_row(&row)?;
                tx.commit().await.map_err(failed)?;
                Ok(Some(OpenedSubjectThread {
                    conversation,
                    created: !reopened,
                }))
            }

            /// [`ChatRepository::subject_conversation`]: the coach's thread
            /// about the athlete as it stands, read and nothing more.
            async fn find_subject(
                &self,
                user_id: &str,
                tenant_id: TenantId,
                athlete: Uuid,
            ) -> AppResult<Option<ConversationRecord>> {
                let row = sqlx::query(SUBJECT_CONVERSATION_SQL)
                    .bind(tenant_id.to_string())
                    .bind($ids::bind_text(user_id)?)
                    .bind($ids::bind(athlete))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read the athlete's thread: {e}"))
                    })?;
                row.as_ref().map(conversation_from_row).transpose()
            }

            /// [`ChatRepository::bind_subject_conversation`]: the group and
            /// agent of the coach's thread about the athlete, and no other
            /// column.
            async fn bind_subject(&self, binding: &SubjectBinding<'_>) -> AppResult<bool> {
                let bound = sqlx::query(BIND_SUBJECT_CONVERSATION_SQL)
                    .bind($ids::bind(binding.group_id))
                    .bind(binding.agent_id)
                    .bind(binding.tenant_id.to_string())
                    .bind($ids::bind_text(binding.user_id)?)
                    .bind($ids::bind(binding.athlete_user_id))
                    .bind($ids::bind(binding.from_group_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        binding.agent_id.map_or_else(
                            || {
                                AppError::database(format!(
                                    "Failed to bind the athlete's thread: {e}"
                                ))
                            },
                            |agent| agent_reference_error("bind the athlete's thread", agent, &e),
                        )
                    })?;
                Ok(bound.rows_affected() > 0)
            }
        }
    };
}
pub(crate) use impl_chat_subject_open;
