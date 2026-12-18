// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The plan comparison grid — billing period and currency choices, then one card per plan with its price and allowances
// ABOUTME: Shared by the billing page and the onboarding plan step: the caller owns the handlers, the choices and the Starter action

import { useId, type ReactNode } from 'react';
import { clsx } from 'clsx';
import { useTranslation } from '@pierre/i18n';
import type { BillingAmounts, BillingInterval, PaidPlanTier, PlanView, PlansResponse } from '@pierre/shared-types';
import { PLAN_CUSTOM_PRICE_KEY, planTierLabelKey } from '@pierre/shared-constants';
import { formatDate, formatMinorCurrency } from '@pierre/chat-utils';
import { Badge, Button, SegmentedControl, Select } from '../ui';
import { WASH_TONE } from '../ui/washTone';
import { billedInterval } from './billedInterval';

/** The plan card's wash and inks: the same text on the current plan's tint as on the others' paper. */
const CURRENT = WASH_TONE.currentPlan;

/** The corpus key writing a price for each billing period. */
const PRICE_KEY: Record<BillingInterval, string> = {
  month: 'billing.plans.perMonth',
  year: 'billing.plans.perYear',
};

export interface PlanCardsProps {
  /** `GET /api/billing/plans`. */
  catalogue: PlansResponse;
  /** The caller's tier slug; `''` while it is not known. */
  currentTier: string;
  /** The billing period the prices are shown in and a checkout bills. */
  interval: BillingInterval;
  onIntervalChange: (interval: BillingInterval) => void;
  /** The currency the prices are shown in and a checkout bills, lowercase ISO 4217. */
  currency: string;
  onCurrencyChange: (currency: string) => void;
  /**
   * A paid plan above the caller's was chosen, billed by `interval`: the one
   * picked, or the month for a plan not sold by the year. The currency is the
   * one shown.
   */
  onChoose: (tier: PaidPlanTier, interval: BillingInterval) => void;
  /** A plan below the caller's was chosen: it is changed in the billing portal. */
  onManage?: () => void;
  /** Whether {@link onManage} can open anything: the caller holds a subscription. */
  canManage?: boolean;
  /** Whether the caller can get to `plan` from the plan it holds; every plan when left out. */
  isReachable?: (plan: PlanView) => boolean;
  /** A checkout is starting: every choose button waits. */
  choosePending: boolean;
  /** False until the caller's own subscription has been read. */
  canChoose: boolean;
  /** The caller's account carries the founding offer, applied at checkout. */
  foundingOffer?: boolean;
  /** What the Starter card offers in place of its usual action, current or not: the plan step's "Continue with Starter". */
  starterAction?: ReactNode;
  /** The choose button's words for a plan, given its name; "Upgrade" when left out. */
  chooseLabel?: (planName: string) => string;
}

/** The amount `amounts` holds in `currency`, written as `language` writes money; `null` when it holds none. */
function money(amounts: BillingAmounts | null, currency: string, language: string): string | null {
  const amount = amounts?.[currency];
  return amount == null ? null : formatMinorCurrency(amount, currency, language);
}

/** The currency's name in `language` (« dollar canadien »), or its code when the runtime cannot name it. */
function currencyName(code: string, language: string): string {
  try {
    return new Intl.DisplayNames([language], { type: 'currency' }).of(code.toUpperCase()) ?? code.toUpperCase();
  } catch {
    return code.toUpperCase();
  }
}

/** The plan comparison grid (carnet#1062). */
export function PlanCards({
  catalogue,
  currentTier,
  interval,
  onIntervalChange,
  currency,
  onCurrencyChange,
  onChoose,
  onManage,
  canManage = false,
  isReachable = () => true,
  choosePending,
  canChoose,
  foundingOffer = false,
  starterAction,
  chooseLabel,
}: PlanCardsProps) {
  const { t, language } = useTranslation();
  const { plans, currencies } = catalogue;
  const soldYearly = plans.some((plan) => plan.prices.some((price) => price.interval === 'year'));
  const shownInterval: BillingInterval = soldYearly ? interval : 'month';
  const currentIndex = plans.findIndex((held) => held.tier === currentTier);

  return (
    <div className="space-y-4">
      {(soldYearly || currencies.length > 1) && (
        <div className="flex flex-wrap items-end gap-4">
          {soldYearly && (
            <div className="flex items-center gap-2">
              <SegmentedControl<BillingInterval>
                aria-label={t('billing.plans.intervalLabel')}
                value={shownInterval}
                onChange={onIntervalChange}
                options={[
                  { value: 'month', label: t('billing.plans.monthly'), 'data-testid': 'plan-interval-month' },
                  { value: 'year', label: t('billing.plans.yearly'), 'data-testid': 'plan-interval-year' },
                ]}
              />
              <Badge variant="primary">{t('billing.plans.yearlyBonus')}</Badge>
            </div>
          )}
          {currencies.length > 1 && (
            <div className="w-48">
              <Select
                label={t('billing.plans.currencyLabel')}
                value={currency}
                onChange={(event) => onCurrencyChange(event.target.value)}
                options={currencies.map((code) => ({ value: code, label: currencyName(code, language) }))}
                data-testid="plan-currency"
              />
            </div>
          )}
        </div>
      )}
      {foundingOffer && (
        <p className="text-sm font-medium text-primary" data-testid="founding-offer">
          {t('billing.plans.foundingOffer')}
        </p>
      )}
      <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
        {plans.map((plan, index) => {
          const isCurrent = plan.tier === currentTier;
          const billed = billedInterval(plan, shownInterval);
          return (
            <PlanCard
              key={plan.tier}
              plan={plan}
              interval={billed}
              currency={currency}
              launchEndsOn={catalogue.launch_ends_on}
              isCurrent={isCurrent}
              isUpgrade={plan.prices.length > 0 && index > currentIndex}
              isReachable={isReachable(plan)}
              onChoose={() => onChoose(plan.tier as PaidPlanTier, billed)}
              onManage={onManage}
              canManage={canManage}
              choosePending={choosePending}
              canChoose={canChoose}
              starterAction={plan.tier === 'starter' ? starterAction : undefined}
              chooseLabel={chooseLabel}
            />
          );
        })}
      </div>
      <p className="text-xs text-outline">{t('billing.plans.taxNote')}</p>
    </div>
  );
}

/** One plan column in the comparison grid. */
function PlanCard({
  plan,
  interval,
  currency,
  launchEndsOn,
  isCurrent,
  isUpgrade,
  isReachable,
  onChoose,
  onManage,
  canManage,
  choosePending,
  canChoose,
  starterAction,
  chooseLabel,
}: {
  plan: PlanView;
  interval: BillingInterval;
  currency: string;
  launchEndsOn: string | null;
  isCurrent: boolean;
  /** Whether the plan is sold and above the caller's own in the catalogue's order. */
  isUpgrade: boolean;
  /** Whether this account can get to the plan from the one it holds. */
  isReachable: boolean;
  onChoose: () => void;
  onManage?: () => void;
  canManage: boolean;
  choosePending: boolean;
  canChoose: boolean;
  starterAction?: ReactNode;
  chooseLabel?: (planName: string) => string;
}) {
  const { t, language } = useTranslation();
  const headingId = useId();
  const labelKey = planTierLabelKey(plan.tier);
  // An unknown tier reaches the client as its slug; the server's English name beats the slug.
  const name = labelKey ? t(labelKey) : plan.label;
  const free = !plan.unlimited && plan.prices.length === 0;
  const sold = plan.prices.find((price) => price.interval === interval);
  const amount = sold ? money(sold.amounts, currency, language) : null;
  const price = amount != null
    ? t(PRICE_KEY[interval], { amount })
    : free
    ? t('billing.plans.free')
    : plan.unlimited
    ? t(PLAN_CUSTOM_PRICE_KEY)
    : null;
  // A paid plan not sold in this currency has nothing to check out.
  const choosable = amount != null;

  // `bonus` marks the launch allowance: shown beside the plan's own, never instead of it.
  const lines: { text: string; bonus?: boolean }[] = [];
  if (plan.monthly_replies == null) {
    lines.push({ text: t('billing.plans.unlimitedReplies') });
  } else {
    lines.push({ text: t('billing.plans.monthlyReplies', { count: plan.monthly_replies }) });
    if (plan.launch_monthly_replies != null && launchEndsOn != null) {
      // A civil day: read in UTC, or a reader west of Greenwich sees the day before.
      lines.push({
        text: t('billing.plans.launchReplies', {
          count: plan.launch_monthly_replies,
          date: formatDate(launchEndsOn, language, 'UTC'),
        }),
        bonus: true,
      });
    }
  }
  const extraReply = money(plan.extra_reply, currency, language);
  if (extraReply != null) lines.push({ text: t('billing.plans.extraReply', { amount: extraReply }) });
  if (plan.included_athletes != null) {
    lines.push({ text: t('billing.plans.includedAthletes', { count: plan.included_athletes }) });
    const extraAthlete = money(plan.extra_athlete, currency, language);
    if (extraAthlete != null) lines.push({ text: t('billing.plans.extraAthlete', { amount: extraAthlete }) });
    if (plan.replies_per_extra_athlete != null) {
      lines.push({ text: t('billing.plans.repliesPerExtraAthlete', { count: plan.replies_per_extra_athlete }) });
    }
  }
  if (!plan.unlimited) lines.push({ text: t('billing.plans.toolCallsPerDay', { count: plan.daily_tool_calls }) });

  return (
    <article
      aria-labelledby={headingId}
      className={clsx(
        'rounded-xl border p-5 flex flex-col',
        isCurrent ? `border-success ${CURRENT.fill}` : 'ghost-border',
      )}
    >
      <div className="flex items-center justify-between mb-3">
        <h3 id={headingId} className={`text-base font-semibold ${CURRENT.inks.value}`}>{name}</h3>
        {isCurrent && <Badge variant="success">{t('shell.billingCurrentBadge')}</Badge>}
      </div>
      {price != null && (
        <p className={`mb-3 text-sm font-medium ${CURRENT.inks.value}`}>{price}</p>
      )}
      <ul className="space-y-2 text-sm flex-1">
        {lines.map((line) => (
          <li
            key={line.text}
            className={line.bonus ? 'font-medium text-primary' : CURRENT.inks.label}
            data-testid={line.bonus ? 'plan-launch-bonus' : undefined}
          >
            {line.text}
          </li>
        ))}
      </ul>
      <div className="mt-4">
        {starterAction !== undefined ? (
          starterAction
        ) : isCurrent ? (
          <Button disabled variant="secondary" className="w-full">
            {t('shell.billingCurrentPlanLabel')}
          </Button>
        ) : plan.unlimited || !isReachable ? null : isUpgrade ? (
          choosable ? (
            <Button onClick={onChoose} disabled={choosePending || !canChoose} className="w-full">
              {choosePending ? t('shell.billingRedirecting') : chooseLabel ? chooseLabel(name) : t('shell.billingUpgrade')}
            </Button>
          ) : null
        ) : onManage ? (
          <Button onClick={onManage} disabled={!canManage} variant="secondary" className="w-full">
            {t('shell.billingDowngrade')}
          </Button>
        ) : null}
      </div>
    </article>
  );
}
