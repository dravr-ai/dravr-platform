-- ABOUTME: The reply ledger (PostgreSQL) — one row per reply an athlete asked for and Dravr stored, and whose allowance it drew on
-- ABOUTME: Written in the reply's own transaction; the monthly allowance is the count of a payer's included rows in a period (carnet#1062)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- No tenant_id: an allowance is the payer's, whichever tenant the reply was
-- asked in, so every statement is scoped by payer_user_id or by turn_id.
--
-- turn_id is the key because a recorded turn keeps its id across a resume: a
-- reply written twice would still be one row. asker_user_id clears when the
-- asker's account goes, so a coach's pool keeps its count and names nobody.
--
-- kind: 'included' drew on the allowance; 'lifted' did not count (billing
-- closed for the payer, alpha, or staff); 'over_limit' was a race at the limit
-- and is given away; 'overage' is a reply bought past the allowance.
-- A voided row counts for nothing: the reply never reached the asker.
-- due_at, attempts, last_error and sent_at belong to overage rows only.
CREATE TABLE IF NOT EXISTS reply_ledger (
    turn_id TEXT NOT NULL PRIMARY KEY,
    message_id TEXT NOT NULL UNIQUE,
    asker_user_id UUID REFERENCES users(id) ON DELETE SET NULL,
    payer_user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    period_start TIMESTAMPTZ NOT NULL,
    tier TEXT NOT NULL,
    delivered_at TIMESTAMPTZ NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('included', 'lifted', 'overage', 'over_limit')),
    voided_at TIMESTAMPTZ,
    void_reason TEXT,
    due_at TIMESTAMPTZ,
    attempts INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    sent_at TIMESTAMPTZ
);

-- The allowance count reads one payer's period on every turn.
CREATE INDEX IF NOT EXISTS idx_reply_ledger_payer_period
    ON reply_ledger(payer_user_id, period_start);

CREATE INDEX IF NOT EXISTS idx_reply_ledger_asker
    ON reply_ledger(asker_user_id);
