-- no-transaction
-- ABOUTME: Lets users.tier hold 'athlete_plus' and 'athlete_pro', the two plans an athlete buys (registre#1062)
-- ABOUTME: Rebuilds users with foreign keys off (SQLite cannot alter a CHECK), keeping every row, index, trigger and child row
--
-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- SQLite cannot alter a CHECK, so the table is rebuilt: same columns with the
-- wider CHECK, rows copied, swap, indexes and triggers recreated.
--
-- Some 120 foreign keys point at users, most of them ON DELETE CASCADE, and
-- DROP TABLE deletes the table's rows first. With foreign keys on that would
-- empty every child table. `PRAGMA foreign_keys` is a no-op inside a
-- transaction, and sqlx opens one per migration unless the file's first line
-- is the one above. This file therefore turns foreign keys off, opens its own
-- transaction and turns them back on, all on the migrator's connection: the
-- pragma is per connection, so no other one is affected.
--
-- sqlx records the migration after this file has run, outside its
-- transaction. A crash before COMMIT rolls the rebuild back and the file runs
-- again on the old table; a crash after it runs the file again on the new
-- one, which copies the rows once more and lands on the same schema.
PRAGMA foreign_keys = OFF;

BEGIN IMMEDIATE;

DROP TABLE IF EXISTS users_new;

CREATE TABLE IF NOT EXISTS users_new (
    id TEXT PRIMARY KEY,
    email TEXT UNIQUE NOT NULL,
    display_name TEXT,
    password_hash TEXT NOT NULL,
    tier TEXT NOT NULL DEFAULT 'starter' CHECK (tier IN ('starter', 'athlete_plus', 'athlete_pro', 'professional', 'enterprise')),
    tenant_id TEXT,
    is_active INTEGER NOT NULL DEFAULT 1,
    user_status TEXT NOT NULL DEFAULT 'pending' CHECK (user_status IN ('pending', 'active', 'suspended')),
    is_admin INTEGER NOT NULL DEFAULT 0,
    role TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('super_admin', 'admin', 'user')),
    approved_by TEXT,
    approved_at TEXT,
    created_at TEXT NOT NULL,
    last_active TEXT NOT NULL,
    firebase_uid TEXT,
    auth_provider TEXT NOT NULL DEFAULT 'email',
    analytics_consent INTEGER NOT NULL DEFAULT 0,
    analytics_consent_at TEXT,
    locale TEXT NOT NULL DEFAULT 'fr',
    coaching_persona TEXT NOT NULL DEFAULT 'casual',
    manages_roster INTEGER NOT NULL DEFAULT 0,
    timezone TEXT,
    email_verified_at TEXT,
    theme TEXT CHECK (theme IN ('light', 'dark')),
    manages_roster_granted_at TEXT,
    manages_roster_granted_by TEXT,
    coaches_others INTEGER NOT NULL DEFAULT 0
);

INSERT INTO users_new
    (id, email, display_name, password_hash, tier, tenant_id, is_active, user_status, is_admin,
     role, approved_by, approved_at, created_at, last_active, firebase_uid, auth_provider,
     analytics_consent, analytics_consent_at, locale, coaching_persona, manages_roster, timezone,
     email_verified_at, theme, manages_roster_granted_at, manages_roster_granted_by,
     coaches_others)
SELECT id, email, display_name, password_hash, tier, tenant_id, is_active, user_status, is_admin,
       role, approved_by, approved_at, created_at, last_active, firebase_uid, auth_provider,
       analytics_consent, analytics_consent_at, locale, coaching_persona, manages_roster, timezone,
       email_verified_at, theme, manages_roster_granted_at, manages_roster_granted_by,
       coaches_others
FROM users;

DROP TABLE users; -- idempotency-ok: the rebuild swap, guarded by the copy above

ALTER TABLE users_new RENAME TO users;

CREATE INDEX IF NOT EXISTS idx_users_is_active ON users(is_active);
CREATE INDEX IF NOT EXISTS idx_users_status ON users(user_status);
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_firebase_uid ON users(firebase_uid) WHERE firebase_uid IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_users_auth_provider ON users(auth_provider);
CREATE UNIQUE INDEX IF NOT EXISTS idx_users_email_lower ON users (lower(email));

CREATE TRIGGER IF NOT EXISTS trg_users_is_admin_follows_role_insert
AFTER INSERT ON users
FOR EACH ROW
WHEN NEW.role = 'super_admin' OR NEW.is_admin IS NOT (NEW.role = 'admin')
BEGIN
    UPDATE users
    SET role = CASE WHEN NEW.role = 'super_admin' THEN 'admin' ELSE NEW.role END,
        is_admin = (NEW.role IN ('admin', 'super_admin'))
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_users_is_admin_follows_role_update
AFTER UPDATE ON users
FOR EACH ROW
WHEN NEW.role = 'super_admin' OR NEW.is_admin IS NOT (NEW.role = 'admin')
BEGIN
    UPDATE users
    SET role = CASE WHEN NEW.role = 'super_admin' THEN 'admin' ELSE NEW.role END,
        is_admin = (NEW.role IN ('admin', 'super_admin'))
    WHERE id = NEW.id;
END;

COMMIT;

PRAGMA foreign_keys = ON;
