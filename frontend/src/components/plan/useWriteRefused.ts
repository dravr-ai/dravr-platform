// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The toast a refused write on the athlete's own plan says — the refusal's own words or the caller's line — and the re-read when the plan moved
// ABOUTME: One answer for accept and refuse (calendar or agent tab), undo, a move, an idea's add, and the send review's « C'est mon choix » (carnet#1843)

import { useTranslation } from '@pierre/i18n';
import { MAX_SESSIONS_PER_DATE, ROW_DATE, formatCivilDate, ownWriteRefusal } from '@pierre/ui-logic';
import { useToast } from '../ui';
import { useOwnPlanReread } from '../../hooks/useOwnPlan';

/**
 * The toast for a refused write on the own plan: the refusal's own words
 * when it has them (a full date, a past one, the session moved), else the
 * caller's line; the plan is read again when the refusal says it moved, and
 * the write is never retried onto what stands there now.
 */
export function useWriteRefused(): (error: unknown, fallback: string, date: string) => void {
  const { t, language } = useTranslation();
  const { addToast } = useToast();
  const reread = useOwnPlanReread();
  return (error, fallback, date) => {
    const refusal = ownWriteRefusal(error);
    if (refusal.reread) reread();
    const title =
      refusal.key === null
        ? fallback
        : t(refusal.key, {
            date: formatCivilDate(date, language, ROW_DATE),
            max: MAX_SESSIONS_PER_DATE,
          });
    addToast({ type: 'error', title });
  };
}
