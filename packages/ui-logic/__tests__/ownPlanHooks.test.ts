// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the own Plan tab's hooks — a write lands its answer in the cache and refreshes what it leaves behind, the send, the thread, the refusals
// ABOUTME: The own-plan API is a stub answering wire-shaped bodies; the cache is a real QueryClient, so what is refetched and what is only marked stale is observed

import { describe, expect, it, vi } from 'vitest';
import { createElement, type ReactNode } from 'react';
import { act, renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { Conversation, OwnPlanResponse, PendingSend, SendResponse, SendReviewResponse } from '@pierre/shared-types';
import { createOwnPlanHooks, ownWriteRefusal, type OwnPlanApis } from '../src/ownPlanHooks';

const LOCALE = 'fr';
const EXPECT = { sport: 'run', workout: 'Tempo 3 × 10' };
const BUILD = { family: 'vo2max_short', preset: '30_15', sport: 'run' as const, params: { sets: 3 } };

const NOTHING_PENDING: PendingSend = { send_available: true, reason: null, destination: 'intervals_icu', entries: [] };

function plan(pending: PendingSend = NOTHING_PENDING, proposed: string[] = []): OwnPlanResponse {
  return { today: '2026-11-26', live: null, draft: null, proposed_dates: proposed, proposals: proposed.map((date) => [date]), pending_send: pending };
}

const WAITING: PendingSend = {
  ...NOTHING_PENDING,
  entries: [
    {
      date: '2026-11-30',
      kind: 'session',
      change: 'create',
      before: null,
      after: { external_id: 'k', kind: 'workout', date: '2026-11-30', sport: 'run', name: 'Tempo', notes: '', steps: [] },
      destination: 'intervals_icu',
    },
  ],
};

const THREAD = { id: 'conv-plan-self', title: 'Mon plan', plan_thread: true } as unknown as Conversation;

/** A refusal shaped as the shared axios instance rejects it. */
function refusal(status: number, reason?: string) {
  return Object.assign(new Error(`Request failed with status code ${status}`), {
    response: { status, data: { error: 'refused', ...(reason ? { details: { reason } } : {}) } },
  });
}

function harness() {
  const ownPlanApi = {
    getOwnPlan: vi.fn().mockResolvedValue(plan(WAITING)),
    getOwnFamilies: vi.fn().mockResolvedValue({ families: [] }),
    previewOwnSession: vi.fn().mockResolvedValue({ family: 'f', preset: 'p', sport: 'run', duration_min: 40, steps: [], findings: [] }),
    getOwnPlanHistory: vi.fn().mockResolvedValue({ events: [] }),
    addOwnSession: vi.fn().mockResolvedValue(plan()),
    saveOwnDay: vi.fn().mockResolvedValue(plan(NOTHING_PENDING, ['2026-12-01'])),
    saveOwnHandDay: vi.fn().mockResolvedValue(plan()),
    restoreOwnDay: vi.fn().mockResolvedValue(plan()),
    setOwnCall: vi.fn().mockResolvedValue(plan()),
    removeOwnDay: vi.fn().mockResolvedValue(plan()),
    moveOwnSession: vi.fn().mockResolvedValue(plan()),
    acceptOwnProposal: vi.fn().mockResolvedValue(plan()),
    refuseOwnProposal: vi.fn().mockResolvedValue(plan()),
    reviewOwnSend: vi.fn().mockResolvedValue({ pending_send: WAITING, edited_on_provider: [], count: 1 } satisfies SendReviewResponse),
    sendOwnPlan: vi.fn(),
    openOwnPlanThread: vi.fn().mockResolvedValue({ conversation: THREAD, opened: true }),
  };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => createElement(QueryClientProvider, { client: queryClient }, children);
  const hooks = createOwnPlanHooks({ ownPlanApi } as unknown as OwnPlanApis);
  return { ownPlanApi, queryClient, wrapper, hooks };
}

describe('the plan read', () => {
  it('reads the plan in the reader\'s language', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    const { result } = renderHook(() => hooks.useOwnPlan(LOCALE), { wrapper });
    await waitFor(() => expect(result.current.data?.pending_send.entries).toHaveLength(1));
    expect(ownPlanApi.getOwnPlan).toHaveBeenCalledWith(LOCALE);
  });

  it('reads the families and an idea\'s preview only once they are shown', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    const { rerender } = renderHook(
      ({ shown }) => {
        hooks.useOwnFamilies(LOCALE, shown);
        return hooks.useIdeaPreview('2026-12-01', BUILD, LOCALE, shown);
      },
      { wrapper, initialProps: { shown: false } },
    );
    expect(ownPlanApi.getOwnFamilies).not.toHaveBeenCalled();
    expect(ownPlanApi.previewOwnSession).not.toHaveBeenCalled();
    rerender({ shown: true });
    await waitFor(() => expect(ownPlanApi.previewOwnSession).toHaveBeenCalledWith({ ...BUILD, date: '2026-12-01' }, LOCALE));
    expect(ownPlanApi.getOwnFamilies).toHaveBeenCalledWith(LOCALE);
  });

  it('measures the editor\'s build once it settles, and nothing with no build', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    const { result, rerender } = renderHook(({ build }) => hooks.useOwnSessionPreview('2026-12-01', build, LOCALE), {
      wrapper,
      initialProps: { build: null as typeof BUILD | null },
    });
    expect(result.current.fetchStatus).toBe('idle');
    rerender({ build: BUILD });
    await waitFor(() => expect(result.current.data?.duration_min).toBe(40));
    expect(ownPlanApi.previewOwnSession).toHaveBeenCalledTimes(1);
    expect(ownPlanApi.previewOwnSession).toHaveBeenCalledWith({ ...BUILD, date: '2026-12-01' }, LOCALE);
  });

  it('reads the history a page of 50 at a time, the next page before the oldest change held', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    const events = Array.from({ length: 50 }, (_, index) => ({
      kind: 'day_edit' as const,
      source: 'athlete' as const,
      dates: ['2026-11-27'],
      created_at: `2026-11-${String(26 - Math.floor(index / 10)).padStart(2, '0')}T10:${String(index % 60).padStart(2, '0')}:00Z`,
    }));
    ownPlanApi.getOwnPlanHistory.mockResolvedValueOnce({ events }).mockResolvedValueOnce({ events: [] });
    const { result } = renderHook(() => hooks.useOwnPlanHistory(), { wrapper });
    await waitFor(() => expect(result.current.hasNextPage).toBe(true));
    expect(ownPlanApi.getOwnPlanHistory).toHaveBeenCalledWith({ limit: 50 });
    await act(() => result.current.fetchNextPage());
    expect(ownPlanApi.getOwnPlanHistory).toHaveBeenLastCalledWith({ before: events[49].created_at, limit: 50 });
    await waitFor(() => expect(result.current.hasNextPage).toBe(false));
  });
});

describe('a write on the plan', () => {
  /** The Plan tab's read beside the reads a write leaves behind, each observed. */
  function mounted(locale = LOCALE) {
    const setup = harness();
    const homePlan = vi.fn().mockResolvedValue({ plan: null });
    const homeCalendar = vi.fn().mockResolvedValue({ activities: [] });
    const rendered = renderHook(
      () => ({
        read: setup.hooks.useOwnPlan(locale),
        history: setup.hooks.useOwnPlanHistory(),
        homePlan: useQuery({ queryKey: QUERY_KEYS.home.trainingPlan(locale), queryFn: homePlan }),
        homeCalendar: useQuery({ queryKey: QUERY_KEYS.home.calendar('2026-10-26', '2026-12-06', locale), queryFn: homeCalendar }),
        save: setup.hooks.useSaveOwnDay(locale),
        call: setup.hooks.useSetOwnCall(locale),
        move: setup.hooks.useMoveOwnSession(locale),
        add: setup.hooks.useAddOwnSession(locale),
        accept: setup.hooks.useAcceptOwnProposal(locale),
      }),
      { wrapper: setup.wrapper },
    );
    return { ...setup, ...rendered, homePlan, homeCalendar };
  }

  it('puts the answered plan in the read\'s cache without reading it again, and refreshes what it leaves behind', async () => {
    const { ownPlanApi, queryClient, result, homePlan, homeCalendar } = mounted();
    await waitFor(() => expect(result.current.read.isSuccess && result.current.homeCalendar.isSuccess).toBe(true));
    await waitFor(() => expect(result.current.history.isSuccess && result.current.homePlan.isSuccess).toBe(true));
    queryClient.setQueryData(QUERY_KEYS.ownPlan.sendReview(), { pending_send: WAITING, edited_on_provider: [], count: 1 });

    await act(() => result.current.save.mutateAsync({ date: '2026-12-01', position: 0, expect: EXPECT, build: BUILD }));

    expect(ownPlanApi.saveOwnDay).toHaveBeenCalledWith('2026-12-01', 0, BUILD, EXPECT, LOCALE);
    expect(queryClient.getQueryData<OwnPlanResponse>(QUERY_KEYS.ownPlan.read(LOCALE))?.proposed_dates).toEqual(['2026-12-01']);
    expect(ownPlanApi.getOwnPlan).toHaveBeenCalledTimes(1);
    expect(queryClient.getQueryState(QUERY_KEYS.ownPlan.read(LOCALE))?.isInvalidated).toBe(false);
    expect(queryClient.getQueryData(QUERY_KEYS.ownPlan.sendReview())).toBeUndefined();
    await waitFor(() => expect(ownPlanApi.getOwnPlanHistory).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(homePlan).toHaveBeenCalledTimes(2));
    // Home's calendar is only marked stale: the Plan tab's own 42-day read is not asked again on every write.
    expect(queryClient.getQueryState(QUERY_KEYS.home.calendar('2026-10-26', '2026-12-06', LOCALE))?.isInvalidated).toBe(true);
    expect(homeCalendar).toHaveBeenCalledTimes(1);
  });

  it('marks another language\'s read stale, so it is asked again when shown', async () => {
    const { queryClient, result } = mounted();
    await waitFor(() => expect(result.current.read.isSuccess).toBe(true));
    queryClient.setQueryData(QUERY_KEYS.ownPlan.read('en'), plan(WAITING));
    await act(() => result.current.accept.mutateAsync({ date: '2026-12-01' }));
    expect(queryClient.getQueryState(QUERY_KEYS.ownPlan.read('en'))?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(QUERY_KEYS.ownPlan.read(LOCALE))?.isInvalidated).toBe(false);
  });

  it('sends the athlete\'s call and the move with the session as the card showed it', async () => {
    const { ownPlanApi, result } = mounted();
    await act(() => result.current.call.mutateAsync({ date: '2026-12-01', position: 1, expect: EXPECT, on: true }));
    expect(ownPlanApi.setOwnCall).toHaveBeenCalledWith('2026-12-01', 1, true, EXPECT, LOCALE);
    await act(() => result.current.move.mutateAsync({ date: '2026-12-01', position: 1, expect: EXPECT, toDate: '2026-12-03' }));
    expect(ownPlanApi.moveOwnSession).toHaveBeenCalledWith('2026-12-01', 1, EXPECT, '2026-12-03', LOCALE, undefined);
    expect(ownPlanApi.acceptOwnProposal).not.toHaveBeenCalled();
  });

  it('passes where the athlete added or moved a session from, for its telemetry', async () => {
    const { ownPlanApi, result } = mounted();
    await act(() =>
      result.current.add.mutateAsync({ date: '2026-12-01', session: { build: BUILD }, origin: 'idea_dropped' }),
    );
    expect(ownPlanApi.addOwnSession).toHaveBeenCalledWith('2026-12-01', { build: BUILD }, LOCALE, 'idea_dropped');
    await act(() =>
      result.current.move.mutateAsync({ date: '2026-12-01', position: 1, expect: EXPECT, toDate: '2026-12-03', origin: 'drag' }),
    );
    expect(ownPlanApi.moveOwnSession).toHaveBeenCalledWith('2026-12-01', 1, EXPECT, '2026-12-03', LOCALE, 'drag');
  });

  it('leaves the cache as it was when the write is refused', async () => {
    const { ownPlanApi, result } = mounted();
    await waitFor(() => expect(result.current.read.isSuccess).toBe(true));
    ownPlanApi.saveOwnDay.mockRejectedValueOnce(refusal(409, 'session_moved'));
    await act(async () => {
      await expect(
        result.current.save.mutateAsync({ date: '2026-12-01', position: 0, expect: EXPECT, build: BUILD }),
      ).rejects.toThrow('409');
    });
    expect(result.current.read.data?.pending_send).toEqual(WAITING);
  });

  it('reads every language\'s plan again on a reread', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    const { result } = renderHook(() => ({ read: hooks.useOwnPlan(LOCALE), reread: hooks.useOwnPlanReread() }), { wrapper });
    await waitFor(() => expect(result.current.read.isSuccess).toBe(true));
    act(() => result.current.reread());
    await waitFor(() => expect(ownPlanApi.getOwnPlan).toHaveBeenCalledTimes(2));
  });
});

describe('« Envoyer »', () => {
  it('reviews only while the review is open', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    const { result, rerender } = renderHook(({ open }) => hooks.useSendReview(open), { wrapper, initialProps: { open: false } });
    expect(ownPlanApi.reviewOwnSend).not.toHaveBeenCalled();
    rerender({ open: true });
    await waitFor(() => expect(result.current.data?.count).toBe(1));
  });

  it('patches the header\'s pending send at once, then reads the plan and history again and drops the review', async () => {
    const { ownPlanApi, queryClient, wrapper, hooks } = harness();
    const answer: SendResponse = { report: { created: 1, updated: 0, removed: 0 }, skipped: [], failed: [], pending_send: NOTHING_PENDING };
    let release: (value: OwnPlanResponse) => void = () => undefined;
    const { result } = renderHook(
      () => ({ read: hooks.useOwnPlan(LOCALE), history: hooks.useOwnPlanHistory(), send: hooks.useSendOwnPlan(LOCALE) }),
      { wrapper },
    );
    await waitFor(() => expect(result.current.read.data?.pending_send).toEqual(WAITING));
    await waitFor(() => expect(result.current.history.isSuccess).toBe(true));
    queryClient.setQueryData(QUERY_KEYS.ownPlan.sendReview(), { pending_send: WAITING, edited_on_provider: [], count: 1 });
    // The read after the send is held, so the patched pending send is seen before it lands.
    ownPlanApi.getOwnPlan.mockImplementationOnce(() => new Promise<OwnPlanResponse>((resolve) => (release = resolve)));
    ownPlanApi.sendOwnPlan.mockResolvedValueOnce(answer);

    await act(() => result.current.send.mutateAsync({ replace_edited: ['2026-12-02'] }));

    expect(ownPlanApi.sendOwnPlan).toHaveBeenCalledWith({ replace_edited: ['2026-12-02'] });
    expect(queryClient.getQueryData<OwnPlanResponse>(QUERY_KEYS.ownPlan.read(LOCALE))?.pending_send).toEqual(NOTHING_PENDING);
    expect(queryClient.getQueryData(QUERY_KEYS.ownPlan.sendReview())).toBeUndefined();
    await waitFor(() => expect(ownPlanApi.getOwnPlan).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(ownPlanApi.getOwnPlanHistory).toHaveBeenCalledTimes(2));
    act(() => release(plan(NOTHING_PENDING, ['2026-12-05'])));
    await waitFor(() => expect(result.current.read.data?.proposed_dates).toEqual(['2026-12-05']));
  });
});

describe('the plan thread', () => {
  it('is found or opened once, however many times the Dravr tab mounts', async () => {
    const { ownPlanApi, queryClient, wrapper, hooks } = harness();
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
    const first = renderHook(() => hooks.useOwnPlanThread(true), { wrapper });
    const second = renderHook(() => hooks.useOwnPlanThread(true), { wrapper });
    await waitFor(() => expect(first.result.current.conversation?.id).toBe('conv-plan-self'));
    expect(second.result.current.conversation?.id).toBe('conv-plan-self');
    first.unmount();
    second.unmount();
    const again = renderHook(() => hooks.useOwnPlanThread(true), { wrapper });
    expect(again.result.current.conversation?.id).toBe('conv-plan-self');
    expect(ownPlanApi.openOwnPlanThread).toHaveBeenCalledTimes(1);
    expect(invalidate).toHaveBeenCalledWith({ queryKey: QUERY_KEYS.chat.conversations() });
  });

  it('reads the conversation list again only when this call opened the thread', async () => {
    const { ownPlanApi, queryClient, wrapper, hooks } = harness();
    ownPlanApi.openOwnPlanThread.mockResolvedValueOnce({ conversation: THREAD, opened: false });
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
    const { result } = renderHook(() => hooks.useOwnPlanThread(true), { wrapper });
    await waitFor(() => expect(result.current.conversation).not.toBeNull());
    expect(invalidate).not.toHaveBeenCalled();
  });

  it('asks nothing while disabled, and asks again on retry after a failure', async () => {
    const { ownPlanApi, wrapper, hooks } = harness();
    ownPlanApi.openOwnPlanThread.mockRejectedValueOnce(refusal(500));
    const { result, rerender } = renderHook(({ enabled }) => hooks.useOwnPlanThread(enabled), {
      wrapper,
      initialProps: { enabled: false },
    });
    expect(result.current).toMatchObject({ conversation: null, isLoading: false, isError: false });
    expect(ownPlanApi.openOwnPlanThread).not.toHaveBeenCalled();
    rerender({ enabled: true });
    await waitFor(() => expect(result.current.isError).toBe(true));
    act(() => result.current.retry());
    await waitFor(() => expect(result.current.conversation?.id).toBe('conv-plan-self'));
    expect(ownPlanApi.openOwnPlanThread).toHaveBeenCalledTimes(2);
  });
});

describe('ownWriteRefusal — a refused write, answered', () => {
  it('re-reads and closes the editor on a moved session, never retrying onto what stands there now', () => {
    expect(ownWriteRefusal(refusal(409, 'session_moved'))).toEqual({
      reason: 'session_moved',
      key: 'plan.editor.sessionMoved',
      reread: true,
      close: true,
    });
  });

  it('words a full date, a past date and a last session, and re-reads only where the plan moved', () => {
    expect(ownWriteRefusal(refusal(422, 'date_full'))).toMatchObject({ key: 'plan.editor.dateFull', reread: false });
    expect(ownWriteRefusal(refusal(422, 'past_date'))).toMatchObject({ key: 'plan.self.pastDate', reread: true, close: false });
    expect(ownWriteRefusal(refusal(422, 'last_session'))).toMatchObject({ key: 'plan.self.lastSession', reread: false });
  });

  it('re-reads quietly when there is nothing to restore, no plan week, no plan, or a call that is their coach\'s', () => {
    for (const [status, reason] of [
      [422, 'nothing_to_restore'],
      [422, 'no_plan_week'],
      [404, 'no_plan'],
      [409, 'coach_call'],
    ] as const) {
      expect(ownWriteRefusal(refusal(status, reason))).toEqual({ reason, key: null, reread: true, close: false });
    }
  });

  it('keeps the caller\'s own line for any other refusal, and reads nothing again', () => {
    expect(ownWriteRefusal(refusal(400, 'invalid_session'))).toEqual({
      reason: 'invalid_session',
      key: null,
      reread: false,
      close: false,
    });
    expect(ownWriteRefusal(new Error('Network Error'))).toEqual({ reason: undefined, key: null, reread: false, close: false });
  });
});
