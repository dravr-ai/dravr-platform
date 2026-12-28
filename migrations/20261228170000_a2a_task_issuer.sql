-- ABOUTME: Records the credential each A2A task was made with: its OAuth client and its consent grant (SQLite)
-- ABOUTME: NULL marks a task from before it, readable by its athlete through Dravr's own apps only (carnet#2196)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- issuer_client_id  the OAuth client whose token asked for the task: the
--                   application an athlete connected, or the A2A client of a
--                   client-credentials token. The A2A server serves a task to
--                   the client that made it.
-- issuer_grant_id   the consent grant that token was minted under, when it
--                   was minted under one. Kept as a record of the consent the
--                   task ran on; no read is decided by it.
-- NULL on both for a task written before these columns, whose client was
-- never recorded: Dravr's own apps still read it, no other client does.
-- Additive and nullable; no backfill, since the client cannot be derived.
ALTER TABLE a2a_tasks ADD COLUMN issuer_client_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE a2a_tasks ADD COLUMN issuer_grant_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
