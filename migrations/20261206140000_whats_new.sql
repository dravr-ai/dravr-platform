-- ABOUTME: What's New (SQLite): each person's email choice, its append-only consent receipts, and the published posts
-- ABOUTME: Also admits product_updates in notification_preferences' category CHECK, by a rebuild since SQLite cannot ALTER one

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- What's New by email (carnet#2015). One row per person, written the first
-- time they answer; no row reads as 'off' with the ask never answered. Scoped
-- by user_id alone: the choice is the person's, whichever tenant they are
-- signed in to.
--
--   email_frequency   'off', 'launches' (major launches only) or 'weekly'
--   ask_seen_at       when they answered the ask on Home or a form that showed
--                     the box; NULL while it was never put to them
CREATE TABLE IF NOT EXISTS product_update_preferences (
    user_id TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    email_frequency TEXT NOT NULL DEFAULT 'off'
        CHECK (email_frequency IN ('off', 'launches', 'weekly')),
    ask_seen_at TEXT,
    updated_at TEXT NOT NULL
);

-- The proof of consent Canada's anti-spam law asks for: every change to the
-- choice appends one row here, in the same transaction as the change. Never
-- updated or deleted while the account exists; an account reset keeps them and
-- appends an 'off' first. The account's deletion takes its rows with it.
--
--   email_frequency   the state the change set
--   source            how it was given: 'settings', 'in_app_ask', 'signup',
--                     'invitation', 'unsubscribe_link', 'account_reset'
--   surface           where: 'web', 'ios', 'email' (an unsubscribe link), or
--                     'server' for a change no person made
--   locale            the language the words were shown in; NULL for a
--                     change no person made
--   wording_version   the version of the words agreed to
--                     (PRODUCT_UPDATES_WORDING_VERSION); NULL as locale is
CREATE TABLE IF NOT EXISTS product_update_consent_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    email_frequency TEXT NOT NULL
        CHECK (email_frequency IN ('off', 'launches', 'weekly')),
    source TEXT NOT NULL
        CHECK (source IN ('settings', 'in_app_ask', 'signup', 'invitation',
                          'unsubscribe_link', 'account_reset')),
    surface TEXT NOT NULL CHECK (surface IN ('web', 'ios', 'email', 'server')),
    locale TEXT,
    wording_version TEXT,
    occurred_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_product_update_consent_events_user
    ON product_update_consent_events (user_id, id);

-- The posts (carnet#2016): product-wide content, the same for every tenant,
-- so no tenant_id. content is the post's JSON in every language it is
-- written in (WhatsNewContent); published_by is the admin who published it,
-- set NULL when that account is deleted; email_broadcasts is the JSON list of
-- the email broadcasts its publish created ({segment, id}), NULL when it was
-- not sent by email (carnet#2017).
CREATE TABLE IF NOT EXISTS whats_new_posts (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('weekly', 'launch')),
    week TEXT NOT NULL,
    content TEXT NOT NULL,
    published_at TEXT NOT NULL,
    published_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at TEXT NOT NULL,
    email_broadcasts TEXT
);

CREATE INDEX IF NOT EXISTS idx_whats_new_posts_published
    ON whats_new_posts (published_at, id);

-- A published post's in-app notice goes out under the product_updates
-- category, which a person can switch off like any other. The CHECK from
-- 20260826000007 does not admit it, and SQLite has no ALTER for a CHECK: the
-- table is copied under the widened constraint, the original dropped, the copy
-- renamed and the index recreated, exactly as 20260826000007 did. Every stored
-- row satisfies the new constraint, which only adds a value. sqlx runs the
-- migration in one transaction and no table references this one by foreign
-- key, so no PRAGMA is needed.
CREATE TABLE IF NOT EXISTS notification_preferences_new (
    id                  TEXT    NOT NULL PRIMARY KEY,
    user_id             TEXT    NOT NULL,
    tenant_id           TEXT    NOT NULL,
    category            TEXT    NOT NULL
                        CONSTRAINT notification_preferences_category_check
                        CHECK (category IN ('training', 'recovery', 'coach', 'achievement', 'system', 'ai', 'reminders', 'product_updates')),
    enabled             INTEGER NOT NULL DEFAULT 1,
    sub_preferences     TEXT,   -- JSON object for granular per-type toggles
    quiet_hours_start   TEXT,   -- HH:MM format
    quiet_hours_end     TEXT,   -- HH:MM format
    timezone            TEXT,
    max_per_day         INTEGER,
    created_at          TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at          TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE(user_id, tenant_id, category)
);
INSERT INTO notification_preferences_new (id, user_id, tenant_id, category, enabled,
    sub_preferences, quiet_hours_start, quiet_hours_end, timezone, max_per_day,
    created_at, updated_at)
  SELECT id, user_id, tenant_id, category, enabled, sub_preferences,
    quiet_hours_start, quiet_hours_end, timezone, max_per_day, created_at, updated_at
  FROM notification_preferences;
DROP TABLE IF EXISTS notification_preferences;
ALTER TABLE notification_preferences_new RENAME TO notification_preferences;

CREATE INDEX IF NOT EXISTS idx_notification_preferences_user_tenant
    ON notification_preferences(user_id, tenant_id);
