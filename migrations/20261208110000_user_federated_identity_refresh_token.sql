-- ABOUTME: user_federated_identities.refresh_token — the provider refresh token (Apple's) an account's deletion revokes (SQLite)
-- ABOUTME: Sealed under the data key from its first write; NULL for Google and Firebase links and for rows written before it

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- Sign in with Apple issues a refresh token with each sign-in. App Store
-- guideline 5.1.1(v) asks that deleting the account revoke it at Apple, so the
-- newest one is kept on the link it belongs to, sealed with an AAD naming the
-- provider, subject and account. It goes with the row when the account is
-- deleted (ON DELETE CASCADE), after the deletion revoked it.
ALTER TABLE user_federated_identities ADD COLUMN refresh_token TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
