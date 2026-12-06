-- ABOUTME: Lets subscriptions.status hold 'paused', the state a provider leaves a trial ended without a card in
-- ABOUTME: Widens the status CHECK only; no row changes (carnet#2024)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A Stripe trial that ends with no payment method pauses the subscription
-- instead of invoicing it. The webhook takes the subscriber back to Starter
-- then, and records the row as 'paused', which the CHECK did not allow.
ALTER TABLE subscriptions
    DROP CONSTRAINT IF EXISTS subscriptions_status_check;
ALTER TABLE subscriptions
    ADD CONSTRAINT subscriptions_status_check
    CHECK (status IN (
        'trialing', 'active', 'past_due', 'canceled',
        'incomplete', 'incomplete_expired', 'unpaid', 'paused'
    ));
