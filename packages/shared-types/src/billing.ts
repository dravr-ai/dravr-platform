// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The billing shapes the web app reads — subscription, invoices, plan catalogue, quota snapshot, checkout/portal, plan step
// ABOUTME: Mirrors pierre_routes_billing::billing and pierre_server::routes::user_profile's quota response

import type { UserStatus } from './auth.js';

/** A plan tier slug, as the server's `UserTier::as_str` spells it. */
export type PlanTier =
  | 'starter'
  | 'athlete_plus'
  | 'athlete_pro'
  | 'professional'
  | 'enterprise';

/** A tier a checkout sells: Starter is free, and Enterprise is sold by quote. */
export type PaidPlanTier = Exclude<PlanTier, 'starter' | 'enterprise'>;

/** How often a plan bills. */
export type BillingInterval = 'month' | 'year';

/** An amount per lowercase ISO-4217 currency, in the currency's smallest unit, before tax. */
export type BillingAmounts = Record<string, number>;

/** What a plan costs each time it bills. */
export interface PlanPrice {
  interval: BillingInterval;
  amounts: BillingAmounts;
}

/** `GET /api/billing/subscription`: the caller's own subscription row. */
export interface SubscriptionView {
  id: string;
  tenant_id: string;
  user_id: string;
  /** Provider slug — `stripe`, `revenuecat`, `dummy`, … */
  provider: string;
  provider_customer_id: string;
  provider_subscription_id: string | null;
  /** Lifecycle status mirrored from the provider (`active`, `past_due`, …). */
  status: string;
  /** The tier slug; a string on the wire, so an unknown tier still arrives. */
  plan_tier: string;
  /** RFC 3339. */
  current_period_start: string | null;
  /** RFC 3339. */
  current_period_end: string | null;
  /** True when cancellation is scheduled at the period end. */
  cancel_at_period_end: boolean;
}

/** One invoice row, as the billing provider reports it. */
export interface BillingInvoice {
  id?: string;
  number?: string;
  /** Smallest currency unit (cents for USD). */
  amount_paid?: number;
  /** Smallest currency unit. */
  amount_due?: number;
  /** ISO-4217, lowercase. */
  currency?: string;
  /** `paid`, `open`, `void`, `uncollectible`. */
  status?: string;
  /** Unix epoch seconds. */
  created?: number;
  hosted_invoice_url?: string;
  invoice_pdf?: string;
}

/** `GET /api/billing/invoices`: newest first. */
export interface InvoicesResponse {
  invoices: BillingInvoice[];
}

/** One counter in the caller's quota snapshot. */
export interface QuotaCounter {
  /** `daily_messages`, `daily_tokens`, `weekly_tokens`, `daily_tool_calls`, … */
  counter_type: string;
  current: number;
  limit: number;
  warning: boolean;
  burst_zone: boolean;
  /** ISO 8601. */
  resets_at: string;
  /**
   * The extra replies bought past the monthly replies, while they sell: such a
   * payer is buying, not blocked. Only on `monthly_replies`.
   */
  extra_replies?: ExtraRepliesUse;
}

/** The extra replies a payer bought in their billing window. */
export interface ExtraRepliesUse {
  /** Extra replies counted under the cap. */
  used: number;
  /** The cap; `null` on a coach seat with none set. */
  cap: number | null;
}

/** `GET /api/users/me/quota`: the effective tier and every counter the chat write path checks. */
export interface MyQuotaResponse {
  tier: string;
  counters: QuotaCounter[];
}

/** One plan in the comparison catalogue: its price list, and the caps and allowances the server enforces. */
export interface PlanView {
  tier: string;
  label: string;
  /** True when the caps are effectively unlimited (Enterprise). */
  unlimited: boolean;
  daily_messages: number;
  daily_tokens: number;
  max_active_agents: number;
  daily_tool_calls: number;
  /** One entry per interval it is sold by; empty for a plan that is free or sold by quote. */
  prices: PlanPrice[];
  /** Replies a month; for the coach's plan, the pool its athletes share. `null` without a limit. */
  monthly_replies: number | null;
  /** The replies it carries instead until `launch_ends_on`; `null` when the launch gives it none. */
  launch_monthly_replies: number | null;
  /** What one reply past the allowance costs; `null` for a plan that sells none. */
  extra_reply: BillingAmounts | null;
  /** Athletes a coach has before each further one is billed; `null` for a plan that bills none. */
  included_athletes: number | null;
  /** What each athlete above the included ones costs a month. */
  extra_athlete: BillingAmounts | null;
  /** What each of them adds to the plan's monthly replies; `null` for a plan that bills none. */
  replies_per_extra_athlete: number | null;
}

/** `GET /api/billing/plans`: every tier, from Starter to Enterprise. */
export interface PlansResponse {
  /** Whether the caller may buy a plan now. While it is false a checkout is refused. */
  open: boolean;
  plans: PlanView[];
  /** The currency to show this visitor first, and the one billed when a checkout names none. */
  currency: string;
  /** Every currency the amounts are given in. */
  currencies: string[];
  /** The launch's last day (`YYYY-MM-DD`, Montreal); `null` once it is over. */
  launch_ends_on: string | null;
}

/**
 * `POST /api/billing/checkout` body. The user and tenant come from the bearer
 * token, never from the body: it carries only the plan, how it is billed and the
 * redirect targets.
 */
export interface CheckoutRequest {
  tier: PaidPlanTier;
  /** Monthly when left out. */
  interval?: BillingInterval;
  /** The currency the plans were shown in when left out. */
  currency?: string;
  success_url: string;
  cancel_url: string;
}

/** Where the provider's hosted checkout lives. */
export interface CheckoutResponse {
  checkout_url: string;
}

/** `POST /api/billing/portal` body. The portal opens on the caller's own subscription row. */
export interface PortalRequest {
  return_url: string;
}

/** Where the provider's customer portal lives. */
export interface PortalResponse {
  portal_url: string;
}

/** `POST /api/billing/resume`: the paused plan's status at the provider. Its tier returns a moment later. */
export interface ResumeResponse {
  status: string;
}

/** Where a payer's extra replies stand. */
export type ExtraRepliesState = 'off' | 'opening' | 'live' | 'held' | 'closing' | 'unavailable';

/** Why no extra replies are sold to a payer, when the state is `unavailable`. */
export type ExtraRepliesUnavailableReason =
  | 'billing_closed'
  | 'no_plan'
  | 'plan_ended'
  | 'plan_not_active'
  | 'plan_sells_none'
  | 'tier_overridden'
  | 'cohort'
  | 'no_payment_method';

/** `GET /api/billing/extra-replies`, and the answer to its `PUT`. */
export interface ExtraRepliesView {
  state: ExtraRepliesState;
  /** Set only when `state` is `unavailable`. */
  unavailable_reason: ExtraRepliesUnavailableReason | null;
  /** True on a coach seat: they sell with no opt-in, and cannot be turned off. */
  automatic: boolean;
  /** A Plus or Pro payer's opt-in. */
  enabled: boolean;
  /** The monthly cap the payer set. */
  monthly_cap: number | null;
  /** Whether opting in needs a cap (Plus and Pro). */
  cap_required: boolean;
  /** Extra replies counted under the cap in the current billing window, while they sell. */
  used: number | null;
  /** When that window ends and the cap starts again (ISO 8601), while they sell. */
  resets_at: string | null;
  /**
   * What one costs, before tax, per currency in its smallest unit; `null` when the plan sells
   * none, and in a `PUT` answer whose change landed while the price list could not be read.
   */
  unit_price: BillingAmounts | null;
}

/**
 * `PUT /api/billing/extra-replies` body. A Plus or Pro payer opts in with a cap from
 * 1 to 10,000 and out with `enabled: false`, which keeps the cap; a coach seat sets or
 * clears its cap and is refused `enabled: false`.
 */
export interface ExtraRepliesChoice {
  enabled: boolean;
  monthly_cap: number | null;
}

/**
 * Why the plan step does not ask an account, as `PlanStepSkip` in
 * pierre-services spells it.
 */
export type BillingPlanStepSkip =
  | 'billing_closed'
  | 'admin'
  | 'email_held'
  | 'chose_starter'
  | 'invited'
  | 'cohort'
  | 'live_subscription'
  | 'tier_override';

/** The one plan chosen at the plan step: a paid plan is bought through checkout. */
export type BillingPlanStepChoice = 'starter';

/** `GET /api/billing/plan-step`: whether the account is asked to choose a plan now. */
export interface BillingPlanStep {
  /** Whether the account is asked to choose a plan now. */
  ask: boolean;
  /** Why it is not asked; `null` when it is. */
  reason: BillingPlanStepSkip | null;
  /** `starter` once the account chose the free plan here; `null` until then. A paid plan is read from the subscription. */
  chosen: BillingPlanStepChoice | null;
}

/**
 * The answer to `PUT /api/billing/plan-step`: the step as chosen, and the
 * account's approval status. Choosing activates nothing: a pending account
 * goes on waiting for its review or its address confirmation.
 */
export interface BillingPlanStepResult extends BillingPlanStep {
  user_status: UserStatus;
}

/** `PUT /api/billing/plan-step` body; the server refuses any other field. */
export interface BillingPlanStepRequest {
  choice: BillingPlanStepChoice;
}
