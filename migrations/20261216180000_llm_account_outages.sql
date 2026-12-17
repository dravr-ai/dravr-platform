-- ABOUTME: When each LLM account ran out and when it came back (SQLite), shared by every instance (carnet#2152)
-- ABOUTME: One row per outage; the row with no recovered_at_ms is the outage the account is in now

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- account is a digest of the credential, never the credential: a key keeps its
-- history when it moves to another position of the chain. The row is global
-- (the platform's own accounts, no tenant). Instants are Unix milliseconds.
-- An answer ends an outage only when its call began after last_refused_at_ms.
-- resets_at_ms is the date the vendor stated, NULL when it stated none.
CREATE TABLE IF NOT EXISTS llm_account_outages (
    id TEXT PRIMARY KEY,
    account TEXT NOT NULL,
    provider TEXT NOT NULL,
    reason TEXT NOT NULL,
    emptied_at_ms INTEGER NOT NULL,
    last_refused_at_ms INTEGER NOT NULL,
    resets_at_ms INTEGER,
    next_check_at_ms INTEGER NOT NULL,
    recovered_at_ms INTEGER
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_llm_account_outages_open
    ON llm_account_outages(account) WHERE recovered_at_ms IS NULL;
