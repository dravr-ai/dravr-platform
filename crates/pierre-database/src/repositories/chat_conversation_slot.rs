// ABOUTME: The conversation-slot decision and the conversation insert, emitted per backend inside impl_chat_repository!
// ABOUTME: One transaction under the owner slot lock counts a user's active conversations before a slot is taken
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Emit the slot transaction and the conversation insert for one backend
/// type: the helpers behind every [`ChatRepository`] method that can take one
/// of a user's `max_active_conversations` slots. Invoked inside
/// `impl_chat_repository!`, whose shell must `use` the statements, the row
/// type and the id codec it names unqualified.
///
/// [`ChatRepository`]: super::chat::ChatRepository
macro_rules! impl_chat_conversation_slot {
    ($ty:ty, $row:ty, $ids:ident, $lock:literal, $begin:literal) => {
        impl $ty {
            /// Open the transaction every decision that can take one of a
            /// user's `max_active_conversations` slots runs in.
            ///
            /// Begins with `$begin` — `BEGIN IMMEDIATE` on `SQLite`, so the
            /// write lock is taken before the count is read and a concurrent
            /// decision waits instead of failing its commit with a snapshot
            /// conflict. With a cap, takes the owner slot lock and counts the
            /// owner's active conversations under it. Returns the transaction
            /// and, when the owner is already at the cap, that count: the
            /// caller then returns without writing, and dropping the
            /// transaction rolls it back.
            async fn open_slot_transaction(
                &self,
                user_id: &str,
                tenant: &str,
                cap: Option<i64>,
            ) -> AppResult<(
                sqlx::Transaction<'static, <$row as sqlx::Row>::Database>,
                Option<i64>,
            )> {
                let failed = |e: sqlx::Error| {
                    AppError::database(format!("Failed to decide a conversation slot: {e}"))
                };
                let mut tx = self.pool().begin_with($begin).await.map_err(failed)?;
                let Some(cap) = cap else {
                    return Ok((tx, None));
                };
                Self::lock_owner_slot(&mut tx, user_id).await?;
                let current = Self::count_owned_active(&mut tx, user_id, tenant).await?;
                Ok((tx, (current >= cap).then_some(current)))
            }

            /// Take the owner slot lock in `tx`: every decision about one of
            /// `user_id`'s slots, or about whether they already hold a room,
            /// waits here for the one before it to commit.
            async fn lock_owner_slot(
                tx: &mut sqlx::Transaction<'static, <$row as sqlx::Row>::Database>,
                user_id: &str,
            ) -> AppResult<()> {
                sqlx::query(owner_slot_lock_sql!($lock))
                    .bind($ids::bind_text(user_id)?)
                    .execute(&mut **tx)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to decide a conversation slot: {e}"))
                    })?;
                Ok(())
            }

            /// The active conversations `user_id` owns in `tenant`, read in
            /// `tx` under the owner slot lock.
            async fn count_owned_active(
                tx: &mut sqlx::Transaction<'static, <$row as sqlx::Row>::Database>,
                user_id: &str,
                tenant: &str,
            ) -> AppResult<i64> {
                sqlx::query_scalar(COUNT_CONVERSATIONS_SQL)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to decide a conversation slot: {e}"))
                    })
            }

            /// Insert `new` and its owner participant in `tx`, and commit.
            async fn insert_conversation(
                mut tx: sqlx::Transaction<'static, <$row as sqlx::Row>::Database>,
                new: &NewConversation<'_>,
            ) -> AppResult<ConversationRecord> {
                let id = new
                    .id
                    .map_or_else(|| Uuid::new_v4().to_string(), ToOwned::to_owned);
                let now = Timestamp::now();
                let user = $ids::bind_text(new.user_id)?;
                let group = $ids::bind_text_opt(new.group_id)?;
                let tenant = new.tenant_id.to_string();

                sqlx::query(CREATE_CONVERSATION_SQL)
                    .bind(&id)
                    .bind(&user)
                    .bind(&tenant)
                    .bind(new.title)
                    .bind(new.model)
                    .bind(new.agent_id)
                    .bind(group)
                    .bind(now)
                    .bind(new.plan_thread)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        new.agent_id.map_or_else(
                            || AppError::database(format!("Failed to create conversation: {e}")),
                            |agent| agent_reference_error("create conversation", agent, &e),
                        )
                    })?;

                sqlx::query(CREATE_OWNER_PARTICIPANT_SQL)
                    .bind(&id)
                    .bind(&user)
                    .bind(&tenant)
                    .bind(ParticipantRole::Owner.as_str())
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to add conversation owner: {e}"))
                    })?;

                tx.commit().await.map_err(|e| {
                    AppError::database(format!("Failed to create conversation: {e}"))
                })?;

                Ok(ConversationRecord {
                    id,
                    user_id: new.user_id.to_owned(),
                    tenant_id: tenant,
                    title: new.title.to_owned(),
                    model: new.model.to_owned(),
                    agent_id: new.agent_id.map(ToOwned::to_owned),
                    session_id: None,
                    total_tokens: 0,
                    created_at: now.to_rfc3339(),
                    updated_at: now.to_rfc3339(),
                    group_id: new.group_id.map(ToOwned::to_owned),
                    // The INSERT above does not name the column, so the stored
                    // value is the schema default. Callers that mean another
                    // channel stamp it afterwards through `set_conversation_channel`.
                    channel_type: CHANNEL_TYPE_WEB.to_owned(),
                    onboarding_state: None,
                    archived_at: None,
                    // Designated afterwards, by the personal-thread resolver.
                    personal: false,
                    // A thread about one athlete is opened only by
                    // `open_subject_conversation`.
                    subject_user_id: None,
                    subject_group_id: None,
                })
            }
        }
    };
}
pub(crate) use impl_chat_conversation_slot;
