// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the What's new page: the latest week's sections and headline action, earlier weeks, more, the empty state (carnet#2016)
// ABOUTME: And the email line while the choice is off, the way back, and an account without the flag sent home

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { ProductUpdatesPreferences, WhatsNewEntry, WhatsNewPost } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import WhatsNewPage from '../WhatsNewPage';

const getMyFeatures = vi.fn();
const getPreferences = vi.fn();
const updatePreferences = vi.fn();
const listPosts = vi.fn();

vi.mock('../../../services/api', () => ({
  featureFlagsApi: { getMyFeatures: () => getMyFeatures() },
  whatsNewApi: {
    getPreferences: () => getPreferences(),
    updatePreferences: (body: unknown) => updatePreferences(body),
    dismissAsk: vi.fn(),
    listPosts: (query: unknown) => listPosts(query),
  },
}));

const OFF: ProductUpdatesPreferences = {
  enabled: true,
  email_frequency: 'off',
  ask_pending: false,
  email: 'marie@example.com',
};

function entry(id: string, fields: Partial<WhatsNewEntry> = {}): WhatsNewEntry {
  return { id, audience: ['athlete'], surface: ['web'], weight: 'normal', title: `${id} title`, body: `${id} body`, ...fields };
}

function post(id: string, week: string, entries: WhatsNewEntry[]): WhatsNewPost {
  return {
    id,
    slug: week,
    kind: 'weekly',
    week,
    published_at: '2026-12-07T08:00:00Z',
    locale: 'en',
    intro: `${id} intro`,
    signoff: 'Phil and JF',
    entries,
  };
}

const WEEK_49 = post('p-49', '2026-W49', [
  entry('plan-tab', {
    weight: 'headline',
    surface: ['web', 'iphone'],
    cta: { label: 'Open my plan', screen: 'plan' },
  }),
  entry('check-ins'),
  entry('coach-brief', { audience: ['coach'] }),
  entry('notice-fix', { weight: 'fix', surface: ['everywhere'] }),
]);

const WEEK_48 = post('p-48', '2026-W48', [entry('form-note'), entry('calm-fix', { weight: 'fix' })]);
const WEEK_47 = post('p-47', '2026-W47', [entry('timezone')]);

const onBack = vi.fn();
const onNavigate = vi.fn();
const onUnavailable = vi.fn();

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ToastProvider>
        <WhatsNewPage onBack={onBack} onNavigate={onNavigate} onUnavailable={onUnavailable} />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

describe('the What\'s new page', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getMyFeatures.mockResolvedValue({ flags: { whats_new: true }, known: [] });
    getPreferences.mockResolvedValue({ ...OFF, email_frequency: 'weekly' });
    updatePreferences.mockResolvedValue({ ...OFF, email_frequency: 'weekly' });
    listPosts.mockResolvedValue({ posts: [WEEK_49, WEEK_48], next_cursor: null });
  });

  it('draws the latest week: its words, the headline card, then each section with its rows', async () => {
    renderPage();
    const week = await screen.findByTestId('whats-new-week');

    expect(within(week).getByRole('heading', { level: 2 }).textContent).toBe(i18n.t('whatsNew.page.week', { week: 49 }));
    expect(week.textContent).toContain('p-49 intro — Phil and JF');

    const headline = within(week).getByTestId('whats-new-headline');
    expect(headline.textContent).toContain('plan-tab title');
    expect(headline.textContent).toContain(`${i18n.t('whatsNew.surface.web')} · ${i18n.t('whatsNew.surface.iphone')}`);

    const forYou = within(week).getByTestId('whats-new-for-you');
    expect(within(forYou).getByRole('heading').textContent).toBe(i18n.t('whatsNew.page.alsoForYou'));
    expect(within(forYou).getAllByTestId('whats-new-entry').map((row) => row.textContent)).toEqual([
      expect.stringContaining('check-ins body'),
    ]);

    const forCoaches = within(week).getByTestId('whats-new-for-coaches');
    expect(within(forCoaches).getByRole('heading').textContent).toBe(i18n.t('humanCoach.whatsNew.section'));
    expect(forCoaches.textContent).toContain('coach-brief title');

    const fixed = within(week).getByTestId('whats-new-fixed');
    expect(within(fixed).getByRole('heading').textContent).toBe(i18n.t('whatsNew.page.fixed'));
    expect(fixed.textContent).toContain('notice-fix title');
    expect(fixed.textContent).toContain(i18n.t('whatsNew.surface.everywhere'));
  });

  it('gives the headline\'s action the one filled button, and routes its screen', async () => {
    const user = userEvent.setup();
    renderPage();

    const cta = await screen.findByTestId('whats-new-headline-cta');
    expect(cta.textContent).toBe('Open my plan');
    // The house filled button: `bg-primary` under a forced `text-on-primary`.
    expect(cta.className).toMatch(/\bbtn-primary\b/);
    expect(screen.getAllByRole('button').filter((button) => /\b(btn-primary|bg-primary)\b/.test(button.className))).toHaveLength(1);

    await user.click(cta);
    expect(onNavigate).toHaveBeenCalledWith('plan');
  });

  it('draws no button for an action whose screen this build does not know', async () => {
    listPosts.mockResolvedValue({
      posts: [post('p-49', '2026-W49', [entry('lead', { weight: 'headline', cta: { label: 'Go', screen: 'nowhere' } })])],
      next_cursor: null,
    });
    renderPage();

    expect(await screen.findByTestId('whats-new-headline')).toBeInTheDocument();
    expect(screen.queryByTestId('whats-new-headline-cta')).toBeNull();
  });

  it('leaves out a section with nothing in it', async () => {
    listPosts.mockResolvedValue({ posts: [post('p-49', '2026-W49', [entry('only')])], next_cursor: null });
    renderPage();

    expect(await screen.findByTestId('whats-new-for-you')).toBeInTheDocument();
    expect(screen.queryByTestId('whats-new-headline')).toBeNull();
    expect(screen.queryByTestId('whats-new-for-coaches')).toBeNull();
    expect(screen.queryByTestId('whats-new-fixed')).toBeNull();
  });

  it('draws an earlier week as compact rows, titles without their words', async () => {
    renderPage();
    const earlier = await screen.findByTestId('whats-new-earlier-week');

    expect(within(earlier).getByRole('heading', { level: 2 }).textContent).toBe(i18n.t('whatsNew.page.week', { week: 48 }));
    const rows = within(earlier).getAllByTestId('whats-new-entry');
    expect(rows.map((row) => row.textContent)).toEqual([
      expect.stringContaining('form-note title'),
      expect.stringContaining('calm-fix title'),
    ]);
    expect(earlier.textContent).not.toContain('form-note body');
  });

  it('loads the next page of weeks from the cursor', async () => {
    listPosts.mockImplementation(async (query: { cursor?: string }) =>
      query.cursor === 'c-2'
        ? { posts: [WEEK_47], next_cursor: null }
        : { posts: [WEEK_49, WEEK_48], next_cursor: 'c-2' },
    );
    const user = userEvent.setup();
    renderPage();

    const more = await screen.findByTestId('whats-new-load-more');
    expect(more.textContent).toContain(i18n.t('whatsNew.page.earlier'));
    expect(listPosts).toHaveBeenLastCalledWith({ limit: 10 });

    await user.click(more);

    await waitFor(() => expect(screen.getAllByTestId('whats-new-earlier-week')).toHaveLength(2));
    expect(listPosts).toHaveBeenLastCalledWith({ cursor: 'c-2', limit: 10 });
    expect(screen.queryByTestId('whats-new-load-more')).toBeNull();
  });

  it('says so in one sentence when nothing has been published', async () => {
    listPosts.mockResolvedValue({ posts: [], next_cursor: null });
    renderPage();

    const empty = await screen.findByTestId('whats-new-empty');
    expect(empty.textContent).toBe(i18n.t('whatsNew.page.empty'));
    expect(screen.queryByTestId('whats-new-week')).toBeNull();
  });

  it('offers the weekly email first while the choice is off, and turns it on from there', async () => {
    getPreferences.mockResolvedValue(OFF);
    const user = userEvent.setup();
    renderPage();

    const line = await screen.findByTestId('whats-new-email-line');
    expect(line.textContent).toContain(i18n.t('whatsNew.ask.pageLine'));
    // It comes before the week.
    await screen.findByTestId('whats-new-week');
    expect(line.compareDocumentPosition(screen.getByTestId('whats-new-week')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    await user.click(within(line).getByTestId('whats-new-email-yes'));
    await waitFor(() =>
      expect(updatePreferences).toHaveBeenCalledWith({ email_frequency: 'weekly', source: 'in_app_ask', surface: 'web' }),
    );
    await waitFor(() => expect(screen.queryByTestId('whats-new-email-line')).toBeNull());
  });

  it('sends the email line\'s Settings link to the notifications pane', async () => {
    getPreferences.mockResolvedValue(OFF);
    const user = userEvent.setup();
    renderPage();

    await user.click(await screen.findByTestId('whats-new-email-settings'));
    expect(onNavigate).toHaveBeenCalledWith('settings/notifications');
  });

  it('has no email line once the athlete gets the email', async () => {
    renderPage();
    await screen.findByTestId('whats-new-week');
    await waitFor(() => expect(getPreferences).toHaveBeenCalled());
    expect(screen.queryByTestId('whats-new-email-line')).toBeNull();
  });

  it('goes back to Home from its header', async () => {
    const user = userEvent.setup();
    renderPage();

    const back = screen.getByTestId('whats-new-back');
    expect(back).toHaveAccessibleName(i18n.t('whatsNew.page.back'));
    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe(i18n.t('whatsNew.page.title'));
    await user.click(back);
    expect(onBack).toHaveBeenCalledTimes(1);
  });

  it('sends an account without the whats_new flag home, and reads no posts', async () => {
    getMyFeatures.mockResolvedValue({ flags: {}, known: [] });
    renderPage();

    await waitFor(() => expect(onUnavailable).toHaveBeenCalledTimes(1));
    expect(listPosts).not.toHaveBeenCalled();
    expect(getPreferences).not.toHaveBeenCalled();
  });
});
