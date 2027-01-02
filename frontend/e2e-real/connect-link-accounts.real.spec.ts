// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: a provider connect is finished by the account that started it, with two accounts signed in
// ABOUTME: The other account's browser is refused with nothing spent, and the starter's then completes the same connect

import { randomUUID } from 'node:crypto';
import { test, expect } from '@playwright/test';
import { IntervalsDouble } from './intervals-double';
import { withDatabase } from './passkey-fixture';
import { retireAccounts, signedInAccount, type Account } from './signed-in-browser';

const PROVIDER = 'intervals_icu';

const double = new IntervalsDouble();
const accounts: Account[] = [];

test.beforeAll(async () => {
  await double.start();
});

test.afterAll(async () => {
  await retireAccounts(accounts, 'connect link spec');
  await double.stop();
});

/** How many grants of the provider the account holds. */
function grants(account: Account): number {
  return withDatabase((db) => {
    const row = db
      .prepare('SELECT COUNT(*) AS held FROM user_oauth_tokens WHERE user_id = ? AND provider = ?')
      .get(account.userId, PROVIDER) as unknown as { held: number };
    return Number(row.held);
  });
}

test('only the account that started a provider connect finishes it', async () => {
  test.setTimeout(60_000);
  const starter = await signedInAccount('E2E Connect Starter');
  accounts.push(starter);
  const other = await signedInAccount('E2E Other Account');
  accounts.push(other);

  // The provider's own page is never opened: its address carries the state.
  const started = await starter.browser.get(`/api/oauth/authorize/${PROVIDER}`, { maxRedirects: 0 });
  const providerPage = started.headers()['location'] ?? '';
  expect(started.status(), `start: ${providerPage || (await started.text())}`).toBeGreaterThanOrEqual(300);
  const state = new URL(providerPage).searchParams.get('state') ?? '';
  expect(state, 'the connect carries a state').not.toBe('');

  const code = `e2e-code-${randomUUID()}`;
  const finish = (account: Account) =>
    account.browser.get(`/api/oauth/callback/${PROVIDER}`, { params: { code, state }, maxRedirects: 0 });

  const refused = await finish(other);
  expect(refused.status(), 'the other account is refused').toBe(403);
  const page = await refused.text();
  expect(page, 'the page names no account in full').not.toContain(starter.email);
  expect(double.exchangedCodes, 'the code was not spent').toEqual([]);
  expect([grants(starter), grants(other)], 'nothing was stored').toEqual([0, 0]);

  const finished = await finish(starter);
  const landing = finished.headers()['location'] ?? '';
  expect(finished.status(), `finish: ${landing || (await finished.text())}`).toBeGreaterThanOrEqual(300);
  expect(new URL(landing).searchParams.get('success'), landing).toBe('true');
  expect(double.exchangedCodes, 'the code was exchanged once').toEqual([code]);
  expect([grants(starter), grants(other)], 'the starter alone is connected').toEqual([1, 0]);
});
