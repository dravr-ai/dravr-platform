-- ABOUTME: Gives every device-login admin token an expiry, and records which client started a pending login
-- ABOUTME: Tokens under any other service name keep the lifetime they were minted with (carnet#2223) (SQLite)

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A device login's token lasts 30 days from its mint. One stored with no
-- expiry was minted before that lifetime, so it gets 30 days from this
-- deploy. Only names under 'device-cli:' are a device login's: the prefix is
-- reserved to the device grant, so a service token an automation holds is not
-- among them, and a device login that already has an expiry keeps it.
UPDATE admin_tokens
SET expires_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+30 days')
WHERE service_name LIKE 'device-cli:%' AND expires_at IS NULL;

-- client_address  the address the login was started from, as the server read it
-- client_agent    the program and system that started it, e.g.
--                 'pierre-cli on macOS', never the whole header
-- NULL when the request named neither, and on a login started before these
-- columns. Both go with the row: once its ten minutes are over, a poll for it
-- or the start of the next login deletes it.
ALTER TABLE device_authorization ADD COLUMN client_address TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE device_authorization ADD COLUMN client_agent TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
