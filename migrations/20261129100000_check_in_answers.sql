-- ABOUTME: The check-in's tap answers, one per athlete and local day, and the hour each athlete chose for their check-in (SQLite)
-- ABOUTME: Additive: a new table, and a nullable column whose NULL reads as the 08:00 every check-in used before (carnet#1855)
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- The local hour the athlete chose for their check-in, 5 to 23. NULL is an
-- athlete who never chose one: their check-in keeps going out at 08:00.
ALTER TABLE user_check_in_preferences
    ADD COLUMN local_hour INTEGER CHECK (local_hour IS NULL OR (local_hour >= 5 AND local_hour <= 23)); -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run

-- One row per athlete, tenant and local day: the typed answer next to the
-- day's free-text reply. The tenant is the one whose thread the answer's
-- card lands in, the athlete's active tenant.
--   local_date           the athlete's own calendar day, YYYY-MM-DD
--   answer               plan_ok | fatigue | pain_or_ill | detailed
--   legs, energy, pain   the form behind « Je précise… »; NULL on a one-tap answer
--   note                 the athlete's note for their human coach
--   pause                illness | injury | travel
--   conversation_id,
--   message_id           the card posted into the athlete's thread; NULL until posted
--   coach_alerted_at_ms  when the human coach was told; NULL while never told
--   answered_at_ms       the first answer; the card is editable 15 minutes from it
CREATE TABLE IF NOT EXISTS check_in_answers (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    local_date TEXT NOT NULL,
    answer TEXT NOT NULL CHECK (answer IN ('plan_ok', 'fatigue', 'pain_or_ill', 'detailed')),
    legs TEXT CHECK (legs IS NULL OR legs IN ('fresh', 'normal', 'heavy')),
    energy TEXT CHECK (energy IS NULL OR energy IN ('high', 'normal', 'low')),
    pain TEXT CHECK (pain IS NULL OR pain IN ('none', 'light', 'strong')),
    note TEXT,
    pause TEXT CHECK (pause IS NULL OR pause IN ('illness', 'injury', 'travel')),
    conversation_id TEXT,
    message_id TEXT,
    coach_alerted_at_ms INTEGER,
    answered_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (tenant_id, user_id, local_date)
);

-- The athlete's latest answers, newest day first: today's, and the pause
-- standing from the last one.
CREATE INDEX IF NOT EXISTS idx_check_in_answers_user_date
    ON check_in_answers (tenant_id, user_id, local_date DESC);
