// ABOUTME: A participant's read marker moved on the chat repository: up to a message, up to a room entry, and the coach's unread rooms
// ABOUTME: Emitted per backend inside impl_chat_repository!, whose ChatRepository impl delegates the three methods here

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Emit the read-marker moves and the coach's unread rooms for one backend
/// type: the bodies behind
/// [`ChatRepository::mark_conversation_read`],
/// [`ChatRepository::mark_conversation_read_to_entry`] and
/// [`ChatRepository::list_unread_athlete_rooms`] (carnet#1988). Invoked
/// inside `impl_chat_repository!`, whose shell must `use` `READ_TARGET_SQL`,
/// `ADVANCE_READ_MARKER_SQL` and the column helpers this body names
/// unqualified.
///
/// [`ChatRepository::mark_conversation_read`]: super::chat::ChatRepository::mark_conversation_read
/// [`ChatRepository::mark_conversation_read_to_entry`]: super::chat::ChatRepository::mark_conversation_read_to_entry
/// [`ChatRepository::list_unread_athlete_rooms`]: super::chat::ChatRepository::list_unread_athlete_rooms
macro_rules! impl_chat_read_marker {
    ($ty:ty, $row:ty, $ids:ident) => {
        impl $ty {
            /// Advance the caller's marker up to a message of the conversation,
            /// or its newest `user`/`assistant` row when none is named.
            async fn read_up_to_message(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                up_to_message_id: Option<&str>,
            ) -> AppResult<bool> {
                let user = $ids::bind_text(user_id)?;
                let tenant = tenant_id.to_string();
                let row = sqlx::query(READ_TARGET_SQL)
                    .bind(conversation_id)
                    .bind(&user)
                    .bind(&tenant)
                    .bind(up_to_message_id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to resolve read marker: {e}"))
                    })?;
                // No row: not a participant. A row with no target: either a
                // named message that is not in this conversation (refused), or
                // nothing written yet (nothing to mark, and nothing wrong).
                match Self::read_target(row.as_ref())? {
                    None => Ok(false),
                    Some(None) => Ok(up_to_message_id.is_none()),
                    Some(Some(target)) => {
                        self.advance_read_marker(conversation_id, user_id, &tenant, target)
                            .await
                    }
                }
            }

            /// Advance the caller's marker up to an entry of the conversation's
            /// own room.
            async fn read_up_to_entry(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant_id: TenantId,
                entry_id: Uuid,
            ) -> AppResult<bool> {
                let user = $ids::bind_text(user_id)?;
                let tenant = tenant_id.to_string();
                let row =
                    sqlx::query($crate::repositories::chat::read_marker_sql::READ_ENTRY_TARGET_SQL)
                        .bind(conversation_id)
                        .bind(&user)
                        .bind(&tenant)
                        .bind($ids::bind(entry_id))
                        .fetch_optional(self.pool())
                        .await
                        .map_err(|e| {
                            AppError::database(format!("Failed to resolve a room read marker: {e}"))
                        })?;
                // No row: not a participant. No target: the entry is not one
                // of this conversation's room, refused like a foreign message.
                match Self::read_target(row.as_ref())? {
                    Some(Some(target)) => {
                        self.advance_read_marker(conversation_id, user_id, &tenant, target)
                            .await
                    }
                    None | Some(None) => Ok(false),
                }
            }

            /// The target a read-target statement resolved: `None` when it
            /// returned no row (the caller is not a participant).
            fn read_target(row: Option<&$row>) -> AppResult<Option<Option<Timestamp>>> {
                row.map(|row| {
                    row.try_get("target")
                        .map_err(|e| chat_column_error("target", &e))
                })
                .transpose()
            }

            /// Move the participant's marker to `target`, never backwards.
            async fn advance_read_marker(
                &self,
                conversation_id: &str,
                user_id: &str,
                tenant: &str,
                target: Timestamp,
            ) -> AppResult<bool> {
                sqlx::query(ADVANCE_READ_MARKER_SQL)
                    .bind(conversation_id)
                    .bind($ids::bind_text(user_id)?)
                    .bind(tenant)
                    .bind(target)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to advance read marker: {e}"))
                    })?;
                Ok(true)
            }

            /// The rooms of `rooms` with words of their athlete `coach` has
            /// not read, the newest first.
            async fn unread_athlete_rooms(
                &self,
                coach: Uuid,
                rooms: &[$crate::repositories::chat::AthleteRoom],
                readable: &[String],
            ) -> AppResult<Vec<$crate::repositories::chat::AthleteRoom>> {
                if rooms.is_empty() {
                    return Ok(Vec::new());
                }
                let sql = $crate::repositories::group_transcript::unread_room_athletes_sql(
                    rooms.len(),
                    readable.len(),
                );
                let mut query =
                    sqlx::query(sqlx::AssertSqlSafe(sql.as_str())).bind($ids::bind(coach));
                for room in rooms {
                    query = query
                        .bind($ids::bind(room.group_id))
                        .bind($ids::bind(room.athlete_id));
                }
                for key in readable {
                    query = query.bind(key);
                }
                let rows = query.fetch_all(self.pool()).await.map_err(|e| {
                    AppError::database(format!("Failed to read the coach's unread rooms: {e}"))
                })?;
                rows.iter()
                    .map(
                        |row| -> AppResult<$crate::repositories::chat::AthleteRoom> {
                            Ok($crate::repositories::chat::AthleteRoom {
                                group_id: $ids::read(row, "group_id")?,
                                athlete_id: $ids::read(row, "athlete")?,
                            })
                        },
                    )
                    .collect()
            }
        }
    };
}
pub(crate) use impl_chat_read_marker;
