// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Renders every hosted template's checkbox label under the generated hosted sheet on a phone-width page
// ABOUTME: Fails when a label pushes the page sideways or the checkbox off-screen, as the French accept page did

import fs from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';

/**
 * Why this renders templates without a server.
 *
 * The hosted pages are server-rendered from `crates/*\/templates/*.html` with
 * one embedded sheet, `crates/pierre-core/src/hosted_page.css`. Reaching the
 * OAuth accept page through a server takes a signed-in account that owes the
 * Terms and a live authorization request; reaching the messaging one takes a
 * link code. The defect this guards is layout only — a `.check` label whose
 * text runs became one flex column each, so the French consent line ran off a
 * 390px iPhone and took the checkbox with it — and layout depends on nothing
 * but the markup and the sheet. So the spec loads both from the repository and
 * fills the label with the longest real consent line, two links included.
 *
 * `crates/pierre-server/tests/it/hosted_check_label_test.rs` holds the markup
 * shape (one input, one element); this holds the rendered result, including a
 * label that forgot its wrapper.
 */

const REPO = path.resolve(process.cwd(), '..');
const CRATES = path.join(REPO, 'crates');
const HOSTED_SHEET = fs.readFileSync(path.join(CRATES, 'pierre-core/src/hosted_page.css'), 'utf-8');

const VIEWPORTS = [
  { width: 320, height: 568 },
  { width: 390, height: 844 },
];

/** The accept page's consent line as the catalogue words it, links in place. */
const CONSENT_LINES = {
  fr: `J'accepte les <a href="/terms">Conditions d'utilisation</a> et la <a href="/privacy">Politique de confidentialité</a>, et je confirme avoir 16 ans ou plus.`,
  en: `I agree to the <a href="/terms">Terms</a> and the <a href="/privacy">Privacy Policy</a>, and I confirm I am 16 or older.`,
} as const;

type Lang = keyof typeof CONSENT_LINES;

/** Every hosted template that draws a `.check` label, with each label's markup. */
function checkLabels(): { template: string; label: string }[] {
  const found: { template: string; label: string }[] = [];
  for (const crate of fs.readdirSync(CRATES)) {
    const dir = path.join(CRATES, crate, 'templates');
    if (!fs.existsSync(dir)) continue;
    for (const file of fs.readdirSync(dir).filter((name) => name.endsWith('.html'))) {
      const markup = fs.readFileSync(path.join(dir, file), 'utf-8');
      for (const match of markup.matchAll(/<label class="check[^"]*"[^>]*>[\s\S]*?<\/label>/g)) {
        found.push({ template: `${crate}/templates/${file}`, label: match[0] });
      }
    }
  }
  return found;
}

const PLACEHOLDER = /\{\{[^}]+\}\}/g;

/** Placeholders inside attribute values (ids, keys, versions) get a plain token, never markup. */
function fillAttributes(markup: string): string {
  return markup.replace(/"[^"]*"/g, (value) => value.replace(PLACEHOLDER, 'x'));
}

/** A page carrying the hosted sheet, with every text placeholder filled by the consent line. */
function hostedPage(body: string, lang: Lang): string {
  const filled = fillAttributes(body).replace(PLACEHOLDER, CONSENT_LINES[lang]);
  return `<!DOCTYPE html><html lang="${lang}"><head><meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<style>${HOSTED_SHEET}</style></head>
<body><main class="card card-center"><form>${filled}</form></main></body></html>`;
}

/**
 * The layout once the web fonts have arrived. The hosted sheet imports its
 * faces from Google Fonts with `display=swap`, so the page can be laid out in
 * a fallback face first and again when a web face lands; waiting on
 * `document.fonts.ready` measures the face the page settles on. A swap between
 * two separate measurements is the suspected cause of the gap CI read as 6 and
 * 8.5 px while its failure screenshot shows about 24 (carnet#2079); it was
 * never reproduced, so this wait is a precaution, not a proven fix.
 */
async function settleFonts(page: Page): Promise<void> {
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
}

/** The page fits its viewport and every checkbox sits inside it. */
async function expectNoSidewaysScroll(page: Page, where: string): Promise<void> {
  await settleFonts(page);
  const geometry = await page.evaluate(() => ({
    viewport: document.documentElement.clientWidth,
    scroll: document.documentElement.scrollWidth,
    boxes: Array.from(document.querySelectorAll('.check input')).map((box) => {
      const rect = box.getBoundingClientRect();
      return { left: rect.left, right: rect.right };
    }),
  }));
  expect(geometry.boxes.length, `${where}: draws a checkbox`).toBeGreaterThan(0);
  expect(geometry.scroll, `${where}: page scrolls sideways`).toBeLessThanOrEqual(geometry.viewport);
  for (const box of geometry.boxes) {
    expect(box.left, `${where}: checkbox off the left edge`).toBeGreaterThanOrEqual(0);
    expect(box.right, `${where}: checkbox off the right edge`).toBeLessThanOrEqual(geometry.viewport);
  }
}

/** The space between the consent label's bottom edge and the top of the button that submits it. */
async function labelToButtonGap(page: Page, label: string, button: string): Promise<number> {
  await settleFonts(page);
  // Both edges come from one read, so they always belong to the same layout.
  const edges = await page.evaluate(
    ([labelSelector, buttonSelector]) => {
      const labelElement = document.querySelector(labelSelector);
      const buttonElement = document.querySelector(buttonSelector);
      if (!labelElement || !buttonElement) return null;
      return {
        labelBottom: labelElement.getBoundingClientRect().bottom,
        buttonTop: buttonElement.getBoundingClientRect().top,
      };
    },
    [label, button] as const
  );
  expect(edges, `${label} and ${button} are drawn`).not.toBeNull();
  return (edges?.buttonTop ?? 0) - (edges?.labelBottom ?? 0);
}

/** The gap a `.field` keeps before the next control, which a consent box ending the fields keeps too. */
const FIELD_GAP_PX = 20;

test.describe('hosted checkbox labels on a phone', () => {
  const labels = checkLabels();

  test('the walk finds every template label', () => {
    // connect_hosted (2), sciotte_link_login, garmin_consents (2),
    // garmin_relay_consent, oauth_legal_accept, messaging_link_login.
    expect(labels.length, 'the template walk found fewer labels than exist: it is broken').toBeGreaterThanOrEqual(8);
  });

  for (const viewport of VIEWPORTS) {
    for (const lang of Object.keys(CONSENT_LINES) as Lang[]) {
      test(`every template's label fits ${viewport.width}px in ${lang}`, async ({ page }) => {
        await page.setViewportSize(viewport);
        for (const { template, label } of labels) {
          await page.setContent(hostedPage(label, lang));
          await expectNoSidewaysScroll(page, `${template} at ${viewport.width}px (${lang})`);
        }
      });

      test(`the OAuth accept page fits ${viewport.width}px in ${lang}`, async ({ page }) => {
        await page.setViewportSize(viewport);
        const template = fs.readFileSync(
          path.join(CRATES, 'pierre-routes-identity/templates/oauth_legal_accept.html'),
          'utf-8'
        );
        const filled = fillAttributes(template)
          .replace('{{HOSTED_PAGE_CSS}}', HOSTED_SHEET)
          .replace('{{T_LABEL}}', CONSENT_LINES[lang])
          .replace(PLACEHOLDER, lang === 'fr' ? 'Avant de continuer' : 'Before you continue');
        await page.setContent(filled);
        await expectNoSidewaysScroll(page, `oauth_legal_accept.html at ${viewport.width}px (${lang})`);
        // The consent line keeps the fields' gap before the button, never touching it.
        const gap = await labelToButtonGap(page, '.check', '.actions button');
        expect(gap, `oauth_legal_accept.html at ${viewport.width}px (${lang}): label to button`).toBeGreaterThanOrEqual(FIELD_GAP_PX);
      });

      test(`the messaging link form keeps its gap in both modes at ${viewport.width}px in ${lang}`, async ({ page }) => {
        await page.setViewportSize(viewport);
        const template = fs.readFileSync(
          path.join(CRATES, 'pierre-server/templates/messaging_link_login.html'),
          'utf-8'
        );
        const filled = fillAttributes(template)
          .replace('{{HOSTED_PAGE_CSS}}', HOSTED_SHEET)
          .replace('{{LEGAL_LABEL}}', CONSENT_LINES[lang])
          .replace(PLACEHOLDER, '');
        await page.setContent(filled);
        // The Terms box shows when signing in too: an account that owes the
        // acceptance ticks it there.
        await expectNoSidewaysScroll(page, `messaging_link_login.html sign-in at ${viewport.width}px (${lang})`);
        const signInGap = await labelToButtonGap(page, '#authForm .check', '#submitBtn');
        expect(signInGap, `messaging_link_login.html sign-in at ${viewport.width}px (${lang}): label to button`).toBeGreaterThanOrEqual(FIELD_GAP_PX);
        await page.click('#toggleLink');
        await expectNoSidewaysScroll(page, `messaging_link_login.html register at ${viewport.width}px (${lang})`);
        const registerGap = await labelToButtonGap(page, '#authForm .check', '#submitBtn');
        expect(registerGap, `messaging_link_login.html register at ${viewport.width}px (${lang}): label to button`).toBeGreaterThanOrEqual(FIELD_GAP_PX);
      });

      test(`a label that forgot its wrapper still fits ${viewport.width}px in ${lang}`, async ({ page }) => {
        // The shape the accept page shipped with: text and links loose beside the input.
        await page.setViewportSize(viewport);
        await page.setContent(
          hostedPage('<label class="check"><input type="checkbox"> {{LABEL}}</label>', lang)
        );
        await expectNoSidewaysScroll(page, `an unwrapped label at ${viewport.width}px (${lang})`);
      });
    }
  }
});
