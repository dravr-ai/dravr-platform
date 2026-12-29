// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: An outside app as a real-backend spec connects one: dynamic registration, the consent screen, a code and its token
// ABOUTME: The athlete approves the screen the server rendered, so the grant is one the authorization flow itself recorded

import { createHash, randomBytes } from 'node:crypto';
import { expect, type APIRequestContext } from '@playwright/test';

/** Where the app takes its code; nothing listens there, the redirect is read and never followed. */
const REDIRECT_URI = 'http://127.0.0.1:9/callback';

/** What the app asks for: reads, and nothing that writes. */
const SCOPE = 'fitness:read profile:read';

/** The two resource servers an app holds a token for. */
export type ResourceServer = 'a2a' | 'mcp';

/**
 * Where each one's metadata is read. A server with no MCP_RESOURCE_URL names
 * its bare origin as the MCP resource, which only the root document describes.
 */
const METADATA_PATHS: Record<ResourceServer, string> = {
  a2a: '/.well-known/oauth-protected-resource/a2a',
  mcp: '/.well-known/oauth-protected-resource',
};

/** Register an app named `name` as a public client held to PKCE; returns its client id. */
export async function registerApp(ctx: APIRequestContext, name: string): Promise<string> {
  const registered = await ctx.post('/oauth2/register', {
    data: { client_name: name, redirect_uris: [REDIRECT_URI], token_endpoint_auth_method: 'none' },
  });
  expect(registered.ok(), `client registration: ${registered.status()} ${await registered.text()}`).toBeTruthy();
  return ((await registered.json()) as { client_id: string }).client_id;
}

/** `value` with the entities an HTML attribute escapes read back. */
function unescapeAttribute(value: string): string {
  return value
    .replace(/&#x([0-9a-f]+);/gi, (_, hex: string) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, decimal: string) => String.fromCodePoint(Number(decimal)))
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');
}

function attribute(tag: string, name: string): string | undefined {
  const found = new RegExp(`\\s${name}="([^"]*)"`, 'i').exec(tag);
  return found ? unescapeAttribute(found[1]) : undefined;
}

/**
 * The fields a browser submits for the consent form in `page` when the athlete
 * changes nothing: every text and hidden input, and each box or option that is
 * ticked as the screen was rendered.
 */
function consentFields(page: string): Record<string, string> {
  const form = /<form[^>]*action="\/oauth2\/consent"[^>]*>([\s\S]*?)<\/form>/i.exec(page);
  expect(form, `no consent form in the page: ${page.slice(0, 400)}`).not.toBeNull();
  const fields: Record<string, string> = {};
  for (const [tag] of (form as RegExpExecArray)[1].matchAll(/<input\b[^>]*>/gi)) {
    const name = attribute(tag, 'name');
    const type = (attribute(tag, 'type') ?? 'text').toLowerCase();
    const choice = type === 'radio' || type === 'checkbox';
    if (!name || type === 'submit' || (choice && !/\schecked\b/i.test(tag))) {
      continue;
    }
    fields[name] = attribute(tag, 'value') ?? (choice ? 'on' : '');
  }
  return fields;
}

/**
 * Connect `clientId` to the athlete signed in on `browser`, for one resource
 * server, and return the app's access token, which `app` trades the code for:
 * the app's own connection, which carries none of the athlete's cookies.
 *
 * The first connection shows the consent screen, which is approved as
 * rendered; one the athlete's standing grant already covers goes straight to
 * the redirect.
 */
export async function connectApp(
  browser: APIRequestContext,
  app: APIRequestContext,
  clientId: string,
  server: ResourceServer,
): Promise<string> {
  const metadata = await browser.get(METADATA_PATHS[server]);
  expect(metadata.ok(), `${server} resource metadata: ${metadata.status()}`).toBeTruthy();
  const { resource } = (await metadata.json()) as { resource: string };

  const verifier = randomBytes(32).toString('base64url');
  const state = randomBytes(16).toString('base64url');
  const asked = await browser.get('/oauth2/authorize', {
    params: {
      response_type: 'code',
      client_id: clientId,
      redirect_uri: REDIRECT_URI,
      scope: SCOPE,
      state,
      code_challenge: createHash('sha256').update(verifier).digest('base64url'),
      code_challenge_method: 'S256',
      resource,
    },
    maxRedirects: 0,
  });
  let answered = asked;
  if (asked.status() === 200) {
    answered = await browser.post('/oauth2/consent', {
      form: { ...consentFields(await asked.text()), decision: 'approve' },
      maxRedirects: 0,
    });
  }
  const location = answered.headers()['location'] ?? '';
  expect(
    location.startsWith(`${REDIRECT_URI}?`),
    `the approval did not return to the app: ${answered.status()} ${location || (await answered.text()).slice(0, 400)}`,
  ).toBeTruthy();
  const returned = new URL(location).searchParams;
  expect(returned.get('error'), 'the authorization was refused').toBeNull();
  expect(returned.get('state')).toBe(state);

  const exchanged = await app.post('/oauth2/token', {
    form: {
      grant_type: 'authorization_code',
      code: returned.get('code') ?? '',
      redirect_uri: REDIRECT_URI,
      client_id: clientId,
      code_verifier: verifier,
      resource,
    },
  });
  expect(exchanged.ok(), `token exchange: ${exchanged.status()} ${exchanged.ok() ? '' : await exchanged.text()}`).toBeTruthy();
  return ((await exchanged.json()) as { access_token: string }).access_token;
}
