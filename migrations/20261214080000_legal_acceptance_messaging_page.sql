-- ABOUTME: Lets a terms receipt name 'messaging_page', the hosted accept page a chat card links to
-- ABOUTME: Widens the source CHECK by rebuilding the table (SQLite cannot alter a CHECK); rows copied unchanged (carnet#1081)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A messaging-only athlete who owes the Terms gets a card in the chat with a
-- one-hour link to a hosted accept page. A receipt records where it was
-- given, and that page is not the link page's sign-up form ('link_page'):
-- receipts outlive the account and cannot be corrected, so the page has its
-- own source from the first acceptance.
--
-- SQLite cannot alter a CHECK, so the table is rebuilt the way
-- 20261206160000 rebuilds subscriptions: same shape with the wider CHECK,
-- every receipt copied with its id, swap, index recreated. Every statement is
-- re-runnable.
DROP TABLE IF EXISTS legal_acceptance_events_new;

CREATE TABLE IF NOT EXISTS legal_acceptance_events_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL,
    terms_version TEXT NOT NULL,
    privacy_version TEXT NOT NULL,
    age_16_plus INTEGER NOT NULL CHECK (age_16_plus = 1),
    source TEXT NOT NULL
        CHECK (source IN ('signup', 'invitation', 'link_page', 'gate',
                          'hosted_gate', 'seed', 'messaging_page')),
    surface TEXT NOT NULL
        CHECK (surface IN ('web', 'ios', 'messaging', 'mcp_client', 'server')),
    locale TEXT,
    occurred_at TEXT NOT NULL
);

INSERT INTO legal_acceptance_events_new
    (id, user_id, terms_version, privacy_version, age_16_plus, source, surface,
     locale, occurred_at)
SELECT id, user_id, terms_version, privacy_version, age_16_plus, source, surface,
       locale, occurred_at
FROM legal_acceptance_events;

DROP TABLE legal_acceptance_events; -- idempotency-ok: the rebuild swap, guarded by the copy above

ALTER TABLE legal_acceptance_events_new RENAME TO legal_acceptance_events;

CREATE INDEX IF NOT EXISTS idx_legal_acceptance_events_user
    ON legal_acceptance_events (user_id, id);
