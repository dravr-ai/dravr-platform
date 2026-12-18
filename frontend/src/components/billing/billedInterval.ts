// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The billing period a plan's checkout bills by, given the period the athlete picked
// ABOUTME: A plan sold by the month only keeps its monthly price and checkout when « Yearly » is picked

import type { BillingInterval, PlanView } from '@pierre/shared-types';

/**
 * The period `plan` bills by when `chosen` is picked: `chosen` when the plan
 * is sold by it, else the month, so a plan sold monthly only keeps its price
 * and its checkout under « Yearly ».
 */
export function billedInterval(plan: PlanView | undefined, chosen: BillingInterval): BillingInterval {
  return plan?.prices.some((price) => price.interval === chosen) ? chosen : 'month';
}
