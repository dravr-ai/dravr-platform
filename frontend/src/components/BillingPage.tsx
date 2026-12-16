// ABOUTME: The user-facing billing page — subscription, plan picker, invoices, quota gauges
// ABOUTME: Drives /api/billing/checkout, /portal, /subscription, /invoices, /users/me/quota
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { useEffect, useState } from 'react';
import { useQuery, useMutation } from '@tanstack/react-query';
import { billingApi } from '../services/api';
import { track } from '../services/analytics';
import type { PaidPlanTier, PlanView } from '@pierre/shared-types';
import {
  PLAN_INCLUDED_USAGE_LABEL_KEY,
  PLAN_LIMIT_ROWS,
  PLAN_PER_MONTH_KEY,
  PLAN_UNLIMITED_KEY,
  PLAN_INCLUDED_CUSTOM_KEY,
  QUERY_KEYS,
  billingLabel,
  hasPaymentProblem,
  invoiceStatusLabelKey,
  planTierLabelKey,
  quotaCounterLabelKey,
  subscriptionStatusLabelKey,
} from '@pierre/shared-constants';
import { useAuth } from '../hooks/useAuth';
import { useFeatureFlags, FEATURE_KEYS } from '../hooks/useFeatureFlags';
import { ALERT_TONE, Button, Card } from './ui';
import { WASH_TONE } from './ui/washTone';
import { Badge } from './ui/Badge';
import { useTranslation } from '@pierre/i18n';
import { formatCompactNumber, formatCount, formatDate, formatMajorCurrency, formatMinorCurrency } from '@pierre/chat-utils';
import { describeApiError } from '@pierre/ui-logic';

/** The plan card's wash and inks: the same text on the current plan's tint as on the others' paper. */
const CURRENT = WASH_TONE.currentPlan;

/** The plan badge's tone: a tier nothing has told the page yet is neither free nor paid. */
function tierBadgeVariant(tier: string): 'neutral' | 'warning' | 'success' {
  if (tier === '') return 'neutral';
  return tier === 'starter' ? 'warning' : 'success';
}

function formatCurrency(amount: number | undefined, currency: string | undefined, language: string): string {
  if (amount == null) return '—';
  return formatMinorCurrency(amount, currency ?? 'usd', language);
}

export default function BillingPage() {
  const { t, language } = useTranslation();
  const { user } = useAuth();
  const { flags: featureFlags } = useFeatureFlags();
  const showBillingHeader = featureFlags[FEATURE_KEYS.billingHeader];
  const [error, setError] = useState<string | null>(null);

  const subscriptionQuery = useQuery({
    queryKey: QUERY_KEYS.billing.subscription(),
    queryFn: () => billingApi.getSubscription(),
  });

  const invoicesQuery = useQuery({
    queryKey: QUERY_KEYS.billing.invoices(),
    queryFn: () => billingApi.listInvoices(),
    enabled: subscriptionQuery.data != null,
  });

  const quotaQuery = useQuery({
    queryKey: QUERY_KEYS.billing.quota(),
    queryFn: () => billingApi.getMyQuota(),
  });

  const plansQuery = useQuery({
    queryKey: QUERY_KEYS.billing.plans(),
    queryFn: () => billingApi.getPlans(),
  });

  const checkoutMutation = useMutation({
    mutationFn: (tier: PaidPlanTier) => {
      if (!user) throw new Error('not authenticated');
      track({ name: 'checkout_started', props: { tier } });
      const successUrl = `${window.location.origin}/billing?upgrade=success`;
      const cancelUrl = `${window.location.origin}/billing?upgrade=cancel`;
      return billingApi.startCheckout({
        tier,
        success_url: successUrl,
        cancel_url: cancelUrl,
      });
    },
    onSuccess: (data) => {
      window.location.href = data.checkout_url;
    },
    onError: (e) => setError(describeApiError(e, { t, fallbackKey: 'shell.billingCheckoutFailed' })),
  });

  const portalMutation = useMutation({
    mutationFn: () => {
      const sub = subscriptionQuery.data;
      if (!sub) throw new Error('no subscription on file');
      return billingApi.openPortal({
        return_url: `${window.location.origin}/billing`,
      });
    },
    onSuccess: (data) => {
      window.location.href = data.portal_url;
    },
    onError: (e) => setError(describeApiError(e, { t, fallbackKey: 'shell.billingPortalOpenFailed' })),
  });

  const sub = subscriptionQuery.data;
  // Prefer the subscription row, then the quota endpoint's tier (resolved
  // server-side from users.tier — authoritative), then the auth-context
  // user as a last resort. The stored auth user may omit `tier`, so relying
  // on it alone mislabels a paid user as Starter.
  const tier = sub?.plan_tier ?? quotaQuery.data?.tier ?? user?.tier ?? '';
  const tierLabel = billingLabel(tier, planTierLabelKey, t);
  const paymentProblem = hasPaymentProblem(sub?.status);
  const statusLabel = sub ? billingLabel(sub.status, subscriptionStatusLabelKey, t) : '';

  // Checkout success return path: the provider redirects to
  // `/billing?upgrade=success` once payment completes. Fire the funnel-close
  // events once the subscription row has resolved to the new paid tier, then
  // strip the query param so a refresh doesn't double-count. Gated on the
  // resolved `tier` so we report the real destination plan, not a guess.
  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    if (params.get('upgrade') !== 'success') return;
    if (subscriptionQuery.isLoading) return;
    track({ name: 'checkout_completed', props: { tier } });
    track({ name: 'tier_changed', props: { from: 'starter', to: tier } });
    params.delete('upgrade');
    const query = params.toString();
    const cleaned = `${window.location.pathname}${query ? `?${query}` : ''}${window.location.hash}`;
    window.history.replaceState(null, '', cleaned);
  }, [subscriptionQuery.isLoading, tier]);

  return (
    <div className="space-y-6 max-w-5xl mx-auto">
      {paymentProblem && (
        <div className={`${ALERT_TONE.error.tone} rounded-xl p-4 border`}>
          <div className="flex items-start justify-between gap-4">
            <div>
              <h3 className="text-sm font-semibold">
                {t('shell.billingPaymentProblem')}
              </h3>
              <p className="mt-1 text-sm text-on-surface-variant">
                {t('app.lastPaymentFailed', { plan: tierLabel, status: statusLabel })}
              </p>
            </div>
            <Button
              onClick={() => portalMutation.mutate()}
              disabled={portalMutation.isPending}
              variant="danger"
              className="shrink-0"
            >
              {portalMutation.isPending ? t('shell.billingPortalOpening') : t('shell.billingUpdatePayment')}
            </Button>
          </div>
        </div>
      )}
      {showBillingHeader && (
      <Card variant="dark" className="p-6">
        <div className="flex items-center justify-between mb-4">
          <div>
            <h2 className="text-lg font-semibold text-on-surface">{t('shell.billingCurrentPlanHeading')}</h2>
            <p className="text-sm text-on-surface-variant">
              {t('shell.billingSubtitle')}
            </p>
          </div>
          <Badge variant={tierBadgeVariant(tier)} data-testid="current-plan">{tierLabel}</Badge>
        </div>

        {subscriptionQuery.isLoading ? (
          <div className="animate-pulse h-6 bg-surface-container-high rounded w-1/3" />
        ) : sub ? (
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4 text-sm">
            <div>
              <div className="text-on-surface-variant">{t('auth.statusFieldLabel')}</div>
              <div className="font-medium text-on-surface">{statusLabel}</div>
            </div>
            <div>
              <div className="text-on-surface-variant">{t('shell.billingPeriodEnd')}</div>
              <div className="font-medium text-on-surface">
                {sub.current_period_end
                  ? formatDate(sub.current_period_end, language)
                  : '—'}
              </div>
            </div>
            <div>
              <div className="text-on-surface-variant">{t('shell.billingCustomer', { provider: sub.provider })}</div>
              <div className="font-mono text-xs text-on-surface">{sub.provider_customer_id}</div>
            </div>
            <div>
              <div className="text-on-surface-variant">{t('shell.billingCancelAtPeriodEnd')}</div>
              <div className="font-medium text-on-surface">{sub.cancel_at_period_end ? t('common.yes') : t('common.no')}</div>
            </div>
          </div>
        ) : (
          <p className="text-sm text-on-surface-variant">
            {t('shell.billingNoSubscription')}
          </p>
        )}

        <div className="mt-6 flex items-center space-x-3">
          {tier !== 'professional' && (
            <Button
              onClick={() => checkoutMutation.mutate('professional')}
              disabled={checkoutMutation.isPending}
            >
              {checkoutMutation.isPending ? t('shell.billingRedirecting') : t('shell.billingUpgradeProfessional')}
            </Button>
          )}
          {tier !== 'enterprise' && (
            <Button
              onClick={() => checkoutMutation.mutate('enterprise')}
              disabled={checkoutMutation.isPending}
              variant="secondary"
            >
              {t('shell.billingTalkToSalesEnterprise')}
            </Button>
          )}
          {sub != null && (
            <Button
              onClick={() => portalMutation.mutate()}
              disabled={portalMutation.isPending}
              variant="secondary"
            >
              {portalMutation.isPending ? t('shell.billingPortalOpening') : t('shell.billingManageSubscription')}
            </Button>
          )}
        </div>

        {sub != null && (
          <p className="mt-3 text-xs text-on-surface-variant">
            {sub.cancel_at_period_end
              ? t('shell.billingCancelScheduled')
              : t('shell.billingManageHint')}
          </p>
        )}
      </Card>
      )}

      {/* Outside the header card: the plan cards below also start a checkout,
          and they show when the header does not. */}
      {error && (
        <p role="alert" className="text-sm text-error">{t('frag.errorLabel')} {error}</p>
      )}

      <Card variant="dark" className="p-6">
        <h2 className="text-lg font-semibold text-on-surface mb-1">{t('shell.billingPlans')}</h2>
        <p className="text-sm text-on-surface-variant mb-4">
          {t('shell.billingPlanCompareHint')}
        </p>
        {plansQuery.isLoading ? (
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4 animate-pulse">
            {[1, 2, 3].map((k) => (
              <div key={k} className="h-48 bg-surface-container-high rounded-xl" />
            ))}
          </div>
        ) : plansQuery.data?.plans ? (
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
            {plansQuery.data.plans.map((plan) => (
              <PlanCard
                key={plan.tier}
                plan={plan}
                isCurrent={plan.tier === tier}
                onUpgrade={() =>
                  checkoutMutation.mutate(plan.tier as PaidPlanTier)
                }
                onManage={() => (sub != null ? portalMutation.mutate() : undefined)}
                checkoutPending={checkoutMutation.isPending}
                hasSubscription={sub != null}
              />
            ))}
          </div>
        ) : (
          <p className="text-sm text-on-surface-variant">{t('shell.billingPlanUnavailable')}</p>
        )}
      </Card>

      <Card variant="dark" className="p-6">
        <h2 className="text-lg font-semibold text-on-surface mb-4">{t('shell.billingUsageQuota')}</h2>
        {quotaQuery.isLoading ? (
          <div className="space-y-3 animate-pulse">
            {[1, 2, 3].map((k) => (
              <div key={k} className="h-4 bg-surface-container-high rounded w-2/3" />
            ))}
          </div>
        ) : quotaQuery.data?.counters ? (
          <div className="space-y-3">
            {quotaQuery.data.counters.map((c) => {
              const pct = c.limit > 0 ? Math.min(100, (c.current / c.limit) * 100) : 0;
              const color = c.burst_zone
                ? 'bg-error'
                : c.warning
                ? 'bg-warning'
                : 'bg-success';
              return (
                <div key={c.counter_type}>
                  <div className="flex justify-between text-sm mb-1">
                    <span className="text-on-surface-variant">
                      {billingLabel(c.counter_type, quotaCounterLabelKey, t)}
                    </span>
                    <span className="font-medium text-on-surface">
                      {formatCount(c.current, language)} / {c.limit === Number.MAX_SAFE_INTEGER ? '∞' : formatCount(c.limit, language)}
                    </span>
                  </div>
                  <div className="w-full bg-surface-container-high rounded-full h-2">
                    <div
                      className={`h-2 rounded-full transition-all ${color}`}
                      style={{ width: `${pct}%` }}
                    />
                  </div>
                </div>
              );
            })}
          </div>
        ) : (
          <p className="text-sm text-on-surface-variant">{t('shell.billingQuotaUnavailable')}</p>
        )}
      </Card>

      <Card variant="dark" className="p-6">
        <h2 className="text-lg font-semibold text-on-surface mb-4">{t('shell.billingInvoices')}</h2>
        {invoicesQuery.isLoading ? (
          <div className="animate-pulse h-4 bg-surface-container-high rounded w-1/2" />
        ) : invoicesQuery.data?.invoices?.length ? (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead>
                <tr className="text-on-surface-variant border-b ghost-border">
                  <th className="text-left py-2">{t('shell.billingInvoiceDate')}</th>
                  <th className="text-left py-2">{t('shell.billingInvoiceNumber')}</th>
                  <th className="text-left py-2">{t('shell.billingAmount')}</th>
                  <th className="text-left py-2">{t('auth.statusFieldLabel')}</th>
                  <th className="text-left py-2">{t('shell.billingInvoiceLink')}</th>
                </tr>
              </thead>
              <tbody>
                {invoicesQuery.data.invoices.map((inv, idx) => (
                  <tr key={inv.id ?? idx} className="border-b ghost-border last:border-none">
                    <td className="py-2 text-on-surface">
                      {inv.created ? formatDate(new Date(inv.created * 1000).toISOString(), language) : '—'}
                    </td>
                    <td className="py-2 text-on-surface font-mono text-xs">{inv.number ?? '—'}</td>
                    <td className="py-2 text-on-surface">
                      {formatCurrency(inv.amount_paid ?? inv.amount_due, inv.currency, language)}
                    </td>
                    <td className="py-2 text-on-surface">
                      {billingLabel(inv.status, invoiceStatusLabelKey, t)}
                    </td>
                    <td className="py-2">
                      {inv.hosted_invoice_url ? (
                        <a
                          href={inv.hosted_invoice_url}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="text-primary hover:underline"
                        >
                          {t('shell.billingViewInvoice')}
                        </a>
                      ) : (
                        '—'
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="text-sm text-on-surface-variant">
            {sub ? t('shell.billingNoInvoices') : t('shell.billingInvoicesAfterFirstPeriod')}
          </p>
        )}
      </Card>
    </div>
  );
}

/** One plan column in the comparison grid. */
function PlanCard({
  plan,
  isCurrent,
  onUpgrade,
  onManage,
  checkoutPending,
  hasSubscription,
}: {
  plan: PlanView;
  isCurrent: boolean;
  onUpgrade: () => void;
  onManage: () => void;
  checkoutPending: boolean;
  hasSubscription: boolean;
}) {
  const { t, language } = useTranslation();
  const cap = (value: number): string =>
    plan.unlimited ? t(PLAN_UNLIMITED_KEY) : formatCompactNumber(value, t, language);
  const includedUsage = plan.included_usd != null
    ? t(PLAN_PER_MONTH_KEY, { amount: formatMajorCurrency(plan.included_usd, 'usd', language) })
    : plan.unlimited
    ? t(PLAN_INCLUDED_CUSTOM_KEY)
    : '—';
  const features: Array<[string, string]> = [
    ...PLAN_LIMIT_ROWS.map((row): [string, string] => [t(row.labelKey), cap(plan[row.field])]),
    [t(PLAN_INCLUDED_USAGE_LABEL_KEY), includedUsage],
  ];

  return (
    <div
      className={`rounded-xl border p-5 flex flex-col ${
        isCurrent ? `border-success ${CURRENT.fill}` : 'ghost-border'
      }`}
    >
      <div className="flex items-center justify-between mb-3">
        <h3 className={`text-base font-semibold ${CURRENT.inks.value}`}>{plan.label}</h3>
        {isCurrent && <Badge variant="success">{t('shell.billingCurrentBadge')}</Badge>}
      </div>
      <ul className="space-y-2 text-sm flex-1">
        {features.map(([label, value]) => (
          <li key={label} className="flex justify-between gap-2">
            <span className={CURRENT.inks.label}>{label}</span>
            <span className={`font-medium ${CURRENT.inks.value}`}>{value}</span>
          </li>
        ))}
      </ul>
      <div className="mt-4">
        {isCurrent ? (
          <Button disabled variant="secondary" className="w-full">
            {t('shell.billingCurrentPlanLabel')}
          </Button>
        ) : plan.tier === 'enterprise' ? (
          <Button onClick={onUpgrade} disabled={checkoutPending} variant="secondary" className="w-full">
            {t('shell.billingTalkToSales')}
          </Button>
        ) : plan.tier === 'professional' ? (
          <Button
            onClick={onUpgrade}
            disabled={checkoutPending}
            className="w-full"
          >
            {checkoutPending ? t('shell.billingRedirecting') : t('shell.billingUpgrade')}
          </Button>
        ) : (
          <Button onClick={onManage} disabled={!hasSubscription} variant="secondary" className="w-full">
            {t('shell.billingDowngrade')}
          </Button>
        )}
      </div>
    </div>
  );
}
