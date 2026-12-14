// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the admin console's cohort client (carnet#2026) — the routes, bodies and answers of set, clear, list and the alpha invitation
// ABOUTME: Also pins the end a cohort save sends and how a membership reads in the console

import { describe, it, expect, vi, afterEach } from 'vitest';
import type { AxiosResponse } from 'axios';

import { cohortsApi } from '../cohorts';
import { axios } from '../client';
import { buildCohortRequest, describeMembership } from '../../../utils/cohortMembership';

function answer(data: unknown): AxiosResponse {
  return { data, status: 200, statusText: 'OK', headers: {}, config: {} } as AxiosResponse;
}

const MEMBER = {
  user_id: 'user-42',
  email: 'athlete@example.com',
  cohort: 'alpha' as const,
  granted_at: '2026-12-12T15:00:00Z',
  until_at: '2027-02-01T05:00:00Z',
  until: '2027-01-31',
  active: true,
  granted_by: 'admin-1',
  note: null,
};

afterEach(() => {
  vi.restoreAllMocks();
});

describe('admin cohort client', () => {
  it('puts an account in a cohort, always sending a JSON body', async () => {
    const post = vi
      .spyOn(axios, 'post')
      .mockResolvedValue(answer({ success: true, message: 'in alpha', data: MEMBER }));

    const result = await cohortsApi.setUserCohort('user-42', 'alpha');

    expect(post).toHaveBeenCalledWith('/api/admin/users/user-42/cohorts/alpha', {});
    expect(result).toEqual({ message: 'in alpha', member: MEMBER });

    await cohortsApi.setUserCohort('user-42', 'alpha', { until: 'none', note: 'staff list' });
    expect(post).toHaveBeenLastCalledWith('/api/admin/users/user-42/cohorts/alpha', {
      until: 'none',
      note: 'staff list',
    });
  });

  it('takes an account out of a cohort and reports whether it was in it', async () => {
    const del = vi.spyOn(axios, 'delete').mockResolvedValue(
      answer({ success: true, message: 'removed', data: { removed: true } }),
    );

    expect(await cohortsApi.clearUserCohort('user-42', 'alpha')).toEqual({ message: 'removed', removed: true });
    expect(del).toHaveBeenCalledWith('/api/admin/users/user-42/cohorts/alpha');
  });

  it('lists a cohort, and treats a body without members as a failed read', async () => {
    const listing = { cohort: 'alpha', members: [MEMBER], total: 1, active: 1 };
    const get = vi.spyOn(axios, 'get').mockResolvedValue(answer({ success: true, data: listing }));

    expect(await cohortsApi.listCohort('alpha')).toEqual(listing);
    expect(get).toHaveBeenCalledWith('/api/admin/cohorts/alpha');

    get.mockResolvedValue(answer({ success: true, data: { cohort: 'alpha' } }));
    await expect(cohortsApi.listCohort('alpha')).rejects.toThrow('Malformed cohort listing');
  });

  it('invites an alpha tester, or names the account the address already has', async () => {
    const post = vi.spyOn(axios, 'post').mockResolvedValue(
      answer({
        success: true,
        message: 'Alpha invitation sent',
        data: { outcome: 'invited', email: 'new@example.com', expires_at: '2026-12-19T00:00:00Z' },
      }),
    );

    expect(await cohortsApi.inviteAlphaTester('new@example.com')).toEqual({
      outcome: 'invited',
      message: 'Alpha invitation sent',
      email: 'new@example.com',
      expiresAt: '2026-12-19T00:00:00Z',
    });
    expect(post).toHaveBeenCalledWith('/api/admin/alpha-invitations', { email: 'new@example.com' });

    post.mockResolvedValue(
      answer({
        success: true,
        message: 'This address already has an account',
        data: {
          outcome: 'account_exists',
          email: 'old@example.com',
          user_id: 'user-7',
          display_name: null,
          in_alpha: false,
        },
      }),
    );
    expect(await cohortsApi.inviteAlphaTester('old@example.com')).toEqual({
      outcome: 'account_exists',
      message: 'This address already has an account',
      email: 'old@example.com',
      userId: 'user-7',
      displayName: null,
      inAlpha: false,
    });
  });
});

describe('cohort membership helpers', () => {
  it('sends no until for the default end, none for no end, and the day for a date', () => {
    expect(buildCohortRequest('default', '', '')).toEqual({});
    expect(buildCohortRequest('none', '2027-01-31', ' list ')).toEqual({ until: 'none', note: 'list' });
    expect(buildCohortRequest('date', '2027-01-31', '')).toEqual({ until: '2027-01-31' });
    expect(buildCohortRequest('date', '', '')).toBeNull();
  });

  it('reads a membership as not in it, through a day, with no end, or ended', () => {
    expect(describeMembership(undefined)).toBe('Not a member');
    expect(describeMembership(MEMBER)).toBe('Member through 2027-01-31');
    expect(describeMembership({ ...MEMBER, until: null, until_at: null })).toBe('Member, no end date');
    expect(describeMembership({ ...MEMBER, active: false })).toBe('Ended 2027-01-31');
  });
});
