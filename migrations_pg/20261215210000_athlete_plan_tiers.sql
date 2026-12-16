-- ABOUTME: Lets users.tier and subscriptions.plan_tier hold 'athlete_plus' and 'athlete_pro', the two plans an athlete buys
-- ABOUTME: Widens the two CHECKs only; no row changes (registre#1062)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- Both CHECKs were declared inline, so PostgreSQL named them. Each is dropped
-- by the column it constrains rather than by a guessed name: DROP CONSTRAINT
-- IF EXISTS on a wrong name passes and leaves the narrow CHECK in force.
DO $$
DECLARE
    narrow RECORD;
BEGIN
    FOR narrow IN
        SELECT con.conrelid::regclass AS tbl, con.conname
        FROM pg_constraint con
        JOIN pg_attribute att
            ON att.attrelid = con.conrelid AND con.conkey = ARRAY[att.attnum]
        WHERE con.contype = 'c'
          AND (con.conrelid, att.attname) IN (
              ('users'::regclass, 'tier'),
              ('subscriptions'::regclass, 'plan_tier')
          )
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', narrow.tbl, narrow.conname);
    END LOOP;
END $$;

ALTER TABLE users
    ADD CONSTRAINT users_tier_check
    CHECK (tier IN ('starter', 'athlete_plus', 'athlete_pro', 'professional', 'enterprise'));
ALTER TABLE subscriptions
    ADD CONSTRAINT subscriptions_plan_tier_check
    CHECK (plan_tier IN ('starter', 'athlete_plus', 'athlete_pro', 'professional', 'enterprise'));
