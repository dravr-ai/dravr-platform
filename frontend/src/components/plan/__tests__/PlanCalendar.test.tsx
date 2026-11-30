// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own fortnight on the workspace calendar — done and missed sessions, workouts outside the plan, the week's totals, the marks and their « Annuler »
// ABOUTME: Pins no « + Séance » on a past, full or proposed date, a proposed date's sessions held, and Accepter / Refuser on a moved session's two dates (carnet#1843)

import type { ReactNode } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { PLAN_SELF_KEYS, PLAN_WORKSPACE_KEYS, ownPlanCalendarWeeks, type OwnCalendarWeek } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import { PlanCalendar } from '../PlanCalendarSlots';
import { calendarRead, ownPlan, refusal } from './ownPlanFixtures';

const api = vi.hoisted(() => ({
  getOwnPlan: vi.fn(),
  acceptOwnProposal: vi.fn(),
  refuseOwnProposal: vi.fn(),
  restoreOwnDay: vi.fn(),
}));

// The network only: the calendar's writes run through the real hooks.
vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnPlan: (...a: unknown[]) => api.getOwnPlan(...a),
    acceptOwnProposal: (...a: unknown[]) => api.acceptOwnProposal(...a),
    refuseOwnProposal: (...a: unknown[]) => api.refuseOwnProposal(...a),
    restoreOwnDay: (...a: unknown[]) => api.restoreOwnDay(...a),
  },
}));

function weeks(): OwnCalendarWeek[] {
  return ownPlanCalendarWeeks(ownPlan(), calendarRead());
}

function renderCalendar(onEdit = vi.fn(), unsent = true) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>
      <ToastProvider>{children}</ToastProvider>
    </QueryClientProvider>
  );
  render(<PlanCalendar weeks={weeks()} unsent={unsent} onEdit={onEdit} moving={null} />, { wrapper });
  return { onEdit, queryClient };
}

const dateCell = (date: string) => screen.getByTestId(`workspace-date-${date}`);

describe('the own Plan calendar (carnet#1843)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.getOwnPlan.mockResolvedValue(ownPlan());
    api.acceptOwnProposal.mockResolvedValue(ownPlan({ proposed_dates: ['2026-12-01', '2026-12-03'] }));
    api.refuseOwnProposal.mockResolvedValue(ownPlan({ proposed_dates: ['2026-12-01', '2026-12-03'] }));
    api.restoreOwnDay.mockResolvedValue(ownPlan());
  });

  it('marks each past session done or missed, and lists the workouts done outside the plan', () => {
    renderCalendar();

    expect(screen.getByTestId('plan-session-status-2026-11-23-0')).toHaveAttribute('data-tone', 'done');
    expect(screen.getByTestId('plan-session-status-2026-11-24-0')).toHaveAttribute('data-tone', 'missed');
    expect(screen.getByTestId('plan-session-status-2026-11-24-0')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.status.missed),
    );
    // Today's and the days ahead's sessions have nothing to say yet.
    expect(screen.queryByTestId('plan-session-status-2026-11-29-0')).not.toBeInTheDocument();
    const swim = screen.getByTestId('plan-off-plan-2026-11-25-0');
    expect(swim).toHaveTextContent('Pool session');
    expect(within(swim).getByText('30m')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-off-plan-2026-11-23-0')).not.toBeInTheDocument();
  });

  it('says how long a done session took and what each week planned and did', () => {
    renderCalendar();

    expect(screen.getByTestId('plan-session-status-2026-11-23-0')).toHaveTextContent('Done · 1h 2m');
    expect(screen.getByTestId('plan-week-totals-2026-11-23')).toHaveTextContent('Planned: 7h · Done: 1h 32m');
  });

  it('totals each week in mono under its heading', () => {
    renderCalendar();

    expect(screen.getByTestId('plan-week-totals-2026-11-23')).toHaveClass('font-mono');
    expect(screen.getByTestId('plan-week-totals-2026-11-30')).toBeInTheDocument();
  });

  it('offers « + Séance » only today and ahead, on a date with room and no proposal', () => {
    renderCalendar();

    for (const date of ['2026-11-23', '2026-11-24', '2026-11-25']) {
      expect(screen.queryByTestId(`workspace-add-${date}`)).not.toBeInTheDocument();
    }
    expect(screen.queryByTestId('workspace-add-2026-12-02')).not.toBeInTheDocument();
    expect(screen.queryByTestId('workspace-add-2026-11-28')).not.toBeInTheDocument();
    expect(screen.getByTestId('workspace-add-2026-11-26')).toBeEnabled();
    expect(screen.getByTestId('workspace-add-2026-11-29')).toBeEnabled();
  });

  it("opens a past session by its « Voir » name, and holds a proposed date's sessions", async () => {
    const { onEdit } = renderCalendar();

    const past = screen.getByTestId('workspace-session-2026-11-23-0');
    expect(past).toHaveAccessibleName(
      i18n.t(PLAN_SELF_KEYS.viewSession, { session: 'Endurance ride', date: 'Mon, Nov 23' }),
    );
    await userEvent.click(past);
    expect(onEdit).toHaveBeenCalledWith(
      expect.objectContaining({ mode: 'edit', day: expect.objectContaining({ date: '2026-11-23' }) }),
    );

    const held = screen.getByTestId('workspace-session-2026-11-28-0');
    expect(held.tagName).toBe('DIV');
    expect(held).toHaveAttribute('data-locked', 'true');
    expect(held).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.proposalLocked));
    expect(within(dateCell('2026-11-28')).queryByTestId('plan-session-undo-2026-11-28-0')).not.toBeInTheDocument();
  });

  it('draws a proposed date dashed with « Proposé », what its session was, and answers it', async () => {
    renderCalendar();

    const saturday = dateCell('2026-11-28');
    expect(saturday).toHaveAttribute('data-proposed', 'true');
    expect(within(saturday).getByTestId('workspace-date-proposed')).toHaveTextContent(
      i18n.t(PLAN_WORKSPACE_KEYS.proposed),
    );
    expect(within(saturday).getByTestId('workspace-date-proposed')).toHaveAttribute('data-tone', 'proposed');
    expect(saturday).toHaveTextContent('150 min');
    expect(saturday).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.was, { value: i18n.t('plan.editor.minutes', { count: 180 }) }),
    );

    await userEvent.click(within(saturday).getByTestId('workspace-accept-2026-11-28'));
    expect(api.acceptOwnProposal).toHaveBeenCalledWith('2026-11-28', 'en');

    await userEvent.click(within(saturday).getByTestId('workspace-refuse-2026-11-28'));
    expect(api.refuseOwnProposal).toHaveBeenCalledWith('2026-11-28', 'en');
  });

  it("names a moved session's other date on each of its two dates, either answering both", async () => {
    renderCalendar();

    expect(within(dateCell('2026-12-01')).getByTestId('plan-proposal-pair-2026-12-01')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.proposalPair, { date: 'Thu, Dec 3' }),
    );
    expect(within(dateCell('2026-12-03')).getByTestId('plan-proposal-pair-2026-12-03')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.proposalPair, { date: 'Tue, Dec 1' }),
    );
    await userEvent.click(within(dateCell('2026-12-03')).getByTestId('workspace-accept-2026-12-03'));
    expect(api.acceptOwnProposal).toHaveBeenCalledWith('2026-12-03', 'en');
  });

  it('marks an edited and an added session, and « Annuler » puts each back', async () => {
    renderCalendar();

    const edited = within(dateCell('2026-11-26'));
    const mark = edited.getByTestId('plan-session-mark-2026-11-26-0');
    expect(mark).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.mark.edited));
    expect(mark).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.mark.unsent));
    await userEvent.click(edited.getByTestId('plan-session-undo-2026-11-26-0'));
    expect(api.restoreOwnDay).toHaveBeenCalledWith('2026-11-26', 0, { sport: 'ride', workout: 'Tempo ride' }, 'en');

    const added = within(dateCell('2026-11-27'));
    expect(added.getByTestId('plan-session-undo-2026-11-27-0')).toHaveAccessibleName(
      i18n.t(PLAN_SELF_KEYS.undoAdd, { session: 'Hill repeats', date: 'Fri, Nov 27' }),
    );
    await userEvent.click(added.getByTestId('plan-session-undo-2026-11-27-0'));
    expect(api.restoreOwnDay).toHaveBeenLastCalledWith(
      '2026-11-27',
      0,
      { sport: 'run', workout: 'Hill repeats' },
      'en',
    );
  });

  it('leaves « à envoyer » off the marks when no calendar waits for them', () => {
    renderCalendar(vi.fn(), false);

    const mark = within(dateCell('2026-11-26')).getByTestId('plan-session-mark-2026-11-26-0');
    expect(mark).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.mark.edited));
    expect(mark).not.toHaveTextContent(i18n.t(PLAN_SELF_KEYS.mark.unsent));
  });

  it('says so and reads the plan again when « Annuler » finds the session moved', async () => {
    api.restoreOwnDay.mockRejectedValue(refusal(409, 'session_moved'));
    const { queryClient } = renderCalendar();
    queryClient.setQueryData(QUERY_KEYS.ownPlan.read('en'), ownPlan());

    await userEvent.click(screen.getByTestId('plan-session-undo-2026-11-26-0'));
    expect(await screen.findByText(i18n.t('plan.editor.sessionMoved'))).toBeInTheDocument();
    expect(queryClient.getQueryState(QUERY_KEYS.ownPlan.read('en'))?.isInvalidated).toBe(true);
  });

  it('keeps its own line when « Annuler » fails for another reason, and reads nothing again', async () => {
    api.restoreOwnDay.mockRejectedValue(new Error('network'));
    const { queryClient } = renderCalendar();
    queryClient.setQueryData(QUERY_KEYS.ownPlan.read('en'), ownPlan());

    await userEvent.click(screen.getByTestId('plan-session-undo-2026-11-27-0'));
    expect(await screen.findByText(i18n.t(PLAN_SELF_KEYS.undoFailed))).toBeInTheDocument();
    expect(queryClient.getQueryState(QUERY_KEYS.ownPlan.read('en'))?.isInvalidated).toBe(false);
  });
});
