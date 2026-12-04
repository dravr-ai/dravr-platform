// ABOUTME: Tests the one connect path Settings and the onboarding and coach cards share: a tap, every step it opens, and a connect's return
// ABOUTME: Covers the plan's way in, reconnects, the sign-in's OAuth fallback, own app then notice, Intervals.icu, the offered boxes and the grant or refusal answer
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { ConnectConsents, ExtendedProviderStatus } from '@pierre/shared-types';
import ProviderConnectDialogs from '../ProviderConnectDialogs';
import { useProviderConnect, type ConnectRefusal } from '../useProviderConnect';
import { OAUTH_RESULT_FRESH_MS, OAUTH_RESULT_KEY } from '../../../utils/oauthReturn';

const authorizeUrl = vi.fn((provider: string) => `/api/oauth/authorize/${provider}`);
const track = vi.fn();
// A connect goes to the server's launch route in this tab
// (`startOAuthInThisTab`); a fallback opens it in a new one.
const assign = vi.fn();

vi.mock('../../../services/api', () => ({
  oauthApi: { authorizeUrl: (...args: unknown[]) => authorizeUrl(...(args as [string])) },
}));
vi.mock('../../../services/analytics', () => ({ track: (...args: unknown[]) => track(...args) }));

// The sign-in, reduced to what the path hands it: its target, notice, history
// mode, the boxes it asks (`offer`), and the ways out it is given — a landing,
// a close, and a fallback with nothing ticked or every offered box ticked.
vi.mock('../../SciotteLoginModal', () => ({
  default: ({
    isOpen,
    target,
    consentRequired,
    historyMode,
    onClose,
    onConnected,
    onFallBackToOAuth,
    offer,
  }: {
    isOpen: boolean;
    target: string;
    consentRequired?: boolean;
    historyMode?: boolean;
    onClose: () => void;
    onConnected: () => void;
    onFallBackToOAuth?: (consents: readonly string[]) => void;
    offer?: { consents: readonly { key: string }[]; providerName: string; audience: string } | null;
  }) => {
    const offered = (offer?.consents ?? []).map((consent) => consent.key);
    return isOpen ? (
      <div
        data-testid="sciotte-modal"
        data-consent={String(Boolean(consentRequired))}
        data-history-mode={String(Boolean(historyMode))}
        data-offer={offered.join(',')}
        data-offer-provider={offer?.providerName ?? ''}
        data-offer-audience={offer?.audience ?? ''}
      >
        {target}
        <button type="button" data-testid="sign-in-connected" onClick={onConnected}>
          connected
        </button>
        <button type="button" data-testid="sign-in-close" onClick={onClose}>
          close
        </button>
        {onFallBackToOAuth && (
          <>
            <button type="button" data-testid="sign-in-unavailable" onClick={() => onFallBackToOAuth([])}>
              unavailable
            </button>
            <button type="button" data-testid="sign-in-unavailable-ticked" onClick={() => onFallBackToOAuth(offered)}>
              unavailable, boxes ticked
            </button>
          </>
        )}
      </div>
    ) : null;
  },
}));
// The Intervals.icu dialog, reduced to whether it was handed the
// authorization, whether a key linked there replaces one, the boxes its
// connect carries, and its landing.
vi.mock('../../IntervalsIcuLinkModal', () => ({
  default: ({
    isOpen,
    onAuthorize,
    replacesAuthorization,
    consents,
    onConnected,
  }: {
    isOpen: boolean;
    onAuthorize?: () => void;
    replacesAuthorization: boolean;
    consents?: readonly string[];
    onConnected: () => void;
  }) =>
    isOpen ? (
      <div
        data-testid="intervals-modal"
        data-offers-authorize={String(onAuthorize !== undefined)}
        data-replaces-authorization={String(replacesAuthorization)}
        data-consents={(consents ?? []).join(',')}
      >
        {onAuthorize && (
          <button type="button" onClick={onAuthorize}>
            intervals-authorize
          </button>
        )}
        <button type="button" onClick={onConnected}>
          key-linked
        </button>
      </div>
    ) : null,
}));
// The own-app setup, reduced to the callback it shows and the Save that resumes the connect.
vi.mock('../../OAuthAppSetupModal', () => ({
  default: ({ callbackUrl, onSaved }: { callbackUrl?: string; onSaved: () => void }) => (
    <div data-testid="own-app-setup">
      {callbackUrl}
      <button type="button" onClick={onSaved}>
        own-app-save
      </button>
    </div>
  ),
}));

type Card = ExtendedProviderStatus;

function card(provider: string, display_name: string, extra: Partial<Card> = {}): Card {
  return {
    provider,
    display_name,
    description: '',
    requires_oauth: true,
    connected: false,
    needs_reauth: false,
    capabilities: ['activities'],
    consent_required: false,
    own_app_required: false,
    ...extra,
  } as Card;
}
// The boxes the server serves on a card whose connect still offers them
// (`connect_consents`): Garmin's two on the Garmin card, the Garmin AI box
// alone, worded for the relay, on a relay of Garmin recordings.
const GARMIN_BOXES: ConnectConsents = { keys: ['garmin', 'garmin_workout_transfer'], as_relay: false };
const RELAY_BOX: ConnectConsents = { keys: ['garmin'], as_relay: true };
// A card as served to an account that has given no consent yet: its boxes
// while it is not connected, none once it is — the server serves none on a
// connected card, so a reconnect asks nothing. A test overrides
// `connect_consents` to serve another answer.
const served = (offer: ConnectConsents, extra: Partial<Card>): Partial<Card> =>
  extra.connected ? {} : { connect_consents: offer };
// The `sciotte` card is the Strava card; `sciotte_garmin` the Garmin card.
// Each follows the server's recommendation: its OAuth while a seat is free,
// its sign-in otherwise.
const strava = (backend: 'oauth' | 'mirror', extra: Partial<Card> = {}) =>
  card('sciotte', 'Strava', {
    requires_oauth: false,
    recommended_backend: backend,
    seats_left: backend === 'oauth' ? 3 : 0,
    ...served(RELAY_BOX, extra),
    ...extra,
  });
const garmin = (backend: 'oauth' | 'mirror', extra: Partial<Card> = {}) =>
  card('sciotte_garmin', 'Garmin', {
    requires_oauth: false,
    recommended_backend: backend,
    seats_left: backend === 'oauth' ? 999 : 0,
    ...served(GARMIN_BOXES, extra),
    ...extra,
  });
const trainingPeaks = (consent_required: boolean) =>
  card('sciotte_trainingpeaks', 'TrainingPeaks', { requires_oauth: false, consent_required, connect_consents: RELAY_BOX });
const whoop = (extra: Partial<Card> = {}) =>
  card('whoop', 'WHOOP', { oauth_callback_url: 'https://app.dravr.ai/api/oauth/callback/whoop', ...extra });
const intervals = (extra: Partial<Card> = {}) =>
  card('intervals_icu', 'Intervals.icu', {
    oauth_callback_url: 'https://app.dravr.ai/api/oauth/callback/intervals_icu',
    ...served(RELAY_BOX, extra),
    ...extra,
  });
// The admin put the sign-in first: the card recommends it with seats free.
const signInFirst = (c: Card) => ({ ...c, seats_left: 3 });

interface HarnessOptions {
  coachKey?: boolean;
  /** The cards a reload answers with; the rendered ones by default. */
  reloaded?: readonly Card[];
  onConnectsItself?: () => void;
  onConnectStart?: () => void;
  onGranted?: (name: string) => void;
  onRefused?: (refusal: ConnectRefusal) => void;
}

/** A surface reduced to the path: per card, its tap, its history action and its key action. */
function Harness({ cards, options }: { cards: readonly Card[]; options: HarnessOptions & { reloadCards: () => Promise<readonly Card[]> } }) {
  const path = useProviderConnect({ cards, cardsLoaded: true, ...options });
  return (
    <>
      {cards.map((c) => (
        <div key={c.provider}>
          <button type="button" onClick={() => path.connect(c)}>{`tap ${c.provider}`}</button>
          <button type="button" onClick={() => path.openHistorySignIn(c)}>{`history ${c.provider}`}</button>
          <button type="button" onClick={() => path.openKeyForm(c)}>{`key ${c.provider}`}</button>
        </div>
      ))}
      <output data-testid="connecting">{path.connectingProvider ?? ''}</output>
      <ProviderConnectDialogs {...path.dialogs} />
    </>
  );
}

function renderPath(cards: readonly Card[], options: HarnessOptions = {}) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
  const reloadCards = vi.fn(async () => options.reloaded ?? cards);
  render(
    <QueryClientProvider client={queryClient}>
      <Harness cards={cards} options={{ ...options, reloadCards }} />
    </QueryClientProvider>,
  );
  return { user: userEvent.setup(), invalidate, reloadCards };
}

const tap = (user: ReturnType<typeof userEvent.setup>, provider: string) =>
  user.click(screen.getByRole('button', { name: `tap ${provider}` }));

// A connect that leaves for an authorization, or opens the Intervals.icu
// dialog, asks the boxes it offers first; Continue goes on with none ticked.
const continueConsents = async (user: ReturnType<typeof userEvent.setup>) =>
  user.click(await screen.findByTestId('connect-consent-continue'));

const STARTED = { name: 'feature_engaged', props: { feature: 'provider_connect_started' } };

function leaveResult(provider: string, overrides: Record<string, unknown> = {}) {
  const value = JSON.stringify({
    type: 'oauth_completed',
    provider,
    success: false,
    hasError: true,
    tombstoned: false,
    timestamp: Date.now(),
    ...overrides,
  });
  localStorage.setItem(OAUTH_RESULT_KEY, value);
  return value;
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  sessionStorage.clear();
  vi.stubGlobal('location', { ...window.location, assign });
  vi.stubGlobal('open', vi.fn().mockReturnValue({ closed: false }));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('useProviderConnect — a tap takes the way in its card plans', () => {
  it("launches Strava's OAuth in this tab while seats remain, naming the card on its way", async () => {
    const onConnectStart = vi.fn();
    const { user } = renderPath([strava('oauth')], { onConnectStart });

    await tap(user, 'sciotte');
    expect(assign).not.toHaveBeenCalled();
    await continueConsents(user);

    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/strava'));
    expect(authorizeUrl).toHaveBeenCalledWith('strava', { tosConsent: false });
    expect(window.open).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    expect(track).toHaveBeenCalledWith(STARTED);
    expect(onConnectStart).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('connecting')).toHaveTextContent('sciotte');
  });

  it('opens the Strava sign-in, never the OAuth, once the pool is exhausted', async () => {
    const { user } = renderPath([strava('mirror')]);

    await tap(user, 'sciotte');

    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
    expect(assign).not.toHaveBeenCalled();
  });

  it("launches Garmin's OAuth while Garmin seats remain", async () => {
    const { user } = renderPath([garmin('oauth')]);
    await tap(user, 'sciotte_garmin');
    await continueConsents(user);
    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
  });

  it('opens the Garmin credential login once the Garmin pool is exhausted', async () => {
    const { user } = renderPath([garmin('mirror')]);
    await tap(user, 'sciotte_garmin');
    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
    expect(assign).not.toHaveBeenCalled();
  });

  it("connects an old server's Garmin card (no history, OAuth recommended) through the authorization", async () => {
    const { user } = renderPath([{ ...garmin('oauth'), history: undefined }]);
    await tap(user, 'sciotte_garmin');
    await continueConsents(user);
    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
  });

  it('keeps the route the connect started from, for the return to this tab', async () => {
    vi.stubGlobal('location', { ...window.location, hash: '#/settings/connections', assign });
    const { user } = renderPath([garmin('oauth')]);

    await tap(user, 'sciotte_garmin');
    await continueConsents(user);

    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
    expect(sessionStorage.getItem('pierre_oauth_return')).toBe('/settings/connections');
  });

  it('opens the TrainingPeaks login, carrying whether its notice is still owed', async () => {
    const { user } = renderPath([trainingPeaks(true)]);
    await tap(user, 'sciotte_trainingpeaks');
    const modal = await screen.findByTestId('sciotte-modal');
    expect(modal).toHaveTextContent('trainingpeaks');
    expect(modal).toHaveAttribute('data-consent', 'true');
    expect(assign).not.toHaveBeenCalled();
  });

  it('does not ask the TrainingPeaks notice again once the account accepted it', async () => {
    const { user } = renderPath([trainingPeaks(false)]);
    await tap(user, 'sciotte_trainingpeaks');
    expect(await screen.findByTestId('sciotte-modal')).toHaveAttribute('data-consent', 'false');
  });

  it.each([
    ['a dead Garmin grant', garmin('mirror', { connected: true, connected_backend: 'garmin', needs_reauth: true }), 'garmin'],
    [
      'a Garmin grant flagged while seats remain (carnet#1494)',
      garmin('oauth', { connected: true, connected_backend: 'garmin', needs_reauth: true }),
      'garmin',
    ],
    [
      'a usr/pwd-only Garmin session that died, seats remaining',
      garmin('oauth', { connected: true, connected_backend: 'sciotte_garmin', needs_reauth: true }),
      'garmin',
    ],
    ['a session-served Strava card', strava('oauth', { connected: true, connected_backend: 'sciotte', needs_reauth: true }), 'strava'],
    ['a dead Strava grant (carnet#1494)', strava('oauth', { connected: true, connected_backend: 'strava', needs_reauth: true }), 'strava'],
    ['a dead Strava grant with the seats gone too', strava('mirror', { connected: true, connected_backend: 'strava', needs_reauth: true }), 'strava'],
  ])('reconnects %s through its sign-in, never its authorization', async (_label, c, target) => {
    const { user } = renderPath([c]);
    await tap(user, c.provider);

    const modal = await screen.findByTestId('sciotte-modal');
    expect(modal).toHaveTextContent(target);
    expect(modal).toHaveAttribute('data-history-mode', 'false');
    expect(assign).not.toHaveBeenCalled();
  });

  it('hands a card that connects without the athlete (the demo provider) to the surface', async () => {
    const onConnectsItself = vi.fn();
    const { user } = renderPath([card('synthetic', 'Demo', { requires_oauth: false })], { onConnectsItself });

    await tap(user, 'synthetic');

    expect(onConnectsItself).toHaveBeenCalledTimes(1);
    expect(assign).not.toHaveBeenCalled();
  });

  it('does nothing for a card that is connected and serving', async () => {
    const { user } = renderPath([whoop({ connected: true })]);
    await tap(user, 'whoop');
    expect(assign).not.toHaveBeenCalled();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it("opens a connected card's history sign-in in history mode, from its tap or its history action", async () => {
    const needing = garmin('oauth', {
      connected: true,
      connected_backend: 'garmin',
      history: { state: 'needed', sign_in_target: 'sciotte_garmin', archive_source: null },
    });
    const { user } = renderPath([needing]);

    await tap(user, 'sciotte_garmin');
    const modal = await screen.findByTestId('sciotte-modal');
    expect(modal).toHaveTextContent('garmin');
    expect(modal).toHaveAttribute('data-history-mode', 'true');
    // A history copy has its grant: nothing to fall back to.
    expect(screen.queryByTestId('sign-in-unavailable')).not.toBeInTheDocument();
    await user.click(screen.getByTestId('sign-in-close'));

    await user.click(screen.getByRole('button', { name: 'history sciotte_garmin' }));
    expect(await screen.findByTestId('sciotte-modal')).toHaveAttribute('data-history-mode', 'true');
  });

  it('opens no history sign-in for a card the server names none for', async () => {
    const { user } = renderPath([
      garmin('oauth', {
        connected: true,
        connected_backend: 'garmin',
        history: { state: 'needed', sign_in_target: null, archive_source: 'fit_zip_archive' },
      }),
    ]);
    await user.click(screen.getByRole('button', { name: 'history sciotte_garmin' }));
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('reloads the cards and the onboarding status when the sign-in connects in-process', async () => {
    const { user, invalidate, reloadCards } = renderPath([strava('mirror')]);
    await tap(user, 'sciotte');
    await user.click(await screen.findByTestId('sign-in-connected'));

    expect(reloadCards).toHaveBeenCalledTimes(1);
    expect(invalidate).toHaveBeenCalledWith({ queryKey: QUERY_KEYS.user.onboardingStatus() });
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });
});

describe('useProviderConnect — a sign-in that cannot complete falls back to its OAuth (carnet#1477, carnet#1667)', () => {
  it('opens the Strava OAuth in a new tab, marked as blocked, and leaves this tab where it was', async () => {
    const onConnectStart = vi.fn();
    const { user } = renderPath([signInFirst(strava('mirror'))], { onConnectStart });

    await tap(user, 'sciotte');
    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
    await user.click(screen.getByTestId('sign-in-unavailable'));

    expect(window.open).toHaveBeenCalledWith('/api/oauth/authorize/strava', '_blank');
    expect(authorizeUrl).toHaveBeenCalledWith('strava', { signInBlocked: true });
    expect(assign).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    expect(track).toHaveBeenCalledWith(STARTED);
    expect(onConnectStart).toHaveBeenCalledTimes(1);
  });

  it('carries the boxes ticked in the Garmin sign-in on to its OAuth', async () => {
    const { user } = renderPath([signInFirst(garmin('mirror'))]);

    await tap(user, 'sciotte_garmin');
    await user.click(await screen.findByTestId('sign-in-unavailable-ticked'));

    expect(window.open).toHaveBeenCalledWith('/api/oauth/authorize/garmin', '_blank');
    expect(authorizeUrl).toHaveBeenCalledWith('garmin', {
      signInBlocked: true,
      consents: ['garmin', 'garmin_workout_transfer'],
    });
  });

  it("offers the Garmin OAuth from a dead Garmin card's reconnect sign-in", async () => {
    const { user } = renderPath([
      garmin('mirror', { connected: true, connected_backend: 'sciotte_garmin', needs_reauth: true, seats_left: 900 }),
    ]);

    await tap(user, 'sciotte_garmin');
    await user.click(await screen.findByTestId('sign-in-unavailable'));

    expect(authorizeUrl).toHaveBeenCalledWith('garmin', { signInBlocked: true });
    expect(window.open).toHaveBeenCalledWith('/api/oauth/authorize/garmin', '_blank');
  });

  it('offers no fallback with the pool full', async () => {
    const { user } = renderPath([strava('mirror')]);
    await tap(user, 'sciotte');
    expect(await screen.findByTestId('sciotte-modal')).toBeInTheDocument();
    expect(screen.queryByTestId('sign-in-unavailable')).not.toBeInTheDocument();
  });
});

describe("useProviderConnect — an app of the athlete's own, then the notice", () => {
  it('asks for the own app first, then the owner authorization, then starts the flow with it', async () => {
    const { user } = renderPath([whoop({ own_app_required: true, consent_required: true })]);

    await tap(user, 'whoop');
    expect(await screen.findByTestId('own-app-setup')).toHaveTextContent('https://app.dravr.ai/api/oauth/callback/whoop');
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(assign).not.toHaveBeenCalled();

    await user.click(screen.getByText('own-app-save'));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('note')).toHaveTextContent('Before you connect WHOOP');
    await user.click(within(dialog).getByRole('checkbox'));
    await user.click(within(dialog).getByRole('button', { name: 'Continue' }));

    expect(authorizeUrl).toHaveBeenCalledWith('whoop', { tosConsent: true });
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/whoop');
    expect(window.open).not.toHaveBeenCalled();
  });

  it('starts the flow from the own app once saved when no notice is owed', async () => {
    const { user } = renderPath([whoop({ own_app_required: true })]);
    await tap(user, 'whoop');
    await user.click(await screen.findByText('own-app-save'));
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/whoop');
  });

  it('goes to the owner authorization with no setup while an app of the server can authorize it', async () => {
    const { user } = renderPath([whoop({ consent_required: true })]);
    await tap(user, 'whoop');
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(screen.queryByTestId('own-app-setup')).not.toBeInTheDocument();
  });

  it('starts the flow directly with neither', async () => {
    const { user } = renderPath([whoop()]);
    await tap(user, 'whoop');
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/whoop');
    expect(screen.queryByTestId('own-app-setup')).not.toBeInTheDocument();
  });

  it('asks a connected WHOOP that owes its owner authorization to authorize again', async () => {
    const { user } = renderPath([whoop({ connected: true, consent_required: true })]);

    await tap(user, 'whoop');
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByRole('note')).toHaveTextContent('Before you connect WHOOP');
    await user.click(within(dialog).getByRole('checkbox'));
    await user.click(within(dialog).getByRole('button', { name: 'Continue' }));

    expect(authorizeUrl).toHaveBeenCalledWith('whoop', { tosConsent: true });
  });
});

describe('useProviderConnect — Intervals.icu, by authorization or by key', () => {
  it('leads with the authorization while the server offers it, and starts it from the dialog', async () => {
    const { user } = renderPath([intervals()]);

    await tap(user, 'intervals_icu');
    await continueConsents(user);
    const modal = await screen.findByTestId('intervals-modal');
    expect(modal).toHaveAttribute('data-offers-authorize', 'true');
    expect(modal).toHaveAttribute('data-replaces-authorization', 'false');
    expect(assign).not.toHaveBeenCalled();

    await user.click(screen.getByText('intervals-authorize'));
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/intervals_icu');
    expect(authorizeUrl).toHaveBeenCalledWith('intervals_icu', { tosConsent: false });
    expect(screen.queryByTestId('intervals-modal')).not.toBeInTheDocument();
  });

  it('opens the key form alone, never an own-app setup, while no client resolves', async () => {
    const { user } = renderPath([intervals({ own_app_required: true })]);
    await tap(user, 'intervals_icu');
    await continueConsents(user);
    expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-offers-authorize', 'false');
    expect(screen.queryByTestId('own-app-setup')).not.toBeInTheDocument();
  });

  it('reconnects a card the athlete authorized straight through the authorization, asking nothing', async () => {
    const { user } = renderPath([intervals({ connected: true, connection_type: 'oauth', needs_reauth: true })]);
    await tap(user, 'intervals_icu');
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/intervals_icu');
    expect(screen.queryByTestId('intervals-modal')).not.toBeInTheDocument();
    expect(screen.queryByTestId('connect-consent-list')).not.toBeInTheDocument();
  });

  it('reconnects a key-linked card through the key form alone, which replaces nothing', async () => {
    const { user } = renderPath([intervals({ connected: true, connection_type: 'manual', needs_reauth: true })]);
    await tap(user, 'intervals_icu');
    const modal = await screen.findByTestId('intervals-modal');
    expect(modal).toHaveAttribute('data-offers-authorize', 'false');
    expect(modal).toHaveAttribute('data-replaces-authorization', 'false');
  });

  // carnet#1828: a key linked over an authorization replaces it, and the
  // server revokes the grant at Intervals.icu, so the key form says so.
  it('tells the key form it replaces the authorization when an authorized card with no client reconnects through it', async () => {
    const { user } = renderPath([
      intervals({ connected: true, connection_type: 'oauth', needs_reauth: true, own_app_required: true }),
    ]);
    await tap(user, 'intervals_icu');
    const modal = await screen.findByTestId('intervals-modal');
    expect(modal).toHaveAttribute('data-offers-authorize', 'false');
    expect(modal).toHaveAttribute('data-replaces-authorization', 'true');
  });

  it("opens the key form from an authorized card's key action, saying the key replaces the authorization", async () => {
    const { user } = renderPath([intervals({ connected: true, connection_type: 'oauth' })]);
    await user.click(screen.getByRole('button', { name: 'key intervals_icu' }));
    const modal = await screen.findByTestId('intervals-modal');
    expect(modal).toHaveAttribute('data-offers-authorize', 'false');
    expect(modal).toHaveAttribute('data-replaces-authorization', 'true');
    expect(modal).toHaveAttribute('data-consents', '');
  });

  // carnet#1820: a coach's key reads their athletes and an authorization
  // cannot, so a coach screen never leads with the authorization.
  it('opens the key form alone for a new link on a coach screen', async () => {
    const { user } = renderPath([intervals()], { coachKey: true });
    await tap(user, 'intervals_icu');
    await continueConsents(user);
    expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-offers-authorize', 'false');
    expect(assign).not.toHaveBeenCalled();
  });

  it("opens the key form from the tap of a card the coach authorized, on a coach screen", async () => {
    const authorized = intervals({ connected: true, connection_type: 'oauth' });
    const { user } = renderPath([authorized], { coachKey: true });
    await tap(user, 'intervals_icu');
    expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-replaces-authorization', 'true');
  });

  it('leaves the tap of an authorized card inert outside a coach screen', async () => {
    const { user } = renderPath([intervals({ connected: true, connection_type: 'oauth' })]);
    await tap(user, 'intervals_icu');
    expect(screen.queryByTestId('intervals-modal')).not.toBeInTheDocument();
  });

  it('reloads the cards and the onboarding status once a pasted key links', async () => {
    const { user, invalidate, reloadCards } = renderPath([intervals({ own_app_required: true })]);
    await tap(user, 'intervals_icu');
    await continueConsents(user);
    await user.click(await screen.findByText('key-linked'));

    expect(reloadCards).toHaveBeenCalledTimes(1);
    expect(invalidate).toHaveBeenCalledWith({ queryKey: QUERY_KEYS.user.onboardingStatus() });
    expect(screen.queryByTestId('intervals-modal')).not.toBeInTheDocument();
  });
});

describe("useProviderConnect — the boxes a connect offers (carnet#1157, carnet#1390, carnet#1953)", () => {
  it('asks both Garmin boxes before its authorization, which carries the boxes ticked', async () => {
    const { user } = renderPath([garmin('oauth')]);

    await tap(user, 'sciotte_garmin');
    expect(assign).not.toHaveBeenCalled();
    await user.click(await screen.findByTestId('connect-consent-garmin'));
    await user.click(screen.getByTestId('connect-consent-garmin_workout_transfer'));
    await user.click(screen.getByTestId('connect-consent-continue'));

    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
    expect(authorizeUrl).toHaveBeenCalledWith('garmin', { tosConsent: false, consents: ['garmin', 'garmin_workout_transfer'] });
  });

  it('connects Garmin with neither box ticked, carrying no consent', async () => {
    const { user } = renderPath([garmin('oauth')]);
    await tap(user, 'sciotte_garmin');
    await continueConsents(user);
    await waitFor(() => expect(authorizeUrl).toHaveBeenCalledWith('garmin', { tosConsent: false }));
  });

  it('starts nothing when the athlete cancels', async () => {
    const { user } = renderPath([garmin('oauth')]);
    await tap(user, 'sciotte_garmin');
    await user.click(await screen.findByRole('button', { name: 'Cancel' }));
    expect(assign).not.toHaveBeenCalled();
    expect(screen.queryByTestId('connect-consent-continue')).not.toBeInTheDocument();
  });

  it('asks only the box the card serves as still owed', async () => {
    const { user } = renderPath([
      garmin('oauth', {
        ai_consent: true,
        transfer_consent: false,
        connect_consents: { keys: ['garmin_workout_transfer'], as_relay: false },
      }),
    ]);
    await tap(user, 'sciotte_garmin');
    expect(await screen.findByTestId('connect-consent-garmin_workout_transfer')).not.toBeChecked();
    expect(screen.queryByTestId('connect-consent-garmin')).not.toBeInTheDocument();
  });

  it('starts the Garmin authorization at once when the card serves no box (both consents given)', async () => {
    const { user } = renderPath([
      garmin('oauth', { ai_consent: true, transfer_consent: true, connect_consents: undefined }),
    ]);
    await tap(user, 'sciotte_garmin');
    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
    expect(screen.queryByTestId('connect-consent-list')).not.toBeInTheDocument();
  });

  it("asks the boxes the card serves, whatever another card's consent state reads: the server decides", async () => {
    const { user } = renderPath([strava('oauth'), garmin('mirror', { ai_consent: true, transfer_consent: true })]);
    await tap(user, 'sciotte');
    expect(await screen.findByTestId('connect-consent-garmin')).not.toBeChecked();
    expect(assign).not.toHaveBeenCalled();
  });

  it('asks the boxes inside the Garmin sign-in, with no dialog first, worded for the athlete', async () => {
    const { user } = renderPath([garmin('mirror')]);
    await tap(user, 'sciotte_garmin');

    const modal = await screen.findByTestId('sciotte-modal');
    expect(screen.queryByTestId('connect-consent-continue')).not.toBeInTheDocument();
    expect(modal).toHaveAttribute('data-offer', 'garmin,garmin_workout_transfer');
    expect(modal).toHaveAttribute('data-offer-provider', 'Garmin');
    expect(modal).toHaveAttribute('data-offer-audience', 'athlete');
  });

  it('asks nothing on a reconnect, whose card serves no box though no consent is given', async () => {
    const { user } = renderPath([garmin('mirror', { connected: true, connected_backend: 'sciotte_garmin', needs_reauth: true })]);
    await tap(user, 'sciotte_garmin');
    expect(await screen.findByTestId('sciotte-modal')).toHaveAttribute('data-offer', '');
    expect(screen.queryByTestId('connect-consent-list')).not.toBeInTheDocument();
  });

  it('asks nothing before a connect that offers no box (WHOOP)', async () => {
    const { user } = renderPath([whoop()]);
    await tap(user, 'whoop');
    expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/whoop');
    expect(screen.queryByTestId('connect-consent-continue')).not.toBeInTheDocument();
  });

  describe('a relay of Garmin recordings offers the Garmin AI box alone', () => {
    async function tickGarminAi(user: ReturnType<typeof userEvent.setup>) {
      const ai = await screen.findByTestId('connect-consent-garmin');
      expect(ai).not.toBeChecked();
      expect(screen.queryByTestId('connect-consent-garmin_workout_transfer')).not.toBeInTheDocument();
      await user.click(ai);
    }

    it('carries the ticked box on the Strava authorization', async () => {
      const { user } = renderPath([strava('oauth')]);
      await tap(user, 'sciotte');
      await tickGarminAi(user);
      await continueConsents(user);
      await waitFor(() => expect(authorizeUrl).toHaveBeenCalledWith('strava', { tosConsent: false, consents: ['garmin'] }));
    });

    it('asks the box inside the Strava sign-in, worded for Strava', async () => {
      const { user } = renderPath([signInFirst(strava('mirror'))]);
      await tap(user, 'sciotte');
      const modal = await screen.findByTestId('sciotte-modal');
      expect(modal).toHaveAttribute('data-offer', 'garmin');
      expect(modal).toHaveAttribute('data-offer-provider', 'Strava');
    });

    // Once the Garmin AI consent is given, with or without a Garmin
    // connection, the server serves the relay's card no box.
    it('asks nothing in the Strava sign-in when its card serves no box (the Garmin AI consent given)', async () => {
      const given = garmin('mirror', { ai_consent: true, transfer_consent: false, relayed_by: ['intervals_icu'] });
      const { user } = renderPath([strava('mirror', { connect_consents: undefined }), given]);
      await tap(user, 'sciotte');
      expect(await screen.findByTestId('sciotte-modal')).toHaveAttribute('data-offer', '');
    });

    it('starts the Strava authorization at once when its card serves no box', async () => {
      const { user } = renderPath([strava('oauth', { connect_consents: undefined }), garmin('mirror', { ai_consent: true })]);
      await tap(user, 'sciotte');
      await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/strava'));
      expect(screen.queryByTestId('connect-consent-list')).not.toBeInTheDocument();
    });

    it('opens the Intervals.icu dialog at once when its card serves no box', async () => {
      const { user } = renderPath([intervals({ connect_consents: undefined }), garmin('mirror', { ai_consent: true })]);
      await tap(user, 'intervals_icu');
      expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-offers-authorize', 'true');
      expect(screen.queryByTestId('connect-consent-list')).not.toBeInTheDocument();
      await user.click(screen.getByText('intervals-authorize'));
      expect(authorizeUrl).toHaveBeenCalledWith('intervals_icu', { tosConsent: false });
    });

    it('hands the box to the TrainingPeaks sign-in, which still asks its required notice', async () => {
      const { user } = renderPath([trainingPeaks(true)]);
      await tap(user, 'sciotte_trainingpeaks');
      const modal = await screen.findByTestId('sciotte-modal');
      expect(screen.queryByTestId('connect-consent-continue')).not.toBeInTheDocument();
      expect(modal).toHaveAttribute('data-consent', 'true');
      expect(modal).toHaveAttribute('data-offer', 'garmin');
      expect(modal).toHaveAttribute('data-offer-provider', 'TrainingPeaks');
    });

    it('carries the ticked box through the Intervals.icu dialog to its authorization', async () => {
      const { user } = renderPath([intervals()]);
      await tap(user, 'intervals_icu');
      await tickGarminAi(user);
      await continueConsents(user);
      expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-consents', 'garmin');
      await user.click(screen.getByText('intervals-authorize'));
      expect(authorizeUrl).toHaveBeenCalledWith('intervals_icu', { tosConsent: false, consents: ['garmin'] });
    });

    it('hands the ticked box to the Intervals.icu key form', async () => {
      const { user } = renderPath([intervals({ own_app_required: true })]);
      await tap(user, 'intervals_icu');
      await tickGarminAi(user);
      await continueConsents(user);
      const modal = await screen.findByTestId('intervals-modal');
      expect(modal).toHaveAttribute('data-offers-authorize', 'false');
      expect(modal).toHaveAttribute('data-consents', 'garmin');
    });

    it('carries no consent when the box is left unticked', async () => {
      const { user } = renderPath([intervals()]);
      await tap(user, 'intervals_icu');
      await continueConsents(user);
      expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-consents', '');
      await user.click(screen.getByText('intervals-authorize'));
      expect(authorizeUrl).toHaveBeenCalledWith('intervals_icu', { tosConsent: false });
    });

    it('tells a coach the box covers their own workouts, on a coach screen only', async () => {
      const { user } = renderPath([intervals()], { coachKey: true });
      await tap(user, 'intervals_icu');
      expect(await screen.findByTestId('connect-consent-coach-note')).toBeInTheDocument();
    });

    it('tells an athlete nothing of coaching', async () => {
      const { user } = renderPath([intervals()]);
      await tap(user, 'intervals_icu');
      expect(await screen.findByTestId('connect-consent-garmin')).toBeInTheDocument();
      expect(screen.queryByTestId('connect-consent-coach-note')).not.toBeInTheDocument();
    });

    it('words the dialog for the relay when the card serves its box as a relay', async () => {
      const { user } = renderPath([intervals()]);
      await tap(user, 'intervals_icu');
      expect(await screen.findByRole('dialog')).toHaveTextContent('Garmin workouts through Intervals.icu');
    });

    it("words the box as Garmin's own when the card serves it so, by `as_relay` alone", async () => {
      const { user } = renderPath([intervals({ connect_consents: { keys: ['garmin'], as_relay: false } })]);
      await tap(user, 'intervals_icu');
      const dialog = await screen.findByRole('dialog');
      expect(dialog).toHaveTextContent('Before you connect Garmin');
      expect(dialog).not.toHaveTextContent('Garmin workouts through');
    });
  });
});

describe('useProviderConnect — the answer to a connect that comes back', () => {
  const garminAwaiting = (state: 'needed' | 'imported', sign_in_target: string | null = 'sciotte_garmin') =>
    garmin('oauth', {
      connected: true,
      connected_backend: 'garmin',
      history: { state, sign_in_target, archive_source: null },
    });

  it('hands a grant to a surface that words it, named by its card, and takes the result', async () => {
    const onGranted = vi.fn();
    leaveResult('whoop', { success: true, hasError: false });
    renderPath([whoop()], { onGranted });

    await waitFor(() => expect(onGranted).toHaveBeenCalledWith('WHOOP'));
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
  });

  it('leaves a grant for the open thread when the surface words none', async () => {
    const ok = leaveResult('strava', { success: true, hasError: false });
    const { invalidate } = renderPath([strava('oauth')]);

    await waitFor(() => expect(invalidate).toHaveBeenCalledWith({ queryKey: QUERY_KEYS.user.onboardingStatus() }));
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBe(ok);
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('names a Garmin grant by the card it serves, never by the bare backend id', async () => {
    const onGranted = vi.fn();
    leaveResult('garmin', { success: true, hasError: false });
    renderPath([garmin('oauth', { connected: true, connected_backend: 'garmin' })], { onGranted });
    await waitFor(() => expect(onGranted).toHaveBeenCalledWith('Garmin'));
  });

  it('names a native Strava grant as the Strava card does', async () => {
    const onGranted = vi.fn();
    leaveResult('strava', { success: true, hasError: false });
    renderPath([strava('oauth', { connected: true, connected_backend: 'strava' })], { onGranted });
    await waitFor(() => expect(onGranted).toHaveBeenCalledWith('Strava'));
  });

  it('reads a grant another tab leaves from the reloaded cards (carnet#1667)', async () => {
    const onGranted = vi.fn();
    const { reloadCards } = renderPath([garmin('oauth')], {
      onGranted,
      reloaded: [garmin('oauth', { connected: true, connected_backend: 'garmin' })],
    });
    expect(reloadCards).not.toHaveBeenCalled();

    const value = leaveResult('garmin', { success: true, hasError: false });
    await act(async () => {
      window.dispatchEvent(new StorageEvent('storage', { key: OAUTH_RESULT_KEY, newValue: value }));
    });

    await waitFor(() => expect(onGranted).toHaveBeenCalledWith('Garmin'));
    expect(reloadCards).toHaveBeenCalledTimes(1);
  });

  it("opens the Garmin sign-in in history mode on a Garmin grant whose history is still needed, once (carnet#1472)", async () => {
    const onGranted = vi.fn();
    leaveResult('garmin', { success: true, hasError: false });
    const { user } = renderPath([garminAwaiting('needed')]);

    const modal = await screen.findByTestId('sciotte-modal');
    expect(modal).toHaveTextContent('garmin');
    expect(modal).toHaveAttribute('data-history-mode', 'true');
    expect(screen.queryByTestId('sign-in-unavailable')).not.toBeInTheDocument();
    expect(assign).not.toHaveBeenCalled();

    // The grant stays for the thread; coming back to the tab does not reopen it.
    await user.click(screen.getByTestId('sign-in-close'));
    await act(async () => {
      window.dispatchEvent(new Event('focus'));
    });
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    expect(onGranted).not.toHaveBeenCalled();
  });

  it('opens no history sign-in for a Garmin grant whose history is in, or names none', async () => {
    leaveResult('garmin', { success: true, hasError: false });
    renderPath([garminAwaiting('imported')]);
    await act(async () => {});
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('opens no history sign-in when the server names no sign-in for the card', async () => {
    leaveResult('garmin', { success: true, hasError: false });
    renderPath([garminAwaiting('needed', null)]);
    await act(async () => {});
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('opens the Strava sign-in for a refused Strava grant, asking nothing again and offering no OAuth back', async () => {
    const onRefused = vi.fn();
    leaveResult('strava');
    renderPath([strava('oauth')], { onRefused });

    const modal = await screen.findByTestId('sciotte-modal');
    expect(modal).toHaveTextContent('strava');
    expect(modal).toHaveAttribute('data-offer', '');
    // One opened because the provider refused its grant would bounce the
    // athlete between the two.
    expect(screen.queryByTestId('sign-in-unavailable')).not.toBeInTheDocument();
    expect(onRefused).not.toHaveBeenCalled();
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
  });

  it('hands a refused Garmin grant back to its card while a seat is free, opening no sign-in', async () => {
    const onRefused = vi.fn();
    const garminCard = garmin('oauth');
    leaveResult('garmin');
    renderPath([garminCard], { onRefused });

    await waitFor(() => expect(onRefused).toHaveBeenCalledWith({ name: 'Garmin', returnedTo: garminCard }));
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
  });

  it('opens the Garmin sign-in for a Garmin grant refused because the seats ran out', async () => {
    const onRefused = vi.fn();
    leaveResult('garmin', { reason: 'no_seat' });
    renderPath([garmin('mirror')], { onRefused });

    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
    expect(onRefused).not.toHaveBeenCalled();
  });

  it('hands back a Garmin grant refused for any other reason, even once the seats are out', async () => {
    const onRefused = vi.fn();
    const garminCard = garmin('mirror');
    leaveResult('garmin');
    renderPath([garminCard], { onRefused });

    await waitFor(() => expect(onRefused).toHaveBeenCalledWith({ name: 'Garmin', returnedTo: garminCard }));
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('names a refusal the callback page answered, with no card to return to', async () => {
    const onRefused = vi.fn();
    leaveResult('whoop');
    renderPath([whoop()], { onRefused });
    await waitFor(() => expect(onRefused).toHaveBeenCalledWith({ name: 'WHOOP', returnedTo: null }));
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
  });

  it('names a refused grant whose backend no card serves by its capitalised id', async () => {
    const onRefused = vi.fn();
    leaveResult('wahoo');
    renderPath([whoop()], { onRefused });
    await waitFor(() => expect(onRefused).toHaveBeenCalledWith({ name: 'Wahoo', returnedTo: null }));
  });

  it('ignores a result older than a connect the athlete just made', async () => {
    const onRefused = vi.fn();
    const onGranted = vi.fn();
    leaveResult('garmin', { timestamp: Date.now() - OAUTH_RESULT_FRESH_MS - 60_000 });
    renderPath([garmin('mirror')], { onRefused, onGranted });
    await act(async () => {});
    expect(onRefused).not.toHaveBeenCalled();
    expect(onGranted).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('offers no other way in for a tombstoned refusal, which the callback page resolved', async () => {
    const onRefused = vi.fn();
    leaveResult('garmin', { tombstoned: true, reason: 'no_seat' });
    renderPath([garmin('mirror')], { onRefused });
    await act(async () => {});
    expect(onRefused).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
  });
});
