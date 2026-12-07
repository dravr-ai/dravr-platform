// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins Agendas' « Dravr lit » — connect from empty, count calendars, reconnect a refused account, disconnect after a confirm
// ABOUTME: Red if a toggle stores the wrong ids, a refused account offers checkboxes, or a calendar return goes unsaid (carnet#2035)

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { CalendarSource, CalendarSourcesResponse } from '@pierre/shared-types';
import CalendarSourcesSettings from '../CalendarSourcesSettings';
import { OAUTH_RESULT_KEY } from '../../../utils/oauthReturn';

const api = vi.hoisted(() => ({
  list: vi.fn<() => Promise<CalendarSourcesResponse>>(),
  connectUrl: vi.fn<(kind: string) => Promise<{ authorize_url: string }>>(),
  setSelection: vi.fn<(id: string, body: { calendars: string[] }) => Promise<CalendarSourcesResponse>>(),
  disconnect: vi.fn<(id: string) => Promise<CalendarSourcesResponse>>(),
  digest: vi.fn(() => Promise.resolve({ horizon_days: 14, days: [], failed: [] })),
}));
const start = vi.hoisted(() => vi.fn<(url: string) => void>());

vi.mock('../../../services/api', () => ({ calendarSourcesApi: api }));
vi.mock('../../../utils/oauthReturn', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../utils/oauthReturn')>()),
  startOAuthInThisTab: start,
}));

const personal: CalendarSource = {
  id: 'src-1',
  kind: 'google',
  account_hint: 'athlete@example.com',
  status: 'active',
  calendars: [
    { id: 'athlete@example.com', name: 'Phil', primary: true, selected: true },
    { id: 'family@group.calendar.google.com', name: 'Famille', primary: false, selected: false },
  ],
};

function renderSettings() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <CalendarSourcesSettings />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
});

describe('CalendarSourcesSettings', () => {
  it('offers the Google connect when nothing is connected, and starts it in this tab', async () => {
    api.list.mockResolvedValue({ sources: [] });
    api.connectUrl.mockResolvedValue({ authorize_url: 'https://accounts.google.com/o/oauth2/v2/auth?x=1' });
    renderSettings();

    await userEvent.click(await screen.findByTestId('calendar-source-connect'));

    await waitFor(() => expect(start).toHaveBeenCalledWith('https://accounts.google.com/o/oauth2/v2/auth?x=1'));
    expect(api.connectUrl).toHaveBeenCalledWith('google');
  });

  it('states the horizon the server reads, not a number of its own', async () => {
    api.list.mockResolvedValue({ sources: [] });
    api.digest.mockResolvedValueOnce({ horizon_days: 21, days: [], failed: [] });
    renderSettings();

    expect(await screen.findByText(/next 21 days/)).toBeInTheDocument();
  });

  it('stores the calendars that count when one is ticked', async () => {
    api.list.mockResolvedValue({ sources: [personal] });
    api.setSelection.mockResolvedValue({ sources: [personal] });
    renderSettings();

    const boxes = await screen.findAllByTestId('calendar-source-calendar');
    await userEvent.click(boxes[1]);

    await waitFor(() =>
      expect(api.setSelection).toHaveBeenCalledWith('src-1', {
        calendars: ['athlete@example.com', 'family@group.calendar.google.com'],
      }),
    );
  });

  it('asks to reconnect a refused account and offers no checkboxes for it', async () => {
    api.list.mockResolvedValue({ sources: [{ ...personal, status: 'needs_reauth', calendars: [] }] });
    renderSettings();

    expect(await screen.findByTestId('calendar-source-needs-reauth')).toBeInTheDocument();
    expect(screen.getByTestId('calendar-source-reconnect')).toBeInTheDocument();
    expect(screen.queryByTestId('calendar-source-calendar')).toBeNull();
  });

  it('disconnects only after the confirm', async () => {
    api.list.mockResolvedValue({ sources: [personal] });
    api.disconnect.mockResolvedValue({ sources: [] });
    renderSettings();

    await userEvent.click(await screen.findByTestId('calendar-source-disconnect'));
    expect(api.disconnect).not.toHaveBeenCalled();
    const dialog = await screen.findByRole('dialog');
    await userEvent.click(within(dialog).getAllByRole('button').at(-1) as HTMLElement);

    await waitFor(() => expect(api.disconnect).toHaveBeenCalledWith('src-1'));
  });

  it('says a calendar connect came back refused, and leaves other providers’ results alone', async () => {
    api.list.mockResolvedValue({ sources: [] });
    localStorage.setItem(
      OAUTH_RESULT_KEY,
      JSON.stringify({ type: 'oauth_completed', provider: 'calendar_google', success: false, timestamp: Date.now() }),
    );
    const { unmount } = renderSettings();

    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBeNull();
    unmount();

    const strava = JSON.stringify({ type: 'oauth_completed', provider: 'strava', success: true, timestamp: Date.now() });
    localStorage.setItem(OAUTH_RESULT_KEY, strava);
    renderSettings();
    await waitFor(() => expect(api.list).toHaveBeenCalled());
    expect(localStorage.getItem(OAUTH_RESULT_KEY)).toBe(strava);
  });
});
