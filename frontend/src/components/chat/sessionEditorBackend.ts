// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: What the session editor writes through — the coach's draft on their athlete, or the athlete's own plan from the Plan tab
// ABOUTME: Both hook sets run on every render, the other target's queries disabled, so the sheet's hooks never branch (carnet#1843)

import type { UseQueryResult } from '@tanstack/react-query';
import type {
  AddedSession,
  AddOrigin,
  FamilyCatalogueResponse,
  HandDayRequest,
  MoveOrigin,
  OwnPlanResponse,
  SessionBuild,
  SessionPreview,
} from '@pierre/shared-types';
import type { SessionAt } from '@pierre/ui-logic';
import {
  useAddDraftSession,
  useRemoveDraftSession,
  useRereadPlan,
  useRestoreDraftDay,
  useSaveDraftDay,
  useSaveDraftHandDay,
  useSessionPreview,
  useSubjectFamilies,
} from '../../hooks/useSessionEditor';
import {
  useAddOwnSession,
  useMoveOwnSession,
  useOwnFamilies,
  useOwnPlanReread,
  useOwnSessionPreview,
  useRemoveOwnSession,
  useRestoreOwnDay,
  useSaveOwnDay,
  useSaveOwnHandDay,
} from '../../hooks/useOwnPlan';

/** Whose plan the editor writes: a coach's draft through their plan thread, or the athlete's own. */
export type EditorTarget = { kind: 'coach'; conversationId: string } | { kind: 'own' };

/**
 * One write of the editor. An own write answers the plan as read after it —
 * the toast says whether it waits to be sent — and a coach's answers nothing
 * the sheet reads.
 */
export interface EditorWrite<Args> {
  run: (args: Args) => Promise<OwnPlanResponse | null>;
  isPending: boolean;
}

/** The reads and writes the editor makes, for its target. */
export interface EditorBackend {
  families: UseQueryResult<FamilyCatalogueResponse>;
  saveHand: EditorWrite<SessionAt & { day: HandDayRequest }>;
  saveFamily: EditorWrite<SessionAt & { build: SessionBuild }>;
  /** An add; `origin`, where the Plan tab opened it from, is read by the own plan's add alone. */
  add: EditorWrite<{ date: string; session: AddedSession; origin?: AddOrigin }>;
  restore: EditorWrite<SessionAt>;
  remove: EditorWrite<SessionAt>;
  /** Moving a session to another date: the own plan's alone; `null` on a coach's draft. */
  move: EditorWrite<SessionAt & { toDate: string; origin?: MoveOrigin }> | null;
  /** Read the plan again after a refusal found the session elsewhere. */
  reread: () => void;
}

interface Mutation<Args, Answer> {
  mutateAsync: (args: Args) => Promise<Answer>;
  isPending: boolean;
}

function ownWrite<Args>(mutation: Mutation<Args, OwnPlanResponse>): EditorWrite<Args> {
  return { run: (args) => mutation.mutateAsync(args), isPending: mutation.isPending };
}

function coachWrite<Args, Answer>(mutation: Mutation<Args, Answer>): EditorWrite<Args> {
  return {
    run: async (args) => {
      await mutation.mutateAsync(args);
      return null;
    },
    isPending: mutation.isPending,
  };
}

/** The coach's plan thread when the target is a coach's draft, else `null`: the coach hooks then read nothing. */
function coachThread(target: EditorTarget): string | null {
  return target.kind === 'coach' ? target.conversationId : null;
}

/** The editor's family catalogue and writes for `target`. */
export function useEditorBackend(target: EditorTarget, locale: string): EditorBackend {
  const conversationId = coachThread(target);
  const own = target.kind === 'own';

  const coachFamilies = useSubjectFamilies(conversationId, locale);
  const ownFamilies = useOwnFamilies(locale, own);
  const coachSaveHand = useSaveDraftHandDay(conversationId, locale);
  const coachSaveFamily = useSaveDraftDay(conversationId, locale);
  const coachAdd = useAddDraftSession(conversationId, locale);
  const coachRestore = useRestoreDraftDay(conversationId, locale);
  const coachRemove = useRemoveDraftSession(conversationId, locale);
  const coachReread = useRereadPlan(conversationId);
  const ownSaveHand = useSaveOwnHandDay(locale);
  const ownSaveFamily = useSaveOwnDay(locale);
  const ownAdd = useAddOwnSession(locale);
  const ownRestore = useRestoreOwnDay(locale);
  const ownRemove = useRemoveOwnSession(locale);
  const ownMove = useMoveOwnSession(locale);
  const ownReread = useOwnPlanReread();

  if (own) {
    return {
      families: ownFamilies,
      saveHand: ownWrite(ownSaveHand),
      saveFamily: ownWrite(ownSaveFamily),
      add: ownWrite(ownAdd),
      restore: ownWrite(ownRestore),
      remove: ownWrite(ownRemove),
      move: ownWrite(ownMove),
      reread: ownReread,
    };
  }
  return {
    families: coachFamilies,
    saveHand: coachWrite(coachSaveHand),
    saveFamily: coachWrite(coachSaveFamily),
    add: coachWrite(coachAdd),
    restore: coachWrite(coachRestore),
    remove: coachWrite(coachRemove),
    move: null,
    reread: coachReread,
  };
}

/**
 * The kernel's measure of `build` on `date`, once the typing settles, for
 * `target`; `build` `null` asks nothing. The head and the family form read
 * the same cache entry.
 */
export function useEditorPreview(
  target: EditorTarget,
  date: string,
  build: SessionBuild | null,
  locale: string,
): UseQueryResult<SessionPreview> {
  const own = target.kind === 'own';
  const coach = useSessionPreview(coachThread(target), date, own ? null : build, locale);
  const ownPreview = useOwnSessionPreview(date, own ? build : null, locale);
  return own ? ownPreview : coach;
}
