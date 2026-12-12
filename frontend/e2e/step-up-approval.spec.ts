// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: An app's refused ask approved in Settings → Account → Connected apps: reviewed in the server's wording, one stream unticked, a passkey answers
// ABOUTME: Pins the body the approval posts and the decline; navigator.credentials.get is stubbed, the routes are mocked (carnet#1833)

import { test, expect, type Page, type Route } from '@playwright/test';
import { setupDashboardMocks, loginToDashboard } from './test-helpers';

function json(route: Route, status: number, body: unknown): Promise<void> {
  return route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
}

const READ_ASK = {
  id: 'ask-read',
  client_id: 'client-claude',
  client_name: 'Claude & friends',
  client_host: 'claude.ai',
  kind: 'one_off_read',
  streams: ['labs.summary', 'body.summary'],
  tool_name: 'get_health_records',
  expires_at: '2999-01-01T00:15:00Z',
};

const WRITE_ASK = {
  id: 'ask-write',
  client_id: 'client-recovery',
  client_name: 'Recovery app',
  client_host: null,
  kind: 'agent_write',
  streams: ['health.vault.recovery.daily.summary'],
  tool_name: 'propose_health_records',
  expires_at: '2999-01-01T00:15:00Z',
};

/** The wording the server serves: plain sentences, markup in them included, shown as typed. */
const READ_OPTIONS = {
  ceremony_id: 'ceremony-read',
  options: { publicKey: { challenge: 'AAEC', allowCredentials: [{ id: '-_8', type: 'public-key' }], userVerification: 'required' } },
  lines: ['Claude & friends asks to read your lab results once.', 'You can revoke this at any time.'],
  streams: ['labs.summary', 'body.summary'],
  allow_label: 'Allow once',
  deny_label: 'Do not allow',
};

const WRITE_OPTIONS = {
  ...READ_OPTIONS,
  ceremony_id: 'ceremony-write',
  lines: ['Recovery app asks to propose recovery records for you to review.'],
  streams: ['health.vault.recovery.daily.summary'],
  allow_label: 'Allow',
  deny_label: 'Deny',
};

/** One passkey past its hold, so the review is offered without a hint. */
const ACTIVE_PASSKEY = {
  id: '-_8',
  name: 'MacBook',
  created_at: '2026-11-01T10:00:00Z',
  last_used_at: null,
  approves_after: '2020-01-01T00:00:00Z',
};

/**
 * A browser whose passkey prompt answers at once with a fixed assertion, as a
 * platform authenticator would after the athlete confirms. The real ceremony
 * runs in e2e-real/step-up-approval.real.spec.ts.
 */
async function stubPasskeyPrompt(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const bytes = (...values: number[]) => new Uint8Array(values).buffer;
    const credential = {
      id: 'cred-a',
      rawId: bytes(251, 255),
      type: 'public-key',
      response: {
        authenticatorData: bytes(1, 2, 3),
        clientDataJSON: bytes(123, 125),
        signature: bytes(4, 5),
        userHandle: null,
      },
      getClientExtensionResults: () => ({}),
    };
    Object.defineProperty(navigator, 'credentials', {
      value: { get: async () => credential },
      configurable: true,
    });
  });
}

/** Signs in and opens Settings → Account, where Connected apps lives. */
async function openAccount(page: Page): Promise<void> {
  await loginToDashboard(page);
  await page.getByRole('button', { name: 'Settings', exact: true }).first().click();
  await page.getByTestId('settings-menu-account').click();
  await expect(page.getByTestId('account-section-connected-mcp-apps')).toBeVisible();
}

test.describe('Step-up approval in Connected apps', () => {
  test('a read is approved with one stream unticked, a write is declined', async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user' });
    await stubPasskeyPrompt(page);
    let asks: Array<typeof READ_ASK | typeof WRITE_ASK> = [READ_ASK, WRITE_ASK];
    const approvals: unknown[] = [];
    const declines: string[] = [];
    // Registered after the dashboard mocks, so these win.
    await page.route('**/api/user/passkeys', (route) => json(route, 200, { passkeys: [ACTIVE_PASSKEY] }));
    await page.route('**/api/me/oauth-grants', (route) => json(route, 200, { grants: [] }));
    await page.route('**/api/me/step-ups', (route) => json(route, 200, { step_ups: asks }));
    await page.route('**/api/me/step-ups/*/approval/options', (route) =>
      json(route, 200, route.request().url().includes('/ask-read/') ? READ_OPTIONS : WRITE_OPTIONS),
    );
    await page.route('**/api/me/step-ups/*/approval', (route) => {
      approvals.push(route.request().postDataJSON());
      asks = asks.filter((ask) => !route.request().url().includes(`/${ask.id}/`));
      return json(route, 200, { status: 'approved' });
    });
    await page.route('**/api/me/step-ups/*/decline', (route) => {
      const id = route.request().url().split('/').slice(-2)[0];
      declines.push(id);
      asks = asks.filter((ask) => ask.id !== id);
      return route.fulfill({ status: 204 });
    });

    await openAccount(page);
    const section = page.getByTestId('step-ups');
    await expect(section).toBeVisible();
    // The asks sit above the connected apps.
    const above = await page.evaluate(() => {
      const asksNode = document.querySelector('[data-testid="step-ups"]');
      const pane = document.querySelector('[data-testid="account-section-connected-mcp-apps"]');
      return !!asksNode && !!pane && pane.firstElementChild === asksNode;
    });
    expect(above).toBe(true);
    const read = page.getByTestId('step-up-ask-read');
    await expect(read).toContainText('Claude & friends');
    await expect(read).toContainText('claude.ai');
    await expect(page.getByTestId('step-ups-passkey')).toHaveCount(0);

    await page.getByTestId('step-up-review-ask-read').click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();
    const lines = dialog.getByTestId('step-up-line');
    await expect(lines).toHaveText(READ_OPTIONS.lines);
    await expect(lines.first().locator('b')).toHaveCount(0);
    await expect(dialog.getByTestId('step-up-allow')).toHaveText('Allow once');
    await expect(dialog.getByTestId('step-up-deny')).toHaveText('Do not allow');
    await dialog.getByTestId('step-up-stream-body.summary').uncheck();
    await dialog.getByTestId('step-up-allow').click();

    await expect.poll(() => approvals).toEqual([
      {
        ceremony_id: 'ceremony-read',
        response: {
          id: 'cred-a',
          rawId: '-_8',
          type: 'public-key',
          response: { authenticatorData: 'AQID', clientDataJSON: 'e30', signature: 'BAU', userHandle: null },
          extensions: {},
        },
        streams: ['labs.summary'],
      },
    ]);
    await expect(dialog).toBeHidden();
    await expect(read).toHaveCount(0);

    await page.getByTestId('step-up-review-ask-write').click();
    await expect(dialog).toBeVisible();
    await expect(dialog.getByTestId('step-up-line')).toHaveText(WRITE_OPTIONS.lines);
    await expect(dialog.getByTestId('step-up-streams')).toHaveCount(0);
    await dialog.getByTestId('step-up-deny').click();
    await expect.poll(() => declines).toEqual(['ask-write']);
    // Nothing waits any more: the section leaves.
    await expect(section).toHaveCount(0);
    expect(approvals).toHaveLength(1);
  });

  test('renders nothing when the server has no asks route', async ({ page }) => {
    await setupDashboardMocks(page, { role: 'user' });
    await page.route('**/api/me/oauth-grants', (route) => json(route, 200, { grants: [] }));
    await page.route('**/api/me/step-ups', (route) => json(route, 503, { message: 'Passkeys are not available on this server' }));
    await openAccount(page);
    await expect(page.getByTestId('step-ups')).toHaveCount(0);
  });
});
