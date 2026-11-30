// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: React Query hooks behind the athlete's own Plan tab — the read, « Idées » and its previews, every day write, the proposals, « Envoyer », the history, the thread
// ABOUTME: Each write answers the plan as the read would, so it lands in the cache at once and nothing is drawn ahead of the server (carnet#1843)

import { useInfiniteQuery, useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { OwnPlanApi } from '@pierre/api-client';
import type {
  AddedSession,
  AddOrigin,
  Conversation,
  FamilyCatalogueResponse,
  HandDayRequest,
  MoveOrigin,
  OwnPlanResponse,
  SendRequest,
  SendResponse,
  SendReviewResponse,
  SessionBuild,
  SessionPreview,
} from '@pierre/shared-types';
import { refusalReason } from './apiError';
import { PLAN_SELF_KEYS } from './ownPlanKeys';
import {
  DATE_FULL_REASON,
  SESSION_EDITOR_KEYS,
  SESSION_MOVED_REASON,
  SESSION_PREVIEW_DEBOUNCE_MS,
  historyPageQuery,
  olderHistoryFrom,
  useSettled,
  type SessionAt,
} from './sessionEditor';

/** The own-plan API calls the Plan tab makes, bound by each client. */
export interface OwnPlanApis {
  ownPlanApi: Pick<
    OwnPlanApi,
    | 'getOwnPlan'
    | 'getOwnFamilies'
    | 'previewOwnSession'
    | 'getOwnPlanHistory'
    | 'addOwnSession'
    | 'saveOwnDay'
    | 'saveOwnHandDay'
    | 'restoreOwnDay'
    | 'setOwnCall'
    | 'removeOwnDay'
    | 'moveOwnSession'
    | 'acceptOwnProposal'
    | 'refuseOwnProposal'
    | 'reviewOwnSend'
    | 'sendOwnPlan'
    | 'openOwnPlanThread'
  >;
}

/** How long the plan read stays fresh: the agent can change the plan from another surface, so a return to the tab asks again soon. */
const OWN_PLAN_STALE_MS = 15_000;

/** How long the family catalogue and an idea's preview stay fresh: they change only with the athlete's anchors, the agent's package or a deploy. */
const CATALOGUE_STALE_MS = 5 * 60_000;

/**
 * Every read a landed write leaves behind: the history records it, the send
 * review was taken before it, Home's plan card reads the same live plan, and
 * Home's calendar spans read its weeks — marked stale only, so the Plan tab's
 * own calendar read is not asked again on every write.
 */
function refreshAfterWrite(queryClient: QueryClient): void {
  void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.ownPlan.history() });
  queryClient.removeQueries({ queryKey: QUERY_KEYS.ownPlan.sendReview() });
  void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.home.trainingPlans });
  void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.home.calendars, refetchType: 'none' });
}

/** What a refused day write, accept or refuse on the own plan comes to, as the Plan tab answers it. */
export interface OwnWriteRefusal {
  /** The refusal's `details.reason`, when it names one. */
  reason: string | undefined;
  /**
   * The sentence the toast says; `null` keeps the caller's own failure line
   * (`plan.editor.saveFailed`, `plan.self.undoFailed`, …). `dateFull` takes
   * `date` and `max`, `lastSession` takes `date`.
   */
  key: string | null;
  /** What the write was about is not where it was: the plan is read again, and the write is never retried onto what stands there now. */
  reread: boolean;
  /** The editor closes: its session moved, so what it holds is no longer on the calendar. */
  close: boolean;
}

/** The refusals the Plan tab answers in its own words, by `details.reason`. */
const OWN_WRITE_REFUSALS: Record<string, Omit<OwnWriteRefusal, 'reason'>> = {
  // A stale `expect` comes back the same way, on an edit, a restore, a remove, a move or a drop.
  [SESSION_MOVED_REASON]: { key: SESSION_EDITOR_KEYS.sessionMoved, reread: true, close: true },
  [DATE_FULL_REASON]: { key: SESSION_EDITOR_KEYS.dateFull, reread: false, close: false },
  // The athlete's day rolled over while the tab was open.
  past_date: { key: PLAN_SELF_KEYS.pastDate, reread: true, close: false },
  last_session: { key: PLAN_SELF_KEYS.lastSession, reread: false, close: false },
  nothing_to_restore: { key: null, reread: true, close: false },
  no_plan_week: { key: null, reread: true, close: false },
  no_plan: { key: null, reread: true, close: false },
  // The tab never offers a call over the coach's, so this one says only that it failed: their coach made the call meanwhile.
  coach_call: { key: null, reread: true, close: false },
};

/** What a refused write on the own plan comes to; a refusal it has no words for keeps the caller's line and reads nothing again. */
export function ownWriteRefusal(error: unknown): OwnWriteRefusal {
  const reason = refusalReason(error);
  const known = reason === undefined ? undefined : OWN_WRITE_REFUSALS[reason];
  return { reason, ...(known ?? { key: null, reread: false, close: false }) };
}

/** What `useOwnPlanThread` hands the Dravr tab. */
export interface UseOwnPlanThreadResult {
  /** The athlete's own plan thread, once found or opened. */
  conversation: Conversation | null;
  /** It is being found or opened. */
  isLoading: boolean;
  /** It could not be found or opened; `retry` asks again. */
  isError: boolean;
  retry: () => void;
}

/**
 * Build the Plan tab's hooks over one client's own-plan API. Nothing is
 * reached until a hook runs, so binding the factory touches no client.
 *
 * - `useOwnPlan` reads the plan in the reader's language, fresh for 15 s and
 *   read again when the window regains focus.
 * - `useOwnFamilies` reads « Idées »' catalogue once it is shown.
 * - `useOwnSessionPreview` measures the editor's build once the typing
 *   settles, the previous preview kept on screen; `useIdeaPreview` measures
 *   an idea's build while its row is visible, held for five minutes.
 * - `useOwnPlanHistory` reads the changes a page at a time, newest first.
 * - The day writes, the call, the move and the answers to a proposal each
 *   answer the whole plan: it goes straight into the read's cache, and the
 *   reads it leaves behind are refreshed. Nothing is drawn ahead of the
 *   answer: positions renumber after every write and the server rebases the
 *   proposals over it.
 * - `useOwnPlanReread` reads the plan again after a refusal said it moved.
 * - `useSendReview` asks the provider what « Envoyer » would send while the
 *   review is open, never from a cache.
 * - `useSendOwnPlan` sends; its answer is the pending send, not the plan, so
 *   the header's count is patched at once and the plan read again for the
 *   marks the send cleared.
 * - `useOwnPlanThread` finds or opens the Dravr tab's thread once, and holds
 *   it for the session.
 */
export function createOwnPlanHooks({ ownPlanApi }: OwnPlanApis) {
  function useOwnPlan(locale: string) {
    return useQuery<OwnPlanResponse>({
      queryKey: QUERY_KEYS.ownPlan.read(locale),
      queryFn: () => ownPlanApi.getOwnPlan(locale),
      staleTime: OWN_PLAN_STALE_MS,
      refetchOnWindowFocus: true,
    });
  }

  function useOwnFamilies(locale: string, enabled: boolean) {
    return useQuery<FamilyCatalogueResponse>({
      queryKey: QUERY_KEYS.ownPlan.families(locale),
      queryFn: () => ownPlanApi.getOwnFamilies(locale),
      enabled,
      staleTime: CATALOGUE_STALE_MS,
    });
  }

  function useOwnSessionPreview(date: string, build: SessionBuild | null, locale: string) {
    const settled = useSettled(build, SESSION_PREVIEW_DEBOUNCE_MS);
    return useQuery<SessionPreview>({
      queryKey: QUERY_KEYS.ownPlan.preview(date, settled, locale),
      queryFn: () => ownPlanApi.previewOwnSession({ ...(settled as SessionBuild), date }, locale),
      enabled: settled !== null,
      placeholderData: (previous) => previous,
      retry: false,
    });
  }

  function useIdeaPreview(date: string, build: SessionBuild, locale: string, visible: boolean) {
    return useQuery<SessionPreview>({
      queryKey: QUERY_KEYS.ownPlan.preview(date, build, locale),
      queryFn: () => ownPlanApi.previewOwnSession({ ...build, date }, locale),
      enabled: visible,
      staleTime: CATALOGUE_STALE_MS,
      retry: false,
    });
  }

  function useOwnPlanHistory() {
    return useInfiniteQuery({
      queryKey: QUERY_KEYS.ownPlan.history(),
      queryFn: ({ pageParam }) =>
        ownPlanApi.getOwnPlanHistory(historyPageQuery(pageParam)),
      initialPageParam: undefined as string | undefined,
      getNextPageParam: olderHistoryFrom,
    });
  }

  // The read caches the plan in the reader's language; every write answers
  // that same read, taken after it, so the calendar shows the write at once.
  // The other languages' reads, if any were taken, are behind it now.
  function useAnsweredPlan(locale: string) {
    const queryClient = useQueryClient();
    return (plan: OwnPlanResponse) => {
      void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.ownPlan.reads, refetchType: 'none' });
      queryClient.setQueryData(QUERY_KEYS.ownPlan.read(locale), plan);
      refreshAfterWrite(queryClient);
    };
  }

  /** An add, with where the athlete added it from (`origin`) for the add's telemetry. */
  function useAddOwnSession(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, { date: string; session: AddedSession; origin?: AddOrigin }>({
      mutationFn: ({ date, session, origin }) => ownPlanApi.addOwnSession(date, session, locale, origin),
      onSuccess,
    });
  }

  function useSaveOwnDay(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, SessionAt & { build: SessionBuild }>({
      mutationFn: ({ date, position, expect, build }) => ownPlanApi.saveOwnDay(date, position, build, expect, locale),
      onSuccess,
    });
  }

  function useSaveOwnHandDay(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, SessionAt & { day: HandDayRequest }>({
      mutationFn: ({ date, position, expect, day }) => ownPlanApi.saveOwnHandDay(date, position, day, expect, locale),
      onSuccess,
    });
  }

  function useRestoreOwnDay(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, SessionAt>({
      mutationFn: ({ date, position, expect }) => ownPlanApi.restoreOwnDay(date, position, expect, locale),
      onSuccess,
    });
  }

  function useSetOwnCall(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, SessionAt & { on: boolean }>({
      mutationFn: ({ date, position, expect, on }) => ownPlanApi.setOwnCall(date, position, on, expect, locale),
      onSuccess,
    });
  }

  function useRemoveOwnSession(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, SessionAt>({
      mutationFn: ({ date, position, expect }) => ownPlanApi.removeOwnDay(date, position, expect, locale),
      onSuccess,
    });
  }

  /** A move, with where the athlete moved it from (`origin`) for the move's telemetry. */
  function useMoveOwnSession(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, SessionAt & { toDate: string; origin?: MoveOrigin }>({
      mutationFn: ({ date, position, expect, toDate, origin }) =>
        ownPlanApi.moveOwnSession(date, position, expect, toDate, locale, origin),
      onSuccess,
    });
  }

  function useAcceptOwnProposal(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, { date: string }>({
      mutationFn: ({ date }) => ownPlanApi.acceptOwnProposal(date, locale),
      onSuccess,
    });
  }

  function useRefuseOwnProposal(locale: string) {
    const onSuccess = useAnsweredPlan(locale);
    return useMutation<OwnPlanResponse, unknown, { date: string }>({
      mutationFn: ({ date }) => ownPlanApi.refuseOwnProposal(date, locale),
      onSuccess,
    });
  }

  /** After a refusal found the plan moved under the write, the plan is read again in every language held. */
  function useOwnPlanReread() {
    const queryClient = useQueryClient();
    return () => void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.ownPlan.reads });
  }

  function useSendReview(open: boolean) {
    return useQuery<SendReviewResponse>({
      queryKey: QUERY_KEYS.ownPlan.sendReview(),
      queryFn: () => ownPlanApi.reviewOwnSend(),
      enabled: open,
      staleTime: 0,
      gcTime: 0,
      retry: false,
      refetchOnWindowFocus: false,
    });
  }

  /**
   * « Envoyer ». The answer carries the pending send, which replaces the
   * read's at once; the plan is then read again, since the send cleared the
   * « Ajoutée » / « Modifiée » marks on the dates it sent. The review it was
   * sent from is dropped: one still open reads the provider again, so a
   * retry counts what is still pending.
   */
  function useSendOwnPlan(locale: string) {
    const queryClient = useQueryClient();
    return useMutation<SendResponse, unknown, SendRequest>({
      mutationFn: (request) => ownPlanApi.sendOwnPlan(request),
      onSuccess: (answer) => {
        queryClient.setQueryData<OwnPlanResponse>(QUERY_KEYS.ownPlan.read(locale), (plan) =>
          plan === undefined ? plan : { ...plan, pending_send: answer.pending_send },
        );
        void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.ownPlan.reads });
        void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.ownPlan.history() });
        queryClient.removeQueries({ queryKey: QUERY_KEYS.ownPlan.sendReview() });
      },
    });
  }

  /**
   * The Dravr tab's thread, found or opened by the server once and held for
   * the session: every mount after the first reads it from the cache, and a
   * failure is asked again only on `retry`. A thread this call opened joins
   * the conversation list, which is read again.
   */
  function useOwnPlanThread(enabled: boolean): UseOwnPlanThreadResult {
    const queryClient = useQueryClient();
    const thread = useQuery<Conversation>({
      queryKey: QUERY_KEYS.ownPlan.thread(),
      queryFn: async () => {
        const answer = await ownPlanApi.openOwnPlanThread();
        if (answer.opened) void queryClient.invalidateQueries({ queryKey: QUERY_KEYS.chat.conversations() });
        return answer.conversation;
      },
      enabled,
      staleTime: Infinity,
      gcTime: Infinity,
      retry: false,
      refetchOnWindowFocus: false,
      refetchOnReconnect: false,
    });
    return {
      conversation: thread.data ?? null,
      isLoading: enabled && thread.isPending,
      isError: thread.isError,
      retry: () => void thread.refetch(),
    };
  }

  return {
    useOwnPlan,
    useOwnFamilies,
    useOwnSessionPreview,
    useIdeaPreview,
    useOwnPlanHistory,
    useAddOwnSession,
    useSaveOwnDay,
    useSaveOwnHandDay,
    useRestoreOwnDay,
    useSetOwnCall,
    useRemoveOwnSession,
    useMoveOwnSession,
    useAcceptOwnProposal,
    useRefuseOwnProposal,
    useOwnPlanReread,
    useSendReview,
    useSendOwnPlan,
    useOwnPlanThread,
  };
}
