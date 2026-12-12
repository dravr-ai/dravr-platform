// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The passkey fixture real-backend specs share — the server's SQLite file, an enrolment link seeded as the email would carry it, a hold ended, a passkey enrolled
// ABOUTME: With Chrome's virtual authenticator on the page, so a ceremony runs end to end against a live server (carnet#1849, carnet#1833)

import { createHash, randomInt, randomUUID } from 'node:crypto';
import { DatabaseSync } from 'node:sqlite';
import { expect, type APIRequestContext, type CDPSession, type Page } from '@playwright/test';

// For the opt-in real-server specs (`bun run test:e2e:real`). They need a Pierre
// server whose OAuth issuer is on `localhost` (or https): that is what turns passkeys
// on, under the RP ID `localhost` with any port allowed
// (crates/pierre-auth/src/config/passkey.rs). CI's e2e-real server sets
// neither BASE_URL nor OAUTH2_ISSUER_URL, so its issuer is
// http://localhost:8081; a local stack whose .envrc points BASE_URL at a
// tunnel has passkeys bound to the tunnel's host instead, and a spec fails
// on its first ceremony. The server has no mailer there, so the fixture writes
// the enrolment link the email would carry straight into the SQLite file
// E2E_REAL_DATABASE_PATH names, hashed as the server hashes it.
export const PIERRE_URL = process.env.PIERRE_URL ?? 'http://127.0.0.1:8081';
export const FRONTEND_URL = process.env.FRONTEND_URL ?? 'http://localhost:5173';
export const DATABASE_PATH = process.env.E2E_REAL_DATABASE_PATH;

/** `password_reset::SELECTOR_LEN` and `VERIFIER_LEN` (pierre-config): the link token's two halves. */
const SELECTOR_LEN = 16;
const VERIFIER_LEN = 32;
const ALPHANUMERIC = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';

/** A passkey as `GET /api/user/passkeys` lists it. */
export interface PasskeySummary {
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
export function stored(at: Date): string {
  return at.toISOString().replace('Z', '+00:00');
}

/** Run `work` on the server's database, waiting out the server's own writes on the same file. */
export function withDatabase<T>(work: (db: DatabaseSync) => T): T {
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
export function seedEnrolmentLink(userId: string): string {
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
export function endHold(userId: string, id: string): void {
  const changed = withDatabase((db) =>
    db
      .prepare('UPDATE user_passkeys SET approves_after = ? WHERE id = ? AND user_id = ?')
      .run(stored(new Date(Date.now() - 60_000)), id, userId),
  );
  expect(Number(changed.changes), 'the passkey whose hold is ended is stored').toBe(1);
}

export async function listPasskeys(ctx: APIRequestContext, token: string): Promise<PasskeySummary[]> {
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
export function base64Url(standard: string): string {
  return standard.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/**
 * Open the link `token` on the hosted enrol page, name the passkey and add it
 * with the page's virtual authenticator; returns once the page shows it added.
 * The page is opened on the web app's origin, through its /oauth proxy: the
 * RP ID is `localhost`, so a ceremony on a 127.0.0.1 page would be refused by
 * the browser itself.
 */
export async function enrolPasskey(page: Page, token: string, name: string): Promise<void> {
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
export async function openAccountSettings(page: Page): Promise<void> {
  await page.goto(`${FRONTEND_URL}/#settings/account`);
  await expect(page.getByTestId('passkeys'), 'Settings → Account shows the Passkeys group').toBeVisible({
    timeout: 20_000,
  });
}

/** Confirm the open ConfirmDialog: its confirm button is its last. */
export async function confirmDialog(page: Page): Promise<void> {
  const dialog = page.getByRole('dialog');
  await expect(dialog).toBeVisible();
  await dialog.getByRole('button').last().click();
  await expect(dialog).toBeHidden({ timeout: 15_000 });
}

/**
 * Put a virtual platform authenticator on `page`, verifying the athlete and
 * answering every prompt at once, and return the session and its id with a
 * reader of the credential ids it holds (base64url, as the server names them).
 */
export async function addVirtualAuthenticator(
  page: Page,
): Promise<{ cdp: CDPSession; authenticatorId: string; credentials: () => Promise<string[]> }> {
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
  const credentials = async (): Promise<string[]> =>
    (await cdp.send('WebAuthn.getCredentials', { authenticatorId })).credentials.map((c) => base64Url(c.credentialId));
  return { cdp, authenticatorId, credentials };
}
