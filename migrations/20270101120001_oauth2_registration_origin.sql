-- ABOUTME: Counts the unused OAuth client registrations each address makes a day, under a keyed digest (SQLite)
-- ABOUTME: Names on each registration the count it holds, which its first authorization gives back (carnet#2226)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- oauth2_clients.registered_from
--                  the keyed digest of the address (an IPv6 /64) that
--                  registered the client, never the address. NULL on a client
--                  this column predates, and on one no anonymous caller made:
--                  a metadata document client, a provisioned one.
-- oauth2_clients.registered_on
--                  the UTC day it was counted on, in days since 1970-01-01.
-- oauth2_registration_days.unused
--                  the clients `origin` registered on `day` that no user has
--                  authorized, those deleted since included.
-- An authorization server protocol table, like oauth2_clients: written before
-- any user is known, so it holds no user or tenant.
-- Additive and nullable; no backfill, since the address was never recorded.
ALTER TABLE oauth2_clients ADD COLUMN registered_from TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE oauth2_clients ADD COLUMN registered_on INTEGER; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run

CREATE TABLE IF NOT EXISTS oauth2_registration_days (
    origin TEXT NOT NULL,
    day INTEGER NOT NULL,
    unused INTEGER NOT NULL,
    PRIMARY KEY (origin, day)
);
