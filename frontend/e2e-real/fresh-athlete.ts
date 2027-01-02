// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A fresh athlete for a real-backend spec: registered, approved by the seeded admin, past onboarding, suspended after
// ABOUTME: Shared by the specs that drive the SPA against the service double, so none of them touches a seeded account

import { expect, type APIRequestContext } from '@playwright/test';
import { accessToken } from './first-party-sign-in';

export const ADMIN_EMAIL = process.env.ADMIN_EMAIL ?? 'admin@example.com';
export const ADMIN_PASSWORD = process.env.ADMIN_PASSWORD ?? 'AdminPassword123';

/** Every onboarding step the web flow would stop the athlete on before Home. */
const ONBOARDING_STEPS = [
  'profile_type',
  'about_you',
  'parq',
  'check_in',
  'coach_proposal',
] as const;

/**
 * The legal box a sign-up form sends, ticked, with the versions the server's
 * public sign-up config names (carnet#1081). Without it the account owes the
 * acceptance and the hosted sign-in stops on its accept page before any code.
 */
export async function currentLegalAcceptance(ctx: APIRequestContext): Promise<Record<string, unknown>> {
  const config = await ctx.get('/api/auth/signup-config');
  expect(config.ok(), `signup-config failed: ${config.status()}`).toBeTruthy();
  const { legal } = (await config.json()) as { legal: { terms_version: string; privacy_version: string } };
  return { terms_version: legal.terms_version, privacy_version: legal.privacy_version, age_16_plus: true, locale: 'en' };
}

/**
 * Lift the sign-up ceilings, which a suite that opens an account per spec
 * would reach within the hour.
 */
export async function liftSignupCeilings(ctx: APIRequestContext, admin: string): Promise<void> {
  const lifted = await ctx.put('/api/admin/settings/signup', {
    headers: { Authorization: `Bearer ${admin}` },
    data: { daily_limit: 0, hourly_limit: 0 },
  });
  expect(lifted.ok(), `signup settings failed: ${lifted.status()}`).toBeTruthy();
}

/** The id of the pending account at `email`: a registration that waits never names it. */
export async function pendingAccountId(ctx: APIRequestContext, admin: string, email: string): Promise<string> {
  const pending = await ctx.get('/api/admin/pending-users', { headers: { Authorization: `Bearer ${admin}` } });
  expect(pending.ok(), `pending-users failed: ${pending.status()}`).toBeTruthy();
  const { data } = (await pending.json()) as { data: { users: { id: string; email: string }[] } };
  const account = data.users.find((user) => user.email === email.toLowerCase());
  expect(account, `no pending account at ${email}`).toBeDefined();
  return account!.id;
}

/**
 * Register an athlete named `displayName` with the analytics answer the sign-up
 * form always sends, approve them as the seeded admin, and return their id.
 * `legalAcceptance` is the ticked legal box; an account registered without one
 * owes the Terms, and the hosted sign-in stops on its accept page.
 */
export async function registerApprovedAthlete(
  ctx: APIRequestContext,
  email: string,
  password: string,
  displayName: string,
  legalAcceptance: Record<string, unknown> | undefined,
): Promise<string> {
  const admin = await accessToken(ctx, ADMIN_EMAIL, ADMIN_PASSWORD);
  await liftSignupCeilings(ctx, admin);
  // The sign-up form always sends its usage-analytics answer; an account
  // registered without one would stop on the onboarding question (carnet#1366).
  const registered = await ctx.post('/api/auth/register', {
    data: {
      email,
      password,
      display_name: displayName,
      analytics_consent: false,
      ...(legalAcceptance ? { legal_acceptance: legalAcceptance } : {}),
    },
  });
  expect(registered.status(), `register failed: ${registered.status()}`).toBe(201);
  const { user_id: activeId, user_status: status } = await registered.json();
  const userId: string = status === 'pending' ? await pendingAccountId(ctx, admin, email) : activeId;
  if (status === 'pending') {
    const approved = await ctx.post(`/api/admin/approve-user/${userId}`, {
      headers: { Authorization: `Bearer ${admin}` },
      data: { reason: `e2e ${displayName}` },
    });
    expect(approved.ok(), `approve-user failed: ${approved.status()}`).toBeTruthy();
  }
  return userId;
}

/** Register a fresh athlete named `displayName`, approve them as the seeded admin, and return a bearer for them. */
export async function freshAthlete(
  ctx: APIRequestContext,
  email: string,
  password: string,
  displayName: string,
): Promise<{ userId: string; token: string }> {
  // The sign-up form always sends its ticked legal box (carnet#1081).
  const userId = await registerApprovedAthlete(ctx, email, password, displayName, await currentLegalAcceptance(ctx));
  return { userId, token: await accessToken(ctx, email, password) };
}

/** Skip every onboarding step, so the SPA opens on Home. */
export async function skipOnboarding(ctx: APIRequestContext, token: string): Promise<void> {
  for (const step of ONBOARDING_STEPS) {
    const done = await ctx.put(`/api/me/onboarding/steps/${step}`, {
      headers: { Authorization: `Bearer ${token}` },
      data: { status: 'skipped' },
    });
    expect(done.ok(), `onboarding step ${step}: ${done.status()}`).toBeTruthy();
  }
}

/** Suspend the athlete a spec registered, as its cleanup; a failure is reported, never thrown. */
export async function retireAthlete(ctx: APIRequestContext, userId: string, email: string, reason: string): Promise<void> {
  const admin = await accessToken(ctx, ADMIN_EMAIL, ADMIN_PASSWORD).catch(() => undefined);
  if (!admin || !userId) {
    return;
  }
  const suspended = await ctx.post(`/api/admin/suspend-user/${userId}`, {
    headers: { Authorization: `Bearer ${admin}` },
    data: { reason: `e2e cleanup: ${reason}` },
  });
  if (!suspended.ok()) {
    console.warn(`e2e cleanup: failed to suspend ${email} (${suspended.status()})`);
  }
}
