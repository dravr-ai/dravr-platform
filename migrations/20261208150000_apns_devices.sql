-- ABOUTME: apns_devices — the iPhones that receive Dravr's notifications straight from APNs, one row per app installation (SQLite)
-- ABOUTME: Registered by the native app (PUT /api/notifications/devices/{installation_id}); dravr-commere owns the reads and writes

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- carnet#1857. One row per (tenant, user, installation): the installation id
-- is the app's identifierForVendor, stable across token rotation, so a new
-- token updates the row in place. A token is one physical install, so at
-- most one active row holds it, whatever the account (the partial unique
-- index). alerts_allowed is whether the person lets the app show alerts: a
-- device that refuses them is never pushed to and never counts as reached.
-- grant_id is the sign-in (refresh-token family) that registered the device;
-- a push skips and deactivates a device whose sign-in has ended.
--
-- Additive only: device_tokens (the Expo-era table) is left as it is.
-- The DDL mirrors dravr-commere v0.16.0's tests/common/mod.rs verbatim.
CREATE TABLE IF NOT EXISTS apns_devices (
    id              TEXT    NOT NULL PRIMARY KEY,
    user_id         TEXT    NOT NULL,
    tenant_id       TEXT    NOT NULL,
    installation_id TEXT    NOT NULL,
    token           TEXT    NOT NULL,
    environment     TEXT    NOT NULL CHECK (environment IN ('sandbox', 'production')),
    alerts_allowed  INTEGER NOT NULL DEFAULT 1,
    grant_id        TEXT    NOT NULL,
    active          INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at      TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE(tenant_id, user_id, installation_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_apns_devices_active_token
    ON apns_devices(token) WHERE active = 1;
CREATE INDEX IF NOT EXISTS idx_apns_devices_user_tenant_active
    ON apns_devices(user_id, tenant_id) WHERE active = 1;
CREATE INDEX IF NOT EXISTS idx_apns_devices_grant ON apns_devices(grant_id);
