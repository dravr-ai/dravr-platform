// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The send review — its dates before → after, « Remplacer » on a date edited on the calendar, the check lines, the send and how it went
// ABOUTME: Pins what the send names to overwrite, « C'est mon choix » saving the call, a failure retried once, and the calendar choice and refusals (carnet#1843)

import type { ReactNode } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { OwnPlanResponse, PlanDay, WorkoutPlan } from '@pierre/shared-types';
import { PLAN_SELF_KEYS } from '@pierre/ui-logic';
import { ToastProvider } from '../../ui';
import SendReviewSheet from '../SendReviewSheet';
import { ownPlan, pendingSend, refusal, sendAnswer, sendReview } from './ownPlanFixtures';

const api = vi.hoisted(() => ({
  getOwnPlan: vi.fn(),
  reviewOwnSend: vi.fn(),
  sendOwnPlan: vi.fn(),
  setOwnCall: vi.fn(),
  getPreferredCalendar: vi.fn(),
  setPreferredCalendar: vi.fn(),
}));

// The network only: the sheet's review, send, call and calendar choice run through the real hooks.
vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnPlan: (...a: unknown[]) => api.getOwnPlan(...a),
    reviewOwnSend: (...a: unknown[]) => api.reviewOwnSend(...a),
    sendOwnPlan: (...a: unknown[]) => api.sendOwnPlan(...a),
    setOwnCall: (...a: unknown[]) => api.setOwnCall(...a),
  },
  athleteApi: {
    getPreferredCalendar: (...a: unknown[]) => api.getPreferredCalendar(...a),
    setPreferredCalendar: (...a: unknown[]) => api.setPreferredCalendar(...a),
  },
}));

vi.mock('../../../hooks/useBreakpoint', () => ({
  useIsMobile: () => false,
  useIsTablet: () => false,
  useIsDesktop: () => true,
}));

const CONVENTION = { kind: 'convention' as const, label: 'Coaching convention' };

/** `ownPlan()` with today's ride resting on convention, and `extra` on it. */
function withConventionToday(extra: Partial<PlanDay> & { athlete_call?: boolean } = {}): OwnPlanResponse {
  const read = ownPlan();
  const live = read.live as WorkoutPlan;
  const weeks = live.weeks.map((week) => ({
    ...week,
    days: week.days.map((entry) =>
      entry.date === '2026-11-26' ? { ...entry, evidence: CONVENTION, ...extra } : entry,
    ),
  }));
  return { ...read, live: { ...live, weeks } };
}

function renderSheet(read: OwnPlanResponse = ownPlan()) {
  const onClose = vi.fn();
  const onConnect = vi.fn();
  const onReview = vi.fn();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>
      <ToastProvider>{children}</ToastProvider>
    </QueryClientProvider>
  );
  render(
    <SendReviewSheet read={read} agentName="Dravr" onClose={onClose} onConnect={onConnect} onReview={onReview} />,
    {
      wrapper,
    },
  );
  return { onClose, onConnect, onReview };
}

describe('the send review (carnet#1843)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    api.getOwnPlan.mockResolvedValue(ownPlan());
    api.reviewOwnSend.mockResolvedValue(sendReview());
    api.sendOwnPlan.mockResolvedValue(sendAnswer());
    api.setOwnCall.mockResolvedValue(ownPlan());
    api.getPreferredCalendar.mockResolvedValue({
      chosen: null,
      chosen_connected: false,
      calendars: [
        { provider: 'intervals_icu', name: 'Intervals.icu' },
        { provider: 'garmin', name: 'Garmin' },
      ],
    });
    api.setPreferredCalendar.mockImplementation((provider: string) =>
      Promise.resolve({
        chosen: { provider, name: provider },
        chosen_connected: true,
        calendars: [
          { provider: 'intervals_icu', name: 'Intervals.icu' },
          { provider: 'garmin', name: 'Garmin' },
        ],
      }),
    );
  });

  it('lists each pending date, holds the one edited on the calendar, and sends it only once replaced', async () => {
    renderSheet();

    const friday = await screen.findByTestId('plan-review-row-2026-11-27');
    expect(screen.getByTestId('plan-review-row-2026-11-26')).toHaveTextContent('Tempo ride (before)');
    expect(screen.getByTestId('plan-review-row-2026-11-26')).toHaveTextContent('Tempo ride');
    expect(
      within(friday).getByText(i18n.t(PLAN_SELF_KEYS.review.editedOnProvider, { destination: 'Intervals.icu' })),
    ).toBeInTheDocument();
    expect(screen.queryByTestId('plan-review-replace-2026-11-26')).not.toBeInTheDocument();

    const replace = within(friday).getByTestId('plan-review-replace-2026-11-27');
    expect(replace).toHaveAttribute('aria-checked', 'false');
    await userEvent.click(replace);
    expect(replace).toHaveAttribute('aria-checked', 'true');
    await userEvent.click(screen.getByTestId('plan-review-send'));
    expect(api.sendOwnPlan).toHaveBeenCalledWith({ replace_edited: ['2026-11-27'] });
  });

  it('sends nothing to overwrite while no edited date is replaced', async () => {
    renderSheet();

    await userEvent.click(await screen.findByTestId('plan-review-send'));
    expect(api.sendOwnPlan).toHaveBeenCalledWith({});
  });

  it('counts a replaced date into N on the send button', async () => {
    renderSheet();

    const send = await screen.findByTestId('plan-review-send');
    expect(send).toHaveTextContent('Send to Intervals.icu (1)');
    await userEvent.click(screen.getByTestId('plan-review-replace-2026-11-27'));
    expect(send).toHaveTextContent('Send to Intervals.icu (2)');
  });

  it('says what the calendar received and which edited date was left as it was', async () => {
    const { onClose } = renderSheet();

    await userEvent.click(await screen.findByTestId('plan-review-send'));
    expect(await screen.findByTestId('plan-review-sent')).toBeInTheDocument();
    expect(screen.getByTestId('plan-review-skipped')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-review-failed')).not.toBeInTheDocument();
    await userEvent.click(screen.getByTestId('plan-review-close'));
    expect(onClose).toHaveBeenCalled();
  });

  it('names each date that did not go and sends what still waits on one « Réessayer »', async () => {
    api.sendOwnPlan
      .mockResolvedValueOnce(
        sendAnswer({
          report: { created: 0, updated: 0, removed: 0 },
          skipped: [],
          failed: [{ date: '2026-11-26', reason: 'provider_unreachable' }],
        }),
      )
      .mockResolvedValueOnce(sendAnswer({ skipped: [] }));
    renderSheet();

    await userEvent.click(await screen.findByTestId('plan-review-send'));
    const failed = await screen.findByTestId('plan-review-failed');
    expect(within(failed).getByTestId('plan-review-failed-2026-11-26')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.review.reason.provider_unreachable, { destination: 'Intervals.icu' }),
    );
    expect(screen.queryByTestId('plan-review-sent')).not.toBeInTheDocument();

    await userEvent.click(screen.getByTestId('plan-review-retry'));
    expect(await screen.findByTestId('plan-review-sent')).toBeInTheDocument();
    expect(api.sendOwnPlan).toHaveBeenCalledTimes(2);
    expect(screen.queryByTestId('plan-review-failed')).not.toBeInTheDocument();
  });

  it("asks about a session resting on convention, and « C'est mon choix » saves the call", async () => {
    renderSheet(withConventionToday());

    const keep = await screen.findByTestId('workspace-check-keep-2026-11-26-0');
    expect(keep).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.check.keep));
    expect(screen.getByTestId('workspace-prepublish')).toHaveTextContent(i18n.t(PLAN_SELF_KEYS.check.title));
    await userEvent.click(keep);
    expect(api.setOwnCall).toHaveBeenCalledWith('2026-11-26', 0, true, { sport: 'ride', workout: 'Tempo ride' }, 'en');
  });

  it('says a call that could not be saved was not', async () => {
    api.setOwnCall.mockRejectedValue(new Error('down'));
    renderSheet(withConventionToday());

    await userEvent.click(await screen.findByTestId('workspace-check-keep-2026-11-26-0'));
    expect(await screen.findByText(i18n.t(PLAN_SELF_KEYS.check.keepFailed))).toBeInTheDocument();
  });

  it('asks nothing about a session the athlete already kept as their call', async () => {
    renderSheet(withConventionToday({ athlete_call: true }));

    await screen.findByTestId('plan-review-row-2026-11-26');
    expect(screen.queryByTestId('workspace-prepublish')).not.toBeInTheDocument();
  });

  it('hands « Revoir » the session to open in the editor', async () => {
    const { onReview } = renderSheet(withConventionToday());

    await userEvent.click(await screen.findByTestId('workspace-check-review-2026-11-26-0'));
    expect(onReview).toHaveBeenCalledWith(
      expect.objectContaining({
        mode: 'edit',
        day: expect.objectContaining({ date: '2026-11-26', workout: 'Tempo ride' }),
      }),
    );
  });

  it('asks which calendar first when several take workouts, then reviews the one chosen', async () => {
    const choosing = ownPlan({
      pending_send: pendingSend({
        send_available: false,
        reason: 'choose_calendar',
        destination: null,
        calendars: ['intervals_icu', 'garmin'],
      }),
    });
    renderSheet(choosing);

    expect(await screen.findByTestId('plan-review-choose')).toBeInTheDocument();
    expect(api.reviewOwnSend).not.toHaveBeenCalled();
    await userEvent.click(screen.getByTestId('plan-review-use-intervals_icu'));
    expect(api.setPreferredCalendar).toHaveBeenCalledWith('intervals_icu');
    await waitFor(() => expect(api.reviewOwnSend).toHaveBeenCalled());
  });

  it('turns a review the server refused for a calendar choice into the choice', async () => {
    api.reviewOwnSend.mockRejectedValue(refusal(409, 'choose_calendar', { calendars: ['intervals_icu', 'garmin'] }));
    renderSheet();

    expect(await screen.findByTestId('plan-review-use-garmin')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-review-send')).not.toBeInTheDocument();
  });

  it('says the coach writes the calendar when the review is refused for it', async () => {
    api.reviewOwnSend.mockRejectedValue(refusal(403, 'coach_managed'));
    renderSheet();

    expect(await screen.findByTestId('plan-send-coach-managed')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.send.coachManaged),
    );
    expect(screen.queryByTestId('plan-review-send')).not.toBeInTheDocument();
  });

  it('points to Connections when no calendar takes workouts', async () => {
    api.reviewOwnSend.mockRejectedValue(refusal(422, 'no_calendar'));
    const { onConnect } = renderSheet();

    await userEvent.click(await screen.findByRole('button', { name: i18n.t(PLAN_SELF_KEYS.send.connect) }));
    expect(onConnect).toHaveBeenCalled();
  });

  it('says a workspace turned sending off, and another refusal in its own words', async () => {
    api.reviewOwnSend.mockRejectedValueOnce(refusal(403, 'tenant_disabled'));
    renderSheet();
    expect(await screen.findByTestId('plan-review-refused-tenantDisabled')).toHaveTextContent(
      i18n.t(PLAN_SELF_KEYS.send.tenantDisabled),
    );
  });

  it('reads the calendar again on retry after a review that failed', async () => {
    api.reviewOwnSend.mockRejectedValueOnce(new Error('down'));
    renderSheet();

    await userEvent.click(await screen.findByTestId('plan-review-reload'));
    expect(await screen.findByTestId('plan-review-send')).toBeInTheDocument();
    expect(api.reviewOwnSend).toHaveBeenCalledTimes(2);
  });

  it('says there is nothing to send when the calendar already holds it all', async () => {
    api.reviewOwnSend.mockResolvedValue({
      pending_send: pendingSend({ entries: [] }),
      edited_on_provider: [],
      count: 0,
    });
    renderSheet();

    expect(await screen.findByTestId('plan-review-empty')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-review-send')).not.toBeInTheDocument();
  });
});
