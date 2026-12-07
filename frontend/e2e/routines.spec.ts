// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Routines section in Settings against a mocked server — the list, pause, the limit's refusal, an edit, a delete, and the empty state (carnet#1793)
// ABOUTME: Selects on test ids and roles, never on a sentence, so it holds in every locale

import { test, expect, type Page } from '@playwright/test';
import { setupDashboardMocks, loginToDashboard } from './test-helpers';
import { builtInRoutines, coachRoutines, mockRoutines, nudgeRoutines, populatedRoutines } from './routines-mocks';

async function openRoutines(page: Page) {
  await loginToDashboard(page);
  await page.evaluate(() => {
    window.location.hash = 'settings/notifications';
  });
  await expect(page.getByTestId('routines-settings')).toBeVisible({ timeout: 15000 });
}

test.describe('Routines in Settings', () => {
  test.beforeEach(async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user' });
  });

  test('lists the built-ins and the user-built routines, with the count against the limit', async ({ page }) => {
    await mockRoutines(page, populatedRoutines());
    await openRoutines(page);
    await expect(page.getByTestId('check-in-settings')).toBeVisible();
    await expect(page.getByTestId('routine-r-brief')).toBeVisible();
    await expect(page.getByTestId('routine-r-week')).toHaveAttribute('data-state', 'active');
    await expect(page.getByTestId('routine-r-long-ride')).toHaveAttribute('data-state', 'paused');
    await expect(page.getByTestId('routines-active-count')).toBeVisible();
    await expect(page.getByTestId('routines-empty')).toHaveCount(0);
    // The check-in is its own row, drawn once.
    await expect(page.getByTestId('routine-r-check-in')).toHaveCount(0);
    await expect(page.getByTestId('check-in-settings-select')).toHaveValue('three_per_week');
  });

  test('pauses a routine from its switch', async ({ page }) => {
    const calls = await mockRoutines(page, populatedRoutines());
    await openRoutines(page);
    await page.getByTestId('routine-toggle-r-week').click();
    await expect(page.getByTestId('routine-r-week')).toHaveAttribute('data-state', 'paused');
    expect(calls.patched).toEqual([{ id: 'r-week', body: { paused: true } }]);
  });

  test('explains the refusal when a resume would pass the limit', async ({ page }) => {
    const three = populatedRoutines().filter((routine) => routine.kind === 'custom');
    const extra = [1, 2].map((n) => ({ ...three[0], id: `r-extra-${n}`, title: `Extra ${n}`, asks: false }));
    await mockRoutines(page, [...three, ...extra]);
    await openRoutines(page);
    await page.getByTestId('routine-toggle-r-long-ride').click();
    await expect(page.getByTestId('routine-limit-r-long-ride')).toBeVisible();
    await expect(page.getByTestId('routine-r-long-ride')).toHaveAttribute('data-state', 'paused');
    await expect(page.getByTestId('routine-toggle-r-long-ride')).toHaveAttribute('aria-checked', 'false');
  });

  test('edits a routine’s days and hour in one change', async ({ page }) => {
    const calls = await mockRoutines(page, populatedRoutines());
    await openRoutines(page);
    await page.getByTestId('routine-edit-r-week').click();
    const sheet = page.getByTestId('routine-editor');
    await expect(sheet).toBeVisible();
    await expect(sheet.getByTestId('routine-editor-save')).toBeDisabled();
    await sheet.getByTestId('routine-editor-day-sat').click();
    await sheet.getByTestId('routine-editor-hour').selectOption('19');
    await sheet.getByTestId('routine-editor-save').click();
    await expect(sheet).toHaveCount(0);
    expect(calls.patched).toEqual([{ id: 'r-week', body: { days: ['sat', 'sun'], hour: 19 } }]);
  });

  test('lists a routine that runs after an activity by its activities, and edits its sport and shortest time', async ({ page }) => {
    const calls = await mockRoutines(page, populatedRoutines());
    await openRoutines(page);
    await expect(page.getByTestId('routine-schedule-r-run-pace')).toHaveAttribute('data-trigger', 'activity');
    await expect(page.getByTestId('routine-schedule-r-week')).toHaveAttribute('data-trigger', 'schedule');
    await page.getByTestId('routine-edit-r-run-pace').click();
    const sheet = page.getByTestId('routine-editor');
    await expect(sheet).toBeVisible();
    // A routine that runs after an activity has no day and no hour to pick.
    await expect(sheet.getByTestId('routine-editor-hour')).toHaveCount(0);
    await expect(sheet.getByTestId('routine-editor-day-mon')).toHaveCount(0);
    await expect(sheet.getByTestId('routine-editor-sport')).toHaveValue('running');
    await sheet.getByTestId('routine-editor-sport').selectOption('cycling');
    await sheet.getByTestId('routine-editor-min-minutes').fill('5');
    await sheet.getByTestId('routine-editor-save').click();
    await expect(sheet.getByTestId('routine-editor-min-minutes')).toHaveAttribute('aria-invalid', 'true');
    expect(calls.patched).toEqual([]);
    await sheet.getByTestId('routine-editor-min-minutes').fill('90');
    await sheet.getByTestId('routine-editor-save').click();
    await expect(sheet).toHaveCount(0);
    expect(calls.patched).toEqual([{ id: 'r-run-pace', body: { event: { sport: 'cycling', min_minutes: 90 } } }]);
  });

  test('offers a built-in no delete, and deletes a user-built routine once confirmed', async ({ page }) => {
    const calls = await mockRoutines(page, populatedRoutines());
    await openRoutines(page);
    await page.getByTestId('routine-edit-r-brief').click();
    await expect(page.getByTestId('routine-editor-built-in')).toBeVisible();
    await expect(page.getByTestId('routine-editor-delete')).toHaveCount(0);
    await page.getByTestId('routine-editor-cancel').click();

    await page.getByTestId('routine-edit-r-long-ride').click();
    await page.getByTestId('routine-editor-delete').click();
    expect(calls.deleted).toEqual([]);
    // The confirmation's one destructive button, whatever it is called in the reader's language.
    await page.locator('.btn-danger').click();
    await expect(page.getByTestId('routine-r-long-ride')).toHaveCount(0);
    expect(calls.deleted).toEqual(['r-long-ride']);
  });

  test('says who a coach’s routine is about, and never offers to change it', async ({ page }) => {
    const calls = await mockRoutines(page, coachRoutines());
    await openRoutines(page);
    await expect(page.getByTestId('routine-who-r-alex')).toHaveAttribute('data-scope', 'athlete');
    await expect(page.getByTestId('routine-who-r-alex')).toContainText('Alex Tremblay');
    await expect(page.getByTestId('routine-who-r-roster')).toHaveAttribute('data-scope', 'roster');
    // An athlete off the roster is not named, and the row says nothing of why.
    await expect(page.getByTestId('routine-who-r-former')).toBeVisible();
    await expect(page.getByTestId('routine-who-r-former')).not.toContainText('Alex');
    // The brief's scope is the roster too, and it says nothing of it: it is not a routine the coach built.
    await expect(page.getByTestId('routine-who-r-brief')).toHaveCount(0);

    await page.getByTestId('routine-edit-r-alex').click();
    const sheet = page.getByTestId('routine-editor');
    await expect(sheet.getByTestId('routine-editor-about')).toContainText('Alex Tremblay');
    // Who it is about is words, not a field: nothing in the sheet edits it.
    await expect(sheet.getByTestId('routine-editor-about').locator('input, select, textarea, button')).toHaveCount(0);
    await sheet.getByTestId('routine-editor-hour').selectOption('8');
    await sheet.getByTestId('routine-editor-save').click();
    await expect(sheet).toHaveCount(0);
    expect(calls.patched).toEqual([{ id: 'r-alex', body: { hour: 8 } }]);
  });

  test('tells a coach with no routine of their own that one can be about their athletes', async ({ page }) => {
    await mockRoutines(page, coachRoutines().filter((routine) => routine.kind !== 'custom'));
    await openRoutines(page);
    await expect(page.getByTestId('routines-empty-coach')).toBeVisible();
  });

  test('pauses the unusual-break routine, which then offers no way back but the agent, and deletes it once confirmed', async ({ page }) => {
    const calls = await mockRoutines(page, nudgeRoutines(), 'three_per_week', true);
    await openRoutines(page);
    await expect(page.getByTestId('routine-r-nudge')).toHaveAttribute('data-kind', 'baseline_nudge');
    await expect(page.getByTestId('routine-r-nudge')).toHaveAttribute('data-state', 'active');
    await expect(page.getByTestId('routine-consent-note-r-nudge')).toHaveCount(0);
    // An athlete who has one is not pointed to it.
    await expect(page.getByTestId('routines-baseline-pointer')).toHaveCount(0);

    // Its hour moves while it is on.
    await page.getByTestId('routine-edit-r-nudge').click();
    const sheet = page.getByTestId('routine-editor');
    await expect(sheet.getByTestId('routine-editor-day-mon')).toHaveCount(0);
    await expect(sheet.getByTestId('routine-editor-instruction')).toHaveCount(0);
    await sheet.getByTestId('routine-editor-hour').selectOption('7');
    await sheet.getByTestId('routine-editor-save').click();
    await expect(sheet).toHaveCount(0);

    // Pausing withdraws: the row says so and has no switch to resume with.
    await page.getByTestId('routine-toggle-r-nudge').click();
    await expect(page.getByTestId('routine-r-nudge')).toHaveAttribute('data-state', 'paused');
    await expect(page.getByTestId('routine-consent-note-r-nudge')).toBeVisible();
    await expect(page.getByTestId('routine-toggle-r-nudge')).toHaveCount(0);
    expect(calls.patched).toEqual([
      { id: 'r-nudge', body: { hour: 7 } },
      { id: 'r-nudge', body: { paused: true } },
    ]);

    // Paused, it can still be deleted, and then one is on offer again.
    await page.getByTestId('routine-edit-r-nudge').click();
    await expect(sheet.getByTestId('routine-editor-hour')).toHaveCount(0);
    await sheet.getByTestId('routine-editor-delete').click();
    expect(calls.deleted).toEqual([]);
    await page.locator('.btn-danger').click();
    await expect(page.getByTestId('routine-r-nudge')).toHaveCount(0);
    expect(calls.deleted).toEqual(['r-nudge']);
    await expect(page.getByTestId('routines-baseline-pointer')).toBeVisible();
  });

  test('says the unusual-break routine is on hold while its owner shares with a human coach', async ({ page }) => {
    await mockRoutines(page, nudgeRoutines({ standing_by: true }));
    await openRoutines(page);
    await expect(page.getByTestId('routine-consent-note-r-nudge')).toHaveAttribute('data-standing-by', 'true');
    // On hold is not off: it is still theirs to pause.
    await expect(page.getByTestId('routine-toggle-r-nudge')).toBeEnabled();
  });

  test('points a self-coached athlete without one to their agent, with nothing to press', async ({ page }) => {
    await mockRoutines(page, builtInRoutines(), 'three_per_week', true);
    await openRoutines(page);
    const pointer = page.getByTestId('routines-baseline-pointer');
    await expect(pointer).toBeVisible();
    await expect(pointer.locator('button, input, [role="switch"]')).toHaveCount(0);
  });

  test('tells a user with no routine of their own that one is made in chat', async ({ page }) => {
    await mockRoutines(page, builtInRoutines());
    await openRoutines(page);
    // Someone a human coach reads is not pointed to the unusual-break routine.
    await expect(page.getByTestId('routines-baseline-pointer')).toHaveCount(0);
    await expect(page.getByTestId('routines-empty-coach')).toHaveCount(0);
    await expect(page.getByTestId('routines-empty')).toBeVisible();
    await expect(page.getByTestId('routines-empty-link')).toHaveAttribute('href', '#home');
    await expect(page.getByTestId('routines-active-count')).toHaveCount(0);
  });

  test('chooses which workouts get a reaction, key sessions until chosen (carnet#2022)', async ({ page }) => {
    await mockRoutines(page, builtInRoutines());
    await openRoutines(page);
    const select = page.getByTestId('reactions-settings-select');
    await expect(select).toHaveValue('key');
    await select.selectOption('every');
    await expect(select).toHaveValue('every');
    await expect(page.getByTestId('routine-state-reactions')).toHaveAttribute('data-on', 'true');
  });
});
