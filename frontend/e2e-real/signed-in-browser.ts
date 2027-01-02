// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One fresh athlete signed in on a request context of their own, so a real-backend spec can hold several accounts at once
// ABOUTME: Each context keeps its own cookies: whatever it sends arrives as that one account's browser

import { randomUUID } from 'node:crypto';
import { expect, request as apiRequest, type APIRequestContext } from '@playwright/test';
import { accessToken } from './first-party-sign-in';
import { ADMIN_EMAIL, ADMIN_PASSWORD, freshAthlete, retireAthlete } from './fresh-athlete';
import { PIERRE_URL } from './passkey-fixture';

const PASSWORD = 'E2eAccounts-Pass-2026';

/**
 * The server's origin as a cookie jar must name it. The session cookie is
 * `Secure`, and over plain HTTP a jar returns one to `localhost` only: to
 * `127.0.0.1` the browser would arrive signed out.
 */
function browserOrigin(): string {
  const origin = new URL(PIERRE_URL);
  if (origin.hostname === '127.0.0.1') {
    origin.hostname = 'localhost';
  }
  return origin.origin;
}

/** A signed-in account: its browser, its bearer, and the tenant it owns. */
export interface Account {
  browser: APIRequestContext;
  email: string;
  userId: string;
  tenantId: string;
  bearer: Record<string, string>;
}

/** A fresh athlete whose sign-in is the last one `browser` made, so its cookies are theirs. */
export async function signedInAccount(displayName: string): Promise<Account> {
  const browser = await apiRequest.newContext({ baseURL: browserOrigin() });
  const email = `e2e-accounts-${randomUUID()}@example.com`;
  const { userId, token } = await freshAthlete(browser, email, PASSWORD, displayName);
  // Read with the cookie alone: the account the browser itself is signed in to.
  const session = await browser.get('/api/auth/session');
  expect(session.ok(), `session of ${displayName}: ${session.status()}`).toBeTruthy();
  const { user } = (await session.json()) as { user: { email: string; tenant_id: string } };
  expect(user.email, 'the browser is signed in as this account').toBe(email);
  return { browser, email, userId, tenantId: user.tenant_id, bearer: { Authorization: `Bearer ${token}` } };
}

/** Put `account`'s tenant on `plan`, as an admin does in the console. */
export async function setPlan(admin: APIRequestContext, account: Account, plan: string): Promise<void> {
  const token = await accessToken(admin, ADMIN_EMAIL, ADMIN_PASSWORD);
  const set = await admin.put(`/api/admin/tenants/${account.tenantId}/plan`, {
    headers: { Authorization: `Bearer ${token}` },
    data: { plan },
  });
  expect(set.ok(), `tenant plan: ${set.status()} ${await set.text()}`).toBeTruthy();
}

/** Suspend every account a spec made and close its browser. */
export async function retireAccounts(accounts: Account[], reason: string): Promise<void> {
  const admin = await apiRequest.newContext({ baseURL: PIERRE_URL });
  for (const account of accounts) {
    await retireAthlete(admin, account.userId, account.email, reason);
    await account.browser.dispose();
  }
  await admin.dispose();
}
