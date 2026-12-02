// ABOUTME: CommitmentRepository trait — persistence for athlete commitments and their swept verdicts
// ABOUTME: Dual SQLite/Postgres impls live in database/ and backends/postgres/. Tenant-scoped except where noted.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::constants::oauth_providers::consent_sources_from_column;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::transport::TransportPolicy;
use pierre_memory::commitments::{Commitment, CommitmentOutcome, CommitmentStatus};
use uuid::Uuid;

/// The verdict a sweep reached for one commitment.
///
/// Bundled into a struct rather than a wide argument list, matching the
/// repository's param-struct convention.
#[derive(Debug)]
pub struct SweptVerdict<'a> {
    /// Owning tenant — every write is scoped to it.
    pub tenant_id: &'a str,
    /// The commitment being closed out.
    pub commitment_id: &'a str,
    /// What the count came to.
    pub outcome: CommitmentOutcome,
    /// How many matching sessions were counted.
    pub completed_sessions: u32,
    /// When the sweep ran.
    pub at: Timestamp,
    /// The stamp of the sessions the count read (carnet#769): the commitment
    /// keeps the stricter of its own and this.
    pub transport_policy: TransportPolicy,
    /// The AI-consent keys of the sessions the count read (carnet#1157): the
    /// commitment names them beside its own.
    pub ai_consent_sources: &'a [String],
}

/// Persistence for athlete commitments.
///
/// Commitments are **tenant-scoped**: every query carries `tenant_id` in its
/// `WHERE` clause. The one deliberate exception is
/// [`CommitmentRepository::athletes_with_unfinished_commitments`], the
/// routine engine's reconcile scan — it runs once per server over every
/// tenant, and answers only which athlete of which tenant to visit; every
/// read and write that follows carries that tenant.
///
/// `agent_id` / `conversation_id` / `sport` are stored as `''` for absent
/// rather than `NULL`, because the duplicate guard on insert compares them and
/// `NULL`s compare distinct. The repository maps `Option<String>` <-> `''` at
/// the boundary for all three.
#[async_trait]
pub trait CommitmentRepository: Send + Sync {
    /// Record a commitment the agent confirmed with the athlete.
    ///
    /// Deduplicates in SQL: a second identical open commitment (same tenant,
    /// user, agent, sport, target and window end) is silently dropped, so an
    /// athlete re-affirming the same promise mid-window cannot end up with two
    /// rows that both sweep and both report. Returns `true` when a row was
    /// actually inserted.
    ///
    /// A commitment that was inserted gives its athlete their verdict
    /// routine in the same transaction (ADR-036): created when they have
    /// none, resumed when it rests, and unscheduled when it sleeps past this
    /// commitment's window, so the engine schedules it for the first morning
    /// that has something to count. A commitment whose ids are not UUIDs
    /// names no routine owner and gets none.
    async fn insert_commitment(&self, commitment: &Commitment) -> AppResult<bool>;

    /// A user's still-open commitments, soonest window first. Tenant-scoped;
    /// `limit` is clamped by the caller so the prompt block stays bounded.
    ///
    /// `readable` is the strictest stamp a returned row may carry
    /// (carnet#769): [`TransportPolicy::AnyTransport`] leaves stamped rows
    /// out in the statement itself, so `limit` counts only readable ones.
    async fn list_open_commitments(
        &self,
        tenant_id: &str,
        user_id: &str,
        limit: i64,
        readable: TransportPolicy,
    ) -> AppResult<Vec<Commitment>>;

    /// One athlete's open commitments whose window has closed (`status =
    /// 'open' AND window_end <= now_epoch`), oldest first. Tenant-scoped.
    async fn due_commitments_of(
        &self,
        tenant_id: &str,
        user_id: &str,
        now_epoch: i64,
        limit: i64,
    ) -> AppResult<Vec<Commitment>>;

    /// One athlete's labeled commitments whose verdict has not yet reached
    /// them (`status = 'labeled'`), oldest sweep first. Tenant-scoped.
    async fn unreported_commitments_of(
        &self,
        tenant_id: &str,
        user_id: &str,
        limit: i64,
    ) -> AppResult<Vec<Commitment>>;

    /// What one athlete still has to be counted or told. Tenant-scoped.
    async fn unfinished_commitments(&self, tenant_id: &str, user_id: &str)
        -> AppResult<Unfinished>;

    /// Every `(tenant, athlete)` holding a commitment still open or labeled.
    /// **Cross-tenant** system scan run by the routine engine's reconcile,
    /// which gives each one their verdict routine.
    async fn athletes_with_unfinished_commitments(&self) -> AppResult<Vec<(String, String)>>;

    /// Record a sweep verdict, moving the row `open -> labeled`.
    ///
    /// The status predicate is part of the `UPDATE`, so a racing second sweep
    /// affects zero rows and returns `false` rather than overwriting a verdict
    /// or double-reporting. Tenant-scoped.
    async fn record_commitment_verdict(&self, verdict: &SweptVerdict<'_>) -> AppResult<bool>;

    /// Mark a verdict as delivered, moving the row `labeled -> reported`.
    ///
    /// Conditional on the row still being `labeled`, so two reporter passes
    /// racing over one row deliver once. Tenant-scoped.
    async fn mark_commitment_reported(
        &self,
        tenant_id: &str,
        commitment_id: &str,
        at: Timestamp,
    ) -> AppResult<bool>;

    /// Close a commitment out without a verdict reaching the athlete — the
    /// activity data never caught up, or the verdict went stale before any
    /// delivery route opened. Tenant-scoped.
    async fn expire_commitment(&self, tenant_id: &str, commitment_id: &str) -> AppResult<bool>;

    /// Retract an open or labeled commitment at the athlete's request.
    /// Tenant-scoped. Returns `false` when it was already closed.
    async fn cancel_commitment(&self, tenant_id: &str, commitment_id: &str) -> AppResult<bool>;
}

/// What one athlete still has to be counted or told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Unfinished {
    /// The earliest window end among their open commitments; `None` when
    /// none is open.
    pub next_window_end: Option<Timestamp>,
    /// Whether a labeled verdict has not reached them yet.
    pub labeled: bool,
}

impl Unfinished {
    /// What the one row of [`UNFINISHED_COMMITMENTS_SQL`] says.
    pub(crate) fn from_columns(next_window_end: Option<i64>, labeled: i64) -> Self {
        Self {
            next_window_end: next_window_end.and_then(epoch_to_dt),
            labeled: labeled > 0,
        }
    }
}

/// The tenant and the athlete a commitment's verdict routine belongs to;
/// `None` when either id is not a UUID, which names no routine owner.
pub(crate) fn verdict_owner(commitment: &Commitment) -> Option<(Uuid, Uuid)> {
    let tenant = Uuid::parse_str(&commitment.tenant_id).ok()?;
    let owner = Uuid::parse_str(&commitment.user_id).ok()?;
    Some((tenant, owner))
}

/// Build a complete `SELECT` over `athlete_commitments` at compile time.
///
/// The column list lives here and nowhere else, so a column added to
/// [`CommitmentRow`] reaches every read at once and the two backends cannot
/// drift apart on one. Assembled by `concat!` rather than `format!` — the whole
/// statement is a literal by the time it reaches sqlx, so no query text is ever
/// built at runtime and every value still binds as `$n`.
macro_rules! select_commitments {
    ($tail:literal) => {
        concat!(
            "SELECT id, tenant_id, user_id, agent_id, conversation_id, statement, sport, ",
            "target_sessions, window_start, window_end, status, outcome, ",
            "completed_sessions, swept_at, reported_at, created_at, updated_at, ",
            "first_party_only, ai_consent_sources ",
            "FROM athlete_commitments ",
            $tail
        )
    };
}

/// Insert guarded by a duplicate check on the open-commitment key.
///
/// `$n` placeholders throughout: sqlx accepts them on `SQLite` as well as
/// Postgres, and every bind here is a plain `&str`/`i64`, so one statement
/// serves both backends and cannot drift between them. The verdict columns are
/// literal `NULL` because a freshly recorded commitment has no verdict by
/// construction.
pub(crate) const INSERT_COMMITMENT_SQL: &str = r"
    INSERT INTO athlete_commitments (
        id, tenant_id, user_id, agent_id, conversation_id, statement, sport,
        target_sessions, window_start, window_end, status, outcome, completed_sessions,
        swept_at, reported_at, created_at, updated_at, first_party_only, ai_consent_sources
    )
    SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, NULL, NULL, NULL, NULL, $12, $13, $14, $15
    WHERE NOT EXISTS (
        SELECT 1 FROM athlete_commitments
        WHERE tenant_id = $2 AND user_id = $3 AND agent_id = $4
          AND sport = $7 AND target_sessions = $8 AND window_end = $10
          AND status = 'open'
    )
";

/// One athlete's commitments whose window has closed.
pub(crate) const DUE_COMMITMENTS_OF_SQL: &str = select_commitments!(
    "WHERE tenant_id = $1 AND user_id = $2 AND status = 'open' AND window_end <= $3 \
     ORDER BY window_end ASC LIMIT $4"
);

/// One athlete's verdicts still waiting on a route.
pub(crate) const UNREPORTED_COMMITMENTS_OF_SQL: &str = select_commitments!(
    "WHERE tenant_id = $1 AND user_id = $2 AND status = 'labeled' \
     ORDER BY swept_at ASC LIMIT $3"
);

/// One athlete's earliest open window end, and how many verdicts wait.
pub(crate) const UNFINISHED_COMMITMENTS_SQL: &str = r"
    SELECT MIN(CASE WHEN status = 'open' THEN window_end END) AS next_window_end,
           COUNT(CASE WHEN status = 'labeled' THEN 1 END) AS labeled
    FROM athlete_commitments
    WHERE tenant_id = $1 AND user_id = $2 AND status IN ('open', 'labeled')
";

/// The reconcile's cross-tenant scan for athletes with something unfinished.
pub(crate) const UNFINISHED_ATHLETES_SQL: &str = r"
    SELECT DISTINCT tenant_id, user_id
    FROM athlete_commitments
    WHERE status IN ('open', 'labeled')
    ORDER BY tenant_id, user_id
";

/// A user's open commitments, soonest window first.
pub(crate) const LIST_OPEN_COMMITMENTS_SQL: &str = select_commitments!(
    "WHERE tenant_id = $1 AND user_id = $2 AND status = 'open' \
     AND (first_party_only = FALSE OR $4) ORDER BY window_end ASC LIMIT $3"
);

/// Record the sweep verdict. The `status = 'open'` predicate makes a racing
/// second sweep a zero-row no-op instead of a double count. The stamp only
/// tightens: the verdict counts sessions the commitment did not quote. For
/// the same reason the row names the count's consent sources (`$7`) beside
/// its own (carnet#1157). A list the column already holds is not appended
/// again, so the column stays bounded by the consent keys; the reader drops
/// any repeats.
pub(crate) const RECORD_VERDICT_SQL: &str = r"
    UPDATE athlete_commitments
    SET status = 'labeled', outcome = $1, completed_sessions = $2, swept_at = $3, updated_at = $3,
        first_party_only = CASE WHEN $6 THEN $6 ELSE first_party_only END,
        ai_consent_sources = CASE
            WHEN ai_consent_sources IS NULL THEN $7
            WHEN $7 IS NULL OR (',' || ai_consent_sources || ',') LIKE ('%,' || $7 || ',%')
                THEN ai_consent_sources
            ELSE ai_consent_sources || ',' || $7
        END
    WHERE id = $4 AND tenant_id = $5 AND status = 'open'
";

/// Mark the verdict delivered. Conditional on `labeled` so two reporter passes
/// racing over one row deliver exactly once.
pub(crate) const MARK_REPORTED_SQL: &str = r"
    UPDATE athlete_commitments
    SET status = 'reported', reported_at = $1, updated_at = $1
    WHERE id = $2 AND tenant_id = $3 AND status = 'labeled'
";

/// Close a commitment out without delivering a verdict.
pub(crate) const EXPIRE_COMMITMENT_SQL: &str = r"
    UPDATE athlete_commitments
    SET status = 'expired', updated_at = $1
    WHERE id = $2 AND tenant_id = $3 AND status IN ('open', 'labeled')
";

/// Retract a commitment at the athlete's request.
pub(crate) const CANCEL_COMMITMENT_SQL: &str = r"
    UPDATE athlete_commitments
    SET status = 'cancelled', updated_at = $1
    WHERE id = $2 AND tenant_id = $3 AND status IN ('open', 'labeled')
";

/// Convert epoch seconds to a UTC timestamp.
fn epoch_to_dt(secs: i64) -> Option<Timestamp> {
    Timestamp::from_epoch_seconds(secs).ok()
}

/// Clamp a DB counter (`i64`, always non-negative in our schema) into the `u32`
/// the domain type uses. Saturating rather than `as` so a corrupt huge value can
/// never wrap to a small one.
fn clamp_count(v: i64) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(u32::MAX)
}

/// Map a `''`-for-absent query key back to `Option<String>`.
fn empty_to_none(v: String) -> Option<String> {
    (!v.is_empty()).then_some(v)
}

/// Primitive column values for one `athlete_commitments` row.
///
/// Both backends extract primitives with `try_get` and hand them here, so the
/// enum parsing and the `''` <-> `None` mapping live in exactly one place
/// instead of drifting between `SQLite` and Postgres.
pub(crate) struct CommitmentRow {
    /// `id` column.
    pub id: String,
    /// `tenant_id` column.
    pub tenant_id: String,
    /// `user_id` column.
    pub user_id: String,
    /// `agent_id` column (`''` = no agent on the turn).
    pub agent_id: String,
    /// `conversation_id` column (`''` = not raised in a Pierre conversation).
    pub conversation_id: String,
    /// `statement` column.
    pub statement: String,
    /// `sport` column (`''` = any sport counts).
    pub sport: String,
    /// `target_sessions` column.
    pub target_sessions: i64,
    /// `window_start` epoch seconds.
    pub window_start: i64,
    /// `window_end` epoch seconds.
    pub window_end: i64,
    /// `status` column.
    pub status: String,
    /// `outcome` column, or `None` until swept.
    pub outcome: Option<String>,
    /// `completed_sessions` column, or `None` until swept.
    pub completed_sessions: Option<i64>,
    /// `swept_at` epoch seconds, or `None` until swept.
    pub swept_at: Option<i64>,
    /// `reported_at` epoch seconds, or `None` until reported.
    pub reported_at: Option<i64>,
    /// `created_at` epoch seconds.
    pub created_at: i64,
    /// `updated_at` epoch seconds.
    pub updated_at: i64,
    /// `first_party_only` stamp (carnet#769).
    pub first_party_only: bool,
    /// `ai_consent_sources` column (carnet#1157), NULL for none.
    pub ai_consent_sources: Option<String>,
}

/// Build a [`Commitment`] from extracted row primitives.
///
/// Unknown `status` / `outcome` strings are an error rather than a lenient
/// fallback: a row whose lifecycle state cannot be read is invisible to every
/// scan, and silently defaulting it to `open` would make the sweeper re-count a
/// commitment it had already reported.
pub(crate) fn commitment_from_row(row: CommitmentRow) -> AppResult<Commitment> {
    let status = CommitmentStatus::parse(&row.status)
        .ok_or_else(|| AppError::database(format!("commitment {}: unknown status", row.id)))?;
    let outcome = match row.outcome.as_deref() {
        None => None,
        Some(raw) => Some(CommitmentOutcome::parse(raw).ok_or_else(|| {
            AppError::database(format!("commitment {}: unknown outcome", row.id))
        })?),
    };
    Ok(Commitment {
        id: row.id,
        tenant_id: row.tenant_id,
        user_id: row.user_id,
        agent_id: empty_to_none(row.agent_id),
        conversation_id: empty_to_none(row.conversation_id),
        statement: row.statement,
        sport: empty_to_none(row.sport),
        target_sessions: clamp_count(row.target_sessions),
        window_start: epoch_to_dt(row.window_start).unwrap_or_else(Timestamp::now),
        window_end: epoch_to_dt(row.window_end).unwrap_or_else(Timestamp::now),
        status,
        outcome,
        completed_sessions: row.completed_sessions.map(clamp_count),
        swept_at: row.swept_at.and_then(epoch_to_dt),
        reported_at: row.reported_at.and_then(epoch_to_dt),
        created_at: epoch_to_dt(row.created_at).unwrap_or_else(Timestamp::now),
        updated_at: epoch_to_dt(row.updated_at).unwrap_or_else(Timestamp::now),
        transport_policy: TransportPolicy::from_first_party_only(row.first_party_only),
        ai_consent_sources: consent_sources_from_column(row.ai_consent_sources.as_deref()),
    })
}
