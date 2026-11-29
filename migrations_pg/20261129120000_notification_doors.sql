-- ABOUTME: One notification door per person and room — the app, the room's chat app, or both (carnet#1860) (PostgreSQL)
-- ABOUTME: With what the platform observed there: the last chat activity, and the last check-in answered on the chat
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- One row per person and room, written when they choose a door, when they
-- write or tap a button on the room's chat app, and when they answer the
-- day's check-in there. No row is a person who never chose and was never
-- seen on the chat: the default door applies.
--   tenant_id   the person's own tenant for their personal room, the group's
--               tenant for a group's room; every read is keyed by it
--   room_key    'personal', or the coaching group's id
--   door        'app' | 'chat' | 'both'; NULL while the person never chose
--   chat_active_at_ms               epoch ms of their last message or tap on the chat
--   chat_check_in_answered_at_ms    epoch ms they last answered the check-in on the chat
--   updated_at_ms                   epoch ms of the last write, identical on both engines
CREATE TABLE IF NOT EXISTS notification_doors (
    tenant_id UUID NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    room_key TEXT NOT NULL,
    door TEXT CHECK (door IS NULL OR door IN ('app', 'chat', 'both')),
    chat_active_at_ms BIGINT,
    chat_check_in_answered_at_ms BIGINT,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, user_id, room_key)
);

-- The room's info sheet: every member's door in one group's room.
CREATE INDEX IF NOT EXISTS idx_notification_doors_tenant_room
    ON notification_doors (tenant_id, room_key);
