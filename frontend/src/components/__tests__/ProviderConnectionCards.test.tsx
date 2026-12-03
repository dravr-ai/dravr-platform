// ABOUTME: Unit tests for the onboarding and coach provider rows: how each row reads, and what the cards hand the shared connect path
// ABOUTME: Covers names, glyph ink, a refused grant's row, a grant left for the thread, the history and coach-key rows, the demo skip, the transient poll and export links
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

import type { ComponentProps } from 'react';
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { render, screen, waitFor, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { GARMIN_CONNECT_BRAND, PROVIDER_LINK_POLL_INTERVAL_MS } from '@pierre/shared-constants';
import { i18n } from '@pierre/i18n';
import ProviderConnectionCards from '../ProviderConnectionCards';
import { ThemeProvider } from '../../hooks/useTheme';

const authorizeUrl = vi.fn((provider: string) => `/api/oauth/authorize/${provider}`);
const getProvidersStatus = vi.fn();
// A connect goes to the server's launch route in this tab
// (`startOAuthInThisTab`); this stands in for the navigation.
const assign = vi.fn();

function stubNavigation() {
  // A live fake window, so the import window's "popup blocked" same-tab
  // fallback is not taken.
  vi.stubGlobal('open', vi.fn().mockReturnValue({ closed: false }));
  vi.stubGlobal('location', { ...window.location, assign });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

// A connect that leaves for an authorization asks its offered consents first
// (ConnectConsentDialog); Continue goes on with none ticked, as the athlete
// may. What a tap does is the shared connect path's, tested in
// connect/__tests__/useProviderConnect.test.tsx; these tests pin the rows.
async function continueConsents(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByTestId('connect-consent-continue'));
}

vi.mock('../../services/api', () => ({
  providersApi: { getProvidersStatus: (...args: unknown[]) => getProvidersStatus(...args) },
  oauthApi: { authorizeUrl: (...args: unknown[]) => authorizeUrl(...args) },
}));

vi.mock('../../services/analytics', () => ({ track: vi.fn() }));

// The sign-in, reduced to its target and whether it copies a card's history:
// what a row's tap opened.
vi.mock('../SciotteLoginModal', () => ({
  default: ({ isOpen, target, historyMode }: { isOpen: boolean; target: string; historyMode?: boolean }) =>
    isOpen ? (
      <div data-testid="sciotte-modal" data-history-mode={String(Boolean(historyMode))}>
        {target}
      </div>
    ) : null,
}));
// The Intervals.icu dialog, reduced to whether it was handed the
// authorization and whether a key linked there replaces it.
vi.mock('../IntervalsIcuLinkModal', () => ({
  default: ({
    isOpen,
    onAuthorize,
    replacesAuthorization,
  }: {
    isOpen: boolean;
    onAuthorize?: () => void;
    replacesAuthorization: boolean;
  }) =>
    isOpen ? (
      <div
        data-testid="intervals-modal"
        data-offers-authorize={String(onAuthorize !== undefined)}
        data-replaces-authorization={String(replacesAuthorization)}
      />
    ) : null,
}));

// The `sciotte` card IS the user-facing "Strava" card; display_name comes from
// the server as "Strava".
function stravaCard(recommended_backend: 'oauth' | 'mirror') {
  return {
    provider: 'sciotte',
    display_name: 'Strava',
    requires_oauth: false,
    connected: false,
    needs_reauth: false,
    capabilities: ['activities'],
    recommended_backend,
    seats_left: recommended_backend === 'oauth' ? 3 : 0,
    // The Garmin AI box the server serves a relay of Garmin recordings while
    // the consent is not given (carnet#1953).
    connect_consents: { keys: ['garmin'], as_relay: true },
  };
}

// The `sciotte_garmin` card is the user-facing "Garmin" card; it follows the
// server's recommendation like Strava's (carnet#1155).
function garminCard(recommended_backend: 'oauth' | 'mirror') {
  return {
    provider: 'sciotte_garmin',
    display_name: 'Garmin',
    requires_oauth: false,
    connected: false,
    needs_reauth: false,
    capabilities: ['activities', 'sleep'],
    recommended_backend,
    seats_left: recommended_backend === 'oauth' ? 999 : 0,
    consent_required: false,
    // Garmin's two boxes, which the server serves while neither is given.
    connect_consents: { keys: ['garmin', 'garmin_workout_transfer'], as_relay: false },
  };
}

function renderCards(
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
  props: ComponentProps<typeof ProviderConnectionCards> = {},
) {
  return render(
    <QueryClientProvider client={queryClient}>
      <ThemeProvider>
        <ProviderConnectionCards {...props} />
      </ThemeProvider>
    </QueryClientProvider>,
  );
}

// carnet#1154: Garmin's brand guidelines ask the connect entry point of the
// official integration to say "Garmin Connect™" in full beside the official
// app tile; the account sign-in card keeps Garmin's served name and glyph.
describe('ProviderConnectionCards — the Garmin Connect card', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('names the card connecting through Garmin OAuth Garmin Connect™, beside the official tile', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [garminCard('oauth')] });
    renderCards();

    const row = await screen.findByTestId('provider-card-sciotte_garmin');
    expect(row).toHaveTextContent(GARMIN_CONNECT_BRAND);
    expect(screen.getByTestId('provider-tile-garmin-connect')).toHaveAttribute('src', '/brand/garmin-connect-app.png');
    expect(screen.getByLabelText(`Connect to ${GARMIN_CONNECT_BRAND}`)).toBeInTheDocument();
  });

  it('keeps the served name and glyph on the card that signs in to the account', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [garminCard('mirror')] });
    renderCards();

    const row = await screen.findByTestId('provider-card-sciotte_garmin');
    expect(row).not.toHaveTextContent('Garmin Connect');
    expect(screen.queryByTestId('provider-tile-garmin-connect')).not.toBeInTheDocument();
  });
});

describe('ProviderConnectionCards — the glyph ink follows the scheme', () => {
  const card = (provider: string, display_name: string) => ({
    provider,
    display_name,
    description: `${display_name}, as the server describes it`,
    requires_oauth: false,
    connected: false,
    needs_reauth: false,
    capabilities: ['activities'],
    consent_required: false,
  });
  const providers = [
    card('sciotte_trainingpeaks', 'TrainingPeaks'),
    card('whoop', 'WHOOP'),
    card('sciotte', 'Strava'),
    card('synthetic', 'Synthetic'),
  ];

  beforeEach(() => {
    vi.clearAllMocks();
    getProvidersStatus.mockResolvedValue({ providers });
  });

  afterEach(() => {
    localStorage.removeItem('dravr.theme');
    document.documentElement.classList.remove('dark');
  });

  it('draws TrainingPeaks in its blue and WHOOP in body ink on the light canvas', async () => {
    localStorage.setItem('dravr.theme', 'light');
    renderCards();

    const trainingPeaks = await screen.findByTestId('provider-glyph-sciotte_trainingpeaks');
    expect(trainingPeaks).toHaveStyle({ color: 'rgb(0, 86, 149)' });

    // WHOOP's green is 1.83:1 on light paper: the glyph keeps the body ink
    // class and carries no colour of its own.
    const whoop = screen.getByTestId('provider-glyph-whoop');
    expect(whoop).toHaveClass('text-on-surface');
    expect(whoop.style.color).toBe('');

    expect(screen.getByTestId('provider-glyph-sciotte')).toHaveStyle({ color: 'rgb(252, 76, 2)' });
  });

  it('draws TrainingPeaks in body ink and WHOOP in its green on the dark canvas', async () => {
    localStorage.setItem('dravr.theme', 'dark');
    renderCards();

    // TrainingPeaks' blue is 2.46:1 on the dark canvas.
    const trainingPeaks = await screen.findByTestId('provider-glyph-sciotte_trainingpeaks');
    expect(trainingPeaks).toHaveClass('text-on-surface');
    expect(trainingPeaks.style.color).toBe('');

    expect(screen.getByTestId('provider-glyph-whoop')).toHaveStyle({ color: 'rgb(0, 212, 106)' });
    expect(screen.getByTestId('provider-glyph-sciotte')).toHaveStyle({ color: 'rgb(252, 76, 2)' });
  });

  it('shows each card with the description the server serves', async () => {
    renderCards();

    expect(await screen.findByText('WHOOP, as the server describes it')).toBeInTheDocument();
    expect(screen.getByText('Strava, as the server describes it')).toBeInTheDocument();
    expect(screen.getByLabelText('Synthetic - Synthetic, as the server describes it')).toBeInTheDocument();
  });

  it('draws a provider with no brand colour in body ink in either scheme', async () => {
    for (const scheme of ['light', 'dark']) {
      localStorage.setItem('dravr.theme', scheme);
      const { unmount } = renderCards();
      const glyph = await screen.findByTestId('provider-glyph-synthetic');
      expect(glyph).toHaveClass('text-on-surface');
      expect(glyph.style.color).toBe('');
      unmount();
    }
  });
});

describe('ProviderConnectionCards — a row hands its tap to the shared connect path', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    sessionStorage.clear();
    stubNavigation();
  });

  it('launches Strava OAuth (not the sign-in modal) while seats remain', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [stravaCard('oauth')] });
    const user = userEvent.setup();
    renderCards();

    const button = await screen.findByLabelText('Connect to Strava');
    await user.click(button);
    await continueConsents(user);

    // Asserting the URL, not just that something navigated: and in this tab —
    // a second tab is the copy of the app the athlete was left with.
    await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/strava'));
    expect(window.open).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('skips on to the chat from a card that connects without the athlete (the demo provider)', async () => {
    getProvidersStatus.mockResolvedValue({
      providers: [
        {
          provider: 'synthetic',
          display_name: 'Demo',
          description: 'Sample data',
          requires_oauth: false,
          connected: false,
          needs_reauth: false,
          capabilities: ['activities'],
        },
      ],
    });
    const onSkip = vi.fn();
    const user = userEvent.setup();
    renderCards(undefined, { onSkip });

    await user.click(await screen.findByLabelText('Demo - Sample data'));

    expect(onSkip).toHaveBeenCalledTimes(1);
    expect(assign).not.toHaveBeenCalled();
  });

  describe('a Garmin grant that comes back refused', () => {
    // The return to this tab leaves the result before the cards mount, so
    // they read it on mount rather than from a `storage` event.
    const refused = (reason?: 'no_seat') =>
      JSON.stringify({
        type: 'oauth_completed',
        provider: 'garmin',
        success: false,
        hasError: true,
        tombstoned: false,
        reason,
        timestamp: Date.now(),
      });

    it('says so on the card and tries again from it, never opening the sign-in while a seat is free', async () => {
      localStorage.setItem('pierre_oauth_result', refused());
      getProvidersStatus.mockResolvedValue({ providers: [garminCard('oauth')] });
      const user = userEvent.setup();
      renderCards();

      expect(await screen.findByTestId('provider-connect-refused-sciotte_garmin')).toHaveTextContent(
        i18n.t('providers.connectRefused', { provider: GARMIN_CONNECT_BRAND }),
      );
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
      expect(localStorage.getItem('pierre_oauth_result')).toBeNull();

      // Its row's name carries the line it shows, and its tap is the retry.
      await user.click(
        screen.getByRole('button', {
          name: (name) => name.includes(i18n.t('providers.connectRefused', { provider: GARMIN_CONNECT_BRAND })),
        }),
      );
      await continueConsents(user);
      await waitFor(() => expect(assign).toHaveBeenCalledWith('/api/oauth/authorize/garmin'));
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });
  });

  it('names a card needing its reconnect by what it shows, and reconnects it the way it is connected', async () => {
    getProvidersStatus.mockResolvedValue({
      providers: [
        // Connected: the server serves no box on a reconnect.
        { ...stravaCard('oauth'), connected: true, connected_backend: 'sciotte', needs_reauth: true, connect_consents: undefined },
      ],
    });
    const user = userEvent.setup();
    renderCards();

    const row = await screen.findByRole('button', {
      name: (name) => name.includes('Strava') && name.includes(i18n.t('providers.reconnectNeeded')),
    });
    await user.click(row);

    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');
    expect(assign).not.toHaveBeenCalled();
  });

  it('leaves a grant for the open thread, which announces it, opening nothing', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [stravaCard('oauth')] });
    renderCards();
    await screen.findByLabelText('Connect to Strava');

    const ok = JSON.stringify({
      type: 'oauth_completed',
      provider: 'strava',
      success: true,
      timestamp: Date.now(),
    });
    await act(async () => {
      localStorage.setItem('pierre_oauth_result', ok);
      window.dispatchEvent(new StorageEvent('storage', { key: 'pierre_oauth_result', newValue: ok }));
    });

    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    expect(localStorage.getItem('pierre_oauth_result')).toBe(ok);
  });

  describe('a Garmin grant whose history is needed offers it on its row (carnet#1472)', () => {
    // The Garmin card connected through its OAuth grant, whose history has
    // not been brought in yet: what the server serves after a fresh grant.
    function garminAwaiting(awaiting: boolean, archive_source: string | null = null) {
      return {
        ...garminCard('oauth'),
        connected: true,
        connected_backend: 'garmin',
        connect_consents: undefined,
        history: { state: awaiting ? ('needed' as const) : ('imported' as const), sign_in_target: 'sciotte_garmin', archive_source },
      };
    }
    function grant(provider: string) {
      return JSON.stringify({
        type: 'oauth_completed',
        provider,
        success: true,
        hasError: false,
        tombstoned: false,
        timestamp: Date.now(),
      });
    }

    it('offers "Add history" on the card, whose tap opens the Garmin login in history mode', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [garminAwaiting(true)] });
      const user = userEvent.setup();
      renderCards();

      // The row names its state and what it offers, never a bare "Connect".
      expect(await screen.findByText(i18n.t('providers.history.add'))).toBeInTheDocument();
      expect(screen.queryByLabelText(/^Connect to Garmin/)).not.toBeInTheDocument();
      // Its spoken name carries the visible action words and the provider (WCAG 2.5.3).
      const add = screen.getByRole('button', {
        name: (name) => name.includes('Garmin') && name.includes(i18n.t('providers.history.add')),
      });
      expect(add).toHaveAccessibleDescription(i18n.t('providers.history.explainer', { provider: GARMIN_CONNECT_BRAND }));
      await user.click(add);

      const modal = await screen.findByTestId('sciotte-modal');
      expect(modal).toHaveTextContent('garmin');
      expect(modal).toHaveAttribute('data-history-mode', 'true');
      expect(assign).not.toHaveBeenCalled();
    });

    it('offers no "Add history" and opens no sign-in for a card the server names no sign-in for', async () => {
      const bare = {
        ...garminAwaiting(true),
        history: { state: 'needed' as const, sign_in_target: null, archive_source: 'fit_zip_archive' },
      };
      localStorage.setItem('pierre_oauth_result', grant('garmin'));
      getProvidersStatus.mockResolvedValue({ providers: [bare] });
      renderCards();

      expect(await screen.findByLabelText(`${GARMIN_CONNECT_BRAND} is connected`)).toBeDisabled();
      expect(screen.queryByText(i18n.t('providers.history.add'))).not.toBeInTheDocument();
      expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
    });
  });

  describe('the OAuth-callback poll is transient', () => {
    beforeEach(() => {
      vi.useFakeTimers({ shouldAdvanceTime: true });
    });

    afterEach(() => {
      vi.useRealTimers();
    });

    it('keeps asking while no grant has landed — one can land where this screen does not see', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard('oauth')] });
      renderCards();
      await waitFor(() => expect(getProvidersStatus).toHaveBeenCalledTimes(1));

      await act(async () => {
        await vi.advanceTimersByTimeAsync(PROVIDER_LINK_POLL_INTERVAL_MS * 3);
      });
      await waitFor(() => expect(getProvidersStatus.mock.calls.length).toBeGreaterThan(1));
    });

    it('stops the moment a connection lands, instead of ticking for the life of the screen', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [stravaCard('oauth')] });
      renderCards();
      await waitFor(() => expect(getProvidersStatus).toHaveBeenCalledTimes(1));

      // The grant completes elsewhere (a chat's hosted connect page); the next poll sees it.
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...stravaCard('oauth'), connected: true, connect_consents: undefined }],
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(PROVIDER_LINK_POLL_INTERVAL_MS);
      });
      await waitFor(() => expect(screen.getByText('Connected')).toBeInTheDocument());

      const callsWhenLanded = getProvidersStatus.mock.calls.length;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(PROVIDER_LINK_POLL_INTERVAL_MS * 20);
      });
      expect(getProvidersStatus).toHaveBeenCalledTimes(callsWhenLanded);
    });
  });
});

describe('ProviderConnectionCards — the coach key on Intervals.icu', () => {
  const intervalsCard = (own_app_required: boolean) => ({
    provider: 'intervals_icu',
    display_name: 'Intervals.icu',
    requires_oauth: true,
    connected: false,
    needs_reauth: false,
    capabilities: ['activities', 'health'],
    consent_required: false,
    own_app_required,
    oauth_callback_url: 'https://app.dravr.ai/api/oauth/callback/intervals_icu',
  });

  beforeEach(() => {
    vi.clearAllMocks();
    stubNavigation();
  });

  it('offers the key on a coach screen card the coach authorized, which had no action', async () => {
    getProvidersStatus.mockResolvedValue({
      providers: [{ ...intervalsCard(false), connected: true, connection_type: 'oauth' }],
    });
    const user = userEvent.setup();
    renderCards(undefined, { coachKey: true });

    await user.click(await screen.findByText(i18n.t('shell.intervalsCoachKeyAction')));

    expect(await screen.findByTestId('intervals-modal')).toHaveAttribute('data-offers-authorize', 'false');
    // The key replaces the coach's authorization (carnet#1828).
    expect(screen.getByTestId('intervals-modal')).toHaveAttribute('data-replaces-authorization', 'true');
    expect(assign).not.toHaveBeenCalled();
  });

  it('leaves an authorized card inert outside a coach screen', async () => {
    getProvidersStatus.mockResolvedValue({
      providers: [{ ...intervalsCard(false), connected: true, connection_type: 'oauth' }],
    });
    renderCards();

    await screen.findByTestId('provider-card-intervals_icu');
    expect(screen.queryByText(i18n.t('shell.intervalsCoachKeyAction'))).toBeNull();
  });
});

// JF, 2026-10-27: session reads are never dropped, "this is major." Importing
// your own data arrives beside the connections, never in place of one: the
// Strava and Garmin credential logins stay offered on the same cards, and
// each card the server names an export for carries its own export link.
describe('ProviderConnectionCards — importing your own data sits beside the credential login', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    stubNavigation();
  });

  const withExport = <T extends object>(card: T, archive_source: string | null) => ({
    ...card,
    history: { state: 'not_applicable' as const, sign_in_target: null, archive_source },
  });

  it('keeps the Strava and Garmin credential logins when the seats are gone, each with its export link', async () => {
    getProvidersStatus.mockResolvedValue({
      providers: [withExport(stravaCard('mirror'), 'strava_archive'), withExport(garminCard('mirror'), 'garmin_archive')],
    });
    const user = userEvent.setup();
    renderCards();

    const strava = await screen.findByLabelText('Connect to Strava');
    const link = screen.getByTestId('provider-export-sciotte');
    expect(
      strava.compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the export link comes after its provider row',
    ).toBeTruthy();
    expect(link).toHaveAccessibleName(`${i18n.t('providers.import.cardLink')} (Strava)`);

    await user.click(strava);
    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('strava');

    await user.click(screen.getByLabelText(/^Connect to Garmin/));
    expect(await screen.findByTestId('sciotte-modal')).toHaveTextContent('garmin');
  });

  it('opens the import window on the card\'s export, not a connection', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [withExport(garminCard('oauth'), 'garmin_archive')] });
    const user = userEvent.setup();
    renderCards();

    await user.click(await screen.findByTestId('provider-export-sciotte_garmin'));

    expect(window.open).toHaveBeenCalledWith('/import#garmin', '_blank');
    expect(assign).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('lists the import link below the provider rows, opening the source list (Apple Health has no card)', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [stravaCard('mirror'), garminCard('mirror')] });
    const user = userEvent.setup();
    renderCards();

    const garmin = await screen.findByLabelText(/^Connect to Garmin/);
    const link = screen.getByTestId('import-own-data-link');
    expect(link).toHaveTextContent(i18n.t('providers.import.link'));
    expect(link).toHaveTextContent(i18n.t('providers.import.linkHint'));
    expect(
      garmin.compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the import link comes after the provider rows',
    ).toBeTruthy();

    await user.click(link);
    expect(window.open).toHaveBeenCalledWith('/import', '_blank');
    expect(assign).not.toHaveBeenCalled();
    expect(screen.queryByTestId('sciotte-modal')).not.toBeInTheDocument();
  });

  it('offers no export link where the server names no source, or one this build cannot show', async () => {
    getProvidersStatus.mockResolvedValue({
      providers: [withExport(stravaCard('oauth'), null), withExport(garminCard('oauth'), 'fit_zip_archive')],
    });
    renderCards();

    await screen.findByLabelText('Connect to Strava');
    expect(screen.queryByTestId('provider-export-sciotte')).not.toBeInTheDocument();
    expect(screen.queryByTestId('provider-export-sciotte_garmin')).not.toBeInTheDocument();
  });
});
