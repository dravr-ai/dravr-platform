// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the plan grid: the price per billing period and currency, the launch replies, the coach lines, the founding offer
// ABOUTME: A plan not sold in the period shown offers no checkout; the Starter slot replaces the Starter card's action

import { describe, it, expect, vi } from 'vitest';
import { useState } from 'react';
import { fireEvent, render, screen, within } from '@testing-library/react';
import { i18n } from '@pierre/i18n';
import type { BillingInterval, PlanView, PlansResponse } from '@pierre/shared-types';
import { PlanCards, type PlanCardsProps } from '../PlanCards';

/** A plan as the catalogue sends it; `month`/`year` are usd cents, `null` when not sold by that period. */
function plan(tier: string, month: number | null, year: number | null, extra: Partial<PlanView> = {}): PlanView {
  const prices: PlanView['prices'] = [];
  if (month !== null) prices.push({ interval: 'month', amounts: { usd: month, cad: month + 400 } });
  if (year !== null) prices.push({ interval: 'year', amounts: { usd: year, cad: year + 4000 } });
  return {
    tier,
    label: tier,
    unlimited: false,
    daily_messages: 500,
    daily_tokens: 500_000,
    max_active_agents: 10,
    daily_tool_calls: 2_000,
    prices,
    monthly_replies: 100,
    launch_monthly_replies: null,
    extra_reply: null,
    included_athletes: null,
    extra_athlete: null,
    replies_per_extra_athlete: null,
    ...extra,
  };
}

function catalogue(plans: PlanView[], extra: Partial<PlansResponse> = {}): PlansResponse {
  return { open: true, plans, currency: 'usd', currencies: ['usd', 'cad'], launch_ends_on: null, ...extra };
}

/** The grid with its period and currency held, as the billing page holds them. */
function Harness(props: Partial<PlanCardsProps> & { catalogue: PlansResponse }) {
  const [interval, setPeriod] = useState<BillingInterval>('month');
  const [currency, setCurrency] = useState(props.catalogue.currency);
  return (
    <PlanCards
      currentTier="starter"
      interval={interval}
      onIntervalChange={setPeriod}
      currency={currency}
      onCurrencyChange={setCurrency}
      onChoose={() => {}}
      choosePending={false}
      canChoose
      {...props}
    />
  );
}

/** The card a plan's heading names. */
const card = (name: string) => screen.getByRole('article', { name });

describe('PlanCards', () => {
  it('switches every price between the month and the year', () => {
    const onChoose = vi.fn();
    render(
      <Harness
        catalogue={catalogue([plan('starter', null, null), plan('athlete_plus', 999, 9_990)])}
        onChoose={onChoose}
      />,
    );

    expect(within(card('Plus')).getByText('$9.99 / month')).toBeInTheDocument();
    expect(within(card('Starter')).getByText(i18n.t('billing.plans.free'))).toBeInTheDocument();
    expect(screen.getByText(i18n.t('billing.plans.yearlyBonus'))).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: i18n.t('billing.plans.yearly') }));

    expect(within(card('Plus')).getByText('$99.90 / year')).toBeInTheDocument();
    expect(within(card('Plus')).queryByText('$9.99 / month')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: i18n.t('billing.plans.yearly') })).toHaveAttribute('aria-pressed', 'true');
  });

  it('offers no yearly choice when no plan is sold by the year', () => {
    render(<Harness catalogue={catalogue([plan('athlete_plus', 999, null)])} />);

    expect(screen.queryByRole('button', { name: i18n.t('billing.plans.yearly') })).not.toBeInTheDocument();
    expect(screen.queryByText(i18n.t('billing.plans.yearlyBonus'))).not.toBeInTheDocument();
  });

  it('keeps a plan sold by the month only at its monthly price, and bills it monthly', () => {
    const onChoose = vi.fn();
    render(
      <Harness
        catalogue={catalogue([plan('starter', null, null), plan('athlete_plus', 999, 9_990), plan('professional', 7_900, null)])}
        onChoose={onChoose}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: i18n.t('billing.plans.yearly') }));

    expect(within(card('Professional')).getByText('$79.00 / month')).toBeInTheDocument();
    fireEvent.click(within(card('Professional')).getByRole('button', { name: i18n.t('shell.billingUpgrade') }));
    expect(onChoose).toHaveBeenLastCalledWith('professional', 'month');
    fireEvent.click(within(card('Plus')).getByRole('button', { name: i18n.t('shell.billingUpgrade') }));
    expect(onChoose).toHaveBeenLastCalledWith('athlete_plus', 'year');
  });

  it('offers no checkout for a plan with no price in the currency shown', () => {
    render(
      <Harness
        catalogue={catalogue([
          plan('starter', null, null),
          { ...plan('athlete_plus', null, null), prices: [{ interval: 'month', amounts: { usd: 999 } }] },
        ])}
      />,
    );

    fireEvent.change(screen.getByLabelText(i18n.t('billing.plans.currencyLabel')), { target: { value: 'cad' } });

    expect(within(card('Plus')).queryByRole('button')).not.toBeInTheDocument();
    expect(within(card('Plus')).queryByText(/ \/ month$/)).not.toBeInTheDocument();
  });

  it('prices every plan in the currency picked', () => {
    render(
      <Harness
        catalogue={catalogue([plan('athlete_plus', 999, null, { extra_reply: { usd: 30, cad: 42 } })])}
      />,
    );

    fireEvent.change(screen.getByLabelText(i18n.t('billing.plans.currencyLabel')), { target: { value: 'cad' } });

    expect(within(card('Plus')).getByText('CA$13.99 / month')).toBeInTheDocument();
    expect(
      within(card('Plus')).getByText(i18n.t('billing.plans.extraReply', { amount: 'CA$0.42' })),
    ).toBeInTheDocument();
  });

  it('offers no currency choice when the plans are sold in one', () => {
    render(<Harness catalogue={catalogue([plan('athlete_plus', 999, null)], { currencies: ['usd'] })} />);

    expect(screen.queryByLabelText(i18n.t('billing.plans.currencyLabel'))).not.toBeInTheDocument();
  });

  it('names the launch replies and their last day beside the plan\'s own while the launch lasts', () => {
    render(
      <Harness
        catalogue={catalogue(
          [plan('athlete_plus', 999, null, { monthly_replies: 100, launch_monthly_replies: 150 })],
          { launch_ends_on: '2027-03-31' },
        )}
      />,
    );

    // A civil day, read in UTC: never the day before for a reader west of Greenwich.
    expect(within(card('Plus')).getByTestId('plan-launch-bonus')).toHaveTextContent(
      '150 replies a month until Mar 31, 2027',
    );
    // The bonus is shown as one, beside the allowance the plan keeps after it.
    expect(within(card('Plus')).getByText('100 replies a month')).toBeInTheDocument();
  });

  it('names the plain replies once the launch has no last day to name', () => {
    render(
      <Harness
        catalogue={catalogue([plan('starter', null, null, { monthly_replies: 100, launch_monthly_replies: 150 })])}
      />,
    );

    expect(within(card('Starter')).getByText('100 replies a month')).toBeInTheDocument();
    expect(within(card('Starter')).queryByText(/150/)).not.toBeInTheDocument();
  });

  it("writes the coach plan's athletes, extra athlete and extra replies", () => {
    render(
      <Harness
        catalogue={catalogue([
          plan('professional', 7_900, null, {
            monthly_replies: 1_500,
            extra_reply: { usd: 20, cad: 28 },
            included_athletes: 15,
            extra_athlete: { usd: 500, cad: 700 },
            replies_per_extra_athlete: 40,
          }),
        ])}
      />,
    );

    const coach = card('Professional');
    expect(within(coach).getByText('1,500 replies a month')).toBeInTheDocument();
    expect(within(coach).getByText('15 athletes included')).toBeInTheDocument();
    expect(within(coach).getByText('$5.00 / month for each extra athlete')).toBeInTheDocument();
    expect(within(coach).getByText('40 more replies a month for each extra athlete')).toBeInTheDocument();
    expect(within(coach).getByText(i18n.t('billing.plans.extraReply', { amount: '$0.20' }))).toBeInTheDocument();
    expect(within(coach).getByText('2,000 connector actions a day')).toBeInTheDocument();
  });

  it('writes an athlete plan with no coach lines, and the quoted plan as unlimited', () => {
    render(
      <Harness
        catalogue={catalogue([
          plan('athlete_plus', 999, null),
          plan('enterprise', null, null, { unlimited: true, monthly_replies: null }),
        ])}
      />,
    );

    expect(within(card('Plus')).queryByText(/athletes? included/)).not.toBeInTheDocument();
    expect(within(card('Enterprise')).getByText(i18n.t('billing.plans.unlimitedReplies'))).toBeInTheDocument();
    expect(within(card('Enterprise')).getByText(i18n.t('shell.billingIncludedCustom'))).toBeInTheDocument();
    expect(within(card('Enterprise')).queryByText(/connector actions/)).not.toBeInTheDocument();
  });

  it('says the founding offer only to an account that carries it', () => {
    const plans = catalogue([plan('athlete_plus', 999, null)]);
    const { unmount } = render(<Harness catalogue={plans} />);
    expect(screen.queryByText(i18n.t('billing.plans.foundingOffer'))).not.toBeInTheDocument();
    unmount();

    render(<Harness catalogue={plans} foundingOffer />);
    expect(screen.getByText(i18n.t('billing.plans.foundingOffer'))).toBeInTheDocument();
  });

  it('names a tier in the athlete language, not the server English label', async () => {
    await i18n.changeLanguage('fr');
    try {
      render(<Harness catalogue={catalogue([plan('professional', 7_900, null, { label: 'Professional' })])} />);
      expect(screen.getByRole('heading', { name: i18n.t('plan.professional') })).toBeInTheDocument();
      expect(screen.getByText(/^79,00\s\$US \/ mois$/)).toBeInTheDocument();
    } finally {
      await i18n.changeLanguage('en');
    }
  });

  it("puts the caller's Starter action in the Starter card, current or not", () => {
    const onChoose = vi.fn();
    render(
      <Harness
        catalogue={catalogue([plan('starter', null, null), plan('athlete_plus', 999, null)])}
        currentTier="starter"
        onChoose={onChoose}
        starterAction={<button type="button">{i18n.t('billing.planStep.continueStarter')}</button>}
        chooseLabel={(name) => i18n.t('billing.plans.choose', { plan: name })}
      />,
    );

    expect(within(card('Starter')).getByRole('button', { name: i18n.t('billing.planStep.continueStarter') })).toBeInTheDocument();
    expect(within(card('Starter')).queryByRole('button', { name: i18n.t('shell.billingCurrentPlanLabel') })).not.toBeInTheDocument();
    fireEvent.click(within(card('Plus')).getByRole('button', { name: i18n.t('billing.plans.choose', { plan: 'Plus' }) }));
    expect(onChoose).toHaveBeenCalledWith('athlete_plus', 'month');
  });
});
