-- ABOUTME: signup_codes.cohort and cohort_until — the cohort an admin's code puts whoever redeems it in, and its end (SQLite)
-- ABOUTME: Additive and nullable: every code minted before these columns grants no cohort (carnet#2026)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- An admin may mint a code that also puts each account redeeming it in a
-- user cohort (user_cohorts), such as the alpha testers.
--   cohort        NULL     the code grants no cohort (every row before this)
--                 'alpha'  the value UserCohort stores; checked where the
--                          row is written, not by a CHECK constraint
--   cohort_until  the membership's end instant (RFC3339 UTC), decided when
--                 the code was minted; NULL for no end, and always NULL
--                 while cohort is NULL
ALTER TABLE signup_codes ADD COLUMN cohort TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE signup_codes ADD COLUMN cohort_until TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
