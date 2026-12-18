// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The onboarding plan step end to end on mocks — Starter, a paid plan through Checkout, both returns from Stripe
// ABOUTME: A paid return waits for the webhook before saying the plan is on; a live plan's 409 opens the portal

import { test, expect, type Page, type Route } from '@playwright/test';
import { APP_SHELL_TIMEOUT_MS, setupDashboardMocks, signInThroughHostedPage } from './test-helpers';

const json = (route: Route, status: number, body: unknown) =>
  route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const CATALOGUE = {
  open: true,
  currency: 'usd',
  currencies: ['usd'],
  launch_ends_on: null,
  plans: [
    {
      tier: 'starter', label: 'Starter', unlimited: false, daily_messages: 0, daily_tokens: 0,
      max_active_agents: 0, daily_tool_calls: 25, prices: [], monthly_replies: 10,
      launch_monthly_replies: null, extra_reply: null, included_athletes: null, extra_athlete: null,
      replies_per_extra_athlete: null,
    },
    {
      tier: 'athlete_plus', label: 'Plus', unlimited: false, daily_messages: 0, daily_tokens: 0,
      max_active_agents: 0, daily_tool_calls: 2000, prices: [{ interval: 'month', amounts: { usd: 999 } }],
      monthly_replies: 150, launch_monthly_replies: null, extra_reply: { usd: 30 }, included_athletes: null,
      extra_athlete: null, replies_per_extra_athlete: null,
    },
  ],
};

const ASKS = { ask: true, reason: null, chosen: null };

/**
 * Signs in as an athlete in `status`, then opens `url` as a fresh load that
 * restores the session from its cookie: the way the browser comes back from
 * Stripe.
 */
async function openAs(
  page: Page,
  status: 'pending' | 'active',
  url: string,
  routes: () => Promise<void>,
) {
  await setupDashboardMocks(page, { role: 'user', status });
  // After the shared stubs: Playwright tries the newest route first.
  await routes();
  const user = {
    id: `plan-step-${status}`,
    email: `${status}@test.com`,
    display_name: 'Plan Step',
    role: 'user',
    user_status: status,
    tier: 'starter',
    created_at: new Date().toISOString(),
    last_active: new Date().toISOString(),
  };
  await page.route('**/api/billing/plans', (route) => json(route, 200, CATALOGUE));
  await page.goto('/');
  await signInThroughHostedPage(page);
  if (url === '/') return;
  // Registered after the sign-in: before it, the login screen would never show.
  await page.route('**/api/auth/session', (route) =>
    json(route, 200, { access_token: 'test-jwt-token', csrf_token: 'test-csrf-token', user }),
  );
  await page.goto(url);
}

test.describe('The plan step', () => {
  test('a pending account chooses Starter and waits for its approval', async ({ page }) => {
    const step = { ...ASKS };
    let chosen: unknown = null;
    await openAs(page, 'pending', '/', async () => {
      await page.route('**/api/billing/plan-step', async (route) => {
        if (route.request().method() === 'PUT') {
          chosen = route.request().postDataJSON();
          Object.assign(step, { ask: false, reason: 'chose_starter', chosen: 'starter' });
          return json(route, 200, { ...step, user_status: 'pending' });
        }
        return json(route, 200, step);
      });
    });

    await expect(page.getByTestId('plan-step')).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
    await expect(page.getByTestId('plan-step-pending-note')).toContainText('A paid plan opens your account');
    await page.getByTestId('plan-step-starter').click();

    expect(chosen).toEqual({ choice: 'starter' });
    await expect(page.getByTestId('plan-step')).toHaveCount(0);
    await expect(page.getByText(/pending approval/i).first()).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
  });

  test('a paid plan starts Checkout with both returns to /billing', async ({ page }) => {
    let checkout: Record<string, unknown> | null = null;
    await openAs(page, 'pending', '/', async () => {
      await page.route('**/api/billing/plan-step', (route) => json(route, 200, ASKS));
      await page.route('**/api/billing/checkout', async (route) => {
        checkout = route.request().postDataJSON();
        return json(route, 200, { checkout_url: 'https://checkout.stripe.test/session' });
      });
      await page.route('https://checkout.stripe.test/**', (route) =>
        route.fulfill({ status: 200, contentType: 'text/html', body: '<p>stripe checkout</p>' }),
      );
    });

    await page.getByRole('article', { name: 'Plus' }).getByRole('button', { name: 'Choose Plus' }).click();

    await expect(page).toHaveURL('https://checkout.stripe.test/session');
    expect(checkout).toMatchObject({ tier: 'athlete_plus', interval: 'month', currency: 'usd' });
    expect(String(checkout!.success_url)).toMatch(/\/billing\?upgrade=success$/);
    expect(String(checkout!.cancel_url)).toMatch(/\/billing\?upgrade=cancel$/);
  });

  test('the return from a paid Checkout waits for the webhook, then opens the account', async ({ page }) => {
    let landed = false;
    await openAs(page, 'pending', '/billing?upgrade=success', async () => {
      await page.route('**/api/billing/plan-step', (route) =>
        json(route, 200, landed ? { ask: false, reason: 'live_subscription', chosen: null } : ASKS),
      );
      await page.route('**/api/billing/subscription', (route) =>
        landed
          ? json(route, 200, { id: 'sub-1', status: 'active', plan_tier: 'athlete_plus', provider: 'stripe' })
          : json(route, 404, { code: 'ResourceNotFound', message: 'Subscription not found' }),
      );
    });

    await expect(page.getByTestId('payment-confirming')).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
    await expect(page.getByTestId('plan-step')).toHaveCount(0);

    // The webhook lands: the plan is live and the payment opened the account.
    landed = true;
    await page.route('**/api/auth/session', (route) =>
      json(route, 200, {
        access_token: 'test-jwt-token',
        csrf_token: 'test-csrf-token',
        user: { id: 'plan-step-pending', email: 'pending@test.com', role: 'user', user_status: 'active', tier: 'athlete_plus' },
      }),
    );

    await expect(page.getByTestId('payment-confirmed')).toContainText('Your Plus plan is active.', {
      timeout: APP_SHELL_TIMEOUT_MS,
    });
    await page.getByRole('button', { name: 'Continue' }).click();
    await expect(page).not.toHaveURL(/upgrade=/);
    await expect(page.getByTestId('payment-confirmed')).toHaveCount(0);
  });

  test('the return from a cancelled Checkout asks again and says nothing was charged', async ({ page }) => {
    await openAs(page, 'pending', '/billing?upgrade=cancel', async () => {
      await page.route('**/api/billing/plan-step', (route) => json(route, 200, ASKS));
    });

    await expect(page.getByTestId('plan-step')).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
    await expect(page.getByRole('status').filter({ hasText: 'Checkout was cancelled. Nothing was charged.' })).toBeVisible();
    await expect(page).not.toHaveURL(/upgrade=/);
  });

  test('an active account that already holds a plan is sent to the portal', async ({ page }) => {
    await openAs(page, 'active', '/', async () => {
      await page.route('**/api/billing/plan-step', (route) => json(route, 200, ASKS));
      await page.route('**/api/billing/checkout', (route) =>
        json(route, 409, {
          code: 'ResourceAlreadyExists',
          message: 'Resource already exists',
          details: { action: 'open_billing_portal' },
        }),
      );
      await page.route('**/api/billing/portal', (route) =>
        json(route, 200, { portal_url: 'https://billing.stripe.test/portal' }),
      );
      await page.route('https://billing.stripe.test/**', (route) =>
        route.fulfill({ status: 200, contentType: 'text/html', body: '<p>stripe portal</p>' }),
      );
    });

    await page.getByRole('article', { name: 'Plus' }).getByRole('button', { name: 'Choose Plus' }).click();

    await expect(page).toHaveURL('https://billing.stripe.test/portal');
  });
});
