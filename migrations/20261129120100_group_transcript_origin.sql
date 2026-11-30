-- ABOUTME: Where each room entry was written — the app or a chat app — so a client can show « via Telegram » (carnet#1860) (SQLite)
-- ABOUTME: Additive and nullable: an entry written before the column, or by the platform itself, names no origin
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

--   origin   'app', or the chat app's channel type ('telegram', 'whatsapp', ...);
--            NULL for an entry the platform wrote on its own and for one
--            written before origins were recorded
ALTER TABLE group_transcript_entries ADD COLUMN origin TEXT; -- idempotency-ok: SQLite has no ADD COLUMN IF NOT EXISTS; sqlx applies each migration exactly once
