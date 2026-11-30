// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests « Une séance pour {date} » — the sport usual for the weekday picked, that sport's ideas added on the date, a blank in that sport
// ABOUTME: Adding closes the sheet; « Écrire ma propre séance » hands the editor an add on the date (carnet#1843)

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { SessionPreviewRequest } from '@pierre/shared-types';
import { sportLabel } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import DaySessionSheet from '../DaySessionSheet';
import { CATALOGUE, fortnight, ownRead, previewFor } from './panelFixtures';

const api = vi.hoisted(() => ({
  getOwnFamilies: vi.fn(),
  previewOwnSession: vi.fn(),
  addOwnSession: vi.fn(),
}));

vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnFamilies: (...a: unknown[]) => api.getOwnFamilies(...a),
    previewOwnSession: (...a: unknown[]) => api.previewOwnSession(...a),
    addOwnSession: (...a: unknown[]) => api.addOwnSession(...a),
  },
}));

function renderSheet(date: string) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const onOpenEditor = vi.fn();
  const onClose = vi.fn();
  const { weeks, habits } = fortnight();
  render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <DaySessionSheet date={date} weeks={weeks} habits={habits} onOpenEditor={onOpenEditor} onClose={onClose} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { onOpenEditor, onClose };
}

const rowsOf = () =>
  within(screen.getByTestId('plan-ideas'))
    .getAllByRole('listitem')
    .map((row) => row.getAttribute('data-testid'));

describe('DaySessionSheet', () => {
  beforeEach(() => {
    api.getOwnFamilies.mockResolvedValue(CATALOGUE);
    api.previewOwnSession.mockImplementation((request: SessionPreviewRequest) => Promise.resolve(previewFor(request)));
    api.addOwnSession.mockResolvedValue(ownRead());
  });

  afterEach(() => vi.clearAllMocks());

  it('opens on the sport the athlete usually does that weekday, and lists only its ideas', async () => {
    renderSheet('2026-12-01');

    const ride = await screen.findByTestId('plan-day-sport-ride');
    expect(ride).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('plan-day-sport-run')).toHaveAttribute('aria-pressed', 'false');
    expect(rowsOf()).toEqual(['plan-idea-vo2max-short-ride', 'plan-idea-endurance-ride', 'plan-idea-sweet-spot-ride']);
  });

  it('lists another sport once its chip is picked', async () => {
    const user = userEvent.setup();
    renderSheet('2026-12-01');

    await user.click(await screen.findByRole('button', { name: sportLabel(i18n.t, 'swim') }));
    expect(rowsOf()).toEqual(['plan-idea-endurance-swim']);
  });

  it('adds an idea on its date, offering no other, then closes', async () => {
    const user = userEvent.setup();
    const { onClose } = renderSheet('2026-11-26');

    await screen.findByTestId('plan-ideas');
    expect(screen.queryByTestId('plan-idea-pick-endurance-run')).toBeNull();
    await user.click(screen.getByTestId('plan-idea-add-endurance-run'));
    await waitFor(() => expect(api.addOwnSession).toHaveBeenCalledTimes(1));
    expect(api.addOwnSession.mock.calls[0][0]).toBe('2026-11-26');
    // An idea added from the day sheet is the day sheet's add.
    expect(api.addOwnSession.mock.calls[0][3]).toBe('day_sheet');
    expect(screen.getByTestId('plan-idea-add-endurance-run')).toHaveTextContent('Add');
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it('opens a blank in the picked sport on the date, and steps aside', async () => {
    const user = userEvent.setup();
    const { onOpenEditor, onClose } = renderSheet('2026-11-27');

    await screen.findByTestId('plan-ideas');
    await user.click(screen.getByTestId('plan-day-sport-swim'));
    await user.click(screen.getByTestId('plan-day-write-own'));
    const opening = onOpenEditor.mock.calls[0][0];
    expect(opening).toEqual(expect.objectContaining({ mode: 'add', sport: 'swim', origin: 'day_sheet' }));
    expect(opening.day.date).toBe('2026-11-27');
    // Friday's long ride is the date's entry the blank goes after.
    expect(opening.entries.map((entry: { workout: string }) => entry.workout)).toEqual(['Long ride']);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  describe('copy', () => {
    it('names the date it adds on', async () => {
      renderSheet('2026-12-01');
      expect(await screen.findByRole('dialog', { name: 'A session for Tue, Dec 1' })).toBeInTheDocument();
    });
  });
});
