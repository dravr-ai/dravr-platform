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

ALTER TABLE chat_conversations ADD COLUMN IF NOT EXISTS first_party_only BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE chat_conversations ADD COLUMN IF NOT EXISTS opened_from_activity BOOLEAN NOT NULL DEFAULT FALSE;

-- Every thread an activity's view opened, by the owner's own link in the
-- conversation's tenant, as the link's writer requires. Re-running sets
-- nothing new.
UPDATE chat_conversations SET opened_from_activity = TRUE
WHERE opened_from_activity = FALSE
  AND EXISTS (
    SELECT 1 FROM activity_conversations l
    WHERE l.conversation_id = chat_conversations.id
      AND l.tenant_id = chat_conversations.tenant_id
      AND l.user_id = CAST(chat_conversations.user_id AS TEXT)
);

-- Of those, every thread a first-party-only activity opened.
UPDATE chat_conversations SET first_party_only = TRUE
WHERE first_party_only = FALSE
  AND EXISTS (
    SELECT 1 FROM activity_conversations l
    WHERE l.conversation_id = chat_conversations.id
      AND l.tenant_id = chat_conversations.tenant_id
      AND l.user_id = CAST(chat_conversations.user_id AS TEXT)
      AND l.first_party_only = TRUE
);
