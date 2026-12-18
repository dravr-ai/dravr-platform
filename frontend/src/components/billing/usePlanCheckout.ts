// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Starts a paid plan's hosted checkout, the one path every plan page takes, and words what refused it
// ABOUTME: A plan already held opens the billing portal instead; back from a cancelled checkout, it says nothing was charged

import { useEffect, useState } from 'react';
import { useMutation } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import type { BillingInterval, PaidPlanTier } from '@pierre/shared-types';
import { apiErrorStatus, describeApiError, refusalAction, refusalReason } from '@pierre/ui-logic';
import { billingApi } from '../../services/api';
import { BILLING_RETURN_PATH, UPGRADE_CANCELLED, UPGRADE_PARAM, UPGRADE_SUCCEEDED } from '../../constants/billingReturn';

/** The `details.reason` of a checkout refused because paid plans are not open to the account. */
const BILLING_CLOSED_REASON = 'billing_closed';

/**
 * The `details.action` of the 409 a checkout answers for an account that
 * already holds a plan: the server sells one plan at a time, and a held plan
 * is changed in the portal.
 */
const OPEN_PORTAL_ACTION = 'open_billing_portal';

/** What a checkout bills: the plan, how often, and in which currency. */
export interface PlanCheckoutChoice {
  tier: PaidPlanTier;
  interval: BillingInterval;
  /** Lowercase ISO 4217; the server bills its own default when left out. */
  currency?: string;
}

/** Thrown when the portal a 409 sent us to could not be opened either. */
class PortalUnavailable extends Error {}

/** Where the hosted pages send the athlete back. */
function returnUrl(upgrade?: string): string {
  const base = `${window.location.origin}${BILLING_RETURN_PATH}`;
  return upgrade ? `${base}?${UPGRADE_PARAM}=${upgrade}` : base;
}

/** Drops `?upgrade=` from the address bar, so a refresh or a copied link does not carry it. */
function stripUpgradeParam(params: URLSearchParams): void {
  params.delete(UPGRADE_PARAM);
  const query = params.toString();
  window.history.replaceState(
    null,
    '',
    `${window.location.pathname}${query ? `?${query}` : ''}${window.location.hash}`,
  );
}

export interface PlanCheckout {
  /** Starts the checkout for `choice`, or opens the portal when a plan is already held. */
  start: (choice: PlanCheckoutChoice) => void;
  /** True from the press until the browser leaves for the provider, or the start fails. */
  isPending: boolean;
  /** Why the last start failed, as a sentence; `null` when nothing failed. */
  error: string | null;
  /** A standing note that is not a failure: back from a checkout the athlete cancelled. */
  notice: string | null;
}

/**
 * The one checkout every plan page starts (carnet#1062).
 *
 * A plan already held answers 409 with `details.action` `open_billing_portal`:
 * the portal opens on it instead, and an account that cannot open the portal
 * (a pending one, whose plan is not active yet) is told it already has a plan.
 * Billing closed to the account reads `billing.plans.closed`; anything else is
 * worded by `describeApiError`.
 */
export function usePlanCheckout(): PlanCheckout {
  const { t } = useTranslation();
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Back from a checkout the athlete left: say so once, and drop the parameter.
  // The success return belongs to the page that confirms the payment.
  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    if (params.get(UPGRADE_PARAM) !== UPGRADE_CANCELLED) return;
    stripUpgradeParam(params);
    setNotice(t('billing.plans.cancelled'));
  }, [t]);

  const mutation = useMutation({
    mutationFn: async ({ tier, interval, currency }: PlanCheckoutChoice): Promise<string> => {
      try {
        const { checkout_url } = await billingApi.startCheckout({
          tier,
          interval,
          currency,
          success_url: returnUrl(UPGRADE_SUCCEEDED),
          cancel_url: returnUrl(UPGRADE_CANCELLED),
        });
        return checkout_url;
      } catch (refusal) {
        if (apiErrorStatus(refusal) !== 409 || refusalAction(refusal) !== OPEN_PORTAL_ACTION) throw refusal;
        try {
          const { portal_url } = await billingApi.openPortal({ return_url: returnUrl() });
          return portal_url;
        } catch {
          throw new PortalUnavailable();
        }
      }
    },
    onMutate: () => {
      setError(null);
      setNotice(null);
    },
    onSuccess: (url) => {
      window.location.href = url;
    },
    onError: (refusal) => {
      if (refusal instanceof PortalUnavailable) {
        setError(t('billing.plans.alreadySubscribed'));
      } else if (apiErrorStatus(refusal) === 403 && refusalReason(refusal) === BILLING_CLOSED_REASON) {
        setError(t('billing.plans.closed'));
      } else {
        setError(describeApiError(refusal, { t, fallbackKey: 'shell.billingCheckoutFailed' }));
      }
    },
  });

  return { start: mutation.mutate, isPending: mutation.isPending, error, notice };
}
