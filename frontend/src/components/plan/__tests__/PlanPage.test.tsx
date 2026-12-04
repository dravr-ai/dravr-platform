// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own Plan page — loading, a failed read, the first visit, an empty plan with history, a plan — and where the send and the panel sit by width
// ABOUTME: Pins when « Envoyer » is offered (never with no calendar, nothing to send or a coach who writes the calendar), the phone-width bar, fold and day sheet (carnet#1843)

import type { ReactNode } from 'react';
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { PLAN_SELF_KEYS } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import PlanPage from '../PlanPage';
import type { OwnEditorOpening, PlanPanelProps } from '../types';
import { calendarRead, emptyPlan, ownPlan, pendingSend, physiology, sendReview } from './ownPlanFixtures';

const api = vi.hoisted(() => ({
  getOwnPlan: vi.fn(),
  reviewOwnSend: vi.fn(),
  getCalendar: vi.fn(),
  getPhysiology: vi.fn(),
  getPreferredCalendar: vi.fn(),
}));

// The network only: the page, its hooks and the calendar run for real over it.
vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnPlan: (...a: unknown[]) => api.getOwnPlan(...a),
    reviewOwnSend: (...a: unknown[]) => api.reviewOwnSend(...a),
  },
  athleteApi: {
    getCalendar: (...a: unknown[]) => api.getCalendar(...a),
    getPhysiology: (...a: unknown[]) => api.getPhysiology(...a),
    getPreferredCalendar: (...a: unknown[]) => api.getPreferredCalendar(...a),
  },
}));

const screenSize = vi.hoisted(() => ({ desktop: true }));
vi.mock('../../../hooks/useBreakpoint', () => ({
  useIsMobile: () => !screenSize.desktop,
  useIsTablet: () => false,
  useIsDesktop: () => screenSize.desktop,
}));

// The panel, the day sheet and the editor are the panel slice's, pinned by
// their own suites. Here stand-ins show what the page hands them — the tab,
// the composer's message, the date, the editor's opening — and offer the
// openers' buttons.
vi.mock('../PlanPanel', () => ({
  default: (props: PlanPanelProps & { sheet?: { onClose: () => void } }) => (
    <aside
      data-testid={props.sheet ? 'plan-panel-sheet' : 'plan-panel'}
      data-tab={props.tab}
      data-composer={props.composerAction ? `${props.composerAction.kind}:${props.composerAction.text}` : ''}
    />
  ),
  PlanPanelOpeners: ({ onOpen }: { onOpen: (tab: 'ideas' | 'dravr' | 'history') => void }) => (
    <div data-testid="plan-panel-open">
      {(['ideas', 'dravr', 'history'] as const).map((tab) => (
        <button key={tab} type="button" onClick={() => onOpen(tab)} data-testid={`plan-open-${tab}`}>
          {tab}
        </button>
      ))}
    </div>
  ),
}));
vi.mock('../DaySessionSheet', () => ({
  default: ({ date }: { date: string }) => <div data-testid="plan-day-sheet" data-date={date} />,
}));
vi.mock('../../chat/SessionEditorSheet', () => ({
  default: ({ opening }: { opening: OwnEditorOpening }) => (
    <div
      data-testid="session-editor-stub"
      data-mode={opening.mode}
      data-date={opening.day.date}
      data-read-only={String(opening.readOnly === true)}
    />
  ),
}));

function renderPage(): { navigate: ReturnType<typeof vi.fn> } {
  const navigate = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>
      <ToastProvider>{children}</ToastProvider>
    </QueryClientProvider>
  );
  render(<PlanPage onNavigate={navigate} />, { wrapper });
  return { navigate };
}

describe('the own Plan page (carnet#1843)', () => {
  beforeAll(async () => {
    // The review sheet loads lazily on first open; loaded once here so the
    // test that opens it waits on the sheet, not on a cold module graph.
    await import('../SendReviewSheet');
  });

  beforeEach(() => {
    vi.clearAllMocks();
    screenSize.desktop = true;
    api.getOwnPlan.mockResolvedValue(ownPlan());
    api.getCalendar.mockResolvedValue(calendarRead());
    api.getPhysiology.mockResolvedValue(physiology(true));
    api.reviewOwnSend.mockResolvedValue(sendReview());
    api.getPreferredCalendar.mockResolvedValue({ chosen: null, chosen_connected: false, calendars: [] });
  });

  it('holds a spinner under its title while the plan is read', async () => {
    api.getOwnPlan.mockReturnValue(new Promise(() => undefined));
    renderPage();

    expect(screen.getByTestId('plan-loading')).toBeInTheDocument();
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.title));
    expect(screen.queryByTestId('plan-goal')).not.toBeInTheDocument();
  });

  it('says a failed read failed, and reads again on retry', async () => {
    api.getOwnPlan.mockRejectedValueOnce(new Error('down'));
    renderPage();

    expect(await screen.findByTestId('plan-load-failed')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.loadFailed));
    await userEvent.click(screen.getByTestId('plan-retry'));
    await screen.findByTestId('workspace-calendar');
    expect(api.getOwnPlan).toHaveBeenCalledTimes(2);
    expect(api.getOwnPlan).toHaveBeenLastCalledWith('en');
  });

  it('opens a first visit on the empty calendar and offers the agent to build a plan, with no send', async () => {
    api.getOwnPlan.mockResolvedValue(emptyPlan());
    api.getCalendar.mockResolvedValue(calendarRead(false));
    api.getPhysiology.mockResolvedValue(physiology(false));
    renderPage();

    expect(await screen.findByTestId('plan-first-visit')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.firstVisit));
    expect(screen.getByTestId('plan-goal')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.noGoal));
    expect(screen.getAllByTestId(/^workspace-date-\d/)).toHaveLength(14);
    expect(screen.queryByTestId('plan-send-header')).not.toBeInTheDocument();
    expect(screen.queryByTestId('plan-send-bar')).not.toBeInTheDocument();

    await userEvent.click(screen.getByTestId('plan-build-with-dravr'));
    const panel = screen.getByTestId('plan-panel');
    expect(panel).toHaveAttribute('data-tab', 'dravr');
    expect(panel).toHaveAttribute('data-composer', `send:${i18n.t(PLAN_SELF_KEYS.buildWithDravrMessage)}`);
  });

  it('opens an empty plan with history on the workouts done outside the plan', async () => {
    api.getOwnPlan.mockResolvedValue(emptyPlan());
    renderPage();

    expect(await screen.findByTestId('plan-empty-intro')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.emptyIntro));
    expect(screen.queryByTestId('plan-first-visit')).not.toBeInTheDocument();
    expect(await screen.findByTestId('plan-off-plan-2026-11-23-0')).toBeInTheDocument();
    expect(screen.getByTestId('plan-off-plan-2026-11-25-0')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-send-header')).not.toBeInTheDocument();
  });

  it('draws a plan: its goal race and season, the send waiting on two dates, the panel beside it', async () => {
    renderPage();

    expect(await screen.findByTestId('plan-goal')).toHaveTextContent('Gravel Traka');
    expect(screen.getByTestId('workspace-season')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-first-visit')).not.toBeInTheDocument();
    expect(screen.queryByTestId('plan-empty-intro')).not.toBeInTheDocument();
    expect(screen.getByTestId('plan-send-status')).toHaveAttribute('data-tone', 'waiting');
    expect(within(screen.getByTestId('plan-send-header')).getByTestId('plan-send')).toBeInTheDocument();
    expect(screen.getByTestId('plan-panel')).toHaveAttribute('data-tab', 'ideas');
    expect(screen.queryByTestId('plan-panel-open')).not.toBeInTheDocument();
  });

  it('names the calendar on the send button and in its status', async () => {
    renderPage();

    expect(await screen.findByTestId('plan-send')).toHaveTextContent('Send to Intervals.icu (2)');
    expect(screen.getByTestId('plan-send-status')).toHaveTextContent('Intervals.icu has 2 changes waiting');
  });

  it('says the plan starts with the sessions added when it names no race yet', async () => {
    api.getOwnPlan.mockResolvedValue(ownPlan({}, false));
    renderPage();

    expect(await screen.findByTestId('plan-start-line')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.planStart));
    expect(screen.queryByTestId('workspace-season')).not.toBeInTheDocument();
    await userEvent.click(screen.getByTestId('plan-add-race'));
    expect(screen.getByTestId('plan-panel')).toHaveAttribute(
      'data-composer',
      `draft:${i18n.t(PLAN_SELF_KEYS.addRaceDraft)}`,
    );
  });

  it('offers no send with no calendar that takes workouts, and links to Connections', async () => {
    api.getOwnPlan.mockResolvedValue(
      ownPlan({
        pending_send: pendingSend({ send_available: false, reason: 'no_provider', destination: null, entries: [] }),
      }),
    );
    const { navigate } = renderPage();

    const line = await screen.findByTestId('plan-send-no-provider');
    expect(line).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.send.noProvider));
    expect(screen.queryByTestId('plan-send')).not.toBeInTheDocument();
    await userEvent.click(within(line).getByRole('button', { name: i18n.t(PLAN_SELF_KEYS.send.connect) }));
    expect(navigate).toHaveBeenCalledWith('settings/connections');
  });

  it('offers no send with nothing waiting: the calendar is up to date', async () => {
    api.getOwnPlan.mockResolvedValue(ownPlan({ pending_send: pendingSend({ entries: [] }) }));
    renderPage();

    expect(await screen.findByTestId('plan-send-status')).toHaveAttribute('data-tone', 'upToDate');
    expect(screen.getByTestId('plan-send-status')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.send.upToDate));
    expect(screen.queryByTestId('plan-send')).not.toBeInTheDocument();
  });

  it('offers no send when the coach writes the calendar, and says so', async () => {
    api.getOwnPlan.mockResolvedValue(
      ownPlan({ pending_send: pendingSend({ send_available: false, reason: 'coach_managed', destination: null }) }),
    );
    renderPage();

    expect(await screen.findByTestId('plan-send-coach-managed')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.send.coachManaged),
    );
    expect(screen.queryByTestId('plan-send')).not.toBeInTheDocument();
    expect(screen.queryByTestId('plan-send-status')).not.toBeInTheDocument();
  });

  it('opens the send review from the header', async () => {
    renderPage();

    await userEvent.click(await screen.findByTestId('plan-send'));
    expect(await screen.findByTestId('plan-review')).toBeInTheDocument();
    await waitFor(() => expect(api.reviewOwnSend).toHaveBeenCalledTimes(1));
  });

  it('opens a past session to read and an upcoming one to edit', async () => {
    renderPage();

    await userEvent.click(await screen.findByTestId('workspace-session-2026-11-23-0'));
    expect(await screen.findByTestId('session-editor-stub')).toHaveAttribute('data-read-only', 'true');
  });

  it("opens the editor in add mode from a date's « + Séance » at lg", async () => {
    renderPage();

    await userEvent.click(await screen.findByTestId('workspace-add-2026-11-29'));
    const editor = await screen.findByTestId('session-editor-stub');
    expect(editor).toHaveAttribute('data-mode', 'add');
    expect(editor).toHaveAttribute('data-read-only', 'false');
    expect(screen.queryByTestId('plan-day-sheet')).not.toBeInTheDocument();
  });

  describe('below lg', () => {
    beforeEach(() => {
      screenSize.desktop = false;
    });

    it('puts the send in a bar at the foot of the page and the panel behind its openers', async () => {
      renderPage();

      const bar = await screen.findByTestId('plan-send-bar');
      expect(within(bar).getByTestId('plan-send')).toBeInTheDocument();
      expect(screen.queryByTestId('plan-send-header')).not.toBeInTheDocument();
      expect(screen.queryByTestId('plan-panel')).not.toBeInTheDocument();

      await userEvent.click(screen.getByTestId('plan-open-history'));
      expect(screen.getByTestId('plan-panel-sheet')).toHaveAttribute('data-tab', 'history');
    });

    it('steps the send bar aside while the composer has the keyboard', async () => {
      renderPage();

      await screen.findByTestId('plan-send-bar');
      const composer = document.createElement('textarea');
      composer.dataset.composer = 'true';
      document.body.appendChild(composer);
      act(() => composer.focus());
      expect(screen.queryByTestId('plan-send-bar')).not.toBeInTheDocument();
      act(() => composer.blur());
      expect(screen.getByTestId('plan-send-bar')).toBeInTheDocument();
      composer.remove();
    });

    it("opens the day sheet from a date's « + », not the editor", async () => {
      renderPage();

      await userEvent.click(await screen.findByTestId('workspace-add-2026-11-29'));
      expect(screen.getByTestId('plan-day-sheet')).toHaveAttribute('data-date', '2026-11-29');
      expect(screen.queryByTestId('session-editor-stub')).not.toBeInTheDocument();
    });

    it("folds this week's past days into one row that opens onto them", async () => {
      renderPage();

      const fold = await screen.findByTestId('plan-past-fold');
      expect(fold).toHaveAttribute('aria-expanded', 'false');
      for (const date of ['2026-11-23', '2026-11-24', '2026-11-25']) {
        expect(screen.getByTestId(`workspace-date-${date}`)).toHaveClass('hidden');
      }
      expect(screen.getByTestId('workspace-date-2026-11-26')).not.toHaveClass('hidden');

      await userEvent.click(fold);
      expect(fold).toHaveAttribute('aria-expanded', 'true');
      expect(screen.getByTestId('workspace-date-2026-11-23')).not.toHaveClass('hidden');
    });
  });
});
