// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The signed-out mocks the sign-up, sign-in-check and design-sweep pages share — sign-up config, a dead session
// ABOUTME: And the takeover token a login takeover page is opened with, shaped as the server mints one
// ABOUTME: The config carries the legal requirement the forms' required box shows (carnet#1081), and a helper ticks it

import type { Page } from '@playwright/test';

/** The legal requirement the server's sign-up config names, as it shapes it. */
export const LEGAL_REQUIREMENT = {
  terms_version: '2026-11-06',
  privacy_version: '2026-11-23',
  min_age: 16,
  terms_url: 'https://dravr.ai/terms',
  privacy_url: 'https://dravr.ai/privacy',
  effective_at: '2026-12-08',
} as const;

/** What a ticked legal box sends for `LEGAL_REQUIREMENT`, read in English. */
export const LEGAL_ACCEPTANCE_EN = {
  terms_version: LEGAL_REQUIREMENT.terms_version,
  privacy_version: LEGAL_REQUIREMENT.privacy_version,
  age_16_plus: true,
  locale: 'en',
};

/** Sign-up open (or paused), no bot check: the form holds submit until this answers. */
export async function mockSignupConfig(page: Page, { open = true }: { open?: boolean } = {}): Promise<void> {
  await page.route('**/api/auth/signup-config', (route) =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ open, open_with_code: open, turnstile_site_key: null, legal: LEGAL_REQUIREMENT }),
    }),
  );
}

/** Tick the required Terms and Privacy box a sign-up form holds submit on (carnet#1081). */
export async function tickLegalBox(page: Page): Promise<void> {
  await page.getByTestId('legal-acceptance-box').check();
}

/** No session: the visitor is signed out. */
export async function mockSignedOut(page: Page): Promise<void> {
  await page.route('**/api/auth/session', (route) =>
    route.fulfill({ status: 401, contentType: 'application/json', body: '{}' }),
  );
}

/** A takeover token shaped as the server mints one: its `tgt` names the provider. */
export function takeoverToken(): string {
  const b64url = (json: string) => Buffer.from(json, 'utf8').toString('base64url');
  return `${b64url('{"alg":"HS256","typ":"JWT"}')}.${b64url('{"tgt":"sciotte_garmin","scope":"provider:sciotte:takeover"}')}.signature`;
}
