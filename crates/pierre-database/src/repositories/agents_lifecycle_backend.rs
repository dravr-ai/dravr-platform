// ABOUTME: The agent lifecycle writes of AgentsRepository, emitted per backend by macro: fork-on-edit, delete, guarded edit, ended membership
// ABOUTME: Invoked by each backend shell beside impl_agents_repository, which delegates fork_agent and both deletes here
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The multi-statement agent writes (carnet#1096, carnet#1923), written once.
//!
//! [`super::agents_backend`]'s `AgentsRepository` impl delegates `fork_agent`,
//! `delete` and `delete_system_agent` to the inherent methods this macro
//! emits; both deletes let go of what runs on the agent through one helper.
//! The content writes run inside this module's transaction and guard, and
//! every write that ends a membership calls its release. `$begin` opens a
//! transaction that is going to write (`BEGIN IMMEDIATE` on `SQLite`, whose
//! read-then-write transaction could otherwise lose its snapshot), and
//! `$row_lock` and `$row_share` are [`agent_row_lock_sql!`](super::agents::release)'s
//! two clauses.
//! Like that macro, the body names its consts, helpers and types unqualified,
//! so the invoking shell must `use` every one of them.

macro_rules! impl_agent_lifecycle {
    ($ty:ty, $row:ty, $ids:ident, $begin:literal, $row_lock:literal, $row_share:literal) => {
        impl $ty {
            /// Open the transaction of a write that names agents.
            pub(crate) async fn begin_agent_write(
                &self,
            ) -> AppResult<sqlx::Transaction<'static, <$row as sqlx::Row>::Database>> {
                self.pool()
                    .begin_with($begin)
                    .await
                    .map_err(|e| AppError::database(format!("Failed to begin agent write: {e}")))
            }

            /// Hold the agent's row until the transaction ends, so no row can
            /// be pointed at it meanwhile, and answer whether it is
            /// coach-facing as stored; `None` when there is no such agent.
            pub(crate) async fn lock_agent_row(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
            ) -> AppResult<Option<bool>> {
                Self::read_coach_facing(conn, agent_row_lock_sql!($row_lock), agent_id).await
            }

            /// Keep the agent as it is until the transaction ends, beside
            /// others that do the same: it is not deleted, made coach-facing,
            /// nor any membership of it ended meanwhile, since each of those
            /// takes [`Self::lock_agent_row`]. Answers as that does.
            pub(crate) async fn share_agent_row(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
            ) -> AppResult<Option<bool>> {
                Self::read_coach_facing(conn, agent_row_lock_sql!($row_share), agent_id).await
            }

            /// Whether the caller reaches the agent, held for a transaction
            /// about to write their choice of it: an end of their membership
            /// committed before is seen, and one that comes after waits.
            async fn hold_reachable_agent(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                user_id: Uuid,
                tenant_id: TenantId,
            ) -> AppResult<bool> {
                Ok(Self::share_agent_row(conn, agent_id).await?.is_some()
                    && Self::agent_reachable(conn, agent_id, user_id, tenant_id).await?)
            }

            /// The deployment's default agent, held against an edit making it
            /// coach-facing: the first athlete-facing system agent.
            async fn hold_default_agent(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
            ) -> AppResult<Option<String>> {
                let mut catalogue = sqlx::query(LIST_CATALOGUE_SYSTEM_AGENTS_SQL)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(|e| agent_write_error("list catalogue system agents", &e))?
                    .iter()
                    .map(row_to_agent)
                    .collect::<AppResult<Vec<Agent>>>()?;
                while let Some(default) = first_athlete_facing(&catalogue) {
                    let id = default.id;
                    let default_id = id.to_string();
                    if Self::share_agent_row(conn, &default_id).await? == Some(false) {
                        return Ok(Some(default_id));
                    }
                    // Retagged or deleted since the list: the next one is it.
                    catalogue.retain(|agent| agent.id != id);
                }
                Ok(None)
            }

            /// Whether the agent `sql` reads the tags of is coach-facing as
            /// stored; `None` when there is no such agent.
            async fn read_coach_facing(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                sql: &'static str,
                agent_id: &str,
            ) -> AppResult<Option<bool>> {
                let row = sqlx::query(sql)
                    .bind(agent_id)
                    .fetch_optional(conn)
                    .await
                    .map_err(|e| agent_write_error("read coach tags", &e))?;
                let Some(row) = row else {
                    return Ok(None);
                };
                let tags: Option<String> = column(&row, "tags")?;
                // Text that is no tag list names no coach tool either.
                let tags: Vec<String> = tags
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default();
                Ok(Some(coach_facing(&tags)))
            }

            /// Guard a content write about to store `tags` on the agent, on
            /// the write's own transaction. One that makes the agent
            /// coach-facing takes it out of the rooms it answers, whose
            /// athletes it may not (carnet#910).
            ///
            /// # Errors
            /// Returns [`agent_answers_a_group`] while a group runs the agent;
            /// the caller drops the transaction, with nothing written.
            pub(crate) async fn guard_coach_facing(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                tags: &[String],
            ) -> AppResult<()> {
                let stored = Self::lock_agent_row(conn, agent_id).await?;
                if stored != Some(false) || !coach_facing(tags) {
                    return Ok(());
                }
                if Self::agent_groups_left(conn, agent_id).await? {
                    return Err(agent_answers_a_group());
                }
                sqlx::query(DETACH_ROOM_CONVERSATIONS_SQL)
                    .bind(agent_id)
                    .execute(conn)
                    .await
                    .map_err(|e| agent_write_error("unbind coach rooms", &e))?;
                Ok(())
            }

            /// Guard a write that has just pointed a group at the agent, on
            /// the write's own transaction. The write's foreign-key check
            /// holds the agent's row against [`Self::guard_coach_facing`], so
            /// the tags read here are the ones the group would run on; read
            /// before the write, they could change while it waits.
            ///
            /// # Errors
            /// Returns [`agent_cannot_answer_a_group`] for a coach-facing
            /// agent; the caller drops the transaction, with nothing written.
            pub(crate) async fn guard_group_agent(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
            ) -> AppResult<()> {
                let stored =
                    Self::read_coach_facing(conn, agent_row_lock_sql!(""), agent_id).await?;
                if stored == Some(true) {
                    return Err(agent_cannot_answer_a_group());
                }
                Ok(())
            }

            /// Guard a write that has just pointed a group at an agent it did
            /// not run, on the write's own transaction: `chooser` still reads
            /// it. The write's foreign-key check waited out every transaction
            /// ending a membership of the agent, which holds its row, and one
            /// that comes after finds the group on it.
            ///
            /// # Errors
            /// Returns the not-found of an unknown agent; the caller drops the
            /// transaction, with nothing written.
            pub(crate) async fn guard_chosen_agent(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                chooser: Option<Uuid>,
            ) -> AppResult<()> {
                let readable = sqlx::query(AGENT_READABLE_SQL)
                    .bind(agent_id)
                    .bind($ids::bind_opt(chooser))
                    .fetch_optional(conn)
                    .await
                    .map_err(|e| agent_write_error("verify group coach", &e))?;
                if readable.is_none() {
                    return Err(AppError::not_found(format!("Coach {agent_id}")));
                }
                Ok(())
            }

            /// Carry an edit's new `words` into the agent's translation
            /// overlays, in the order `RESTATE_TRANSLATIONS_SQL` reads them.
            /// Runs in the edit's transaction, before the row changes.
            async fn restate_translations(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                words: [Option<&str>; 6],
            ) -> AppResult<()> {
                let mut query = sqlx::query(RESTATE_TRANSLATIONS_SQL);
                for word in words {
                    query = query.bind(word);
                }
                query
                    .bind(agent_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| agent_write_error("restate coach translations", &e))?;
                Ok(())
            }

            /// The body of [`AgentsRepository::create_version`], on the
            /// connection of the write it precedes.
            async fn snapshot_agent(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                user_id: Uuid,
                change_summary: Option<&str>,
            ) -> AppResult<i32> {
                let row = sqlx::query(AGENT_BY_ID_SQL)
                    .bind(agent_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to get coach for versioning: {e}"))
                    })?
                    .ok_or_else(|| AppError::not_found(format!("Coach {agent_id}")))?;
                let content_snapshot = row_to_agent(&row)?.content_snapshot();
                let latest = sqlx::query(MAX_VERSION_SQL)
                    .bind(agent_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to get current version: {e}"))
                    })?;
                let latest: i32 = column(&latest, "max_version")?;
                let version = latest + 1;
                sqlx::query(INSERT_VERSION_SQL)
                    .bind(Uuid::new_v4().to_string())
                    .bind(agent_id)
                    .bind(version)
                    .bind(compute_content_hash(&content_snapshot))
                    .bind(content_snapshot.to_string())
                    .bind(change_summary)
                    .bind(Timestamp::now())
                    .bind($ids::bind(user_id))
                    .execute(conn)
                    .await
                    .map_err(|e| agent_reference_error("create version", agent_id, &e))?;
                Ok(version)
            }

            /// Let go of the agent for everyone who can no longer read it, on
            /// the transaction that ended a membership: their selection and
            /// their own conversations. Nothing for a system agent.
            pub(crate) async fn release_unreadable(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
            ) -> AppResult<()> {
                sqlx::query(CLEAR_UNREADABLE_SELECTIONS_SQL)
                    .bind(agent_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| agent_write_error("clear coach selections", &e))?;
                sqlx::query(DETACH_UNREADABLE_CONVERSATIONS_SQL)
                    .bind(agent_id)
                    .execute(conn)
                    .await
                    .map_err(|e| agent_write_error("detach coach conversations", &e))?;
                Ok(())
            }

            /// Move the groups none of whose admins can read the agent once
            /// the self-made memberships of it end to the default agent, with
            /// their conversations, on the transaction about to end them and
            /// holding the agent's row. With no default agent they stay.
            pub(crate) async fn move_self_joined_groups(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
            ) -> AppResult<()> {
                let moving = sqlx::query(SELF_JOINED_GROUPS_SQL)
                    .bind(agent_id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(|e| agent_write_error("list self-joined coach groups", &e))?
                    .iter()
                    .map(|row| $ids::read(row, "id"))
                    .collect::<AppResult<Vec<Uuid>>>()?;
                if moving.is_empty() {
                    return Ok(());
                }
                let Some(default_id) = Self::hold_default_agent(conn).await? else {
                    return Ok(());
                };
                for group_id in moving {
                    let moved = sqlx::query(REPOINT_GROUP_SQL)
                        .bind(&default_id)
                        .bind(agent_id)
                        .bind($ids::bind(group_id))
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| agent_write_error("re-point coach groups", &e))?;
                    if moved.rows_affected() == 0 {
                        continue;
                    }
                    sqlx::query(MOVE_GROUP_CONVERSATIONS_SQL)
                        .bind(&default_id)
                        .bind(agent_id)
                        .bind($ids::bind(group_id))
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| agent_write_error("move group conversations", &e))?;
                }
                Ok(())
            }

            /// The body of [`AgentsRepository::fork_agent`].
            async fn fork_into_copy(
                &self,
                origin_id: &str,
                user_id: Uuid,
                tenant_id: TenantId,
            ) -> AppResult<Agent> {
                let origin = AgentsRepository::get_by_id(self, origin_id, user_id, tenant_id)
                    .await?
                    .ok_or_else(|| AppError::not_found(format!("Coach {origin_id}")))?;
                // Their own agent, an edited copy included, is already theirs to edit.
                if !origin.is_system && origin.user_id == user_id {
                    return Ok(origin);
                }
                if let Some(copy) = self
                    .fetch_one_agent(
                        sqlx::query(OWNED_COPY_OF_SQL)
                            .bind($ids::bind(user_id))
                            .bind(tenant_id)
                            .bind(origin_id),
                        "find forked coach",
                    )
                    .await?
                {
                    return Ok(copy);
                }

                let copy_id = Uuid::new_v4().to_string();
                let mut tx = self.begin_agent_write().await?;
                if !Self::hold_reachable_agent(&mut tx, origin_id, user_id, tenant_id).await? {
                    // Taken from the caller since the read, or visible through
                    // an assignment but not reachable from this tenant.
                    return Err(AppError::not_found(format!("Coach {origin_id}")));
                }
                sqlx::query(FORK_AGENT_SQL)
                    .bind(&copy_id)
                    .bind($ids::bind(user_id))
                    .bind(tenant_id)
                    .bind(Timestamp::now())
                    .bind(AgentVisibility::Private.as_str())
                    .bind(origin_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_reference_error("fork coach", origin_id, &e))?;
                sqlx::query(FORK_TRANSLATIONS_SQL)
                    .bind(&copy_id)
                    .bind(origin_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_write_error("fork coach translations", &e))?;
                sqlx::query(COUNT_FORK_AS_INSTALL_SQL)
                    .bind(Timestamp::now())
                    .bind(origin_id)
                    .bind($ids::bind(user_id))
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_write_error("count fork", &e))?;
                // The user's row — membership, counters, favourite — follows
                // them onto the copy; a user who held none gets a membership.
                let moved = sqlx::query(MOVE_MEMBERSHIP_SQL)
                    .bind(&copy_id)
                    .bind(origin_id)
                    .bind($ids::bind(user_id))
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_write_error("move membership", &e))?;
                if moved.rows_affected() == 0 {
                    sqlx::query(ENSURE_ASSIGNMENT_SQL)
                        .bind(Uuid::new_v4().to_string())
                        .bind(&copy_id)
                        .bind($ids::bind(user_id))
                        .bind(Timestamp::now())
                        .bind(true)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| agent_write_error("create membership", &e))?;
                }
                sqlx::query(RESELECT_FORK_SQL)
                    .bind(&copy_id)
                    .bind($ids::bind(user_id))
                    .bind(tenant_id)
                    .bind(origin_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_write_error("move selection", &e))?;
                tx.commit()
                    .await
                    .map_err(|e| AppError::database(format!("Failed to commit fork: {e}")))?;

                AgentsRepository::get_by_id(self, &copy_id, user_id, tenant_id)
                    .await?
                    .ok_or_else(|| AppError::not_found(format!("Coach {copy_id}")))
            }

            /// The body of [`AgentsRepository::delete`]: what ran on the agent is
            /// released before the row goes, in one transaction.
            async fn delete_owned_agent(
                &self,
                agent_id: &str,
                user_id: Uuid,
                tenant_id: TenantId,
            ) -> AppResult<bool> {
                let mut tx = self.begin_agent_write().await?;
                let owned = sqlx::query(OWNED_AGENT_LINEAGE_SQL)
                    .bind(agent_id)
                    .bind($ids::bind(user_id))
                    .bind(tenant_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| agent_write_error("get coach", &e))?;
                let Some(row) = owned else {
                    return Ok(false);
                };
                let origin: Option<String> = column(&row, "forked_from")?;
                let is_system: bool = column(&row, "is_system")?;
                // The origin is held before the agent is, and read once held:
                // it is neither deleted, retagged nor taken from the owner
                // before what ran on the copy is on it. One the owner can no
                // longer read (its author took it back, or it was only ever
                // theirs) takes nothing over.
                let successor = match origin.as_deref() {
                    Some(id) => {
                        Self::share_agent_row(&mut tx, id).await?;
                        sqlx::query(GET_AGENT_SQL)
                            .bind(id)
                            .bind($ids::bind(user_id))
                            .bind(tenant_id)
                            .fetch_optional(&mut *tx)
                            .await
                            .map_err(|e| agent_write_error("get coach origin", &e))?
                            .as_ref()
                            .map(row_to_agent)
                            .transpose()?
                    }
                    None => None,
                };
                let successor_id = successor.as_ref().map(|agent| agent.id.to_string());
                // A coach-facing origin takes the owner's conversations and
                // never a group, whose athletes it cannot answer (carnet#910).
                // A system agent's groups wait for an admin's choice.
                let group_origin = successor
                    .as_ref()
                    .filter(|agent| !is_system && !agent.is_coach_facing())
                    .map(|agent| agent.id.to_string());
                let release = AgentRelease {
                    tenant_id,
                    origin: successor_id.as_deref(),
                    group_origin: group_origin.as_deref(),
                    stranded: if is_system {
                        StrandedGroups::Refuse
                    } else {
                        StrandedGroups::MoveToDefault
                    },
                };

                Self::release_agent(&mut tx, agent_id, &release).await?;
                let deleted = sqlx::query(DELETE_AGENT_SQL)
                    .bind(agent_id)
                    .bind($ids::bind(user_id))
                    .bind(tenant_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_delete_error("delete coach", &e))?;
                if deleted.rows_affected() == 0 {
                    // Gone since the read: dropping the transaction rolls
                    // the release back.
                    return Ok(false);
                }
                // A copy counted as one install of its origin.
                if let Some(origin) = origin.as_deref() {
                    sqlx::query(DECREMENT_INSTALLS_SQL)
                        .bind(Timestamp::now())
                        .bind(origin)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| agent_write_error("decrement install count", &e))?;
                }
                tx.commit()
                    .await
                    .map_err(|e| AppError::database(format!("Failed to commit delete: {e}")))?;
                Ok(true)
            }

            /// The body of [`AgentsRepository::delete_system_agent`]: the
            /// conversations on the agent are detached before the row goes, in
            /// one transaction, and a group running it refuses the delete
            /// (carnet#1923).
            async fn delete_catalogue_agent(
                &self,
                agent_id: &str,
                tenant_id: TenantId,
            ) -> AppResult<bool> {
                // The release is keyed by the agent id alone, so the id is
                // proven to be this tenant's system agent before it runs.
                if AgentsRepository::get_system_agent(self, agent_id, tenant_id)
                    .await?
                    .is_none()
                {
                    return Ok(false);
                }
                let release = AgentRelease {
                    tenant_id,
                    origin: None,
                    group_origin: None,
                    stranded: StrandedGroups::Refuse,
                };

                let mut tx = self.begin_agent_write().await?;
                Self::release_agent(&mut tx, agent_id, &release).await?;
                let deleted = sqlx::query(DELETE_SYSTEM_AGENT_SQL)
                    .bind(agent_id)
                    .bind(tenant_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| agent_delete_error("delete system agent", &e))?;
                if deleted.rows_affected() == 0 {
                    // Gone since the read: dropping the transaction rolls
                    // the release back.
                    return Ok(false);
                }
                tx.commit()
                    .await
                    .map_err(|e| AppError::database(format!("Failed to commit delete: {e}")))?;
                Ok(true)
            }

            /// Move or let go of everything that runs on an agent about to be
            /// deleted, on the delete's own transaction: its conversations,
            /// then the groups running it, then the conversations of those
            /// groups, which follow their group. The agent's row is held
            /// first, after the origin's when there is one, so nothing new
            /// can be put on it before it goes.
            ///
            /// # Errors
            /// Returns [`agent_runs_a_group`] while a group has nowhere to go;
            /// the caller drops the transaction, which rolls everything back.
            async fn release_agent(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                release: &AgentRelease<'_>,
            ) -> AppResult<()> {
                if Self::lock_agent_row(conn, agent_id).await?.is_none() {
                    // Gone since the read: the caller's delete finds no row.
                    return Ok(());
                }
                sqlx::query(HAND_ON_AGENT_CONVERSATIONS_SQL)
                    .bind(agent_id)
                    .bind(release.origin)
                    .bind(release.group_origin)
                    .bind(release.tenant_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| agent_delete_error("hand on coach conversations", &e))?;
                if Self::agent_groups_left(conn, agent_id).await? {
                    Self::move_agent_groups(conn, agent_id, release).await?;
                }
                // Run whatever was found: a group an admin moved off the agent
                // meanwhile still has the conversations left for it above.
                sqlx::query(FOLLOW_GROUP_AGENT_SQL)
                    .bind(agent_id)
                    .execute(conn)
                    .await
                    .map_err(|e| agent_delete_error("move group conversations", &e))?;
                Ok(())
            }

            /// Move the groups running an agent about to be deleted.
            ///
            /// # Errors
            /// Returns [`agent_runs_a_group`] while one has nowhere to go.
            async fn move_agent_groups(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                release: &AgentRelease<'_>,
            ) -> AppResult<()> {
                if let Some(origin) = release.group_origin {
                    Self::repoint_agent_groups(conn, agent_id, origin, release.tenant_id).await?;
                }
                if release.stranded == StrandedGroups::MoveToDefault
                    && Self::agent_groups_left(conn, agent_id).await?
                {
                    // Never the deleted agent: a system agent's delete refuses
                    // instead of taking this step.
                    if let Some(default_id) = Self::hold_default_agent(conn).await? {
                        Self::repoint_agent_groups(conn, agent_id, &default_id, release.tenant_id)
                            .await?;
                    }
                }
                if Self::agent_groups_left(conn, agent_id).await? {
                    return Err(agent_runs_a_group());
                }
                Ok(())
            }

            /// Whether a group of any tenant runs on the agent.
            async fn agent_groups_left(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
            ) -> AppResult<bool> {
                Ok(sqlx::query(AGENT_GROUPS_LEFT_SQL)
                    .bind(agent_id)
                    .fetch_optional(conn)
                    .await
                    .map_err(|e| agent_write_error("check coach groups", &e))?
                    .is_some())
            }

            /// Point the agent's groups at `successor`, where they may run it.
            async fn repoint_agent_groups(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                agent_id: &str,
                successor: &str,
                tenant_id: TenantId,
            ) -> AppResult<()> {
                sqlx::query(REPOINT_AGENT_GROUPS_SQL)
                    .bind(agent_id)
                    .bind(successor)
                    .bind(tenant_id.to_string())
                    .bind(tenant_id)
                    .execute(conn)
                    .await
                    .map_err(|e| agent_delete_error("re-point coach groups", &e))?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_agent_lifecycle;
