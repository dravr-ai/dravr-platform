// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own two weeks on the workspace calendar — each session's done or missed status, its mark and « Annuler », workouts done outside the plan, the week's totals
// ABOUTME: Proposed dates are answered here and their sessions held; at lg a session is dragged to another date and an idea dropped on one (carnet#1843)

import { createContext, useContext, useMemo, useState } from 'react';
import { Link2 } from 'lucide-react';
import { clsx } from 'clsx';
import { useTranslation, type TFunction } from '@pierre/i18n';
import type { HomeActivity, PlanDay } from '@pierre/shared-types';
import { formatDuration } from '@pierre/domain-utils';
import {
  PLAN_SELF_KEYS,
  PLAN_WORKSPACE_KEYS,
  ROW_DATE,
  SESSION_EDITOR_KEYS,
  formatCivilDate,
  pastFoldLine,
  pastFoldSummary,
  sessionExpect,
  wasLine,
  weekTotals,
  type OwnCalendarDay,
  type OwnCalendarWeek,
} from '@pierre/ui-logic';
import { useToast } from '../ui';
import { useAcceptOwnProposal, useRefuseOwnProposal, useRestoreOwnDay } from '../../hooks/useOwnPlan';
import {
  WorkspaceCalendar,
  type PastFoldSlot,
  type WorkspaceCalendarWeek,
} from '../coach-home/workspace/WorkspaceCalendar';
import type { DateShellProps, SessionShellProps } from '../coach-home/workspace/WorkspaceDateCell';
import type { SessionView } from '../coach-home/workspace/WorkspaceSessionBlock';
import type { SessionEditorOpening } from '../chat/SessionEditorSheet';
import { useDragSource, useDropTarget } from './planDrag';
import { PlanStatus } from './PlanStatus';
import { useWriteRefused } from './useWriteRefused';

/** A session whose write is on its way — a drop's move — drawn busy until the answer lands. */
export interface BusySession {
  date: string;
  position: number;
}

/** The session a move is writing, read by its drag source to draw it busy. */
const BusySessionContext = createContext<BusySession | null>(null);

/** A workout's length to the minute, as a week's totals and a status say it: « 1 h 22 min ». */
function minutesText(t: TFunction, seconds: number): string {
  return formatDuration(t, Math.round(seconds / 60) * 60);
}

/** A date as a row, a toast and a screen reader name it: « lun. 1 déc. ». */
function rowDate(date: string, language: string): string {
  return formatCivilDate(date, language, ROW_DATE);
}

/**
 * The own tab's word on a session: a past one is read (« Voir … »), one
 * its date's proposal holds is not opened until the proposal is answered,
 * every other one opens to be edited.
 */
function ownSessionView(day: OwnCalendarDay, entry: PlanDay, t: TFunction, language: string): SessionView {
  if (day.proposed) return { locked: t(PLAN_SELF_KEYS.proposalLocked) };
  if (day.timing !== 'past') return {};
  const session = entry.rest ? t('chat.restDay') : entry.workout;
  return {
    readOnly: true,
    label: t(PLAN_SELF_KEYS.viewSession, {
      session,
      date: rowDate(day.date, language),
    }),
  };
}

/** A date's drop target at `lg`: a session moved onto it, an idea added to it, when it can take one. */
function OwnDateShell({ day, className, cellProps, children }: DateShellProps<OwnCalendarDay>) {
  const { t } = useTranslation();
  const { dropProps, isOver, isDragging } = useDropTarget(day.date, day.canAdd);
  return (
    <li
      {...cellProps}
      {...dropProps}
      data-drop={isDragging ? (day.canAdd ? 'open' : 'closed') : undefined}
      className={clsx(
        className,
        'motion-safe:transition-colors',
        isOver && day.canAdd && 'bg-primary-container/40 ring-2 ring-primary',
        isDragging && !day.canAdd && 'opacity-60',
      )}
    >
      {children}
      {isOver && day.canAdd && (
        <span aria-hidden="true" className="mt-auto text-xs font-semibold text-primary">
          {t(PLAN_SELF_KEYS.drag.dropHere)}
        </span>
      )}
    </li>
  );
}

/** A session picked up at `lg` to move it: one of today or ahead, neither a rest day nor held by a proposal. */
function OwnSessionShell({ day, entry, position, className, children }: SessionShellProps<OwnCalendarDay>) {
  const { t } = useTranslation();
  const busy = useContext(BusySessionContext);
  const movable = day.timing !== 'past' && !day.proposed && !entry.rest;
  const source = useDragSource(
    movable
      ? {
          kind: 'session',
          date: day.date,
          position,
          expect: sessionExpect(entry),
          title: entry.workout,
        }
      : null,
  );
  const writing = busy !== null && busy.date === day.date && busy.position === position;
  return (
    <div
      className={clsx(className, source.draggable && 'cursor-grab active:cursor-grabbing', writing && 'opacity-50')}
      draggable={source.draggable}
      onDragStart={source.onDragStart}
      onDragEnd={source.onDragEnd}
      aria-busy={writing || undefined}
      title={source.draggable ? t(PLAN_SELF_KEYS.drag.hint) : undefined}
    >
      {children}
    </div>
  );
}

interface SessionFooterProps {
  day: OwnCalendarDay;
  entry: PlanDay;
  position: number;
  /** A change waits for a calendar to send it to: the mark says « à envoyer ». */
  unsent: boolean;
  onUndo: (day: OwnCalendarDay, entry: PlanDay, position: number) => void;
  /** This session's « Annuler » is being written. */
  undoing: boolean;
}

/**
 * What became of a session and what is unsent on it: « Faite · 1 h 22 min »
 * or « Pas faite », « Ajoutée » / « Modifiée » with its « Annuler », and on
 * a proposed date what the proposal replaces.
 */
function OwnSessionFooter({ day, entry, position, unsent, onUndo, undoing }: SessionFooterProps) {
  const { t, language } = useTranslation();
  const status = day.statuses[position];
  const was = day.was[position] ?? null;
  const mark = entry.added
    ? { tone: 'added' as const, word: t(SESSION_EDITOR_KEYS.added) }
    : entry.edited
      ? { tone: 'edited' as const, word: t(PLAN_SELF_KEYS.mark.edited) }
      : null;
  // An unsent change on a date still ahead can be taken back; a proposed date's
  // sessions are the proposal's, answered under the date.
  const undoable = mark !== null && day.timing !== 'past' && !day.proposed;
  const session = entry.rest ? t('chat.restDay') : entry.workout;
  const date = rowDate(day.date, language);
  if (status?.kind !== 'done' && status?.kind !== 'missed' && mark === null && was === null) return null;
  return (
    <div className="flex min-w-0 flex-col gap-0.5 px-1.5 pb-1 text-xs text-on-surface-variant lg:px-1 xl:px-1.5">
      {status?.kind === 'done' && (
        <PlanStatus
          tone="done"
          word={t(PLAN_SELF_KEYS.status.doneFor, {
            duration: minutesText(t, status.activity.duration_seconds),
          })}
          wrap
          testId={`plan-session-status-${day.date}-${position}`}
        />
      )}
      {status?.kind === 'missed' && (
        <PlanStatus
          tone="missed"
          word={t(PLAN_SELF_KEYS.status.missed)}
          wrap
          testId={`plan-session-status-${day.date}-${position}`}
        />
      )}
      {was !== null && <span className="min-w-0 break-words text-outline">{wasLine(was, t)}</span>}
      {mark !== null && (
        <span
          className="flex min-w-0 flex-wrap items-center gap-x-2"
          data-testid={`plan-session-mark-${day.date}-${position}`}
        >
          <span className="inline-flex min-w-0 flex-wrap items-center gap-x-1">
            <PlanStatus tone={mark.tone} word={mark.word} wrap />
            {/* While a calendar waits for it, the change says so: « Modifiée · à envoyer ». */}
            {unsent && <span className="min-w-0 break-words">· {t(PLAN_SELF_KEYS.mark.unsent)}</span>}
          </span>
          {undoable && (
            <button
              type="button"
              aria-label={t(entry.added ? PLAN_SELF_KEYS.undoAdd : PLAN_SELF_KEYS.undoEdit, { session, date })}
              // Held back while it is written, never disabled: a disabled button drops the focus it holds.
              aria-disabled={undoing || undefined}
              aria-busy={undoing}
              onClick={() => {
                if (!undoing) onUndo(day, entry, position);
              }}
              data-testid={`plan-session-undo-${day.date}-${position}`}
              className="min-h-8 rounded font-semibold text-primary transition-colors hover:text-primary-hover aria-disabled:cursor-not-allowed aria-disabled:opacity-50 focus-ring touch-target"
            >
              {t(PLAN_SELF_KEYS.undo)}
            </button>
          )}
        </span>
      )}
    </div>
  );
}

/** One workout done on a date that no session paired with: « Faite, hors plan », its title and its length. */
function OffPlanRow({ date, index, activity }: { date: string; index: number; activity: HomeActivity }) {
  const { t } = useTranslation();
  const duration = minutesText(t, activity.duration_seconds);
  return (
    <div
      className="flex min-w-0 flex-col gap-0.5 rounded-md border border-dashed ghost-border px-1.5 py-1 text-xs lg:px-1 xl:px-1.5"
      data-testid={`plan-off-plan-${date}-${index}`}
    >
      <PlanStatus
        tone="offPlan"
        word={t(PLAN_SELF_KEYS.status.offPlan)}
        label={t(PLAN_SELF_KEYS.status.offPlanLabel, {
          activity: activity.name,
          duration,
        })}
        className="text-on-surface-variant"
        wrap
      />
      <span aria-hidden="true" className="min-w-0 break-words text-sm font-medium text-on-surface">
        {activity.name}
      </span>
      <span aria-hidden="true" className="font-mono text-outline">
        {duration}
      </span>
    </div>
  );
}

/** After a date's sessions: what was done outside the plan, and the other date a proposal moves a session from or to. */
function OwnDayFooter({ day }: { day: OwnCalendarDay }) {
  const { t, language } = useTranslation();
  if (day.offPlan.length === 0 && day.pairedDates.length === 0) return null;
  return (
    <>
      {day.offPlan.map((activity, index) => (
        <OffPlanRow key={`${activity.provider}-${activity.id}`} date={day.date} index={index} activity={activity} />
      ))}
      {day.pairedDates.map((other) => (
        <span
          key={other}
          className="flex min-w-0 items-start gap-1 text-xs text-on-surface-variant"
          data-testid={`plan-proposal-pair-${day.date}`}
        >
          <Link2 className="mt-0.5 h-3 w-3 shrink-0" aria-hidden="true" />
          <span className="min-w-0 break-words">
            {t(PLAN_SELF_KEYS.proposalPair, { date: rowDate(other, language) })}
          </span>
        </span>
      ))}
    </>
  );
}

/** « Prévu : 7 h 52 min · Fait : 1 h 22 min » under a week's heading; nothing for a week with neither. */
function WeekTotalsLine({ week }: { week: WorkspaceCalendarWeek<OwnCalendarDay> }) {
  const { t } = useTranslation();
  const { plannedSeconds, doneSeconds } = weekTotals(week);
  if (plannedSeconds === 0 && doneSeconds === 0) return null;
  return (
    <p className="m-0 font-mono text-xs text-outline" data-testid={`plan-week-totals-${week.week.week_start}`}>
      {t(PLAN_SELF_KEYS.week.planned, {
        duration: minutesText(t, plannedSeconds),
      })}
      {' · '}
      {t(PLAN_SELF_KEYS.week.done, { duration: minutesText(t, doneSeconds) })}
    </p>
  );
}

interface PlanCalendarProps {
  weeks: OwnCalendarWeek[];
  /** The changes on the plan wait for a calendar to receive them: the marks say « à envoyer ». */
  unsent: boolean;
  onEdit: (opening: SessionEditorOpening) => void;
  /** Below `lg`: « + » opens the day sheet on the date instead of the editor. */
  onAddOnDate?: (day: OwnCalendarDay) => void;
  /** The session a drop is moving, drawn busy until the move lands. */
  moving: BusySession | null;
}

/**
 * The athlete's own fortnight on the workspace calendar. Accepter and
 * Refuser answer a proposal on its whole group (a moved session's two
 * dates), « Annuler » puts a session back as it was before the athlete's
 * unsent change; each says how it went in a toast, and a refusal that found
 * the plan moved reads it again.
 */
export function PlanCalendar({ weeks, unsent, onEdit, onAddOnDate, moving }: PlanCalendarProps) {
  const { t, language } = useTranslation();
  const { addToast } = useToast();
  const refused = useWriteRefused();
  const accept = useAcceptOwnProposal(language);
  const refuse = useRefuseOwnProposal(language);
  const restore = useRestoreOwnDay(language);
  const [accepting, setAccepting] = useState<string | null>(null);
  const [refusing, setRefusing] = useState<string | null>(null);
  const [undoing, setUndoing] = useState<BusySession | null>(null);

  const onAccept = async (day: OwnCalendarDay): Promise<boolean> => {
    setAccepting(day.date);
    try {
      await accept.mutateAsync({ date: day.date });
      addToast({
        type: 'success',
        title: t(PLAN_SELF_KEYS.accepted, {
          date: rowDate(day.date, language),
        }),
      });
      return true;
    } catch (error) {
      refused(error, t(PLAN_SELF_KEYS.acceptFailed), day.date);
      return false;
    } finally {
      setAccepting(null);
    }
  };

  const onRefuse = async (date: string): Promise<boolean> => {
    setRefusing(date);
    try {
      await refuse.mutateAsync({ date });
      addToast({
        type: 'success',
        title: t(PLAN_SELF_KEYS.refused, { date: rowDate(date, language) }),
      });
      return true;
    } catch (error) {
      refused(error, t(PLAN_WORKSPACE_KEYS.refuseFailed), date);
      return false;
    } finally {
      setRefusing(null);
    }
  };

  const onUndo = (day: OwnCalendarDay, entry: PlanDay, position: number) => {
    setUndoing({ date: day.date, position });
    const session = entry.rest ? t('chat.restDay') : entry.workout;
    restore
      .mutateAsync({ date: day.date, position, expect: sessionExpect(entry) })
      .then(() => {
        addToast({
          type: 'success',
          title: entry.added
            ? t(PLAN_SELF_KEYS.undoneAdd, {
                session,
                date: rowDate(day.date, language),
              })
            : t(PLAN_SELF_KEYS.undoneEdit, { session }),
        });
      })
      .catch((error: unknown) => refused(error, t(PLAN_SELF_KEYS.undoFailed), day.date))
      .finally(() => setUndoing(null));
  };

  const pastFold = useMemo<PastFoldSlot<OwnCalendarDay>>(
    () => ({
      summary: (days) => {
        const fold = pastFoldSummary({ days });
        return fold === null ? '' : pastFoldLine(fold, t, language);
      },
      show: t(PLAN_SELF_KEYS.fold.show),
      hide: t(PLAN_SELF_KEYS.fold.hide),
    }),
    [t, language],
  );

  return (
    <BusySessionContext.Provider value={moving}>
      <WorkspaceCalendar<OwnCalendarDay>
        variant="own"
        weeks={weeks}
        onAccept={onAccept}
        onRefuse={onRefuse}
        accepting={accepting}
        refusing={refusing}
        onEdit={onEdit}
        canAdd={(day) => day.canAdd}
        onAddOnDate={onAddOnDate}
        sessionView={(day, entry) => ownSessionView(day, entry, t, language)}
        sessionFooter={(day, entry, position) => (
          <OwnSessionFooter
            day={day}
            entry={entry}
            position={position}
            unsent={unsent}
            onUndo={onUndo}
            undoing={undoing !== null && undoing.date === day.date && undoing.position === position}
          />
        )}
        dayFooter={(day) => <OwnDayFooter day={day} />}
        weekCaption={(week) => <WeekTotalsLine week={week} />}
        pastFold={pastFold}
        dateShell={OwnDateShell}
        sessionShell={OwnSessionShell}
      />
    </BusySessionContext.Provider>
  );
}
