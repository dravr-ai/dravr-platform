// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Whether the signed-in account meets the plan step, the confirmation of a payment, or the app
// ABOUTME: Reads GET /api/billing/plan-step once per signed-in load; the return from Checkout is read off the URL

import { useQuery } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { hasAdminRole, type User } from '@pierre/shared-types';
import { billingApi } from '../services/api';
import { BILLING_RETURN_PATH, UPGRADE_CANCELLED, UPGRADE_PARAM, UPGRADE_SUCCEEDED } from '../constants/billingReturn';

/** What App shows between the legal gate and the rest of the app. */
export type PlanStepGate =
  /** Nothing: the app opens. */
  | { kind: 'none' }
  /** The plan step is being read: nothing is drawn yet. */
  | { kind: 'loading' }
  /** Back from a paid Checkout: wait for the payment to land. */
  | { kind: 'confirming' }
  /** The plan step asks. */
  | { kind: 'ask' }
  /** A pending account whose step could not be read: it can only pay through it, so it may retry. */
  | { kind: 'failed'; retry: () => void };

/** Which return from Checkout the URL carries, if any. */
export function checkoutReturn(location: Pick<Location, 'pathname' | 'search'>): 'success' | 'cancel' | null {
  if (location.pathname !== BILLING_RETURN_PATH) return null;
  const upgrade = new URLSearchParams(location.search).get(UPGRADE_PARAM);
  if (upgrade === UPGRADE_SUCCEEDED) return 'success';
  return upgrade === UPGRADE_CANCELLED ? 'cancel' : null;
}

/**
 * The plan step's gate (carnet#1062 Slice 6).
 *
 * Read once per signed-in load and never again on focus or a timer: each
 * read that asks is counted as the step shown. Nobody is asked under
 * impersonation (a support session may not choose), nor a suspended account,
 * nor an admin (the server skips admins; not reading saves the request).
 *
 * A failed read never stands between an active account and the app. A
 * pending account is asked to retry instead: the step is the only way it
 * can pay to open its account.
 */
export function usePlanStepGate(
  user: Pick<User, 'user_status' | 'role'> | null | undefined,
  isImpersonating: boolean,
  location: Pick<Location, 'pathname' | 'search'> = window.location,
): PlanStepGate {
  const eligible =
    user != null &&
    !isImpersonating &&
    (user.user_status === 'active' || user.user_status === 'pending') &&
    !hasAdminRole(user);
  const returning = eligible ? checkoutReturn(location) : null;

  const step = useQuery({
    queryKey: QUERY_KEYS.billing.planStep(),
    queryFn: () => billingApi.getPlanStep(),
    enabled: eligible && returning !== 'success',
    staleTime: Infinity,
    gcTime: Infinity,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    refetchOnMount: false,
    retry: 1,
  });

  if (!eligible) return { kind: 'none' };
  if (returning === 'success') return { kind: 'confirming' };
  if (step.isPending) return { kind: 'loading' };
  if (step.isError) {
    return user.user_status === 'pending'
      ? { kind: 'failed', retry: () => void step.refetch() }
      : { kind: 'none' };
  }
  return step.data.ask ? { kind: 'ask' } : { kind: 'none' };
}
