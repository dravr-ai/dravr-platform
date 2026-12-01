-- ABOUTME: session_landing_jobs — each workout a live write landed, recorded before the write returns and run as its own delivery
-- ABOUTME: Also garmin_push_inbox.enqueue_seq, the bounded re-enqueue count of a batch delivered through Cloud Tasks (carnet#1352)
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A live write (a Garmin push, a webhook-driven read, a chat turn's read, a
-- phone's health sync) that lands a workout hands it to the landing sink:
-- the coach's reaction, the routines that run after an activity, the
-- per-session digest. That used to run on a spawned task after the write
-- returned, so under Cloud Run's request-based CPU it was throttled, and an
-- instance reaped before it ran lost the landing for good: a re-ingest finds
-- the workout already held and lands nothing.
--
-- The landing is now written here before the write returns, then run inside
-- a Cloud Tasks delivery (or on the in-process tracker locally) under a lease,
-- and deleted once it ran. A sweep re-enqueues a row nobody ran, counting each
-- enqueue in enqueue_seq so a row is given up on after a bounded number. The
-- unique key makes recording the same landing twice a no-op. The payload is
-- the landed session as JSON, no record content beyond its id, start, sport
-- and moving time.
CREATE TABLE IF NOT EXISTS session_landing_jobs (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    activity_id TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    leased_until_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    enqueue_seq INTEGER NOT NULL DEFAULT 0,
    UNIQUE (tenant_id, user_id, provider, activity_id)
);

CREATE INDEX IF NOT EXISTS idx_session_landing_jobs_due
    ON session_landing_jobs(leased_until_ms, created_at_ms);

-- Where batches are delivered through Cloud Tasks, the route parks the row
-- due now and enqueues it; a backoff retry and the sweep enqueue it again
-- under the next sequence, which names the task, so a name the queue has
-- spent is never reused.
ALTER TABLE garmin_push_inbox ADD COLUMN enqueue_seq INTEGER NOT NULL DEFAULT 0; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
