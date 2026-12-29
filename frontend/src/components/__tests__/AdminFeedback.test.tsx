// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The admin Feedback screen: rows that link to their item, filters the server applies, older pages, and every empty and failed state
// ABOUTME: One item is read beside the list or in a sheet, without naming a tenant, and an old link says the feedback is gone (carnet#2203)

import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { AxiosError, AxiosHeaders } from 'axios';
import type { AdminFeedbackDetail, AdminFeedbackItem } from '@pierre/shared-types';
import AdminFeedback from '../AdminFeedback';
import { parseAdminFeedback, type AdminFeedbackRef } from '../adminFeedbackRoute';
import { plainText, sourceLabel } from '../adminFeedbackText';

const api = vi.hoisted(() => ({ list: vi.fn(), get: vi.fn(), getImage: vi.fn() }));
const width = vi.hoisted(() => ({ wide: true, mobile: false }));

vi.mock('../../services/api/adminFeedback', () => ({ adminFeedbackApi: api }));
vi.mock('../../services/api/admin', () => ({ adminApi: { listScopeTenants: () => Promise.resolve([]) } }));
vi.mock('../../hooks/useBreakpoint', () => ({
  useIsWide: () => width.wide,
  useIsMobile: () => width.mobile,
}));

const MESSAGE_ID = '01a2be95-4c18-7e9a-9102-69848db20f78';
const RATING_ID = '4177a098-02f6-41af-9980-72182d3f02bc';

function item(over: Partial<AdminFeedbackItem>): AdminFeedbackItem {
  return {
    kind: 'rating',
    id: RATING_ID,
    tenant_id: 'tenant-1',
    user_id: 'user-1',
    athlete_name: 'Camille Roy',
    athlete_email: 'camille@example.com',
    rating: 'up',
    words: null,
    reply: 'You held **182 W** for an hour.',
    channel: null,
    has_image: false,
    replied: false,
    at: new Date().toISOString(),
    ...over,
  };
}

const message = item({
  kind: 'message',
  id: MESSAGE_ID,
  athlete_name: null,
  athlete_email: 'marc@example.com',
  rating: null,
  words: 'The map is blank',
  reply: null,
  has_image: true,
  replied: true,
});

function detail(over: Partial<AdminFeedbackDetail>): AdminFeedbackDetail {
  return {
    ...item({}),
    agent_name: 'Swim agent',
    conversation_id: 'conversation-1',
    message_id: 'message-1',
    screen: null,
    app_version: null,
    locale: null,
    replies: [],
    ...over,
  };
}

function page(items: AdminFeedbackItem[], next: { before: string; before_id: string } | null = null) {
  return { scope: { kind: 'all_tenants' }, items, next };
}

function failure(status: number) {
  const config = { headers: new AxiosHeaders() };
  return new AxiosError('refused', 'ERR', config, {}, { status, statusText: '', headers: {}, config, data: {} });
}

function draw(open: AdminFeedbackRef | null = null, onClose = vi.fn()) {
  const client = new QueryClient({ defaultOptions: { queries: { retryDelay: 1, retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <AdminFeedback open={open} onClose={onClose} />
    </QueryClientProvider>,
  );
  return onClose;
}

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.clear();
  width.wide = true;
  width.mobile = false;
  URL.createObjectURL = vi.fn(() => 'blob:screenshot');
  URL.revokeObjectURL = vi.fn();
});

describe('the list', () => {
  it('draws both kinds as links to their own item, named in words', async () => {
    api.list.mockResolvedValue(page([item({}), message]));
    draw({ kind: 'rating', id: RATING_ID });

    const rating = await screen.findByTestId(`feedback-row-${RATING_ID}`);
    expect(rating).toHaveAttribute('href', `#user-feedback/rating/${RATING_ID}`);
    expect(rating).toHaveAttribute('aria-current', 'true');
    expect(within(rating).getByText('Thumbs up')).toBeInTheDocument();
    expect(within(rating).getByText('“You held 182 W for an hour.”')).toBeInTheDocument();

    const written = screen.getByTestId(`feedback-row-${MESSAGE_ID}`);
    expect(written).toHaveAttribute('href', `#user-feedback/message/${MESSAGE_ID}`);
    expect(written).not.toHaveAttribute('aria-current');
    expect(written).toHaveTextContent('marc@example.com');
    expect(written).toHaveTextContent('1 screenshot · Replied');
  });

  it('asks the server for what the filters keep, and clears them', async () => {
    const user = userEvent.setup();
    api.list.mockResolvedValue(page([]));
    draw();
    await screen.findByText(/No feedback yet/);

    await user.click(screen.getByRole('button', { name: 'Thumbs down' }));
    await user.type(screen.getByRole('searchbox', { name: 'Find an athlete' }), 'cam');
    await waitFor(() =>
      expect(api.list).toHaveBeenLastCalledWith({ tenantId: 'all', show: 'down', athlete: 'cam', cursor: undefined }),
    );

    await user.click(await screen.findByRole('button', { name: 'Clear filters' }));
    expect(await screen.findByText(/No feedback yet/)).toBeInTheDocument();
    expect(screen.getByRole('searchbox')).toHaveValue('');
  });

  it('loads older feedback from the cursor the page gave', async () => {
    const next = { before: '2026-12-01T00:00:00Z', before_id: RATING_ID };
    api.list.mockResolvedValueOnce(page([item({})], next)).mockResolvedValueOnce(page([message]));
    draw();
    await userEvent.click(await screen.findByRole('button', { name: 'Load older' }));
    expect(await screen.findByTestId(`feedback-row-${MESSAGE_ID}`)).toBeInTheDocument();
    expect(screen.getByTestId(`feedback-row-${RATING_ID}`)).toBeInTheDocument();
    expect(api.list.mock.calls[1][0].cursor).toEqual(next);
    expect(screen.queryByRole('button', { name: 'Load older' })).not.toBeInTheDocument();
  });

  it('says it could not load, and retries', async () => {
    api.list.mockRejectedValueOnce(failure(500)).mockResolvedValueOnce(page([message]));
    draw();
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load feedback.');
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByTestId(`feedback-row-${MESSAGE_ID}`)).toBeInTheDocument();
  });
});

describe('one item', () => {
  beforeEach(() => api.list.mockResolvedValue(page([message])));

  it('shows a rating with the reply it is about, whatever tenant was last picked', async () => {
    localStorage.setItem('pierre.admin_scope', 'another-tenant');
    api.get.mockResolvedValue(detail({ words: 'Too long', channel: 'telegram' }));
    draw({ kind: 'rating', id: RATING_ID });

    const shown = await screen.findByTestId('feedback-detail');
    expect(api.get).toHaveBeenCalledWith('rating', RATING_ID);
    expect(within(shown).getByText('Too long')).toBeInTheDocument();
    expect(within(shown).getByRole('heading', { name: 'The reply they rated' })).toBeInTheDocument();
    expect(within(shown).getByText('182 W').tagName).toBe('STRONG');
    expect(within(shown).getByText('Swim agent')).toBeInTheDocument();
    expect(shown).toHaveTextContent(/Today at .* · Telegram/);
    expect(within(shown).queryByRole('heading', { name: 'Replies' })).not.toBeInTheDocument();
  });

  it('shows a message with its screenshot and what followed it', async () => {
    api.get.mockResolvedValue(
      detail({
        ...message,
        screen: '/activity',
        replies: [
          { id: 'r1', author: 'team', body: 'A fix is on the way.', at: new Date().toISOString() },
          { id: 'r2', author: 'athlete', body: 'Thanks!', at: new Date().toISOString() },
        ],
      }),
    );
    api.getImage.mockResolvedValue(new Blob(['png'], { type: 'image/png' }));
    draw({ kind: 'message', id: MESSAGE_ID });

    const shown = await screen.findByTestId('feedback-detail');
    expect(await within(shown).findByRole('img')).toHaveAttribute('src', 'blob:screenshot');
    expect(api.getImage).toHaveBeenCalledWith(MESSAGE_ID);
    expect(within(shown).getByText('Dravr team')).toBeInTheDocument();
    expect(within(shown).getByText('A fix is on the way.')).toBeInTheDocument();
    expect(within(shown).getByText('Thanks!')).toBeInTheDocument();
    expect(within(shown).getByText('/activity')).toBeInTheDocument();
  });

  it('says an item that is gone is gone, without retrying', async () => {
    api.get.mockRejectedValue(failure(404));
    draw({ kind: 'rating', id: RATING_ID });
    expect(await screen.findByText(/This feedback no longer exists/)).toBeInTheDocument();
    expect(api.get).toHaveBeenCalledTimes(1);
  });

  it('opens over the list where there is no room beside it', async () => {
    width.wide = false;
    width.mobile = true;
    api.get.mockResolvedValue(detail({}));
    const onClose = draw({ kind: 'rating', id: RATING_ID });
    const sheet = await screen.findByRole('dialog', { name: 'Feedback' });
    expect(await within(sheet).findByTestId('feedback-detail')).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('the route and the quote', () => {
  it('reads only a kind and a uuid', () => {
    expect(parseAdminFeedback(`rating/${RATING_ID}`)).toEqual({ kind: 'rating', id: RATING_ID });
    for (const sub of ['', 'rating', 'rating/', `thread/${RATING_ID}`, `rating/${RATING_ID}/x`, 'rating/../users']) {
      expect(parseAdminFeedback(sub)).toBeNull();
    }
  });

  it('names a messaging channel, and calls every in-app surface the app', () => {
    expect(sourceLabel({ kind: 'rating', channel: 'whatsapp' })).toBe('WhatsApp');
    for (const channel of ['web', 'mobile', null]) {
      expect(sourceLabel({ kind: 'rating', channel })).toBe('App');
    }
    expect(sourceLabel({ kind: 'message', channel: 'telegram' })).toBe('App');
  });

  it('drops the marks a quote cannot draw and keeps the words', () => {
    expect(plainText('## Week\n- **Tue**: `easy`, see [plan](https://x.test)\n2 * 3 snake_case')).toBe(
      'Week\nTue: easy, see plan\n2 * 3 snake_case',
    );
  });
});
