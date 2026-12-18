-- ABOUTME: Extra replies (SQLite) — one settings row per payer saying whether extras sell, where they bill and over which period
-- ABOUTME: Also the first attempt of an extra reply's meter event, which bounds Stripe's duplicate window (carnet#1062)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- No tenant_id: extra replies are the payer's, whichever tenant a reply was
-- asked in, as on reply_ledger, so every statement is scoped by user_id.
--
-- It never lives in subscriptions: that table is unique on provider and
-- customer, so a row for the extras subscription would overwrite the plan's.
--
--   enabled           a Plus or Pro payer's opt-in; a coach seat never
--                     reads or writes it (its extras are automatic)
--   monthly_cap_units the most extra replies one billing period may hold;
--                     required while carrier is 'extras', optional on a seat
--   state             off, opening (Stripe asked, outcome not stored yet),
--                     live (sells), closing (sells no more; the subscription
--                     ends once every pending reply is sent)
--   carrier           'extras': the payer's own monthly subscription marked
--                     dravr_kind=extras; 'seat': the metered line on the
--                     coach's plan subscription
--   provider_subscription_id  the extras subscription, or the seat's plan
--   subscription_status       the extras subscription's own; NULL on a seat
--   price_key         the catalogue lookup key it was opened at
--   period_start/end  the extras subscription's current period; NULL on a seat
--   decision_id       the idempotency key of the open, stored before Stripe
--                     is called
--   closed_subscription_id    the last extras subscription ended here, whose
--                     deletion event changes nothing
--   close_requested_at        when the provider was asked to end the
--                     subscription the row names; only an end it dates at or
--                     after this is our own close, an earlier one its dunning
CREATE TABLE IF NOT EXISTS reply_overage_settings (
    user_id TEXT NOT NULL PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0,
    monthly_cap_units INTEGER CHECK (monthly_cap_units IS NULL OR monthly_cap_units > 0),
    state TEXT NOT NULL DEFAULT 'off' CHECK (state IN ('off', 'opening', 'live', 'closing')),
    carrier TEXT CHECK (carrier IN ('extras', 'seat')),
    provider TEXT,
    provider_customer_id TEXT,
    provider_subscription_id TEXT,
    subscription_status TEXT,
    price_key TEXT,
    period_start TEXT,
    period_end TEXT,
    decision_id TEXT,
    closed_subscription_id TEXT,
    closing_since TEXT,
    close_requested_at TEXT,
    last_event_at TEXT,
    last_error TEXT,
    -- Why the provider last refused to open them, while that refusal stands:
    -- a missing payment method is shown to the payer; a meter another
    -- subscription bills is retried by the reconcile once the customer holds
    -- no extras subscription but the one the row names.
    refused_for TEXT CHECK (refused_for IN ('no_payment_method', 'meter_in_use', 'other')),
    updated_at TEXT NOT NULL,
    CHECK (carrier IS NULL OR carrier <> 'extras' OR monthly_cap_units IS NOT NULL)
);

-- The sweep reads the rows still moving, and the live rows its account may
-- no longer call for, oldest write first: one partial index per arm.
CREATE INDEX IF NOT EXISTS idx_reply_overage_settings_unsettled
    ON reply_overage_settings(state) WHERE state IN ('opening', 'closing');
CREATE INDEX IF NOT EXISTS idx_reply_overage_settings_live
    ON reply_overage_settings(updated_at) WHERE state = 'live';

-- A webhook finds the row by the subscription it names.
CREATE UNIQUE INDEX IF NOT EXISTS idx_reply_overage_settings_subscription
    ON reply_overage_settings(provider, provider_subscription_id)
    WHERE provider_subscription_id IS NOT NULL;

-- Stripe drops a repeated meter event only within 24 hours of the first, so
-- an extra reply is never sent again once 20 hours have passed since its
-- first attempt.
ALTER TABLE reply_ledger ADD COLUMN first_attempt_at TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run

-- The sweep reads the extra replies due to be sent.
CREATE INDEX IF NOT EXISTS idx_reply_ledger_due
    ON reply_ledger(due_at) WHERE due_at IS NOT NULL;
