// ABOUTME: carnet#2065 — a failed provider sign-in on an iPhone or iPad offers the Dravr app, which signs in on the provider's own page
// ABOUTME: Pins the app step's link per provider, its place above the OAuth and the retry, and its absence on a desktop browser

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import SciotteLoginModal from '../SciotteLoginModal';
import { ThemeProvider } from '../../hooks/useTheme';
import type { SciotteTarget } from '@pierre/shared-types';

const sciotteLogin = vi.fn();
const browserSigninCatalog = vi.fn();

vi.mock('../../services/api', () => ({
  oauthApi: {
    sciotteLogin: (...args: unknown[]) => sciotteLogin(...args),
    sciotteSelect2FA: vi.fn(),
    sciotteSubmitOTP: vi.fn(),
    sciotteCancel: vi.fn().mockResolvedValue({ cancelled: false }),
    authorizeUrl: vi.fn(),
    browserSigninCatalog: (...args: unknown[]) => browserSigninCatalog(...args),
    browserSignin: vi.fn(),
  },
}));
vi.mock('../../utils/signinExtension', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../utils/signinExtension')>();
  return { ...actual, detectSigninExtension: vi.fn().mockResolvedValue(null), signInWithExtension: vi.fn() };
});
vi.mock('../OAuthAppSetupModal', () => ({ default: () => null }));

const AGENTS = {
  iphone:
    'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
  chrome:
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
};

function renderModal(target: SciotteTarget, onFallBackToOAuth?: () => void) {
  render(
    <ThemeProvider>
      <SciotteLoginModal isOpen onClose={vi.fn()} onConnected={vi.fn()} target={target} onFallBackToOAuth={onFallBackToOAuth} />
    </ThemeProvider>,
  );
}

async function failSignIn() {
  const user = userEvent.setup();
  await user.type(await screen.findByLabelText(/email/i), 'athlete@example.com');
  await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
  await user.click(screen.getByRole('button', { name: 'Log In' }));
}

describe('SciotteLoginModal — the Dravr app after a failed sign-in on an iPhone', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    browserSigninCatalog.mockResolvedValue({ providers: [], extension_store_urls: {} });
    sciotteLogin.mockResolvedValue({ status: 'failed', error: 'Garmin asked for an extra security check' });
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('links the app to the provider it failed on, ahead of the OAuth', async () => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.iphone);
    renderModal('garmin', vi.fn());
    await failSignIn();

    const open = await screen.findByTestId('sciotte-app-open');
    expect(open.getAttribute('href'), 'bug: the app step links somewhere else').toBe('dravr://connect/garmin');
    expect(screen.queryByTestId('sciotte-extension-step'), 'bug: a phone was offered the extension').toBeNull();
    const oauth = screen.getByTestId('sciotte-oauth-fallback');
    expect(
      open.compareDocumentPosition(oauth) & Node.DOCUMENT_POSITION_FOLLOWING,
      'bug: the OAuth came before the app step',
    ).toBeTruthy();
    expect(oauth.className, 'bug: the OAuth kept the primary place beside the app step').not.toMatch(/btn-primary/);
  });

  it('links the app by the provider key the sign-in routes use', async () => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.iphone);
    renderModal('coros');
    await failSignIn();

    expect((await screen.findByTestId('sciotte-app-open')).getAttribute('href')).toBe('dravr://connect/coros');
  });

  it('offers no app step on a desktop browser', async () => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.chrome);
    renderModal('garmin', vi.fn());
    await failSignIn();

    await screen.findByTestId('sciotte-oauth-fallback');
    expect(screen.queryByTestId('sciotte-app-step'), 'bug: a desktop browser was offered the app').toBeNull();
  });
});
