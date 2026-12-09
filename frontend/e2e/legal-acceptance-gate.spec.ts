// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: E2E for the accept screen a signed-in account owing the Terms and Privacy acceptance sees first (carnet#1081)
// ABOUTME: Every route is mocked; screenshotted in both themes under test-results/legal-gate, agreed past, and raised by a 403

import { test, expect, type Page } from '@playwright/test';
import { LEGAL_ACCEPTANCE_EN, LEGAL_REQUIREMENT } from './auth-mocks';
import { APP_SHELL_TIMEOUT_MS, setupDashboardMocks, signInThroughHostedPage } from './test-helpers';

const THEMES = ['light', 'dark'] as const;
const SIGN_OUT = 'Sign Out';
type Theme = (typeof THEMES)[number];

const NEVER_ACCEPTED = { required: LEGAL_REQUIREMENT, accepted: null, outstanding: true, blocking: true };
const ACCEPTED_OLDER = {
  required: LEGAL_REQUIREMENT,
  accepted: { terms_version: '2026-01-01', privacy_version: '2026-01-01', accepted_at: '2026-02-01T10:00:00+00:00' },
  outstanding: true,
  blocking: true,
};
const ACCEPTED_CURRENT = {
  required: LEGAL_REQUIREMENT,
  accepted: {
    terms_version: LEGAL_REQUIREMENT.terms_version,
    privacy_version: LEGAL_REQUIREMENT.privacy_version,
    accepted_at: '2026-12-07T10:00:00+00:00',
  },
  outstanding: false,
  blocking: false,
};

async function pinTheme(page: Page, theme: Theme) {
  await page.addInitScript((value) => {
    try {
      window.localStorage.setItem('dravr.theme', value);
    } catch {
      /* storage refused: the default theme stands */
    }
  }, theme);
}

/**
 * An athlete whose sign-in answers `legal`, and an accept endpoint that
 * records what it was sent and answers the current acceptance.
 */
async function signInOwing(page: Page, legal: unknown, theme: Theme = 'light') {
  return signInWith(page, legal, theme, async () => {});
}

/**
 * [`signInOwing`], with `extraRoutes` registered after the sign-in's own,
 * so they win over it and over the dashboard mocks.
 */
async function signInWith(page: Page, legal: unknown, theme: Theme, extraRoutes: () => Promise<void>) {
  await setupDashboardMocks(page, { role: 'user', email: 'athlete@test.com', displayName: 'Test Athlete' });
  await pinTheme(page, theme);
  // Registered after the dashboard mocks, so this sign-in answer wins.
  await page.route('**/oauth/token', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        access_token: 'test-jwt-token',
        token_type: 'Bearer',
        expires_in: 86400,
        csrf_token: 'test-csrf-token',
        user: {
          id: 'user-123',
          user_id: 'user-123',
          email: 'athlete@test.com',
          display_name: 'Test Athlete',
          role: 'user',
          is_admin: false,
          user_status: 'active',
          tier: 'professional',
          tenant_id: 'user-123',
          analytics_consent: false,
          analytics_consent_answered: true,
          legal,
        },
      }),
    }),
  );
  const sent: Record<string, unknown>[] = [];
  await page.route('**/api/user/legal-acceptance', async (route) => {
    sent.push(route.request().postDataJSON() as Record<string, unknown>);
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(ACCEPTED_CURRENT) });
  });
  await extraRoutes();
  await page.goto('/');
  await signInThroughHostedPage(page);
  return sent;
}

test.describe('Terms and Privacy accept screen', () => {
  for (const theme of THEMES) {
    test(`an account that never accepted is asked before anything else (${theme})`, async ({ page }) => {
      await signInOwing(page, NEVER_ACCEPTED, theme);

      const gate = page.getByTestId('legal-acceptance-gate');
      await expect(gate).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
      await expect(page.getByRole('heading', { name: 'Before you continue' })).toBeVisible();
      await expect(page.getByTestId('legal-gate-intro')).toHaveText(
        'To use Dravr, read its Terms and Privacy Policy and agree to them.',
      );
      await expect(page.getByRole('button', { name: 'Agree and continue' })).toBeDisabled();
      await expect(page.getByRole('navigation', { name: 'Primary navigation' })).toHaveCount(0);
      await page.screenshot({ path: `test-results/legal-gate/${theme}-first.png`, fullPage: true });
    });
  }

  test('an account that accepted older versions is told they changed', async ({ page }) => {
    await signInOwing(page, ACCEPTED_OLDER);

    await expect(page.getByTestId('legal-gate-intro')).toHaveText(
      "Dravr's Terms or Privacy Policy have changed. Read them and agree to keep using Dravr.",
      { timeout: APP_SHELL_TIMEOUT_MS },
    );
  });

  test('agreeing records the acceptance and opens the app', async ({ page }) => {
    const sent = await signInOwing(page, NEVER_ACCEPTED);

    await page.getByTestId('legal-acceptance-box').check({ timeout: APP_SHELL_TIMEOUT_MS });
    await page.getByRole('button', { name: 'Agree and continue' }).click();

    await expect(page.getByTestId('legal-acceptance-gate')).toHaveCount(0, { timeout: APP_SHELL_TIMEOUT_MS });
    expect(sent).toEqual([{ ...LEGAL_ACCEPTANCE_EN, surface: 'web' }]);
  });

  test('a 403 for the terms on any screen brings the screen up, keeping the session', async ({ page }) => {
    // Signed in with a settled status; then the server starts refusing the
    // session for the terms (a bump's notice ran out). The app re-reads its
    // session, which names what is owed, and shows the screen.
    let refused = false;
    const refusal = {
      code: 'LegalAcceptanceRequired',
      message: "Accept Dravr's current Terms of Service and Privacy Policy at https://app.test to continue",
      details: { action: 'accept_legal_terms', required: LEGAL_REQUIREMENT, accept_url: 'https://app.test' },
    };
    let sessionReads = 0;
    await signInWith(page, ACCEPTED_CURRENT, 'light', async () => {
      await page.route('**/api/me/onboarding-status', (route) => {
        refused = true;
        return route.fulfill({ status: 403, contentType: 'application/json', body: JSON.stringify(refusal) });
      });
      await page.route('**/api/auth/session', (route) => {
        sessionReads += 1;
        return route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            access_token: 'test-jwt-token',
            csrf_token: 'test-csrf-token',
            user: {
              id: 'user-123',
              user_id: 'user-123',
              email: 'athlete@test.com',
              display_name: 'Test Athlete',
              role: 'user',
              is_admin: false,
              user_status: 'active',
              tier: 'professional',
              tenant_id: 'user-123',
              analytics_consent: false,
              analytics_consent_answered: true,
              legal: refused ? NEVER_ACCEPTED : ACCEPTED_CURRENT,
            },
          }),
        });
      });
    });

    await expect(page.getByTestId('legal-acceptance-gate')).toBeVisible({ timeout: APP_SHELL_TIMEOUT_MS });
    expect(refused).toBe(true);
    expect(sessionReads).toBeGreaterThan(0);
    // Signed in still: the screen asks to agree and offers sign-out.
    await expect(page.getByRole('button', { name: 'Agree and continue' })).toBeDisabled();
    await expect(page.getByTestId('legal-acceptance-gate').getByRole('button', { name: SIGN_OUT })).toBeVisible();
  });
});
