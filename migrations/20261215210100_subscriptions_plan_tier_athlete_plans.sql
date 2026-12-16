-- ABOUTME: Lets subscriptions.plan_tier hold 'athlete_plus' and 'athlete_pro', the two plans an athlete buys (registre#1062)
-- ABOUTME: Widens the plan_tier CHECK by rebuilding the table (SQLite cannot alter a CHECK); rows copied unchanged
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- The same rebuild as 20261206160000: same shape with the wider CHECK, rows
-- copied, swap, indexes recreated. Nothing references this table, so it needs
-- no foreign-key handling and stays apart from the users rebuild of
-- 20261215210000. Every statement is re-runnable.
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
    plan_tier TEXT NOT NULL CHECK (plan_tier IN ('starter', 'athlete_plus', 'athlete_pro', 'professional', 'enterprise')),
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
