-- ABOUTME: Lets subscriptions.status hold 'paused', the state a provider leaves a trial ended without a card in
-- ABOUTME: Widens the status CHECK by rebuilding the table (SQLite cannot alter a CHECK); rows copied unchanged (carnet#2024)
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A Stripe trial that ends with no payment method pauses the subscription
-- instead of invoicing it. The webhook takes the subscriber back to Starter
-- then, and records the row as 'paused', which the CHECK did not allow.
--
-- SQLite cannot alter a CHECK, so the table is rebuilt the way
-- 20260902000003 rebuilds coach_translations: same shape with the wider
-- CHECK, rows copied, swap, indexes recreated. Every statement is re-runnable.
PRAGMA defer_foreign_keys = ON;

DROP TABLE IF EXISTS subscriptions_new;

CREATE TABLE IF NOT EXISTS subscriptions_new (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_customer_id TEXT NOT NULL,
    provider_subscription_id TEXT,
    status TEXT NOT NULL CHECK (status IN (
        'trialing', 'active', 'past_due', 'canceled',
        'incomplete', 'incomplete_expired', 'unpaid', 'paused'
    )),
    plan_tier TEXT NOT NULL CHECK (plan_tier IN ('starter', 'professional', 'enterprise')),
    current_period_start TEXT,
    current_period_end TEXT,
    cancel_at_period_end INTEGER NOT NULL DEFAULT 0,
    canceled_at TEXT,
    trial_end TEXT,
    metadata TEXT,
    created_at TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    last_event_at TEXT,
    UNIQUE (provider, provider_customer_id),
    UNIQUE (provider, provider_subscription_id)
);

INSERT INTO subscriptions_new
    (id, tenant_id, user_id, provider, provider_customer_id, provider_subscription_id,
     status, plan_tier, current_period_start, current_period_end, cancel_at_period_end,
     canceled_at, trial_end, metadata, created_at, updated_at, last_event_at)
SELECT id, tenant_id, user_id, provider, provider_customer_id, provider_subscription_id,
       status, plan_tier, current_period_start, current_period_end, cancel_at_period_end,
       canceled_at, trial_end, metadata, created_at, updated_at, last_event_at
FROM subscriptions;

DROP TABLE subscriptions; -- idempotency-ok: the rebuild swap, guarded by the copy above

ALTER TABLE subscriptions_new RENAME TO subscriptions;

CREATE INDEX IF NOT EXISTS idx_subscriptions_tenant ON subscriptions(tenant_id);
CREATE INDEX IF NOT EXISTS idx_subscriptions_user ON subscriptions(user_id);
CREATE INDEX IF NOT EXISTS idx_subscriptions_status ON subscriptions(status);
CREATE INDEX IF NOT EXISTS idx_subscriptions_period_end ON subscriptions(current_period_end);
