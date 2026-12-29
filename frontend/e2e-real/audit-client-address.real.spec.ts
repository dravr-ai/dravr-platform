// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: an admin write's audit row names the client address the trusted proxy chain reports
// ABOUTME: Also covers a direct request, whose row names the connection's own address

import { randomUUID } from 'node:crypto';
import { test, expect, request as apiRequest, type APIRequestContext } from '@playwright/test';
import { accessToken } from './first-party-sign-in';
import { ADMIN_EMAIL, ADMIN_PASSWORD } from './fresh-athlete';
import { PIERRE_URL, withDatabase } from './passkey-fixture';
import { retireAccounts, signedInAccount, type Account } from './signed-in-browser';

// The runner reaches the server over loopback, which the server trusts as a
// proxy, so this spec covers the two chains a proxy or a local caller
// produces. A peer that is no trusted proxy needs a public address: the server
// suite covers it (crates/pierre-server/tests/it, admin audit).

/** The address the nearest proxy appends, and one further left in the list. */
const REPORTED_BY_PROXY = '203.0.113.9';
const FURTHER_LEFT = '192.0.2.66';

let admin: APIRequestContext;
const accounts: Account[] = [];

test.beforeAll(async () => {
  admin = await apiRequest.newContext({ baseURL: PIERRE_URL });
});

test.afterAll(async () => {
  await admin?.dispose();
  await retireAccounts(accounts, 'audit address spec');
});

/** Suspend a fresh account with `headers`, and return the address the write's audit row holds. */
async function auditedAddress(headers: Record<string, string>): Promise<string | null> {
  const account = await signedInAccount('E2E Audit Subject');
  accounts.push(account);
  const token = await accessToken(admin, ADMIN_EMAIL, ADMIN_PASSWORD);
  // The row keeps the caller's User-Agent, which singles this write out.
  const agent = `e2e-audit-${randomUUID()}`;
  const written = await admin.post(`/api/admin/suspend-user/${account.userId}`, {
    headers: { ...headers, Authorization: `Bearer ${token}`, 'User-Agent': agent },
    data: { reason: 'e2e audit address' },
  });
  expect(written.ok(), `suspend: ${written.status()} ${await written.text()}`).toBeTruthy();

  const rows = () =>
    withDatabase(
      (db) =>
        db.prepare('SELECT ip_address FROM audit_events WHERE user_agent = ?').all(agent) as unknown as {
          ip_address: string | null;
        }[],
    );
  await expect.poll(() => rows().length, { message: 'the write left one audit row' }).toBe(1);
  return rows()[0].ip_address;
}

test('an admin write records the address its nearest proxy reported', async () => {
  const address = await auditedAddress({ 'X-Forwarded-For': `${FURTHER_LEFT}, ${REPORTED_BY_PROXY}` });
  expect(address).toBe(REPORTED_BY_PROXY);
});

test('an admin write with no proxy records the address it connected from', async () => {
  expect(await auditedAddress({})).toBe('127.0.0.1');
});
