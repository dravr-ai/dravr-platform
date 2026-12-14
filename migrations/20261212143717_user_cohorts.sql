-- ABOUTME: Per-user cohort membership (SQLite) — a named group an admin puts an account in, with an optional end (carnet#2026)
-- ABOUTME: until_at is the first instant the membership no longer holds; NULL means it never ends

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- One row per (account, cohort). The cohort is free text checked by the
-- application's UserCohort enum, not by a CHECK constraint. A member is in
-- the cohort while until_at is NULL or still ahead; the end date an admin
-- types is stored as the start of the next day in Montreal. granted_at is
-- the first grant and survives a later one. Cohorts never touch users.tier.
CREATE TABLE IF NOT EXISTS user_cohorts (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    cohort TEXT NOT NULL,
    granted_at TEXT NOT NULL,
    until_at TEXT,
    granted_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    note TEXT,
    PRIMARY KEY (user_id, cohort)
);

CREATE INDEX IF NOT EXISTS idx_user_cohorts_granted_by
    ON user_cohorts(granted_by);

-- The reminder scan reads one cohort's rows ending in a window.
CREATE INDEX IF NOT EXISTS idx_user_cohorts_cohort_until_at
    ON user_cohorts(cohort, until_at);
