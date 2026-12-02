// ABOUTME: Repository trait for guardian_pending_actions — the agent drafts awaiting /agent create confirm
// ABOUTME: Single-use owner-checked claims with expiry at resolution; the table keeps its Guardian-era name

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};

/// `tool_name` a parked agent draft carries in the pending-action store.
///
/// Deliberately not a registered tool: the claim path checks for it before
/// anything is dispatched, so a confirmed draft becomes an agent rather than a
/// tool call the executor would refuse.
pub const AGENT_PROPOSAL_ACTION: &str = "coach.create_proposal";

/// `tool_name` a parked routine draft carries (carnet#1793).
///
/// The routine an agent drafted in chat, waiting for its owner to press
/// Confirm on its card. No registered tool either, and never an agent draft:
/// `/confirm` and `/deny` leave it waiting and answer as for an unknown code.
pub const ROUTINE_DRAFT_ACTION: &str = "routine.draft";

/// `tool_name` a parked routine draft about someone other than its owner
/// carries: one athlete a human coach coaches, or their roster (carnet#1886).
///
/// A name of its own, so a binary from before coach routines never reads one
/// back: it would confirm it as a routine about its owner, which reads the
/// coach's own data in place of the athlete's. Persisted: rows carry it.
pub const ROUTINE_COACH_DRAFT_ACTION: &str = "routine.draft.coach";

/// `tool_name` the parked card of the unusual-break routine carries: the
/// consent an athlete is shown, or the offer to turn it off (carnet#1793).
///
/// A name of its own, so a binary from before that routine never reads one
/// back as a routine draft: it answers such a card as already answered.
/// Persisted: rows carry it.
pub const ROUTINE_BASELINE_DRAFT_ACTION: &str = "routine.baseline_draft";

/// `tool_name` the parked card that offers to change a routine carries: the
/// one the platform ends a routine's own post on after its recipient left
/// five posts in a row unanswered (carnet#1793).
///
/// A name of its own, so a binary from before change offers never reads one
/// back as a routine draft: it answers such a card as already answered.
/// Persisted: rows carry it.
pub const ROUTINE_CHANGE_OFFER_ACTION: &str = "routine.change_offer";

/// Whether `tool_name` is that of a parked routine draft, about its owner or
/// about someone else: a row only its card answers.
#[must_use]
pub fn is_routine_draft(tool_name: &str) -> bool {
    tool_name == ROUTINE_DRAFT_ACTION || tool_name == ROUTINE_COACH_DRAFT_ACTION
}

/// Whether `tool_name` is that of anything a routine card parks: a routine
/// draft, the unusual-break routine's card, or the offer to change a routine.
///
/// A row only its card's buttons answer, and one whose lapse is reported on
/// its owner's next turn.
#[must_use]
pub fn is_routine_card_action(tool_name: &str) -> bool {
    is_routine_draft(tool_name)
        || tool_name == ROUTINE_BASELINE_DRAFT_ACTION
        || tool_name == ROUTINE_CHANGE_OFFER_ACTION
}

/// How long an elapsed routine draft that nobody answered is kept, in days.
///
/// A park sweeps every elapsed row, whoever parked it. A routine draft that
/// lapsed is reported once, on its owner's next turn, so it outlives its
/// expiry until then: for this long at most, after which it is storage like
/// any other elapsed row.
pub(crate) const ROUTINE_DRAFT_LAPSE_DAYS: i64 = 30;

/// An action parked pending its owner's answer: the agent draft `/agent create`
/// proposed.
///
/// `arguments` is the draft as JSON, never echoed to the user. Ids are uuid-simple
/// tokens (122-bit entropy); ownership is still enforced on claim.
#[derive(Debug, Clone)]
pub struct PendingAgentDraft {
    /// Opaque uuid-simple claim token, surfaced to the user in the prompt.
    pub id: String,
    /// Stringified tenant the action was parked under.
    pub tenant_id: String,
    /// Stringified user the confirmation belongs to.
    pub user_id: String,
    /// What is parked: [`AGENT_PROPOSAL_ACTION`]. A row naming anything else was
    /// parked by an older binary, and resolving it runs nothing.
    pub tool_name: String,
    /// The parked payload as JSON.
    pub arguments: serde_json::Value,
    /// Why the row is parked. The column is `NOT NULL`; nothing branches on it.
    pub deny_reason: String,
}

/// Result of an atomic claim attempt on a pending action.
#[derive(Debug, Clone)]
pub enum ClaimOutcome {
    /// The caller won the single-use claim; the action payload follows.
    /// Boxed: the payload dwarfs the unit variants (`large_enum_variant`).
    Claimed(Box<PendingAgentDraft>),
    /// The row belongs to the caller but its TTL elapsed; it has been marked
    /// `expired`. The payload names what lapsed. Boxed like [`Self::Claimed`].
    Expired(Box<PendingAgentDraft>),
    /// No claimable row: unknown id, another user's row, or already resolved.
    /// Collapsed into one variant on purpose — distinguishing "someone
    /// else's id" from "unknown id" would let ids be probed for existence.
    NotFound,
}

/// Persistent store of parked actions awaiting their owner's answer.
#[async_trait]
pub trait AgentDraftsRepository: Send + Sync {
    /// Park an action until `expires_at`.
    async fn create_pending_action(
        &self,
        action: &PendingAgentDraft,
        expires_at: Timestamp,
    ) -> AppResult<()>;

    /// Atomically claim a pending action for `user_id`/`tenant_id`, flipping
    /// `pending` → `resolution` (`confirmed` or `denied`). Single-use: of two
    /// concurrent claims exactly one wins. Expiry is checked here, at
    /// resolution time (the `short_links` pattern) — an elapsed row is marked
    /// `expired` and reported as [`ClaimOutcome::Expired`].
    async fn claim_pending_action(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
        resolution: &str,
    ) -> AppResult<ClaimOutcome>;

    /// The payload of the pending action `id` when it is `user_id`'s in
    /// `tenant_id` and still waits for an answer, without claiming it: what
    /// a resolution checks before it spends the single-use claim. `None` for
    /// an unknown id, another user's row, one already resolved, or one whose
    /// TTL elapsed, which the claim reports as expired.
    async fn pending_action(
        &self,
        id: &str,
        user_id: &str,
        tenant_id: &str,
    ) -> AppResult<Option<PendingAgentDraft>>;

    /// Every row of `tool_name` still `pending` for `user_id` in `tenant_id`,
    /// elapsed or not, each with its expiry, oldest first: the draft waiting
    /// in a conversation, and the ones that lapsed unanswered.
    async fn pending_actions_of(
        &self,
        user_id: &str,
        tenant_id: &str,
        tool_name: &str,
    ) -> AppResult<Vec<(PendingAgentDraft, Timestamp)>>;

    /// Delete rows whose TTL elapsed, returning how many were removed.
    ///
    /// Claims already filter expired rows, so this is storage hygiene only;
    /// it is invoked opportunistically when a new action is parked. A
    /// routine draft still `pending` is spared for `ROUTINE_DRAFT_LAPSE_DAYS`
    /// days past its expiry, so its lapse can be reported.
    async fn delete_expired_pending_actions(&self) -> AppResult<u64>;
}

/// Park an action, pending confirmation.
///
/// `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
/// Postgres, so one statement serves both backends and cannot drift between
/// them. `resolved_at` binds a `Timestamp` on both: sqlx-sqlite encodes it
/// as `to_rfc3339_opts(AutoSi, false)`, which is what `to_rfc3339()` produces,
/// so the TEXT column keeps the bytes it always held while Postgres gets its
/// native `TIMESTAMPTZ`.
pub(crate) const INSERT_PENDING_ACTION_SQL: &str = r"
            INSERT INTO guardian_pending_actions
                (id, tenant_id, user_id, tool_name, arguments, deny_reason, status, expires_at)
            VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7)
            ";

/// The single-use claim: a guarded UPDATE that only one concurrent caller can
/// win. Owner + status + expiry are all in the WHERE so a stolen id, a replay,
/// and a stale row all fall through to 0 rows.
pub(crate) const CLAIM_PENDING_ACTION_SQL: &str = r"
            UPDATE guardian_pending_actions
            SET status = $1, resolved_at = $2
            WHERE id = $3 AND user_id = $4 AND tenant_id = $5
              AND status = 'pending' AND expires_at > $6
            ";

/// The row's payload, read back after a guarded UPDATE named it the caller's.
pub(crate) const READ_CLAIMED_ACTION_SQL: &str = r"
                SELECT tenant_id, user_id, tool_name, arguments, deny_reason
                FROM guardian_pending_actions
                WHERE id = $1 AND user_id = $2 AND tenant_id = $3
                ";

/// An owned row still waiting for its answer, read without claiming it.
pub(crate) const READ_PENDING_ACTION_SQL: &str = r"
                SELECT tenant_id, user_id, tool_name, arguments, deny_reason
                FROM guardian_pending_actions
                WHERE id = $1 AND user_id = $2 AND tenant_id = $3
                  AND status = 'pending' AND expires_at > $4
                ";

/// Distinguish "owned but elapsed" (mark + report expired) from everything
/// else (unknown / foreign / already resolved → `NotFound`).
pub(crate) const EXPIRE_PENDING_ACTION_SQL: &str = r"
            UPDATE guardian_pending_actions
            SET status = 'expired', resolved_at = $1
            WHERE id = $2 AND user_id = $3 AND tenant_id = $4
              AND status = 'pending' AND expires_at <= $5
            ";

/// An owner's rows of one kind still waiting, elapsed or not, oldest first.
///
/// Ordered by `expires_at`, which reads the same on both backends: every
/// row of one kind is parked with one TTL, so it is the order they were
/// parked in.
pub(crate) const PENDING_ACTIONS_OF_SQL: &str = r"
                SELECT id, tenant_id, user_id, tool_name, arguments, deny_reason, expires_at
                FROM guardian_pending_actions
                WHERE user_id = $1 AND tenant_id = $2 AND tool_name = $3
                  AND status = 'pending'
                ORDER BY expires_at ASC, id ASC
                ";

/// Storage hygiene: drop every elapsed row, but a row of kind `$2`, `$4`,
/// `$5` or `$6` that still waits only once it elapsed before `$3`.
pub(crate) const SWEEP_PENDING_ACTIONS_SQL: &str = r"
            DELETE FROM guardian_pending_actions
            WHERE expires_at <= $1
              AND (status <> 'pending'
                   OR (tool_name <> $2 AND tool_name <> $4 AND tool_name <> $5
                       AND tool_name <> $6)
                   OR expires_at <= $3)
            ";

/// Extract the claimed row's payload via `try_get` (never `Row::get`, which
/// panics on a type/NULL surprise) so a corrupt row surfaces as a recoverable
/// error rather than a crash. Every column read here is TEXT by design on both
/// backends (see the migrations), so no native-UUID decode can bite.
///
/// # Errors
/// Returns a database error naming the first column that cannot be decoded, or
/// when `arguments` does not parse as JSON.
pub(crate) fn action_from_row<R>(id: &str, row: &R) -> AppResult<PendingAgentDraft>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let get = |col: &str| -> AppResult<String> {
        row.try_get::<String, _>(col)
            .map_err(|e| AppError::database(format!("guardian_pending_actions {col}: {e}")))
    };
    let arguments_raw = get("arguments")?;
    let arguments = serde_json::from_str(&arguments_raw)
        .map_err(|e| AppError::database(format!("guardian_pending_actions arguments JSON: {e}")))?;
    Ok(PendingAgentDraft {
        id: id.to_owned(),
        tenant_id: get("tenant_id")?,
        user_id: get("user_id")?,
        tool_name: get("tool_name")?,
        arguments,
        deny_reason: get("deny_reason")?,
    })
}

/// Emit the whole [`AgentDraftsRepository`] implementation for one
/// backend type. The body is written once here; each backend's shell invokes it
/// with its own type, and sqlx resolves the driver from `self.pool()` per
/// expansion.
macro_rules! impl_agent_drafts_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl AgentDraftsRepository for $ty {
            async fn create_pending_action(
                &self,
                action: &PendingAgentDraft,
                expires_at: Timestamp,
            ) -> AppResult<()> {
                // Opportunistic hygiene: the parking path is rare (an athlete
                // drafting an agent), so sweeping here keeps the table bounded
                // without a background job.
                self.delete_expired_pending_actions().await?;

                let arguments = serde_json::to_string(&action.arguments).map_err(|e| {
                    AppError::internal(format!("serialize pending-action arguments: {e}"))
                })?;
                sqlx::query(INSERT_PENDING_ACTION_SQL)
                    .bind(&action.id)
                    .bind(&action.tenant_id)
                    .bind(&action.user_id)
                    .bind(&action.tool_name)
                    .bind(arguments)
                    .bind(&action.deny_reason)
                    .bind(expires_at.epoch_seconds())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to insert guardian_pending_action: {e}"))
                    })?;
                Ok(())
            }

            async fn claim_pending_action(
                &self,
                id: &str,
                user_id: &str,
                tenant_id: &str,
                resolution: &str,
            ) -> AppResult<ClaimOutcome> {
                if !matches!(resolution, "confirmed" | "denied") {
                    return Err(AppError::invalid_input(format!(
                        "invalid pending-action resolution '{resolution}' (confirmed|denied)"
                    )));
                }
                let now = Timestamp::now();

                let claimed = sqlx::query(CLAIM_PENDING_ACTION_SQL)
                    .bind(resolution)
                    .bind(now)
                    .bind(id)
                    .bind(user_id)
                    .bind(tenant_id)
                    .bind(now.epoch_seconds())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to claim guardian_pending_action: {e}"))
                    })?;

                if claimed.rows_affected() == 1 {
                    let action = self.read_owned_action(id, user_id, tenant_id).await?;
                    return Ok(action.map_or(ClaimOutcome::NotFound, |action| {
                        ClaimOutcome::Claimed(Box::new(action))
                    }));
                }

                let expired = sqlx::query(EXPIRE_PENDING_ACTION_SQL)
                    .bind(now)
                    .bind(id)
                    .bind(user_id)
                    .bind(tenant_id)
                    .bind(now.epoch_seconds())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to expire guardian_pending_action: {e}"))
                    })?;

                if expired.rows_affected() == 1 {
                    // Another athlete's park sweeps every elapsed row, so this one
                    // can be gone by now, and that answers as any row no longer here.
                    let action = self.read_owned_action(id, user_id, tenant_id).await?;
                    Ok(action.map_or(ClaimOutcome::NotFound, |action| {
                        ClaimOutcome::Expired(Box::new(action))
                    }))
                } else {
                    Ok(ClaimOutcome::NotFound)
                }
            }

            async fn pending_action(
                &self,
                id: &str,
                user_id: &str,
                tenant_id: &str,
            ) -> AppResult<Option<PendingAgentDraft>> {
                let row = sqlx::query(READ_PENDING_ACTION_SQL)
                    .bind(id)
                    .bind(user_id)
                    .bind(tenant_id)
                    .bind(Timestamp::now().epoch_seconds())
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to read pending guardian_pending_action: {e}"
                        ))
                    })?;
                row.map(|row| action_from_row(id, &row)).transpose()
            }

            async fn pending_actions_of(
                &self,
                user_id: &str,
                tenant_id: &str,
                tool_name: &str,
            ) -> AppResult<Vec<(PendingAgentDraft, Timestamp)>> {
                use sqlx::Row as _;
                let rows = sqlx::query(PENDING_ACTIONS_OF_SQL)
                    .bind(user_id)
                    .bind(tenant_id)
                    .bind(tool_name)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to list pending guardian_pending_actions: {e}"
                        ))
                    })?;
                let mut waiting = Vec::with_capacity(rows.len());
                for row in rows {
                    let id: String = row.try_get("id").map_err(|e| {
                        AppError::database(format!("guardian_pending_actions id: {e}"))
                    })?;
                    let expires: i64 = row.try_get("expires_at").map_err(|e| {
                        AppError::database(format!("guardian_pending_actions expires_at: {e}"))
                    })?;
                    let expires_at = Timestamp::from_epoch_seconds(expires).map_err(|e| {
                        AppError::database(format!(
                            "guardian_pending_actions expires_at {expires}: {e}"
                        ))
                    })?;
                    waiting.push((action_from_row(&id, &row)?, expires_at));
                }
                Ok(waiting)
            }

            async fn delete_expired_pending_actions(&self) -> AppResult<u64> {
                let now = Timestamp::now();
                let result = sqlx::query(SWEEP_PENDING_ACTIONS_SQL)
                    .bind(now.epoch_seconds())
                    .bind(ROUTINE_DRAFT_ACTION)
                    .bind((now - Elapsed::days(ROUTINE_DRAFT_LAPSE_DAYS)).epoch_seconds())
                    .bind(ROUTINE_COACH_DRAFT_ACTION)
                    .bind(ROUTINE_BASELINE_DRAFT_ACTION)
                    .bind(ROUTINE_CHANGE_OFFER_ACTION)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to sweep guardian_pending_actions: {e}"))
                    })?;
                Ok(result.rows_affected())
            }
        }

        impl $ty {
            /// The payload of a row a guarded UPDATE just named the caller's, if the
            /// row is still there.
            async fn read_owned_action(
                &self,
                id: &str,
                user_id: &str,
                tenant_id: &str,
            ) -> AppResult<Option<PendingAgentDraft>> {
                let row = sqlx::query(READ_CLAIMED_ACTION_SQL)
                    .bind(id)
                    .bind(user_id)
                    .bind(tenant_id)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to read claimed guardian_pending_action: {e}"
                        ))
                    })?;
                row.map(|row| action_from_row(id, &row)).transpose()
            }
        }
    };
}
pub(crate) use impl_agent_drafts_repository;
