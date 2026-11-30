// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The workspace calendar's two weeks — seven dates a row from lg, a day list below it — for the coach's athlete workspace and the athlete's own Plan tab
// ABOUTME: Each session a button to its editor, each date a « + Séance », a proposed date « Proposé » with Accepter and Refuser; the own tab's rows come through slots (carnet#1816, #1843)

import { useState, type ReactNode } from 'react';
import { ChevronDown } from 'lucide-react';
import { useTranslation } from '@pierre/i18n';
import type { PlanDay, PlanWeek } from '@pierre/shared-types';
import { formatCivilDate, type PlanCalendarDay } from '@pierre/ui-logic';
import { WeekHeading } from '../../chat/WorkoutPlanCard';
import type { SessionEditorOpening } from '../../chat/SessionEditorSheet';
import { WorkspaceDateCell, type DateSlots } from './WorkspaceDateCell';

/** One week of the calendar: the plan's week and its seven dates. */
export interface WorkspaceCalendarWeek<D extends PlanCalendarDay> {
  week: PlanWeek;
  days: D[];
}

/**
 * The current week's past dates folded into one row below `lg`, as the own
 * Plan tab draws them: what the row says, and the words of its toggle.
 */
export interface PastFoldSlot<D extends PlanCalendarDay> {
  /** « lun.–mer. · 1 faite · 1 pas faite » for the folded dates. */
  summary: (days: D[]) => string;
  show: string;
  hide: string;
}

interface WorkspaceCalendarProps<D extends PlanCalendarDay> extends Partial<Omit<DateSlots<D>, 'variant'>> {
  weeks: WorkspaceCalendarWeek<D>[];
  /** The coach's workspace (the default) or the athlete's own Plan tab. */
  variant?: DateSlots<D>['variant'];
  /** « Accepter »; a promise resolves whether the proposal was answered. */
  onAccept: (day: D) => void | Promise<boolean>;
  /** « Refuser »: put the live plan back on the date; resolves whether it was. */
  onRefuse: (date: string) => Promise<boolean>;
  /** The date whose refusal is being written, while one is. */
  refusing: string | null;
  /** The date whose acceptance is being written, while one is. */
  accepting?: string | null;
  /** Open the session editor on a session, or on a blank one after a date's sessions. */
  onEdit: (opening: SessionEditorOpening) => void;
  /** Whether the coach accepted the proposal on a date this session (decision W1); the own tab writes an acceptance at once. */
  isAccepted?: (day: D) => boolean;
  /** « Retirer mon choix »: withdraw the coach's call on a session, `position` its place among its date's entries; resolves whether it was. */
  onWithdrawCall?: (day: PlanDay, position: number) => Promise<boolean>;
  /** A call is being saved: every « Retirer mon choix » waits. */
  callSaving?: boolean;
  /** A line under a week's heading: the own tab's planned and done totals. */
  weekCaption?: (week: WorkspaceCalendarWeek<D>) => ReactNode;
  /** Fold the current week's past dates into one row below `lg`. */
  pastFold?: PastFoldSlot<D>;
}

/** The current week's past dates, as one row below `lg` that opens onto them. */
function PastFoldRow({
  summary,
  label,
  expanded,
  onToggle,
}: {
  summary: string;
  label: string;
  expanded: boolean;
  onToggle: () => void;
}) {
  return (
    <li className="lg:hidden">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={onToggle}
        data-testid="plan-past-fold"
        className="flex min-h-11 w-full items-center justify-between gap-3 rounded-lg border ghost-border bg-surface px-3 py-2 text-left text-sm text-on-surface-variant transition-colors hover:bg-surface-container-low focus-ring"
      >
        <span className="min-w-0 flex-1">
          <span className="block break-words font-mono text-xs text-outline" aria-hidden="true">
            {summary}
          </span>
          <span className="sr-only">
            {label}, {summary}
          </span>
        </span>
        <ChevronDown
          className={`h-4 w-4 shrink-0 text-on-surface-variant motion-safe:transition-transform ${expanded ? 'rotate-180' : ''}`}
          aria-hidden="true"
        />
      </button>
    </li>
  );
}

/**
 * The fortnight as it is worked. From `lg` each week is a row of its seven
 * dates under the weekday names; below it the dates run as one list, each
 * naming its full date. Today is outlined, a past date drawn quieter, and a
 * date a proposal changes is dashed and says « Proposé » until it is
 * accepted or refused.
 */
export function WorkspaceCalendar<D extends PlanCalendarDay>({
  weeks,
  variant = 'coach',
  isAccepted,
  onAccept,
  onRefuse,
  refusing,
  accepting = null,
  onEdit,
  onWithdrawCall,
  callSaving = false,
  weekCaption,
  pastFold,
  ...slots
}: WorkspaceCalendarProps<D>) {
  const { language } = useTranslation();
  const [unfolded, setUnfolded] = useState(false);
  const currentIndex = weeks.findIndex((week) => week.week.current);
  const weekdays = weeks[0]?.days.slice(0, 7) ?? [];
  return (
    <div className="flex flex-col gap-5" data-testid="workspace-calendar">
      <div
        aria-hidden="true"
        className="hidden grid-cols-7 gap-2 text-xs font-semibold text-on-surface-variant lg:grid"
      >
        {weekdays.map((day) => (
          <span key={day.date}>{formatCivilDate(day.date, language, { weekday: 'short' })}</span>
        ))}
      </div>
      {weeks.map((week, index) => {
        // Below lg the current week's past dates fold into one row, opened on demand.
        const past =
          pastFold !== undefined && week.week.current ? week.days.filter((day) => day.timing === 'past') : [];
        const folds = past.length > 0;
        return (
          <div
            key={week.week.week_start}
            className="flex flex-col gap-1"
            data-testid={`workspace-week-${week.week.week_start}`}
          >
            <WeekHeading week={week.week} index={index} currentIndex={currentIndex} />
            {weekCaption?.(week)}
            <ol className="m-0 flex list-none flex-col gap-2 p-0 lg:grid lg:grid-cols-7">
              {folds && pastFold !== undefined && (
                <PastFoldRow
                  summary={pastFold.summary(past)}
                  label={unfolded ? pastFold.hide : pastFold.show}
                  expanded={unfolded}
                  onToggle={() => setUnfolded((open) => !open)}
                />
              )}
              {week.days.map((day) => (
                <WorkspaceDateCell
                  key={day.date}
                  day={day}
                  accepted={isAccepted?.(day) ?? false}
                  onAccept={() => onAccept(day)}
                  onRefuse={() => onRefuse(day.date)}
                  refusing={refusing === day.date}
                  accepting={accepting === day.date}
                  onEdit={onEdit}
                  onWithdrawCall={onWithdrawCall}
                  callSaving={callSaving}
                  folded={folds && day.timing === 'past' && !unfolded}
                  variant={variant}
                  {...slots}
                />
              ))}
            </ol>
          </div>
        );
      })}
    </div>
  );
}
