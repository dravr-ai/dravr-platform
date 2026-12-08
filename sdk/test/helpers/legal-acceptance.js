// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The ticked Terms and Privacy box a sign-up form sends, for the SDK tests' registrations
// ABOUTME: Versions come from the server's public sign-up config, never a copy kept here (carnet#1081)

'use strict';

/**
 * The `legal_acceptance` a sign-up form sends once its box is ticked, with the
 * versions `serverUrl` publishes. Without it, a registered account owes the
 * acceptance and the hosted sign-in stops on its accept page before any code.
 *
 * @param {string} serverUrl the API origin, e.g. http://localhost:8081
 * @returns {Promise<object>} terms_version, privacy_version, age_16_plus, locale
 */
async function currentLegalAcceptance(serverUrl) {
  const response = await fetch(`${serverUrl.replace(/\/+$/, '')}/api/auth/signup-config`);
  if (!response.ok) {
    throw new Error(`signup-config failed: HTTP ${response.status}`);
  }
  const { legal } = await response.json();
  return {
    terms_version: legal.terms_version,
    privacy_version: legal.privacy_version,
    age_16_plus: true,
    locale: 'en',
  };
}

module.exports = { currentLegalAcceptance };
