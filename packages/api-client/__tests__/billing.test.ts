// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the billing domain's plan-step and extra-replies calls: the paths, the verbs and the bodies (carnet#1062)
// ABOUTME: Runs the real billing domain over a stub axios, so a body the server refuses (an unknown field) fails here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import type { BillingPlanStep, BillingPlanStepResult, ExtraRepliesView } from '@pierre/shared-types';
import { createBillingApi } from '../src/domains/billing';

const LIVE_EXTRAS: ExtraRepliesView = {
  state: 'live',
  unavailable_reason: null,
  automatic: false,
  enabled: true,
  monthly_cap: 50,
  cap_required: true,
  used: 12,
  resets_at: '2027-01-14T00:00:00Z',
  unit_price: { usd: 30 },
};

describe('billing domain — plan step', () => {
  it('reads the step from /api/billing/plan-step', async () => {
    const asked: BillingPlanStep = { ask: true, reason: null, chosen: null };
    const get = vi.fn().mockResolvedValue({ data: asked });
    const api = createBillingApi({ get } as unknown as AxiosInstance);

    await expect(api.getPlanStep()).resolves.toEqual(asked);
    expect(get).toHaveBeenCalledWith('/api/billing/plan-step');
  });

  it('puts the choice alone, and answers the step with the account status', async () => {
    const chosen: BillingPlanStepResult = {
      ask: false,
      reason: 'chose_starter',
      chosen: 'starter',
      user_status: 'pending',
    };
    const put = vi.fn().mockResolvedValue({ data: chosen });
    const api = createBillingApi({ put } as unknown as AxiosInstance);

    await expect(api.choosePlanStep('starter')).resolves.toEqual(chosen);
    // The server denies unknown fields: anything beside `choice` is refused.
    expect(put).toHaveBeenCalledWith('/api/billing/plan-step', { choice: 'starter' });
  });
});

describe('billing domain — extra replies', () => {
  it('reads where they stand from /api/billing/extra-replies', async () => {
    const get = vi.fn().mockResolvedValue({ data: LIVE_EXTRAS });
    const api = createBillingApi({ get } as unknown as AxiosInstance);

    await expect(api.getExtraReplies()).resolves.toEqual(LIVE_EXTRAS);
    expect(get).toHaveBeenCalledWith('/api/billing/extra-replies');
  });

  it('puts the opt-in and the cap, and answers the view', async () => {
    const put = vi.fn().mockResolvedValue({ data: LIVE_EXTRAS });
    const api = createBillingApi({ put } as unknown as AxiosInstance);

    await expect(api.setExtraReplies({ enabled: true, monthly_cap: 50 })).resolves.toEqual(LIVE_EXTRAS);
    expect(put).toHaveBeenCalledWith('/api/billing/extra-replies', { enabled: true, monthly_cap: 50 });
  });
});
