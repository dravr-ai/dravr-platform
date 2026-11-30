// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The toast a landed move on the athlete's own plan says — the session and its new date — with « Annuler », which moves it back
// ABOUTME: One answer for a drop on the calendar and the editor's « Déplacer »; the session is found on its new date in the move's answer (carnet#1843)

import { useTranslation } from '@pierre/i18n';
import type { OwnPlanResponse, PlanDay, SessionExpect, WorkoutPlan } from '@pierre/shared-types';
import { PLAN_SELF_KEYS, ROW_DATE, formatCivilDate } from '@pierre/ui-logic';
import { useToast } from '../ui';
import { useMoveOwnSession, useOwnPlanReread } from '../../hooks/useOwnPlan';
import { useWriteRefused } from './useWriteRefused';

/** How long a move's toast stays, with its « Annuler »: long enough to reach the button. */
const UNDO_TOAST_MS = 8000;

/** A session that moved: the date it left, the session as it stood, and the name the toast gives it. */
export interface MovedSession {
  from: string;
  expect: SessionExpect;
  title: string;
}

/** The live entries on `date` in the plan an answer carries, in order. */
function entriesOnDate(plan: WorkoutPlan | null, date: string): PlanDay[] {
  return plan?.weeks.flatMap((week) => week.days.filter((day) => day.date === date)) ?? [];
}

/** Where a moved session sits on its new date in the answer: the last entry that is it. */
function movedPosition(entries: readonly PlanDay[], expect: SessionExpect): number {
  for (let index = entries.length - 1; index >= 0; index -= 1) {
    if (entries[index].sport === expect.sport && entries[index].workout === expect.workout) return index;
  }
  return -1;
}

/**
 * Say a move landed, with « Annuler » on the toast. A moved session carries
 * no mark to restore, so « Annuler » moves it back: it is looked up on its
 * new date in the move's answer, and when the answer no longer holds it the
 * plan is read again rather than moving whatever sits there now.
 */
export function useMovedToast(): (answer: OwnPlanResponse, moved: MovedSession, toDate: string) => void {
  const { t, language } = useTranslation();
  const { addToast } = useToast();
  const refused = useWriteRefused();
  const reread = useOwnPlanReread();
  const move = useMoveOwnSession(language);
  const rowDate = (date: string) => formatCivilDate(date, language, ROW_DATE);

  const moveBack = (answer: OwnPlanResponse, moved: MovedSession, toDate: string) => {
    const position = movedPosition(entriesOnDate(answer.live, toDate), moved.expect);
    if (position === -1) {
      reread();
      addToast({ type: 'error', title: t(PLAN_SELF_KEYS.undoFailed) });
      return;
    }
    move
      .mutateAsync({ date: toDate, position, expect: moved.expect, toDate: moved.from, origin: 'undo' })
      .then(() =>
        addToast({
          type: 'success',
          title: t(PLAN_SELF_KEYS.moved, { session: moved.title, date: rowDate(moved.from) }),
        }),
      )
      .catch((error: unknown) => refused(error, t(PLAN_SELF_KEYS.undoFailed), moved.from));
  };

  return (answer, moved, toDate) =>
    addToast({
      type: 'success',
      title: t(PLAN_SELF_KEYS.moved, { session: moved.title, date: rowDate(toDate) }),
      duration: UNDO_TOAST_MS,
      action: { label: t(PLAN_SELF_KEYS.undo), onClick: () => moveBack(answer, moved, toDate) },
    });
}
