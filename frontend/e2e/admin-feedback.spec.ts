// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The admin Feedback screen in the browser: a Slack card's link through sign-in and the mode picker, and focus in and out of the sheet
// ABOUTME: Drawn in both themes at three widths, scanned by axe, never scrolling sideways, whatever the length of the text (carnet#2203)

import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { loginToDashboard, setupDashboardMocks, signInThroughHostedPage } from './test-helpers';
import { DETAILS, LONG_ID, MESSAGE_ID, mockAdminFeedback, RATING_ID } from './admin-feedback-mocks';

const WIDTHS = [
  { name: 'desktop', width: 1440, height: 900, sheet: false },
  { name: 'tablet', width: 900, height: 1100, sheet: true },
  { name: 'phone', width: 390, height: 844, sheet: true },
] as const;

async function openFeedback(page: Page, sub = '') {
  await page.evaluate((hash) => {
    window.location.hash = hash;
  }, `user-feedback${sub}`);
  await expect(page.getByTestId('feedback-list')).toBeVisible();
}

test('a Slack card opens its feedback after sign-in and the admin mode', async ({ page }) => {
  await setupDashboardMocks(page, { role: 'admin' });
  await mockAdminFeedback(page);
  await page.addInitScript(() => window.localStorage.setItem('pierre.admin_scope', 'tenant-picked-before'));
  await page.goto(`/#user-feedback/rating/${RATING_ID}`);
  await signInThroughHostedPage(page);

  await expect(page.getByTestId('feedback-detail')).toContainText('Camille Roy');
  await expect(page.getByTestId('feedback-detail')).toContainText('Keep Sunday long and flat.');
  expect(new URL(page.url()).hash).toBe(`#user-feedback/rating/${RATING_ID}`);
});

test('a link to feedback that is gone says so beside the list', async ({ page }) => {
  await setupDashboardMocks(page, { role: 'admin' });
  await mockAdminFeedback(page);
  await loginToDashboard(page);
  await openFeedback(page, '/rating/0b8f3a52-6f0e-4d0e-9d53-1f2f7a1cffff');
  await expect(page.getByText('This feedback no longer exists.')).toBeVisible();
});

test('the filters narrow the list, and Back closes what a row opened', async ({ page }) => {
  await setupDashboardMocks(page, { role: 'admin' });
  await mockAdminFeedback(page);
  await loginToDashboard(page);
  await openFeedback(page);
  const rows = page.getByTestId('feedback-list').getByRole('link');
  await expect(rows).toHaveCount(5);
  await page.getByRole('button', { name: 'Thumbs down' }).click();
  await expect(rows).toHaveCount(1);
  await page.getByRole('searchbox', { name: 'Find an athlete' }).fill('nobody');
  await expect(page.getByText('Nothing matches these filters.')).toBeVisible();
  await page.getByRole('button', { name: 'Clear filters' }).click();
  await expect(rows).toHaveCount(5);

  await page.getByTestId(`feedback-row-${MESSAGE_ID}`).click();
  await expect(page.getByRole('img', { name: /Screenshot the athlete sent/ })).toBeVisible();
  await page.goBack();
  await expect(page.getByTestId('feedback-detail')).toHaveCount(0);
  await expect(page.getByTestId('feedback-list')).toBeVisible();
});

test('the sheet takes the focus and gives it back to its row', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await setupDashboardMocks(page, { role: 'admin' });
  await mockAdminFeedback(page);
  await loginToDashboard(page);
  await openFeedback(page);
  const row = page.getByTestId(`feedback-row-${LONG_ID}`);
  await row.focus();
  await page.keyboard.press('Enter');
  const sheet = page.getByRole('dialog', { name: 'Feedback' });
  await expect(sheet.getByTestId('feedback-detail')).toBeVisible();
  expect(await sheet.evaluate((el) => el.contains(document.activeElement))).toBe(true);
  await page.keyboard.press('Escape');
  await expect(sheet).toHaveCount(0);
  await expect(row).toBeFocused();
  expect(new URL(page.url()).hash).toBe('#user-feedback');
});

test('a row far down a long list opens in view', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await setupDashboardMocks(page, { role: 'admin' });
  const ids = Array.from({ length: 50 }, (_, n) => `0b8f3a52-6f0e-4d0e-9d53-${String(n).padStart(12, '0')}`);
  await mockAdminFeedback(page, ids.map((id) => ({ ...DETAILS[0], id })));
  await loginToDashboard(page);
  await openFeedback(page);
  await page.getByTestId(`feedback-row-${ids[45]}`).click();
  await expect(page.getByTestId('feedback-detail').getByRole('heading', { name: 'Camille Roy' })).toBeInViewport();
});

for (const theme of ['light', 'dark'] as const) {
  for (const { name, width, height, sheet } of WIDTHS) {
    test(`reads well in the ${theme} theme on a ${name}`, async ({ page }) => {
      await page.addInitScript((t) => window.localStorage.setItem('dravr.theme', t), theme);
      await page.setViewportSize({ width, height });
      await setupDashboardMocks(page, { role: 'admin' });
      await mockAdminFeedback(page);
      await loginToDashboard(page);

      const look = async (shot: string) => {
        // Entrance and colour transitions: sampled inside one, a colour reads as a contrast bug.
        await page.waitForTimeout(700);
        await page.screenshot({ path: `test-results/admin-feedback/${theme}-${name}-${shot}.png` });
        const sideways = await page.evaluate(
          () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
        );
        expect(sideways, `${shot} scrolls sideways`).toBeLessThanOrEqual(0);
        const scan = new AxeBuilder({ page }).include(sheet && shot !== 'list' ? '[role="dialog"]' : 'main');
        const { violations } = await scan.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa']).analyze();
        expect(violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.html).join(' | ')}`)).toEqual([]);
      };

      await openFeedback(page);
      await look('list');
      for (const [shot, sub] of [
        ['rating', `/rating/${RATING_ID}`],
        ['long', `/message/${LONG_ID}`],
        ['screenshot', `/message/${MESSAGE_ID}`],
      ]) {
        await openFeedback(page, sub);
        await expect(page.getByTestId('feedback-detail')).toBeVisible();
        await look(shot);
      }
    });
  }
}
