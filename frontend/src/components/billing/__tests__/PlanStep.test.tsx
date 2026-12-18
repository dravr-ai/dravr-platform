// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the onboarding plan step — Starter records the choice, a paid plan goes to Checkout
// ABOUTME: A pending account is told what happens next; the step's answer lets the gate open the app

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, fireEvent, waitFor, within } from '@testing-library/react';
import type { ReactNode } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { BillingPlanStep, PlansResponse, PlanView, User } from '@pierre/shared-types';
import { apiRefusal } from '../../../test/apiRefusal';
import { PlanStep, PlanStepUnavailable } from '../PlanStep';

const billing = vi.hoisted(() => ({
  getPlans: vi.fn<() => Promise<PlansResponse>>(),
  choosePlanStep: vi.fn(),
  startCheckout: vi.fn(),
  openPortal: vi.fn(),
}));
vi.mock('../../../services/api', () => ({ billingApi: billing }));

const auth = vi.hoisted(() => ({
  user: { user_status: 'pending' } as Partial<User>,
  logout: vi.fn(),
}));
vi.mock('../../../hooks/useAuth', () => ({ useAuth: () => auth }));

function plan(tier: string, monthly: number | null, overrides: Partial<PlanView> = {}): PlanView {
  return {
    tier,
    label: tier,
    unlimited: false,
    daily_messages: 0,
    daily_tokens: 0,
    max_active_agents: 0,
    daily_tool_calls: 25,
    prices: monthly == null ? [] : [{ interval: 'month', amounts: { usd: monthly } }],
    monthly_replies: 10,
    launch_monthly_replies: null,
    extra_reply: null,
    included_athletes: null,
    extra_athlete: null,
    replies_per_extra_athlete: null,
    ...overrides,
  } as PlanView;
}

const CATALOGUE = {
  open: true,
  plans: [plan('starter', null), plan('athlete_plus', 999, { monthly_replies: 150 })],
  currency: 'usd',
  currencies: ['usd'],
  launch_ends_on: null,
} as PlansResponse;

function renderStep(): QueryClient {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrap = (node: ReactNode) => <QueryClientProvider client={client}>{node}</QueryClientProvider>;
  render(wrap(<PlanStep />));
  return client;
}

describe('PlanStep', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    auth.user = { user_status: 'pending' };
    billing.getPlans.mockResolvedValue(CATALOGUE);
    window.history.replaceState(null, '', '/');
  });

  it('records Starter and hands the gate the step as it now stands', async () => {
    const answer = { ask: false, reason: 'chose_starter', chosen: 'starter', user_status: 'pending' };
    billing.choosePlanStep.mockResolvedValue(answer);
    const client = renderStep();

    fireEvent.click(await screen.findByTestId('plan-step-starter'));

    await waitFor(() => expect(billing.choosePlanStep).toHaveBeenCalledWith('starter'));
    await waitFor(() =>
      expect(client.getQueryData<BillingPlanStep>(QUERY_KEYS.billing.planStep())).toEqual({
        ask: false,
        reason: 'chose_starter',
        chosen: 'starter',
      }),
    );
    expect(billing.startCheckout).not.toHaveBeenCalled();
  });

  it('starts Checkout for a paid plan, in the period and currency shown', async () => {
    billing.startCheckout.mockReturnValue(new Promise(() => {}));
    renderStep();

    const plus = await screen.findByRole('article', { name: 'Plus' });
    fireEvent.click(within(plus).getByRole('button', { name: 'Choose Plus' }));

    await waitFor(() =>
      expect(billing.startCheckout).toHaveBeenCalledWith(
        expect.objectContaining({ tier: 'athlete_plus', interval: 'month', currency: 'usd' }),
      ),
    );
    expect(billing.choosePlanStep).not.toHaveBeenCalled();
  });

  it('tells a pending account what each choice does next', async () => {
    renderStep();

    expect(await screen.findByTestId('plan-step-pending-note')).toHaveTextContent(
      'A paid plan opens your account as soon as the payment goes through.',
    );
  });

  it('says nothing about opening the account to an active one', async () => {
    auth.user = { user_status: 'active' };
    renderStep();

    await screen.findByTestId('plan-step-starter');
    expect(screen.queryByTestId('plan-step-pending-note')).not.toBeInTheDocument();
  });

  it('says why when Starter cannot be recorded, and keeps the step', async () => {
    billing.choosePlanStep.mockRejectedValue(
      apiRefusal(500, { code: 'InternalError', message: 'Internal error' }),
    );
    renderStep();

    fireEvent.click(await screen.findByTestId('plan-step-starter'));

    expect(await screen.findByRole('alert')).toHaveTextContent('Server error. Try again a bit later.');
    expect(screen.getByTestId('plan-step')).toBeInTheDocument();
  });

  it('offers a retry when the plans cannot be read', async () => {
    billing.getPlans.mockRejectedValueOnce(new Error('offline')).mockResolvedValue(CATALOGUE);
    renderStep();

    fireEvent.click(await screen.findByRole('button', { name: 'Retry' }));

    expect(await screen.findByTestId('plan-step-starter')).toBeInTheDocument();
  });
});

describe('PlanStepUnavailable', () => {
  it('retries the read and lets the athlete sign out', () => {
    const onRetry = vi.fn();
    render(<PlanStepUnavailable onRetry={onRetry} />);

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(onRetry).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: /sign out/i }));
    expect(auth.logout).toHaveBeenCalledTimes(1);
  });
});
