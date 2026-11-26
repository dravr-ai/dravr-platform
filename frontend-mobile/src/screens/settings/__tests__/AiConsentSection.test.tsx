// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit tests for the privacy screen's consent-to-AI-use switches — one tap withdraws, one tap gives it back, health records too
// ABOUTME: The oauth API is mocked; assertions read the switch value, the calls and the failure alert

import React from 'react';
import { Alert } from 'react-native';
import { fireEvent, render, screen, waitFor } from '@testing-library/react-native';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { AiConsentSection } from '../AiConsentSection';
import { oauthApi } from '../../../services/api';

jest.mock('../../../services/api', () => ({
  oauthApi: {
    getProvidersStatus: jest.fn(),
    grantAiConsent: jest.fn(),
    withdrawAiConsent: jest.fn(),
    getAiConsent: jest.fn(),
    grantTransferConsent: jest.fn(),
    withdrawTransferConsent: jest.fn(),
  },
}));
jest.mock('../../../contexts/AuthContext', () => ({
  useAuth: () => ({ isAuthenticated: true }),
}));

const getProvidersStatus = oauthApi.getProvidersStatus as jest.Mock;
const grantAiConsent = oauthApi.grantAiConsent as jest.Mock;
const withdrawAiConsent = oauthApi.withdrawAiConsent as jest.Mock;
const getAiConsent = oauthApi.getAiConsent as jest.Mock;
const grantTransferConsent = oauthApi.grantTransferConsent as jest.Mock;
const withdrawTransferConsent = oauthApi.withdrawTransferConsent as jest.Mock;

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

function renderSection() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <AiConsentSection />
    </QueryClientProvider>,
  );
}

describe('AiConsentSection', () => {
  let whoopConsent: boolean;
  let recordsConsent: boolean;
  let intimateConsent: boolean;

  beforeEach(() => {
    jest.clearAllMocks();
    jest.spyOn(Alert, 'alert').mockImplementation(() => undefined);
    whoopConsent = true;
    recordsConsent = false;
    intimateConsent = false;
    getAiConsent.mockImplementation(async (key: string) => {
      if (key === 'sensitive_t2') return recordsConsent;
      if (key === 'sensitive_t3') return intimateConsent;
      return null;
    });
    getProvidersStatus.mockImplementation(async () => ({
      providers: [card('whoop', 'WHOOP', true, whoopConsent), card('strava', 'Strava', true)],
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

  it('shows a switch only for a connected provider that asks for AI consent', async () => {
    renderSection();
    expect((await screen.findByTestId('ai-consent-switch-whoop')).props.value).toBe(true);
    expect(screen.queryByTestId('ai-consent-switch-strava')).toBeNull();
  });

  it('withdraws in one tap and gives it back in one tap', async () => {
    renderSection();
    fireEvent(await screen.findByTestId('ai-consent-switch-whoop'), 'valueChange', false);
    await waitFor(() => expect(withdrawAiConsent).toHaveBeenCalledWith('whoop'));
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-whoop').props.value).toBe(false));

    fireEvent(screen.getByTestId('ai-consent-switch-whoop'), 'valueChange', true);
    await waitFor(() => expect(grantAiConsent).toHaveBeenCalledWith('whoop'));
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-whoop').props.value).toBe(true));
  });

  it('alerts on failure and keeps the server state', async () => {
    withdrawAiConsent.mockRejectedValueOnce(new Error('offline'));
    renderSection();
    fireEvent(await screen.findByTestId('ai-consent-switch-whoop'), 'valueChange', false);
    await waitFor(() => expect(Alert.alert).toHaveBeenCalled());
    expect(screen.getByTestId('ai-consent-switch-whoop').props.value).toBe(true);
  });

  it('shows only the health records switch while no such provider is connected', async () => {
    getProvidersStatus.mockResolvedValue({ providers: [card('strava', 'Strava', true)] });
    renderSection();
    await waitFor(() => expect(getProvidersStatus).toHaveBeenCalled());
    expect(screen.queryByTestId('privacy-section-ai-consent')).toBeNull();
    expect(screen.getByTestId('privacy-section-sensitive-records')).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t2').props.value).toBe(false));
    expect(getAiConsent).toHaveBeenCalledWith('sensitive_t2');
    expect(screen.getByText('Sensitive health records')).toBeTruthy();
  });

  it('allows the health records in one tap and withdraws them in one tap', async () => {
    renderSection();
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t2').props.disabled).toBe(false));
    fireEvent(screen.getByTestId('ai-consent-switch-sensitive_t2'), 'valueChange', true);
    await waitFor(() => expect(grantAiConsent).toHaveBeenCalledWith('sensitive_t2'));
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t2').props.value).toBe(true));

    fireEvent(screen.getByTestId('ai-consent-switch-sensitive_t2'), 'valueChange', false);
    await waitFor(() => expect(withdrawAiConsent).toHaveBeenCalledWith('sensitive_t2'));
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t2').props.value).toBe(false));
  });

  it('gives the intimate records consent its own switch, read by Dravr\'s agent alone', async () => {
    renderSection();
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t3').props.disabled).toBe(false));
    expect(getAiConsent).toHaveBeenCalledWith('sensitive_t3');
    expect(
      screen.getByText("Let AI read my notes, my agent's memory and my intimate health records (cycle tracking, mental and reproductive health)"),
    ).toBeTruthy();
    // carnet#1544: T3 never reaches an outside AI app, whatever the switch
    // says (ChefFamille 2026-11-25), so the hint is the copy saying so, never
    // the earlier one claiming Claude or ChatGPT read these records.
    const hint = screen.getByTestId('ai-consent-hint-sensitive_t3');
    expect(hint.props.children).toBe(i18n.t('providers.aiConsent.sensitive.agentT3HintAgentOnly', { lng: 'en' }));
    // The theme token flips with the theme, so the hint reads in light and dark.
    expect(hint.props.className).toContain('text-text-secondary');

    fireEvent(screen.getByTestId('ai-consent-switch-sensitive_t3'), 'valueChange', true);
    await waitFor(() => expect(grantAiConsent).toHaveBeenCalledWith('sensitive_t3'));
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t3').props.value).toBe(true));
    expect(screen.getByTestId('ai-consent-switch-sensitive_t2').props.value).toBe(false);

    fireEvent(screen.getByTestId('ai-consent-switch-sensitive_t3'), 'valueChange', false);
    await waitFor(() => expect(withdrawAiConsent).toHaveBeenCalledWith('sensitive_t3'));
    await waitFor(() => expect(screen.getByTestId('ai-consent-switch-sensitive_t3').props.value).toBe(false));
  });

  describe('the workouts sent to a provider (carnet#1390)', () => {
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

    it('shows one switch per connected provider whose card carries the transfer consent', async () => {
      renderSection();
      expect(await screen.findByTestId('privacy-section-transfer-consent')).toBeTruthy();
      expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin').props.value).toBe(false);
      expect(screen.queryByTestId('transfer-consent-switch-strava')).toBeNull();
    });

    it('gives it in one tap and withdraws it in one tap, by the card id', async () => {
      renderSection();
      fireEvent(await screen.findByTestId('transfer-consent-switch-sciotte_garmin'), 'valueChange', true);
      await waitFor(() => expect(grantTransferConsent).toHaveBeenCalledWith('sciotte_garmin'));
      await waitFor(() => expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin').props.value).toBe(true));

      fireEvent(screen.getByTestId('transfer-consent-switch-sciotte_garmin'), 'valueChange', false);
      await waitFor(() => expect(withdrawTransferConsent).toHaveBeenCalledWith('sciotte_garmin'));
      await waitFor(() => expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin').props.value).toBe(false));
    });

    it('alerts on failure and keeps the server state', async () => {
      grantTransferConsent.mockRejectedValueOnce(new Error('offline'));
      renderSection();
      fireEvent(await screen.findByTestId('transfer-consent-switch-sciotte_garmin'), 'valueChange', true);
      await waitFor(() => expect(Alert.alert).toHaveBeenCalled());
      expect(screen.getByTestId('transfer-consent-switch-sciotte_garmin').props.value).toBe(false);
    });

    it('hides the block while no connected card carries it', async () => {
      getProvidersStatus.mockResolvedValue({
        providers: [{ ...card('sciotte_garmin', 'Garmin', false), transfer_consent: false }, card('strava', 'Strava', true)],
      });
      renderSection();
      await waitFor(() => expect(getProvidersStatus).toHaveBeenCalled());
      await screen.findByTestId('privacy-section-sensitive-records');
      expect(screen.queryByTestId('privacy-section-transfer-consent')).toBeNull();
    });
  });
});
