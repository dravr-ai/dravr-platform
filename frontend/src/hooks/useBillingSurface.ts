// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Whether the athlete's Usage surface (plan, quota, invoices) is offered — the one gate Dashboard and its tests read
// ABOUTME: Shown when the server's billing_launch.open switch is on (GET /api/billing/plans `open`) or the account holds a subscription

import { useQuery } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { billingApi } from '../services/api';

/** The plans catalogue and the subscription row change rarely: a minute keeps navigation from re-reading them. */
const STALE_MS = 60_000;

/** The Usage surface's gate, as the Dashboard reads it. */
export interface BillingSurface {
  /** Offer Usage: paid plans are open, or the account already holds a subscription to show. */
  shown: boolean;
  /**
   * Whether `shown` is final. False while a read that could still open the
   * surface is in flight, so a deep link to Usage is held, not sent home on a
   * guess; true once both reads have answered or failed, or one shows it.
   */
  settled: boolean;
}

/**
 * The Usage surface's gate (carnet#1062). The server's one switch,
 * `billing_launch.open`, reaches the web as `open` on the public
 * `GET /api/billing/plans`; an account that subscribed keeps its plan page
 * whatever the switch says, so `GET /api/billing/subscription` (`null` on the
 * server's 404) opens it too. While loading the surface is hidden; a failed
 * read hides it unless the other read shows it.
 *
 * `enabled` false (the admin console, which has no Usage surface) reads
 * nothing and answers hidden and settled.
 */
export function useBillingSurface(enabled = true): BillingSurface {
  const plans = useQuery({
    queryKey: QUERY_KEYS.billing.plans(),
    queryFn: () => billingApi.getPlans(),
    enabled,
    staleTime: STALE_MS,
  });
  const subscription = useQuery({
    queryKey: QUERY_KEYS.billing.subscription(),
    queryFn: () => billingApi.getSubscription(),
    enabled,
    staleTime: STALE_MS,
  });

  if (!enabled) return { shown: false, settled: true };
  const shown = plans.data?.open === true || subscription.data != null;
  return { shown, settled: shown || (!plans.isPending && !subscription.isPending) };
}
