// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Build-time feature toggles for surfaces not yet shipping (web)
// ABOUTME: VITE_WHATS_NEW_SIGNUP=true opens the sign-up opt-in for What's New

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
