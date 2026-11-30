// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Drag and drop on the own Plan page at lg — a session dropped on another date moves there, an idea dropped on a date is added to it
// ABOUTME: Pins the move's « Annuler » as the move back, a refused date announced and never written, a refused move's toast, and no dragging below lg (carnet#1843)

import type { ReactNode } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { OwnPlanResponse, WorkoutPlan } from '@pierre/shared-types';
import { PLAN_SELF_KEYS } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import PlanPage from '../PlanPage';
import { useDragSource } from '../planDrag';
import { calendarRead, ownPlan, physiology, refusal } from './ownPlanFixtures';

const api = vi.hoisted(() => ({
  getOwnPlan: vi.fn(),
  moveOwnSession: vi.fn(),
  addOwnSession: vi.fn(),
  getCalendar: vi.fn(),
  getPhysiology: vi.fn(),
}));

// The network only: the page, the drag primitives and the writes run for real over it.
vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnPlan: (...a: unknown[]) => api.getOwnPlan(...a),
    moveOwnSession: (...a: unknown[]) => api.moveOwnSession(...a),
    addOwnSession: (...a: unknown[]) => api.addOwnSession(...a),
  },
  athleteApi: {
    getCalendar: (...a: unknown[]) => api.getCalendar(...a),
    getPhysiology: (...a: unknown[]) => api.getPhysiology(...a),
  },
}));

const screenSize = vi.hoisted(() => ({ desktop: true }));
vi.mock('../../../hooks/useBreakpoint', () => ({
  useIsMobile: () => !screenSize.desktop,
  useIsTablet: () => false,
  useIsDesktop: () => screenSize.desktop,
}));

const IDEA_BUILD = { family: 'threshold', sport: 'ride' } as const;

/** One idea row as the panel's « Idées » offers it: a drag source of its build. The panel's own rows are pinned by its suite. */
function IdeaSource() {
  const source = useDragSource({ kind: 'idea', build: IDEA_BUILD, title: 'Threshold 3 × 10' });
  return (
    <div
      data-testid="idea-source"
      draggable={source.draggable}
      onDragStart={source.onDragStart}
      onDragEnd={source.onDragEnd}
    >
      Threshold 3 × 10
    </div>
  );
}

vi.mock('../PlanPanel', () => ({
  default: () => (
    <aside data-testid="plan-panel">
      <IdeaSource />
    </aside>
  ),
  PlanPanelOpeners: () => <div data-testid="plan-panel-open" />,
}));

function transfer() {
  return { effectAllowed: 'uninitialized', dropEffect: 'none', setData: vi.fn(), setDragImage: vi.fn(), types: [] };
}

/** `ownPlan()` once Sunday's recovery spin moved to Monday 30 November. */
function movedToMonday(): OwnPlanResponse {
  const read = ownPlan();
  const live = read.live as WorkoutPlan;
  const [one, two] = live.weeks;
  const spin = one.days.find((entry) => entry.date === '2026-11-29');
  return {
    ...read,
    live: {
      ...live,
      weeks: [
        { ...one, days: one.days.filter((entry) => entry.date !== '2026-11-29') },
        { ...two, days: [{ ...spin!, date: '2026-11-30' }, ...two.days] },
      ],
    },
  };
}

function renderPage() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>
      <ToastProvider>{children}</ToastProvider>
    </QueryClientProvider>
  );
  render(<PlanPage onNavigate={vi.fn()} />, { wrapper });
}

/** The element a session is picked up by: the shell around its button. */
async function sessionSource(date: string): Promise<HTMLElement> {
  const button = await screen.findByTestId(`workspace-session-${date}-0`);
  return button.parentElement as HTMLElement;
}

function drop(source: HTMLElement, date: string) {
  const target = screen.getByTestId(`workspace-date-${date}`);
  const dataTransfer = transfer();
  fireEvent.dragStart(source, { dataTransfer });
  fireEvent.dragEnter(target, { dataTransfer });
  fireEvent.dragOver(target, { dataTransfer });
  fireEvent.drop(target, { dataTransfer });
  fireEvent.dragEnd(source, { dataTransfer });
}

describe('drag and drop on the own Plan page (carnet#1843)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    screenSize.desktop = true;
    api.getOwnPlan.mockResolvedValue(ownPlan());
    api.getCalendar.mockResolvedValue(calendarRead());
    api.getPhysiology.mockResolvedValue(physiology(true));
    api.moveOwnSession.mockResolvedValue(movedToMonday());
    api.addOwnSession.mockResolvedValue(ownPlan());
  });

  it('moves a session dropped on another date, announcing the date under it', async () => {
    renderPage();
    const source = await sessionSource('2026-11-29');
    expect(source).toHaveAttribute('draggable', 'true');

    const target = screen.getByTestId('workspace-date-2026-11-30');
    fireEvent.dragStart(source, { dataTransfer: transfer() });
    fireEvent.dragEnter(target, { dataTransfer: transfer() });
    expect(screen.getByTestId('plan-drag-live')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.drag.over, { date: 'Monday, November 30' }),
    );
    fireEvent.drop(target, { dataTransfer: transfer() });

    await waitFor(() =>
      expect(api.moveOwnSession).toHaveBeenCalledWith(
        '2026-11-29',
        0,
        { sport: 'ride', workout: 'Recovery spin' },
        '2026-11-30',
        'en',
        'drag',
      ),
    );
  });

  it("moves it back on the toast's « Annuler »", async () => {
    renderPage();
    drop(await sessionSource('2026-11-29'), '2026-11-30');

    const undo = await screen.findByRole('button', { name: i18n.t(PLAN_SELF_KEYS.undo) });
    await userEvent.click(undo);
    await waitFor(() => expect(api.moveOwnSession).toHaveBeenCalledTimes(2));
    expect(api.moveOwnSession).toHaveBeenLastCalledWith(
      '2026-11-30',
      0,
      { sport: 'ride', workout: 'Recovery spin' },
      '2026-11-29',
      'en',
      'undo',
    );
  });

  it('announces a past date as refused and writes nothing when the session is let go there', async () => {
    renderPage();
    const source = await sessionSource('2026-11-29');
    const past = screen.getByTestId('workspace-date-2026-11-24');

    fireEvent.dragStart(source, { dataTransfer: transfer() });
    fireEvent.dragEnter(past, { dataTransfer: transfer() });
    expect(screen.getByTestId('plan-drag-live')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.drag.blocked, { date: 'Tuesday, November 24' }),
    );
    fireEvent.drop(past, { dataTransfer: transfer() });
    expect(api.moveOwnSession).not.toHaveBeenCalled();
  });

  it("holds a past session and a proposed date's session where they are", async () => {
    renderPage();

    expect(await sessionSource('2026-11-23')).toHaveAttribute('draggable', 'false');
    expect(await sessionSource('2026-11-28')).toHaveAttribute('draggable', 'false');
  });

  it("says a refused move in the refusal's words and leaves the session where it was", async () => {
    api.moveOwnSession.mockRejectedValue(refusal(422, 'date_full'));
    renderPage();
    drop(await sessionSource('2026-11-29'), '2026-11-30');

    expect(
      await screen.findByText(i18n.t('plan.editor.dateFull', { date: 'Mon, Nov 30', max: 5 })),
    ).toBeInTheDocument();
    expect(screen.getByTestId('workspace-session-2026-11-29-0')).toBeInTheDocument();
  });

  it('adds an idea dropped on a date to it', async () => {
    renderPage();
    await screen.findByTestId('workspace-calendar');
    drop(screen.getByTestId('idea-source'), '2026-11-30');

    await waitFor(() =>
      expect(api.addOwnSession).toHaveBeenCalledWith('2026-11-30', { build: IDEA_BUILD }, 'en', 'idea_dropped'),
    );
    expect(
      await screen.findByText(i18n.t(PLAN_SELF_KEYS.ideas.added, { session: 'Threshold 3 × 10', date: 'Mon, Nov 30' })),
    ).toBeInTheDocument();
  });

  it("drags nothing below lg: the editor's « Jour » moves a session there", async () => {
    screenSize.desktop = false;
    renderPage();

    expect(await sessionSource('2026-11-29')).toHaveAttribute('draggable', 'false');
  });
});
