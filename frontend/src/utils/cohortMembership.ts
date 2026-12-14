// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: How the admin console reads and writes a cohort membership's end (carnet#2026)
// ABOUTME: A status sentence from the listing, and the body a save sends: default end, a last day, or none

import type { CohortMember, SetUserCohortRequest } from '../services/api/cohorts';

/** How the admin picks a membership's end. */
export type CohortEndMode = 'default' | 'date' | 'none';

const DATE_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

/** What a membership's state reads as in the console. */
export function describeMembership(member: CohortMember | undefined): string {
  if (!member) return 'Not a member';
  if (!member.active) return member.until ? `Ended ${member.until}` : 'Ended';
  return member.until ? `Member through ${member.until}` : 'Member, no end date';
}

/**
 * The body a save sends: no `until` takes the cohort's default end date,
 * `none` means no end, otherwise the last day the membership holds.
 * `null` when the date mode has no valid date yet.
 */
export function buildCohortRequest(
  mode: CohortEndMode,
  date: string,
  note: string,
): SetUserCohortRequest | null {
  const request: SetUserCohortRequest = {};
  if (mode === 'none') request.until = 'none';
  if (mode === 'date') {
    if (!DATE_PATTERN.test(date)) return null;
    request.until = date;
  }
  if (note.trim()) request.note = note.trim();
  return request;
}
