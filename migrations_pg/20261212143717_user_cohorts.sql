-- ABOUTME: Per-user cohort membership (PostgreSQL) — a named group an admin puts an account in, with an optional end (carnet#2026)
-- ABOUTME: until_at is the first instant the membership no longer holds; NULL means it never ends

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

CREATE TABLE IF NOT EXISTS user_cohorts (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    cohort TEXT NOT NULL,
    granted_at TIMESTAMPTZ NOT NULL,
    until_at TIMESTAMPTZ,
    granted_by UUID REFERENCES users(id) ON DELETE SET NULL,
    note TEXT,
    PRIMARY KEY (user_id, cohort)
);

CREATE INDEX IF NOT EXISTS idx_user_cohorts_granted_by
    ON user_cohorts(granted_by);

CREATE INDEX IF NOT EXISTS idx_user_cohorts_cohort_until_at
    ON user_cohorts(cohort, until_at);
