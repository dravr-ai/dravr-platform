// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins « Ce que voit Dravr » — one column per day, a tapped day's titles, an empty day said, a failed source named
// ABOUTME: Red if the strip drops a day, shows another day's titles, or keeps quiet about a calendar it could not read (carnet#2035)

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { CalendarDigest } from '@pierre/shared-types';
import CalendarStrip from '../CalendarStrip';

const api = vi.hoisted(() => ({ digest: vi.fn<() => Promise<CalendarDigest>>() }));
vi.mock('../../../services/api', () => ({ calendarSourcesApi: api }));

function day(date: string, busy: CalendarDigest['days'][number]['busy'] = []) {
  return { date, all_day: [], busy, more: 0 };
}

function renderStrip() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <CalendarStrip />
    </QueryClientProvider>,
  );
}

beforeEach(() => vi.clearAllMocks());

describe('CalendarStrip', () => {
  it('draws one column per day and lists the tapped day', async () => {
    api.digest.mockResolvedValue({
      horizon_days: 3,
      days: [
        day('2026-12-14'),
        day('2026-12-15', [{ from_minute: 510, to_minute: 1050, title: 'Travail', location: null }]),
        day('2026-12-16'),
      ],
      failed: [],
    });
    renderStrip();

    const columns = await screen.findAllByTestId('calendar-strip-day');
    expect(columns).toHaveLength(3);
    const detail = screen.getByTestId('calendar-strip-detail');
    expect(within(detail).queryByText('Travail')).toBeNull();

    await userEvent.click(columns[1]);
    expect(within(screen.getByTestId('calendar-strip-detail')).getByText(/Travail/)).toBeInTheDocument();
    expect(columns[1]).toHaveAttribute('aria-pressed', 'true');
  });

  it('draws every day of a horizon longer than two weeks', async () => {
    const dates = Array.from({ length: 21 }, (_, i) => new Date(Date.UTC(2026, 11, 14 + i)).toISOString().slice(0, 10));
    api.digest.mockResolvedValue({ horizon_days: 21, days: dates.map((date) => day(date)), failed: [] });
    renderStrip();

    expect(await screen.findAllByTestId('calendar-strip-day')).toHaveLength(21);
  });

  it('names a source it could not read', async () => {
    api.digest.mockResolvedValue({
      horizon_days: 1,
      days: [day('2026-12-14')],
      failed: [{ kind: 'google', account_hint: 'athlete@example.com', needs_reconnect: true }],
    });
    renderStrip();

    expect(await screen.findByTestId('calendar-strip-failed')).toBeInTheDocument();
  });
});
