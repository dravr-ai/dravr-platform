-- ABOUTME: firebase_identity_deletions also queues Sign in with Apple revocations an account deletion could not confirm (SQLite)
-- ABOUTME: kind tells the two apart; an Apple row keeps its refresh token, sealed, until Apple confirms the revocation

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- Deleting an account revokes its Sign in with Apple refresh token at Apple
-- before the account goes (App Store guideline 5.1.1(v)). When Apple refuses
-- or cannot be reached, the deletion still commits, so the token is copied
-- here in the deletion's own transaction and the sweep that retries Firebase
-- identity deletions retries the revocation, with the same backoff and alert.
--
-- kind: 'firebase' (every row before this migration) or 'apple_revocation'.
-- For an Apple row the key column holds Apple's account id (the subject) and
-- firebase_project the Services ID; sealed_token is the refresh token, sealed
-- under the data key with an AAD naming the row's kind and key, never the
-- account. NULL for Firebase rows.
ALTER TABLE firebase_identity_deletions ADD COLUMN kind TEXT NOT NULL DEFAULT 'firebase'; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
ALTER TABLE firebase_identity_deletions ADD COLUMN sealed_token TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
