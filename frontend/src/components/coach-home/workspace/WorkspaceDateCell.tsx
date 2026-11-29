// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: One date of the workspace calendar — its number, « Proposé » when a proposal changes it, its sessions, the proposal's two answers and « + Séance »
// ABOUTME: The coach's workspace and the athlete's own Plan tab draw it; the own tab adds its rows through slots and its drag through the shells (carnet#1816, #1843)

import { useEffect, useId, useRef, type ComponentType, type ReactNode } from 'react';
import { Check, Plus } from 'lucide-react';
import { clsx } from 'clsx';
import { useTranslation } from '@pierre/i18n';
import type { PlanDay } from '@pierre/shared-types';
import { COACH_CALL_KEYS } from '@pierre/chat-utils';
import {
  MAX_SESSIONS_PER_DATE,
  PLAN_WORKSPACE_KEYS,
  ROW_DATE,
  SESSION_EDITOR_KEYS,
  canAddSession,
  formatCivilDate,
  newSessionDay,
  type PlanCalendarDay,
} from '@pierre/ui-logic';
import { BADGE_TONE } from '../../ui';
import { PlanStatus } from '../../plan/PlanStatus';
import type { SessionEditorOpening } from '../../chat/SessionEditorSheet';
import { WorkspaceSessionBlock, type CalendarVariant, type SessionView } from './WorkspaceSessionBlock';

/** The long date a screen reader hears for a date cell: « lundi 23 novembre ». */
const LONG_DATE: Intl.DateTimeFormatOptions = { weekday: 'long', day: 'numeric', month: 'long' };

/** The element a date is drawn in: an `<li>` by default, the own Plan tab's drop target there. */
export interface DateShellProps<D extends PlanCalendarDay> {
  day: D;
  className: string;
  /** The cell's own attributes, which the shell puts on its `<li>`. */
  cellProps: {
    'aria-current': 'date' | undefined;
    'data-testid': string;
    'data-proposed': 'true' | undefined;
  };
  children: ReactNode;
}

/** What one session of a date is wrapped in: a plain column by default, the own Plan tab's drag source there. */
export interface SessionShellProps<D extends PlanCalendarDay> {
  day: D;
  entry: PlanDay;
  position: number;
  className: string;
  children: ReactNode;
}

function PlainDate<D extends PlanCalendarDay>({ className, cellProps, children }: DateShellProps<D>) {
  return (
    <li className={className} {...cellProps}>
      {children}
    </li>
  );
}

function PlainSession<D extends PlanCalendarDay>({ className, children }: SessionShellProps<D>) {
  return <div className={className}>{children}</div>;
}

/** What the own Plan tab adds to a date, through the calendar's slots. */
export interface DateSlots<D extends PlanCalendarDay> {
  variant: CalendarVariant;
  /** « + Séance » is offered; without it, every date not full offers it and a full one shows it disabled. */
  canAdd?: (day: D) => boolean;
  /** « + » opens this instead of the editor (the own tab's day sheet below `lg`). */
  onAddOnDate?: (day: D) => void;
  sessionView?: (day: D, entry: PlanDay, position: number) => SessionView;
  /** Rows under a session: its status, its mark and « Annuler », what a proposal replaces. */
  sessionFooter?: (day: D, entry: PlanDay, position: number) => ReactNode;
  /** Rows after a date's sessions: workouts done outside the plan, the other date of a proposal. */
  dayFooter?: (day: D) => ReactNode;
  dateShell?: ComponentType<DateShellProps<D>>;
  sessionShell?: ComponentType<SessionShellProps<D>>;
}

interface WorkspaceDateCellProps<D extends PlanCalendarDay> extends DateSlots<D> {
  day: D;
  /** The proposal on the date was accepted this session (the coach's workspace, decision W1). */
  accepted: boolean;
  /** « Accepter »; a promise resolves whether the proposal was answered. */
  onAccept: () => void | Promise<boolean>;
  /** Resolves whether the date was put back to the live plan. */
  onRefuse: () => Promise<boolean>;
  refusing: boolean;
  accepting: boolean;
  onEdit: (opening: SessionEditorOpening) => void;
  /** « Retirer mon choix », on the coach's calendar only; resolves whether the call was withdrawn. */
  onWithdrawCall?: (day: PlanDay, position: number) => Promise<boolean>;
  callSaving: boolean;
  /** The date is one of the current week's past dates, folded into one row below `lg`. */
  folded: boolean;
}

/** One date: its number, « Proposé » when a proposal changes it, its sessions, the proposal's two answers and « + Séance ». */
export function WorkspaceDateCell<D extends PlanCalendarDay>({
  day,
  accepted,
  onAccept,
  onRefuse,
  refusing,
  accepting,
  onEdit,
  onWithdrawCall,
  callSaving,
  folded,
  variant,
  canAdd,
  onAddOnDate,
  sessionView,
  sessionFooter,
  dayFooter,
  dateShell,
  sessionShell,
}: WorkspaceDateCellProps<D>) {
  const { t, language } = useTranslation();
  const dateId = useId();
  const headingRef = useRef<HTMLHeadingElement>(null);
  const today = day.timing === 'today';
  const past = day.timing === 'past';
  const full = !canAddSession(day.entries);
  const offersAdd = canAdd === undefined ? true : canAdd(day);
  const rowDate = formatCivilDate(day.date, language, ROW_DATE);
  // Where the proposal stands, said by the date's heading: heading by heading
  // a screen reader hears which dates are proposed, and each answer below is
  // described by it.
  const proposal = day.proposed ? t(accepted ? PLAN_WORKSPACE_KEYS.accepted : PLAN_WORKSPACE_KEYS.proposed) : null;

  // An answer takes away the button it was given with — « Accepter » once
  // pressed, both once the date is put back — so focus moves to the date's
  // heading, which says where the proposal stands now, instead of falling to
  // the start of the page.
  const acceptedHere = useRef(false);
  useEffect(() => {
    if (!accepted || !acceptedHere.current) return;
    acceptedHere.current = false;
    headingRef.current?.focus();
  }, [accepted]);
  const accept = () => {
    if (accepting) return;
    const answered = onAccept();
    if (answered instanceof Promise) {
      void answered.then((done) => {
        if (done) headingRef.current?.focus();
      });
    } else {
      acceptedHere.current = true;
    }
  };
  const refuse = () => {
    if (refusing) return;
    void onRefuse().then((refused) => {
      if (refused) headingRef.current?.focus();
    });
  };

  // « Retirer mon choix » goes with the call it withdraws, so focus moves to
  // the session it sat under, whose description no longer names the call,
  // instead of falling to the start of the page.
  const sessionButtons = useRef(new Map<number, HTMLButtonElement>());
  const withdrawCall = (entry: PlanDay, position: number) => {
    if (callSaving || onWithdrawCall === undefined) return;
    void onWithdrawCall(entry, position).then((withdrawn) => {
      if (withdrawn) sessionButtons.current.get(position)?.focus();
    });
  };

  const add = () => {
    if (onAddOnDate !== undefined) {
      onAddOnDate(day);
      return;
    }
    onEdit({ day: day.entries[0] ?? newSessionDay(day.date, day.entries), entries: day.entries, mode: 'add' });
  };

  const DateShell = dateShell ?? PlainDate;
  const SessionShell = sessionShell ?? PlainSession;

  return (
    <DateShell
      day={day}
      cellProps={{
        'aria-current': today ? 'date' : undefined,
        'data-testid': `workspace-date-${day.date}`,
        'data-proposed': day.proposed ? 'true' : undefined,
      }}
      className={clsx(
        'min-w-0 flex-col gap-1.5 rounded-lg p-2 lg:flex lg:min-h-[176px] lg:p-1.5 xl:p-2',
        // A folded past date shows from lg, where every date is a column.
        folded ? 'hidden' : 'flex',
        past ? 'bg-surface' : 'bg-surface-container-lowest',
        day.proposed
          ? 'border-[1.5px] border-dashed border-primary'
          : today
            ? 'border-[1.5px] border-primary'
            : 'border ghost-border',
      )}
    >
      {/* In a narrow column « Proposé » wraps under the date rather than past the cell's edge. */}
      <div className="flex flex-wrap items-center justify-between gap-x-1.5 gap-y-1">
        <h3
          id={dateId}
          ref={headingRef}
          tabIndex={-1}
          className={clsx(
            'm-0 rounded-sm font-mono text-sm focus-ring-visible',
            today ? 'font-semibold text-primary' : past ? 'text-outline' : 'text-on-surface-variant',
          )}
        >
          <span aria-hidden="true" className="lg:hidden">
            {rowDate}
          </span>
          <span aria-hidden="true" className="hidden lg:inline">
            {formatCivilDate(day.date, language, { day: 'numeric' })}
          </span>
          <span className="sr-only">
            {formatCivilDate(day.date, language, LONG_DATE)}
            {proposal !== null && `, ${proposal}`}
          </span>
        </h3>
        {/* The heading says the same to a screen reader. */}
        {day.proposed &&
          (accepted ? (
            <span
              aria-hidden="true"
              className={`${BADGE_TONE.neutral.tone} inline-flex max-w-full items-center gap-1 rounded-full px-1.5 text-xs font-semibold`}
              data-testid="workspace-date-accepted"
            >
              <Check className="h-3 w-3 shrink-0" aria-hidden="true" />
              <span className="truncate">{t(PLAN_WORKSPACE_KEYS.accepted)}</span>
            </span>
          ) : (
            <span aria-hidden="true" className="max-w-full text-xs font-semibold text-on-surface-variant">
              <PlanStatus tone="proposed" word={t(PLAN_WORKSPACE_KEYS.proposed)} testId="workspace-date-proposed" />
            </span>
          ))}
      </div>
      {day.entries.map((entry, position) => (
        <SessionShell
          key={`${entry.date}-${position}`}
          day={day}
          entry={entry}
          position={position}
          className="flex min-w-0 flex-col"
        >
          <WorkspaceSessionBlock
            day={entry}
            position={position}
            entries={day.entries}
            past={past}
            titleId={`${dateId}-session-${position}`}
            buttonRef={(node) => {
              if (node === null) sessionButtons.current.delete(position);
              else sessionButtons.current.set(position, node);
            }}
            onEdit={onEdit}
            variant={variant}
            view={sessionView?.(day, entry, position)}
          />
          {/* A session kept as the coach's call can be given back to the
              evidence here, where the call shows: inside the workspace the
              plan card that also offers it is one line. */}
          {onWithdrawCall !== undefined && entry.coach_call === true && !entry.rest && (
            <button
              type="button"
              // Held back while a call is saved, never disabled: a disabled
              // button drops the focus it holds.
              aria-disabled={callSaving || undefined}
              aria-describedby={`${dateId}-session-${position}`}
              onClick={() => withdrawCall(entry, position)}
              data-testid={`workspace-call-undo-${entry.date}-${position}`}
              className="min-h-8 self-start rounded px-1.5 text-left text-xs font-medium text-primary transition-colors hover:text-primary-hover aria-disabled:cursor-not-allowed aria-disabled:opacity-50 focus-ring touch-target lg:px-1 xl:px-1.5"
            >
              {t(COACH_CALL_KEYS.undo)}
            </button>
          )}
          {sessionFooter?.(day, entry, position)}
        </SessionShell>
      ))}
      {dayFooter?.(day)}
      {day.proposed && (
        <div className="flex min-w-0 flex-wrap items-center gap-x-3 text-xs font-semibold">
          {!accepted && (
            <button
              type="button"
              aria-describedby={dateId}
              aria-disabled={accepting || undefined}
              aria-busy={accepting}
              onClick={accept}
              data-testid={`workspace-accept-${day.date}`}
              className="min-h-8 max-w-full truncate rounded text-primary transition-colors hover:text-primary-hover aria-disabled:cursor-not-allowed aria-disabled:opacity-50 focus-ring touch-target"
            >
              {t(PLAN_WORKSPACE_KEYS.accept)}
            </button>
          )}
          {/* Held back while the date is put back, but never disabled: a
              disabled button drops the focus it holds, and a refusal that
              fails leaves the reader where they were. */}
          <button
            type="button"
            aria-describedby={dateId}
            aria-disabled={refusing || undefined}
            aria-busy={refusing}
            onClick={refuse}
            data-testid={`workspace-refuse-${day.date}`}
            className="min-h-8 max-w-full truncate rounded text-on-surface-variant transition-colors hover:text-on-surface aria-disabled:cursor-not-allowed aria-disabled:opacity-50 focus-ring touch-target"
          >
            {t(PLAN_WORKSPACE_KEYS.refuse)}
          </button>
        </div>
      )}
      {offersAdd && (
        <button
          type="button"
          aria-haspopup="dialog"
          aria-label={t(SESSION_EDITOR_KEYS.addTitle, { date: rowDate })}
          disabled={full}
          title={full ? t(SESSION_EDITOR_KEYS.dateFull, { date: rowDate, max: MAX_SESSIONS_PER_DATE }) : undefined}
          onClick={add}
          data-testid={`workspace-add-${day.date}`}
          className="mt-auto flex h-8 max-w-full items-center justify-center gap-1 self-start overflow-hidden rounded-md border border-dashed px-3 lg:self-stretch lg:px-0 border-primary/45 text-xs font-semibold text-primary transition-colors hover:bg-primary-container/40 disabled:cursor-not-allowed disabled:opacity-50 focus-ring touch-target"
        >
          <Plus className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span className="truncate">{t(PLAN_WORKSPACE_KEYS.addShort)}</span>
        </button>
      )}
    </DateShell>
  );
}
