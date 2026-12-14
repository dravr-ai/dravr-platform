// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Admin console client for user cohorts — membership set, clear and listing, and the alpha invitation (carnet#2026)
// ABOUTME: Built here, not in the barrel: only the lazy users screen reaches it, so it stays out of the entry bundle

import type { CohortName } from '@pierre/shared-types';
import { axios } from './client';

/// The cohorts a signup code may grant (`UserCohort::granted_without_naming_account`).
/// Staff is granted only to a named account, so the server refuses a code
/// for it.
export const SIGN_UP_COHORTS: readonly CohortName[] = ['alpha'];

/// One membership as `GET /api/admin/cohorts/{cohort}` lists it.
export interface CohortMember {
  user_id: string;
  /// `null` only when the account could not be read
  email: string | null;
  cohort: CohortName;
  granted_at: string;
  /// The first instant it no longer holds; display `until` instead
  until_at: string | null;
  /// The last day it holds, `YYYY-MM-DD` in Montreal; `null` for no end
  until: string | null;
  /// Whether it holds now
  active: boolean;
  granted_by: string | null;
  note: string | null;
}

/// A cohort's members, ended memberships included, earliest grant first.
export interface CohortListing {
  cohort: CohortName;
  members: CohortMember[];
  total: number;
  active: number;
}

/// The end an admin gives a membership: a last day (`YYYY-MM-DD`), `'none'`
/// for no end, or absent for the cohort's default end date.
export interface SetUserCohortRequest {
  until?: string;
  note?: string;
}

/// The React Query key for one cohort's listing. Web-only, like the endpoint.
export const cohortQueryKey = (cohort: CohortName) => ['admin-cohort', cohort] as const;

/// What asking for an alpha invitation did.
export type AlphaInviteResult =
  | { outcome: 'invited'; message: string; email: string; expiresAt: string }
  | {
      /** The address has an account: put it in the cohort directly instead. */
      outcome: 'account_exists';
      message: string;
      email: string;
      userId: string;
      displayName: string | null;
      inAlpha: boolean;
    };

export const cohortsApi = {
  // Super-admin only on the server: alpha lifts reply caps under the fair-use
  // ceiling and decides the founding offer at checkout; staff lifts every cap.

  /**
   * Put the account in `cohort`, or move the end and note of the membership
   * it holds. Always sends a body: the route reads a JSON object.
   */
  async setUserCohort(
    userId: string,
    cohort: CohortName,
    request: SetUserCohortRequest = {},
  ): Promise<{ message: string; member: CohortMember }> {
    const response = await axios.post(`/api/admin/users/${encodeURIComponent(userId)}/cohorts/${encodeURIComponent(cohort)}`, request);
    return { message: response.data.message, member: response.data.data };
  },

  /** Take the account out of `cohort`; `removed` says whether it was in it. */
  async clearUserCohort(
    userId: string,
    cohort: CohortName,
  ): Promise<{ message: string; removed: boolean }> {
    const response = await axios.delete(`/api/admin/users/${encodeURIComponent(userId)}/cohorts/${encodeURIComponent(cohort)}`);
    return { message: response.data.message, removed: response.data.data?.removed === true };
  },

  /** Every member of `cohort`, ended memberships included, earliest grant first. */
  async listCohort(cohort: CohortName): Promise<CohortListing> {
    const response = await axios.get(`/api/admin/cohorts/${encodeURIComponent(cohort)}`);
    const data = response.data?.data;
    // A body without the list is a failed read, never an empty cohort.
    if (!data || !Array.isArray(data.members)) {
      throw new Error('Malformed cohort listing');
    }
    return data as CohortListing;
  },

  /**
   * Invite `email` into the alpha cohort: a single-use link, locked to the
   * address, whose redemption creates the account in the cohort through its
   * default end date. Sending again replaces the earlier link.
   */
  async inviteAlphaTester(email: string): Promise<AlphaInviteResult> {
    const response = await axios.post('/api/admin/alpha-invitations', { email });
    const data = response.data?.data ?? {};
    if (data.outcome === 'account_exists') {
      return {
        outcome: 'account_exists',
        message: response.data.message,
        email: data.email,
        userId: data.user_id,
        displayName: data.display_name ?? null,
        inAlpha: data.in_alpha === true,
      };
    }
    return {
      outcome: 'invited',
      message: response.data.message,
      email: data.email,
      expiresAt: data.expires_at,
    };
  },
};
