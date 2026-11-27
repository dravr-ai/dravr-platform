// ABOUTME: The agent-write child of an MCP package (owl PDPP §7.3): stored under a live read grant, or with it in one approval
// ABOUTME: It records no step-up or Host Profile column, ends only the parent's previous write child, and writes its issue receipt
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An agent-write child (carnet#1544 slice 4c, binding B) is a row of
//! `oauth_client_grants` with scope `pdpp:agent_write` and a
//! `parent_grant_id`: the package's read grant. Its step-up columns stay NULL:
//! the fresh sign-in it stood on is in its document's `step_up_result`
//! (plan revision 21 §21.4). Storing one ends only the parent's previous
//! write child, never its step-up child, and the reverse.
//!
//! A client holds one live agent-write grant, of either binding: a write
//! child ends the client's profile grant, and a profile grant ends the
//! client's write children. Both kinds share scope `pdpp:agent_write`, and
//! `idx_oauth_client_grants_active`, which the previous binary's consent
//! still arbitrates on, holds one live row per `(client, scope)`.

/// Record an agent-write child of grant `$10`; its step-up and Host Profile
/// columns stay NULL. Returns it.
pub(crate) const STORE_WRITE_CHILD_GRANT_SQL: &str = r"
            INSERT INTO oauth_client_grants
                (id, user_id, tenant_id, client_id, scope, granted_at, revoked_at,
                 consent_version, consent_locale, authorization_details, expires_at,
                 parent_grant_id)
            VALUES ($1, $2, $3, $4, $5, CURRENT_TIMESTAMP, NULL, $6, $7, $8, $9, $10)
            RETURNING id, user_id, tenant_id, client_id, scope, granted_at, revoked_at,
                      consent_version, consent_locale, authorization_details, expires_at
            ";

/// Soft-delete the live agent-write children a user's grants to client `$3`
/// hold in tenant `$2`; returns them.
pub(crate) const REVOKE_CLIENT_WRITE_CHILDREN_SQL: &str = r"
            UPDATE oauth_client_grants
            SET revoked_at = CURRENT_TIMESTAMP
            WHERE user_id = $1 AND tenant_id = $2 AND client_id = $3 AND revoked_at IS NULL
              AND parent_grant_id IS NOT NULL AND scope = 'pdpp:agent_write'
            RETURNING id, user_id, tenant_id, client_id, scope, granted_at, revoked_at,
                      consent_version, consent_locale, authorization_details, expires_at,
                      parent_grant_id, step_up_auth_time, step_up_acr, host_profile_basis,
                      host_profile_tier
            ";

/// Emit the agent-write child writes for one backend type, beside
/// [`impl_client_grant_writes`](super::impl_client_grant_writes), whose
/// helpers they call: `$begin` opens the transaction and `$row_lock` locks
/// the parent, as a step-up child's store does.
macro_rules! impl_write_child_grant_writes {
    ($ty:ty, $row:ty, $begin:literal, $row_lock:literal) => {
        impl $ty {
            /// `store_write_child_grant`: under the live read grant the child
            /// names, locked, end its previous write child and insert this
            /// one with its `issue` receipt. `None`, storing nothing, when the
            /// parent is not a live read grant of the same user, tenant and
            /// client.
            async fn store_write_child_rows(
                &self,
                child: &WriteChildGrant,
                approval: &GrantApproval,
            ) -> AppResult<Option<String>> {
                use pierre_core::models::AGENT_WRITE_SCOPE;
                use $crate::repositories::tokens::grant_writes::find_live_parent_grant_sql;
                let store_error = |e: sqlx::Error| {
                    AppError::database(format!("Failed to store an agent-write grant: {e}"))
                };
                let grant = &child.grant;
                let mut tx = self.pool().begin_with($begin).await.map_err(store_error)?;
                let parent = sqlx::query(find_live_parent_grant_sql!($row_lock))
                    .bind(&child.parent_grant_id)
                    .bind(&grant.user_id)
                    .bind(&grant.tenant_id)
                    .bind(&grant.client_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(store_error)?
                    .map(|row| $crate::repositories::tokens::client_grant_from_row(&row))
                    .transpose()?;
                // A write child sits in a read package: never under an
                // agent-write profile grant, which is a package of none.
                if !parent.is_some_and(|parent| {
                    parent.scope != AGENT_WRITE_SCOPE && parent.is_live_at(Timestamp::now())
                }) {
                    return Ok(None);
                }
                let (stored, profile_ended) =
                    Self::insert_write_child_in(&mut tx, grant, &child.parent_grant_id, approval)
                        .await?;
                tx.commit().await.map_err(store_error)?;
                if profile_ended {
                    self.revoke_late_refresh_tokens(
                        &grant.user_id,
                        &grant.tenant_id,
                        &grant.client_id,
                        true,
                    )
                    .await?;
                }
                Ok(Some(stored))
            }

            /// `store_package_grant`: revoke `replaces`, store `parent` as a
            /// consent stores it, and its write child `write` under the row
            /// that holds it, in one transaction. Returns the parent's id.
            async fn store_package_rows(
                &self,
                parent: &OAuthClientGrant,
                replaces: Option<&str>,
                write: &OAuthClientGrant,
                approval: &GrantApproval,
            ) -> AppResult<String> {
                let store_error = |e: sqlx::Error| {
                    AppError::database(format!("Failed to store an MCP package grant: {e}"))
                };
                let mut tx = self.pool().begin_with($begin).await.map_err(store_error)?;
                let mut ended = false;
                if let Some(live_id) = replaces {
                    ended |= Self::revoke_grant_in(
                        &mut tx,
                        live_id,
                        &parent.user_id,
                        &parent.tenant_id,
                        approval.actor,
                    )
                    .await?
                    .is_some();
                }
                let stored = Self::insert_grant_in(&mut tx, parent, approval).await?;
                ended |=
                    Self::revoke_other_grants_in(&mut tx, &stored, parent, approval.actor).await?;
                let (_, profile_ended) =
                    Self::insert_write_child_in(&mut tx, write, &stored, approval).await?;
                tx.commit().await.map_err(store_error)?;
                for (kind_ended, agent_write) in [(ended, false), (profile_ended, true)] {
                    if kind_ended {
                        self.revoke_late_refresh_tokens(
                            &parent.user_id,
                            &parent.tenant_id,
                            &parent.client_id,
                            agent_write,
                        )
                        .await?;
                    }
                }
                Ok(stored)
            }

            /// In `conn`'s transaction, end the client's live write children
            /// when `stored` is its agent-write profile grant, each with its
            /// receipt; nothing for any other grant.
            async fn end_client_write_children_in(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                stored: &OAuthClientGrant,
                actor: GrantActor,
            ) -> AppResult<()> {
                use pierre_core::models::AGENT_WRITE_SCOPE;
                use $crate::repositories::tokens::write_child::REVOKE_CLIENT_WRITE_CHILDREN_SQL;
                if stored.scope != AGENT_WRITE_SCOPE {
                    return Ok(());
                }
                Self::end_children_in(
                    conn,
                    REVOKE_CLIENT_WRITE_CHILDREN_SQL,
                    [stored.user_id.as_str(), &stored.tenant_id, &stored.client_id],
                    None,
                    actor,
                )
                .await
            }

            /// In `conn`'s transaction, end the client's agent-write profile
            /// grant and parent `parent_id`'s live write child, and insert
            /// `grant` as its new one, with its `issue` receipt. Returns the
            /// child's id and whether a profile grant ended.
            async fn insert_write_child_in(
                conn: &mut <<$row as sqlx::Row>::Database as sqlx::Database>::Connection,
                grant: &OAuthClientGrant,
                parent_id: &str,
                approval: &GrantApproval,
            ) -> AppResult<(String, bool)> {
                use $crate::repositories::tokens::grant_writes::REVOKE_LIVE_CHILD_GRANTS_OF_KIND_SQL;
                use pierre_core::models::AGENT_WRITE_SCOPE;
                use $crate::repositories::tokens::write_child::STORE_WRITE_CHILD_GRANT_SQL;
                let store_error = |e: sqlx::Error| {
                    AppError::database(format!("Failed to store an agent-write grant: {e}"))
                };
                if grant.scope != AGENT_WRITE_SCOPE {
                    return Err(AppError::internal(
                        "An agent-write child carries the agent-write scope",
                    ));
                }
                // The client's profile grant: an agent-write grant of its own
                // kind, which this child replaces.
                let profile_ended =
                    Self::revoke_other_grants_in(conn, "", grant, approval.actor).await?;
                Self::end_children_in(
                    conn,
                    REVOKE_LIVE_CHILD_GRANTS_OF_KIND_SQL,
                    [parent_id, &grant.user_id, &grant.tenant_id],
                    Some(true),
                    approval.actor,
                )
                .await?;
                let row = sqlx::query(STORE_WRITE_CHILD_GRANT_SQL)
                    .bind(&grant.id)
                    .bind(&grant.user_id)
                    .bind(&grant.tenant_id)
                    .bind(&grant.client_id)
                    .bind(&grant.scope)
                    .bind(&grant.consent_version)
                    .bind(&grant.consent_locale)
                    .bind(&grant.authorization_details)
                    .bind(grant.expires_at)
                    .bind(parent_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(store_error)?;
                let stored = $crate::repositories::tokens::client_grant_from_row(&row)?;
                Self::record_grant_event_in(
                    conn,
                    &stored,
                    GrantEvent::Issue,
                    ReceiptApproval::from_approval(approval),
                    stored.granted_at,
                )
                .await?;
                Ok((stored.id, profile_ended))
            }
        }
    };
}
pub(crate) use impl_write_child_grant_writes;
