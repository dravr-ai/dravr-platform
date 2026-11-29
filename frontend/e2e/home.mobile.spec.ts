// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Mobile-viewport E2E for the athlete Home — lands there, Home leads the bottom bar, the page fits the phone
// ABOUTME: Tapping an activity opens chat with the draft at this width too; whatever is topmost (page, banner, admin header) clears the notch

import { test, expect, type Page } from '@playwright/test';
import {
  fulfillCalendar,
  setupDashboardMocks,
  loginToDashboard,
  mockHomeFirstArrival,
  setupAndLoginAsAdmin,
} from './test-helpers';

/**
 * What `viewport-fit=cover` plus a black-translucent status bar hands an
 * installed PWA on a notched iPhone: y=0 is under a 47px status bar.
 */
const NOTCH_INSET_PX = 47;

async function emulateNotch(page: Page) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: NOTCH_INSET_PX } });
}

/**
 * The notch inset the first element matching `selector` takes: `pad-safe-top`
 * (index.css) is a transparent top border, added to the element's own padding.
 */
function insetOf(page: Page, selector: string) {
  return page.locator(selector).first().evaluate((el) => getComputedStyle(el).borderTopWidth);
}

/** Where the page itself begins: the top of the content area every tab renders into. */
async function pageTop(page: Page) {
  const box = await page.locator('[data-page-shell]').boundingBox();
  return box?.y ?? -1;
}

const TODAY = '2026-09-24';

const PLAN = {
  goal_race: { name: 'Montreal Marathon', date: '2026-11-22', discipline: 'run_marathon', priority: 'A' },
  phases: [
    { kind: 'build', start: '2026-09-14', end: '2026-10-26', weeks: 6, purpose: 'raise the ceiling', intent: 'two hard days', current: true },
  ],
  weeks: [
    {
      week_start: '2026-09-21',
      focus: 'threshold volume',
      current: true,
      days: [
        { date: '2026-09-24', sport: 'run', workout: 'Tempo run', duration_min: 50, intensity: 'threshold', rest: false },
        { date: '2026-09-25', sport: 'rest', workout: '', intensity: '', rest: true },
        { date: '2026-09-27', sport: 'ride', workout: 'Long ride', duration_min: 180, intensity: 'Z2', rest: false },
      ],
    },
  ],
  weeks_deferred: 0,
};

const ACTIVITIES = [
  // Its route was read once and the recording held no GPS.
  {
    id: 'act-3',
    provider: 'strava',
    name: 'Trainer spin',
    sport_type: 'virtual_ride',
    start_date: '2026-09-22T22:00:00Z',
    duration_seconds: 3600,
    distance_meters: 30000,
    elevation_gain_meters: null,
    has_gps: false,
    summary_polyline: null,
    attribution: null,
  },
  {
    id: 'act-2',
    provider: 'strava',
    name: 'Morning run',
    sport_type: 'run',
    start_date: '2026-09-18T11:00:00Z',
    duration_seconds: 3000,
    distance_meters: 10200,
    elevation_gain_meters: 85,
    has_gps: true,
    summary_polyline: '_p~iF~ps|U_ulLnnqC_mqNvxq`@',
    attribution: null,
  },
  // Garmin's activity list carries no position and this route was never
  // read: the row says it may have one, and the route endpoint answers.
  {
    id: 'act-1',
    provider: 'garmin',
    name: 'Lake loop',
    sport_type: 'run',
    start_date: '2026-09-16T11:00:00Z',
    duration_seconds: 2700,
    distance_meters: 8100,
    elevation_gain_meters: 40,
    has_gps: true,
    summary_polyline: null,
    attribution: null,
  },
];

const ROUTE = {
  coordinates: [
    [45.5, -73.6],
    [45.51, -73.61],
    [45.52, -73.63],
  ],
  bounds: { min_latitude: 45.5, max_latitude: 45.52, min_longitude: -73.63, max_longitude: -73.6 },
  elevation_meters: null,
  distances_meters: [0, 1400, 3100],
  climbs: [],
  title: 'Lake loop',
  source_tool: 'garmin',
};

/** One provider of `GET /api/providers`, connected; `needsReauth` is a session the athlete has to renew. */
function provider(slug: string, displayName: string, needsReauth = false) {
  return {
    provider: slug,
    display_name: displayName,
    requires_oauth: true,
    connected: true,
    needs_reauth: needsReauth,
    capabilities: ['activities'],
    consent_required: false,
  };
}

const CONVERSATION = {
  id: 'conv-home-mobile',
  title: 'New conversation',
  agent_id: null,
  created_at: '2026-09-24T10:00:00Z',
  updated_at: '2026-09-24T10:00:00Z',
  message_count: 0,
  unread_count: 0,
  last_message: null,
};

/** A mid-block athlete: five days of trend crossing the zero line, a load ratio, no lighter day called for. */
const STATUS = {
  today: TODAY,
  form: { band: 'heavy_block', pct_of_fitness: -22 },
  trend: [
    { date: '2026-09-20', band: 'productive', pct_of_fitness: -12 },
    { date: '2026-09-21', band: 'balanced', pct_of_fitness: -4 },
    { date: '2026-09-22', band: 'fresh', pct_of_fitness: 6 },
    { date: '2026-09-23', band: 'productive', pct_of_fitness: -15 },
    { date: TODAY, band: 'heavy_block', pct_of_fitness: -22 },
  ],
  load_ratio: { ratio: 1.37, acute_days: 7, chronic_days: 28 },
  recovery_days: 0,
};

async function mockHome(page: Page, providers = [provider('strava', 'Strava'), provider('garmin', 'Garmin')]) {
  await page.route('**/api/providers', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers }) });
  });
  await page.route('**/api/me/training-plan**', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ plan: PLAN, today: TODAY }) });
  });
  await page.route('**/api/me/training-status', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(STATUS) });
  });
  await page.route('**/api/me/calendar**', (route) =>
    fulfillCalendar(route, { today: TODAY, plan: PLAN, activities: ACTIVITIES }),
  );
  await page.route('**/api/me/activities/recent**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ activities: ACTIVITIES, as_of: '2026-09-24T08:15:00Z', stale: false }),
    });
  });
  await page.route('**/api/me/activities/*/*/route**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ route: ROUTE, reason: null }),
    });
  });
  await page.route(`**/api/chat/conversations/${CONVERSATION.id}/messages**`, async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ messages: [] }) });
  });
  await page.route(/\/api\/chat\/conversations(\?.*)?$/, async (route, request) => {
    if (request.method() === 'POST') {
      await route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(CONVERSATION) });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ conversations: [], total: 0, limit: 50, offset: 0 }),
    });
  });
}

/**
 * On a phone Home's Today is one line above the conversation; a tap opens it
 * as a full-height sheet, where today's session, the week and the activities
 * are.
 */
async function openToday(page: Page) {
  await page.getByTestId('home-today-peek').click();
  await expect(page.getByRole('dialog', { name: 'Today' })).toBeVisible();
}

test.describe('Athlete Home — mobile viewport, first arrival', () => {
  // carnet#1098, carnet#1528: no extra line above the thread — the Today line ends with
  // the count, and the sheet opens on Getting started, then today's session.
  test('a first arrival’s Today line ends with the Getting started count, and the sheet opens on it', async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    await mockHomeFirstArrival(page);
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();

    await expect(page.getByTestId('home-today-peek-progress')).toHaveText('1 of 5');
    await openToday(page);
    const sheet = page.getByRole('dialog', { name: 'Today' });
    await expect(sheet.getByTestId('home-getting-started')).toBeVisible();
    await expect(sheet.getByTestId('home-team')).toBeVisible();
    await expect(sheet.getByTestId('home-today')).toBeVisible();
    const order = await sheet
      .locator('[data-testid="home-getting-started"], [data-testid="home-team"], [data-testid="home-today"]')
      .evaluateAll((sections) => sections.map((section) => section.getAttribute('data-testid')));
    expect(order).toEqual(['home-getting-started', 'home-today', 'home-team']);
    const { scrollWidth, clientWidth } = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }));
    expect(scrollWidth).toBeLessThanOrEqual(clientWidth + 1);
  });
});

test.describe('Athlete Home — mobile viewport', () => {
  test.beforeEach(async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();
  });

  test('lands on Home, which leads the bottom bar', async ({ page }) => {
    await expect(page).toHaveURL(/#home$/);
    const nav = page.getByRole('navigation', { name: 'Primary navigation' });
    const names = await nav.getByRole('button').evaluateAll((buttons) =>
      buttons.map((button) => button.getAttribute('aria-label')),
    );
    // Five slots for an athlete: the Plan tab sits right after Home (carnet#1843).
    expect(names).toEqual(['Home', 'Plan', 'Groups', 'Discover', 'Open menu']);
    await expect(nav.getByRole('button', { name: 'Home' })).toHaveAttribute('aria-current', 'page');
    await openToday(page);
    await expect(page.getByTestId('home-today-session-0')).toContainText('Tempo run');
  });

  test('fits the phone: no sideways scroll, the week strip inside the viewport, 44px day targets', async ({ page }) => {
    const { scrollWidth, clientWidth } = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }));
    expect(scrollWidth).toBeLessThanOrEqual(clientWidth + 1);

    const viewport = page.viewportSize();
    expect(viewport).not.toBeNull();
    await openToday(page);
    const cells = page.getByTestId('home-week').getByRole('list').getByRole('button');
    await expect(cells).toHaveCount(7);
    for (const box of await cells.evaluateAll((els) => els.map((el) => el.getBoundingClientRect().toJSON()))) {
      expect(box.left).toBeGreaterThanOrEqual(0);
      expect(box.right).toBeLessThanOrEqual((viewport?.width ?? 0) + 1);
      expect(box.height).toBeGreaterThanOrEqual(44);
    }
  });

  test("a latest activity whose stored route held no GPS says it has no track; tapping a row opens its view inside the phone width", async ({ page }) => {
    await openToday(page);
    await expect(page.getByTestId('home-activity-latest')).toContainText('This activity recorded no GPS track.');
    // One sketch from the summary polyline, one from the route the endpoint
    // answers for the row whose route had never been read.
    await expect(page.getByTestId('home-activity-row')).toHaveCount(2);
    await expect(page.getByTestId('route-sketch')).toHaveCount(2);
    await expect(page.getByTestId('provider-reconnect-banner')).toHaveCount(0);

    await page.route('**/api/me/activities/strava/act-2', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          activity: ACTIVITIES[1],
          average_heart_rate: 149,
          max_heart_rate: 168,
          average_speed_mps: 3.4,
          max_speed_mps: null,
          average_power: null,
          calories: null,
          splits: [],
          laps: [],
        }),
      });
    });
    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    await expect(page).toHaveURL(/#home\/activity\/strava\/act-2$/);
    await expect(page.getByTestId('activity-title')).toHaveText('Morning run');
    await expect(page.getByTestId('activity-figure-average_speed')).toContainText('4:54 /km');
    const chips = page.getByTestId('activity-prompts').getByRole('button');
    await expect(chips).toHaveCount(4);
    // The view fits the phone: no sideways scroll, and every question a 44px target inside the width.
    const { scrollWidth, clientWidth } = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }));
    expect(scrollWidth).toBeLessThanOrEqual(clientWidth + 1);
    const width = page.viewportSize()?.width ?? 0;
    for (const box of await chips.evaluateAll((els) => els.map((el) => el.getBoundingClientRect().toJSON()))) {
      expect(box.right).toBeLessThanOrEqual(width + 1);
      expect(box.height).toBeGreaterThanOrEqual(44);
    }
  });

  test("an activity's thread at 390px grows inside its card: after a turn the day pill still clears the card's edge", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    const now = new Date().toISOString();
    await page.route('**/api/me/activities/strava/act-2', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          activity: ACTIVITIES[1],
          average_heart_rate: 149,
          max_heart_rate: 168,
          average_speed_mps: 3.4,
          max_speed_mps: null,
          average_power: null,
          calories: null,
          splits: [],
          laps: [],
          // The thread the view linked on an earlier visit, from any device.
          conversation_id: CONVERSATION.id,
        }),
      });
    });
    await page.route(`**/api/chat/conversations/${CONVERSATION.id}/messages**`, async (route, request) => {
      if (request.method() === 'POST') {
        const content = (JSON.parse(request.postData() ?? '{}') as { content: string }).content;
        const reply = 'Keep tomorrow easy: 40 minutes in Z1, then strides. '.repeat(6);
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            turn_id: '00000000-0000-4000-8000-000000000390',
            user_message: { id: 'm-3', conversation_id: CONVERSATION.id, role: 'user', content, created_at: now },
            assistant: {
              message: { id: 'm-4', conversation_id: CONVERSATION.id, role: 'assistant', content: reply, created_at: now },
              blocks: [{ type: 'prose', text: reply }],
              finish_reason: 'stop',
            },
            conversation_updated_at: now,
            telemetry: { model: 'test', provider_name: 'test', tool_calls_count: 0, tools_called: [], execution_time_ms: 10 },
          }),
        });
        return;
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          messages: [
            { id: 'm-1', conversation_id: CONVERSATION.id, role: 'user', content: 'How did this effort go?', created_at: now },
            { id: 'm-2', conversation_id: CONVERSATION.id, role: 'assistant', content: 'Steady and even.', created_at: now },
          ],
        }),
      });
    });
    await openToday(page);
    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    const chat = page.getByTestId('activity-view').getByTestId('embedded-chat');
    await expect(chat.getByText('Steady and even.')).toBeVisible();
    const pill = chat.getByTestId('day-separator');
    await expect(pill).toHaveText('Today');
    // A thread read back opens where the athlete came in — on the activity,
    // its title and map — not scrolled away to the thread's last row.
    await page.waitForTimeout(600);
    expect(await page.getByTestId('activity-scroll').evaluate((el) => el.scrollTop)).toBe(0);

    // A question from the view: its turn lands in the thread, which grows
    // with it. At phone width the thread is not boxed in a scroller of its
    // own inside the scrolling page, so nothing is cut at the card's edge:
    // the day pill stays below the card's top border after the turn.
    await page.getByTestId('activity-prompt-recovery').click();
    await expect(chat.getByText(/Keep tomorrow easy/)).toBeVisible();
    const frame = page.getByTestId('activity-chat-frame');
    const measure = () => frame.evaluate((el) => {
      const card = el.getBoundingClientRect();
      const label = el.querySelector('[data-testid="day-separator"] span')?.getBoundingClientRect();
      const scrollers = [el, ...Array.from(el.querySelectorAll('*'))].filter(
        (node) =>
          node.clientHeight > 1 &&
          node.scrollHeight > node.clientHeight + 1 &&
          getComputedStyle(node).overflowY !== 'visible',
      );
      return {
        pillBelowTop: label !== undefined && label.top > card.top + 1,
        pillInside: label !== undefined && label.left > card.left && label.right < card.right,
        innerScrollers: scrollers.map((node) => node.className),
      };
    });
    // Measured once the thread has settled after following its new turn.
    await page.waitForTimeout(1000);
    expect(await measure()).toEqual({ pillBelowTop: true, pillInside: true, innerScrollers: [] });
    const { scrollWidth, clientWidth } = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }));
    expect(scrollWidth).toBeLessThanOrEqual(clientWidth + 1);
  });

  test('on an installed iOS PWA with no strip above, every page starts below the notch', async ({ page }) => {
    // A browser tab has no top inset: the band takes no room at all.
    expect(await insetOf(page, '[data-testid="shell-safe-top"]')).toBe('0px');
    expect(await pageTop(page)).toBe(0);

    await emulateNotch(page);
    await expect.poll(() => insetOf(page, '[data-testid="shell-safe-top"]')).toBe(`${NOTCH_INSET_PX}px`);

    // Home: its page header starts under the status bar, not behind it.
    expect(await pageTop(page)).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
    const homeTitle = await page.getByTestId('home-page').getByRole('heading', { name: 'Home' }).boundingBox();
    expect(homeTitle?.y ?? 0).toBeGreaterThanOrEqual(NOTCH_INSET_PX);

    // Groups renders into the same content area, so it clears the notch too.
    await page.getByRole('navigation', { name: 'Primary navigation' }).getByRole('button', { name: 'Groups' }).click();
    await expect(page).toHaveURL(/#chat/);
    await expect(page.getByTestId('home-page')).toHaveCount(0);
    expect(await pageTop(page)).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
    const chatTop = await page
      .locator('[data-page-shell] > *')
      .first()
      .evaluate((el) => el.getBoundingClientRect().top);
    expect(chatTop).toBeGreaterThanOrEqual(NOTCH_INSET_PX);

    // And Settings, whose header is its own again.
    await page.evaluate(() => {
      window.location.hash = 'settings';
    });
    await expect(page).toHaveURL(/#settings/);
    expect(await pageTop(page)).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
  });
});

test.describe('Athlete Home — mobile viewport, a connection to reconnect', () => {
  test.beforeEach(async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page, [provider('strava', 'Strava', true), provider('garmin', 'Garmin', true)]);
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();
  });

  test('the shell banner names the providers inside the phone width, the rows stay, and it leads to the connections pane', async ({ page }) => {
    // The rows stay, in Today's sheet; the banner is the shell's, under it.
    await openToday(page);
    await expect(page.getByTestId('home-activity-row')).toHaveCount(2);
    await page.keyboard.press('Escape');
    await expect(page.getByRole('dialog', { name: 'Today' })).toBeHidden();
    const prompt = page.getByTestId('provider-reconnect-banner');
    await expect(prompt).toContainText('Reconnect Strava and Garmin to see your new activities.');

    const viewport = page.viewportSize();
    expect(viewport).not.toBeNull();
    const box = await prompt.boundingBox();
    expect(box).not.toBeNull();
    expect(box?.x ?? -1).toBeGreaterThanOrEqual(0);
    expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual((viewport?.width ?? 0) + 1);
    const { scrollWidth, clientWidth } = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }));
    expect(scrollWidth).toBeLessThanOrEqual(clientWidth + 1);

    await prompt.getByRole('button', { name: 'Reconnect' }).click();
    await expect(page).toHaveURL(/#settings\/connections$/);
  });

  test('on an installed iOS PWA the strip pads past the notch, and gives the inset up to a strip above it', async ({ page, context }) => {
    const prompt = page.getByTestId('provider-reconnect-banner');
    await expect(prompt).toBeVisible();
    const inset = (testId: string) => insetOf(page, `[data-testid="${testId}"]`);

    // A browser tab has no top inset: the strip keeps its own layout.
    expect(await inset('provider-reconnect-banner')).toBe('0px');

    await emulateNotch(page);

    await expect.poll(() => inset('provider-reconnect-banner')).toBe(`${NOTCH_INSET_PX}px`);
    const strip = await prompt.boundingBox();
    const message = await prompt.getByText('Reconnect needed').boundingBox();
    expect(strip?.y).toBe(0);
    expect(message?.y ?? 0).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
    // The page under the strip starts where the strip ends: the inset is
    // taken once, by the topmost strip, not again by what follows it.
    expect(await insetOf(page, '[data-testid="shell-safe-top"]')).toBe('0px');
    expect(await pageTop(page)).toBeCloseTo((strip?.y ?? 0) + (strip?.height ?? 0), 0);

    // An overlay is a viewport layer: the reconnect strip does not cover it,
    // so the info panel takes the inset itself even with the strip above.
    // The thread's info panel reads the conversation from the list, so the
    // list answers with it (a later route takes precedence over mockHome's).
    await page.route(/\/api\/chat\/conversations(\?.*)?$/, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ conversations: [CONVERSATION], total: 1, limit: 50, offset: 0 }),
      });
    });
    await page.evaluate(() => {
      window.location.hash = 'chat/conv-home-mobile';
    });
    await page.getByTestId('conversation-header-title').click();
    const panel = page.getByTestId('conversation-info-panel');
    await expect(panel).toBeVisible();
    await expect.poll(() => insetOf(page, '[data-testid="conversation-info-panel"]')).toBe(`${NOTCH_INSET_PX}px`);
    const panelHeading = await panel.getByRole('heading').first().boundingBox();
    expect(panelHeading?.y ?? 0).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);

    // The offline strip mounts above the whole shell. It is now the topmost,
    // so it takes the inset and the reconnect strip under it gives it up.
    await context.setOffline(true);
    await expect(page.getByTestId('offline-banner')).toBeVisible();
    await expect.poll(() => inset('offline-banner')).toBe(`${NOTCH_INSET_PX}px`);
    await expect.poll(() => inset('provider-reconnect-banner')).toBe('0px');
    await context.setOffline(false);
  });
});

test.describe('Admin shell — mobile viewport', () => {
  test('on an installed iOS PWA the admin header is topmost, so it takes the inset and the band under it does not', async ({ page }) => {
    await setupAndLoginAsAdmin(page);
    const header = page.locator('main > header');
    await expect(header).toBeVisible();

    await emulateNotch(page);
    await expect.poll(() => insetOf(page, 'main > header')).toBe(`${NOTCH_INSET_PX}px`);
    const title = await header.getByRole('heading', { level: 1 }).boundingBox();
    expect(title?.y ?? 0).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
    expect(await insetOf(page, '[data-testid="shell-safe-top"]')).toBe('0px');
    const box = await header.boundingBox();
    expect(await pageTop(page)).toBeCloseTo((box?.y ?? 0) + (box?.height ?? 0), 0);
  });
});

test.describe('Signed-out screens — mobile viewport', () => {
  test('on an installed iOS PWA the sign-in page starts below the notch, once, even under the offline strip', async ({ page, context }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await page.goto('/');
    const title = page.getByRole('heading', { level: 1 });
    await expect(title).toBeVisible();
    const screenRoot = 'div.min-h-dvh.pad-safe-top';
    expect(await insetOf(page, screenRoot)).toBe('0px');

    await emulateNotch(page);
    await expect.poll(() => insetOf(page, screenRoot)).toBe(`${NOTCH_INSET_PX}px`);
    const box = await title.boundingBox();
    expect(box?.y ?? 0).toBeGreaterThanOrEqual(NOTCH_INSET_PX);
    // The screen still fits the viewport: the inset sits inside min-h-dvh.
    const { scrollHeight, innerHeight } = await page.evaluate(() => ({
      scrollHeight: document.documentElement.scrollHeight,
      innerHeight: window.innerHeight,
    }));
    expect(scrollHeight).toBeLessThanOrEqual(innerHeight + 1);

    // The offline strip mounts above the sign-in screen: it takes the inset
    // and the screen under it does not take it a second time.
    await context.setOffline(true);
    await expect(page.getByTestId('offline-banner')).toBeVisible();
    await expect.poll(() => insetOf(page, '[data-testid="offline-banner"]')).toBe(`${NOTCH_INSET_PX}px`);
    await expect.poll(() => insetOf(page, screenRoot)).toBe('0px');
    await context.setOffline(false);
  });
});

test.describe('Athlete Home — mobile viewport, a drawn latest map', () => {
  test('a drawn latest map keeps its attribution folded, so the route stays in view at phone width', async ({ page }) => {
    // Served locally so the map loads its style, draws the route and fires
    // the load the fold waits for; a refused style never loads at all.
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    await page.route(/openfreemap\.org/, (route) =>
      /\/styles\//.test(route.request().url())
        ? route.fulfill({
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify({
              version: 8,
              // One empty source carrying the basemap's credit, so the
              // attribution control has text to show, as it does on OSM tiles.
              sources: {
                credit: {
                  type: 'geojson',
                  data: { type: 'FeatureCollection', features: [] },
                  attribution: '© OpenStreetMap contributors',
                },
              },
              layers: [
                { id: 'background', type: 'background', paint: { 'background-color': '#101418' } },
                { id: 'credit', type: 'line', source: 'credit' },
              ],
            }),
          })
        : route.abort(),
    );
    await page.route('**/api/me/activities/recent**', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ activities: ACTIVITIES.slice(1), as_of: '2026-09-24T08:15:00Z', stale: false }),
      });
    });
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();
    await openToday(page);
    const map = page.getByTestId('home-activity-latest').locator('figure');
    await expect(map).toHaveAttribute('data-route-drawn', 'true', { timeout: 20_000 });
    const attribution = map.locator('.maplibregl-ctrl-attrib');
    await expect(attribution).toHaveClass(/maplibregl-compact/);
    await expect(attribution).not.toHaveClass(/maplibregl-compact-show/);
  });
});

/**
 * carnet#1553: every dialog and popover is a layer on one stack, and a real
 * Escape from the browser's keyboard closes the top one and nothing under it.
 * The unit tests prove it in jsdom; these prove it where the keydown is a
 * browser's, delivered to whatever has focus.
 */
test.describe('Athlete Home — mobile viewport, one Escape closes one layer', () => {
  /** The plan with today's session carrying an evidence chip, which opens a sheet of its own. */
  const PLAN_WITH_EVIDENCE = {
    ...PLAN,
    weeks: PLAN.weeks.map((week) => ({
      ...week,
      days: week.days.map((day) =>
        day.date === TODAY
          ? { ...day, evidence: { label: 'Observational evidence', basis: 'Seiler 2010; Stöggl 2014' } }
          : day,
      ),
    })),
  };

  test('the month sheet stays open when Escape closes the evidence sheet opened over it', async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    // Later routes take precedence over mockHome's.
    await page.route('**/api/me/training-plan**', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ plan: PLAN_WITH_EVIDENCE, today: TODAY }),
      });
    });
    await page.route('**/api/me/calendar**', (route) =>
      fulfillCalendar(route, { today: TODAY, plan: PLAN_WITH_EVIDENCE, activities: ACTIVITIES }),
    );
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();

    await openToday(page);
    const today = page.getByRole('dialog', { name: 'Today' });
    await today.getByTestId('home-week-month').click();
    const month = page.getByTestId('home-month-sheet');
    await expect(month).toBeVisible();
    await month.getByTestId(`home-month-day-${TODAY}`).click();
    await month.getByTestId('plan-day-evidence').click();
    const evidence = page.getByTestId('plan-day-evidence-sheet');
    await expect(evidence).toBeVisible();
    await expect(evidence).toContainText('Seiler 2010; Stöggl 2014');

    await page.keyboard.press('Escape');
    await expect(evidence).toHaveCount(0);
    await expect(month).toBeVisible();
    // Focus is back on the chip that opened the evidence, inside the month.
    await expect(month.getByTestId('plan-day-evidence')).toBeFocused();

    await page.keyboard.press('Escape');
    await expect(month).toHaveCount(0);
    // Three layers deep, the Today sheet under both is still up.
    await expect(today).toBeVisible();
  });

  test('Escape on a history row menu closes the menu and leaves the history sheet up', async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    // A row to open a menu on.
    await page.route(/\/api\/chat\/conversations(\?.*)?$/, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ conversations: [CONVERSATION], total: 1, limit: 50, offset: 0 }),
      });
    });
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();

    await page.getByTestId('home-history-button').click();
    const history = page.getByTestId('home-history');
    await expect(history).toBeVisible();
    // The trigger shows on hover or keyboard focus; a keyboard opens it.
    const trigger = history.getByTestId('conversation-actions-trigger');
    await trigger.focus();
    await page.keyboard.press('Enter');
    const menu = history.getByRole('menu', { name: 'Conversation actions' });
    await expect(menu).toBeVisible();

    await page.keyboard.press('Escape');
    await expect(menu).toHaveCount(0);
    await expect(history).toBeVisible();

    await page.keyboard.press('Escape');
    await expect(history).toHaveCount(0);
  });

  test('Escape folds the full-screen map overlay and leaves the Today sheet up', async ({ page }) => {
    // An iPhone's Safari exposes no element fullscreen, so the map opens as
    // the page's own overlay — the layer this Escape belongs to.
    await page.addInitScript(() => {
      Object.defineProperty(Document.prototype, 'fullscreenEnabled', { configurable: true, get: () => false });
    });
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    // The latest activity is the run with a route; the basemap never loads,
    // and the overlay does not wait for it.
    await page.route(/openfreemap\.org/, (route) => route.abort());
    await page.route('**/api/me/activities/recent**', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ activities: ACTIVITIES.slice(1), as_of: '2026-09-24T08:15:00Z', stale: false }),
      });
    });
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();

    await openToday(page);
    const today = page.getByRole('dialog', { name: 'Today' });
    const map = today.getByTestId('home-activity-latest').locator('figure');
    const stage = map.locator('[data-map-screen]');
    await map.getByRole('button', { name: 'Full screen' }).click();
    await expect(stage).toHaveAttribute('data-map-screen', 'overlay');

    await page.keyboard.press('Escape');
    await expect(stage).toHaveAttribute('data-map-screen', 'inline');
    await expect(today).toBeVisible();

    await page.keyboard.press('Escape');
    await expect(today).toHaveCount(0);
  });

  test('the phone drawer keeps Tab inside it and closes on Escape', async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
    await mockHome(page);
    await loginToDashboard(page);
    await expect(page.getByTestId('home-page')).toBeVisible();

    const opener = page.getByRole('button', { name: 'Open menu' });
    await opener.click();
    const drawer = page.getByRole('dialog', { name: 'Secondary navigation' });
    await expect(drawer).toBeVisible();
    await expect(drawer.getByRole('button', { name: 'Close menu' })).toBeFocused();
    await expect.poll(() => page.evaluate(() => document.body.style.overflow)).toBe('hidden');

    // Twice round the drawer, forwards then back: focus never reaches the
    // tab bar still mounted behind it.
    const focusInside = () =>
      page.evaluate(() => {
        const panel = document.querySelector('[role="dialog"][aria-label="Secondary navigation"]');
        return panel !== null && panel.contains(document.activeElement);
      });
    for (let step = 0; step < 16; step += 1) {
      await page.keyboard.press('Tab');
      expect(await focusInside()).toBe(true);
    }
    await drawer.getByRole('button', { name: 'Close menu' }).focus();
    await page.keyboard.press('Shift+Tab');
    await expect(drawer.getByRole('button', { name: 'Sign out' })).toBeFocused();

    await page.keyboard.press('Escape');
    await expect(drawer).toBeHidden();
    await expect(opener).toBeFocused();
    await expect.poll(() => page.evaluate(() => document.body.style.overflow)).toBe('');
  });
});
