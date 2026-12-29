// @vitest-environment jsdom
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Runs both hosted sign-in pages' own scripts: a refused code keeps the page on its code step, empty and focused
// ABOUTME: Pins the inline refusal, a lapsed or challenged sign-in, the pagehide cancel, a Garmin grant's history sign-in, the OAuth fallback, a Garmin sign-in that ends connected,
// ABOUTME: a number match left for another method once the poll in flight answers, a look that gets no answer looked at again, a dropped login asked for again, the phone prompt's choice worded, the sign-in extension step every failure leads to, its browser rule matching the web app's (carnet#1617), the extension on a computer where none can run (carnet#2192), and the Dravr app an iPhone is offered (carnet#2065)

import { readFileSync } from 'node:fs';
import path from 'node:path';
import { JSDOM, VirtualConsole } from 'jsdom';
// jsdom has no navigation: its `Location` implementation is reached to record
// where the page's script sends the browser.
import { implForWrapper } from 'jsdom/lib/jsdom/living/generated/utils.js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  SIGNIN_EXTENSION_BROWSER_NAMES,
  dravrAppConnectLink,
  dravrAppDevice,
  signinExtensionBrowser,
} from '@pierre/shared-constants';
import type { SciotteTarget } from '@pierre/shared-types';

const ROOT = path.resolve(__dirname, '../../..');
const TEMPLATES = path.join(ROOT, 'crates/pierre-routes-auth/templates');
// The locale catalogue is data, not code under test: it supplies the English
// strings the Rust renderer would hand each page.
const EN: Record<string, unknown> = JSON.parse(
  readFileSync(path.join(ROOT, 'packages/i18n/src/locales/en/translation.json'), 'utf8'),
);

/** The English catalogue's text of a dotted key. */
function text(key: string): string {
  const value = key.split('.').reduce<unknown>((node, part) => (node as Record<string, unknown>)[part], EN);
  if (typeof value !== 'string') throw new Error(`the catalogue has no ${key}`);
  return value;
}

function fill(template: string, value: string): string {
  return template.split('{0}').join(value);
}

const PROVIDER = 'COROS';
const CODE_REJECTED = text('shell.sciotteCodeRejected');
const SIGN_IN_EXPIRED = text('hosted.common.signInExpired');
const SIGN_IN_CHALLENGED = fill(text('hosted.common.signInChallenged'), PROVIDER);

type Page = 'sciotte_link_login' | 'connect_hosted';

/** The strings each page's renderer hands its script. */
function scriptStrings(page: Page): Record<string, string> {
  const shared = {
    loading: text('hosted.common.loading'),
    verifyingCode: text('hosted.common.verifyingCode'),
    codeRejected: CODE_REJECTED,
    signInExpired: SIGN_IN_EXPIRED,
    linkExpired: text('hosted.error.invalidLink'),
    // Both renderers leave its `{0}` for the script: the browser's name.
    installExtensionFor: text('hosted.common.installExtensionFor'),
    optionApp: text('hosted.common.tapYes'),
    optionAnotherWay: text('hosted.common.useAnotherMethod'),
  };
  if (page === 'sciotte_link_login') {
    return {
      ...shared,
      extensionStepBody: fill(text('hosted.common.extensionStepBody'), PROVIDER),
      computerStepBody: fill(text('hosted.common.computerStepBody'), PROVIDER),
      appStepBody: fill(text('hosted.common.appStepBody'), PROVIDER),
      openInApp: text('hosted.common.openInApp'),
      signInOnProviderPage: fill(text('hosted.common.signInOnProviderPage'), PROVIDER),
      continueWithProvider: fill(text('hosted.common.continueWithProvider'), PROVIDER),
      connectingTo: fill(text('hosted.common.connectingTo'), PROVIDER),
      signInRejected: fill(text('hosted.common.signInRejected'), PROVIDER),
      signInUnavailable: fill(text('hosted.common.signInUnavailable'), PROVIDER),
      signInChallenged: SIGN_IN_CHALLENGED,
      signInNotRemembered: fill(text('hosted.common.signInNotRemembered'), PROVIDER),
      rememberSignInHint: fill(text('hosted.common.rememberSignInHint'), PROVIDER),
    };
  }
  return {
    ...shared,
    email: text('hosted.common.emailLabel'),
    username: text('hosted.common.usernameLabel'),
    tagConnected: text('hosted.picker.tagConnected'),
    tagAuthorize: text('hosted.picker.tagAuthorize'),
    tagApiKey: text('hosted.picker.tagApiKey'),
    tagUsernamePassword: text('hosted.picker.tagUsernamePassword'),
    tagEmailPassword: text('hosted.picker.tagEmailPassword'),
    accountTitle: text('hosted.common.accountTitle'),
    credentialsNote: text('hosted.common.credentialsNote'),
    connectingTo: text('hosted.common.connectingTo'),
    otpLabel: text('hosted.common.otpLabelNamed'),
    signInRejected: text('hosted.common.signInRejected'),
    signInUnavailable: text('hosted.common.signInUnavailable'),
    signInChallenged: text('hosted.common.signInChallenged'),
    signInNotRemembered: text('hosted.common.signInNotRemembered'),
    rememberSignInHint: text('hosted.common.rememberSignInHint'),
    stravaFallback: text('hosted.picker.stravaFallback'),
    signInIncomplete: text('hosted.picker.signInIncomplete'),
    tagImportHistory: text('hosted.picker.tagImportHistory'),
    importExportLink: text('hosted.picker.importExportLink'),
    historySignInNote: text('hosted.picker.historySignInNote'),
    historyCopying: text('hosted.picker.historyCopying'),
    oauthRetry: text('hosted.picker.oauthRetry'),
    extensionStepBody: text('hosted.common.extensionStepBody'),
    computerStepBody: text('hosted.common.computerStepBody'),
    appStepBody: text('hosted.common.appStepBody'),
    openInApp: text('hosted.common.openInApp'),
    signInOnProviderPage: text('hosted.common.signInOnProviderPage'),
    continueWithProvider: text('hosted.common.continueWithProvider'),
  };
}

/** The Dravr sign-in extension's store listings, as the server embeds them. */
const STORE_URLS = {
  chrome: 'https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm',
  firefox: 'https://addons.mozilla.org/firefox/addon/dravr-sign-in/',
  edge: 'https://chromewebstore.google.com/detail/lojodaiaekobcgimklegldlgdijncofm',
};

/** A desktop browser that runs the extension, and one that cannot. */
const DESKTOP_CHROME =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';
const DESKTOP_FIREFOX = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:133.0) Gecko/20100101 Firefox/133.0';
const DESKTOP_SAFARI =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15';
const IPHONE_CHROME =
  'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1';
/** Opera has no store page here: the extension step shows only when the extension answers. */
const DESKTOP_OPERA =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 OPR/115.0.0.0';

/**
 * A stand-in for the extension's content script (`extensions/dravr-signin/bridge.js`):
 * it answers the page's bridge messages as the extension would. `installed`
 * can flip mid-test, as an athlete adding it does; `answer` is what a sign-in
 * run posts back; `signins` records each run's request; `pongAfterMs` delays
 * its answer to a ping.
 */
type FakeExtension = {
  installed: boolean;
  pongAfterMs?: number;
  answer: { type: 'signed_in'; provider: string; cookies: unknown[] } | { type: 'failed'; reason: string };
  signins: unknown[];
};

/** What the browser the page opens in brings: its user agent, the extension, the card's fallback. */
type Env = { userAgent?: string; extension?: FakeExtension; oauthFallback?: boolean };

/** The one COROS card the code-step tests pick. */
const COROS_CARDS = [
  {
    provider: 'sciotte_coros',
    display_name: PROVIDER,
    description: '',
    connected: false,
    kind: 'credentials',
    target: 'coros',
    consent_required: false,
    login_identifier: 'email',
  },
];

/** The page as its renderer serves it, with English strings and `cards` (one COROS card by default). */
function renderPage(page: Page, cards: unknown[] = COROS_CARDS, env: Env = {}): string {
  const values: Record<string, string> = {
    LANG: 'en',
    SIGNIN_EXTENSION_SCRIPT: readFileSync(path.join(TEMPLATES, 'signin_extension.js'), 'utf8'),
    EXTENSION_STORE_URLS: JSON.stringify(STORE_URLS),
    OAUTH_FALLBACK: env.oauthFallback ? 'true' : 'false',
    STRINGS_JSON: JSON.stringify(scriptStrings(page)),
    FLOW_EXPIRED_REASON: 'login_flow_expired',
    LOGIN_CHALLENGE_REASON: 'login_challenge',
    SIGN_IN_NOT_REMEMBERED_REASON: 'sign_in_not_remembered',
    CODE_REJECTED_REASON: 'code_rejected',
    STEP_IN_PROGRESS_REASON: 'sign_in_step_in_progress',
    CONSENT_REQUIRED: 'false',
    CONSENT_HIDDEN: ' hidden',
    PROVIDERS_JSON: JSON.stringify(cards),
    LINK_TOKEN: 'link-token',
    TARGET: 'coros',
    CHANNEL: 'telegram',
    TENANT: 'tenant-1',
    CHAT_SIG: 'sig-1',
    ID_TYPE: 'email',
    ID_AUTOCOMPLETE: 'email',
    ID_LABEL: text('hosted.common.emailLabel'),
    OTP_LABEL: fill(text('hosted.common.otpLabelNamed'), PROVIDER),
  };
  // The template is the artefact under test: its inline script only runs in a
  // browser, so the test serves it as the renderer would and drives that script.
  return readFileSync(path.join(TEMPLATES, `${page}.html`), 'utf8')
    .replace(/\{\{t:([A-Za-z.]+)\}\}/g, (_, key: string) => text(key))
    .replace(/\{\{([A-Z_]+)\}\}/g, (_, name: string) => values[name] ?? '');
}

/** One scripted answer of the sign-in API, by path. */
type Answer = { status: number; body: unknown };

let dom: JSDOM | null = null;

afterEach(() => {
  dom?.window.close();
  dom = null;
});

/**
 * Load `page` with its script running against `answers`, popped in order per
 * path; `cards` and `search` (extra query, such as an OAuth return's) default
 * to the code-step tests' one COROS card and none.
 */
function open(
  page: Page,
  answers: Record<string, Answer[] | ((body: unknown) => Answer | Promise<Answer>)>,
  cards?: unknown[],
  search = '',
  env: Env = {},
) {
  const calls: Array<{ path: string; body: unknown; keepalive?: boolean; authorization?: string }> = [];
  const navigations: string[] = [];
  const virtualConsole = new VirtualConsole();
  const reloads: number[] = [];
  dom = new JSDOM(renderPage(page, cards, env), {
    runScripts: 'dangerously',
    url: `https://hosted.test/providers/${page}?token=link-token${search}`,
    virtualConsole,
    beforeParse(window) {
      if (env.userAgent) {
        Object.defineProperty(window.navigator, 'userAgent', { value: env.userAgent, configurable: true });
      }
      (implForWrapper(window.location) as { reload: () => void }).reload = () => {
        reloads.push(1);
      };
      // jsdom's postMessage carries no source or origin, so the extension's
      // content script is stood in for here: it answers the page's bridge
      // messages, from this window on its origin, as bridge.js relays them.
      const extension = env.extension;
      window.postMessage = (message: {
        channel?: string;
        to?: string;
        session?: string;
        kind?: string;
        payload?: { type: string };
      }) => {
        if (!extension?.installed || message?.channel !== 'dravr-signin' || message.to !== 'extension') return;
        const reply = (kind: string, payload?: unknown, afterMs = 0) =>
          setTimeout(() => {
            window.dispatchEvent(
              new window.MessageEvent('message', {
                data: { channel: 'dravr-signin', to: 'page', session: message.session, kind, payload },
                source: window,
                origin: window.location.origin,
              }),
            );
          }, afterMs);
        if (message.kind === 'open') reply('opened');
        if (message.kind !== 'message' || !message.payload) return;
        if (message.payload.type === 'ping') reply('message', { type: 'pong', version: '0.3.0' }, extension.pongAfterMs);
        if (message.payload.type === 'signin') {
          extension.signins.push(message.payload);
          reply('message', extension.answer);
        }
      };
      (implForWrapper(window.location) as { assign: (url: string) => void }).assign = (url) => {
        navigations.push(url);
      };
      // A form the script submits navigates too: recorded as its method,
      // action and fields, so a POST that carries the session in its body
      // reads as one (carnet#1881).
      window.HTMLFormElement.prototype.submit = function submit(this: HTMLFormElement) {
        const fields = new URLSearchParams();
        for (const input of Array.from(this.elements) as HTMLInputElement[]) {
          if (input.name) fields.append(input.name, input.value);
        }
        navigations.push(`${this.method.toUpperCase()} ${this.getAttribute('action')} ${fields}`);
      };
      Object.assign(window, {
        fetch: async (
          url: string,
          init: { body: string; keepalive?: boolean; headers?: Record<string, string> },
        ) => {
          const queue = answers[url];
          const body: unknown = init.body === undefined ? undefined : JSON.parse(init.body);
          if (!queue || (Array.isArray(queue) && queue.length === 0)) {
            throw new Error(`no answer scripted for ${url}`);
          }
          calls.push({
            path: url,
            body,
            keepalive: init.keepalive,
            authorization: init.headers?.Authorization,
          });
          const answer = Array.isArray(queue) ? (queue.shift() as Answer) : await queue(body);
          return {
            ok: answer.status >= 200 && answer.status < 300,
            status: answer.status,
            text: async () => JSON.stringify(answer.body),
            json: async () => answer.body,
          };
        },
      });
    },
  });
  const document = dom.window.document;
  const byId = (id: string) => document.getElementById(id) as HTMLElement;
  const submit = (formId: string) =>
    byId(formId).dispatchEvent(new dom!.window.Event('submit', { bubbles: true, cancelable: true }));
  const visible = (id: string) => !byId(id).hidden;
  const hide = () => dom!.window.dispatchEvent(new dom!.window.Event('pagehide'));
  return { document, byId, submit, visible, calls, hide, navigations, reloads };
}

const LOGIN = '/api/providers/sciotte/login';
const SUBMIT = '/api/providers/sciotte/submit-otp';
const CANCEL = '/api/providers/sciotte/cancel';

async function reachCodeStep(page: Page, answers: Record<string, Answer[]>) {
  const view = open(page, { [LOGIN]: [{ status: 200, body: { status: 'otp_required' } }], ...answers });
  if (page === 'connect_hosted') {
    (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
  }
  expect(view.visible('phase-credentials')).toBe(true);
  (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
  (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
  view.submit('login-form');
  await vi.waitFor(() => expect(view.visible('phase-otp')).toBe(true));
  return view;
}

async function enterCode(view: ReturnType<typeof open>, code: string, until: () => void) {
  (view.byId('otp-code') as HTMLInputElement).value = code;
  view.submit('otp-form');
  await vi.waitFor(until);
}

describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — the code step', (page) => {
  it('stays on the code step when a code is refused, then connects on the right one', async () => {
    const view = await reachCodeStep(page, {
      [SUBMIT]: [
        { status: 200, body: { status: 'otp_required', reason: 'code_rejected' } },
        { status: 200, body: { status: 'connected', provider: 'sciotte_coros' } },
      ],
    });
    expect(view.visible('otp-error')).toBe(false);
    expect(view.byId('otp-label').textContent).toBe(fill(text('hosted.common.otpLabelNamed'), PROVIDER));

    await enterCode(view, '000000', () => expect(view.visible('otp-error')).toBe(true));
    expect(view.visible('phase-otp')).toBe(true);
    expect(view.byId('otp-error').textContent).toBe(CODE_REJECTED);
    const input = view.byId('otp-code') as HTMLInputElement;
    expect(input.value).toBe('');
    expect(view.document.activeElement).toBe(input);
    expect(input.getAttribute('aria-invalid')).toBe('true');
    expect(input.getAttribute('maxlength')).toBe('6');

    await enterCode(view, '246810', () => expect(view.visible('phase-success')).toBe(true));
    const attemptId = (view.calls[0].body as { attempt_id: string }).attempt_id;
    expect(attemptId).toMatch(/^[0-9a-f-]{32,36}$/);
    expect(view.calls.filter((c) => c.path === SUBMIT).map((c) => c.body)).toEqual([
      { code: '000000', attempt_id: attemptId },
      { code: '246810', attempt_id: attemptId },
    ]);
  });

  it('asks to start again when the sign-in lapsed', async () => {
    const view = await reachCodeStep(page, {
      [SUBMIT]: [
        {
          status: 400,
          body: { message: 'server prose', details: { reason: 'login_flow_expired' } },
        },
      ],
    });
    await enterCode(view, '246810', () => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(SIGN_IN_EXPIRED);
  });

  it('says the provider asked for a check when the sign-in was stopped at a challenge', async () => {
    const view = open(page, {
      [LOGIN]: [
        {
          status: 400,
          body: { message: 'server prose', details: { reason: 'login_challenge' } },
        },
      ],
    });
    if (page === 'connect_hosted') {
      (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    }
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(SIGN_IN_CHALLENGED);
  });
});

describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — a number match (carnet#1825)', (page) => {
  const SELECT = '/api/providers/sciotte/select-2fa';
  const NUMBER_MATCH = { status: 200, body: { status: 'number_match', number: '92' } };

  it('leaves the number for another method as the step after the poll in flight', async () => {
    const view = open(page, {
      [LOGIN]: [NUMBER_MATCH],
      // A poll answers the number while it shows; another method answers the chooser.
      [SELECT]: (body) =>
        (body as { option_id: string }).option_id === 'another_way'
          ? { status: 200, body: { status: 'two_factor_choice', options: [{ id: 'otp', label: 'Authenticator code' }] } }
          : NUMBER_MATCH,
    });
    if (page === 'connect_hosted') {
      (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    }
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
    await vi.waitFor(() => expect(view.calls.some((call) => call.path === SELECT)).toBe(true));
    expect(view.visible('phase-number-match')).toBe(true);
    expect(view.byId('another-way').textContent).toBe(text('hosted.common.useAnotherMethod'));

    view.byId('another-way').click();
    await vi.waitFor(() => expect(view.visible('phase-two-factor')).toBe(true));
    const steps = view.calls.filter((call) => call.path === SELECT).map((call) => (call.body as { option_id: string }).option_id);
    expect(steps[steps.length - 1]).toBe('another_way');
    expect(steps.filter((step) => step === 'another_way')).toHaveLength(1);
    expect(view.byId('two-factor-options').textContent).toContain('Authenticator code');
  });

  it('forgets another method a poll overtook, so a retry keeps polling its new number', async () => {
    let refusePoll: () => void = () => undefined;
    const polls: string[] = [];
    const view = open(page, {
      [LOGIN]: [NUMBER_MATCH, NUMBER_MATCH],
      // The first poll is held, then refused: the sign-in ends under it.
      // Every later step connects.
      [SELECT]: (body) => {
        polls.push((body as { option_id: string }).option_id);
        if (polls.length > 1) return { status: 200, body: { status: 'connected' } };
        return new Promise<Answer>((resolve) => {
          refusePoll = () => resolve({ status: 200, body: { status: 'failed' } });
        });
      },
    });
    const signIn = () => {
      if (page === 'connect_hosted') {
        (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
      }
      (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
      (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
      view.submit('login-form');
    };

    signIn();
    await vi.waitFor(() => expect(polls).toHaveLength(1));
    view.byId('another-way').click();
    refusePoll();
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));

    view.byId('retry-btn').click();
    signIn();
    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true));
    expect(polls).toEqual(['poll', 'poll']);
  });
});

describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — a look that gets no answer (carnet#2030)', (page) => {
  const SELECT = '/api/providers/sciotte/select-2fa';
  const NUMBER_MATCH = { status: 200, body: { status: 'number_match', number: '57' } };
  const STEP_RUNNING = { status: 409, body: { details: { reason: 'sign_in_step_in_progress' } } };
  const LAPSED = { status: 400, body: { details: { reason: 'login_flow_expired' } } };

  function signIn(answer: (look: number) => Answer) {
    let looks = 0;
    const view = open(page, {
      [LOGIN]: [NUMBER_MATCH, NUMBER_MATCH],
      [SELECT]: () => {
        looks += 1;
        return answer(looks);
      },
    });
    const submit = () => {
      if (page === 'connect_hosted') {
        (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
      }
      (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
      (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
      view.submit('login-form');
    };
    submit();
    return { view, looks: () => looks, signInAgain: submit };
  }

  // A phone drops the look when the athlete leaves for Google's prompt, and
  // the next one can meet the step still running: neither ends the sign-in.
  it('keeps the number and looks again until the sign-in connects', async () => {
    const { view, looks } = signIn((look) => {
      if (look === 1) throw new Error('the phone dropped the request');
      return look === 2 ? STEP_RUNNING : { status: 200, body: { status: 'connected' } };
    });

    await vi.waitFor(() => expect(looks()).toBe(2), { timeout: 5000 });
    expect(view.visible('phase-number-match')).toBe(true);
    expect(view.visible('phase-error')).toBe(false);
    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true), { timeout: 5000 });
    expect(looks()).toBe(3);
  }, 15000);

  it('still ends on a refusal the server gave', async () => {
    const { view, looks } = signIn((look) => {
      if (look === 1) throw new Error('the phone dropped the request');
      return LAPSED;
    });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true), { timeout: 5000 });
    expect(looks()).toBe(2);
  }, 15000);

  // The time to look again is counted from a sign-in's own first lost look.
  // One that ended after a lost look must not leave its clock running for
  // the sign-in retried on the same page.
  it('gives a retried sign-in its own time to look again', async () => {
    const { view, looks, signInAgain } = signIn((look) => {
      if (look === 1 || look === 3) throw new Error('the phone dropped the request');
      return look === 2 ? LAPSED : { status: 200, body: { status: 'connected' } };
    });
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true), { timeout: 5000 });

    // Later than the ended sign-in would have kept looking.
    const pageDate = dom!.window.Date;
    const later = pageDate.now() + 7 * 60 * 1000;
    pageDate.now = () => later;
    view.byId('retry-btn').click();
    signInAgain();

    await vi.waitFor(() => expect(looks()).toBe(3), { timeout: 5000 });
    expect(view.visible('phase-error')).toBe(false);
    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true), { timeout: 5000 });
    expect(looks()).toBe(4);
  }, 15000);
});

describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — a login whose answer the phone dropped (carnet#2051)', (page) => {
  const ANSWER = '/api/providers/sciotte/login-answer';
  const STEP_RUNNING = { status: 409, body: { details: { reason: 'sign_in_step_in_progress' } } };
  const LAPSED = { status: 400, body: { details: { reason: 'login_flow_expired' } } };

  function signIn(answer: (look: number) => Answer) {
    let looks = 0;
    const view = open(page, {
      [LOGIN]: () => {
        throw new Error('the phone dropped the login');
      },
      [ANSWER]: () => {
        looks += 1;
        return answer(looks);
      },
    });
    if (page === 'connect_hosted') {
      (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    }
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
    return { view, looks: () => looks };
  }

  // The athlete left for Google's prompt and the phone dropped the login. The
  // page asks for the login's answer by its own attempt, told to look again
  // while the login runs, and never sends the login twice.
  it('asks for the login answer by its attempt and shows the number it missed', async () => {
    const { view, looks } = signIn((look) =>
      look === 1 ? STEP_RUNNING : { status: 200, body: { status: 'number_match', number: '64' } },
    );

    await vi.waitFor(() => expect(looks()).toBe(2), { timeout: 8000 });
    await vi.waitFor(() => expect(view.visible('phase-number-match')).toBe(true));
    expect(view.byId('number-match-digit').textContent).toBe('64');
    const logins = view.calls.filter((call) => call.path === LOGIN);
    expect(logins).toHaveLength(1);
    const attemptId = (logins[0].body as { attempt_id: string }).attempt_id;
    const asked = view.calls.filter((call) => call.path === ANSWER).map((call) => call.body);
    expect(asked).toEqual([{ attempt_id: attemptId }, { attempt_id: attemptId }]);
  }, 20000);

  it('ends on the refusal the server gave for the lost login', async () => {
    const { view, looks } = signIn(() => LAPSED);

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true), { timeout: 8000 });
    expect(looks()).toBe(1);
  }, 15000);
});

describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — the phone prompt\'s choice (carnet#2052)', (page) => {
  // The service labels these options in English; the page words the two it
  // knows by id in the athlete's language, and keeps any other option's own
  // label, which can carry the provider's details.
  it('words the phone prompt and another method in the page language, other options as given', () => {
    const view = open(page, {
      [LOGIN]: [{
        status: 200,
        body: {
          status: 'two_factor_choice',
          options: [
            { id: 'app', label: 'Tap Yes on the prompt Google sent to your phone' },
            { id: 'another_way', label: 'Try another way' },
            { id: 'sms', label: 'Get a code at (•••) •••-••12' },
          ],
        },
      }],
    });
    if (page === 'connect_hosted') {
      (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    }
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');

    return vi.waitFor(() => {
      const labels = Array.from(view.byId('two-factor-options').querySelectorAll('button')).map((b) => b.textContent);
      expect(labels).toEqual([
        text('hosted.common.tapYes'),
        text('hosted.common.useAnotherMethod'),
        'Get a code at (•••) •••-••12',
      ]);
    });
  });
});

describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — leaving the page', (page) => {
  /** A cancel the server answers; a fresh queue for each test. */
  const cancelled = () => ({ [CANCEL]: [{ status: 200, body: { cancelled: true } }] });

  it('cancels the attempt its steps named, with a request that outlives the page', async () => {
    const view = await reachCodeStep(page, cancelled());
    const attemptId = (view.calls[0].body as { attempt_id: string }).attempt_id;

    view.hide();

    await vi.waitFor(() => expect(view.calls.some((c) => c.path === CANCEL)).toBe(true));
    const cancel = view.calls.find((c) => c.path === CANCEL)!;
    expect(cancel.body).toEqual({ attempt_id: attemptId });
    expect(cancel.keepalive).toBe(true);
    expect(cancel.authorization).toBe('Bearer link-token');
  });

  it('starts a fresh attempt once the old one is cancelled, and cancels it once', async () => {
    const view = await reachCodeStep(page, {
      ...cancelled(),
      [SUBMIT]: [{ status: 200, body: { status: 'otp_required' } }],
    });
    const first = (view.calls[0].body as { attempt_id: string }).attempt_id;
    view.hide();
    view.hide();

    await enterCode(view, '246810', () =>
      expect(view.calls.some((c) => c.path === SUBMIT)).toBe(true),
    );
    const next = (view.calls.find((c) => c.path === SUBMIT)!.body as { attempt_id: string }).attempt_id;
    expect(next).not.toBe(first);
    expect(view.calls.filter((c) => c.path === CANCEL)).toHaveLength(1);
  });

  it('sends no cancel when nothing is running', async () => {
    const view = open(page, {});
    view.hide();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(view.calls).toEqual([]);
  });
});

describe('connect_hosted — a Garmin grant whose history is needed (carnet#1472)', () => {
  /** The Garmin card as the picker serves it after a grant, its history in `state`. */
  const garminGrant = (state: 'needed', historySignIn = true) => [
    {
      provider: 'garmin',
      display_name: 'Garmin',
      description: '',
      connected: true,
      history_state: state,
      history_sign_in: historySignIn,
      archive_url: '/providers/connect/import?token=link-token&source=garmin_archive',
      migrate: false,
      kind: 'oauth',
      target: 'garmin',
      consent_required: false,
      login_identifier: 'email_or_username',
    },
  ];
  const historyNotice = `${fill(text('hosted.picker.historySignInNote'), 'Garmin')} ${fill(text('hosted.common.credentialsNote'), 'Garmin')}`;

  it('goes straight into the Garmin sign-in, in history mode, when the grant comes back', async () => {
    const view = open(
      'connect_hosted',
      { [LOGIN]: [{ status: 200, body: { status: 'connected', provider: 'sciotte_garmin' } }] },
      garminGrant('needed'),
      '&provider=garmin&success=true',
    );

    expect(view.visible('phase-credentials')).toBe(true);
    expect(view.visible('phase-picker')).toBe(false);
    expect(view.visible('phase-success')).toBe(false);
    expect(view.byId('cred-notice').textContent).toBe(historyNotice);

    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true));
    expect(view.calls[0].path).toBe(LOGIN);
    expect(view.byId('success-message').textContent).toBe(text('hosted.picker.historyCopying'));
  });

  it('opens the same sign-in in one tap on a card whose history is needed', () => {
    const view = open('connect_hosted', {}, garminGrant('needed'));
    const card = view.document.querySelector('.provider-card') as HTMLButtonElement;
    expect(card.disabled).toBe(false);

    card.click();

    expect(view.visible('phase-credentials')).toBe(true);
    expect(view.byId('cred-notice').textContent).toBe(historyNotice);
  });

  it('opens no sign-in on the return for a card the server names none for', () => {
    const view = open('connect_hosted', {}, garminGrant('needed', false), '&provider=garmin&success=true');
    expect(view.visible('phase-credentials')).toBe(false);
    expect(view.calls).toEqual([]);
  });

  it('leaves a card the server names no sign-in for inert to a tap', () => {
    const view = open('connect_hosted', {}, garminGrant('needed', false));
    const card = view.document.querySelector('.provider-card') as HTMLButtonElement;
    expect(card.disabled).toBe(true);
    card.click();
    expect(view.visible('phase-credentials')).toBe(false);
    expect(view.calls).toEqual([]);
  });
});

describe('connect_hosted — a sign-in-first card falls back to its OAuth (carnet#1477)', () => {
  /** The Strava card as the picker serves it while its sign-in goes first; `fallback` as the server sets it. */
  const stravaSignInFirst = (fallback: boolean) => [
    {
      provider: 'sciotte',
      display_name: 'Strava',
      description: '',
      connected: false,
      history_state: 'not_applicable',
      history_sign_in: false,
      migrate: false,
      kind: 'credentials',
      target: 'strava',
      consent_required: false,
      login_identifier: 'email',
      oauth_fallback: fallback,
    },
  ];
  /**
   * The picker's OAuth start: a form POST carrying its session, no URL token
   * (carnet#1881), saying the sign-in failed so a dead grant is authorized
   * rather than sent back to it (carnet#1667).
   */
  const OAUTH_INIT = 'POST /api/providers/connect/oauth-init token=link-token&provider=strava&sign_in_blocked=true';

  async function signIn(cards: unknown[], answer: Answer) {
    const view = open('connect_hosted', { [LOGIN]: [answer] }, cards);
    (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    expect(view.visible('phase-credentials')).toBe(true);
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
    await vi.waitFor(() => expect(view.calls).toHaveLength(1));
    return view;
  }

  it.each([
    ['sign_in_unavailable', 'hosted.common.signInUnavailable'],
    ['login_challenge', 'hosted.common.signInChallenged'],
  ])('says why when the sign-in answers %s, the Strava OAuth beside the retry', async (reason, key) => {
    const view = await signIn(stravaSignInFirst(true), {
      status: 400,
      body: { message: 'server prose', details: { reason } },
    });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(fill(text(key), 'Strava'));
    expect(view.navigations).toEqual([]);
    expect(view.visible('error-oauth')).toBe(true);
    expect(view.visible('retry-btn')).toBe(true);

    view.byId('error-oauth').click();
    expect(view.navigations).toEqual([OAUTH_INIT]);
  });

  it('keeps wrong credentials on the page, for another try, with the OAuth as the next way in', async () => {
    const view = await signIn(stravaSignInFirst(true), { status: 200, body: { status: 'failed', error: 'bad' } });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(fill(text('hosted.common.signInRejected'), 'Strava'));
    expect(view.navigations).toEqual([]);
    expect(view.visible('error-oauth')).toBe(true);
    expect(view.byId('error-oauth').textContent).toBe(fill(text('hosted.common.continueWithProvider'), 'Strava'));
    expect(view.visible('retry-btn')).toBe(true);

    view.byId('error-oauth').click();
    expect(view.navigations).toEqual([OAUTH_INIT]);
  });

  it('shows the failure on a card the server offers no fallback for', async () => {
    const view = await signIn(stravaSignInFirst(false), {
      status: 400,
      body: { message: 'server prose', details: { reason: 'sign_in_unavailable' } },
    });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(fill(text('hosted.common.signInUnavailable'), 'Strava'));
    expect(view.navigations).toEqual([]);
    expect(view.visible('error-oauth')).toBe(false);
  });

  it('never falls back from the sign-in a refused Strava grant opened', async () => {
    const view = open(
      'connect_hosted',
      {
        [LOGIN]: [{ status: 400, body: { message: 'server prose', details: { reason: 'sign_in_unavailable' } } }],
      },
      stravaSignInFirst(true),
      '&provider=strava&success=false',
    );
    expect(view.visible('phase-credentials')).toBe(true);
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.navigations).toEqual([]);
  });
});

describe('a Garmin sign-in ends connected, never on Garmin\'s own sign-in page', () => {
  /** The Garmin card as the picker serves it. */
  const garminCard = (connected: boolean) => [
    {
      provider: 'sciotte_garmin',
      display_name: 'Garmin',
      description: '',
      connected,
      history_state: 'not_applicable',
      history_sign_in: false,
      kind: 'credentials',
      target: 'garmin',
      consent_required: false,
      login_identifier: 'email_or_username',
      oauth_fallback: false,
    },
  ];
  const isOAuth = (url: string) => url.includes('/oauth-init') || url.includes('oauth2Confirm');

  function submit(view: ReturnType<typeof open>) {
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
  }

  it('the picker shows success after a Garmin sign-in and starts no authorization', async () => {
    const view = open(
      'connect_hosted',
      { [LOGIN]: [{ status: 200, body: { status: 'connected', provider: 'sciotte_garmin' } }] },
      garminCard(false),
    );
    (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    submit(view);

    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true));
    expect(view.navigations.filter(isOAuth)).toEqual([]);
  });

  it('the picker leaves a connected Garmin card inert', () => {
    const view = open('connect_hosted', {}, garminCard(true));
    const card = view.document.querySelector('.provider-card') as HTMLButtonElement;
    expect(card.disabled).toBe(true);
    card.click();
    expect(view.navigations).toEqual([]);
  });

  it('the hosted sign-in shows success after a Garmin sign-in and starts no authorization', async () => {
    const view = open('sciotte_link_login', {
      [LOGIN]: [{ status: 200, body: { status: 'connected', provider: 'sciotte_garmin' } }],
    });
    submit(view);

    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true));
    expect(view.navigations.filter(isOAuth)).toEqual([]);
  });
});


describe.each<Page>(['sciotte_link_login', 'connect_hosted'])('%s — the sign-in extension after a failed sign-in (carnet#1617)', (page) => {
  const CATALOGUE = '/api/providers/browser-signin';
  const HAND_OVER = '/api/providers/browser-signin/coros';
  const COROS_ENTRY = {
    provider: 'coros',
    login_url: 'https://www.coros.com/login',
    success_patterns: ['/admin'],
    cookie_domain: 'coros.com',
  };
  /** The catalogue, answered each time the page reads it: for the hint, then for each run. */
  const catalogueAnswers = (body: object): Answer[] => Array.from({ length: 4 }, () => ({ status: 200, body }));
  /** The page's provider as its strings name it: filled server-side on the sign-in page, by the script on the picker. */
  const named = (key: string) => fill(text(key), PROVIDER);
  /** The COROS card, with or without an OAuth to fall back to. */
  const corosCard = (fallback: boolean) => [{ ...COROS_CARDS[0], oauth_fallback: fallback }];
  const extension = (installed: boolean, answer?: FakeExtension['answer']): FakeExtension => ({
    installed,
    answer: answer ?? { type: 'signed_in', provider: 'coros', cookies: [{ name: 'CPL-coros-token', value: 'v' }] },
    signins: [],
  });
  /** The OAuth start each page falls back to, saying the sign-in failed where it names a provider. */
  const fallbackStart =
    page === 'sciotte_link_login'
      ? 'POST /api/providers/signin/oauth-init token=link-token&locale=en'
      : 'POST /api/providers/connect/oauth-init token=link-token&provider=coros&sign_in_blocked=true';

  function failedSignIn(answer: Answer, env: Env, more: Record<string, Answer[]> = {}) {
    const view = open(page, { [LOGIN]: [answer], ...more }, corosCard(Boolean(env.oauthFallback)), '', env);
    if (page === 'connect_hosted') {
      (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    }
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');
    return view;
  }

  const FAILURES: Array<[string, Answer, string]> = [
    ['turned down', { status: 200, body: { status: 'failed' } }, 'hosted.common.signInRejected'],
    ['unavailable', { status: 400, body: { details: { reason: 'sign_in_unavailable' } } }, 'hosted.common.signInUnavailable'],
    ['challenged', { status: 400, body: { details: { reason: 'login_challenge' } } }, 'hosted.common.signInChallenged'],
    ['lapsed', { status: 400, body: { details: { reason: 'login_flow_expired' } } }, 'hosted.common.signInExpired'],
  ];

  it.each(FAILURES)('a %s sign-in shows the extension step, never an OAuth start first', async (_kind, answer, key) => {
    const view = failedSignIn(answer, { userAgent: DESKTOP_CHROME, extension: extension(true), oauthFallback: true });

    await vi.waitFor(() => expect(view.visible('phase-extension')).toBe(true));
    expect(view.byId('extension-failure').textContent).toBe(key === 'hosted.common.signInExpired' ? text(key) : named(key));
    expect(view.byId('extension-body').textContent).toBe(named('hosted.common.extensionStepBody'));
    expect(view.navigations).toEqual([]);
    expect(view.visible('extension-oauth')).toBe(true);
    expect(view.byId('extension-oauth').textContent).toBe(named('hosted.common.continueWithProvider'));
    expect(view.visible('extension-retry')).toBe(true);
  });

  it('runs an installed extension, hands its session over and connects', async () => {
    const ext = extension(true);
    const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent: DESKTOP_CHROME, extension: ext }, {
      [CATALOGUE]: catalogueAnswers({ providers: [COROS_ENTRY], extension_store_urls: STORE_URLS }),
      [HAND_OVER]: [{ status: 200, body: { status: 'connected', provider: 'sciotte_coros' } }],
    });

    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    expect(view.byId('extension-run').textContent).toBe(named('hosted.common.signInOnProviderPage'));
    expect(view.visible('extension-install')).toBe(false);

    view.byId('extension-run').click();
    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true));
    expect(ext.signins).toEqual([
      {
        type: 'signin',
        provider: 'coros',
        loginUrl: COROS_ENTRY.login_url,
        successPatterns: COROS_ENTRY.success_patterns,
        cookieDomain: 'coros.com',
      },
    ]);
    const handOver = view.calls.find((c) => c.path === HAND_OVER)!;
    expect(handOver.authorization).toBe('Bearer link-token');
    expect(handOver.body).toMatchObject({
      cookies: [{ name: 'CPL-coros-token', value: 'v' }],
      tos_consent: false,
      consents: [],
    });
    expect(view.calls.find((c) => c.path === CATALOGUE)!.authorization).toBe('Bearer link-token');
  });

  it('says which boxes to tick before the sign-in, only where the catalogue names a remember-me cookie', async () => {
    const step = async (entry: object) => {
      const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent: DESKTOP_CHROME, extension: extension(true) }, {
        [CATALOGUE]: catalogueAnswers({ providers: [entry], extension_store_urls: STORE_URLS }),
      });
      await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
      await vi.waitFor(() => expect(view.calls.some((c) => c.path === CATALOGUE)).toBe(true));
      await new Promise((resolve) => setTimeout(resolve, 0));
      return view;
    };

    const asked = await step({ ...COROS_ENTRY, remember_cookie: 'REMEMBER' });
    await vi.waitFor(() => expect(asked.visible('extension-remember')).toBe(true));
    expect(asked.byId('extension-remember').textContent).toBe(named('hosted.common.rememberSignInHint'));

    const plain = await step(COROS_ENTRY);
    expect(plain.visible('extension-remember')).toBe(false);
  });

  it('a hand-over the provider was not asked to remember says what to tick and keeps the extension on offer', async () => {
    const ext = extension(true);
    const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent: DESKTOP_CHROME, extension: ext, oauthFallback: true }, {
      [CATALOGUE]: catalogueAnswers({ providers: [{ ...COROS_ENTRY, remember_cookie: 'REMEMBER' }], extension_store_urls: STORE_URLS }),
      [HAND_OVER]: [
        { status: 400, body: { details: { reason: 'sign_in_not_remembered' } } },
        { status: 200, body: { status: 'connected', provider: 'sciotte_coros' } },
      ],
    });
    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    view.byId('extension-run').click();

    await vi.waitFor(() => expect(view.byId('extension-failure').textContent).toBe(named('hosted.common.signInNotRemembered')));
    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    // The failure names the boxes: the hint does not say it twice.
    expect(view.visible('extension-remember')).toBe(false);

    view.byId('extension-run').click();
    await vi.waitFor(() => expect(view.visible('phase-success')).toBe(true));
    expect(ext.signins).toHaveLength(2);
  });

  it('offers the store when the extension is absent, and its run once it is added', async () => {
    const ext = extension(false);
    const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent: DESKTOP_FIREFOX, extension: ext });

    await vi.waitFor(() => expect(view.visible('extension-install')).toBe(true));
    const install = view.byId('extension-install') as HTMLAnchorElement;
    expect(install.href).toBe(STORE_URLS.firefox);
    expect(install.target).toBe('_blank');
    // The ask names the browser it is added to, literally.
    expect(install.textContent).toBe(fill(text('hosted.common.installExtensionFor'), 'Firefox'));
    expect(install.textContent).toContain('Firefox');
    expect(view.visible('extension-installed')).toBe(true);
    expect(view.visible('extension-run')).toBe(false);
    // No OAuth on a card with none to fall back to: the retry stays.
    expect(view.visible('extension-oauth')).toBe(false);
    expect(view.visible('extension-retry')).toBe(true);

    ext.installed = true;
    view.byId('extension-installed').click();
    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    expect(view.visible('extension-install')).toBe(false);
    expect(view.reloads).toEqual([]);
  });

  it('reloads the picker, never the burned sign-in link, when an added extension still does not answer', async () => {
    const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent: DESKTOP_CHROME, extension: extension(false) });
    await vi.waitFor(() => expect(view.visible('extension-installed')).toBe(true));

    view.byId('extension-installed').click();
    await new Promise((resolve) => setTimeout(resolve, 900));
    expect(view.reloads).toEqual(page === 'connect_hosted' ? [1] : []);
  });

  it.each([
    ['Safari', DESKTOP_SAFARI],
    ['Opera', DESKTOP_OPERA],
    ['a phone', IPHONE_CHROME],
  ])('skips the step on %s without the extension: the failure, the OAuth beside the retry', async (_name, userAgent) => {
    const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent, extension: extension(false), oauthFallback: true });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.visible('phase-extension')).toBe(false);
    expect(view.visible('error-oauth')).toBe(true);
    view.byId('error-oauth').click();
    expect(view.navigations).toEqual([fallbackStart]);
  });

  // carnet#2206: Opera runs the extension from Chrome's store, and the page
  // told an athlete who had it that the browser could not.
  it('runs the extension an Opera already has, and never says the browser cannot', async () => {
    const ext = extension(true, { type: 'failed', provider: 'coros', reason: 'cancelled' });
    const view = open(page, { [LOGIN]: [{ status: 200, body: { status: 'failed' } }], [CATALOGUE]: catalogueAnswers({ providers: [COROS_ENTRY] }) }, corosCard(true), '', {
      userAgent: DESKTOP_OPERA,
      extension: ext,
      oauthFallback: true,
    });
    // The page asks the extension as it loads.
    await new Promise((resolve) => setTimeout(resolve, 50));
    if (page === 'connect_hosted') {
      (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    }
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');

    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    expect(view.visible('extension-install')).toBe(false);

    view.byId('extension-run').click();
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(ext.signins).toHaveLength(1);
    expect(view.visible('error-computer-body'), 'bug: an Opera whose extension ran was told it cannot run it').toBe(false);
  });

  it('offers the run once the extension answers after the failure is already on screen', async () => {
    const view = failedSignIn(
      { status: 400, body: { details: { reason: 'login_challenge' } } },
      { userAgent: DESKTOP_OPERA, extension: { ...extension(true), pongAfterMs: 400 }, oauthFallback: true },
    );
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.visible('error-computer-body')).toBe(true);

    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    expect(view.visible('phase-error'), 'bug: an Opera whose extension answered late was told it cannot run it').toBe(false);
    expect(view.byId('extension-failure').textContent).toBe(named('hosted.common.signInChallenged'));
  });

  // On a phone the provider's app can take the OAuth consent and hand the
  // return to the default browser: the page left in the chat asks, once back
  // in the foreground, whether the provider connected, and goes on to the
  // success page, which opens the tenant's bot (carnet#2061).
  it('goes on to the success an OAuth finished in another browser made, once back in the foreground', async () => {
    const CONNECTED = '/api/providers/signin/connected';
    const view = failedSignIn(
      { status: 200, body: { status: 'failed' } },
      { userAgent: IPHONE_CHROME, oauthFallback: true },
      { [CONNECTED]: [{ status: 200, body: { connected: false } }, { status: 200, body: { connected: true } }] },
    );
    const asked = () => view.calls.filter((call) => call.path === CONNECTED);
    const backInForeground = () => {
      Object.defineProperty(view.document, 'visibilityState', { value: 'visible', configurable: true });
      view.document.dispatchEvent(new dom!.window.Event('visibilitychange'));
    };
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));

    // No OAuth started: coming back asks nothing.
    backInForeground();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(asked()).toEqual([]);

    // An OAuth abandoned in the provider's app leaves the failure on screen.
    view.byId('error-oauth').click();
    backInForeground();
    await vi.waitFor(() => expect(asked()).toHaveLength(1));
    expect(asked()[0].body).toMatchObject({ target: 'coros' });
    expect(asked()[0].authorization).toBe('Bearer link-token');
    expect(view.visible('phase-error')).toBe(true);

    // One that connected elsewhere takes the page to its success.
    backInForeground();
    const success =
      page === 'sciotte_link_login' ? '/providers/signin/success' : '/providers/connect/success';
    await vi.waitFor(
      () =>
        expect(view.navigations).toContain(
          `${success}?channel=telegram&target=coros&locale=en&tenant=tenant-1&chat_sig=sig-1`,
        ),
      { timeout: 3000 },
    );
  });

  // An athlete in a chat's in-app browser on a phone, whose provider put a
  // captcha in front of the sign-in, reads why before any provider page: the
  // failure is said first, the OAuth one tap away.
  it.each([
    ['could not complete', 'sign_in_unavailable', 'hosted.common.signInUnavailable', DESKTOP_SAFARI],
    ['met a challenge', 'login_challenge', 'hosted.common.signInChallenged', IPHONE_CHROME],
  ])('says why where no extension can run and the sign-in %s, never a silent OAuth start', async (_kind, reason, key, userAgent) => {
    const view = failedSignIn({ status: 400, body: { details: { reason } } }, { userAgent, oauthFallback: true });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(named(key));
    expect(view.navigations).toEqual([]);
    expect(view.visible('phase-extension')).toBe(false);
    expect(view.visible('error-oauth')).toBe(true);
    expect(view.visible('retry-btn')).toBe(true);

    view.byId('error-oauth').click();
    expect(view.navigations).toEqual([fallbackStart]);
  });

  // Where no extension runs, the page says to use it on a computer
  // (carnet#2192), and the OAuth leads. The Dravr app comes after it, for the
  // athlete who has it (carnet#2065).
  it('says to use the extension on a computer on an iPhone, the app after the OAuth', async () => {
    const view = failedSignIn(
      { status: 400, body: { details: { reason: 'login_challenge' } } },
      { userAgent: IPHONE_CHROME, oauthFallback: true },
    );

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.visible('error-app'), 'bug: an iPhone was not offered the app').toBe(true);
    expect(view.byId('error-app').getAttribute('href')).toBe('dravr://connect/coros');
    expect(view.byId('error-app').textContent).toBe(text('hosted.common.openInApp'));
    expect(view.byId('error-app-body').textContent).toBe(named('hosted.common.appStepBody'));
    expect(view.visible('error-oauth')).toBe(true);
    expect(view.visible('error-computer-body'), 'bug: a phone was not told about the extension').toBe(true);
    expect(view.byId('error-computer-body').textContent).toBe(named('hosted.common.computerStepBody'));
    expect(view.byId('error-oauth').className, 'bug: the app took the lead from the OAuth').toContain('btn-primary');
    expect(view.byId('error-app').className).toContain('btn-secondary');
  });

  it('says to use the extension on a computer on desktop Safari, and offers no app', async () => {
    const view = failedSignIn(
      { status: 400, body: { details: { reason: 'login_challenge' } } },
      { userAgent: DESKTOP_SAFARI, oauthFallback: true },
    );

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.visible('error-app'), 'bug: a desktop browser was offered the app').toBe(false);
    expect(view.visible('error-app-body')).toBe(false);
    expect(view.visible('error-computer-body'), 'bug: Safari was not told where the extension runs').toBe(true);
    expect(view.byId('error-oauth').className).toContain('btn-primary');
  });

  it('offers neither a computer nor the app when the link itself lapsed', async () => {
    const view = failedSignIn({ status: 401, body: {} }, { userAgent: IPHONE_CHROME, oauthFallback: true });

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.visible('error-app'), 'bug: a lapsed link offered the app').toBe(false);
    expect(view.visible('error-computer-body'), 'bug: a lapsed link sent the athlete to a computer').toBe(false);
  });

  it('goes on to the OAuth once the extension failed, and never offers it again', async () => {
    const ext = extension(true, { type: 'failed', reason: 'closed' });
    const view = failedSignIn(
      { status: 200, body: { status: 'failed' } },
      { userAgent: DESKTOP_CHROME, extension: ext, oauthFallback: true },
      {
        [CATALOGUE]: catalogueAnswers({ providers: [COROS_ENTRY] }),
        [LOGIN]: [{ status: 200, body: { status: 'failed' } }],
      },
    );
    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));

    view.byId('extension-run').click();
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(ext.signins).toHaveLength(1);
    expect(view.calls.some((c) => c.path === HAND_OVER)).toBe(false);
    expect(view.visible('error-oauth')).toBe(true);
    expect(view.navigations).toEqual([]);

    view.byId('error-oauth').click();
    expect(view.navigations).toEqual([fallbackStart]);
  });

  it('keeps only the retry when the extension failed on a card with no OAuth', async () => {
    const ext = extension(true, { type: 'failed', reason: 'timeout' });
    const view = failedSignIn(
      { status: 200, body: { status: 'failed' } },
      { userAgent: DESKTOP_CHROME, extension: ext },
      { [CATALOGUE]: catalogueAnswers({ providers: [COROS_ENTRY] }) },
    );
    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));

    view.byId('extension-run').click();
    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.visible('error-oauth')).toBe(false);
    expect(view.visible('retry-btn')).toBe(true);
    expect(view.navigations).toEqual([]);
  });

  it('retries the credentials from the step', async () => {
    const view = failedSignIn({ status: 200, body: { status: 'failed' } }, { userAgent: DESKTOP_CHROME, extension: extension(true) });
    await vi.waitFor(() => expect(view.visible('phase-extension')).toBe(true));

    view.byId('extension-retry').click();
    expect(view.visible('phase-credentials')).toBe(true);
    expect((view.byId('password') as HTMLInputElement).value).toBe('');
  });

  it('says only that a dead link is dead', async () => {
    const view = failedSignIn(
      { status: 401, body: {} },
      { userAgent: DESKTOP_CHROME, extension: extension(true), oauthFallback: true },
    );

    await vi.waitFor(() => expect(view.visible('phase-error')).toBe(true));
    expect(view.byId('error-message').textContent).toBe(text('hosted.error.invalidLink'));
    expect(view.visible('error-oauth')).toBe(false);
  });
});

describe('connect_hosted — a history sign-in offers the extension, never an OAuth (carnet#1617)', () => {
  const garminHistory = [
    {
      provider: 'garmin',
      display_name: 'Garmin',
      description: '',
      connected: true,
      history_state: 'needed',
      history_sign_in: true,
      kind: 'oauth',
      target: 'garmin',
      consent_required: false,
      login_identifier: 'email_or_username',
      oauth_fallback: true,
    },
  ];

  it('shows the extension step with the retry and no OAuth', async () => {
    const ext: FakeExtension = { installed: true, answer: { type: 'failed', reason: 'closed' }, signins: [] };
    const view = open('connect_hosted', { [LOGIN]: [{ status: 200, body: { status: 'failed' } }] }, garminHistory, '', {
      userAgent: DESKTOP_CHROME,
      extension: ext,
    });
    (view.document.querySelector('.provider-card') as HTMLButtonElement).click();
    expect(view.visible('phase-credentials')).toBe(true);
    (view.byId('email') as HTMLInputElement).value = 'athlete@example.com';
    (view.byId('password') as HTMLInputElement).value = 'not-a-real-password';
    view.submit('login-form');

    await vi.waitFor(() => expect(view.visible('extension-run')).toBe(true));
    expect(view.visible('extension-oauth')).toBe(false);
    expect(view.visible('extension-retry')).toBe(true);
  });
});

// The hosted pages' script cannot import the web app's package, so it repeats
// its rule for the browsers the extension can be added to: two artefacts
// nothing at runtime joins, compared here on the same user agents.
describe('the hosted script names the same extension browsers as the web app (carnet#1617)', () => {
  const AGENTS = [
    DESKTOP_CHROME,
    DESKTOP_FIREFOX,
    DESKTOP_SAFARI,
    DESKTOP_OPERA,
    IPHONE_CHROME,
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.2903.70',
    'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0',
    'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
    'Mozilla/5.0 (Android 14; Mobile; rv:133.0) Gecko/133.0 Firefox/133.0',
    'Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
    '',
  ];

  it('agrees with signinExtensionBrowser on every agent', () => {
    // The script under test is the template file the server embeds.
    const page = new JSDOM(
      `<script>${readFileSync(path.join(TEMPLATES, 'signin_extension.js'), 'utf8')}</script>`,
      { runScripts: 'dangerously' },
    );
    const hosted = (page.window as unknown as { DravrSigninExtension: { browserKind: (ua: string) => string | null } })
      .DravrSigninExtension;
    for (const agent of AGENTS) {
      expect(hosted.browserKind(agent), `the hosted script reads ${agent || 'an empty agent'} differently`).toBe(
        signinExtensionBrowser(agent),
      );
    }
    expect(AGENTS.map((agent) => hosted.browserKind(agent)).filter(Boolean), 'bug: the agents name no browser').toEqual([
      'chrome',
      'firefox',
      'edge',
      'firefox',
    ]);
    page.window.close();
  });

  it('shows each browser under the brand the web app shows it as', () => {
    const page = new JSDOM(
      `<script>${readFileSync(path.join(TEMPLATES, 'signin_extension.js'), 'utf8')}</script>`,
      { runScripts: 'dangerously' },
    );
    const hosted = (page.window as unknown as { DravrSigninExtension: { browserName: (kind: string) => string } })
      .DravrSigninExtension;
    const kinds = Object.keys(SIGNIN_EXTENSION_BROWSER_NAMES) as Array<keyof typeof SIGNIN_EXTENSION_BROWSER_NAMES>;
    expect(kinds, 'bug: the web app names no browser').toHaveLength(3);
    for (const kind of kinds) {
      expect(hosted.browserName(kind), `the hosted script names ${kind} differently`).toBe(
        SIGNIN_EXTENSION_BROWSER_NAMES[kind],
      );
    }
    page.window.close();
  });
});

// The hosted pages' script repeats the web app's rule for the devices the
// Dravr app signs in on, and its link to the app's sign-in: two artefacts
// nothing at runtime joins, compared here on the same inputs.
describe('the hosted script offers the Dravr app where the web app does (carnet#2065)', () => {
  const AGENTS = [
    DESKTOP_CHROME,
    DESKTOP_FIREFOX,
    DESKTOP_SAFARI,
    DESKTOP_OPERA,
    IPHONE_CHROME,
    'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
    'Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
    '',
  ];
  const TARGETS: SciotteTarget[] = ['strava', 'garmin', 'trainingpeaks', 'coros'];

  function hostedScript() {
    // The script under test is the template file the server embeds.
    const page = new JSDOM(
      `<script>${readFileSync(path.join(TEMPLATES, 'signin_extension.js'), 'utf8')}</script>`,
      { runScripts: 'dangerously' },
    );
    const hosted = (
      page.window as unknown as {
        DravrSigninExtension: {
          appDevice: (ua: string, maxTouchPoints?: number) => boolean;
          appConnectLink: (target: string) => string;
        };
      }
    ).DravrSigninExtension;
    return { page, hosted };
  }

  it('agrees with dravrAppDevice on every agent', () => {
    const { page, hosted } = hostedScript();
    for (const agent of AGENTS) {
      expect(hosted.appDevice(agent), `the hosted script reads ${agent || 'an empty agent'} differently`).toBe(
        dravrAppDevice(agent),
      );
    }
    expect(AGENTS.filter((agent) => hosted.appDevice(agent)), 'bug: the agents name no iPhone or iPad').toEqual([
      IPHONE_CHROME,
      AGENTS[6],
    ]);
    // An iPad whose Safari presents as a Mac, and the Mac itself.
    for (const touchPoints of [0, 5]) {
      expect(hosted.appDevice(DESKTOP_SAFARI, touchPoints), `touch points ${touchPoints} read differently`).toBe(
        dravrAppDevice(DESKTOP_SAFARI, touchPoints),
      );
    }
    expect(hosted.appDevice(DESKTOP_SAFARI, 5), 'bug: an iPad in desktop mode was read as a Mac').toBe(true);
    page.window.close();
  });

  it('links each provider to the same app sign-in as dravrAppConnectLink', () => {
    const { page, hosted } = hostedScript();
    for (const target of TARGETS) {
      expect(hosted.appConnectLink(target), `the hosted script links ${target} differently`).toBe(
        dravrAppConnectLink(target),
      );
    }
    page.window.close();
  });
});
