// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests « Idées » — the families grouped by purpose, the sport filter, the add on the next free day or a day picked with « ▾ »,
// ABOUTME: « Modifier avant d'ajouter », « Écrire ma propre séance », and previews asked only for the rows on screen (carnet#1843)

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { SessionPreviewRequest } from '@pierre/shared-types';
import { MAX_SESSIONS_PER_DATE, sportLabel } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import { IdeasTab } from '../IdeasTab';
import { refusal } from './ownPlanFixtures';
import { ANCHORS, CATALOGUE, fortnight, ownRead, previewFor } from './panelFixtures';

// The own-plan API at the services barrel the web hooks bind.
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

/** An observer that sees every row it is handed at once, as a panel tall enough to show them all. */
class SeeingObserver {
  constructor(private readonly callback: IntersectionObserverCallback) {}
  observe(target: Element): void {
    this.callback(
      [{ isIntersecting: true, target } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver,
    );
  }
  unobserve(): void {}
  disconnect(): void {}
  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }
}

function renderIdeas({ anchors = ANCHORS } = {}) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const onOpenEditor = vi.fn();
  const { weeks, habits } = fortnight();
  render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <IdeasTab weeks={weeks} habits={habits} anchors={anchors} onOpenEditor={onOpenEditor} draggable={false} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { onOpenEditor };
}

const sport = (word: string) => sportLabel(i18n.t, word);

describe('IdeasTab', () => {
  beforeEach(() => {
    api.getOwnFamilies.mockResolvedValue(CATALOGUE);
    api.previewOwnSession.mockImplementation((request: SessionPreviewRequest) => Promise.resolve(previewFor(request)));
    api.addOwnSession.mockResolvedValue(ownRead());
  });

  afterEach(() => {
    vi.clearAllMocks();
    vi.unstubAllGlobals();
  });

  it('groups the ideas by purpose in the catalogue order, the families with none last', async () => {
    renderIdeas();

    const list = await screen.findByTestId('plan-ideas');
    const headings = within(list)
      .getAllByRole('heading', { level: 3 })
      .map((heading) => heading.textContent);
    expect(headings.slice(0, 2)).toEqual(['VO2max, short intervals', 'Endurance']);
    expect(headings).toHaveLength(3);
    // One row per family and sport it is written for: 2 + 3 + 1.
    expect(within(list).getAllByRole('listitem')).toHaveLength(6);
    expect(within(list).getByTestId('plan-idea-sweet-spot-ride')).toHaveTextContent('2 × 20 min');
  });

  it('filters on the sports a family is written for, every sport first', async () => {
    const user = userEvent.setup();
    renderIdeas();
    await screen.findByTestId('plan-ideas');

    const tabs = screen.getAllByRole('tab').map((tab) => tab.textContent);
    expect(tabs).toEqual(['All sports', sport('ride'), sport('run'), sport('swim')]);

    await user.click(screen.getByRole('tab', { name: sport('run') }));
    const rows = within(screen.getByTestId('plan-ideas')).getAllByRole('listitem');
    expect(rows.map((row) => row.getAttribute('data-testid'))).toEqual([
      'plan-idea-vo2max-short-run',
      'plan-idea-endurance-run',
    ]);
  });

  it('adds an idea on the next free day the athlete usually does its sport', async () => {
    const user = userEvent.setup();
    renderIdeas();

    // Tuesday is the athlete's ride day; next Tuesday is free.
    await user.click(await screen.findByTestId('plan-idea-add-endurance-ride'));
    await waitFor(() => expect(api.addOwnSession).toHaveBeenCalledTimes(1));
    const [date, session, locale, origin] = api.addOwnSession.mock.calls[0];
    expect(date).toBe('2026-12-01');
    expect(session).toEqual({ build: expect.objectContaining({ family: 'endurance', sport: 'ride' }) });
    expect(locale).toBe('en');
    expect(origin).toBe('idea');
  });

  it("says a refused add in the refusal's words, as a drop does: the day filled up meanwhile", async () => {
    const user = userEvent.setup();
    api.addOwnSession.mockRejectedValue(refusal(422, 'date_full'));
    renderIdeas();

    await user.click(await screen.findByTestId('plan-idea-add-endurance-ride'));
    expect(
      await screen.findByText(i18n.t('plan.editor.dateFull', { date: 'Tue, Dec 1', max: MAX_SESSIONS_PER_DATE })),
    ).toBeInTheDocument();
  });

  it('adds on the day picked under « ▾ », which offers only the open dates', async () => {
    const user = userEvent.setup();
    renderIdeas();

    const pick = await screen.findByTestId('plan-idea-pick-endurance-ride');
    const offered = within(pick)
      .getAllByRole('option')
      .map((option) => (option as HTMLOptionElement).value);
    // The proposed dates (Saturday, the moved pair) wait on an answer; past dates are never offered.
    expect(offered).toEqual([
      '2026-11-25',
      '2026-11-26',
      '2026-11-27',
      '2026-11-29',
      '2026-11-30',
      '2026-12-01',
      '2026-12-03',
      '2026-12-05',
      '2026-12-06',
    ]);

    await user.selectOptions(pick, '2026-11-29');
    await user.click(screen.getByTestId('plan-idea-add-endurance-ride'));
    await waitFor(() => expect(api.addOwnSession).toHaveBeenCalledTimes(1));
    expect(api.addOwnSession.mock.calls[0][0]).toBe('2026-11-29');
  });

  it('opens the editor on the idea, to edit before adding', async () => {
    const user = userEvent.setup();
    const { onOpenEditor } = renderIdeas();

    await user.click(await screen.findByTestId('plan-idea-edit-vo2max-short-run'));
    expect(onOpenEditor).toHaveBeenCalledTimes(1);
    const opening = onOpenEditor.mock.calls[0][0];
    expect(opening.mode).toBe('add');
    expect(opening.day.date).toBe('2026-11-26');
    expect(opening.entries).toEqual([]);
    expect(opening.build).toEqual(
      expect.objectContaining({ family: 'vo2max-short', sport: 'run', preset: 'ronnestad-30-15' }),
    );
    // Its save reports an idea edited before it was added.
    expect(opening.origin).toBe('idea_edited');
    expect(api.addOwnSession).not.toHaveBeenCalled();
  });

  it('opens a blank on the next free day in the sport usual for it', async () => {
    const user = userEvent.setup();
    const { onOpenEditor } = renderIdeas();
    await screen.findByTestId('plan-ideas');

    await user.click(screen.getByTestId('plan-ideas-write-own'));
    const opening = onOpenEditor.mock.calls[0][0];
    expect(opening).toEqual(expect.objectContaining({ mode: 'add', sport: 'run' }));
    expect(opening.day.date).toBe('2026-11-26');
    expect(opening.build).toBeUndefined();
  });

  it('asks no preview for a row that has not come on screen', async () => {
    renderIdeas();
    await screen.findByTestId('plan-ideas');

    expect(api.previewOwnSession).not.toHaveBeenCalled();
  });

  it('writes each row on screen on the athlete anchors, measured on the day it lands on', async () => {
    vi.stubGlobal('IntersectionObserver', SeeingObserver);
    renderIdeas();

    const meta = await screen.findByTestId('plan-idea-meta-endurance-ride');
    await waitFor(() => expect(meta).toHaveTextContent(`${sport('ride')} · 42 min · 285–300 W`));
    const ride = api.previewOwnSession.mock.calls.find(
      ([request]) =>
        (request as SessionPreviewRequest).family === 'endurance' &&
        (request as SessionPreviewRequest).sport === 'ride',
    );
    expect(ride?.[0]).toEqual(expect.objectContaining({ date: '2026-12-01' }));
    expect(api.previewOwnSession).toHaveBeenCalledTimes(6);
  });

  // The copy below is the catalogue's English (contremaitre b5a3a04): it
  // resolves once the bump lane lands `plan.self.*` in packages/i18n.
  describe('copy', () => {
    it('names the anchors the ideas are written on', async () => {
      renderIdeas();
      expect(await screen.findByTestId('plan-ideas-intro')).toHaveTextContent(
        'Sessions from the evidence-backed families, written on your anchors: FTP 248 W and Threshold pace 4:35 /km.',
      );
    });

    it('says the ideas read in zones and RPE until a test sets an anchor', async () => {
      vi.stubGlobal('IntersectionObserver', SeeingObserver);
      renderIdeas({ anchors: { sports: [], offered: [] } });

      expect(await screen.findByTestId('plan-ideas-intro')).toHaveTextContent(
        'No anchors yet: these sessions are written in zones and RPE.',
      );
      const swim = await screen.findByTestId('plan-idea-meta-endurance-swim');
      await waitFor(() => expect(swim).toHaveTextContent('42 min · Z5 · anchor pending · a test would set it'));
    });
  });
});
