// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Billing domain API — subscription, invoices, plans, quota snapshot, checkout and portal, resume, extra replies, plan step
// ABOUTME: Every route but the plans is auth-bound; the user and tenant come from the bearer token, never from a body

import type { AxiosInstance } from 'axios';
import type {
  BillingPlanStep,
  BillingPlanStepChoice,
  BillingPlanStepRequest,
  BillingPlanStepResult,
  CheckoutRequest,
  CheckoutResponse,
  ExtraRepliesChoice,
  ExtraRepliesView,
  InvoicesResponse,
  MyQuotaResponse,
  PlansResponse,
  PortalRequest,
  PortalResponse,
  ResumeResponse,
  SubscriptionView,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

export type {
  BillingPlanStep,
  BillingPlanStepChoice,
  BillingPlanStepResult,
  CheckoutRequest,
  CheckoutResponse,
  ExtraRepliesChoice,
  ExtraRepliesView,
  InvoicesResponse,
  MyQuotaResponse,
  PlansResponse,
  PortalRequest,
  PortalResponse,
  ResumeResponse,
  SubscriptionView,
};

/**
 * Creates the billing API bound to an axios instance.
 */
export function createBillingApi(axios: AxiosInstance) {
  return {
    /**
     * Start a hosted checkout. The body carries only the plan, how it is
     * billed and where the provider sends the athlete back; the client
     * supplies its own targets.
     */
    async startCheckout(request: CheckoutRequest): Promise<CheckoutResponse> {
      const response = await axios.post<CheckoutResponse>(ENDPOINTS.BILLING.CHECKOUT, request);
      return response.data;
    },

    /** Open the provider's customer portal on the caller's own subscription row. */
    async openPortal(request: PortalRequest): Promise<PortalResponse> {
      const response = await axios.post<PortalResponse>(ENDPOINTS.BILLING.PORTAL, request);
      return response.data;
    },

    /** Start the caller's paused plan again; they add a card in the portal first. */
    async resumePlan(): Promise<ResumeResponse> {
      const response = await axios.post<ResumeResponse>(ENDPOINTS.BILLING.RESUME);
      return response.data;
    },

    /** The caller's subscription, or `null` when they have none (the server's 404). */
    async getSubscription(): Promise<SubscriptionView | null> {
      try {
        const response = await axios.get<SubscriptionView>(ENDPOINTS.BILLING.SUBSCRIPTION);
        return response.data;
      } catch (error) {
        if ((error as { response?: { status?: number } }).response?.status === 404) return null;
        throw error;
      }
    },

    /** The caller's invoices, newest first. */
    async listInvoices(): Promise<InvoicesResponse> {
      const response = await axios.get<InvoicesResponse>(ENDPOINTS.BILLING.INVOICES);
      return response.data;
    },

    /** The effective tier and every quota counter, for the plan page's gauges. */
    async getMyQuota(): Promise<MyQuotaResponse> {
      const response = await axios.get<MyQuotaResponse>(ENDPOINTS.BILLING.MY_QUOTA);
      return response.data;
    },

    /** The plan comparison catalogue. */
    async getPlans(): Promise<PlansResponse> {
      const response = await axios.get<PlansResponse>(ENDPOINTS.BILLING.PLANS);
      return response.data;
    },

    /** Where the caller's extra replies stand: whether they sell, why not, what one costs, how many the window counted. */
    async getExtraReplies(): Promise<ExtraRepliesView> {
      const response = await axios.get<ExtraRepliesView>(ENDPOINTS.BILLING.EXTRA_REPLIES);
      return response.data;
    },

    /**
     * Record the caller's extra-replies choice: a Plus or Pro payer opts in
     * with a cap from 1 to 10,000 and out with `enabled: false`; a coach seat
     * sets or clears its cap. A cap out of range, an opt-in with no cap and a
     * coach seat turned off are refused with no `details` to word them by, so
     * the caller checks those before sending.
     */
    async setExtraReplies(choice: ExtraRepliesChoice): Promise<ExtraRepliesView> {
      const response = await axios.put<ExtraRepliesView>(ENDPOINTS.BILLING.EXTRA_REPLIES, choice);
      return response.data;
    },

    /** Whether the caller is asked to choose a plan now, why not, and what they chose. */
    async getPlanStep(): Promise<BillingPlanStep> {
      const response = await axios.get<BillingPlanStep>(ENDPOINTS.BILLING.PLAN_STEP);
      return response.data;
    },

    /**
     * Choose the free plan at the plan step. A paid plan is bought through
     * {@link startCheckout} instead; the body carries the choice alone, since
     * the server refuses any other field.
     */
    async choosePlanStep(choice: BillingPlanStepChoice): Promise<BillingPlanStepResult> {
      const body: BillingPlanStepRequest = { choice };
      const response = await axios.put<BillingPlanStepResult>(ENDPOINTS.BILLING.PLAN_STEP, body);
      return response.data;
    },
  };
}

export type BillingApi = ReturnType<typeof createBillingApi>;
