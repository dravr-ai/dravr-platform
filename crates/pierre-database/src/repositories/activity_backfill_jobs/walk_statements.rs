// ABOUTME: The statements that move a history walk down its window: a step's progress, its end, its hand-off
// ABOUTME: And the reopen of its API phase a grant owes, or a purge leaves, never under a step still holding the lease

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

pub(crate) const HISTORY_WALK_ROW_SQL: &str = "SELECT outcome, walk_backend \
     FROM activity_backfill_jobs \
     WHERE user_id = $1 AND tenant_id = $2 AND provider = $3 AND kind = $4";

/// The walk row of the kind `$4` names that a step's lease (`$1`, its id)
/// was taken on, the user's (`$2`) in the tenant (`$3`), whoever holds it
/// now.
pub(crate) const LEASED_WALK_ROW_SQL: &str = "SELECT provider, outcome, walk_backend, lease_token \
     FROM activity_backfill_jobs \
     WHERE id = $1 AND user_id = $2 AND tenant_id = $3 AND kind = $4";

/// Adds a landed step to the progress and releases the row for the next
/// step, below where this one reached.
pub(crate) const RECORD_JOB_PROGRESS_SQL: &str = "UPDATE activity_backfill_jobs \
     SET before_ts = $3, months_done = months_done + $4, rows_landed = rows_landed + $5, \
         secs_per_unit = COALESCE($6, secs_per_unit), after_ts = COALESCE($7, after_ts), \
         months_total = COALESCE($8, months_total), \
         attempts = 0, leased_until_ms = 0, lease_token = NULL \
     WHERE id = $1 AND lease_token = $2 AND outcome IS NULL";

/// Adds a walk's last step to the progress and keeps the row, released, as
/// walked. Its wellness copy is done, so no day is kept to resume it from.
pub(crate) const END_HISTORY_WALK_SQL: &str = "UPDATE activity_backfill_jobs \
     SET before_ts = $3, months_done = months_done + $4, rows_landed = rows_landed + $5, \
         secs_per_unit = COALESCE($6, secs_per_unit), after_ts = COALESCE($7, after_ts), \
         months_total = COALESCE($8, months_total), outcome = $9, \
         leased_until_ms = 0, lease_token = NULL, wellness_resume_day = NULL \
     WHERE id = $1 AND lease_token = $2 AND outcome IS NULL \
     RETURNING months_total, months_done, rows_landed, secs_per_unit";

/// Moves a running walk to its API phase ([`super::WalkHandOff`]) and releases it
/// for that phase's first step. The floor is learned again from the grant's
/// profile (`after_ts` NULL), and the pace measured anew (`secs_per_unit`
/// NULL): an API page is not a session read.
pub(crate) const HAND_OFF_HISTORY_WALK_SQL: &str = "UPDATE activity_backfill_jobs \
     SET walk_backend = $3, before_ts = $4, months_done = $5, \
         rows_landed = rows_landed + $6, fetch_limit = $7, after_ts = NULL, \
         secs_per_unit = NULL, attempts = 0, leased_until_ms = 0, lease_token = NULL \
     WHERE id = $1 AND lease_token = $2 AND outcome IS NULL";

/// Owes a walk its API phase through the grant now live beside its session
/// ([`HAND_OFF_HISTORY_WALK_SQL`]'s row), from the one state `$9` names
/// ([`super::ReopenFrom`]): a walk whose session ended alone (walked, no API
/// phase on it), or one a purge left owed a reopen (`$11`, the purged phase)
/// and still is. Only once no step holds its lease at `$10`: a
/// step of a purged phase may still be paging the grant, and a second step
/// beside it would page it twice. Its rows start over at zero, its end
/// having been told; its retry is due at once, whatever a failed step before
/// the purge left; its `created_at_ms` is kept, so the resume sweep takes it
/// on its next pass.
pub(crate) const REOPEN_HISTORY_WALK_SQL: &str = "UPDATE activity_backfill_jobs \
     SET walk_backend = $5, before_ts = $6, months_done = $7, fetch_limit = $8, \
         rows_landed = 0, after_ts = NULL, secs_per_unit = NULL, outcome = NULL, \
         attempts = 0, leased_until_ms = 0, lease_token = NULL, next_attempt_ms = 0 \
     WHERE user_id = $1 AND tenant_id = $2 AND provider = $3 AND kind = $4 \
       AND outcome = $9 AND (walk_backend IS NULL OR outcome = $11) \
       AND leased_until_ms <= $10";

/// Keeps a walk a purge left owed a reopen (`$6`) as walked (`$5`), its
/// session walked alone, once no step holds its lease at `$7`: no grant is
/// live to reopen the phase through, and one connected later reopens it.
pub(crate) const SETTLE_PURGED_HISTORY_WALK_SQL: &str = "UPDATE activity_backfill_jobs \
     SET outcome = $5, walk_backend = NULL, leased_until_ms = 0, lease_token = NULL \
     WHERE user_id = $1 AND tenant_id = $2 AND provider = $3 AND kind = $4 \
       AND outcome = $6 AND leased_until_ms <= $7";

/// The walks (`$1`) a purge left owed a reopen (`$2`) that no step holds at
/// `$3`, oldest first, at most `$4`: across every tenant, as the resume
/// sweep's claim reads.
pub(crate) const PURGED_HISTORY_WALKS_SQL: &str = "SELECT user_id, tenant_id, provider \
     FROM activity_backfill_jobs \
     WHERE kind = $1 AND outcome = $2 AND leased_until_ms <= $3 \
     ORDER BY created_at_ms ASC \
     LIMIT $4";

/// The histories whose walk (`$3`) stopped short of the rows the current
/// capture (`$6`) of the key `$1` would store, at most `$8`: one that ended,
/// at its end (`$4`) or incomplete (`$5`), under `$1` or its pair `$2` while
/// the coverage record of `$1` names an older capture, whether the walk read
/// `$1` or never did (a session walked alone beside the grant, or dead before
/// it handed off to it); or one that ended incomplete reading `$1`, unless
/// the current capture read `$1` whole since. A walk that stopped in the
/// other key's phase is not `$1`'s: it waits for that key to be live.
///
/// The athlete whose walks were asked or failed longest ago comes first, so
/// one whose walk fails every day never takes the turn of those still waiting.
///
/// The athlete's walks under both keys were asked, and failed, by `$7`: one
/// asked or failed since holds the other back, so an athlete whose walk could
/// not start again yet never takes a sweep's turn.
///
/// Only for an athlete who can be read through `$1`: a token row, its
/// connection active and their own when there is one. And only while no walk
/// of `$1` or its pair `$2` is owed to anyone, so one history is read at a
/// time out of the budget every athlete shares.
///
/// Across every tenant, as the resume sweep's claim reads. The tables
/// disagree on the id types on Postgres (`uuid` coverage ids, token user and
/// job tenant, text elsewhere), so each join compares the `uuid` side cast
/// down to text.
pub(crate) const RECAPTURES_OWED_SQL: &str = "SELECT j.user_id, j.tenant_id \
     FROM activity_backfill_jobs j \
     WHERE j.kind = $3 AND j.provider IN ($1, $2) \
       AND (((j.outcome = $4 OR (j.outcome = $5 AND COALESCE(j.walk_backend, $1) = $1)) \
             AND EXISTS (SELECT 1 FROM activity_backfill_coverage c \
                         WHERE CAST(c.user_id AS TEXT) = j.user_id \
                           AND c.tenant_id = j.tenant_id \
                           AND c.provider = $1 AND c.capture_version < $6)) \
            OR (j.outcome = $5 AND COALESCE(j.walk_backend, j.provider) = $1 \
                AND NOT EXISTS (SELECT 1 FROM activity_backfill_coverage w \
                                WHERE CAST(w.user_id AS TEXT) = j.user_id \
                                  AND w.tenant_id = j.tenant_id \
                                  AND w.provider = $1 AND w.capture_version >= $6 \
                                  AND w.hit_feed_end))) \
       AND NOT EXISTS (SELECT 1 FROM activity_backfill_jobs r \
                       WHERE r.kind = $3 AND r.user_id = j.user_id \
                         AND r.tenant_id = j.tenant_id AND r.provider IN ($1, $2) \
                         AND (r.created_at_ms > $7 OR COALESCE(r.ended_at_ms, 0) > $7)) \
       AND EXISTS (SELECT 1 FROM user_oauth_tokens t \
                   WHERE CAST(t.user_id AS TEXT) = j.user_id \
                     AND CAST(t.tenant_id AS TEXT) = CAST(j.tenant_id AS TEXT) \
                     AND t.provider = $1) \
       AND NOT EXISTS (SELECT 1 FROM provider_connections p \
                       WHERE p.user_id = j.user_id \
                         AND p.tenant_id = CAST(j.tenant_id AS TEXT) \
                         AND p.provider = $1 \
                         AND (p.status IN ('revoked', 'needs_reauth') \
                              OR p.connection_type = 'delegated')) \
       AND NOT EXISTS (SELECT 1 FROM activity_backfill_jobs o \
                       WHERE o.kind = $3 AND o.outcome IS NULL \
                         AND (o.provider IN ($1, $2) OR o.walk_backend = $1)) \
     GROUP BY j.user_id, j.tenant_id \
     ORDER BY MAX(CASE WHEN j.ended_at_ms > j.created_at_ms THEN j.ended_at_ms \
                       ELSE j.created_at_ms END) ASC \
     LIMIT $8";

/// Ends a history walk whose last attempt failed, while it is owed: the row
/// is kept, released, as incomplete (`$3`), stamped with when it ended
/// (`$4`), which holds a re-ask off ([`RESUME_INCOMPLETE_HISTORY_WALK_SQL`]).
pub(crate) const FAIL_HISTORY_WALK_SQL: &str = "UPDATE activity_backfill_jobs \
     SET outcome = $3, ended_at_ms = $4, leased_until_ms = 0, lease_token = NULL \
     WHERE id = $1 AND lease_token = $2 AND outcome IS NULL";

/// Owes again the history walk (`$4`) of the pair in the tenant that ended
/// incomplete (`$5`), from where it stopped: its cursor, floor, phase,
/// counters and wellness day are kept, its attempts start over and its retry
/// is due at once, so the resume sweep runs its next step. Only once its
/// failing end is at or before `$6`; an end stamped with no time (a
/// credential that died, or a row ended before ends were stamped) is due at
/// once.
pub(crate) const RESUME_INCOMPLETE_HISTORY_WALK_SQL: &str = "UPDATE activity_backfill_jobs \
     SET outcome = NULL, ended_at_ms = NULL, attempts = 0, leased_until_ms = 0, \
         lease_token = NULL, next_attempt_ms = 0 \
     WHERE user_id = $1 AND tenant_id = $2 AND provider = $3 AND kind = $4 \
       AND outcome = $5 AND (ended_at_ms IS NULL OR ended_at_ms <= $6)";
