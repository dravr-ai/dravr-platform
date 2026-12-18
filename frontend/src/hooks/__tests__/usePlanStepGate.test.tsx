// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the plan step's gate — who is asked, the return from Checkout, and what a failed read does
// ABOUTME: Read once per load; never for a support session, a suspended account or an admin; a pending account may retry

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { BillingPlanStep, User } from '@pierre/shared-types';
import { checkoutReturn, usePlanStepGate } from '../usePlanStepGate';

const billing = vi.hoisted(() => ({
  getPlanStep: vi.fn<() => Promise<BillingPlanStep>>(),
}));

vi.mock('../../services/api', () => ({ billingApi: billing }));

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

type Account = Pick<User, 'user_status' | 'role'>;
const ACTIVE: Account = { user_status: 'active', role: 'user' } as Account;
const PENDING: Account = { user_status: 'pending', role: 'user' } as Account;
const HOME = { pathname: '/', search: '' };

const ASKS: BillingPlanStep = { ask: true, reason: null, chosen: null };
const CHOSEN: BillingPlanStep = { ask: false, reason: 'chose_starter', chosen: 'starter' };

describe('checkoutReturn', () => {
  it('reads the two returns from Checkout and nothing else', () => {
    expect(checkoutReturn({ pathname: '/billing', search: '?upgrade=success' })).toBe('success');
    expect(checkoutReturn({ pathname: '/billing', search: '?upgrade=cancel' })).toBe('cancel');
    expect(checkoutReturn({ pathname: '/billing', search: '?upgrade=other' })).toBeNull();
    expect(checkoutReturn({ pathname: '/', search: '?upgrade=success' })).toBeNull();
  });
});

describe('usePlanStepGate', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('draws nothing while the step is read, then asks when the server asks', async () => {
    billing.getPlanStep.mockResolvedValue(ASKS);

    const { result } = renderHook(() => usePlanStepGate(ACTIVE, false, HOME), { wrapper });

    expect(result.current.kind).toBe('loading');
    await waitFor(() => expect(result.current.kind).toBe('ask'));
    expect(billing.getPlanStep).toHaveBeenCalledTimes(1);
  });

  it('opens the app when the account has already settled its plan', async () => {
    billing.getPlanStep.mockResolvedValue(CHOSEN);

    const { result } = renderHook(() => usePlanStepGate(PENDING, false, HOME), { wrapper });

    await waitFor(() => expect(result.current.kind).toBe('none'));
  });

  it.each([
    ['a support session', ACTIVE, true],
    ['a suspended account', { user_status: 'suspended', role: 'user' } as Account, false],
    ['an admin', { user_status: 'active', role: 'admin' } as Account, false],
  ])('never reads the step for %s', (_who, account, impersonating) => {
    const { result } = renderHook(() => usePlanStepGate(account, impersonating, HOME), { wrapper });

    expect(result.current.kind).toBe('none');
    expect(billing.getPlanStep).not.toHaveBeenCalled();
  });

  it('confirms the payment on the return from a paid Checkout, without reading the step', () => {
    const { result } = renderHook(
      () => usePlanStepGate(PENDING, false, { pathname: '/billing', search: '?upgrade=success' }),
      { wrapper },
    );

    expect(result.current.kind).toBe('confirming');
    expect(billing.getPlanStep).not.toHaveBeenCalled();
  });

  it('asks again after a cancelled Checkout', async () => {
    billing.getPlanStep.mockResolvedValue(ASKS);

    const { result } = renderHook(
      () => usePlanStepGate(PENDING, false, { pathname: '/billing', search: '?upgrade=cancel' }),
      { wrapper },
    );

    await waitFor(() => expect(result.current.kind).toBe('ask'));
  });

  it('lets an active account into the app when the step cannot be read', async () => {
    billing.getPlanStep.mockRejectedValue(new Error('offline'));

    const { result } = renderHook(() => usePlanStepGate(ACTIVE, false, HOME), { wrapper });

    await waitFor(() => expect(result.current.kind).toBe('none'), { timeout: 5_000 });
  });

  it('offers a pending account a retry when the step cannot be read', async () => {
    billing.getPlanStep.mockRejectedValue(new Error('offline'));

    const { result } = renderHook(() => usePlanStepGate(PENDING, false, HOME), { wrapper });

    await waitFor(() => expect(result.current.kind).toBe('failed'), { timeout: 5_000 });

    billing.getPlanStep.mockResolvedValue(ASKS);
    const gate = result.current;
    if (gate.kind !== 'failed') throw new Error('bug: the gate left the failed state on its own');
    gate.retry();

    await waitFor(() => expect(result.current.kind).toBe('ask'));
  });
});
