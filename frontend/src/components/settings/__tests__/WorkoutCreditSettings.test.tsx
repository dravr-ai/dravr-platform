// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins the "Credit Dravr on my workouts" switch — on by default, turning it off writes the server preference
// ABOUTME: A refused write says so and the switch goes back to what the server holds (carnet#2019)

import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import WorkoutCreditSettings from '../WorkoutCreditSettings';

type Prefs = { credit_dravr: boolean };

const api = vi.hoisted(() => ({
  getWorkoutPreferences: vi.fn<() => Promise<Prefs>>(),
  updateWorkoutPreferences: vi.fn<(change: Partial<Prefs>) => Promise<Prefs>>(),
}));

vi.mock('../../../services/api', () => ({
  athleteApi: {
    getWorkoutPreferences: api.getWorkoutPreferences,
    updateWorkoutPreferences: api.updateWorkoutPreferences,
  },
}));

// The switch's strings arrive in the shared catalogue from dravr-contremaitre.
// Until they do, give English copy for them without overwriting the catalogue's
// own, and read the label through i18n so either copy satisfies the test.
beforeAll(() => {
  i18n.addResourceBundle(
    'en',
    'translation',
    {
      settings: {
        workoutCredit: 'Credit Dravr on my workouts',
        workoutCreditDescription: 'Adds " · Dravr" to the names of the workouts Dravr writes to your calendar.',
        workoutCreditSaveFailed: 'Your choice could not be saved. Try again.',
      },
    },
    true,
    false,
  );
});

function renderSettings() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <WorkoutCreditSettings />
    </QueryClientProvider>,
  );
}

const label = () => i18n.t('settings.workoutCredit');

beforeEach(() => {
  vi.clearAllMocks();
});

describe('WorkoutCreditSettings', () => {
  it('reads on for an athlete who chose nothing and turns the credit off', async () => {
    api.getWorkoutPreferences.mockResolvedValue({ credit_dravr: true });
    api.updateWorkoutPreferences.mockResolvedValue({ credit_dravr: false });
    renderSettings();

    const toggle = screen.getByRole('switch', { name: label() });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByText(i18n.t('settings.workoutCreditDescription'))).toBeInTheDocument();

    await userEvent.click(toggle);
    expect(api.updateWorkoutPreferences).toHaveBeenCalledWith({ credit_dravr: false });
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'false'));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('turns a credit the athlete switched off back on', async () => {
    api.getWorkoutPreferences.mockResolvedValue({ credit_dravr: false });
    api.updateWorkoutPreferences.mockResolvedValue({ credit_dravr: true });
    renderSettings();

    const toggle = screen.getByRole('switch', { name: label() });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toHaveAttribute('aria-checked', 'false');

    await userEvent.click(toggle);
    expect(api.updateWorkoutPreferences).toHaveBeenCalledWith({ credit_dravr: true });
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'true'));
  });

  it('is disabled until the server answers, showing the default an athlete who chose nothing reads', () => {
    api.getWorkoutPreferences.mockImplementation(() => new Promise<Prefs>(() => {}));
    renderSettings();

    const toggle = screen.getByRole('switch', { name: label() });
    expect(toggle).toBeDisabled();
    expect(toggle).toHaveAttribute('aria-checked', 'true');
  });

  it('says a refused change failed and shows what the server still holds', async () => {
    api.getWorkoutPreferences.mockResolvedValue({ credit_dravr: true });
    api.updateWorkoutPreferences.mockRejectedValue(new Error('503'));
    renderSettings();

    const toggle = screen.getByRole('switch', { name: label() });
    await waitFor(() => expect(toggle).toBeEnabled());

    await userEvent.click(toggle);
    expect(await screen.findByRole('alert')).toHaveTextContent(i18n.t('settings.workoutCreditSaveFailed'));
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'true'));
  });
});
