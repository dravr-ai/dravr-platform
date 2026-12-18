// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the one plan checkout: the period and currency it bills, the portal a held plan opens, and each refusal's sentence
// ABOUTME: Back from a cancelled checkout it says nothing was charged and drops the parameter

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import type { ReactNode } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { apiRefusal } from '../../../test/apiRefusal';
import { usePlanCheckout } from '../usePlanCheckout';

const billing = vi.hoisted(() => ({
  startCheckout: vi.fn(),
  openPortal: vi.fn(),
}));
vi.mock('../../../services/api', () => ({ billingApi: billing }));

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

/** The 409 a checkout answers for an account that already holds a plan. */
const alreadyHeld = () =>
  apiRefusal(409, {
    code: 'ResourceAlreadyExists',
    message: 'Conflict',
    details: { action: 'open_billing_portal' },
  });

describe('usePlanCheckout', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    window.history.replaceState(null, '', '/billing');
  });
  afterEach(() => {
    window.history.replaceState(null, '', '/');
  });

  it('bills the period and currency chosen, and comes back to the billing page', async () => {
    billing.startCheckout.mockReturnValue(new Promise(() => {}));
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    act(() => result.current.start({ tier: 'athlete_pro', interval: 'year', currency: 'eur' }));

    await waitFor(() => expect(result.current.isPending).toBe(true));
    expect(billing.startCheckout).toHaveBeenCalledWith({
      tier: 'athlete_pro',
      interval: 'year',
      currency: 'eur',
      success_url: `${window.location.origin}/billing?upgrade=success`,
      cancel_url: `${window.location.origin}/billing?upgrade=cancel`,
    });
  });

  it('opens the portal when the account already holds a plan', async () => {
    billing.startCheckout.mockRejectedValue(alreadyHeld());
    billing.openPortal.mockReturnValue(new Promise(() => {}));
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    act(() => result.current.start({ tier: 'athlete_plus', interval: 'month', currency: 'usd' }));

    await waitFor(() =>
      expect(billing.openPortal).toHaveBeenCalledWith({ return_url: `${window.location.origin}/billing` }),
    );
    expect(result.current.isPending).toBe(true);
    expect(result.current.error).toBeNull();
  });

  it('says a plan is already held when the portal cannot open', async () => {
    billing.startCheckout.mockRejectedValue(alreadyHeld());
    // A pending account has no active plan for the portal to open on.
    billing.openPortal.mockRejectedValue(apiRefusal(403, { code: 'AccountPending', message: 'pending' }));
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    act(() => result.current.start({ tier: 'athlete_plus', interval: 'month', currency: 'usd' }));

    await waitFor(() => expect(result.current.error).toBe(i18n.t('billing.plans.alreadySubscribed')));
    expect(result.current.isPending).toBe(false);
  });

  it('opens no portal for a 409 that names no portal action', async () => {
    billing.startCheckout.mockRejectedValue(
      apiRefusal(409, { code: 'ResourceLocked', message: 'This address is held', details: { error: 'held' } }),
    );
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    act(() => result.current.start({ tier: 'athlete_plus', interval: 'month', currency: 'usd' }));

    await waitFor(() => expect(result.current.error).not.toBeNull());
    expect(billing.openPortal).not.toHaveBeenCalled();
    expect(result.current.error).not.toBe(i18n.t('billing.plans.alreadySubscribed'));
  });

  it('says paid plans are not open, in the athlete language', async () => {
    billing.startCheckout.mockRejectedValue(
      apiRefusal(403, {
        code: 'PermissionDenied',
        message: 'Paid plans are not open for this account',
        details: { reason: 'billing_closed' },
      }),
    );
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    act(() => result.current.start({ tier: 'athlete_plus', interval: 'month', currency: 'usd' }));

    await waitFor(() => expect(result.current.error).toBe(i18n.t('billing.plans.closed')));
  });

  it('words any other failure as a checkout that failed', async () => {
    billing.startCheckout.mockRejectedValue(apiRefusal(400, { code: 'InvalidInput' }));
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    act(() => result.current.start({ tier: 'athlete_plus', interval: 'month', currency: 'usd' }));

    await waitFor(() => expect(result.current.error).toBe(i18n.t('shell.billingCheckoutFailed')));
  });

  it('says a cancelled checkout charged nothing, and drops the parameter', async () => {
    window.history.replaceState(null, '', '/billing?upgrade=cancel&tab=usage#plans');
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    await waitFor(() => expect(result.current.notice).toBe(i18n.t('billing.plans.cancelled')));
    expect(window.location.search).toBe('?tab=usage');
    expect(window.location.hash).toBe('#plans');
    expect(result.current.error).toBeNull();
  });

  it('leaves a successful return to the page that confirms the payment', () => {
    window.history.replaceState(null, '', '/billing?upgrade=success');
    const { result } = renderHook(() => usePlanCheckout(), { wrapper });

    expect(result.current.notice).toBeNull();
    expect(window.location.search).toBe('?upgrade=success');
  });
});
