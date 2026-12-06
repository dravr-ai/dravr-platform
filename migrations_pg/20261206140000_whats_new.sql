-- ABOUTME: What's New (PostgreSQL): each person's email choice, its append-only consent receipts, and the published posts
-- ABOUTME: Also admits product_updates in notification_preferences' category CHECK, re-created under the same name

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
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    email_frequency TEXT NOT NULL DEFAULT 'off'
        CHECK (email_frequency IN ('off', 'launches', 'weekly')),
    ask_seen_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL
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
    id BIGSERIAL PRIMARY KEY,
    tenant_id UUID NOT NULL,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    email_frequency TEXT NOT NULL
        CHECK (email_frequency IN ('off', 'launches', 'weekly')),
    source TEXT NOT NULL
        CHECK (source IN ('settings', 'in_app_ask', 'signup', 'invitation',
                          'unsubscribe_link', 'account_reset')),
    surface TEXT NOT NULL CHECK (surface IN ('web', 'ios', 'email', 'server')),
    locale TEXT,
    wording_version TEXT,
    occurred_at TIMESTAMPTZ NOT NULL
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
    id UUID PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('weekly', 'launch')),
    week TEXT NOT NULL,
    content TEXT NOT NULL,
    published_at TIMESTAMPTZ NOT NULL,
    published_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL,
    email_broadcasts TEXT
);

CREATE INDEX IF NOT EXISTS idx_whats_new_posts_published
    ON whats_new_posts (published_at, id);

-- A published post's in-app notice goes out under the product_updates
-- category, which a person can switch off like any other. The constraint
-- 20260826000007 named notification_preferences_category_check is replaced
-- under the same name, so the table keeps one category CHECK and a violation
-- reports it by name on both backends. Every stored row satisfies the new
-- constraint, which only adds a value.
ALTER TABLE notification_preferences
    DROP CONSTRAINT IF EXISTS notification_preferences_category_check;
ALTER TABLE notification_preferences
    ADD CONSTRAINT notification_preferences_category_check
    CHECK (category IN ('training', 'recovery', 'coach', 'achievement', 'system', 'ai', 'reminders', 'product_updates'));
