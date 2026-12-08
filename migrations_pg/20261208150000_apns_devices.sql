-- ABOUTME: apns_devices — the iPhones that receive Dravr's notifications straight from APNs, one row per app installation (PostgreSQL version)
-- ABOUTME: Registered by the native app (PUT /api/notifications/devices/{installation_id}); dravr-commere owns the reads and writes

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- See the matching SQLite migration for the rationale (carnet#1857).
-- Additive only: device_tokens (the Expo-era table) is left as it is.
-- The DDL mirrors dravr-commere v0.16.0's PostgreSQL test schema verbatim.
CREATE TABLE IF NOT EXISTS apns_devices (
    id              TEXT        NOT NULL PRIMARY KEY,
    user_id         TEXT        NOT NULL,
    tenant_id       TEXT        NOT NULL,
    installation_id TEXT        NOT NULL,
    token           TEXT        NOT NULL,
    environment     TEXT        NOT NULL CHECK (environment IN ('sandbox', 'production')),
    alerts_allowed  BOOLEAN     NOT NULL DEFAULT TRUE,
    grant_id        TEXT        NOT NULL,
    active          BOOLEAN     NOT NULL DEFAULT TRUE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(tenant_id, user_id, installation_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_apns_devices_active_token
    ON apns_devices(token) WHERE active = TRUE;
CREATE INDEX IF NOT EXISTS idx_apns_devices_user_tenant_active
    ON apns_devices(user_id, tenant_id) WHERE active = TRUE;
CREATE INDEX IF NOT EXISTS idx_apns_devices_grant ON apns_devices(grant_id);
