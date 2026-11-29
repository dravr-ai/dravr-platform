// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Axe over the Routines section of Settings and its edit sheet, in both themes and at desktop and phone widths, contrast on (carnet#1793)
// ABOUTME: The scan is scoped to the section and to the sheet, so a finding here is one of theirs

import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { setupDashboardMocks, loginToDashboard } from '../test-helpers';
import { mockRoutines, populatedRoutines } from '../routines-mocks';

/** Colour contrast stays ON; the scan covers one surface, not the shell around it. */
async function scan(page: Page, testId: string) {
  const results = await new AxeBuilder({ page })
    .withTags(['wcag2a', 'wcag2aa', 'wcag21aa'])
    .include(`[data-testid="${testId}"]`)
    .analyze();
  return results.violations
    .map((v) => `${v.id} (${v.impact}): ${v.help}\n${v.nodes.slice(0, 4).map((n) => `    ${n.target.join(' ')}`).join('\n')}`)
    .join('\n\n');
}

async function setTheme(page: Page, theme: 'light' | 'dark') {
  await page.evaluate((t) => document.documentElement.classList.toggle('dark', t === 'dark'), theme);
  // Let the token transitions land before measuring contrast.
  await page.waitForTimeout(1200);
}

for (const theme of ['light', 'dark'] as const) {
  for (const width of [1280, 390]) {
    test(`the Routines section and its edit sheet pass axe in ${theme} at ${width}`, async ({ page }) => {
      await page.setViewportSize({ width, height: 900 });
      await setupDashboardMocks(page, { role: 'user' });
      await mockRoutines(page, populatedRoutines());
      await loginToDashboard(page);
      await page.evaluate(() => {
        window.location.hash = 'settings/notifications';
      });
      await expect(page.getByTestId('routine-r-week')).toBeVisible({ timeout: 15000 });
      await setTheme(page, theme);
      expect(await scan(page, 'routines-settings')).toBe('');

      await page.getByTestId('routine-edit-r-week').click();
      await expect(page.getByTestId('routine-editor')).toBeVisible();
      // The sheet slides in: measure once it has stopped.
      await page.waitForTimeout(600);
      expect(await scan(page, 'routine-editor')).toBe('');

      // The sheet of a routine that runs after an activity draws other fields: a sport and a shortest time.
      await page.getByTestId('routine-editor-cancel').click();
      await expect(page.getByTestId('routine-editor')).toHaveCount(0);
      await page.getByTestId('routine-edit-r-run-pace').click();
      await expect(page.getByTestId('routine-editor-sport')).toBeVisible();
      await page.waitForTimeout(600);
      expect(await scan(page, 'routine-editor')).toBe('');
    });
  }
}
