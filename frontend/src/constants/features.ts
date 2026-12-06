// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Build-time feature toggles for surfaces not yet shipping (web)
// ABOUTME: VITE_BILLING_ENABLED=true re-exposes the billing UI entry points; VITE_WHATS_NEW_SIGNUP=true the sign-up opt-in

/**
 * Billing is out of scope for the first release. While false, the billing nav
 * entry points (admin Billing tab, user Usage tab) are hidden so the billing
 * UI is unreachable. Defaults to false; set the build-time env var
 * `VITE_BILLING_ENABLED=true` to re-expose the billing surface (the E2E suite
 * does this so the billing UI stays test-covered while it ships disabled).
 */
export const BILLING_ENABLED = import.meta.env.VITE_BILLING_ENABLED === 'true';

/**
 * What's new ships dark behind the per-account `whats_new` flag (carnet#2016),
 * but the sign-up forms come before there is an account to read a flag for:
 * `GET /api/me/features` answers only a signed-in caller. So their opt-in
 * (carnet#2015) waits on this build toggle instead, closed by default; set
 * `VITE_WHATS_NEW_SIGNUP=true` at launch, with the flag's tenant default.
 * Closed, the forms send no `product_updates_email`, so the server still asks
 * the new account in the app once the flag reaches it.
 */
export const WHATS_NEW_SIGNUP_OPT_IN = import.meta.env.VITE_WHATS_NEW_SIGNUP === 'true';
