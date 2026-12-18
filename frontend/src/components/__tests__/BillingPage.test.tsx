// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the billing page's dates, quota counts and invoice amounts to the language the athlete chose
// ABOUTME: They followed the browser locale (or a fixed en-US), so French chrome printed 1/15/2026 and $12.50

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import BillingPage from '../BillingPage';
import { BADGE_TONE } from '../ui/badgeTone';

const billing = vi.hoisted(() => ({
  getSubscription: vi.fn(),
  getMyQuota: vi.fn(),
  listInvoices: vi.fn(),
  getPlans: vi.fn(),
  startCheckout: vi.fn(),
  openPortal: vi.fn(),
  resumePlan: vi.fn(),
  getExtraReplies: vi.fn(),
  setExtraReplies: vi.fn(),
}));
const athlete = vi.hoisted(() => ({ getOwnCohort: vi.fn() }));

vi.mock('../../services/api', () => ({ billingApi: billing, athleteApi: athlete }));
const auth = vi.hoisted(() => ({ tier: 'professional' as string | undefined, status: undefined as string | undefined }));
vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({ user: { id: 'user-1', email: 'a@b.c', role: 'user', tier: auth.tier, user_status: auth.status } }),
}));

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  return render(
    <QueryClientProvider client={client}>
      <BillingPage />
    </QueryClientProvider>,
  );
}

/** One column of the plan catalogue, sold monthly at `usd` cents, or free. */
const plan = (tier: string, label: string, usd: number | null) => ({
  tier,
  label,
  unlimited: false,
  daily_messages: 500,
  daily_tokens: 500_000,
  max_active_agents: 10,
  daily_tool_calls: 2_000,
  prices: usd === null ? [] : [{ interval: 'month', amounts: { usd, cad: usd + 400 } }],
  monthly_replies: 100,
  launch_monthly_replies: null,
  extra_reply: null,
  included_athletes: null,
  extra_athlete: null,
  replies_per_extra_athlete: null,
});

describe('BillingPage', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    auth.tier = 'professional';
    auth.status = undefined;
    billing.getSubscription.mockResolvedValue({
      id: 'sub-1',
      tenant_id: 't-1',
      user_id: 'user-1',
      provider: 'stripe',
      provider_customer_id: 'cus_1',
      provider_subscription_id: 'sub_stripe_1',
      status: 'active',
      plan_tier: 'professional',
      current_period_start: null,
      // Midday UTC, so the calendar day is the same in every runner's zone.
      current_period_end: '2026-02-15T12:00:00Z',
      cancel_at_period_end: false,
    });
    billing.getMyQuota.mockResolvedValue({
      tier: 'professional',
      counters: [
        {
          counter_type: 'daily_tokens',
          current: 12_345,
          limit: 50_000,
          warning: false,
          burst_zone: false,
          resets_at: '2026-01-16T00:00:00Z',
        },
      ],
    });
    billing.listInvoices.mockResolvedValue({
      invoices: [
        // 2026-01-15T12:00:00Z
        { id: 'in_1', number: 'INV-1', amount_paid: 1250, currency: 'usd', status: 'paid', created: 1_768_478_400 },
      ],
    });
    billing.getPlans.mockResolvedValue({ open: true, plans: [], currency: 'usd', currencies: ['usd'], launch_ends_on: null });
    billing.getExtraReplies.mockResolvedValue({
      state: 'unavailable',
      unavailable_reason: 'plan_sells_none',
      automatic: false,
      enabled: false,
      monthly_cap: null,
      cap_required: false,
      used: null,
      resets_at: null,
      unit_price: null,
    });
    athlete.getOwnCohort.mockResolvedValue({ cohort: null, until: null, active: false, founding_offer: false });
  });

  it('writes the period end, the quota counts and the invoice in French', async () => {
    await i18n.changeLanguage('fr');
    try {
      renderPage();

      expect(await screen.findByText('15 févr. 2026')).toBeInTheDocument();
      expect(await screen.findByText(/^12\s345 \/ 50\s000$/)).toBeInTheDocument();
      expect(await screen.findByText('15 janv. 2026')).toBeInTheDocument();
      expect(screen.getByText(/^12,50\s\$US$/)).toBeInTheDocument();
      expect(screen.queryByText('2/15/2026')).not.toBeInTheDocument();
    } finally {
      await i18n.changeLanguage('en');
    }
  });

  it('writes the same figures in English for an English athlete', async () => {
    renderPage();

    expect(await screen.findByText('Feb 15, 2026')).toBeInTheDocument();
    expect(await screen.findByText('12,345 / 50,000')).toBeInTheDocument();
    expect(await screen.findByText('$12.50')).toBeInTheDocument();
  });

  // The plan rows, the quota label, the plan price, the subscription and
  // invoice statuses and the dunning sentence were English literals or raw
  // slugs under French chrome.
  it('writes the plan rows, quota labels, price, statuses and dunning sentence in French', async () => {
    billing.getSubscription.mockResolvedValue({
      id: 'sub-1',
      tenant_id: 't-1',
      user_id: 'user-1',
      provider: 'stripe',
      provider_customer_id: 'cus_1',
      provider_subscription_id: 'sub_stripe_1',
      status: 'past_due',
      plan_tier: 'professional',
      current_period_start: null,
      current_period_end: null,
      cancel_at_period_end: false,
    });
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [
        {
          tier: 'professional',
          label: 'Professional',
          unlimited: false,
          daily_messages: 500,
          daily_tokens: 500_000,
          max_active_agents: 10,
          daily_tool_calls: 2_000,
          prices: [{ interval: 'month', amounts: { usd: 7900, cad: 10900, eur: 7900 } }],
          monthly_replies: 1500,
          launch_monthly_replies: 2250,
          extra_reply: { usd: 20, cad: 28, eur: 20 },
          included_athletes: 15,
          extra_athlete: { usd: 500, cad: 700, eur: 500 },
          replies_per_extra_athlete: 40,
        },
      ],
      currency: 'cad',
      currencies: ['usd', 'cad', 'eur'],
      launch_ends_on: null,
    });
    await i18n.changeLanguage('fr');
    try {
      renderPage();

      // The launch is over, so the plan's own monthly replies.
      expect(await screen.findByText(/^1\s500 réponses par mois$/)).toBeInTheDocument();
      expect(screen.getByText(/^15 athlètes inclus$/)).toBeInTheDocument();
      // The monthly amount in the visitor's currency, as the price list has it.
      expect(screen.getByText(/^109,00\s\$CA \/ mois$/)).toBeInTheDocument();
      expect(await screen.findByText('Jetons par jour')).toBeInTheDocument();
      expect(await screen.findByText('Payée')).toBeInTheDocument();
      expect(screen.getByText('Non')).toBeInTheDocument();
      expect(
        screen.getByText(
          "Ton dernier paiement pour le forfait Professional n'a pas abouti (statut : Paiement en retard). Mets à jour ton moyen de paiement pour conserver ton forfait.",
        ),
      ).toBeInTheDocument();
      expect(screen.getAllByText('Paiement en retard').length).toBeGreaterThan(0);
      expect(screen.queryByText(/replies a month/)).not.toBeInTheDocument();
      expect(screen.queryByText(/daily tokens/i)).not.toBeInTheDocument();
      expect(screen.queryByText(/didn.t go through/)).not.toBeInTheDocument();
    } finally {
      await i18n.changeLanguage('en');
    }
  });

  it('shows a tier it could not read as neither a paid plan nor Starter', async () => {
    auth.tier = undefined;
    billing.getSubscription.mockResolvedValue(null);
    billing.getMyQuota.mockRejectedValue(new Error('quota unavailable'));
    renderPage();

    const badge = await screen.findByTestId('current-plan');
    await waitFor(() => expect(billing.getMyQuota).toHaveBeenCalled());
    expect(badge).toHaveTextContent('—');
    expect(badge.className).toContain(BADGE_TONE.neutral.tone);
    expect(badge.className).not.toContain(BADGE_TONE.success.tone);
  });

  it('says a plan card checkout was refused, outside the header card', async () => {
    auth.tier = 'starter';
    billing.getSubscription.mockResolvedValue(null);
    billing.getMyQuota.mockResolvedValue({ tier: 'starter', counters: [] });
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [
        {
          tier: 'professional',
          label: 'Professional',
          unlimited: false,
          daily_messages: 500,
          daily_tokens: 500_000,
          max_active_agents: 10,
          daily_tool_calls: 3_000,
          prices: [{ interval: 'month', amounts: { usd: 7900, cad: 10900, eur: 7900 } }],
          monthly_replies: 1500,
          launch_monthly_replies: 2250,
          extra_reply: { usd: 20, cad: 28, eur: 20 },
          included_athletes: 15,
          extra_athlete: { usd: 500, cad: 700, eur: 500 },
          replies_per_extra_athlete: 40,
        },
      ],
      currency: 'cad',
      currencies: ['usd', 'cad', 'eur'],
      launch_ends_on: null,
    });
    billing.startCheckout.mockRejectedValue({
      response: {
        status: 403,
        data: {
          code: 'PermissionDenied',
          message: 'Paid plans are not open for this account',
          details: { reason: 'billing_closed' },
        },
      },
    });
    renderPage();

    fireEvent.click(await screen.findByRole('button', { name: i18n.t('shell.billingUpgrade') }));

    // The athlete's language, not the server's English.
    expect(await screen.findByRole('alert')).toHaveTextContent(i18n.t('billing.plans.closed'));
    expect(screen.getByRole('alert')).not.toHaveTextContent('Paid plans are not open for this account');
  });

  it('buys an athlete plan monthly, in the currency its price is shown in', async () => {
    auth.tier = 'starter';
    billing.getSubscription.mockResolvedValue(null);
    billing.getMyQuota.mockResolvedValue({ tier: 'starter', counters: [] });
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [plan('starter', 'Starter', null), plan('athlete_plus', 'Plus', 999)],
      currency: 'cad',
      currencies: ['usd', 'cad'],
      launch_ends_on: null,
    });
    billing.startCheckout.mockReturnValue(new Promise(() => {}));
    renderPage();

    expect(await screen.findByText('CA$13.99 / month')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: i18n.t('shell.billingUpgrade') }));
    await waitFor(() =>
      expect(billing.startCheckout).toHaveBeenCalledWith(
        expect.objectContaining({ tier: 'athlete_plus', interval: 'month', currency: 'cad' }),
      ),
    );
  });

  it.each([
    ['active', 'portal'],
    ['canceled', 'checkout'],
  ])('upgrades from a plan that is %s through the %s', async (status, through) => {
    const held = await billing.getSubscription();
    billing.getSubscription.mockResolvedValue({ ...held, status, plan_tier: 'athlete_plus' });
    billing.getMyQuota.mockResolvedValue({ tier: status === 'active' ? 'athlete_plus' : 'starter', counters: [] });
    auth.tier = 'starter';
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [plan('starter', 'Starter', null), plan('athlete_plus', 'Plus', 999), plan('athlete_pro', 'Pro', 2499)],
      currency: 'usd',
      currencies: ['usd', 'cad'],
      launch_ends_on: null,
    });
    billing.openPortal.mockReturnValue(new Promise(() => {}));
    billing.startCheckout.mockReturnValue(new Promise(() => {}));
    renderPage();

    // A plan that ended is for sale again, so Plus is offered beside Pro.
    const offered = through === 'portal' ? 1 : 2;
    const upgrade = { name: i18n.t('shell.billingUpgrade') };
    await waitFor(() => expect(screen.getAllByRole('button', upgrade)).toHaveLength(offered));
    fireEvent.click(screen.getAllByRole('button', upgrade)[0]);
    await waitFor(() => expect(through === 'portal' ? billing.openPortal : billing.startCheckout).toHaveBeenCalled());
    expect(through === 'portal' ? billing.startCheckout : billing.openPortal).not.toHaveBeenCalled();
  });

  it.each([
    ['starter', null, false],
    ['athlete_plus', 'active', true],
  ])('while billing is closed, shows the plans to %s with a %s plan: %s', async (tier, status, shown) => {
    const held = await billing.getSubscription();
    billing.getSubscription.mockResolvedValue(status ? { ...held, status, plan_tier: tier } : null);
    billing.getMyQuota.mockResolvedValue({ tier, counters: [] });
    auth.tier = tier;
    billing.getPlans.mockResolvedValue({
      open: false,
      plans: [plan('athlete_plus', 'Plus', 999), plan('athlete_pro', 'Pro', 2499)],
      currency: 'usd',
      currencies: ['usd', 'cad'],
      launch_ends_on: null,
    });
    renderPage();

    await waitFor(() => expect(screen.getByTestId('current-plan')).toHaveTextContent(status ? /plus/i : 'Starter'));
    await waitFor(() => expect(billing.getPlans).toHaveBeenCalled());
    if (shown) {
      // Someone who pays already can still change plan.
      expect(await screen.findByText('$24.99 / month')).toBeInTheDocument();
    } else {
      await waitFor(() => expect(screen.queryByText(i18n.t('shell.billingPlans'))).not.toBeInTheDocument());
      expect(screen.queryByText(/24\.99/)).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /upgrade/i })).not.toBeInTheDocument();
    }
  });

  it('offers a subscriber no plan the portal cannot switch them to', async () => {
    const held = await billing.getSubscription();
    billing.getSubscription.mockResolvedValue({ ...held, plan_tier: 'athlete_plus' });
    billing.getMyQuota.mockResolvedValue({ tier: 'athlete_plus', counters: [] });
    auth.tier = 'athlete_plus';
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [plan('athlete_plus', 'Plus', 999), plan('athlete_pro', 'Pro', 2499), plan('professional', 'Coach', 7900)],
      currency: 'usd',
      currencies: ['usd'],
      launch_ends_on: null,
    });
    renderPage();

    expect(await screen.findByText('$79.00 / month')).toBeInTheDocument();
    // Pro's, and neither the coach card's nor the header's.
    await waitFor(() => expect(screen.getAllByRole('button', { name: /upgrade/i })).toHaveLength(1));
  });

  it('starts nothing for an account whose subscription it could not read', async () => {
    billing.getSubscription.mockRejectedValue(new Error('offline'));
    billing.getMyQuota.mockResolvedValue({ tier: 'athlete_plus', counters: [] });
    billing.getPlans.mockResolvedValue({
      open: false,
      plans: [plan('athlete_plus', 'Plus', 999), plan('athlete_pro', 'Pro', 2499)],
      currency: 'usd',
      currencies: ['usd'],
      launch_ends_on: null,
    });
    renderPage();

    // A subscriber keeps seeing the plans while billing is closed.
    expect(await screen.findByText('$24.99 / month')).toBeInTheDocument();
    for (const upgrade of screen.getAllByRole('button', { name: /upgrade/i })) {
      expect(upgrade).toBeDisabled();
    }
    // It says the read failed, not that a subscriber is on the free plan.
    expect(screen.getByRole('alert')).toHaveTextContent(i18n.t('app.somethingWentWrongRetry'));
    expect(screen.queryByText(i18n.t('shell.billingNoSubscription'))).not.toBeInTheDocument();
  });

  it('says the founding offer to an account that carries it', async () => {
    auth.tier = 'starter';
    billing.getSubscription.mockResolvedValue(null);
    billing.getMyQuota.mockResolvedValue({ tier: 'starter', counters: [] });
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [plan('starter', 'Starter', null), plan('athlete_plus', 'Plus', 999)],
      currency: 'usd',
      currencies: ['usd'],
      launch_ends_on: null,
    });
    athlete.getOwnCohort.mockResolvedValue({ cohort: 'alpha', until: null, active: true, founding_offer: true });
    renderPage();

    expect(await screen.findByText(i18n.t('billing.plans.foundingOffer'))).toBeInTheDocument();
  });

  it('bills the period picked on the cards, and monthly a plan not sold by the year', async () => {
    auth.tier = 'starter';
    billing.getSubscription.mockResolvedValue(null);
    billing.getMyQuota.mockResolvedValue({ tier: 'starter', counters: [] });
    const yearly = plan('athlete_plus', 'Plus', 999);
    yearly.prices.push({ interval: 'year', amounts: { usd: 9990, cad: 13990 } });
    billing.getPlans.mockResolvedValue({
      open: true,
      plans: [plan('starter', 'Starter', null), yearly, plan('professional', 'Coach', 7900)],
      currency: 'usd',
      currencies: ['usd', 'cad'],
      launch_ends_on: null,
    });
    billing.startCheckout.mockReturnValue(new Promise(() => {}));
    renderPage();

    fireEvent.click(await screen.findByRole('button', { name: i18n.t('billing.plans.yearly') }));
    fireEvent.change(screen.getByLabelText(i18n.t('billing.plans.currencyLabel')), { target: { value: 'cad' } });
    // The header's upgrade is the coach plan, sold by the month only.
    fireEvent.click(screen.getByRole('button', { name: i18n.t('shell.billingUpgradeProfessional') }));

    await waitFor(() =>
      expect(billing.startCheckout).toHaveBeenCalledWith(
        expect.objectContaining({ tier: 'professional', interval: 'month', currency: 'cad' }),
      ),
    );
  });

  it('shows the extra-replies card with where they stand', async () => {
    renderPage();

    expect(
      await screen.findByText(i18n.t('billing.extras.unavailable.plan_sells_none')),
    ).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: i18n.t('billing.extras.title') })).toBeInTheDocument();
  });

  it('reads no extra replies for an account that is not active', async () => {
    auth.status = 'pending';
    renderPage();

    expect(await screen.findByText('Feb 15, 2026')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: i18n.t('billing.extras.title') })).not.toBeInTheDocument();
    expect(billing.getExtraReplies).not.toHaveBeenCalled();
  });

  it('offers to resume a paused plan, and no other', async () => {
    const active = await billing.getSubscription();
    const { unmount } = renderPage();
    await screen.findByText('Feb 15, 2026');
    expect(screen.queryByRole('button', { name: i18n.t('coachHome.brief.resume') })).not.toBeInTheDocument();
    unmount();

    billing.getSubscription.mockResolvedValue({ ...active, status: 'paused' });
    billing.resumePlan.mockResolvedValue({ status: 'active' });
    renderPage();
    const reads = billing.getSubscription.mock.calls.length;
    fireEvent.click(await screen.findByRole('button', { name: i18n.t('coachHome.brief.resume') }));
    await waitFor(() => expect(billing.resumePlan).toHaveBeenCalledTimes(1));
    // The page reads the row again: the tier comes back with the provider's event.
    await waitFor(() => expect(billing.getSubscription.mock.calls.length).toBeGreaterThan(reads));
    expect(billing.openPortal).not.toHaveBeenCalled();
  });

  it.each(['paused', 'past_due'])('sends a resume left %s to the portal', async (status) => {
    const active = await billing.getSubscription();
    billing.getSubscription.mockResolvedValue({ ...active, status: 'paused' });
    billing.resumePlan.mockResolvedValue({ status });
    billing.openPortal.mockReturnValue(new Promise(() => {}));
    renderPage();
    const resume = await screen.findByRole('button', { name: i18n.t('coachHome.brief.resume') });
    const reads = billing.getSubscription.mock.calls.length;
    fireEvent.click(resume);
    await waitFor(() =>
      expect(billing.openPortal).toHaveBeenCalledWith({ return_url: `${window.location.origin}/billing` }),
    );
    // A refused card ended the pause, so the page must not go on offering Resume.
    await waitFor(() => expect(billing.getSubscription.mock.calls.length).toBeGreaterThan(reads));
  });
});
