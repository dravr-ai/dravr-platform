// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: WCAG 2.1 AA coverage for the athlete's own Plan tab — the page at 1440 and 390, the send review sheet, the session editor in own mode (carnet#1843)
// ABOUTME: Scanned in both themes, colour contrast on, against a mocked fortnight with a proposal, an unsent edit and an added session

import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { loginToDashboard, setupDashboardMocks } from '../test-helpers';
import { OWN_PLAN_FORTNIGHT, mockOwnPlan, openPlanTab, ownPlanDate } from '../own-plan-mocks';

async function scan(page: Page): Promise<string> {
  // A sheet slides in and its scrim fades in: scan the page at rest. Looping
  // animations (the spinner) never finish, so only finite ones are waited on.
  await page.waitForFunction(() =>
    document
      .getAnimations()
      .filter((animation) => animation.effect?.getComputedTiming().iterations !== Infinity)
      .every((animation) => animation.playState !== 'running'),
  );
  const results = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa']).analyze();
  return results.violations
    .map((v) => `${v.id} (${v.impact}): ${v.help}\n${v.nodes.slice(0, 4).map((n) => `    ${n.target.join(' ')}`).join('\n')}`)
    .join('\n\n');
}

async function setTheme(page: Page, theme: 'light' | 'dark') {
  await page.evaluate((t) => document.documentElement.classList.toggle('dark', t === 'dark'), theme);
  // Let the token transitions land before measuring contrast.
  await page.waitForTimeout(1200);
}

/** An athlete's fortnight with every status the page draws: a proposal, an edit and an add waiting to send, done and missed days. */
async function openOwnPlan(page: Page, width: number) {
  await page.setViewportSize({ width, height: width < 768 ? 844 : 960 });
  await setupDashboardMocks(page, { role: 'user', displayName: 'Léa' });
  await mockOwnPlan(page, OWN_PLAN_FORTNIGHT);
  await loginToDashboard(page);
  await openPlanTab(page);
  await expect(page.getByTestId('plan-page')).toBeVisible();
  await expect(page.getByTestId('workspace-calendar')).toBeVisible();
}

test.describe('own Plan tab accessibility', () => {
  for (const theme of ['light', 'dark'] as const) {
    test(`the page at 1440 and its review sheet have no WCAG 2.1 AA violations (${theme})`, async ({ page }) => {
      await openOwnPlan(page, 1440);
      await setTheme(page, theme);
      expect(await scan(page)).toBe('');

      await page.getByTestId('plan-send').click();
      const review = page.getByTestId('plan-review');
      await expect(review.getByTestId(`plan-review-row-${ownPlanDate(11)}`)).toBeVisible();
      expect(await scan(page)).toBe('');
    });

    test(`the session editor in own mode has no WCAG 2.1 AA violations (${theme})`, async ({ page }) => {
      await openOwnPlan(page, 1440);
      await page.getByTestId(`workspace-session-${ownPlanDate(10)}-0`).click();
      await expect(page.getByTestId('session-editor')).toBeVisible();
      await expect(page.getByTestId('session-editor-date')).toBeVisible();
      await setTheme(page, theme);
      expect(await scan(page)).toBe('');
    });

    test(`the page at 390 has no WCAG 2.1 AA violations (${theme})`, async ({ page }) => {
      await openOwnPlan(page, 390);
      await setTheme(page, theme);
      expect(await scan(page)).toBe('');
    });
  }
});
