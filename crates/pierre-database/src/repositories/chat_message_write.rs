// ABOUTME: A chat row written with the member reads it carries, their origins and the conversation's touch, in one transaction
// ABOUTME: The body behind ChatRepository's message writes and ReplyLedgerRepository::store_counted_reply, per backend

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Emit the message write for one backend type: the body behind
/// [`ChatRepository::add_message`], [`ChatRepository::add_message_about`],
/// [`ChatRepository::add_question`] and
/// [`ChatRepository::add_fenced_message_about`], and behind
/// [`ReplyLedgerRepository::store_counted_reply`], the one caller that passes
/// a `count`.
/// Invoked inside `impl_chat_repository!`, whose shell must `use` the
/// statements it names unqualified.
///
/// [`ChatRepository::add_message`]: super::chat::ChatRepository::add_message
/// [`ChatRepository::add_message_about`]: super::chat::ChatRepository::add_message_about
/// [`ChatRepository::add_question`]: super::chat::ChatRepository::add_question
/// [`ChatRepository::add_fenced_message_about`]: super::chat::ChatRepository::add_fenced_message_about
/// [`ReplyLedgerRepository::store_counted_reply`]: super::reply_ledger::ReplyLedgerRepository::store_counted_reply
macro_rules! impl_chat_message_write {
    ($ty:ty, $ids:ident, $begin:literal) => {
        impl $ty {
            /// Write the row, the members it is about and the conversation's
            /// touch in one transaction; behind `fence`, only while its run
            /// still holds the recorded turn's row. `None`, writing nothing,
            /// when it no longer does.
            ///
            /// Under a `chosen` id, a row already standing there is returned
            /// as it is and nothing is written: its reads and its touch
            /// landed with it (carnet#2136).
            ///
            /// With a `count`, the reply's ledger row lands in the same
            /// transaction: a reply is never stored uncounted, nor counted
            /// unstored (carnet#1062).
            pub(crate) async fn insert_chat_message(
                &self,
                chosen: Option<&str>,
                params: &AddMessageParams<'_>,
                carried: &CarriedReads,
                fence: Option<&$crate::repositories::resumable_turns::ReplyFence<'_>>,
                count: Option<&$crate::repositories::reply_ledger::ReplyCount>,
            ) -> AppResult<Option<$crate::repositories::reply_ledger::StoredReply>> {
                let id = chosen.map_or_else(|| Uuid::new_v4().to_string(), ToOwned::to_owned);
                let now = Timestamp::now();
                let tenant = params.tenant_id.to_string();
                // The row, the reads it carries and the conversation's touch
                // land together or not at all: a row stored without the
                // members it read would be about nobody (carnet#1422).
                let mut tx = self.pool().begin_with($begin).await.map_err(|e| {
                    AppError::database(format!("Failed to open the message write: {e}"))
                })?;

                // The fence renews the hold in this transaction, so no claim
                // can take the row between the look and the write: a run that
                // lost it stores nothing (carnet#1352).
                if let Some(fence) = fence {
                    let held =
                        sqlx::query($crate::repositories::resumable_turns::RENEW_TURN_LEASE_SQL)
                            .bind(fence.lease_until_ms)
                            .bind(fence.tenant_id.to_string())
                            .bind(fence.row_id)
                            .bind(fence.leased_by)
                            .execute(&mut *tx)
                            .await
                            .map_err(|e| {
                                AppError::database(format!(
                                    "Failed to renew the reply's turn lease: {e}"
                                ))
                            })?;
                    if held.rows_affected() == 0 {
                        // Dropping the transaction rolls it back.
                        return Ok(None);
                    }
                }

                let result = sqlx::query(ADD_MESSAGE_SQL)
                    .bind(&id)
                    .bind(params.conversation_id)
                    .bind(params.role)
                    .bind(params.content)
                    .bind(params.token_count.map(i64::from))
                    .bind(params.finish_reason)
                    .bind(now)
                    .bind(params.prompt_tokens.map(i64::from))
                    .bind(params.model)
                    .bind($ids::bind_text(params.user_id)?)
                    .bind(&tenant)
                    .bind(params.content_blocks)
                    .bind(params.transport_policy.is_first_party_only())
                    .bind(params.channel_type)
                    .bind($ids::bind_opt(params.about_user_id))
                    .bind(params.turn_attempted_write)
                    .bind(consent_sources_column(params.ai_consent_sources))
                    .bind(params.answered_by.map(|agent| agent.agent_id))
                    .bind(params.answered_by.map(|agent| agent.tenant_id.to_string()))
                    .bind(carried.unknown_origin().map(|origin| origin.id.as_str()))
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| AppError::database(format!("Failed to add message: {e}")))?;

                if result.rows_affected() == 0 {
                    // Rolled back here, so its connection is free for the read.
                    tx.rollback().await.map_err(|e| {
                        AppError::database(format!("Failed to leave the message write: {e}"))
                    })?;
                    if chosen.is_some() {
                        let stored = self
                            .message_by_id(
                                params.conversation_id,
                                params.user_id,
                                params.tenant_id,
                                &id,
                            )
                            .await?;
                        if let Some(message) = stored {
                            return Ok(Some($crate::repositories::reply_ledger::StoredReply {
                                message,
                                counted: None,
                            }));
                        }
                    }
                    return Err(AppError::not_found(
                        "Conversation not found or access denied",
                    ));
                }

                // One link row per member: the strictest of their reads, so
                // no reader the stricter read keeps out reads it (call 19),
                // with where the newest of them was first made: none when
                // this row's turn made one, the row itself (carnet#2041).
                for (read, origin) in carried.strictest_per_member() {
                    sqlx::query(RECORD_MESSAGE_MEMBER_SQL)
                        .bind(params.conversation_id)
                        .bind($ids::bind_text(params.user_id)?)
                        .bind(&tenant)
                        .bind(&id)
                        .bind($ids::bind(read.member))
                        .bind(read.way.as_str())
                        .bind($ids::bind_opt(read.group))
                        .bind($ids::bind_opt(read.coach))
                        .bind(&read.class)
                        .bind(read.tier.as_deref())
                        .bind(origin.map(|origin| origin.id.as_str()))
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| {
                            AppError::database(format!(
                                "Failed to name a member a chat row is about: {e}"
                            ))
                        })?;
                }

                // Touch the conversation and count the tokens; membership was
                // verified by the insert above.
                if let Some(tokens) = params.token_count {
                    sqlx::query(BUMP_CONVERSATION_TOKENS_SQL)
                        .bind(now)
                        .bind(i64::from(tokens))
                        .bind(params.conversation_id)
                        .bind(&tenant)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| {
                            AppError::database(format!("Failed to update conversation tokens: {e}"))
                        })?;
                } else {
                    sqlx::query(TOUCH_CONVERSATION_SQL)
                        .bind(now)
                        .bind(params.conversation_id)
                        .bind(&tenant)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| {
                            AppError::database(format!(
                                "Failed to update conversation timestamp: {e}"
                            ))
                        })?;
                }

                let counted = match count {
                    Some(count) => Self::count_reply(&mut tx, count, &id, now).await?,
                    None => None,
                };

                tx.commit()
                    .await
                    .map_err(|e| AppError::database(format!("Failed to add message: {e}")))?;

                let message = MessageRecord {
                    id,
                    conversation_id: params.conversation_id.to_owned(),
                    role: params.role.to_owned(),
                    content: params.content.to_owned(),
                    token_count: params.token_count.map(i64::from),
                    prompt_tokens: params.prompt_tokens.map(i64::from),
                    model: params.model.map(ToOwned::to_owned),
                    finish_reason: params.finish_reason.map(ToOwned::to_owned),
                    content_blocks: params.content_blocks.map(ToOwned::to_owned),
                    created_at: now.to_rfc3339(),
                    transport_policy: params.transport_policy,
                    channel_type: params.channel_type.map(ToOwned::to_owned),
                    about_user_id: params.about_user_id,
                    turn_attempted_write: params.turn_attempted_write,
                    answered_by: params.answered_by.as_ref().map(AnsweringAgent::recorded),
                    ai_consent_sources: params.ai_consent_sources.to_vec(),
                };
                Ok(Some($crate::repositories::reply_ledger::StoredReply {
                    message,
                    counted,
                }))
            }
        }
    };
}
pub(crate) use impl_chat_message_write;
