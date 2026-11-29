// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A plan card drawn as one line in the athlete's own Plan tab thread — « Plan mis à jour · Voir sur le calendrier »
// ABOUTME: The calendar beside it draws the plan; a card a turn adds reads the own plan again so the calendar shows that turn's change (carnet#1843)

import { useEffect } from 'react';
import { CalendarDays } from 'lucide-react';
import { useQueryClient, type QueryClient } from '@tanstack/react-query';
import { useTranslation } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import { PLAN_SELF_KEYS, PLAN_WORKSPACE_KEYS } from '@pierre/ui-logic';

interface OwnPlanChangeEntryProps {
  /** Bring the Plan tab's calendar into view. */
  onShowCalendar: () => void;
}

/** The re-read the cards mounting in one commit share, per query client. */
const pendingRereads = new WeakMap<QueryClient, Promise<void>>();

/**
 * Read the own plan again, once for every card that asks in the same commit:
 * a thread opening on many cards reads once, and a card a later turn adds
 * reads again — cancelling a read already out, which may predate its write.
 */
function rereadOwnPlan(queryClient: QueryClient): void {
  if (pendingRereads.has(queryClient)) return;
  const reread = Promise.resolve().then(async () => {
    pendingRereads.delete(queryClient);
    await queryClient.invalidateQueries({ queryKey: QUERY_KEYS.ownPlan.reads });
  });
  pendingRereads.set(queryClient, reread);
}

/**
 * The line a plan card becomes beside the athlete's own calendar. A card
 * carries no version to compare with the read, so each one that mounts asks
 * for the plan again, and the cards of one commit share that read.
 */
export default function OwnPlanChangeEntry({ onShowCalendar }: OwnPlanChangeEntryProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  useEffect(() => {
    rereadOwnPlan(queryClient);
  }, [queryClient]);
  return (
    <div
      className="my-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-on-surface-variant"
      data-testid="own-plan-change-entry"
    >
      <CalendarDays className="h-4 w-4 shrink-0" aria-hidden="true" />
      <span>{t(PLAN_SELF_KEYS.dravr.planUpdated)}</span>
      <span aria-hidden="true">·</span>
      <button
        type="button"
        onClick={onShowCalendar}
        className="rounded font-medium text-primary transition-colors hover:text-primary-hover focus-ring touch-target"
        data-testid="own-plan-change-entry-show"
      >
        {t(PLAN_WORKSPACE_KEYS.showOnCalendar)}
      </button>
    </div>
  );
}
