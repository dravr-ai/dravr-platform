-- ABOUTME: user_workout_preferences — the per-user choices about the workouts Dravr writes to a provider calendar (Postgres)
-- ABOUTME: Today one: whether Dravr credits itself in the name of a workout it writes to intervals.icu (carnet#2019)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- One row per user, written the first time the athlete changes a choice; no
-- row reads as every default, and credit_dravr defaults on. Scoped by user_id
-- alone: the choice is the person's, whichever tenant they are signed in to.
CREATE TABLE IF NOT EXISTS user_workout_preferences (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    credit_dravr BOOLEAN NOT NULL DEFAULT TRUE,
    updated_at TIMESTAMPTZ NOT NULL
);
