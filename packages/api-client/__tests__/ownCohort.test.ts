// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the athlete's own cohort read — the path Home's alpha banner calls and the shape it accepts (carnet#2026)
// ABOUTME: Runs the real athlete domain over a stub axios, so a body the server never sends is an error, not a banner

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createAthleteApi } from '../src/domains/athlete';

function stubAxios(data: unknown) {
  const get = vi.fn().mockResolvedValue({ data });
  return { get, api: createAthleteApi({ get } as unknown as AxiosInstance) };
}

describe('own cohort read', () => {
  it('reads an alpha membership from /api/me/cohort', async () => {
    const body = { cohort: 'alpha', until: '2027-01-31', active: true, founding_offer: true };
    const { get, api } = stubAxios(body);
    await expect(api.getOwnCohort()).resolves.toEqual(body);
    expect(get).toHaveBeenCalledWith('/api/me/cohort');
  });

  it('reads an account in no cohort', async () => {
    const body = { cohort: null, until: null, active: false, founding_offer: false };
    const { api } = stubAxios(body);
    await expect(api.getOwnCohort()).resolves.toEqual(body);
  });

  it('rejects a body the server never sends', async () => {
    const { api } = stubAxios({ cohort: 'alpha', until: 'soon', active: true, founding_offer: true });
    await expect(api.getOwnCohort()).rejects.toThrow();
    const { api: unsaid } = stubAxios({ cohort: 'alpha', until: '2027-01-31', active: true });
    await expect(unsaid.getOwnCohort()).rejects.toThrow();
  });
});
