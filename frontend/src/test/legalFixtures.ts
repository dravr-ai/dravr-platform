// ABOUTME: The legal requirement and statuses the sign-up forms and the accept screen are tested against (carnet#1081)
// ABOUTME: Test-only stand-ins for what GET /api/auth/signup-config and the session carry; the app itself reads the server's

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import type { LegalRequirement, LegalStatus, SignupConfig } from '@pierre/shared-types';

export const LEGAL_REQUIREMENT: LegalRequirement = {
  terms_version: '2026-11-06',
  privacy_version: '2026-11-23',
  min_age: 16,
  terms_url: 'https://dravr.ai/terms',
  privacy_url: 'https://dravr.ai/privacy',
  effective_at: '2026-12-08',
};

/** An open sign-up config, no bot check, carrying the legal requirement. */
export const OPEN_SIGNUP_CONFIG: SignupConfig = {
  open: true,
  open_with_code: true,
  turnstile_site_key: null,
  legal: LEGAL_REQUIREMENT,
};

/** What a ticked box sends for `LEGAL_REQUIREMENT`, read in English. */
export const LEGAL_ACCEPTANCE_EN = {
  terms_version: LEGAL_REQUIREMENT.terms_version,
  privacy_version: LEGAL_REQUIREMENT.privacy_version,
  age_16_plus: true,
  locale: 'en',
};

/** An account that never accepted. */
export const NEVER_ACCEPTED: LegalStatus = {
  required: LEGAL_REQUIREMENT,
  accepted: null,
  outstanding: true,
  blocking: true,
};

/** An account that accepted older versions. */
export const ACCEPTED_OLDER: LegalStatus = {
  required: LEGAL_REQUIREMENT,
  accepted: { terms_version: '2026-01-01', privacy_version: '2026-01-01', accepted_at: '2026-02-01T10:00:00+00:00' },
  outstanding: true,
  blocking: true,
};

/** An account that accepted older versions still in force: a bump's notice runs. */
export const IN_NOTICE: LegalStatus = { ...ACCEPTED_OLDER, blocking: false };

/** An account that existed before the gate and never accepted: asked with no day, never refused. */
export const ASK_ONLY: LegalStatus = {
  required: { ...LEGAL_REQUIREMENT, effective_at: null },
  accepted: null,
  outstanding: true,
  blocking: false,
  ask_only: true,
};

/** An account whose acceptance is current. */
export const ACCEPTED_CURRENT: LegalStatus = {
  required: LEGAL_REQUIREMENT,
  accepted: {
    terms_version: LEGAL_REQUIREMENT.terms_version,
    privacy_version: LEGAL_REQUIREMENT.privacy_version,
    accepted_at: '2026-12-07T10:00:00+00:00',
  },
  outstanding: false,
  blocking: false,
};
