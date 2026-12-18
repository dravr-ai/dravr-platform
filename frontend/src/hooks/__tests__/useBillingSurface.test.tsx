// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the Usage surface's gate — open on the server's billing switch or on a subscription the account holds
// ABOUTME: Hidden while it reads, hidden on a failed read unless the other read shows it, and never read for the admin console

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { PlansResponse, SubscriptionView } from '@pierre/shared-types';
import { useBillingSurface } from '../useBillingSurface';

const billing = vi.hoisted(() => ({
  getPlans: vi.fn<() => Promise<PlansResponse>>(),
  getSubscription: vi.fn<() => Promise<SubscriptionView | null>>(),
}));

vi.mock('../../services/api', () => ({ billingApi: billing }));

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

function plans(open: boolean): PlansResponse {
  return { open, plans: [], currency: 'usd', currencies: ['usd'], launch_ends_on: null } as PlansResponse;
}

const SUBSCRIPTION = { id: 'sub-1', status: 'active', plan_tier: 'athlete_plus' } as SubscriptionView;

describe('useBillingSurface', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('is hidden and unsettled while both reads are in flight', () => {
    billing.getPlans.mockReturnValue(new Promise(() => {}));
    billing.getSubscription.mockReturnValue(new Promise(() => {}));

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    expect(result.current).toEqual({ shown: false, settled: false });
  });

  it('shows Usage once the server says billing is open', async () => {
    billing.getPlans.mockResolvedValue(plans(true));
    billing.getSubscription.mockReturnValue(new Promise(() => {}));

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    // Open settles it: the subscription read cannot hide it again.
    await waitFor(() => expect(result.current).toEqual({ shown: true, settled: true }));
  });

  it('shows Usage to an account that holds a subscription while billing is closed', async () => {
    billing.getPlans.mockResolvedValue(plans(false));
    billing.getSubscription.mockResolvedValue(SUBSCRIPTION);

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(result.current).toEqual({ shown: true, settled: true }));
  });

  it('stays unsettled while closed billing waits on the subscription read', async () => {
    billing.getPlans.mockResolvedValue(plans(false));
    billing.getSubscription.mockReturnValue(new Promise(() => {}));

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(billing.getPlans).toHaveBeenCalled());
    await waitFor(() => expect(billing.getSubscription).toHaveBeenCalled());
    expect(result.current).toEqual({ shown: false, settled: false });
  });

  it('hides Usage when billing is closed and the account has no subscription', async () => {
    billing.getPlans.mockResolvedValue(plans(false));
    billing.getSubscription.mockResolvedValue(null);

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(result.current).toEqual({ shown: false, settled: true }));
  });

  it('hides Usage when the plans read fails and no subscription is known', async () => {
    billing.getPlans.mockRejectedValue(new Error('network down'));
    billing.getSubscription.mockResolvedValue(null);

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(result.current).toEqual({ shown: false, settled: true }));
  });

  it('hides Usage when both reads fail', async () => {
    billing.getPlans.mockRejectedValue(new Error('network down'));
    billing.getSubscription.mockRejectedValue(new Error('network down'));

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(result.current).toEqual({ shown: false, settled: true }));
  });

  it('shows Usage when the plans read fails but a subscription is known', async () => {
    billing.getPlans.mockRejectedValue(new Error('network down'));
    billing.getSubscription.mockResolvedValue(SUBSCRIPTION);

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(result.current).toEqual({ shown: true, settled: true }));
  });

  it('shows Usage when billing is open even though the subscription read fails', async () => {
    billing.getPlans.mockResolvedValue(plans(true));
    billing.getSubscription.mockRejectedValue(new Error('network down'));

    const { result } = renderHook(() => useBillingSurface(), { wrapper });

    await waitFor(() => expect(result.current).toEqual({ shown: true, settled: true }));
  });

  it('reads nothing for the admin console and answers hidden and settled', () => {
    const { result } = renderHook(() => useBillingSurface(false), { wrapper });

    expect(result.current).toEqual({ shown: false, settled: true });
    expect(billing.getPlans).not.toHaveBeenCalled();
    expect(billing.getSubscription).not.toHaveBeenCalled();
  });
});
