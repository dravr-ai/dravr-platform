// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Home's alpha banner in a laid-out browser: above the composer while the membership holds, legible in both themes
// ABOUTME: and absent for an account in no cohort or an ended one (carnet#2026)

import { test, expect, type Page } from '@playwright/test';
import { setupDashboardMocks, loginToDashboard } from './test-helpers';

const CONVERSATION_ID = 'conv-alpha';

const CONVERSATIONS = {
  conversations: [
    {
      id: CONVERSATION_ID,
      title: 'Base week',
      agent_id: 'coach-endurance',
      agent_name: 'Endurance Agent',
      created_at: '2026-12-10T15:00:00Z',
      updated_at: '2026-12-10T15:06:00Z',
      message_count: 1,
      unread_count: 0,
    },
  ],
  total: 1,
  limit: 50,
  offset: 0,
};

const MESSAGES = {
  messages: [
    {
      id: 'alpha-1',
      conversation_id: CONVERSATION_ID,
      role: 'assistant',
      content: 'Your base week starts Monday.',
      created_at: '2026-12-10T15:06:10Z',
      model: 'claude-sonnet-5',
      execution_time_ms: 700,
    },
  ],
};

async function openThread(page: Page, cohort: object) {
  await setupDashboardMocks(page, { role: 'user' });
  await page.route('**/api/me/cohort', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(cohort) }),
  );
  await page.route('**/api/chat/conversations/*/messages**', (route) =>
    route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(MESSAGES) }),
  );
  // The list pattern also matches the messages and read-marker URLs; those
  // fall through to the route above and to the shared mocks.
  await page.route('**/api/chat/conversations**', async (route, request) => {
    const url = request.url();
    if (url.includes('/messages') || url.includes('/read')) {
      await route.fallback();
      return;
    }
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(CONVERSATIONS) });
  });
  await loginToDashboard(page);
  await page.goto(`/#chat/${CONVERSATION_ID}`);
  await expect(page.getByTestId('message-row').first()).toBeVisible();
}

/** The banner's two lines' ink and the strip's resolved background. */
async function inks(page: Page) {
  return page.getByTestId('alpha-cohort-banner').evaluate((strip) => {
    const [title, body] = Array.from(strip.querySelectorAll('p'));
    return {
      strip: getComputedStyle(strip).backgroundColor,
      title: getComputedStyle(title).color,
      body: getComputedStyle(body).color,
    };
  });
}

test.describe('Home alpha banner', () => {
  test('an active alpha tester sees the last day above the composer, in both themes', async ({ page }, testInfo) => {
    await openThread(page, { cohort: 'alpha', until: '2027-01-31', active: true, founding_offer: true });

    const banner = page.getByTestId('alpha-cohort-banner');
    await expect(banner).toBeVisible();
    await expect(banner).toContainText("You're in the Dravr alpha");
    await expect(banner).toContainText('January 31, 2027');
    await expect(banner).not.toContainText('{{date}}');

    // It sits above the composer, never over it.
    const composer = page.getByRole('textbox').last();
    const bannerBox = (await banner.boundingBox())!;
    const composerBox = (await composer.boundingBox())!;
    expect(bannerBox.y + bannerBox.height).toBeLessThanOrEqual(composerBox.y);

    for (const theme of ['light', 'dark'] as const) {
      await page.evaluate((dark) => document.documentElement.classList.toggle('dark', dark), theme === 'dark');
      const { strip, title, body } = await inks(page);
      expect(strip, `${theme}: the strip has a surface`).not.toBe('rgba(0, 0, 0, 0)');
      expect(title, `${theme}: the title is not the surface`).not.toBe(strip);
      expect(body, `${theme}: the date line is not the surface`).not.toBe(strip);
      await page.screenshot({ path: testInfo.outputPath(`alpha-banner-${theme}.png`) });
    }
    await page.evaluate(() => document.documentElement.classList.remove('dark'));
  });

  test('an ended membership shows nothing', async ({ page }) => {
    await openThread(page, { cohort: 'alpha', until: '2026-11-30', active: false, founding_offer: false });
    await expect(page.getByTestId('alpha-cohort-banner')).toHaveCount(0);
  });

  test('an account in no cohort shows nothing', async ({ page }) => {
    await openThread(page, { cohort: null, until: null, active: false, founding_offer: false });
    await expect(page.getByTestId('alpha-cohort-banner')).toHaveCount(0);
  });
});
