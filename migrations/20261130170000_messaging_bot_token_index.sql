-- ABOUTME: messaging_channel_configs.bot_token_index — the bot token's digest keyed under the platform's Index key
-- ABOUTME: Expand only: the token itself is now sealed, so the claimed-identity check looks up this digest instead

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- A channel's bot token (Discord, Telegram) is a full bot credential, sealed
-- under the data key since carnet#1371, so it can no longer be compared in
-- SQL. Whether another tenant already uses a token is answered by its HMAC
-- under the Index key (pierre_database::keyed, domain messaging_bot_token),
-- stored verbatim with its key version. Lookups match it under either live
-- key, or the raw token on a row written before this column and not yet
-- given its digest; the server keys those rows at boot.
ALTER TABLE messaging_channel_configs ADD COLUMN bot_token_index TEXT; -- idempotency-ok: SQLite ADD COLUMN has no IF NOT EXISTS; _sqlx_migrations prevents re-run
CREATE INDEX IF NOT EXISTS idx_messaging_channel_configs_bot_token_index
    ON messaging_channel_configs (channel_type, bot_token_index);
