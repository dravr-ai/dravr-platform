// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests « Nouveautés par courriel »: the stored choice is checked, a pick is saved from Settings, the policy link (carnet#2015)
// ABOUTME: And that the group is absent without the whats_new flag, and a refused save puts the stored choice back

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { describeApiError } from '@pierre/ui-logic';
import type { ProductUpdatesPreferences } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import ProductUpdatesEmailSettings from '../ProductUpdatesEmailSettings';

const getMyFeatures = vi.fn();
const getPreferences = vi.fn();
const updatePreferences = vi.fn();

vi.mock('../../../services/api', () => ({
  featureFlagsApi: { getMyFeatures: () => getMyFeatures() },
  whatsNewApi: {
    getPreferences: () => getPreferences(),
    updatePreferences: (body: unknown) => updatePreferences(body),
    dismissAsk: vi.fn(),
  },
}));

const STORED: ProductUpdatesPreferences = {
  enabled: true,
  email_frequency: 'off',
  ask_pending: false,
  email: 'marie@example.com',
};

function renderSettings() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ToastProvider>
        <ProductUpdatesEmailSettings />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

describe('What\'s new by email in Settings', () => {
  beforeEach(async () => {
    vi.clearAllMocks();
    await i18n.changeLanguage('en');
    getMyFeatures.mockResolvedValue({ flags: { whats_new: true }, known: [] });
    getPreferences.mockResolvedValue(STORED);
    updatePreferences.mockImplementation(async (body: { email_frequency: string }) => ({
      ...STORED,
      email_frequency: body.email_frequency,
    }));
  });

  it('offers every week, major launches only and no, with the stored choice checked', async () => {
    renderSettings();
    const group = await screen.findByTestId('product-updates-settings');

    expect(within(group).getAllByRole('radio').map((radio) => (radio as HTMLInputElement).value)).toEqual([
      'weekly',
      'launches',
      'off',
    ]);
    expect(screen.getByTestId('product-updates-frequency-off')).toBeChecked();
    expect(screen.getByTestId('product-updates-frequency-weekly')).not.toBeChecked();
    expect(group.textContent).toContain(i18n.t('whatsNew.settings.emailDescription', { email: 'marie@example.com' }));
  });

  it('saves a pick with the settings source and keeps it checked', async () => {
    const user = userEvent.setup();
    renderSettings();

    await user.click(await screen.findByTestId('product-updates-frequency-launches'));

    await waitFor(() =>
      expect(updatePreferences).toHaveBeenCalledWith({
        email_frequency: 'launches',
        source: 'settings',
        surface: 'web',
      }),
    );
    await waitFor(() => expect(screen.getByTestId('product-updates-frequency-launches')).toBeChecked());
  });

  it('puts the stored choice back and says so when the save is refused', async () => {
    // A refusal the server words as a validation failure.
    const refusal = { response: { status: 422, data: {} } };
    updatePreferences.mockRejectedValue(refusal);
    const user = userEvent.setup();
    renderSettings();

    await user.click(await screen.findByTestId('product-updates-frequency-weekly'));

    expect(await within(screen.getByTestId('toast-stack')).findByText(describeApiError(refusal, { t: (key, params) => i18n.t(key, params), fallbackKey: 'errors.unknown' }))).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId('product-updates-frequency-off')).toBeChecked());
  });

  it('links the policy\'s product updates section, in French for a French reader', async () => {
    renderSettings();
    const link = await screen.findByTestId('product-updates-privacy-link');
    expect(link).toHaveAttribute('href', 'https://dravr.ai/privacy#product-updates');
    expect(link).toHaveAttribute('target', '_blank');

    await i18n.changeLanguage('fr');
    await waitFor(() =>
      expect(screen.getByTestId('product-updates-privacy-link')).toHaveAttribute(
        'href',
        'https://dravr.ai/fr/privacy#product-updates',
      ),
    );
    await i18n.changeLanguage('en');
  });

  it('is absent, and reads nothing, without the whats_new flag', async () => {
    getMyFeatures.mockResolvedValue({ flags: {}, known: [] });
    renderSettings();

    await waitFor(() => expect(getMyFeatures).toHaveBeenCalled());
    expect(screen.queryByTestId('product-updates-settings')).toBeNull();
    expect(getPreferences).not.toHaveBeenCalled();
  });

  it('is absent when the server has What\'s new off for the account', async () => {
    getPreferences.mockResolvedValue({ ...STORED, enabled: false });
    renderSettings();

    await waitFor(() => expect(getPreferences).toHaveBeenCalled());
    expect(screen.queryByTestId('product-updates-settings')).toBeNull();
  });
});
