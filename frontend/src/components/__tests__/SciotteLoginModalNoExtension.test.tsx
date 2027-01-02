// ABOUTME: A failed provider sign-in where no extension runs says to use it on a computer (carnet#2192), and never links into the Dravr app (carnet#2217)
// ABOUTME: Pins the computer step's browsers and its absence on desktop Chrome, and that no `dravr://` link is on the failure

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import SciotteLoginModal from '../SciotteLoginModal';
import { ThemeProvider } from '../../hooks/useTheme';
import { i18n } from '@pierre/i18n';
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
  android:
    'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
  safari:
    'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15',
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

describe('SciotteLoginModal — a failed sign-in where no extension runs', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    browserSigninCatalog.mockResolvedValue({ providers: [], extension_store_urls: {} });
    sciotteLogin.mockResolvedValue({ status: 'failed', error: 'Garmin asked for an extra security check' });
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  // Safari answers a `dravr://` link with "the address is invalid" where the
  // app is not installed, and a page cannot tell whether it is.
  it.each(['garmin', 'coros'] as const)('puts no link into the Dravr app on an iPhone after a failed %s sign-in', async (target) => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.iphone);
    renderModal(target, vi.fn());
    await failSignIn();

    const oauth = await screen.findByTestId('sciotte-oauth-fallback');
    expect(oauth.className, 'bug: the OAuth does not lead where no extension runs').toMatch(/btn-primary/);
    expect(document.querySelector('a[href^="dravr:"]'), 'bug: a phone was sent to an app it may not have').toBeNull();
    expect(screen.queryByTestId('sciotte-extension-step'), 'bug: a phone was offered the extension').toBeNull();
  });

  it.each(['iphone', 'android', 'safari'] as const)('says to use the extension on a computer on %s', async (device) => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS[device]);
    renderModal('garmin', vi.fn());
    await failSignIn();

    expect(await screen.findByTestId('sciotte-computer-step')).toHaveTextContent(
      i18n.t('app.signInOnComputerBody', { provider: 'Garmin' }),
    );
  });

  it('does not send desktop Chrome to a computer', async () => {
    vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(AGENTS.chrome);
    renderModal('garmin', vi.fn());
    await failSignIn();

    await screen.findByTestId('sciotte-oauth-fallback');
    expect(screen.queryByTestId('sciotte-computer-step'), 'bug: desktop Chrome was sent to a computer').toBeNull();
  });
});
