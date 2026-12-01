-- ABOUTME: An append-only receipt of every grant and withdrawal of a routine that profiles its owner, with the card text shown (PostgreSQL)
-- ABOUTME: The routine row is the switch; this is the proof that outlives it (carnet#1793, carnet#1797)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- The unusual-break routine learns an athlete's own training pattern, which
-- is profiling (Law 25 art. 8.1): it reads nothing until the athlete turns it
-- on from its card. The active routines row is that consent, and pausing or
-- deleting the row withdraws it. A deleted row takes its history with it, so
-- each change also appends one row here, in the same transaction. Nothing
-- reads this table to decide whether a routine runs.
--
-- One row per grant or withdrawal, never updated or deleted while the account
-- exists; an account reset keeps them and appends a withdrawal first. The
-- account's deletion takes its rows with it.
--
--   purpose         what was consented to: 'break_baseline'. No CHECK, so a
--                   later purpose needs no migration
--   event           'granted' or 'withdrawn'
--   source          how it was given: 'card' (Turn on), 'chat_card' (Turn off
--                   in chat), 'settings', 'account_reset', 'reconcile'
--   surface         where a card's button was pressed (web, telegram, ...);
--                   NULL for a pause or a delete in Settings, which names
--                   no surface, and for a write no person made
--   locale, wording on a grant: the language and the full text of the card
--                   the athlete confirmed, as it was drawn; NULL on a
--                   withdrawal
CREATE TABLE IF NOT EXISTS routine_consent_events (
    id BIGSERIAL PRIMARY KEY,
    tenant_id UUID NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    purpose TEXT NOT NULL,
    event TEXT NOT NULL CHECK (event IN ('granted', 'withdrawn')),
    source TEXT NOT NULL,
    surface TEXT,
    locale TEXT,
    wording TEXT,
    occurred_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_routine_consent_events_user
    ON routine_consent_events (tenant_id, user_id, purpose, occurred_at_ms);
