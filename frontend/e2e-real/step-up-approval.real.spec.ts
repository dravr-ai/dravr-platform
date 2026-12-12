// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend E2E: an app's refused one-off read is approved in Settings → Account → Connected apps with a passkey on Chrome's virtual authenticator
// ABOUTME: The parent grant, its Host Profile claim and the ask are seeded in the server's database; the child grant is read back from /api/me/oauth-grants (carnet#1833)

import { randomUUID } from 'node:crypto';
import { test, expect, request as apiRequest, type APIRequestContext } from '@playwright/test';
import { freshAthlete, retireAthlete, skipOnboarding } from './fresh-athlete';
import { signInThroughUi } from './ui-sign-in';
import {
  addVirtualAuthenticator,
  endHold,
  enrolPasskey,
  FRONTEND_URL,
  listPasskeys,
  openAccountSettings,
  PIERRE_URL,
  seedEnrolmentLink,
  stored,
  withDatabase,
} from './passkey-fixture';

// Opt-in real-server spec (`bun run test:e2e:real`); what the server under
// test must offer (a localhost or https issuer, E2E_REAL_DATABASE_PATH) is
// said in ./passkey-fixture.ts. The refusal that records an ask is covered by
// the server suite (crates/pierre-server/tests/it/app_step_up_approval_test.rs);
// this spec seeds the ask as that refusal stores it and drives the web half.

/** The stream the app was refused: the athlete's lab results. */
const STREAM = 'labs.summary';

/** A connected app as `GET /api/me/oauth-grants` lists it, as far as this spec reads it. */
interface ConnectedApp {
  id: string;
  client_id: string;
  step_up: { id: string; streams?: string[]; host_profile_basis?: string } | null;
}

/** Register an outside app by dynamic client registration, as an MCP host does; returns its client id. */
async function registerApp(ctx: APIRequestContext): Promise<string> {
  const registered = await ctx.post('/oauth2/register', {
    data: { client_name: 'E2E Step-up host', redirect_uris: ['http://127.0.0.1:9/callback'] },
  });
  expect(registered.ok(), `client registration: ${registered.status()}`).toBeTruthy();
  return ((await registered.json()) as { client_id: string }).client_id;
}

/** The resource the server's MCP tokens are for: a detailed grant reads from it. */
async function mcpResource(ctx: APIRequestContext): Promise<string> {
  const metadata = await ctx.get('/.well-known/oauth-protected-resource');
  expect(metadata.ok(), `protected resource metadata: ${metadata.status()}`).toBeTruthy();
  return ((await metadata.json()) as { resource: string }).resource;
}

/** The athlete's tenant, as their session names it. */
async function tenantOf(ctx: APIRequestContext, token: string): Promise<string> {
  const session = await ctx.get('/api/auth/session', { headers: { Authorization: `Bearer ${token}` } });
  expect(session.ok(), `session: ${session.status()}`).toBeTruthy();
  return ((await session.json()) as { user: { tenant_id: string } }).user.tenant_id;
}

/**
 * A training-coach grant of `clientId` on `resource`, approved now, as the
 * resolved RFC 9396 document a consent stores it (pierre-auth
 * `authorization_details/resolved.rs`): the parent a one-off read is asked under.
 */
function parentDetails(resource: string, approvedAt: Date): string {
  const since = new Date(approvedAt.getTime() - 90 * 86_400_000);
  since.setUTCHours(0, 0, 0, 0);
  return JSON.stringify([
    {
      type: 'https://pdpp.dev/data-access',
      source: { id: resource },
      selection_preset: 'training_coach',
      access_mode: 'continuous',
      window: { days: 90, since: since.toISOString() },
    },
    {
      type: 'https://dravr.ai/pdpp/health-profile/v0/health-constraints',
      applies_to: 0,
      critical: true,
      max_tier: 'T1',
      representation: 'summary',
      lifetime: 'P90D',
      budgets: { requests_per_hour: 30 },
    },
  ]);
}

/**
 * Store what a refused `/mcp` read leaves behind: the app's live parent grant
 * with its details, the T2 Host Profile claim the app sent with the refused
 * call, and the ask itself. Returns the parent grant's id and the ask's.
 */
function seedRefusedRead(
  userId: string,
  tenantId: string,
  clientId: string,
  resource: string,
): { parentId: string; askId: string } {
  const parentId = randomUUID();
  const askId = randomUUID();
  const now = new Date();
  withDatabase((db) => {
    db.prepare(
      `INSERT INTO oauth_client_grants
         (id, user_id, tenant_id, client_id, scope, granted_at, authorization_details, expires_at)
       VALUES (?, ?, ?, ?, 'fitness:read', ?, ?, ?)`,
    ).run(
      parentId,
      userId,
      tenantId,
      clientId,
      stored(now),
      parentDetails(resource, now),
      stored(new Date(now.getTime() + 90 * 86_400_000)),
    );
    db.prepare(
      `INSERT INTO oauth_host_profile_claims (client_grant_id, tenant_id, user_id, client_id, tier_max, seen_at)
       VALUES (?, ?, ?, ?, 'T2', ?)`,
    ).run(parentId, tenantId, userId, clientId, stored(now));
    db.prepare(
      `INSERT INTO pending_step_ups
         (id, user_id, tenant_id, client_id, parent_grant_id, kind, streams, tool_name, created_at, refused_at, expires_at)
       VALUES (?, ?, ?, ?, ?, 'one_off_read', ?, 'get_health_records', ?, ?, ?)`,
    ).run(
      askId,
      userId,
      tenantId,
      clientId,
      parentId,
      JSON.stringify([STREAM]),
      stored(now),
      stored(now),
      stored(new Date(now.getTime() + 15 * 60_000)),
    );
  });
  return { parentId, askId };
}

async function connectedApps(ctx: APIRequestContext, token: string): Promise<ConnectedApp[]> {
  const listed = await ctx.get('/api/me/oauth-grants', { headers: { Authorization: `Bearer ${token}` } });
  expect(listed.status()).toBe(200);
  return ((await listed.json()) as { grants: ConnectedApp[] }).grants;
}

test.describe('step-up approval — real backend, virtual authenticator', () => {
  let ctx: APIRequestContext;
  let userId: string;
  let bearer: string;
  const email = `e2e-step-up-${Date.now()}@example.com`;
  const password = 'StepUpPassw0rd!';

  test.beforeAll(async () => {
    expect(new URL(FRONTEND_URL).hostname, 'passkeys run under the RP ID localhost').toBe('localhost');
    ctx = await apiRequest.newContext({ baseURL: PIERRE_URL });
    ({ userId, token: bearer } = await freshAthlete(ctx, email, password, 'Step-up E2E'));
    await skipOnboarding(ctx, bearer);
    const skipped = await ctx.put('/api/me/onboarding/steps/connect_provider', {
      headers: { Authorization: `Bearer ${bearer}` },
      data: { status: 'skipped' },
    });
    expect(skipped.ok(), `onboarding step connect_provider: ${skipped.status()}`).toBeTruthy();
  });

  test.afterAll(async () => {
    await retireAthlete(ctx, userId, email, 'step-up approval');
    await ctx?.dispose();
  });

  test("an app's refused one-off read is approved in Connected apps with the athlete's passkey", async ({ page }) => {
    test.setTimeout(150_000);
    const { credentials } = await addVirtualAuthenticator(page);

    await page.addInitScript(() => window.localStorage.setItem('pierre_app_language', 'en'));
    await signInThroughUi(page, FRONTEND_URL, email, password);
    await page
      .getByRole('button', { name: 'Settings', exact: true })
      .first()
      .waitFor({ state: 'visible', timeout: 15_000 });

    await test.step('a passkey is enrolled and its hold ended, so it may approve', async () => {
      await enrolPasskey(page, seedEnrolmentLink(userId), 'E2E laptop');
      const [passkey] = await listPasskeys(ctx, bearer);
      expect(await credentials()).toContain(passkey.id);
      endHold(userId, passkey.id);
    });

    const clientId = await registerApp(ctx);
    const { parentId, askId } = seedRefusedRead(userId, await tenantOf(ctx, bearer), clientId, await mcpResource(ctx));

    await test.step('Connected apps lists the ask above the apps, and its review shows the server wording', async () => {
      await openAccountSettings(page);
      const ask = page.getByTestId(`step-up-${askId}`);
      await expect(ask).toBeVisible({ timeout: 15_000 });
      await expect(ask).toContainText('E2E Step-up host');
      await expect(ask).toHaveAttribute('data-kind', 'one_off_read');
      await page.getByTestId(`step-up-review-${askId}`).click();
      const dialog = page.getByRole('dialog');
      await expect(dialog).toBeVisible({ timeout: 15_000 });
      await expect(dialog.getByTestId('step-up-line').first()).not.toBeEmpty();
      await expect(dialog.getByTestId(`step-up-stream-${STREAM}`)).toBeChecked();
    });

    await test.step('Allow, answered by the passkey, stores the one-off read under the same grant', async () => {
      const dialog = page.getByRole('dialog');
      await dialog.getByTestId('step-up-allow').click();
      await expect(dialog).toBeHidden({ timeout: 15_000 });
      await expect(page.getByTestId(`step-up-${askId}`)).toHaveCount(0, { timeout: 15_000 });

      const app = (await connectedApps(ctx, bearer)).find((grant) => grant.id === parentId);
      expect(app, 'the parent grant is still listed').toBeTruthy();
      expect(app?.step_up, 'the approval stored a step-up under the parent').toBeTruthy();
      expect(app?.step_up?.streams).toEqual([STREAM]);
      expect(app?.step_up?.host_profile_basis).toBe('declared_request');
    });
  });
});
