// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: a passkey is added from an enrolment link with Chrome's virtual authenticator, cancelled on hold, and removed with its own proof
// ABOUTME: Drives the hosted enrol page and Settings → Account against a live server; the emailed link is seeded in its database (carnet#1849)

import { test, expect, request as apiRequest, type APIRequestContext } from '@playwright/test';
import { freshAthlete, retireAthlete, skipOnboarding } from './fresh-athlete';
import { signInThroughUi } from './ui-sign-in';
import {
  addVirtualAuthenticator,
  confirmDialog,
  endHold,
  enrolPasskey,
  FRONTEND_URL,
  listPasskeys,
  openAccountSettings,
  PIERRE_URL,
  seedEnrolmentLink,
  type PasskeySummary,
} from './passkey-fixture';

// Opt-in real-server spec (`bun run test:e2e:real`); what the server under
// test must offer (a localhost or https issuer, E2E_REAL_DATABASE_PATH) is
// said in ./passkey-fixture.ts.

test.describe('passkeys — real backend, virtual authenticator', () => {
  let ctx: APIRequestContext;
  let userId: string;
  let bearer: string;
  const email = `e2e-passkeys-${Date.now()}@example.com`;
  const password = 'PasskeysPassw0rd!';

  test.beforeAll(async () => {
    expect(new URL(FRONTEND_URL).hostname, 'passkeys run under the RP ID localhost').toBe('localhost');
    ctx = await apiRequest.newContext({ baseURL: PIERRE_URL });
    ({ userId, token: bearer } = await freshAthlete(ctx, email, password, 'Passkeys E2E'));
    await skipOnboarding(ctx, bearer);
    // Settings is reached past the connect step, which skipOnboarding leaves
    // for the specs that drive it: this athlete connects nothing.
    const skipped = await ctx.put('/api/me/onboarding/steps/connect_provider', {
      headers: { Authorization: `Bearer ${bearer}` },
      data: { status: 'skipped' },
    });
    expect(skipped.ok(), `onboarding step connect_provider: ${skipped.status()}`).toBeTruthy();
  });

  test.afterAll(async () => {
    await retireAthlete(ctx, userId, email, 'passkeys');
    await ctx?.dispose();
  });

  test('a link adds a passkey on hold, Settings cancels it, and one past its hold is removed with its own proof', async ({
    page,
  }) => {
    // One page and one authenticator for the whole flow: the virtual
    // authenticator belongs to this page, and the removal's proof is answered
    // by the credential it created at enrolment.
    test.setTimeout(150_000);
    expect(await listPasskeys(ctx, bearer)).toEqual([]);

    const { credentials: authenticatorCredentials } = await addVirtualAuthenticator(page);

    await page.addInitScript(() => window.localStorage.setItem('pierre_app_language', 'en'));
    await signInThroughUi(page, FRONTEND_URL, email, password);
    // Back on the app is not yet signed in: the app finishes its code exchange
    // and stores the session before it shows Settings, and leaving the page
    // sooner drops that session.
    await page
      .getByRole('button', { name: 'Settings', exact: true })
      .first()
      .waitFor({ state: 'visible', timeout: 15_000 });

    let held: PasskeySummary | undefined;
    await test.step('the link opens the hosted page, and the passkey is added on its 24 h hold', async () => {
      const token = seedEnrolmentLink(userId);
      const addedAt = Date.now();
      await enrolPasskey(page, token, 'E2E laptop');

      const passkeys = await listPasskeys(ctx, bearer);
      expect(passkeys.map((p) => p.name)).toEqual(['E2E laptop']);
      held = passkeys[0];
      expect(held.last_used_at).toBeNull();
      const holdEnds = Date.parse(held.approves_after) - addedAt;
      expect(holdEnds, 'the hold is 24 h from the registration').toBeGreaterThan(23.9 * 3600_000);
      expect(holdEnds).toBeLessThan(24.1 * 3600_000);
      // The passkey the server stored is the credential this authenticator made.
      expect(await authenticatorCredentials()).toEqual([held.id]);

      // The link is spent: opened again, the page says so instead of the form.
      await page.goto('about:blank');
      await page.goto(`${FRONTEND_URL}/oauth2/passkey/enrol#token=${encodeURIComponent(token)}`);
      await expect(page.locator('#passkey-invalid')).toBeVisible({ timeout: 15_000 });
      await expect(page.locator('form#passkey-enrol')).toBeHidden();
    });

    await test.step('Settings lists it on hold with Cancel, and cancelling it removes it', async () => {
      const passkey = held as PasskeySummary;
      await openAccountSettings(page);
      const row = page.getByTestId(`passkey-${passkey.id}`);
      await expect(row).toBeVisible();
      await expect(row).toHaveAttribute('data-held', 'true');
      await expect(row).toContainText('E2E laptop');
      await expect(page.getByTestId(`passkey-hold-${passkey.id}`)).toBeVisible();
      await expect(page.getByTestId(`passkey-remove-${passkey.id}`)).toHaveCount(0);

      await page.getByTestId(`passkey-cancel-${passkey.id}`).click();
      await confirmDialog(page);
      await expect(row).toHaveCount(0, { timeout: 15_000 });
      expect(await listPasskeys(ctx, bearer)).toEqual([]);
    });

    await test.step('a passkey past its hold is removed through the dialog, proved by itself', async () => {
      const token = seedEnrolmentLink(userId);
      await enrolPasskey(page, token, 'E2E phone');
      const passkeys = await listPasskeys(ctx, bearer);
      expect(passkeys.map((p) => p.name)).toEqual(['E2E phone']);
      const active = passkeys[0];
      expect(await authenticatorCredentials()).toContain(active.id);
      endHold(userId, active.id);

      await openAccountSettings(page);
      const row = page.getByTestId(`passkey-${active.id}`);
      await expect(row).toHaveAttribute('data-held', 'false', { timeout: 15_000 });
      await expect(page.getByTestId(`passkey-cancel-${active.id}`)).toHaveCount(0);
      const remove = page.getByTestId(`passkey-remove-${active.id}`);
      await expect(remove).toBeEnabled();

      // The removal asks for an assertion by a passkey past its hold, bound
      // to this removal (PasskeyEnrolment::start_removal); the only such
      // passkey is this one, and the virtual authenticator answers for it.
      await remove.click();
      await confirmDialog(page);
      await expect(row).toHaveCount(0, { timeout: 15_000 });
      expect(await listPasskeys(ctx, bearer)).toEqual([]);
    });
  });
});
