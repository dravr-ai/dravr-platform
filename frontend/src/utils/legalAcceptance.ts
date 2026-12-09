// ABOUTME: What a ticked Terms and Privacy box sends: the versions the server gave, the age confirmed, the language read in
// ABOUTME: And whether a signed-in account is shown the accept screen, one rule for the app shell (carnet#1081)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import {
  LEGAL_ACCEPTANCE_ACTION,
  type LegalAcceptanceInput,
  type LegalRequirement,
  type LegalStatus,
  type User,
} from '@pierre/shared-types';

/** The acceptance a ticked box records for `requirement`, read in `locale`. */
export function legalAcceptanceOf(requirement: LegalRequirement, locale: string): LegalAcceptanceInput {
  return {
    terms_version: requirement.terms_version,
    privacy_version: requirement.privacy_version,
    age_16_plus: true,
    locale,
  };
}

/**
 * Whether `err` is the server refusing an acceptance of versions that are no
 * longer current (or an unconfirmed age): the box must be shown again with
 * the versions re-read from the server.
 */
export function isLegalAcceptanceRefusal(err: unknown): boolean {
  const details = (err as { response?: { data?: { details?: { action?: unknown } } } } | null)
    ?.response?.data?.details;
  return details?.action === LEGAL_ACCEPTANCE_ACTION;
}

/**
 * The legal status to show the accept screen for, or `null` when the screen
 * stays away. Only an explicit `outstanding` shows it, for every account
 * status but suspended (Pending and admin accounts included): a user the
 * server did not resolve it for carries no `legal`. A suspended account and an
 * admin's impersonation are refused by the accept endpoint, so the screen
 * would be a dead end for them.
 *
 * A request the server refuses for what the account owes (403
 * `LegalAcceptanceRequired`) re-reads the session, so the screen comes up
 * with the `legal` it carries (the AuthContext's listener).
 */
export function legalGateStatus(user: User | null, isImpersonating: boolean): LegalStatus | null {
  const legal = user?.legal;
  if (!legal?.outstanding || user?.user_status === 'suspended' || isImpersonating) return null;
  return legal;
}

