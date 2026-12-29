-- ABOUTME: own_plan_changes_untold — the dates of their own plan an athlete changed that their coach is not told of yet (carnet#2216) (PostgreSQL)
-- ABOUTME: One row per athlete and date, kept until the notice is settled, with a fingerprint of the date before the first change

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- An athlete's change to their own plan applies at once, and their human
-- coach is told once the athlete has stopped changing it, in one notice. Each
-- date a change touches holds a row here from the first change until the
-- notice is settled; a later change to the same date only moves its stamp.
--   tenant_id      the athlete's own tenant; every per-athlete statement is
--                  keyed by it
--   plan_date      the date changed, YYYY-MM-DD
--   was            a fingerprint (SHA-256, hex) of the date's sessions before
--                  the first change: a date back to it was undone and is not
--                  told. Never the sessions themselves
--   changed_at_ms  epoch ms of the last change to the date
-- Additive; no backfill: changes made before this table are not told.
CREATE TABLE IF NOT EXISTS own_plan_changes_untold (
    tenant_id UUID NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    plan_date TEXT NOT NULL,
    was TEXT NOT NULL,
    changed_at_ms BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, user_id, plan_date)
);
