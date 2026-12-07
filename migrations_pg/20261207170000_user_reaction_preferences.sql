-- ABOUTME: user_reaction_preferences — which of the athlete's workouts the agent reacts to when one syncs (Postgres)
-- ABOUTME: Every activity, key sessions only, or off; key sessions when the athlete chose nothing (carnet#2022)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- One row per user, written the first time the athlete makes the choice; no
-- row reads as 'key'. Scoped by user_id alone: the choice is the person's,
-- whichever tenant they are signed in to.
CREATE TABLE IF NOT EXISTS user_reaction_preferences (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    reactions TEXT NOT NULL DEFAULT 'key' CHECK (reactions IN ('every', 'key', 'off')),
    updated_at TIMESTAMPTZ NOT NULL
);
