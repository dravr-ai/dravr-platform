-- ABOUTME: Drops device_tokens and push_receipts_pending, the Expo push tables nothing reads or writes since APNs (PostgreSQL)
-- ABOUTME: ONE-WAY: the rows go with the tables; apns_devices (20261208150000) holds every phone registered since carnet#1857

-- SPDX-License-Identifier: MIT OR Apache-2.0
-- Copyright (c) 2026 dravr.ai

-- The React Native app that registered Expo push tokens is retired, and
-- dravr-commere dropped Expo delivery in 0.14.0 (its receipts sweep with it).
-- The native iOS app registers in apns_devices instead. No code in the
-- platform or in dravr-commere reads or writes either table any more; the
-- user reference, export and reset lists no longer name them. ChefFamille
-- approved the drop once S4 landed (carnet#1857). A receipt row names a
-- device row, so the receipts go first.
DROP TABLE IF EXISTS push_receipts_pending;
DROP TABLE IF EXISTS device_tokens;
