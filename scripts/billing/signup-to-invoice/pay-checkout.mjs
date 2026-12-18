// ABOUTME: Pays a Stripe Checkout page in test mode with a test card, as an athlete would in a browser
// ABOUTME: Used by signup-to-invoice.sh; exits 0 once Stripe sends the browser on to the success URL
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//
// Usage: node pay-checkout.mjs CHECKOUT_URL SUCCESS_PREFIX [CARD]
//   CARD defaults to 4242424242424242. A checkout that collects no card (a
//   trial with payment_method_collection=if_required) only needs its button.
//   The billing address is in Quebec, so Stripe Tax charges GST and QST.
//   Needs Google Chrome installed: see the launch below.
//   FRONTEND_DIR names the checkout whose node_modules hold Playwright;
//   SLICE8_CDP a real Chrome's DevTools URL to pay in instead (see below);
//   SLICE8_SHOTS the directory a failed payment's screenshot goes to.

import { createRequire } from 'node:module';
import path from 'node:path';

const [checkoutUrl, successPrefix, card = '4242424242424242'] = process.argv.slice(2);
if (!checkoutUrl?.startsWith('https://checkout.stripe.com/') || !successPrefix) {
  console.error('usage: pay-checkout.mjs https://checkout.stripe.com/... SUCCESS_PREFIX [CARD]');
  process.exit(2);
}
const frontend = process.env.FRONTEND_DIR ?? path.resolve(import.meta.dirname, '../../../frontend');
const { chromium } = createRequire(path.join(frontend, 'package.json'))('@playwright/test');

// Stripe Checkout runs an invisible hCaptcha that challenges a headless or
// automation-flagged browser, so the payment runs in a visible Google Chrome
// without that flag: a window opens and closes once per payment. A cardless
// trial is challenged even there: SLICE8_CDP names a real Chrome to pay it in
// instead (`http://127.0.0.1:9222`, started with --remote-debugging-port),
// where a person solves the challenge when Stripe shows one.
const cdp = process.env.SLICE8_CDP;
const browser = cdp
  ? await chromium.connectOverCDP(cdp)
  : await chromium.launch({
      channel: 'chrome',
      headless: false,
      args: ['--disable-blink-features=AutomationControlled'],
    });
const page = cdp ? await browser.contexts()[0].newPage() : await browser.newPage({ locale: 'en-CA' });
// The success URL is this run's own server, which serves no page there: the
// browser only has to be sent to it.
await page.route(`${successPrefix}**`, (route) =>
  route.fulfill({ status: 200, contentType: 'text/html', body: '<p>paid</p>' }),
);

try {
  await page.goto(checkoutUrl, { waitUntil: 'domcontentloaded' });
  // The whole form (email, payment methods, address, submit) is one Stripe
  // Elements frame inside the Checkout page.
  const formFrame = () => page.frames().find((frame) => frame.url().includes('elements-inner-habanero'));
  for (let i = 0; i < 90 && !formFrame(); i++) await page.waitForTimeout(500);
  const form = formFrame();
  if (!form) throw new Error('the Checkout form frame never loaded');
  const button = form.locator('[data-testid=payment-form-submit-button]');
  await button.waitFor({ timeout: 60_000 });

  const fillIf = async (selector, value) => {
    const field = form.locator(selector);
    if (await field.isVisible().catch(() => false)) {
      if (!(await field.inputValue())) await field.fill(value);
    }
  };
  const selectIf = async (selector, value) => {
    const field = form.locator(selector);
    if (await field.isVisible().catch(() => false)) await field.selectOption(value);
  };

  // A trial that collects no card shows no payment methods; otherwise Card
  // sits closed beside the other methods.
  // [data-value=card] holds in every language Checkout is shown in.
  const cardRow = form.locator('[data-value="card"]').first();
  if (await cardRow.isVisible().catch(() => false)) await cardRow.click();
  await fillIf('#linkAuthentication-emailInput', `payer-${Date.now()}@example.com`);
  await fillIf('#payment-numberInput', card);
  await fillIf('#payment-expiryInput', '12 / 34');
  await fillIf('#payment-cvcInput', '123');
  // Stripe Link may offer to save the card: leave it unchecked.
  const link = form.locator('#payment-linkOptInInput');
  if (await link.isChecked().catch(() => false)) await link.uncheck();
  await fillIf('#billingAddress-nameInput', 'Slice Eight');
  await selectIf('#billingAddress-countryInput', 'CA');
  // Picking the country redraws the address fields.
  await page.waitForTimeout(800);
  await fillIf('#billingAddress-addressLine1Input', '100 Rue Sherbrooke Ouest');
  await fillIf('#billingAddress-localityInput', 'Montréal');
  await selectIf('#billingAddress-administrativeAreaInput', 'QC');
  await fillIf('#billingAddress-postalCodeInput', 'H2X 1X4');
  // Close the address suggestions so they do not cover the button.
  await page.keyboard.press('Escape');

  await button.click();
  await page
    .waitForURL((url) => url.href.startsWith(successPrefix), { timeout: cdp ? 300_000 : 90_000 })
    .catch(async (error) => {
      const challenged = page.frames().some((frame) => /hcaptcha\.com\/captcha\/v1\/[^/]+\/static\/hcaptcha\.html#frame=challenge/.test(frame.url()));
      const state = await button.evaluate((b) => `${b.disabled ? 'disabled' : 'enabled'} "${b.innerText.trim()}"`).catch(() => 'gone');
      const errors = await form.locator('.Error, [role=alert]').allInnerTexts().catch(() => []);
      throw new Error(`${error.message.split('\n')[0]}; button ${state}; hCaptcha challenge frame: ${challenged}; form errors: ${JSON.stringify(errors)}`);
    });
  console.log('paid');
} catch (error) {
  const shot = path.join(process.env.SLICE8_SHOTS ?? '/tmp', `checkout-${Date.now()}.png`);
  await page.screenshot({ path: shot, fullPage: true }).catch(() => {});
  console.error(`checkout not paid (${error.message.split('\n')[0]}); screenshot ${shot}`);
  process.exitCode = 1;
} finally {
  // A real Chrome is a person's: close only the tab this payment opened.
  if (cdp) await page.close();
  else await browser.close();
}
// A CDP connection keeps Node alive after the work is done.
process.exit(process.exitCode ?? 0);
