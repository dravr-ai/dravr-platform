// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: a passkey is added from an enrolment link with Chrome's virtual authenticator, cancelled on hold, and removed with its own proof
// ABOUTME: Drives the hosted enrol page and Settings → Account against a live server; the emailed link is seeded in its database (carnet#1849)

import { createHash, randomInt, randomUUID } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { test, expect, request as apiRequest, type APIRequestContext, type Page } from '@playwright/test';
import { freshAthlete, retireAthlete, skipOnboarding } from './fresh-athlete';
import { signInThroughUi } from './ui-sign-in';

// Opt-in real-server spec (`bun run test:e2e:real`). It needs a Pierre server
// whose OAuth issuer is on `localhost` (or https): that is what turns passkeys
// on, under the RP ID `localhost` with any port allowed
// (crates/pierre-auth/src/config/passkey.rs). CI's e2e-real server sets
// neither BASE_URL nor OAUTH2_ISSUER_URL, so its issuer is
// http://localhost:8081; a local stack whose .envrc points BASE_URL at a
// tunnel has passkeys bound to the tunnel's host instead, and this spec fails
// on its first ceremony. The server has no mailer there, so the spec writes
// the enrolment link the email would carry straight into the SQLite file
// E2E_REAL_DATABASE_PATH names, hashed as the server hashes it.
const PIERRE_URL = process.env.PIERRE_URL ?? 'http://127.0.0.1:8081';
const FRONTEND_URL = process.env.FRONTEND_URL ?? 'http://localhost:5173';
const DATABASE_PATH = process.env.E2E_REAL_DATABASE_PATH;

/** `password_reset::SELECTOR_LEN` and `VERIFIER_LEN` (pierre-config): the link token's two halves. */
const SELECTOR_LEN = 16;
const VERIFIER_LEN = 32;
const ALPHANUMERIC = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';

/** A passkey as `GET /api/user/passkeys` lists it. */
interface PasskeySummary {
  id: string;
  name: string;
  created_at: string;
  last_used_at: string | null;
  approves_after: string;
}

function randomAlphanumeric(length: number): string {
  let text = '';
  for (let i = 0; i < length; i += 1) {
    text += ALPHANUMERIC[randomInt(ALPHANUMERIC.length)];
  }
  return text;
}

/** A time in the text form the server writes it (`Timestamp::to_rfc3339`), so its text comparisons hold. */
function stored(at: Date): string {
  return at.toISOString().replace('Z', '+00:00');
}

/** Run `work` on the server's database, waiting out the server's own writes on the same file. */
function withDatabase<T>(work: (db: DatabaseSync) => T): T {
  expect(DATABASE_PATH, 'E2E_REAL_DATABASE_PATH names the SQLite file the server under test uses').toBeTruthy();
  const db = new DatabaseSync(DATABASE_PATH as string);
  try {
    db.exec('PRAGMA busy_timeout = 5000');
    return work(db);
  } finally {
    db.close();
  }
}

/**
 * Store an enrolment link for `userId`, valid an hour, as
 * `PasskeyEnrolment::request` stores the one it emails: the selector in
 * clear and the lowercase hex SHA-256 of the verifier. Returns the
 * `<selector>.<verifier>` token the email would carry.
 */
function seedEnrolmentLink(userId: string): string {
  const selector = randomAlphanumeric(SELECTOR_LEN);
  const verifier = randomAlphanumeric(VERIFIER_LEN);
  const now = new Date();
  withDatabase((db) => {
    db.prepare(
      `INSERT INTO passkey_enrolment_links (id, user_id, purpose, selector, token_hash, expires_at, created_at)
       VALUES (?, ?, 'enrol', ?, ?, ?, ?)`,
    ).run(
      randomUUID(),
      userId,
      selector,
      createHash('sha256').update(verifier).digest('hex'),
      stored(new Date(now.getTime() + 3600_000)),
      stored(now),
    );
  });
  return `${selector}.${verifier}`;
}

/** End passkey `id`'s 24-hour hold a minute ago: no request can move a hold, so the fixture writes it. */
function endHold(userId: string, id: string): void {
  const changed = withDatabase((db) =>
    db
      .prepare('UPDATE user_passkeys SET approves_after = ? WHERE id = ? AND user_id = ?')
      .run(stored(new Date(Date.now() - 60_000)), id, userId),
  );
  expect(Number(changed.changes), 'the passkey whose hold is ended is stored').toBe(1);
}

async function listPasskeys(ctx: APIRequestContext, token: string): Promise<PasskeySummary[]> {
  const listed = await ctx.get('/api/user/passkeys', { headers: { Authorization: `Bearer ${token}` } });
  expect(
    listed.status(),
    // Passkeys are on wherever the issuer is https or localhost, mailer or not
    // (ServerContext::passkey_enrolment): a 503 is the server's issuer.
    'the passkey list answers 200 (503: passkeys are off, so BASE_URL or OAUTH2_ISSUER_URL names neither an https nor a localhost issuer)',
  ).toBe(200);
  return ((await listed.json()) as { passkeys: PasskeySummary[] }).passkeys;
}

/** Standard base64 (as CDP writes a credential id) to the unpadded base64url the server names a passkey by. */
function base64Url(standard: string): string {
  return standard.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/**
 * Open the link `token` on the hosted enrol page, name the passkey and add it
 * with the page's virtual authenticator; returns once the page shows it added.
 * The page is opened on the web app's origin, through its /oauth proxy: the
 * RP ID is `localhost`, so a ceremony on a 127.0.0.1 page would be refused by
 * the browser itself.
 */
async function enrolPasskey(page: Page, token: string, name: string): Promise<void> {
  await page.goto(`${FRONTEND_URL}/oauth2/passkey/enrol#token=${encodeURIComponent(token)}`);
  const form = page.locator('form#passkey-enrol');
  await expect(form, 'the link checks and the page offers the form').toBeVisible({ timeout: 15_000 });
  // The script clears the token from the address bar once it has read it.
  await expect.poll(() => new URL(page.url()).hash).toBe('');
  await page.locator('#passkey-name').fill(name);
  await page.locator('#passkey-add').click();
  await expect(page.locator('#passkey-done'), 'the registration finishes').toBeVisible({ timeout: 15_000 });
  await expect(form).toBeHidden();
}

/** Settings → Account, read fresh from the server. */
async function openAccountSettings(page: Page): Promise<void> {
  await page.goto(`${FRONTEND_URL}/#settings/account`);
  await expect(page.getByTestId('passkeys'), 'Settings → Account shows the Passkeys group').toBeVisible({
    timeout: 20_000,
  });
}

/** Confirm the open ConfirmDialog: its confirm button is its last. */
async function confirmDialog(page: Page): Promise<void> {
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button').last().click();
  await expect(dialog).toBeHidden({ timeout: 15_000 });
}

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

    const cdp = await page.context().newCDPSession(page);
    await cdp.send('WebAuthn.enable');
    const { authenticatorId } = await cdp.send('WebAuthn.addVirtualAuthenticator', {
      options: {
        protocol: 'ctap2',
        transport: 'internal',
        hasResidentKey: true,
        hasUserVerification: true,
        isUserVerified: true,
        automaticPresenceSimulation: true,
      },
    });
    const authenticatorCredentials = async (): Promise<string[]> =>
      (await cdp.send('WebAuthn.getCredentials', { authenticatorId })).credentials.map((c) => base64Url(c.credentialId));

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
