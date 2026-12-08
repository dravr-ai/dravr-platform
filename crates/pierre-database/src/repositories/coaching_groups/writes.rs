// ABOUTME: The coaching-group writes that name the group's agent, emitted per backend: insert and update
// ABOUTME: An update that changes the agent moves the group's conversations with it; an agent deleted or out of the chooser's reach reads as not found, a coach-facing one is refused

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

/// Emit the inherent methods behind `create_group`, `create_group_if_absent`
/// and `update_group` on one backend's repository type.
///
/// Invoked by each backend shell beside
/// [`impl_coaching_group_repository`](super::impl_coaching_group_repository),
/// which names its consts, helpers and types unqualified, so the invoking
/// shell must `use` every one of them.
macro_rules! impl_group_writes {
    ($ty:ty, $ids:ident) => {
        impl $ty {
            /// Insert `group` under its own id with `sql` ([`INSERT_GROUP_SQL`]
            /// or [`INSERT_GROUP_IF_ABSENT_SQL`]): how many rows it wrote.
            /// A group on an agent that became coach-facing, or that its owner
            /// can no longer read, since the caller's check is not inserted.
            async fn insert_group(
                &self,
                sql: &'static str,
                tenant_id: TenantId,
                group: &CoachingGroup,
            ) -> AppResult<u64> {
                let failed = |e: &sqlx::Error| agent_write_error("create group", e);
                let mut tx = self.pool().begin().await.map_err(|e| failed(&e))?;
                let inserted = sqlx::query(sql)
                    .bind($ids::bind(group.id))
                    .bind(tenant_id.to_string())
                    .bind(&group.name)
                    .bind(&group.description)
                    .bind(&group.agent_id)
                    .bind($ids::bind(group.owner_id))
                    .bind(group.peer_data_sharing)
                    .bind(group.max_members)
                    .bind(&group.channel_type)
                    .bind(&group.channel_chat_id)
                    .bind(group.respond_mode.as_str())
                    .bind(group.digest_mode.as_str())
                    .bind(Timestamp::now())
                    .bind($ids::bind_opt(group.coach_user_id))
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_reference_error("create group", &group.agent_id, &e))?
                    .rows_affected();
                if inserted > 0 {
                    Self::guard_chosen_agent(&mut tx, &group.agent_id, Some(group.owner_id))
                        .await?;
                    Self::guard_group_agent(&mut tx, &group.agent_id).await?;
                }
                tx.commit().await.map_err(|e| failed(&e))?;
                Ok(inserted)
            }

            /// Patch the group under its tenant, and when the patch changes
            /// its agent, move the conversations still on the former one, in
            /// one transaction: whether the tenant holds the group. A patch
            /// naming an agent that became coach-facing since the caller's
            /// check is refused whole, and so is one changing it to an agent
            /// `chooser` can no longer read.
            ///
            /// The group's row is locked before its agent is read, so of two
            /// changes racing each moves the rows off the agent it replaced.
            async fn write_group_update(
                &self,
                group_id: &str,
                tenant_id: TenantId,
                request: &UpdateGroupRequest,
                chooser: Option<Uuid>,
            ) -> AppResult<bool> {
                let failed = |e: &sqlx::Error| agent_write_error("update group", e);
                let group = $ids::bind_text(group_id)?;
                let tenant = tenant_id.to_string();
                let mut tx = self.pool().begin().await.map_err(|e| failed(&e))?;

                let former: Option<String> = if request.agent_id.is_some() {
                    let locked = sqlx::query(LOCK_GROUP_SQL)
                        .bind(&group)
                        .bind(&tenant)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(|e| failed(&e))?;
                    let Some(row) = locked else {
                        return Ok(false);
                    };
                    Some(column(&row, "agent_id")?)
                } else {
                    None
                };

                let written = sqlx::query(UPDATE_GROUP_SQL)
                    .bind(&request.name)
                    .bind(&request.description)
                    .bind(&request.agent_id)
                    .bind(request.peer_data_sharing)
                    .bind(request.respond_mode.map(|m| m.as_str()))
                    .bind(request.digest_mode.map(|m| m.as_str()))
                    .bind(request.is_active)
                    .bind(Timestamp::now())
                    .bind(&group)
                    .bind(&tenant)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        request.agent_id.as_deref().map_or_else(
                            || failed(&e),
                            |agent| agent_reference_error("update group", agent, &e),
                        )
                    })?;
                if written.rows_affected() == 0 {
                    return Ok(false);
                }
                let replaced =
                    former.filter(|agent| request.agent_id.as_deref() != Some(agent.as_str()));
                if let Some(agent) = request.agent_id.as_deref() {
                    if replaced.is_some() {
                        Self::guard_chosen_agent(&mut tx, agent, chooser).await?;
                    }
                    Self::guard_group_agent(&mut tx, agent).await?;
                }
                if let Some(replaced) = replaced {
                    sqlx::query(MOVE_GROUP_CONVERSATIONS_SQL)
                        .bind(&request.agent_id)
                        .bind(&replaced)
                        .bind(&group)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| failed(&e))?;
                }
                tx.commit().await.map_err(|e| failed(&e))?;
                Ok(true)
            }
        }
    };
}
pub(crate) use impl_group_writes;
