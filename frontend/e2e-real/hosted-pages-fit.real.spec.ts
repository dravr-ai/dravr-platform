// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Real-backend sweep of the server-hosted pages at phone widths, French and English, light and dark
// ABOUTME: Fails when a page scrolls sideways or puts an element or a control past the screen's edge

import { expect, request as apiRequest, test, type APIRequestContext, type Page } from '@playwright/test';
import { ADMIN_EMAIL, ADMIN_PASSWORD, freshAthlete, registerApprovedAthlete, retireAthlete } from './fresh-athlete';

// Opt-in real-server spec (`bun run test:e2e:real`), run by CI's e2e-real lane
// against the server it seeds on 8081.
//
// Why this exists: the French OAuth accept page drew its consent line as five
// columns on an iPhone. The page scrolled sideways and the checkbox left the
// screen, and nothing rendered a hosted page at a phone's width to notice.
// `e2e/hosted-check-label.spec.ts` renders the templates' checkbox labels
// without a server; this one loads the pages the server actually sends.
//
// It covers every hosted page a spec can reach through the server's own
// routes. Not here, and why:
// - the connect picker, its Garmin consent boxes and the session sign-in form
//   open only from a link signed with the server's admin secret, which no
//   route or CLI mints — their labels are rendered by the template spec;
// - the messaging link login page opens only from a code a messaging channel
//   creates — same;
// - the provider-callback error page redirects to the web app whenever
//   FRONTEND_URL is set, as it is in this lane;
// - the provider-callback success page needs a real provider token exchange.

const PIERRE_URL = process.env.PIERRE_URL ?? 'http://127.0.0.1:8081';
const VIEWPORTS = [
  { width: 320, height: 568 },
  { width: 390, height: 844 },
];
const LANGS = ['fr', 'en'] as const;
type Lang = (typeof LANGS)[number];
const REDIRECT_URI = 'https://client.example.test/cb';
const PKCE_CHALLENGE = 'E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM';

interface Fit {
  viewport: number;
  scroll: number;
  pastEdge: string[];
}

/** What sits past the viewport's sides: the page's scroll width and every visible element beyond an edge. */
function measureFit(): Fit {
  const viewport = document.documentElement.clientWidth;
  const pastEdge = Array.from(document.body.querySelectorAll('*'))
    .filter((el) => {
      const rect = el.getBoundingClientRect();
      const style = getComputedStyle(el);
      return rect.width > 1 && rect.height > 1 && style.visibility !== 'hidden' && el.closest('[hidden]') === null;
    })
    .filter((el) => {
      const rect = el.getBoundingClientRect();
      return rect.right > viewport + 0.5 || rect.left < -0.5;
    })
    .map((el) => `${el.tagName.toLowerCase()}.${String(el.className)} "${(el.textContent ?? '').trim().slice(0, 40)}"`);
  return { viewport, scroll: document.documentElement.scrollWidth, pastEdge };
}

/** The page fits every phone width in both schemes. */
async function expectFits(page: Page, where: string): Promise<void> {
  await expect(page.locator('main, .card').first(), `${where}: a hosted page rendered`).toBeVisible();
  for (const viewport of VIEWPORTS) {
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.setViewportSize(viewport);
      await page.emulateMedia({ colorScheme });
      const fit = await page.evaluate(measureFit);
      const at = `${where} at ${viewport.width}px, ${colorScheme}`;
      expect(fit.scroll, `${at}: the page scrolls sideways`).toBeLessThanOrEqual(fit.viewport);
      expect(fit.pastEdge, `${at}: elements past the screen's edge`).toEqual([]);
    }
  }
}

async function registerClient(ctx: APIRequestContext): Promise<string> {
  const registered = await ctx.post('/oauth2/register', {
    data: {
      client_name: 'Hosted Page Fit Check Application',
      redirect_uris: [REDIRECT_URI],
      grant_types: ['authorization_code'],
      response_types: ['code'],
      token_endpoint_auth_method: 'none',
    },
  });
  expect(registered.ok(), `client registration failed: ${registered.status()}`).toBeTruthy();
  return (await registered.json()).client_id as string;
}

function authorizeUrl(clientId: string, lang: Lang, extra = ''): string {
  const query = new URLSearchParams({
    response_type: 'code',
    client_id: clientId,
    redirect_uri: REDIRECT_URI,
    state: 'fit',
    scope: 'fitness:read',
    code_challenge: PKCE_CHALLENGE,
    code_challenge_method: 'S256',
    ui_locales: lang,
  });
  return `${PIERRE_URL}/oauth2/authorize?${query}${extra}`;
}

async function signIn(page: Page, email: string, password: string): Promise<void> {
  await page.fill('input[name="email"]', email);
  await page.fill('input[name="password"]', password);
  await Promise.all([page.waitForLoadState('load'), page.click('button[type="submit"]')]);
}

test.describe('hosted pages fit a phone', () => {
  // One worker for the file: the accounts below are registered once, and the
  // sign-up rate limit refuses a registration per parallel worker.
  test.describe.configure({ mode: 'default' });
  let ctx: APIRequestContext;
  let clientId: string;
  let resource: string;
  const athlete = { email: `fit-${crypto.randomUUID()}@example.test`, password: 'HostedFit-2026!', userId: '' };
  const owing = { email: `fit-owes-${crypto.randomUUID()}@example.test`, password: 'HostedFit-2026!', userId: '' };

  test.beforeAll(async () => {
    ctx = await apiRequest.newContext({ baseURL: PIERRE_URL });
    clientId = await registerClient(ctx);
    const metadata = await ctx.get('/.well-known/oauth-protected-resource');
    expect(metadata.ok(), `protected-resource metadata: ${metadata.status()}`).toBeTruthy();
    resource = (await metadata.json()).resource as string;
    athlete.userId = (await freshAthlete(ctx, athlete.email, athlete.password, 'Hosted Fit')).userId;
    // Registered without the legal box: the hosted sign-in stops on its accept page.
    owing.userId = await registerApprovedAthlete(ctx, owing.email, owing.password, 'Hosted Fit Owes', undefined);
  });

  test.afterAll(async () => {
    await retireAthlete(ctx, athlete.userId, athlete.email, 'hosted pages fit');
    await retireAthlete(ctx, owing.userId, owing.email, 'hosted pages fit');
    await ctx.dispose();
  });

  for (const lang of LANGS) {
    test.describe(lang, () => {
      test.use({
        locale: lang === 'fr' ? 'fr-CA' : 'en-US',
        extraHTTPHeaders: { 'Accept-Language': lang === 'fr' ? 'fr-CA,fr;q=0.9' : 'en-US,en;q=0.9' },
        isMobile: true,
        hasTouch: true,
      });

      const plainPages: [string, string][] = [
        ['the authorize error page', '/oauth2/authorize'],
        ['the sign-in page', `/oauth2/login?ui_locales=${lang}`],
        ['the connect link error page', '/providers/connect?token=junk'],
        ['the connect success page', `/providers/connect/success?target=garmin&channel=telegram&locale=${lang}`],
        ['the sign-in link error page', '/providers/signin?token=junk'],
        ['the sign-in success page', `/providers/signin/success?target=garmin&channel=telegram&locale=${lang}`],
        ['the sign-in retry page', `/providers/signin/success?target=strava&success=false&locale=${lang}`],
        ['the expired short link page', '/r/expired-fit-check'],
        ['the passkey enrolment page', '/oauth2/passkey/enrol#token=junk'],
        ['the messaging link error page', '/messaging/link/expired-fit-check'],
      ];
      for (const [name, url] of plainPages) {
        test(`${name} fits`, async ({ page }) => {
          await page.goto(`${PIERRE_URL}${url}`);
          await expectFits(page, `${name} (${lang})`);
        });
      }

      test('the CLI device approval page fits', async ({ page }) => {
        // Signed out, it sends the browser to the hosted sign-in and back.
        await page.goto(`${PIERRE_URL}/admin/device?user_code=ABCD-EFGH`);
        await signIn(page, ADMIN_EMAIL, ADMIN_PASSWORD);
        await expect(page.locator('input[name="user_code"]')).toHaveValue('');
        await expectFits(page, `the CLI device approval page (${lang})`);
      });

      test('the sign-in error page fits', async ({ page }) => {
        await page.goto(authorizeUrl(clientId, lang));
        await signIn(page, athlete.email, 'not-the-password');
        await expectFits(page, `the sign-in error page (${lang})`);
      });

      test('the Terms accept page fits', async ({ page }) => {
        await page.goto(authorizeUrl(clientId, lang));
        await signIn(page, owing.email, owing.password);
        await expect(page.locator('input[name="legal_accept"]')).toBeVisible();
        await expectFits(page, `the Terms accept page (${lang})`);
      });

      test('the consent screen with its grant picker fits', async ({ page }) => {
        await page.goto(authorizeUrl(clientId, lang));
        await signIn(page, athlete.email, athlete.password);
        await expect(page.locator('.check').first()).toBeVisible();
        await expectFits(page, `the consent screen (${lang})`);
      });

      test('the consent screen with the admin access box fits', async ({ page }) => {
        await page.goto(authorizeUrl(clientId, lang, `&resource=${encodeURIComponent(resource)}`));
        await signIn(page, ADMIN_EMAIL, ADMIN_PASSWORD);
        await expect(page.locator('.callout .check')).toBeVisible();
        await expectFits(page, `the admin consent screen (${lang})`);
      });
    });
  }
});
