-- ABOUTME: Stores the tenant an answering agent was resolved in beside chat_messages.answered_by, so the reload reads the agent where the live turn did (carnet#1836)
-- ABOUTME: Additive only: one nullable column; rows written before it stay NULL

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- An @mention resolves its agent in the athlete's tenant, which on a shared
-- room is not the tenant the conversation is filed under, so the agent's id
-- alone cannot be read back without crossing a tenant line. The tenant the
-- pipeline resolved it in is stored beside the id, and the reload reads the
-- agent there.
ALTER TABLE chat_messages ADD COLUMN answered_by_tenant_id TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
