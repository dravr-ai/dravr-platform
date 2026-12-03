// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A sign-in asks the boxes its connect offers inside it, under any required notice, and carries the ticks (carnet#1157, carnet#1390, carnet#1953)
// ABOUTME: Pins the credential login body, the extension hand-over, the own-Strava-app and fallback authorizations, a retry keeping the ticks and a reopening clearing them

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { connectConsentBoxes, connectConsentCopy } from '@pierre/shared-constants';
import { i18n } from '@pierre/i18n';
import type { ConnectConsents, SciotteTarget } from '@pierre/shared-types';
import SciotteLoginModal from '../SciotteLoginModal';
import { ThemeProvider } from '../../hooks/useTheme';
import type { ConnectConsentOffer } from '../../utils/pendingConnectConsents';

const sciotteLogin = vi.fn();
const authorizeUrl = vi.fn((provider: string) => `/api/oauth/authorize/${provider}`);
const browserSigninCatalog = vi.fn();
const browserSignin = vi.fn();
const detectSigninExtension = vi.fn();
const signInWithExtension = vi.fn();

vi.mock('../../services/api', () => ({
  oauthApi: {
    sciotteLogin: (...args: unknown[]) => sciotteLogin(...args),
    sciotteSelect2FA: vi.fn(),
    sciotteSubmitOTP: vi.fn(),
    sciotteCancel: vi.fn().mockResolvedValue({ cancelled: false }),
    authorizeUrl: (...args: unknown[]) => authorizeUrl(...(args as [string])),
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
// The own-app setup, reduced to the Save that resumes the Strava authorization.
vi.mock('../OAuthAppSetupModal', () => ({
  default: ({ isOpen, onSaved }: { isOpen: boolean; onSaved: () => void }) =>
    isOpen ? (
      <button type="button" onClick={onSaved}>
        own-app-save
      </button>
    ) : null,
}));

const GARMIN = {
  provider: 'garmin',
  login_url: 'https://sso.garmin.com/portal/sso/en-US/sign-in',
  success_patterns: ['/app'],
  cookie_domain: 'garmin.com',
};
const COOKIES = [{ name: 'SESSIONID', value: 'v', domain: 'connect.garmin.com', path: '/', secure: true, http_only: true }];
const TP_NOTICE = 'I understand that TrainingPeaks could suspend my account, and I accept that risk.';

/** Garmin's own two boxes, as the server serves them on the Garmin card. */
const GARMIN_SERVED: ConnectConsents = { keys: ['garmin', 'garmin_workout_transfer'], as_relay: false };
/** The Garmin AI box alone, worded for the relay, as the server serves it on a relay's card. */
const RELAY_SERVED: ConnectConsents = { keys: ['garmin'], as_relay: true };

/** The boxes a card serves (`connect_consents`), as the cards hand them to the sign-in. */
function offerFor(
  served: ConnectConsents,
  providerName: string,
  audience: 'athlete' | 'coach' = 'athlete',
): ConnectConsentOffer {
  return { consents: connectConsentBoxes(served), copy: connectConsentCopy(served.as_relay), providerName, audience };
}

const GARMIN_OFFER = offerFor(GARMIN_SERVED, 'Garmin');
const STRAVA_OFFER = offerFor(RELAY_SERVED, 'Strava');
const TP_OFFER = offerFor(RELAY_SERVED, 'TrainingPeaks');

interface ModalOptions {
  target?: SciotteTarget;
  offer?: ConnectConsentOffer | null;
  consentRequired?: boolean;
  onFallBackToOAuth?: (consents: readonly string[]) => void;
  isOpen?: boolean;
}

function modal({
  target = 'garmin',
  offer = GARMIN_OFFER,
  consentRequired = false,
  onFallBackToOAuth,
  isOpen = true,
}: ModalOptions = {}) {
  return (
    <ThemeProvider>
      <SciotteLoginModal
        isOpen={isOpen}
        onClose={vi.fn()}
        onConnected={vi.fn()}
        target={target}
        consentRequired={consentRequired}
        offer={offer}
        onFallBackToOAuth={onFallBackToOAuth}
      />
    </ThemeProvider>
  );
}

async function logIn(user: ReturnType<typeof userEvent.setup>, identifier: RegExp | string = /email/i) {
  await user.type(await screen.findByLabelText(identifier), 'athlete@example.com');
  await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
  await user.click(screen.getByRole('button', { name: 'Log In' }));
}

describe('SciotteLoginModal — the boxes a Garmin connect offers', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sciotteLogin.mockResolvedValue({ status: 'failed', error: 'stop here' });
    browserSigninCatalog.mockResolvedValue({ providers: [GARMIN] });
    detectSigninExtension.mockResolvedValue(null);
  });

  it('shows both boxes unticked before the credentials, titled, with no Optional marker beside no notice', async () => {
    render(modal());

    const fields = await screen.findByTestId('sciotte-offered-consents');
    expect(within(fields).getByTestId('connect-consent-garmin')).not.toBeChecked();
    expect(within(fields).getByTestId('connect-consent-garmin_workout_transfer')).not.toBeChecked();
    expect(within(fields).getByRole('heading', { name: 'Before you connect Garmin' })).toBeInTheDocument();
    expect(within(fields).queryByTestId('connect-consent-optional')).not.toBeInTheDocument();
    expect(
      fields.compareDocumentPosition(screen.getByLabelText(/email/i)) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the boxes come before the credentials',
    ).toBeTruthy();
  });

  it("sends the boxes ticked with the credential login, in the offer's order", async () => {
    const user = userEvent.setup();
    render(modal());
    await user.click(await screen.findByTestId('connect-consent-garmin_workout_transfer'));
    await user.click(screen.getByTestId('connect-consent-garmin'));
    await logIn(user);

    expect(sciotteLogin).toHaveBeenCalledTimes(1);
    expect(sciotteLogin.mock.calls[0][0]).toMatchObject({
      target: 'garmin',
      consents: ['garmin', 'garmin_workout_transfer'],
    });
  });

  it('sends no consent when none was ticked', async () => {
    const user = userEvent.setup();
    render(modal());
    await logIn(user);

    expect(sciotteLogin).toHaveBeenCalledTimes(1);
    expect(sciotteLogin.mock.calls[0][0]).not.toHaveProperty('consents');
  });

  it('keeps the ticks through a refused sign-in and its retry', async () => {
    const user = userEvent.setup();
    render(modal());
    await user.click(await screen.findByTestId('connect-consent-garmin'));
    await logIn(user);
    await user.click(await screen.findByRole('button', { name: i18n.t('chat.tryAgain') }));

    expect(await screen.findByTestId('connect-consent-garmin')).toBeChecked();
    await user.clear(screen.getByLabelText(/email/i));
    await user.clear(screen.getByLabelText('Password'));
    await logIn(user);
    expect(sciotteLogin).toHaveBeenCalledTimes(2);
    expect(sciotteLogin.mock.calls[1][0]).toMatchObject({ consents: ['garmin'] });
  });

  it('asks afresh on each opening', async () => {
    const user = userEvent.setup();
    const { rerender } = render(modal());
    await user.click(await screen.findByTestId('connect-consent-garmin'));

    rerender(modal({ isOpen: false }));
    rerender(modal());

    expect(await screen.findByTestId('connect-consent-garmin')).not.toBeChecked();
  });

  it('hands the boxes ticked to the OAuth a failed sign-in falls back to', async () => {
    const onFallBackToOAuth = vi.fn();
    const user = userEvent.setup();
    render(modal({ onFallBackToOAuth }));
    await user.click(await screen.findByTestId('connect-consent-garmin'));
    await logIn(user);
    await user.click(await screen.findByTestId('sciotte-oauth-fallback'));

    expect(onFallBackToOAuth).toHaveBeenCalledWith(['garmin']);
  });

  it('waits for the athlete before the extension while boxes are on offer, then sends the ticks with it', async () => {
    detectSigninExtension.mockResolvedValue('0.1.0');
    signInWithExtension.mockResolvedValue(COOKIES);
    browserSignin.mockResolvedValue({ status: 'connected', provider: 'sciotte_garmin' });
    const user = userEvent.setup();
    render(modal());

    const start = await screen.findByTestId('sciotte-extension-signin');
    // The card puts the extension first, but never before the boxes are seen.
    expect(signInWithExtension).not.toHaveBeenCalled();
    await user.click(screen.getByTestId('connect-consent-garmin_workout_transfer'));
    await user.click(start);

    await vi.waitFor(() =>
      expect(browserSignin).toHaveBeenCalledWith('garmin', COOKIES, {
        tosConsent: false,
        consents: ['garmin_workout_transfer'],
        signal: expect.any(AbortSignal),
      }),
    );
  });

  it('shows no boxes when the connect has none left to ask', async () => {
    render(modal({ offer: null }));

    expect(await screen.findByLabelText(/email/i)).toBeInTheDocument();
    expect(screen.queryByTestId('sciotte-offered-consents')).not.toBeInTheDocument();
  });
});

// A Garmin watch's workouts that intervals.icu, Strava or TrainingPeaks relay
// wait for the Garmin AI consent, which the relay's connect offers as one box.
describe('SciotteLoginModal — the Garmin AI box a relay offers (carnet#1953)', () => {
  const assign = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    sciotteLogin.mockResolvedValue({ status: 'failed', error: 'stop here' });
    browserSigninCatalog.mockResolvedValue({ providers: [] });
    detectSigninExtension.mockResolvedValue(null);
    vi.stubGlobal('location', { ...window.location, assign });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('puts the box under the TrainingPeaks notice, marked Optional, and sends it beside the accepted notice', async () => {
    const user = userEvent.setup();
    render(modal({ target: 'trainingpeaks', offer: TP_OFFER, consentRequired: true }));

    const notice = await screen.findByRole('note');
    const fields = screen.getByTestId('sciotte-offered-consents');
    expect(
      notice.compareDocumentPosition(fields) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the required notice comes first, then the optional box',
    ).toBeTruthy();
    expect(within(fields).getByTestId('connect-consent-optional')).toHaveTextContent('Optional');
    expect(within(fields).getByRole('group', { name: /Garmin workouts through TrainingPeaks/ })).toBeInTheDocument();
    expect(within(fields).queryByTestId('connect-consent-garmin_workout_transfer')).not.toBeInTheDocument();

    await user.type(screen.getByLabelText('Username'), 'coach-account');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByLabelText(TP_NOTICE));
    await user.click(within(fields).getByTestId('connect-consent-garmin'));
    await user.click(screen.getByRole('button', { name: 'Log In' }));

    expect(sciotteLogin).toHaveBeenCalledTimes(1);
    expect(sciotteLogin.mock.calls[0][0]).toMatchObject({
      target: 'trainingpeaks',
      tos_consent: true,
      consents: ['garmin'],
    });
  });

  it('never lets the optional box stand in for the required notice', async () => {
    const user = userEvent.setup();
    render(modal({ target: 'trainingpeaks', offer: TP_OFFER, consentRequired: true }));

    await user.type(await screen.findByLabelText('Username'), 'coach-account');
    await user.type(screen.getByLabelText('Password'), 'not-a-real-password');
    await user.click(screen.getByTestId('connect-consent-garmin'));

    expect(screen.getByRole('button', { name: 'Log In' })).toBeDisabled();
  });

  it('asks the box on the Strava choice of ways in, and sends it with the email login', async () => {
    const user = userEvent.setup();
    render(modal({ target: 'strava', offer: STRAVA_OFFER }));

    const fields = await screen.findByTestId('sciotte-offered-consents');
    expect(within(fields).getByRole('heading', { name: 'Garmin workouts through Strava' })).toBeInTheDocument();
    await user.click(within(fields).getByTestId('connect-consent-garmin'));
    await user.click(screen.getByRole('button', { name: 'Log in with Strava email' }));
    await logIn(user);

    expect(sciotteLogin).toHaveBeenCalledTimes(1);
    expect(sciotteLogin.mock.calls[0][0]).toMatchObject({ target: 'strava', consents: ['garmin'] });
  });

  it("carries the box ticked on to the authorization through the athlete's own Strava app", async () => {
    const user = userEvent.setup();
    render(modal({ target: 'strava', offer: STRAVA_OFFER }));
    await user.click(await screen.findByTestId('connect-consent-garmin'));
    await user.click(screen.getByRole('button', { name: 'Use my own Strava OAuth app' }));
    await user.click(screen.getByRole('button', { name: 'own-app-save' }));

    expect(authorizeUrl).toHaveBeenCalledWith('strava', { consents: ['garmin'] });
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/strava');
  });

  it("carries no consent through the athlete's own Strava app when none was ticked", async () => {
    const user = userEvent.setup();
    render(modal({ target: 'strava', offer: STRAVA_OFFER }));
    await user.click(await screen.findByRole('button', { name: 'Use my own Strava OAuth app' }));
    await user.click(screen.getByRole('button', { name: 'own-app-save' }));

    expect(authorizeUrl).toHaveBeenCalledWith('strava', {});
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/strava');
  });

  it('tells a coach the box covers their own workouts', async () => {
    render(modal({ target: 'strava', offer: offerFor(RELAY_SERVED, 'Strava', 'coach') }));

    expect(await screen.findByTestId('connect-consent-coach-note')).toHaveTextContent(
      'This covers the workouts you record yourself.',
    );
  });
});
