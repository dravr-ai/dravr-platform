// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The page after a paid Checkout: waits for the payment's webhook before saying the plan is on
// ABOUTME: A pending account waits for its activation, an active one for a live subscription; a slow wait lets them go on

import { useEffect, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import {
  QUERY_KEYS,
  billingLabel,
  hasPaymentProblem,
  isLiveSubscription,
  planTierLabelKey,
} from '@pierre/shared-constants';
import { authApi, billingApi } from '../../services/api';
import { useAuth } from '../../hooks/useAuth';
import { GateShell } from '../GateShell';
import { Button } from '../ui';

/** How often the server is asked whether the payment landed. */
export const CONFIRM_POLL_MS = 3_000;
/** How long before the page says the wait is long and lets the athlete go on. */
export const CONFIRM_SLOW_MS = 60_000;

/**
 * Whether a subscription in `status` is a plan that is on. Live alone is not
 * enough: an `incomplete`, `past_due` or `unpaid` row still exists at the
 * provider but owes its payment, and a `paused` one has no tier.
 */
function planIsOn(status: string): boolean {
  return isLiveSubscription(status) && !hasPaymentProblem(status) && status !== 'paused';
}

interface PaymentConfirmingProps {
  /**
   * Leaves the page: the app takes over from the URL it sets. `activated`
   * says the payment opened a pending account, which starts its onboarding.
   */
  onDone: (activated: boolean) => void;
}

/**
 * Back from Checkout with `?upgrade=success` (carnet#1062 Slice 6).
 *
 * Checkout's return proves nothing: the plan is on once the provider's
 * webhook lands. A pending account waits until the payment activates it;
 * an active one until its subscription is live. Neither is guaranteed: a
 * held address or a suspended account is never activated by a payment, so
 * after a minute the page says the wait is long and lets the athlete go on.
 * Read failures are ignored; the next tick asks again.
 */
export function PaymentConfirming({ onDone }: PaymentConfirmingProps) {
  const { t } = useTranslation();
  const { user, updateUser } = useAuth();
  const queryClient = useQueryClient();
  const [activePlan, setActivePlan] = useState<string | null>(null);
  const [slow, setSlow] = useState(false);
  const pending = user?.user_status === 'pending';
  // Whether the account was pending when the page opened: it is active by the time it leaves.
  const [openedPending] = useState(pending);

  useEffect(() => {
    if (activePlan != null) return undefined;
    let cancelled = false;
    const check = async () => {
      try {
        const subscription = await billingApi.getSubscription();
        const live = subscription != null && planIsOn(subscription.status);
        if (!live || cancelled) return;
        if (pending) {
          const { user: fresh } = await authApi.getSession();
          if (cancelled || fresh.user_status !== 'active') return;
          updateUser({ user_status: fresh.user_status });
        }
        if (cancelled) return;
        // The plan step, the Usage gate and the page read these again on the way in.
        void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.billing.all });
        setActivePlan(subscription.plan_tier);
      } catch {
        // The next tick asks again.
      }
    };
    void check();
    const timer = window.setInterval(() => void check(), CONFIRM_POLL_MS);
    const slowTimer = window.setTimeout(() => setSlow(true), CONFIRM_SLOW_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
      window.clearTimeout(slowTimer);
    };
  }, [activePlan, pending, queryClient, updateUser]);

  if (activePlan != null) {
    return (
      <GateShell
        testId="payment-confirmed"
        title={t('billing.confirm.active', { plan: billingLabel(activePlan, planTierLabelKey, t) })}
      >
        <Button size="lg" variant="gradient" onClick={() => onDone(openedPending)} className="w-full">
          {t('billing.confirm.continue')}
        </Button>
      </GateShell>
    );
  }

  return (
    <GateShell testId="payment-confirming" title={t('billing.confirm.title')} intro={t('billing.confirm.body')}>
      <div className="flex justify-center" aria-hidden="true">
        <div className="h-8 w-8 rounded-full border-2 border-primary border-t-transparent animate-spin" />
      </div>
      {slow && (
        <div className="space-y-3" role="status" aria-live="polite">
          <p className="text-sm text-on-surface-variant text-center">{t('billing.confirm.slow')}</p>
          <Button size="lg" variant="secondary" onClick={() => onDone(openedPending)} className="w-full">
            {t('billing.confirm.continue')}
          </Button>
        </div>
      )}
    </GateShell>
  );
}
