// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The onboarding plan step: Starter for free, or a paid plan through Checkout, asked once before the app
// ABOUTME: The plans page's cards and checkout; Starter's choice is PUT /api/billing/plan-step, which activates nothing

import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { BillingInterval, BillingPlanStep } from '@pierre/shared-types';
import { describeApiError } from '@pierre/ui-logic';
import { billingApi } from '../../services/api';
import { useAuth } from '../../hooks/useAuth';
import { GateShell } from '../GateShell';
import { Alert, Button } from '../ui';
import { PlanCards } from './PlanCards';
import { usePlanCheckout } from './usePlanCheckout';

/**
 * The plan step (carnet#1062 Slice 6), asked between the legal gate and the
 * app of a pending or an active account the server asks.
 *
 * A paid plan goes through Checkout, and its payment opens a pending
 * account. Starter records the choice and nothing more: a pending account
 * still waits for its approval, so the step says what happens next.
 */
export function PlanStep() {
  const { t } = useTranslation();
  const { user, logout } = useAuth();
  const queryClient = useQueryClient();
  const pending = user?.user_status === 'pending';

  const plansQuery = useQuery({
    queryKey: QUERY_KEYS.billing.plans(),
    queryFn: () => billingApi.getPlans(),
  });
  const [interval, setPlanInterval] = useState<BillingInterval>('month');
  const [pickedCurrency, setPickedCurrency] = useState<string | null>(null);
  const currency = pickedCurrency ?? plansQuery.data?.currency;
  const checkout = usePlanCheckout();

  const starter = useMutation({
    mutationFn: () => billingApi.choosePlanStep('starter'),
    onSuccess: (answer) => {
      // The answer is the step as it now stands: the gate reads it and lets the app in.
      queryClient.setQueryData<BillingPlanStep>(QUERY_KEYS.billing.planStep(), {
        ask: answer.ask,
        reason: answer.reason,
        chosen: answer.chosen,
      });
    },
  });

  const error = starter.isError
    ? describeApiError(starter.error, { t, fallbackKey: 'billing.planStep.saveFailed' })
    : checkout.error;
  const busy = starter.isPending || checkout.isPending;

  return (
    <GateShell
      testId="plan-step"
      wide
      title={t('billing.planStep.title')}
      intro={t('billing.planStep.intro')}
    >
      {checkout.notice && (
        <Alert tone="info" role="status" className="border px-4 py-3">
          {checkout.notice}
        </Alert>
      )}
      {error && (
        <Alert tone="error" role="alert" aria-live="polite" className="border px-4 py-3">
          {error}
        </Alert>
      )}

      {plansQuery.isPending ? (
        <div className="grid grid-cols-1 md:grid-cols-3 gap-4 animate-pulse" aria-hidden="true">
          {[1, 2, 3].map((key) => (
            <div key={key} className="h-48 bg-surface-container-high rounded-xl" />
          ))}
        </div>
      ) : plansQuery.data && currency ? (
        <PlanCards
          catalogue={plansQuery.data}
          currentTier=""
          interval={interval}
          onIntervalChange={setPlanInterval}
          currency={currency}
          onCurrencyChange={setPickedCurrency}
          onChoose={(tier, billed) => checkout.start({ tier, interval: billed, currency })}
          choosePending={busy}
          canChoose={!busy}
          chooseLabel={(name) => t('billing.plans.choose', { plan: name })}
          starterAction={
            <Button
              onClick={() => starter.mutate()}
              loading={starter.isPending}
              disabled={busy}
              variant="secondary"
              className="w-full"
              data-testid="plan-step-starter"
            >
              {starter.isPending ? t('billing.planStep.saving') : t('billing.planStep.continueStarter')}
            </Button>
          }
        />
      ) : (
        <div className="space-y-3 text-center">
          <p className="text-sm text-on-surface-variant">{t('billing.plans.loadFailed')}</p>
          <Button variant="secondary" onClick={() => void plansQuery.refetch()}>
            {t('common.retry')}
          </Button>
        </div>
      )}

      {pending && (
        <div className="space-y-1 text-sm text-on-surface-variant text-center" data-testid="plan-step-pending-note">
          <p>{t('billing.planStep.pendingPaidNote')}</p>
          <p>{t('billing.planStep.pendingStarterNote')}</p>
        </div>
      )}

      <div className="flex justify-center">
        <Button variant="tertiary" onClick={logout}>
          {t('auth.signOutButton')}
        </Button>
      </div>
    </GateShell>
  );
}

/** A pending account whose plan step could not be read: it can only pay through the step, so it may try again. */
export function PlanStepUnavailable({ onRetry }: { onRetry: () => void }) {
  const { t } = useTranslation();
  const { logout } = useAuth();
  return (
    <GateShell testId="plan-step-unavailable" title={t('billing.planStep.title')} intro={t('billing.planStep.loadFailed')}>
      <div className="space-y-3">
        <Button size="lg" variant="gradient" onClick={onRetry} className="w-full">
          {t('common.retry')}
        </Button>
        <Button size="lg" variant="secondary" onClick={logout} className="w-full">
          {t('auth.signOutButton')}
        </Button>
      </div>
    </GateShell>
  );
}
