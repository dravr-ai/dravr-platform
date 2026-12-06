// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests Home's What's new question: each answer sends its own call, and the strip shows only while it should (carnet#2016)
// ABOUTME: Hidden without the whats_new flag, once answered, and for an account the server has What's new off for

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { describeApiError } from '@pierre/ui-logic';
import type { ProductUpdatesPreferences } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import { WhatsNewAsk } from '../WhatsNewAsk';

const getMyFeatures = vi.fn();
const getPreferences = vi.fn();
const updatePreferences = vi.fn();
const dismissAsk = vi.fn();

vi.mock('../../../services/api', () => ({
  featureFlagsApi: { getMyFeatures: () => getMyFeatures() },
  whatsNewApi: {
    getPreferences: () => getPreferences(),
    updatePreferences: (body: unknown) => updatePreferences(body),
    dismissAsk: (body: unknown) => dismissAsk(body),
  },
}));

const ASKING: ProductUpdatesPreferences = {
  enabled: true,
  email_frequency: 'off',
  ask_pending: true,
  email: 'marie@example.com',
};

function renderAsk() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ToastProvider>
        <WhatsNewAsk />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

describe('Home\'s What\'s new question', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getMyFeatures.mockResolvedValue({ flags: { whats_new: true }, known: [] });
    getPreferences.mockResolvedValue(ASKING);
    updatePreferences.mockResolvedValue({ ...ASKING, email_frequency: 'weekly', ask_pending: false });
    dismissAsk.mockResolvedValue({ ...ASKING, ask_pending: false });
  });

  it('asks with two text buttons above the composer, neither of them filled', async () => {
    renderAsk();
    const strip = await screen.findByTestId('whats-new-ask');
    expect(within(strip).getByRole('region')).toBeInTheDocument();
    for (const id of ['whats-new-ask-yes', 'whats-new-ask-not-now']) {
      expect(screen.getByTestId(id).className).not.toMatch(/\b(btn-primary|bg-primary)\b/);
    }
  });

  it('turns the weekly email on from the question, says so, and stops asking', async () => {
    const user = userEvent.setup();
    renderAsk();

    await user.click(await screen.findByTestId('whats-new-ask-yes'));

    await waitFor(() =>
      expect(updatePreferences).toHaveBeenCalledWith({
        email_frequency: 'weekly',
        source: 'in_app_ask',
        surface: 'web',
      }),
    );
    expect(dismissAsk).not.toHaveBeenCalled();
    expect(await within(screen.getByTestId('toast-stack')).findByText(i18n.t('whatsNew.ask.confirmed'))).toBeInTheDocument();
    // The stored answer no longer asks, so the strip is gone.
    await waitFor(() => expect(screen.queryByTestId('whats-new-ask')).toBeNull());
  });

  it('stops asking on « Pas maintenant » and turns nothing on', async () => {
    const user = userEvent.setup();
    renderAsk();

    await user.click(await screen.findByTestId('whats-new-ask-not-now'));

    await waitFor(() => expect(dismissAsk).toHaveBeenCalledWith({ surface: 'web' }));
    expect(updatePreferences).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByTestId('whats-new-ask')).toBeNull());
  });

  it('keeps asking and says so when the answer could not be saved', async () => {
    // A refusal the server words as a validation failure.
    const refusal = { response: { status: 422, data: {} } };
    updatePreferences.mockRejectedValue(refusal);
    const user = userEvent.setup();
    renderAsk();

    await user.click(await screen.findByTestId('whats-new-ask-yes'));

    expect(await within(screen.getByTestId('toast-stack')).findByText(describeApiError(refusal, { t: (key, params) => i18n.t(key, params), fallbackKey: 'errors.unknown' }))).toBeInTheDocument();
    expect(screen.getByTestId('whats-new-ask')).toBeInTheDocument();
  });

  it('is not there, and reads nothing, without the whats_new flag', async () => {
    getMyFeatures.mockResolvedValue({ flags: { whats_new: false }, known: [] });
    renderAsk();

    await waitFor(() => expect(getMyFeatures).toHaveBeenCalled());
    expect(screen.queryByTestId('whats-new-ask')).toBeNull();
    expect(getPreferences).not.toHaveBeenCalled();
  });

  it('is not there once the question has been answered', async () => {
    getPreferences.mockResolvedValue({ ...ASKING, ask_pending: false });
    renderAsk();

    await waitFor(() => expect(getPreferences).toHaveBeenCalled());
    expect(screen.queryByTestId('whats-new-ask')).toBeNull();
  });

  it('is not there when the server has What\'s new off for the account', async () => {
    getPreferences.mockResolvedValue({ ...ASKING, enabled: false });
    renderAsk();

    await waitFor(() => expect(getPreferences).toHaveBeenCalled());
    expect(screen.queryByTestId('whats-new-ask')).toBeNull();
  });
});
