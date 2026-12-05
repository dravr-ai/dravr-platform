-- ABOUTME: Stores the id of the agent that answered on each assistant chat row, so an @mentioned agent's reply is headed with it (carnet#1836)
-- ABOUTME: Additive only: one nullable column; rows written before it, and rows no agent spoke, stay NULL

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A thread heads every assistant bubble with its own agent, but an @mention
-- hands one turn to another agent: that reply spoke as the mentioned agent
-- and the pipeline already knew which. The agent's id is stored, never its
-- title: the title is resolved when the thread is read, in the reader's
-- locale, so a rename or a translation reaches old replies.
ALTER TABLE chat_messages ADD COLUMN answered_by TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
