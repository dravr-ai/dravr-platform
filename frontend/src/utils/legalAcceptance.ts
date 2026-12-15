// ABOUTME: What a ticked Terms and Privacy box sends: the versions the server gave, the age confirmed, the language read in
// ABOUTME: And whether a signed-in account is shown the accept screen or, when owing is not refused, the dismissible notice (carnet#1081)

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
 * Whether the account's credentials are refused for what it owes. A server
 * that predates the notice period sends no `blocking`: owing is refused then.
 */
function isBlocking(legal: LegalStatus): boolean {
  return legal.blocking ?? legal.outstanding;
}

/**
 * The legal status the account owes, or `null`: only an explicit
 * `outstanding`, for every account status but suspended (Pending and admin
 * accounts included). A user the server did not resolve it for carries no
 * `legal`. A suspended account and an admin's impersonation are refused by
 * the accept endpoint, so asking them would be a dead end.
 */
function owedLegal(user: User | null, isImpersonating: boolean): LegalStatus | null {
  const legal = user?.legal;
  if (!legal?.outstanding || user?.user_status === 'suspended' || isImpersonating) return null;
  return legal;
}

/**
 * The legal status to show the full-screen accept screen for, or `null` when
 * the screen stays away: the account owes an acceptance and none is in force.
 *
 * A request the server refuses for what the account owes (403
 * `LegalAcceptanceRequired`) re-reads the session, so the screen comes up
 * with the `legal` it carries, or with the refusal's own requirement when
 * that read fails (the AuthContext's listener, `legalStatusFromRefusal`).
 */
export function legalGateStatus(user: User | null, isImpersonating: boolean): LegalStatus | null {
  const legal = owedLegal(user, isImpersonating);
  return legal && isBlocking(legal) ? legal : null;
}

/**
 * The legal status to show the dismissible notice for, or `null`: the account
 * owes the versions but is not refused for them. During a bump's notice it is
 * asked until `required.effective_at`; an account that existed before the gate
 * (`ask_only`) is asked with no day.
 */
export function legalNoticeStatus(user: User | null, isImpersonating: boolean): LegalStatus | null {
  const legal = owedLegal(user, isImpersonating);
  return legal && !isBlocking(legal) ? legal : null;
}

/**
 * The status the accept screen comes up with from a refusal alone, when the
 * session could not be re-read: the refusal's own `required`, the account's
 * last known acceptance (`previous`), owed and refused.
 */
export function legalStatusFromRefusal(required: LegalRequirement, previous: LegalStatus | undefined): LegalStatus {
  return { required, accepted: previous?.accepted ?? null, outstanding: true, blocking: true };
}

/** The sessionStorage key a dismissed notice of `required` is held under. */
export const LEGAL_NOTICE_DISMISSED_KEY = 'dravr.legalNoticeDismissed';

/** The versions a dismissal names, so a later bump asks again. */
function noticeVersions(required: LegalRequirement): string {
  return `${required.terms_version}/${required.privacy_version}`;
}

/** Whether the notice of `required` was dismissed in this browser session. */
export function legalNoticeDismissed(required: LegalRequirement): boolean {
  try {
    return sessionStorage.getItem(LEGAL_NOTICE_DISMISSED_KEY) === noticeVersions(required);
  } catch {
    return false;
  }
}

/** Dismiss the notice of `required` for the rest of this browser session. */
export function dismissLegalNotice(required: LegalRequirement): void {
  try {
    sessionStorage.setItem(LEGAL_NOTICE_DISMISSED_KEY, noticeVersions(required));
  } catch {
    // Storage refused: the notice is dismissed for this page only.
  }
}
