-- ABOUTME: Keeps on each conversation whether an activity's view opened it, and whether that activity was first-party-only (carnet#769)
-- ABOUTME: ONE-WAY, additive only: two flags with FALSE defaults, backfilled from the activity links that exist when it runs

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A conversation opened from an activity's view is about that activity
-- throughout. Its link in activity_conversations goes when the activity is
-- erased, replaced, unlinked, re-targeted or purged, but the thread keeps what
-- it was: held to a first-party-only activity's terms, and never adopted as
-- the athlete's personal thread. The flags record that on the conversation,
-- set when a link is written and never cleared, so no link delete reaches
-- them. A thread whose link was already gone when this runs is not flagged.

ALTER TABLE chat_conversations ADD COLUMN first_party_only INTEGER NOT NULL DEFAULT 0; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE chat_conversations ADD COLUMN opened_from_activity INTEGER NOT NULL DEFAULT 0; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run

-- Every thread an activity's view opened, by the owner's own link in the
-- conversation's tenant, as the link's writer requires.
UPDATE chat_conversations SET opened_from_activity = 1
WHERE EXISTS (
    SELECT 1 FROM activity_conversations l
    WHERE l.conversation_id = chat_conversations.id
      AND l.tenant_id = chat_conversations.tenant_id
      AND l.user_id = CAST(chat_conversations.user_id AS TEXT)
);

-- Of those, every thread a first-party-only activity opened.
UPDATE chat_conversations SET first_party_only = 1
WHERE EXISTS (
    SELECT 1 FROM activity_conversations l
    WHERE l.conversation_id = chat_conversations.id
      AND l.tenant_id = chat_conversations.tenant_id
      AND l.user_id = CAST(chat_conversations.user_id AS TEXT)
      AND l.first_party_only = 1
);
