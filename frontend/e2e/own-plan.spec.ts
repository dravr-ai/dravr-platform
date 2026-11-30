// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own Plan tab end to end against a stateful mocked /api/me/plan — adding, editing, reviewing and sending, proposals, a move
// ABOUTME: Pins what each step sends and what the calendar then shows; at 390 px the loop runs from the bottom bar through the sheets, every target 44 px (carnet#1843)

import fs from 'fs';
import path from 'path';
import { test, expect, type Locator, type Page } from '@playwright/test';
import { PLAN_SELF_KEYS, ROW_DATE, SESSION_EDITOR_KEYS, formatCivilDate } from '@pierre/ui-logic';
import { loginToDashboard, setupDashboardMocks } from './test-helpers';
import { mockOwnPlan, openPlanTab, ownPlanDate, type OwnPlanScenario, type OwnPlanTraffic } from './own-plan-mocks';

/**
 * The English catalogue this suite renders, as `i18n.t` reads it: a dotted
 * key, `{{name}}` filled from `values`. Read from disk, as the locale sweep
 * reads it — Playwright's loader refuses @pierre/i18n's JSON imports. A key
 * the catalogue lacks throws, so a renamed string fails here by its name.
 */
const CATALOGUE: unknown = JSON.parse(
  fs.readFileSync(path.resolve(process.cwd(), '../packages/i18n/src/locales/en/translation.json'), 'utf-8'),
);
const i18n = {
  t(key: string, values: Record<string, string | number> = {}): string {
    const found = key
      .split('.')
      .reduce<unknown>(
        (node, part) => (typeof node === 'object' && node !== null ? (node as Record<string, unknown>)[part] : undefined),
        CATALOGUE,
      );
    if (typeof found !== 'string') throw new Error(`The English catalogue has no string at ${key}`);
    return found.replace(/\{\{\s*(\w+)\s*\}\}/g, (slot, name: string) => String(values[name] ?? slot));
  },
};

/** The calendar the mocked plan sends to, by the name the page gives it. */
const DESTINATION = 'Intervals.icu';

/** The phone the flow is walked on: an iPhone 14's viewport. */
const PHONE = { width: 390, height: 844 };

/** A target a thumb can take: 44 × 44 at least, read to the hundredth (a box can come back as 43.99998). */
async function expectThumbSized(target: Locator, what: string) {
  const box = await target.boundingBox();
  expect(box, `${what} is laid out`).not.toBeNull();
  const hundredths = (px: number | undefined) => Math.round((px ?? 0) * 100) / 100;
  expect(hundredths(box?.width), `${what}'s width`).toBeGreaterThanOrEqual(44);
  expect(hundredths(box?.height), `${what}'s height`).toBeGreaterThanOrEqual(44);
}

/** A sheet up from the foot of the phone: the full width, its foot on the screen's, the page a sliver above it. */
async function expectBottomSheet(sheet: Locator) {
  await expect(sheet).toBeVisible();
  // Polled: the sheet slides in, and its box moves until it lands.
  await expect
    .poll(async () => {
      const box = await sheet.boundingBox();
      return box && { left: Math.round(box.x), width: Math.round(box.width), foot: Math.round(box.y + box.height) };
    })
    .toEqual({ left: 0, width: PHONE.width, foot: PHONE.height });
  expect((await sheet.boundingBox())?.y ?? 0).toBeGreaterThan(0);
}

/** Nothing scrolls sideways at this width: not the page, not a scroller inside the Plan tab. */
async function expectNoSidewaysScroll(page: Page) {
  const scrolling = await page.evaluate(() => {
    const root = document.documentElement;
    const found = root.scrollWidth > root.clientWidth ? ['the page'] : [];
    for (const element of document.querySelectorAll<HTMLElement>('[data-testid="plan-page"] *')) {
      const { overflowX } = getComputedStyle(element);
      if ((overflowX === 'auto' || overflowX === 'scroll') && element.scrollWidth > element.clientWidth) {
        found.push(element.dataset.testid ?? element.tagName.toLowerCase());
      }
    }
    return found;
  });
  expect(scrolling, 'what scrolls sideways').toEqual([]);
}

/** Sign an athlete in at a desktop width and open « Plan » on the scenario's plan. */
async function openOwnPlan(page: Page, scenario: OwnPlanScenario): Promise<OwnPlanTraffic> {
  await page.setViewportSize({ width: 1440, height: 960 });
  await setupDashboardMocks(page, { role: 'user', displayName: 'Léa' });
  const traffic = await mockOwnPlan(page, scenario);
  await loginToDashboard(page);
  await openPlanTab(page);
  await expect(page.getByTestId('plan-page')).toBeVisible();
  return traffic;
}

/** The dates the page added a session on, in the order it sent them. */
function addedDates(traffic: OwnPlanTraffic): string[] {
  return traffic.writes
    .map((write) => /^\/api\/me\/plan\/days\/([\d-]+)\/sessions$/.exec(write.path)?.[1])
    .filter((date): date is string => date !== undefined);
}

test.describe('the own Plan tab', () => {
  test("opens on the dashboard's default stubs alone, as the design sweep's walk of the rail reaches it", async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user' });
    await loginToDashboard(page);
    await openPlanTab(page);
    await expect(page.getByTestId('plan-page')).toBeVisible();
    await expect(page.getByTestId('workspace-calendar')).toBeVisible();
    await expect(page.getByTestId('plan-load-failed')).toHaveCount(0);
    await expect(page.getByTestId('plan-ideas-tab')).toBeVisible();
  });

  test('an empty plan takes two ideas, one edited by hand, then goes to Intervals.icu', async ({ page }) => {
    const traffic = await openOwnPlan(page, { plan: false, history: true });
    await expect(page.getByTestId('workspace-calendar')).toBeVisible();
    await expect(page.locator('[data-testid^="workspace-session-"]')).toHaveCount(0);

    // Two ideas from « Idées », each on the next free day it offers.
    await page.getByTestId('plan-idea-add-endurance_steady-ride').click();
    await expect.poll(() => addedDates(traffic).length).toBe(1);
    await page.getByTestId('plan-idea-add-threshold_blocks-run').click();
    await expect.poll(() => addedDates(traffic).length).toBe(2);
    const [first, second] = addedDates(traffic);
    const [addOne, addTwo] = traffic.writes.filter((write) => write.path.endsWith('/sessions'));
    expect(addOne.body).toMatchObject({ build: { family: 'endurance_steady', sport: 'ride' }, origin: 'idea' });
    expect(addTwo.body).toMatchObject({ build: { family: 'threshold_blocks', sport: 'run' }, origin: 'idea' });
    const firstSession = page.getByTestId(`workspace-session-${first}-0`);
    await expect(firstSession).toContainText('Endurance — steady');
    const secondPosition = first === second ? 1 : 0;
    await expect(page.getByTestId(`workspace-session-${second}-${secondPosition}`)).toContainText('Threshold');
    // An added session is marked, waiting to send, and can be undone.
    await expect(page.getByTestId(`plan-session-undo-${first}-0`)).toBeVisible();

    // The first one rewritten by hand: a new title, saved over the same session.
    await firstSession.click();
    const editor = page.getByTestId('session-editor');
    await expect(editor).toBeVisible();
    await editor.getByTestId('session-editor-mode-session').click();
    await editor.getByLabel('Title', { exact: true }).fill('Endurance ride, café stop');
    await editor.getByTestId('session-editor-save').click();
    await expect(editor).toHaveCount(0);
    const edit = traffic.writes.at(-1);
    expect(edit?.method).toBe('PUT');
    expect(edit?.path).toBe(`/api/me/plan/days/${first}/0/session`);
    expect(edit?.body).toMatchObject({ day: { workout: 'Endurance ride, café stop' } });
    await expect(firstSession).toContainText('Endurance ride, café stop');

    // The review lists both dates; the send delivers them and the header reads up to date.
    await expect(page.getByTestId('plan-send-status')).toHaveAttribute('data-tone', 'waiting');
    await page.getByTestId('plan-send').click();
    const review = page.getByTestId('plan-review');
    await expect(review).toBeVisible();
    await expect(review.getByTestId(`plan-review-row-${first}`)).toBeVisible();
    await expect(review.getByTestId(`plan-review-row-${second}`)).toBeVisible();
    await review.getByTestId('plan-review-send').click();
    await expect(review.getByTestId('plan-review-sent')).toBeVisible();
    expect(traffic.sends).toHaveLength(1);
    await page.keyboard.press('Escape');
    await expect(page.getByTestId('plan-send-status')).toHaveAttribute('data-tone', 'upToDate');
    await expect(page.getByTestId(`plan-session-undo-${first}-0`)).toHaveCount(0);
  });

  test("Dravr's proposals: one accepted from its tab, one refused on the calendar", async ({ page }) => {
    const accepted = ownPlanDate(8);
    const refused = ownPlanDate(11);
    const traffic = await openOwnPlan(page, { plan: true, history: true, proposals: [[8], [11]] });

    await expect(page.getByTestId(`workspace-accept-${accepted}`)).toBeVisible();
    await expect(page.getByTestId(`workspace-refuse-${refused}`)).toBeVisible();

    await page.locator('#plan-panel-tab-dravr').click();
    const strip = page.getByTestId('plan-proposals');
    await expect(strip).toBeVisible();
    await strip.getByTestId(`plan-proposal-accept-${accepted}`).click();
    await expect.poll(() => traffic.writes.map((write) => write.path)).toContain(
      `/api/me/plan/proposals/dates/${accepted}/accept`,
    );
    await expect(page.getByTestId(`workspace-accept-${accepted}`)).toHaveCount(0);
    await expect(page.getByTestId(`workspace-session-${accepted}-0`)).toContainText('Recovery spin');

    await page.getByTestId(`workspace-refuse-${refused}`).click();
    await expect.poll(() => traffic.writes.map((write) => write.path)).toContain(
      `/api/me/plan/proposals/dates/${refused}/refuse`,
    );
    await expect(page.getByTestId(`workspace-refuse-${refused}`)).toHaveCount(0);
    await expect(page.getByTestId(`workspace-session-${refused}-0`)).toContainText('VO2max 5 × 4');
    await expect(strip.getByTestId(`plan-proposal-accept-${refused}`)).toHaveCount(0);
  });

  test("a session moved with the editor's day field lands on its new date", async ({ page }) => {
    const from = ownPlanDate(10);
    const to = ownPlanDate(12);
    const traffic = await openOwnPlan(page, { plan: true });

    await page.getByTestId(`workspace-session-${from}-0`).click();
    const editor = page.getByTestId('session-editor');
    await expect(editor).toBeVisible();
    await editor.getByTestId('session-editor-date').selectOption(to);
    await editor.getByTestId('session-editor-move').click();
    await expect(editor).toHaveCount(0);
    const move = traffic.writes.at(-1);
    expect(move?.path).toBe(`/api/me/plan/days/${from}/0/move`);
    expect(move?.body).toMatchObject({ to_date: to, expect: { workout: 'Easy run' }, origin: 'sheet' });
    await expect(page.getByTestId(`workspace-session-${to}-0`)).toContainText('Easy run');
    await expect(page.getByTestId(`workspace-session-${from}-0`)).toHaveCount(0);
  });

  test('a session dragged onto another date at lg moves there', async ({ page }) => {
    const from = ownPlanDate(10);
    const to = ownPlanDate(12);
    const traffic = await openOwnPlan(page, { plan: true });

    // Native drag and drop: the drop lands on the date's cell (its « + Séance » sits inside it).
    await page.getByTestId(`workspace-session-${from}-0`).dragTo(page.getByTestId(`workspace-add-${to}`));
    await expect.poll(() => traffic.writes.at(-1)?.path).toBe(`/api/me/plan/days/${from}/0/move`);
    expect(traffic.writes.at(-1)?.body).toMatchObject({ to_date: to, expect: { workout: 'Easy run' }, origin: 'drag' });
    await expect(page.getByTestId(`workspace-session-${to}-0`)).toContainText('Easy run');
  });

  test("an unsent edit of the athlete's survives refusing Dravr on the same date", async ({ page }) => {
    const date = ownPlanDate(11);
    const traffic = await openOwnPlan(page, { plan: true, ownEdits: [[11, 0]], proposals: [[11]] });

    // Proposed, the date shows Dravr's version and waits for an answer.
    await expect(page.getByTestId(`workspace-refuse-${date}`)).toBeVisible();
    await page.getByTestId(`workspace-refuse-${date}`).click();
    await expect.poll(() => traffic.writes.map((write) => write.path)).toContain(
      `/api/me/plan/proposals/dates/${date}/refuse`,
    );

    // Refused, the athlete's own edit is back, still marked and still waiting to send.
    await expect(page.getByTestId(`workspace-session-${date}-0`)).toContainText('VO2max 5 × 4, shortened');
    await expect(page.getByTestId(`plan-session-undo-${date}-0`)).toBeVisible();
    await page.getByTestId('plan-send').click();
    await expect(page.getByTestId('plan-review').getByTestId(`plan-review-row-${date}`)).toBeVisible();
  });
});

test.describe('the own Plan tab on a phone', () => {
  test('from the bottom bar: the folded past, an idea on a date, the panel, then the send at the foot', async ({ page }) => {
    // A Thursday: Monday to Wednesday have passed, so the phone folds them.
    const today = ownPlanDate(3);
    const past = [0, 1, 2].map((offset) => ownPlanDate(offset, today));
    // Next Wednesday: open, and a run day in the athlete's habits, where the sports otherwise lead with the ride.
    const date = ownPlanDate(9, today);

    await page.setViewportSize(PHONE);
    await setupDashboardMocks(page, { role: 'user', displayName: 'Léa' });
    const traffic = await mockOwnPlan(page, { plan: true, history: true, today });
    await loginToDashboard(page);

    // « Plan » from the bottom tab bar along the foot of the screen; the rail is not drawn at this width.
    await expect(page.getByTestId('icon-rail')).toBeHidden();
    const tabBar = page.getByRole('navigation', { name: i18n.t('shell.mobileNavPrimary') });
    const tabBarBox = await tabBar.boundingBox();
    expect(Math.round((tabBarBox?.y ?? 0) + (tabBarBox?.height ?? 0))).toBe(PHONE.height);
    await tabBar.getByRole('button', { name: i18n.t('nav.plan'), exact: true }).click();
    await expect(page).toHaveURL(/#plan(\/|$)/);
    await expect(page.getByTestId('plan-page')).toBeVisible();
    await expect(page.getByTestId('plan-panel-aside')).toHaveCount(0);
    await expectNoSidewaysScroll(page);

    // This week's past days are one row, and open onto the dates it folds.
    const fold = page.getByTestId('plan-past-fold');
    await expect(fold).toHaveAttribute('aria-expanded', 'false');
    await expect(fold).toContainText(i18n.t(PLAN_SELF_KEYS.fold.show));
    await expectThumbSized(fold, 'the fold row');
    for (const day of past) await expect(page.getByTestId(`workspace-date-${day}`)).toBeHidden();
    await expect(page.getByTestId(`workspace-date-${today}`)).toBeVisible();
    await fold.click();
    await expect(fold).toHaveAttribute('aria-expanded', 'true');
    await expect(fold).toContainText(i18n.t(PLAN_SELF_KEYS.fold.hide));
    for (const day of past) await expect(page.getByTestId(`workspace-date-${day}`)).toBeVisible();
    await expect(page.getByTestId(`workspace-session-${past[0]}-0`)).toContainText('Endurance ride');
    await expectNoSidewaysScroll(page);

    // « + » on an open date: its sheet, titled for the date, opens on the sport that weekday usually is.
    const add = page.getByTestId(`workspace-add-${date}`);
    await add.scrollIntoViewIfNeeded();
    await expectThumbSized(add, "the date's « + »");
    await add.click();
    const daySheet = page.getByRole('dialog', {
      name: i18n.t(PLAN_SELF_KEYS.day.title, { date: formatCivilDate(date, 'en', ROW_DATE) }),
    });
    await expect(daySheet).toHaveAttribute('data-testid', 'plan-day-sheet');
    await expectBottomSheet(daySheet);
    await expect(daySheet.getByTestId('plan-day-sport-run')).toHaveAttribute('aria-pressed', 'true');
    await expect(daySheet.getByTestId('plan-day-sport-ride')).toHaveAttribute('aria-pressed', 'false');

    // An idea added there lands on that date, marked, and the sheet closes.
    const addIdea = daySheet.getByTestId('plan-idea-add-endurance_steady-run');
    await expect(addIdea).toHaveText(i18n.t('common.add'));
    await expectThumbSized(addIdea, "the day sheet's « Ajouter »");
    await addIdea.click();
    await expect(page.getByTestId('plan-day-sheet')).toHaveCount(0);
    expect(traffic.writes.at(-1)).toMatchObject({
      method: 'POST',
      path: `/api/me/plan/days/${date}/sessions`,
      body: { build: { family: 'endurance_steady', sport: 'run' }, origin: 'day_sheet' },
    });
    await expect(page.getByTestId(`workspace-session-${date}-0`)).toContainText('Endurance — steady');
    await expect(page.getByTestId(`plan-session-mark-${date}-0`)).toContainText(i18n.t(SESSION_EDITOR_KEYS.added));
    // Its toast stands at the top of the phone, inside the screen's width, clear of the send bar and tab bar at the foot.
    const toasts = page.getByTestId('toast-stack');
    await expect(toasts).toContainText(formatCivilDate(date, 'en', ROW_DATE));
    const toastBox = await toasts.boundingBox();
    expect(toastBox, 'the toast stack is laid out').not.toBeNull();
    expect(Math.round(toastBox?.x ?? -1), "the toast stack's left edge").toBeGreaterThanOrEqual(0);
    expect(Math.round((toastBox?.x ?? 0) + (toastBox?.width ?? 0)), "the toast stack's right edge").toBeLessThanOrEqual(
      PHONE.width,
    );
    expect((toastBox?.y ?? PHONE.height) + (toastBox?.height ?? 0), "the toast stack's foot").toBeLessThan(PHONE.height / 2);
    await expectNoSidewaysScroll(page);

    // The panel opens from its « Idées » opener as a bottom sheet, on « Idées », and closes.
    const opener = page
      .getByRole('navigation', { name: i18n.t(PLAN_SELF_KEYS.panel) })
      .getByRole('button', { name: i18n.t(PLAN_SELF_KEYS.tabs.ideas), exact: true });
    await expectThumbSized(opener, 'the « Idées » opener');
    await opener.click();
    const panel = page.getByRole('dialog', { name: i18n.t(PLAN_SELF_KEYS.panel) });
    await expect(panel).toHaveAttribute('data-testid', 'plan-panel-sheet');
    await expectBottomSheet(panel);
    await expect(panel.getByTestId('plan-panel-ideas')).toBeVisible();
    await panel.getByRole('button', { name: i18n.t('chat.close') }).click();
    await expect(page.getByTestId('plan-panel-sheet')).toHaveCount(0);

    // The send bar sits at the foot, above the tab bar, and counts the one change waiting.
    const bar = page.getByTestId('plan-send-bar');
    const status = bar.getByTestId('plan-send-status');
    await expect(status).toHaveAttribute('data-tone', 'waiting');
    await expect(status).toContainText(i18n.t(PLAN_SELF_KEYS.send.waiting.one, { destination: DESTINATION, count: 1 }));
    const send = bar.getByRole('button', { name: i18n.t(PLAN_SELF_KEYS.send.buttonShort, { count: 1 }) });
    await expectThumbSized(send, "the send bar's « Envoyer (1) »");
    // Flush on the tab bar, the button clear of it.
    const tabBarTop = tabBarBox?.y ?? 0;
    const barBox = await bar.boundingBox();
    const sendBox = await send.boundingBox();
    expect(Math.abs((barBox?.y ?? 0) + (barBox?.height ?? 0) - tabBarTop)).toBeLessThan(0.01);
    expect((sendBox?.y ?? PHONE.height) + (sendBox?.height ?? 0)).toBeLessThanOrEqual(tabBarTop);

    // The review opens from it as a bottom sheet; the send goes and says so.
    await send.click();
    const review = page.getByRole('dialog', { name: i18n.t(PLAN_SELF_KEYS.review.title, { destination: DESTINATION }) });
    await expect(review).toHaveAttribute('data-testid', 'plan-review');
    await expectBottomSheet(review);
    await expect(review.getByTestId(`plan-review-row-${date}`)).toBeVisible();
    await review.getByTestId('plan-review-send').click();
    await expect(review.getByTestId('plan-review-sent')).toHaveText(
      i18n.t(PLAN_SELF_KEYS.review.sent.one, { destination: DESTINATION, count: 1 }),
    );
    expect(traffic.sends).toHaveLength(1);
    await review.getByTestId('plan-review-close').click();
    await expect(page.getByTestId('plan-review')).toHaveCount(0);

    // Sent, the bar reads up to date with nothing left to send, and the date's mark is gone.
    await expect(status).toHaveAttribute('data-tone', 'upToDate');
    await expect(status).toContainText(i18n.t(PLAN_SELF_KEYS.send.upToDate));
    await expect(bar.getByTestId('plan-send')).toHaveCount(0);
    await expect(page.getByTestId(`plan-session-mark-${date}-0`)).toHaveCount(0);
    await expectNoSidewaysScroll(page);
  });
});
