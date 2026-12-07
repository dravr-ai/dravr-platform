-- ABOUTME: calendar_sources — the personal calendars an athlete lets Dravr read: a Google or Outlook account, or a subscription link (PostgreSQL)
-- ABOUTME: Credentials sealed per row; no event is ever stored, events are read live when Dravr plans (carnet#2035)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- One row per connected source. `kind` is google, microsoft or link,
-- checked in code so a later kind is added without rebuilding the table.
-- `account_id` is the account's stable id at its provider, or for a link
-- the digest of its URL, so the same account or link is stored once per
-- athlete; an athlete may hold several accounts of one kind.
-- `account_hint` is what the athlete recognises: the account's email, or
-- the label they gave a link.
-- access_token, refresh_token and link_url are sealed under the data key
-- with an AAD bound to the row (StoredSecretKind::Calendar*), never stored
-- in the clear. `selected_calendars` holds the provider calendar ids the
-- athlete counts, as a JSON array; their names are read live. `revision`
-- grows on every token write, so a refresh lands only over the row it read
-- (Microsoft rotates refresh tokens, and a lost one is a lost grant).
-- tenant_id is the athlete's tool tenant, and every read and write filters
-- on it with the athlete.
-- Additive; no backfill.
CREATE TABLE IF NOT EXISTS calendar_sources (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    account_id TEXT NOT NULL,
    account_hint TEXT NOT NULL,
    access_token TEXT,
    access_expires_at TIMESTAMPTZ,
    refresh_token TEXT,
    link_url TEXT,
    selected_calendars TEXT NOT NULL DEFAULT '[]',
    revision BIGINT NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'active',
    status_changed_at TIMESTAMPTZ NOT NULL,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    UNIQUE (tenant_id, user_id, kind, account_id)
);

CREATE INDEX IF NOT EXISTS idx_calendar_sources_user
    ON calendar_sources (tenant_id, user_id);
