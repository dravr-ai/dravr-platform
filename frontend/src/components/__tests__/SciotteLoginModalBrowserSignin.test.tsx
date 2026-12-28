// ABOUTME: carnet#1617 — a failed provider sign-in offers the Dravr extension before the OAuth: run it where installed, its store page where the browser can add it
// ABOUTME: Pins the credentials first, every failure's extension step, installed/absent/unsupported browsers, a failed run leading to the OAuth, and the retry

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { i18n } from '@pierre/i18n';
import SciotteLoginModal from '../SciotteLoginModal';
import { ThemeProvider } from '../../hooks/useTheme';
import type { SciotteTarget } from '@pierre/shared-types';

const sciotteLogin = vi.fn();
const sciotteSubmitOTP = vi.fn();
const browserSigninCatalog = vi.fn();
const browserSignin = vi.fn();
const detectSigninExtension = vi.fn();
const signInWithExtension = vi.fn();

vi.mock('../../services/api', () => ({
  oauthApi: {
    sciotteLogin: (...args: unknown[]) => sciotteLogin(...args),
    sciotteSelect2FA: vi.fn(),
    sciotteSubmitOTP: (...args: unknown[]) => sciotteSubmitOTP(...args),
    sciotteCancel: vi.fn().mockResolvedValue({ cancelled: false }),
    authorizeUrl: vi.fn(),
    browserSigninCatalog: (...args: unknown[]) => browserSigninCatalog(...args),
    browserSignin: (...args: unknown[]) => browserSignin(...args),
  },
}));
vi.mock('../../utils/signinExtension', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../utils/signinExtension')>();
  return {
    ...actual,
    detectSigninExtension: (...args: unknown[]) => detectSigninExtension(...args),
    signInWithExtension: (...args: unknown[]) => signInWithExtension(...args),
  };
});
vi.mock('../OAuthAppSetupModal', () => ({ default: () => null }));

const GARMIN = {
  provider: 'garmin',
  login_url: 'https://sso.garmin.com/portal/sso/en-US/sign-in',
  success_patterns: ['/app'],
  cookie_domain: 'garmin.com',
};
// Stand-ins for the store pages the server serves: the client links whatever
// the catalog names, and never writes a store's address itself.
const STORE_URLS = {
  chrome: 'https://store.test/chrome/dravr-sign-in',
  firefox: 'https://store.test/firefox/dravr-sign-in',
  edge: 'https://store.test/edge/dravr-sign-in',
};
const CATALOG = { providers: [GARMIN], extension_store_urls: STORE_URLS };

const refusal = (reason: string) => ({
  response: { status: 400, data: { code: 'InvalidInput', message: 'x', details: { reason } } },
});
const COOKIES = [{ name: 'SESSIONID', value: 'v', domain: 'connect.garmin.com', path: '/', secure: true, http_only: true }];

const AGENTS = {
  chrome:
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
  edge: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.2903.70',
  firefox: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:133.0) Gecko/20100101 Firefox/133.0',
  safari:
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15',
  opera:
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 OPR/116.0.0.0',
};

// The extension's button, by its own label: it names the provider's page and
// never reads « Continue with … », the OAuth button's label.
const runLabel = () => i18n.t('app.signInOnProviderPage', { provider: 'Garmin' });

interface RenderOptions {
  onConnected?: () => void;
  target?: SciotteTarget;
  consentRequired?: boolean;
  historyMode?: boolean;
  onFallBackToOAuth?: () => void;
}

function renderModal({
  onConnected = vi.fn(),
  target = 'garmin',
  consentRequired = false,
  historyMode = false,
  onFallBackToOAuth,
}: RenderOptions = {}) {
  const view = render(
    <ThemeProvider>
      <SciotteLoginModal
        isOpen
        onClose={vi.fn()}
        onConnected={onConnected}
        target={target}
        consentRequired={consentRequired}
        historyMode={historyMode}
        onFallBackToOAuth={onFallBackToOAuth}
      />
    </ThemeProvider>,
  );
  return { onConnected, unmount: view.unmount };
}

/** Sign in with the credentials form, which the provider answers as mocked. */
async function logIn(user = userEvent.setup(), identifier: RegExp | string = /email/i) {
  await user.type(await screen.findByLabelText(identifier), 'athlete@example.com');
  await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
  await user.click(screen.getByRole('button', { name: 'Log In' }));
}

/** The extension's step, once a failed sign-in shows it: its run button. */
const runButton = () => screen.findByTestId('sciotte-extension-signin');

describe('SciotteLoginModal — the sign-in extension after a failed sign-in', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.chrome);
    browserSigninCatalog.mockResolvedValue(CATALOG);
    sciotteLogin.mockResolvedValue({ status: 'failed', error: 'Invalid email or password' });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('opens on the credentials and never starts or offers the extension before a failure', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    renderModal();

    await screen.findByLabelText(/email/i);
    await vi.waitFor(() => expect(detectSigninExtension).toHaveBeenCalledTimes(1));
    await act(async () => {});
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    expect(signInWithExtension).not.toHaveBeenCalled();
  });

  it("offers no extension on Strava's choice of ways in either", async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    renderModal({ target: 'strava' });

    await screen.findByRole('button', { name: 'Log in with Strava email' });
    await act(async () => {});
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    expect(signInWithExtension).not.toHaveBeenCalled();
  });

  // Every way the credentials fail lands on the same step.
  const failures: Array<[string, () => void, (user: ReturnType<typeof userEvent.setup>) => Promise<void>]> = [
    ['a turned-down sign-in', () => {}, async () => {}],
    ['a sign-in that could not complete', () => sciotteLogin.mockRejectedValue(refusal('sign_in_unavailable')), async () => {}],
    ['a provider challenge', () => sciotteLogin.mockRejectedValue(refusal('login_challenge')), async () => {}],
    ['a lapsed sign-in', () => sciotteLogin.mockRejectedValue(refusal('login_flow_expired')), async () => {}],
    [
      'a refused code step',
      () => {
        sciotteLogin.mockResolvedValue({ status: 'otp_required' });
        sciotteSubmitOTP.mockRejectedValue(refusal('login_flow_expired'));
      },
      async (user) => {
        await user.type(await screen.findByPlaceholderText(/code/i), '123456');
        await user.click(screen.getByRole('button', { name: /verify/i }));
      },
    ],
  ];
  for (const [name, arrange, more] of failures) {
    it(`offers the installed extension after ${name}, the OAuth beside it as the secondary way`, async () => {
      detectSigninExtension.mockResolvedValue('0.3.0');
      arrange();
      const onFallBackToOAuth = vi.fn();
      renderModal({ onFallBackToOAuth });
      const user = userEvent.setup();

      await logIn(user);
      await more(user);

      const run = await runButton();
      expect(run).toHaveTextContent(runLabel());
      expect(run).toHaveClass('btn-primary');
      const oauth = screen.getByTestId('sciotte-oauth-fallback');
      expect(oauth).toHaveClass('btn-secondary');
      expect(run.compareDocumentPosition(oauth) & Node.DOCUMENT_POSITION_FOLLOWING, 'the extension, then the OAuth').toBeTruthy();
      expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument();
      expect(signInWithExtension).not.toHaveBeenCalled();
      expect(onFallBackToOAuth).not.toHaveBeenCalled();
    });
  }

  it('says which boxes to tick before the sign-in, only where the catalog names a remember-me cookie', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    browserSigninCatalog.mockResolvedValue({ ...CATALOG, providers: [{ ...GARMIN, remember_cookie: 'CASRMC' }] });
    const { unmount } = renderModal();
    await logIn();
    await runButton();
    expect(screen.getByTestId('sciotte-extension-remember')).toHaveTextContent(
      i18n.t('hosted.common.rememberSignInHint').split('{0}').join('Garmin'),
    );
    unmount();

    browserSigninCatalog.mockResolvedValue(CATALOG);
    renderModal();
    await logIn();
    await runButton();
    expect(screen.queryByTestId('sciotte-extension-remember')).toBeNull();
  });

  it('a hand-over Garmin was not asked to remember says what to tick and runs again', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    browserSigninCatalog.mockResolvedValue({ ...CATALOG, providers: [{ ...GARMIN, remember_cookie: 'CASRMC' }] });
    signInWithExtension.mockResolvedValue(COOKIES);
    browserSignin.mockRejectedValueOnce(refusal('sign_in_not_remembered'));
    browserSignin.mockResolvedValueOnce({ status: 'connected', provider: 'sciotte_garmin' });
    const { onConnected } = renderModal();
    const user = userEvent.setup();
    await logIn(user);
    await user.click(await runButton());

    const refused = i18n.t('hosted.common.signInNotRemembered').split('{0}').join('Garmin');
    expect(await screen.findByText(refused)).toBeInTheDocument();
    const again = await runButton();
    // The refusal names the boxes: the hint does not say it twice.
    expect(screen.queryByTestId('sciotte-extension-remember')).toBeNull();

    await user.click(again);
    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1));
    expect(signInWithExtension).toHaveBeenCalledTimes(2);
  });

  it('says which boxes to tick again when a retried sign-in fails after the refusal that named them', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    browserSigninCatalog.mockResolvedValue({ ...CATALOG, providers: [{ ...GARMIN, remember_cookie: 'CASRMC' }] });
    signInWithExtension.mockResolvedValue(COOKIES);
    browserSignin.mockRejectedValueOnce(refusal('sign_in_not_remembered'));
    renderModal();
    const user = userEvent.setup();
    await logIn(user);
    await user.click(await runButton());
    await runButton();
    expect(screen.queryByTestId('sciotte-extension-remember')).toBeNull();

    await user.click(screen.getByRole('button', { name: /try again/i }));
    await user.click(await screen.findByRole('button', { name: 'Log In' }));
    await runButton();
    expect(screen.getByTestId('sciotte-extension-remember')).toBeInTheDocument();
  });

  it('connects the provider with the cookies the extension hands over', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    signInWithExtension.mockResolvedValue(COOKIES);
    browserSignin.mockResolvedValue({ status: 'connected', provider: 'sciotte_garmin' });
    const { onConnected } = renderModal();
    const user = userEvent.setup();
    await logIn(user);

    await user.click(await runButton());

    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1));
    expect(signInWithExtension).toHaveBeenCalledWith(GARMIN, expect.any(AbortSignal));
    expect(browserSignin).toHaveBeenCalledWith('garmin', COOKIES, {
      tosConsent: false,
      signal: expect.any(AbortSignal),
    });
  });

  it('hands the accepted notice over to the extension it runs', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    browserSigninCatalog.mockResolvedValue({ ...CATALOG, providers: [{ ...GARMIN, provider: 'trainingpeaks' }] });
    signInWithExtension.mockResolvedValue(COOKIES);
    browserSignin.mockResolvedValue({ status: 'connected', provider: 'sciotte_trainingpeaks' });
    const { onConnected } = renderModal({ target: 'trainingpeaks', consentRequired: true });
    const user = userEvent.setup();
    await user.click(
      await screen.findByLabelText('I understand that TrainingPeaks could suspend my account, and I accept that risk.'),
    );
    await logIn(user, 'Username');

    await user.click(await runButton());

    await vi.waitFor(() => expect(onConnected).toHaveBeenCalledTimes(1));
    expect(browserSignin).toHaveBeenCalledWith('trainingpeaks', COOKIES, {
      tosConsent: true,
      signal: expect.any(AbortSignal),
    });
  });

  for (const reason of ['closed', 'declined']) {
    it(`lands on the failure with the OAuth leading when the extension ends ${reason}, never offering it again`, async () => {
      detectSigninExtension.mockResolvedValue('0.3.0');
      const { ExtensionSignInError } = await import('../../utils/signinExtension');
      signInWithExtension.mockRejectedValue(new ExtensionSignInError(reason));
      const onFallBackToOAuth = vi.fn();
      renderModal({ onFallBackToOAuth });
      const user = userEvent.setup();
      await logIn(user);

      await user.click(await runButton());

      const oauth = await screen.findByTestId('sciotte-oauth-fallback');
      expect(oauth).toHaveClass('btn-primary');
      expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
      expect(screen.queryByLabelText(/email/i)).toBeNull();
      expect(browserSignin).not.toHaveBeenCalled();
      await user.click(oauth);
      expect(onFallBackToOAuth).toHaveBeenCalledTimes(1);
    });
  }

  it('leads to the OAuth when the extension sign-in fails, and its retry never offers the extension again', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    signInWithExtension.mockResolvedValue(COOKIES);
    browserSignin.mockRejectedValue(refusal('sign_in_unavailable'));
    const onFallBackToOAuth = vi.fn();
    renderModal({ onFallBackToOAuth });
    const user = userEvent.setup();
    await logIn(user);
    await user.click(await runButton());

    expect(await screen.findByTestId('sciotte-oauth-fallback')).toHaveClass('btn-primary');
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();

    await user.click(screen.getByRole('button', { name: /try again/i }));
    await user.clear(await screen.findByLabelText(/email/i));
    await user.clear(screen.getByLabelText('Password'));
    await logIn(user);

    expect(await screen.findByTestId('sciotte-oauth-fallback')).toHaveClass('btn-primary');
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    expect(signInWithExtension).toHaveBeenCalledTimes(1);
    expect(onFallBackToOAuth).not.toHaveBeenCalled();
  });

  it('names the Dravr extension beside its run, not only the provider page it opens', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    renderModal({ onFallBackToOAuth: vi.fn() });
    await logIn();

    await runButton();
    const step = screen.getByTestId('sciotte-extension-step');
    expect(step).toHaveTextContent(i18n.t('app.signInExtensionStepBody', { provider: 'Garmin' }));
    expect(step).toHaveTextContent(i18n.t('app.signInOnProviderPageHint', { provider: 'Garmin' }));
  });

  // COROS and TrainingPeaks have no OAuth, a full pool leaves none, and a
  // history copy cannot come through one: the extension, then the retry.
  it('offers the extension where the card has no OAuth, a history copy included, ending at the retry', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    renderModal({ historyMode: true });
    await logIn();

    expect(await runButton()).toHaveClass('btn-primary');
    expect(screen.queryByTestId('sciotte-oauth-fallback')).toBeNull();
    expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument();
  });

  const browsers: Array<[keyof typeof STORE_URLS, string, string]> = [
    ['chrome', AGENTS.chrome, 'Chrome'],
    ['edge', AGENTS.edge, 'Edge'],
    ['firefox', AGENTS.firefox, 'Firefox'],
  ];
  for (const [browser, agent, browserName] of browsers) {
    it(`links ${browser}'s store page, in a new tab, where the extension is absent`, async () => {
      vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(agent);
      detectSigninExtension.mockResolvedValue(null);
      renderModal({ onFallBackToOAuth: vi.fn() });
      await logIn();

      const install = await screen.findByTestId('sciotte-extension-install');
      expect(install).toHaveAttribute('href', STORE_URLS[browser]);
      expect(install).toHaveAttribute('target', '_blank');
      expect(install).toHaveAttribute('rel', 'noopener noreferrer');
      // The ask names the browser it is added to, literally: "for Chrome".
      expect(install).toHaveTextContent(i18n.t('app.installSigninExtensionFor', { browser: browserName }));
      expect(install).toHaveTextContent(browserName);
      expect(screen.getByTestId('sciotte-extension-step')).toHaveTextContent(
        i18n.t('app.signInExtensionStepBody', { provider: 'Garmin' }),
      );
      expect(screen.getByTestId('sciotte-oauth-fallback')).toHaveClass('btn-secondary');
    });
  }

  it('offers no extension in a browser that cannot have it: the OAuth leads', async () => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.safari);
    detectSigninExtension.mockResolvedValue(null);
    renderModal({ onFallBackToOAuth: vi.fn() });
    await logIn();

    expect(await screen.findByTestId('sciotte-oauth-fallback')).toHaveClass('btn-primary');
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    expect(browserSigninCatalog).not.toHaveBeenCalled();
  });

  // Opera has no store page here, yet runs an extension added from Chrome's:
  // the window never tells that athlete their browser cannot run it.
  it('never says the browser cannot run an extension that answers, before or after its run fails', async () => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.opera);
    detectSigninExtension.mockResolvedValue('0.3.0');
    signInWithExtension.mockRejectedValue(new Error('closed'));
    const user = userEvent.setup();
    renderModal({ onFallBackToOAuth: vi.fn() });

    await logIn(user);
    const run = await runButton();
    expect(screen.queryByTestId('sciotte-computer-step')).toBeNull();
    await user.click(run);

    await screen.findByTestId('sciotte-oauth-fallback');
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    expect(
      screen.queryByTestId('sciotte-computer-step'),
      'bug: a browser whose extension just ran was told it cannot run it',
    ).toBeNull();
  });

  it('offers no store link when the server serves no store page, nor a run for a provider it has no page for', async () => {
    detectSigninExtension.mockResolvedValue(null);
    browserSigninCatalog.mockResolvedValue({ providers: [GARMIN] });
    const { unmount } = renderModal({ onFallBackToOAuth: vi.fn() });
    await logIn();
    await vi.waitFor(() => expect(screen.getByTestId('sciotte-oauth-fallback')).toHaveClass('btn-primary'));
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    unmount();

    detectSigninExtension.mockResolvedValue('0.3.0');
    browserSigninCatalog.mockResolvedValue({ ...CATALOG, providers: [] });
    renderModal({ onFallBackToOAuth: vi.fn() });
    await logIn();
    await vi.waitFor(() => expect(screen.getByTestId('sciotte-oauth-fallback')).toHaveClass('btn-primary'));
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
  });

  it('keeps the failure on screen when the catalog answers with no provider list', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    browserSigninCatalog.mockResolvedValue({});
    renderModal({ onFallBackToOAuth: vi.fn() });
    await logIn();
    await vi.waitFor(() => expect(screen.getByTestId('sciotte-oauth-fallback')).toHaveClass('btn-primary'));
    expect(screen.queryByTestId('sciotte-extension-step')).toBeNull();
    expect(screen.getByRole('button', { name: /try again/i })).toBeInTheDocument();
  });

  it("runs the extension once « I've added it » finds it", async () => {
    detectSigninExtension.mockResolvedValue(null);
    signInWithExtension.mockReturnValue(new Promise(() => {}));
    renderModal();
    const user = userEvent.setup();
    await logIn(user);
    const added = await screen.findByTestId('sciotte-extension-installed');
    expect(added).toHaveTextContent(i18n.t('app.signinExtensionInstalled'));

    detectSigninExtension.mockResolvedValue('0.3.0');
    await user.click(added);

    await vi.waitFor(() => expect(signInWithExtension).toHaveBeenCalledWith(GARMIN, expect.any(AbortSignal)));
  });

  it("reloads the page when « I've added it » still finds nothing", async () => {
    const reload = vi.fn();
    vi.stubGlobal('location', { ...window.location, reload });
    detectSigninExtension.mockResolvedValue(null);
    renderModal();
    const user = userEvent.setup();
    await logIn(user);

    await user.click(await screen.findByTestId('sciotte-extension-installed'));

    await vi.waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
    expect(signInWithExtension).not.toHaveBeenCalled();
  });

  it('asks the extension again when the athlete comes back to the page, and offers its run once it answers', async () => {
    detectSigninExtension.mockResolvedValue(null);
    renderModal({ onFallBackToOAuth: vi.fn() });
    await logIn();
    await screen.findByTestId('sciotte-extension-install');
    const asked = detectSigninExtension.mock.calls.length;

    detectSigninExtension.mockResolvedValue('0.3.0');
    act(() => {
      window.dispatchEvent(new Event('focus'));
    });

    expect(await runButton()).toHaveClass('btn-primary');
    expect(detectSigninExtension.mock.calls.length).toBeGreaterThan(asked);
    expect(screen.getByTestId('sciotte-oauth-fallback')).toHaveClass('btn-secondary');
    expect(signInWithExtension).not.toHaveBeenCalled();
  });

  it('stops looking for the extension when the window goes away', async () => {
    detectSigninExtension.mockReturnValue(new Promise(() => {}));
    const { unmount } = renderModal();
    const [signal] = detectSigninExtension.mock.calls[0] as [AbortSignal];
    expect(signal.aborted).toBe(false);

    unmount();

    expect(signal.aborted).toBe(true);
  });

  it('abandons a sign-in in progress when the window goes away', async () => {
    detectSigninExtension.mockResolvedValue('0.3.0');
    signInWithExtension.mockReturnValue(new Promise(() => {}));
    const { unmount } = renderModal();
    const user = userEvent.setup();
    await logIn(user);
    await user.click(await runButton());
    await vi.waitFor(() => expect(signInWithExtension).toHaveBeenCalledTimes(1));
    const [, signal] = signInWithExtension.mock.calls[0] as [unknown, AbortSignal];

    unmount();

    expect(signal.aborted).toBe(true);
  });
});
