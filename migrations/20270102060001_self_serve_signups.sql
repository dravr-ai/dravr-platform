-- ABOUTME: The accounts self-serve sign-up opened lately (SQLite), one dated row each, for the hourly ceiling (carnet#2224)
-- ABOUTME: And, per account, which browser chose its password and the instant its earlier sessions end

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A row names no account and no address: the ceiling needs a count, not who.
-- It is global, as the ceiling is; invitations, signup codes, admin-created
-- and seeded accounts write no row. taken_at_ms is Unix milliseconds; a row
-- older than every window is deleted by the next sign-up.
CREATE TABLE IF NOT EXISTS self_serve_signups (
    id TEXT PRIMARY KEY,
    taken_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_self_serve_signups_taken_at
    ON self_serve_signups(taken_at_ms);

-- Who chose the password of an account opened by a stranger's sign-up: the
-- SHA-256 of a secret that browser keeps, or 'unbound' when no browser is
-- known. NULL for an account opened any other way. Proving the address from
-- any other browser replaces the password.
ALTER TABLE users ADD COLUMN password_browser_hash TEXT; -- idempotency-ok: SQLite has no ADD COLUMN IF NOT EXISTS; brand-new column, PG mirror uses IF NOT EXISTS

-- Unix seconds: a first-party session issued before this instant is refused.
-- NULL refuses none.
ALTER TABLE users ADD COLUMN sessions_end_before INTEGER; -- idempotency-ok: SQLite has no ADD COLUMN IF NOT EXISTS; brand-new column, PG mirror uses IF NOT EXISTS

-- An account waiting with an unproven address predates the column, so the
-- browser that chose its password is not known.
UPDATE users SET password_browser_hash = 'unbound'
WHERE user_status = 'pending' AND email_verified_at IS NULL
    AND password_browser_hash IS NULL;
