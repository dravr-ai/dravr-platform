// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own cohort wire shape — GET /api/me/cohort, read by Home's alpha banner (carnet#2026)
// ABOUTME: With its parser, so a malformed body is an error rather than a banner naming a wrong day

/** Every cohort the server knows (`UserCohort::ALL` in pierre-core), in its listing order. */
export const COHORT_NAMES = ['alpha', 'staff', 'founding_coach'] as const;

/** A cohort as the server names it (`UserCohort` in pierre-core). */
export type CohortName = (typeof COHORT_NAMES)[number];

/** `GET /api/me/cohort`: the cohort the athlete is known by, its last day, whether it holds now, and the founding offer. */
export interface OwnCohort {
  /** The cohort; null when the account is in none. An alpha tester who is also staff reads `alpha`. */
  cohort: CohortName | null;
  /** The last day it holds, `YYYY-MM-DD` in Montreal; null for no end, or no cohort. */
  until: string | null;
  /** Whether it holds now. An ended membership keeps its cohort with `active: false`. */
  active: boolean;
  /** Whether an athlete plan bought now carries the founding offer for alpha testers (carnet#1062). */
  founding_offer: boolean;
}

const CIVIL_DATE = /^\d{4}-\d{2}-\d{2}$/;

/** Read a `/api/me/cohort` body, or null when it is not one. */
export function parseOwnCohort(body: unknown): OwnCohort | null {
  if (typeof body !== 'object' || body === null || Array.isArray(body)) return null;
  const { cohort, until, active, founding_offer } = body as Record<string, unknown>;
  if (cohort !== null && (typeof cohort !== 'string' || !(COHORT_NAMES as readonly string[]).includes(cohort))) return null;
  if (until !== null && (typeof until !== 'string' || !CIVIL_DATE.test(until))) return null;
  if (typeof active !== 'boolean' || typeof founding_offer !== 'boolean') return null;
  return { cohort: cohort as CohortName | null, until: until as string | null, active, founding_offer };
}

/**
 * The last day Home's alpha banner names, or null when there is no banner:
 * only an alpha membership that holds now and has an end shows one.
 */
export function alphaBannerUntil(own: OwnCohort | null | undefined): string | null {
  if (!own || own.cohort !== 'alpha' || !own.active) return null;
  return own.until;
}
