-- ABOUTME: Records where each carried read was first made, and the unknown mark a row carries on (SQLite)
-- ABOUTME: Additive, nullable or defaulted: an old binary ignores all three, and the hold follows the replay window

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- carnet#2041: a read of another member's data holds the owner's free-text
-- writes while the row where it was first made is in the replay window, not
-- until a topic divider. Every row a turn writes carries the turn's reads,
-- replayed ones included, so each link row records where its read began:
--
-- chat_message_members.origin_message_id
--     The row where this read was first made. NULL means this row. No
--     foreign key: a missing origin row fails closed, its row then replays
--     no more.
--
-- chat_messages.unknown_origin_message_id
--     The origin of the oldest unknown mark (carnet#1511 call 36's unknown
--     member) the turn replayed when it wrote this row: a legacy row whose
--     reads no row names, or a row an old binary wrote after one. NULL means
--     none.
--
-- chat_messages.unknown_recorded
--     TRUE on every row the binary that knows the column writes. A platform
--     row still FALSE, after a legacy row whose reads no row names, may have
--     replayed it without saying so, and counts as carrying an unknown mark
--     whose origin is itself.
ALTER TABLE chat_message_members ADD COLUMN origin_message_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE chat_messages ADD COLUMN unknown_origin_message_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE chat_messages ADD COLUMN unknown_recorded BOOLEAN NOT NULL DEFAULT FALSE; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
