// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the privacy settings' consent switches — AI use, health records, and workouts sent to Garmin, one tap each way
// ABOUTME: The oauth API is mocked at the services barrel; assertions read the switch state, the calls and the status line

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { i18n } from '@pierre/i18n';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import AiConsentSettings from '../AiConsentSettings';

const getProvidersStatus = vi.fn();
const grantAiConsent = vi.fn();
const withdrawAiConsent = vi.fn();
const getAiConsent = vi.fn();
const grantTransferConsent = vi.fn();
const withdrawTransferConsent = vi.fn();

vi.mock('../../../services/api', () => ({
  oauthApi: {
    getProvidersStatus: (...a: unknown[]) => getProvidersStatus(...a),
    grantAiConsent: (...a: unknown[]) => grantAiConsent(...a),
    withdrawAiConsent: (...a: unknown[]) => withdrawAiConsent(...a),
    getAiConsent: (...a: unknown[]) => getAiConsent(...a),
    grantTransferConsent: (...a: unknown[]) => grantTransferConsent(...a),
    withdrawTransferConsent: (...a: unknown[]) => withdrawTransferConsent(...a),
  },
}));

vi.mock('../../../hooks/useAuth', () => ({
  useAuth: () => ({ isAuthenticated: true }),
}));

function card(provider: string, display_name: string, connected: boolean, ai_consent?: boolean) {
  return {
    provider,
    display_name,
    description: '',
    requires_oauth: true,
    connected,
    needs_reauth: false,
    capabilities: [],
    consent_required: ai_consent === false,
    ...(ai_consent === undefined ? {} : { ai_consent }),
  };
}

function renderPane() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <AiConsentSettings />
    </QueryClientProvider>,
  );
}

describe('AiConsentSettings', () => {
  let whoopConsent: boolean;
  let recordsConsent: boolean;
  let intimateConsent: boolean;

  beforeEach(() => {
    vi.clearAllMocks();
    whoopConsent = true;
    recordsConsent = false;
    intimateConsent = false;
    getAiConsent.mockImplementation(async (key: string) => {
      if (key === 'sensitive_t2') return recordsConsent;
      if (key === 'sensitive_t3') return intimateConsent;
      return null;
    });
    getProvidersStatus.mockImplementation(async () => ({
      providers: [
        card('whoop', 'WHOOP', true, whoopConsent),
        card('strava', 'Strava', true),
        card('nolio', 'Nolio', false, true),
      ],
    }));
    withdrawAiConsent.mockImplementation(async (key: string) => {
      if (key === 'sensitive_t2') recordsConsent = false;
      else if (key === 'sensitive_t3') intimateConsent = false;
      else whoopConsent = false;
    });
    grantAiConsent.mockImplementation(async (key: string) => {
      if (key === 'sensitive_t2') recordsConsent = true;
      else if (key === 'sensitive_t3') intimateConsent = true;
      else whoopConsent = true;
    });
  });

  it('shows one switch per connected provider that asks for AI consent', async () => {
    renderPane();
    const whoop = await screen.findByTestId('ai-consent-switch-whoop');
    expect(whoop).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('switch', { name: 'Let my AI agent read WHOOP data' })).toBe(whoop);
    expect(screen.queryByTestId('ai-consent-switch-strava')).not.toBeInTheDocument();
    expect(screen.queryByTestId('ai-consent-switch-nolio')).not.toBeInTheDocument();
  });

  it('withdraws in one tap and gives it back in one tap', async () => {
    const user = userEvent.setup();
    renderPane();
    const whoop = await screen.findByTestId('ai-consent-switch-whoop');

    await user.click(whoop);
    expect(withdrawAiConsent).toHaveBeenCalledWith('whoop');
    expect(await screen.findByRole('status')).toHaveTextContent('Your agent no longer reads WHOOP data');
    await vi.waitFor(() =>
      expect(screen.getByTestId('ai-consent-switch-whoop')).toHaveAttribute('aria-checked', 'false'),
    );

    await user.click(screen.getByTestId('ai-consent-switch-whoop'));
    expect(grantAiConsent).toHaveBeenCalledWith('whoop');
    await vi.waitFor(() =>
      expect(screen.getByTestId('ai-consent-switch-whoop')).toHaveAttribute('aria-checked', 'true'),
    );
    // A first allow is not a return: no "again".
    await vi.waitFor(() =>
      expect(screen.getByRole('status')).toHaveTextContent('AI use allowed. Your agent reads WHOOP data from now on.'),
    );
  });

  it('says so when the change fails, and keeps the server state', async () => {
    withdrawAiConsent.mockRejectedValueOnce(new Error('offline'));
    const user = userEvent.setup();
    renderPane();
    await user.click(await screen.findByTestId('ai-consent-switch-whoop'));
    expect(await screen.findByRole('status')).toHaveTextContent('Could not update your AI consent');
    expect(screen.getByTestId('ai-consent-switch-whoop')).toHaveAttribute('aria-checked', 'true');
  });

  it('shows the health records switch to an account with no such provider connected', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [card('strava', 'Strava', true)] });
    renderPane();
    const records = await screen.findByRole('switch', {
      name: 'Let my AI agent read my health records (medical screening answers, injuries, lab results, clinical records, blood glucose)',
    });
    await vi.waitFor(() => expect(records).toHaveAttribute('aria-checked', 'false'));
    expect(screen.getByText('Sensitive health records')).toBeInTheDocument();
    expect(screen.queryByTestId('ai-consent-switch-whoop')).not.toBeInTheDocument();
    expect(getAiConsent).toHaveBeenCalledWith('sensitive_t2');
  });

  it('allows the health records in one tap and withdraws them in one tap', async () => {
    const user = userEvent.setup();
    renderPane();
    const records = await screen.findByTestId('ai-consent-switch-sensitive_t2');
    await vi.waitFor(() => expect(records).not.toBeDisabled());

    await user.click(records);
    expect(grantAiConsent).toHaveBeenCalledWith('sensitive_t2');
    expect(await screen.findByRole('status')).toHaveTextContent('Your agent reads these records from now on');
    await vi.waitFor(() =>
      expect(screen.getByTestId('ai-consent-switch-sensitive_t2')).toHaveAttribute('aria-checked', 'true'),
    );

    await user.click(screen.getByTestId('ai-consent-switch-sensitive_t2'));
    expect(withdrawAiConsent).toHaveBeenCalledWith('sensitive_t2');
    await vi.waitFor(() =>
      expect(screen.getByTestId('ai-consent-switch-sensitive_t2')).toHaveAttribute('aria-checked', 'false'),
    );
    expect(screen.getByRole('status')).toHaveTextContent('Your agent no longer reads these records');
  });

  it('gives the notes, memory and intimate records consent its own switch, read by Dravr\'s agent alone', async () => {
    const user = userEvent.setup();
    renderPane();
    const intimate = await screen.findByRole('switch', {
      name: "Let AI read my notes, my agent's memory and my intimate health records (cycle tracking, mental and reproductive health)",
    });
    await vi.waitFor(() => expect(intimate).not.toBeDisabled());
    expect(getAiConsent).toHaveBeenCalledWith('sensitive_t3');
    // carnet#1544: T3 never reaches an outside AI app, whatever the switch
    // says (ChefFamille 2026-11-25), so the hint is the copy saying so, never
    // the earlier one claiming Claude or ChatGPT read these records.
    const hint = screen.getByTestId('ai-consent-hint-sensitive_t3');
    expect(hint).toHaveTextContent(i18n.t('providers.aiConsent.sensitive.agentT3HintAgentOnly', { lng: 'en' }));
    expect(hint).not.toHaveTextContent(i18n.t('providers.aiConsent.sensitive.agentT3Hint', { lng: 'en' }));
    // The theme token flips with the theme, so the hint reads in light and dark.
    expect(hint).toHaveClass('text-on-surface-variant');

    await user.click(intimate);
    expect(grantAiConsent).toHaveBeenCalledWith('sensitive_t3');
    await vi.waitFor(() =>
      expect(screen.getByTestId('ai-consent-switch-sensitive_t3')).toHaveAttribute('aria-checked', 'true'),
    );
    expect(screen.getByTestId('ai-consent-switch-sensitive_t2')).toHaveAttribute('aria-checked', 'false');

    await user.click(screen.getByTestId('ai-consent-switch-sensitive_t3'));
    expect(withdrawAiConsent).toHaveBeenCalledWith('sensitive_t3');
    await vi.waitFor(() =>
      expect(screen.getByTestId('ai-consent-switch-sensitive_t3')).toHaveAttribute('aria-checked', 'false'),
    );
  });

  describe('Garmin recordings relayed through a connected service (carnet#1953)', () => {
    let garminConsent: boolean;

    beforeEach(() => {
      garminConsent = false;
      getProvidersStatus.mockImplementation(async () => ({
        providers: [
          { ...card('sciotte_garmin', 'Garmin', false, garminConsent), relayed_by: ['intervals_icu'] },
          card('intervals_icu', 'Intervals.icu', true),
        ],
      }));
      grantAiConsent.mockImplementation(async (key: string) => {
        if (key === 'sciotte_garmin') garminConsent = true;
      });
      withdrawAiConsent.mockImplementation(async (key: string) => {
        if (key === 'sciotte_garmin') garminConsent = false;
      });
    });

    it('shows the switch for a Garmin that is not connected but relayed, and allows it in one tap', async () => {
      const user = userEvent.setup();
      renderPane();
      const garmin = await screen.findByTestId('ai-consent-switch-sciotte_garmin');
      expect(garmin).toHaveAttribute('aria-checked', 'false');
      expect(screen.getByRole('switch', { name: 'Let my AI agent read Garmin data' })).toBe(garmin);
      expect(screen.queryByTestId('ai-consent-switch-intervals_icu')).not.toBeInTheDocument();
      expect(screen.queryByTestId('transfer-consent-settings')).not.toBeInTheDocument();

      await user.click(garmin);
      expect(grantAiConsent).toHaveBeenCalledWith('sciotte_garmin');
      expect(withdrawAiConsent).not.toHaveBeenCalled();
      await vi.waitFor(() =>
        expect(screen.getByTestId('ai-consent-switch-sciotte_garmin')).toHaveAttribute('aria-checked', 'true'),
      );
    });

    it('says which connected service passes the Garmin workouts on, under the switch', async () => {
      renderPane();
      await screen.findByTestId('ai-consent-switch-sciotte_garmin');
      expect(screen.getByTestId('ai-consent-relayed-sciotte_garmin')).toHaveTextContent(
        'Covers the Garmin workouts that reach Dravr through Intervals.icu.',
      );
      // The caption explains the switch; its name stays the label alone.
      expect(screen.getByRole('switch', { name: 'Let my AI agent read Garmin data' })).toBeInTheDocument();
    });

    it("names every relay once, as its card names it, joined in the reader's language", async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          {
            ...card('sciotte_garmin', 'Garmin', false, false),
            relayed_by: ['intervals_icu', 'sciotte', 'sciotte_trainingpeaks', 'strava'],
          },
          card('intervals_icu', 'Intervals.icu', true),
          card('sciotte', 'Strava', true),
          card('strava', 'Strava', true),
          card('sciotte_trainingpeaks', 'TrainingPeaks', true),
        ],
      });
      renderPane();
      expect(await screen.findByTestId('ai-consent-relayed-sciotte_garmin')).toHaveTextContent(
        'Covers the Garmin workouts that reach Dravr through Intervals.icu, Strava, and TrainingPeaks.',
      );
    });

    it('joins the relays in French for a French reader', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte_garmin', 'Garmin', false, false), relayed_by: ['intervals_icu', 'strava'] },
          card('intervals_icu', 'Intervals.icu', true),
          card('strava', 'Strava', true),
        ],
      });
      await i18n.changeLanguage('fr');
      try {
        renderPane();
        expect(await screen.findByTestId('ai-consent-relayed-sciotte_garmin')).toHaveTextContent(
          'Intervals.icu et Strava',
        );
      } finally {
        await i18n.changeLanguage('en');
      }
    });

    it('adds no caption once Garmin is connected itself', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          { ...card('sciotte_garmin', 'Garmin', true, true), relayed_by: ['intervals_icu'] },
          card('intervals_icu', 'Intervals.icu', true),
          card('whoop', 'WHOOP', true, true),
        ],
      });
      renderPane();
      await screen.findByTestId('ai-consent-switch-sciotte_garmin');
      expect(screen.queryByTestId('ai-consent-relayed-sciotte_garmin')).not.toBeInTheDocument();
      expect(screen.queryByTestId('ai-consent-relayed-whoop')).not.toBeInTheDocument();
    });

    it('shows no switch for a Garmin that is neither connected nor relayed', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [
          card('sciotte_garmin', 'Garmin', false, false),
          { ...card('sciotte_coros', 'COROS', false, false), relayed_by: [] },
          card('intervals_icu', 'Intervals.icu', true),
          card('whoop', 'WHOOP', true, true),
        ],
      });
      renderPane();
      // WHOOP's switch proves the cards have loaded before the absence is read.
      await screen.findByTestId('ai-consent-switch-whoop');
      expect(screen.queryByTestId('ai-consent-switch-sciotte_garmin')).not.toBeInTheDocument();
      expect(screen.queryByTestId('ai-consent-switch-sciotte_coros')).not.toBeInTheDocument();
    });
  });

  describe('workouts sent to your services (carnet#1390)', () => {
    let transferConsent: boolean;

    beforeEach(() => {
      transferConsent = false;
      getProvidersStatus.mockImplementation(async () => ({
        providers: [
          { ...card('sciotte_garmin', 'Garmin', true, false), transfer_consent: transferConsent },
          card('strava', 'Strava', true),
        ],
      }));
      grantTransferConsent.mockImplementation(async () => {
        transferConsent = true;
      });
      withdrawTransferConsent.mockImplementation(async () => {
        transferConsent = false;
      });
    });

    it('shows a switch for a connected Garmin that has not allowed it, and allows it in one tap', async () => {
      const user = userEvent.setup();
      renderPane();
      const garmin = await screen.findByTestId('transfer-consent-switch-sciotte_garmin');
      expect(garmin).toHaveAttribute('aria-checked', 'false');
      expect(screen.getByRole('switch', { name: 'Send planned workouts to Garmin' })).toBe(garmin);
      expect(screen.getByTestId('transfer-consent-settings')).toHaveTextContent('Workouts sent to your services');
      expect(screen.queryByTestId('transfer-consent-switch-strava')).not.toBeInTheDocument();

      await user.click(garmin);
      expect(grantTransferConsent).toHaveBeenCalledWith('sciotte_garmin');
      expect(withdrawTransferConsent).not.toHaveBeenCalled();
      expect(await screen.findByRole('status')).toHaveTextContent('Dravr sends your planned workouts to Garmin again.');
      await vi.waitFor(() =>
        expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin')).toHaveAttribute('aria-checked', 'true'),
      );

      await user.click(screen.getByTestId('transfer-consent-switch-sciotte_garmin'));
      expect(withdrawTransferConsent).toHaveBeenCalledWith('sciotte_garmin');
      await vi.waitFor(() =>
        expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin')).toHaveAttribute('aria-checked', 'false'),
      );
    });

    it('says so when the change fails', async () => {
      grantTransferConsent.mockRejectedValueOnce(new Error('offline'));
      const user = userEvent.setup();
      renderPane();
      await user.click(await screen.findByTestId('transfer-consent-switch-sciotte_garmin'));
      expect(await screen.findByRole('status')).toHaveTextContent('Could not update this setting. Please try again.');
      expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin')).toHaveAttribute('aria-checked', 'false');
    });

    it('hides the block when no connected card asks it', async () => {
      getProvidersStatus.mockResolvedValue({ providers: [card('strava', 'Strava', true)] });
      renderPane();
      await screen.findByTestId('ai-consent-sensitive');
      expect(screen.queryByTestId('transfer-consent-settings')).not.toBeInTheDocument();
    });
  });
});
