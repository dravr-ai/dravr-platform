// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the page after a paid Checkout — it waits for the webhook, never for the return alone
// ABOUTME: Active on a live plan (and, for a pending account, its activation); a slow wait lets the athlete go on

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { act, render, screen, fireEvent } from '@testing-library/react';
import type { ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { SubscriptionView, User } from '@pierre/shared-types';
import { CONFIRM_POLL_MS, CONFIRM_SLOW_MS, PaymentConfirming } from '../PaymentConfirming';

const api = vi.hoisted(() => ({
  billingApi: { getSubscription: vi.fn<() => Promise<SubscriptionView | null>>() },
  authApi: { getSession: vi.fn<() => Promise<{ user: Partial<User> }>>() },
}));
vi.mock('../../../services/api', () => api);

const auth = vi.hoisted(() => ({
  user: { user_status: 'active' } as Partial<User>,
  updateUser: vi.fn(),
}));
vi.mock('../../../hooks/useAuth', () => ({ useAuth: () => auth }));

function wrap(children: ReactNode) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

const LIVE = { status: 'active', plan_tier: 'athlete_plus' } as SubscriptionView;

/** Lets the page's pending reads settle under fake timers. */
async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe('PaymentConfirming', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    auth.user = { user_status: 'active' };
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('waits while the subscription is not live, then says the plan is active', async () => {
    api.billingApi.getSubscription.mockResolvedValueOnce(null).mockResolvedValue(LIVE);
    const onDone = vi.fn();

    render(wrap(<PaymentConfirming onDone={onDone} />));
    await flush();
    expect(screen.getByTestId('payment-confirming')).toBeInTheDocument();

    await act(async () => {
      vi.advanceTimersByTime(CONFIRM_POLL_MS);
    });
    await flush();

    expect(screen.getByTestId('payment-confirmed')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button'));
    expect(onDone).toHaveBeenCalledWith(false);
  });

  it('keeps waiting while the subscription still owes its payment', async () => {
    api.billingApi.getSubscription
      .mockResolvedValueOnce({ status: 'incomplete', plan_tier: 'athlete_plus' } as SubscriptionView)
      .mockResolvedValueOnce({ status: 'past_due', plan_tier: 'athlete_plus' } as SubscriptionView)
      .mockResolvedValue(LIVE);

    render(wrap(<PaymentConfirming onDone={vi.fn()} />));
    await flush();
    expect(screen.getByTestId('payment-confirming')).toBeInTheDocument();

    await act(async () => {
      vi.advanceTimersByTime(CONFIRM_POLL_MS);
    });
    await flush();
    // A row that exists but owes its payment is no plan that is on.
    expect(screen.getByTestId('payment-confirming')).toBeInTheDocument();

    await act(async () => {
      vi.advanceTimersByTime(CONFIRM_POLL_MS);
    });
    await flush();
    expect(screen.getByTestId('payment-confirmed')).toBeInTheDocument();
  });

  it('waits for a pending account to be activated, not only for its plan', async () => {
    auth.user = { user_status: 'pending' };
    api.billingApi.getSubscription.mockResolvedValue(LIVE);
    api.authApi.getSession
      .mockResolvedValueOnce({ user: { user_status: 'pending' } })
      .mockResolvedValue({ user: { user_status: 'active' } });

    const onDone = vi.fn();
    render(wrap(<PaymentConfirming onDone={onDone} />));
    await flush();
    expect(screen.getByTestId('payment-confirming')).toBeInTheDocument();
    expect(auth.updateUser).not.toHaveBeenCalled();

    await act(async () => {
      vi.advanceTimersByTime(CONFIRM_POLL_MS);
    });
    await flush();

    expect(auth.updateUser).toHaveBeenCalledWith({ user_status: 'active' });
    expect(screen.getByTestId('payment-confirmed')).toBeInTheDocument();
    // The account was opened by this payment: the app starts its onboarding.
    fireEvent.click(screen.getByRole('button'));
    expect(onDone).toHaveBeenCalledWith(true);
  });

  it('lets the athlete go on once the wait is long, and keeps no button before', async () => {
    api.billingApi.getSubscription.mockResolvedValue(null);
    const onDone = vi.fn();

    render(wrap(<PaymentConfirming onDone={onDone} />));
    await flush();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();

    await act(async () => {
      vi.advanceTimersByTime(CONFIRM_SLOW_MS);
    });
    await flush();

    expect(screen.getByTestId('payment-confirming')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button'));
    expect(onDone).toHaveBeenCalledTimes(1);
  });

  it('asks again on the next tick after a failed read', async () => {
    api.billingApi.getSubscription.mockRejectedValueOnce(new Error('offline')).mockResolvedValue(LIVE);

    render(wrap(<PaymentConfirming onDone={vi.fn()} />));
    await flush();
    expect(screen.getByTestId('payment-confirming')).toBeInTheDocument();

    await act(async () => {
      vi.advanceTimersByTime(CONFIRM_POLL_MS);
    });
    await flush();

    expect(screen.getByTestId('payment-confirmed')).toBeInTheDocument();
  });
});
