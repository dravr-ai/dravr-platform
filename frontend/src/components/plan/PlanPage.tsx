// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own Plan tab — the header, the two-week calendar, the side panel and the send
// ABOUTME: Dashboard lazy-loads it with the Plan tab's strings; every piece below meets on plan/types.ts (carnet#1843)

import { lazy, Suspense, useCallback, useId, useMemo, useRef, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { addCivilDays, mondayOf, type OwnPlanResponse } from '@pierre/shared-types';
import {
  PLAN_SELF_KEYS,
  PLAN_WORKSPACE_KEYS,
  ROW_DATE,
  formatCivilDate,
  habitsFrom,
  ownDateChoices,
  ownPlanCalendarWeeks,
  ownSendState,
} from '@pierre/ui-logic';
import { EmptyState, useToast } from '../ui';
import { useIsDesktop } from '../../hooks/useBreakpoint';
import { useComposerFocused } from '../../hooks/useComposerFocused';
import { useHomeCalendar } from '../../hooks/useHomeCalendar';
import { usePhysiology } from '../../hooks/usePhysiology';
import { useAddOwnSession, useMoveOwnSession, useOwnPlan } from '../../hooks/useOwnPlan';
import { CONNECTIONS_ROUTE } from '../../constants/surfaceLayout';
import type { PendingComposerAction } from '../chat/types';
import { SeasonBand } from '../coach-home/workspace/SeasonBand';
import DaySessionSheet from './DaySessionSheet';
import PlanPanel, { PlanPanelOpeners } from './PlanPanel';
import { PlanCalendar, type BusySession } from './PlanCalendarSlots';
import { PlanDragProvider } from './planDrag';
import { PlanHeader, PlanIntro } from './PlanHeader';
import { PlanSendControl } from './PlanSendControl';
import type { OwnEditorOpening, PlanDragPayload, PlanPageProps, PlanPanelProps, PlanPanelTab } from './types';
import { useMovedToast } from './useMovedToast';
import { useWriteRefused } from './useWriteRefused';

// The editor and the send review load when first opened, never with the page.
const SessionEditorSheet = lazy(() => import('../chat/SessionEditorSheet'));
const SendReviewSheet = lazy(() => import('./SendReviewSheet'));

/** How many days before this Monday the calendar read reaches: the four weeks the athlete's habits are read from. */
const HABIT_DAYS = 28;

/** The last day of next week, counted from this Monday: the calendar's fortnight ends there. */
const FORTNIGHT_LAST_DAY = 13;

/**
 * The Plan tab once the plan is read: the athlete's workouts over the same
 * days (for done and missed, workouts outside the plan and their habits),
 * their anchors (for « Idées » and the first visit), and every sheet the
 * page opens.
 */
function PlanLoaded({ read, onNavigate }: { read: OwnPlanResponse; onNavigate: (route: string) => void }) {
  const { t, language } = useTranslation();
  const isDesktop = useIsDesktop();
  const composing = useComposerFocused();
  const { addToast } = useToast();
  const refused = useWriteRefused();
  const movedToast = useMovedToast();
  const move = useMoveOwnSession(language);
  const add = useAddOwnSession(language);
  const calendarHeadingId = useId();

  const thisMonday = mondayOf(read.today);
  const calendarRead = useHomeCalendar(
    addCivilDays(thisMonday, -HABIT_DAYS),
    addCivilDays(thisMonday, FORTNIGHT_LAST_DAY),
  );
  // A placeholder is an earlier span's answer: its days are not these.
  const calendar = calendarRead.isPlaceholderData ? undefined : calendarRead.data;
  const physiology = usePhysiology();
  const weeks = useMemo(() => ownPlanCalendarWeeks(read, calendar), [read, calendar]);
  const habits = useMemo(() => habitsFrom(calendar, read.today), [calendar, read.today]);
  const agentName = t('shell.brandName');

  const [editing, setEditing] = useState<OwnEditorOpening | null>(null);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [panelTab, setPanelTab] = useState<PlanPanelTab>('ideas');
  const [panelOpen, setPanelOpen] = useState(false);
  const [daySheetDate, setDaySheetDate] = useState<string | null>(null);
  const [composerAction, setComposerAction] = useState<PendingComposerAction | null>(null);
  const [moving, setMoving] = useState<BusySession | null>(null);

  const rowDate = (date: string) => formatCivilDate(date, language, ROW_DATE);

  // The plan as the header names it, and which empty state the page opens on.
  const plan = read.live ?? read.draft;
  const hasPlan = plan !== null;
  const known = calendar !== undefined && (physiology.data !== undefined || physiology.isError);
  const hasAnchors = physiology.data?.sports.some((sport) => sport.anchors.length > 0) ?? false;
  const hasHistory = (calendar?.activities.length ?? 0) > 0;
  const intro = hasPlan || !known ? null : hasAnchors || hasHistory ? 'empty' : 'firstVisit';
  // The send speaks once there is a plan or something waiting; a first visit has neither.
  const showsSend = hasPlan || read.pending_send.entries.length > 0;
  const sendState = ownSendState(read.pending_send);
  const unsent = sendState.kind === 'waiting' || sendState.kind === 'chooseCalendar';

  // « Voir sur le calendrier » from the agent's thread: the sheet steps aside
  // below lg, and the calendar comes into view and takes focus.
  const calendarRef = useRef<HTMLElement>(null);
  const showCalendar = useCallback(() => {
    setPanelOpen(false);
    const section = calendarRef.current;
    if (section === null) return;
    section.scrollIntoView?.({ block: 'start' });
    section.focus({ preventScroll: true });
  }, []);

  const openTab = (tab: PlanPanelTab) => {
    setPanelTab(tab);
    setPanelOpen(true);
  };

  /** Hand the agent a message in the Dravr tab's composer: drafted for the athlete to finish, or sent. */
  const askAgent = (action: PendingComposerAction) => {
    setComposerAction(action);
    openTab('dravr');
  };

  // A past session opens to be read; every other one to be edited.
  const openEditor = (opening: OwnEditorOpening) => {
    setDaySheetDate(null);
    setEditing({
      ...opening,
      readOnly: opening.readOnly === true || opening.day.date < read.today,
    });
  };

  // At lg a session dropped on another date moves there, with « Annuler » on
  // its toast; an idea dropped on a date is added to it.
  const onDrop = (payload: PlanDragPayload, toDate: string) => {
    if (payload.kind === 'idea') {
      add
        .mutateAsync({ date: toDate, session: { build: payload.build }, origin: 'idea_dropped' })
        .then(() =>
          addToast({
            type: 'success',
            title: t(PLAN_SELF_KEYS.ideas.added, {
              session: payload.title,
              date: rowDate(toDate),
            }),
          }),
        )
        .catch((error: unknown) => refused(error, t(PLAN_SELF_KEYS.ideas.addFailed), toDate));
      return;
    }
    if (toDate === payload.date) return;
    setMoving({ date: payload.date, position: payload.position });
    move
      .mutateAsync({
        date: payload.date,
        position: payload.position,
        expect: payload.expect,
        toDate,
        origin: 'drag',
      })
      .then((answer) => movedToast(answer, { from: payload.date, expect: payload.expect, title: payload.title }, toDate))
      .catch((error: unknown) => refused(error, t(PLAN_SELF_KEYS.moveFailed), toDate))
      .finally(() => setMoving(null));
  };

  const panelProps: PlanPanelProps = {
    tab: panelTab,
    onTab: setPanelTab,
    plan: read,
    weeks,
    habits,
    anchors: physiology.data,
    agentName,
    onOpenEditor: openEditor,
    onShowCalendar: showCalendar,
    composerAction,
    onComposerActionConsumed: () => setComposerAction(null),
  };

  const sendControl = (variant: 'header' | 'bar') => (
    <PlanSendControl
      variant={variant}
      pending={read.pending_send}
      onSend={() => setReviewOpen(true)}
      onConnect={() => onNavigate(CONNECTIONS_ROUTE)}
    />
  );

  return (
    <PlanDragProvider enabled={isDesktop} onDrop={onDrop}>
      <div className="flex h-full min-h-0 flex-col bg-surface" data-testid="plan-page">
        <PlanHeader
          line={{
            goal: plan?.goal_race ?? null,
            started: read.live !== null,
            onAddRace: () => askAgent({ kind: 'draft', text: t(PLAN_SELF_KEYS.addRaceDraft) }),
          }}
          send={isDesktop && showsSend ? sendControl('header') : null}
        />
        {!isDesktop && <PlanPanelOpeners agentName={agentName} plan={read} onOpen={openTab} />}
        <div className="flex min-h-0 flex-1">
          <section
            ref={calendarRef}
            tabIndex={-1}
            aria-labelledby={calendarHeadingId}
            // `relative`: the dates' screen-reader-only labels are positioned,
            // and without a containing block here they resolve past the
            // scroller and stretch the page to the calendar's full height.
            className="relative min-w-0 flex-1 overflow-y-auto px-4 py-4 focus:outline-none lg:px-6"
            data-testid="plan-calendar-section"
          >
            <h2 id={calendarHeadingId} className="sr-only">
              {t(PLAN_WORKSPACE_KEYS.calendar)}
            </h2>
            <div className="flex flex-col gap-5">
              {intro !== null && (
                <PlanIntro
                  kind={intro}
                  agentName={agentName}
                  onBuild={() =>
                    askAgent({
                      kind: 'send',
                      text: t(PLAN_SELF_KEYS.buildWithDravrMessage),
                    })
                  }
                />
              )}
              {plan?.goal_race && <SeasonBand plan={plan} />}
              <PlanCalendar
                weeks={weeks}
                unsent={unsent}
                onEdit={openEditor}
                onAddOnDate={isDesktop ? undefined : (day) => setDaySheetDate(day.date)}
                moving={moving}
              />
            </div>
          </section>
          {isDesktop && <PlanPanel {...panelProps} />}
        </div>
        {/* Below lg the send is a bar at the foot of the page, within thumb
              reach; it steps aside while the composer has the keyboard. */}
        {!isDesktop && showsSend && !composing && sendControl('bar')}
      </div>

      {!isDesktop && panelOpen && <PlanPanel {...panelProps} sheet={{ onClose: () => setPanelOpen(false) }} />}

      {daySheetDate !== null && (
        <DaySessionSheet
          date={daySheetDate}
          weeks={weeks}
          habits={habits}
          onOpenEditor={openEditor}
          onClose={() => setDaySheetDate(null)}
        />
      )}

      {editing !== null && (
        <Suspense fallback={null}>
          <SessionEditorSheet
            own
            opening={editing}
            dates={ownDateChoices(weeks, editing.mode === 'edit' ? editing.day.date : undefined)}
            onClose={() => setEditing(null)}
          />
        </Suspense>
      )}

      {reviewOpen && (
        <Suspense fallback={null}>
          <SendReviewSheet
            read={read}
            agentName={agentName}
            onClose={() => setReviewOpen(false)}
            onConnect={() => onNavigate(CONNECTIONS_ROUTE)}
            onReview={(opening) => {
              setReviewOpen(false);
              openEditor(opening);
            }}
          />
        </Suspense>
      )}
    </PlanDragProvider>
  );
}

/**
 * The athlete's own Plan tab. The plan is read first, in the reader's
 * language; while it is, the page holds a spinner under its title, and a
 * read that failed says so with a retry. Once read, the page is the header,
 * the fortnight and the panel beside it from `lg` — below it the panel is a
 * sheet opened from a row of its tabs, and the send a bar at the foot.
 */
export default function PlanPage({ onNavigate }: PlanPageProps) {
  const { t, language } = useTranslation();
  const plan = useOwnPlan(language);

  if (plan.data !== undefined) return <PlanLoaded read={plan.data} onNavigate={onNavigate} />;

  return (
    <div className="flex h-full min-h-0 flex-col bg-surface" data-testid="plan-page">
      <PlanHeader line={null} send={null} />
      <div className="px-4 py-4 lg:px-6">
        {plan.isError ? (
          <EmptyState
            action={{
              label: t('common.retry'),
              onClick: () => void plan.refetch(),
              'data-testid': 'plan-retry',
            }}
            data-testid="plan-load-failed"
          >
            {t(PLAN_SELF_KEYS.loadFailed)}
          </EmptyState>
        ) : (
          <div
            className="flex justify-center py-12"
            role="status"
            aria-label={t('common.loading')}
            data-testid="plan-loading"
          >
            <div className="pierre-spinner" />
          </div>
        )}
      </div>
    </div>
  );
}
