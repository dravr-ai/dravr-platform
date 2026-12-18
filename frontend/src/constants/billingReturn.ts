// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Where the hosted checkout and portal send the athlete back, and the query parameter that says how
// ABOUTME: One contract for the code that builds the return URLs (usePlanCheckout) and the code that reads them (usePlanStepGate)

/** Where Checkout and the billing portal send the athlete back. */
export const BILLING_RETURN_PATH = '/billing';

/** The query parameter Checkout's return URLs carry. */
export const UPGRADE_PARAM = 'upgrade';

/** Its value when the athlete paid: the payment's confirmation takes over from there. */
export const UPGRADE_SUCCEEDED = 'success';

/** Its value when the athlete left the hosted checkout without paying. */
export const UPGRADE_CANCELLED = 'cancel';
