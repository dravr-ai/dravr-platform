// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The agent's tab of the Plan panel — what it proposes unasked, to accept or refuse, over the athlete's own plan thread
// ABOUTME: The thread is the chat surface's own, its plan cards one line each; a change asked for applies at once, its undo is the calendar's (carnet#1843)

import { useMemo, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import { formatList } from '@pierre/chat-utils';
import type { OwnPlanResponse } from '@pierre/shared-types';
import { PLAN_SELF_KEYS, PLAN_WORKSPACE_KEYS, ROW_DATE, formatCivilDate, wasLine } from '@pierre/ui-logic';
import { useAcceptOwnProposal, useOwnPlanThread, useRefuseOwnProposal } from '../../hooks/useOwnPlan';
import EmbeddedChat from '../chat/EmbeddedChat';
import type { PendingComposerAction, WorkspacePlanSurface } from '../chat/types';
import { Button, EmptyState, useSuccessToast } from '../ui';
import { PlanStatus } from './PlanStatus';
import type { OwnCalendarWeek } from './types';
import { useWriteRefused } from './useWriteRefused';

interface DravrTabProps {
  plan: OwnPlanResponse | null;
  weeks: readonly OwnCalendarWeek[];
  agentName: string;
  onShowCalendar: () => void;
  composerAction: PendingComposerAction | null;
  onComposerActionConsumed: () => void;
}

/** The tab decides which conversation it draws; the thread never switches it from inside. */
function keepThread(): void {
  // Nothing to do: the plan thread is the only conversation this tab draws.
}

/**
 * One proposal group — a date, or the two dates of a session the agent
 * moves — with what it puts there and what it replaces, and « Accepter » /
 * « Refuser », which answer the whole group.
 */
function ProposalRow({
  dates,
  weeks,
  answering,
  onAnswer,
}: {
  dates: readonly string[];
  weeks: readonly OwnCalendarWeek[];
  answering: 'accept' | 'refuse' | null;
  onAnswer: (answer: 'accept' | 'refuse') => void;
}) {
  const { t, language } = useTranslation();
  const first = dates[0];
  const days = weeks.flatMap((week) => week.days).filter((day) => dates.includes(day.date));
  const sessions = days.flatMap((day) =>
    day.entries.map((entry, at) => {
      const name = entry.rest ? t('chat.restDay') : entry.workout;
      const was = day.was[at];
      return was ? `${name} (${wasLine(was, t)})` : name;
    }),
  );
  const named = formatList(
    dates.map((date) => formatCivilDate(date, language, ROW_DATE)),
    language,
  );
  return (
    <li className="py-2" data-testid={`plan-proposal-${first}`}>
      <PlanStatus
        tone="proposed"
        word={t(PLAN_SELF_KEYS.dravr.proposedOn, { dates: named })}
        className="text-sm font-medium text-on-surface"
      />
      {sessions.length > 0 && <p className="m-0 mt-0.5 pl-3.5 text-xs text-on-surface-variant">{sessions.join(' · ')}</p>}
      <div className="mt-1.5 flex flex-wrap items-center gap-2 pl-3.5">
        <Button
          variant="outline"
          size="sm"
          loading={answering === 'accept'}
          disabled={answering !== null}
          onClick={() => onAnswer('accept')}
          data-testid={`plan-proposal-accept-${first}`}
        >
          {t(PLAN_WORKSPACE_KEYS.accept)}
        </Button>
        <Button
          variant="tertiary"
          size="sm"
          loading={answering === 'refuse'}
          disabled={answering !== null}
          onClick={() => onAnswer('refuse')}
          data-testid={`plan-proposal-refuse-${first}`}
        >
          {t(PLAN_WORKSPACE_KEYS.refuse)}
        </Button>
      </div>
    </li>
  );
}

/**
 * The agent's tab: the proposals strip — each change it made unasked, open
 * until the athlete accepts or refuses it — then the athlete's own plan
 * thread. A composer action handed by the page (« Demander à … de bâtir un
 * plan », « Ajouter une course ») waits for the thread, so it never opens a
 * conversation of its own.
 */
export function DravrTab({ plan, weeks, agentName, onShowCalendar, composerAction, onComposerActionConsumed }: DravrTabProps) {
  const { t, language } = useTranslation();
  const showSuccess = useSuccessToast();
  const refused = useWriteRefused();
  const thread = useOwnPlanThread(true);
  const accept = useAcceptOwnProposal(language);
  const refuse = useRefuseOwnProposal(language);
  const [answering, setAnswering] = useState<{ date: string; answer: 'accept' | 'refuse' } | null>(null);
  const proposals = plan?.proposals ?? [];
  // Held across renders: every message of the thread takes it.
  const surface = useMemo<WorkspacePlanSurface>(() => ({ kind: 'own', onShowCalendar }), [onShowCalendar]);
  const conversationId = thread.conversation?.id ?? null;

  const answer = async (dates: readonly string[], choice: 'accept' | 'refuse') => {
    const date = dates[0];
    const named = formatList(
      dates.map((day) => formatCivilDate(day, language, ROW_DATE)),
      language,
    );
    setAnswering({ date, answer: choice });
    try {
      await (choice === 'accept' ? accept : refuse).mutateAsync({ date });
      showSuccess(t(choice === 'accept' ? PLAN_SELF_KEYS.accepted : PLAN_SELF_KEYS.refused, { date: named }));
    } catch (error) {
      refused(error, t(choice === 'accept' ? PLAN_SELF_KEYS.acceptFailed : PLAN_WORKSPACE_KEYS.refuseFailed), date);
    } finally {
      setAnswering(null);
    }
  };

  let emptyState: React.ReactNode;
  if (thread.isError) {
    emptyState = (
      <div className="px-4">
        <EmptyState
          action={{ label: t('common.retry'), onClick: thread.retry, 'data-testid': 'plan-dravr-retry' }}
          data-testid="plan-dravr-failed"
        >
          {t(PLAN_SELF_KEYS.dravr.openFailed)}
        </EmptyState>
      </div>
    );
  } else {
    emptyState = (
      <div className="flex flex-1 items-center justify-center py-8" role="status" aria-label={t('common.loading')}>
        <div className="pierre-spinner" />
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="plan-dravr-tab">
      {proposals.length > 0 && (
        <section
          aria-labelledby="plan-proposals-heading"
          className="max-h-[40%] shrink-0 overflow-y-auto border-b ghost-border px-4 pb-1 pt-3"
          data-testid="plan-proposals"
        >
          <h3 id="plan-proposals-heading" className="m-0 text-sm font-semibold text-on-surface">
            {t(PLAN_SELF_KEYS.dravr.proposals, { agent: agentName })}
          </h3>
          <ul className="m-0 list-none p-0">
            {proposals.map((dates) => (
              <ProposalRow
                key={dates.join(',')}
                dates={dates}
                weeks={weeks}
                answering={answering?.date === dates[0] ? answering.answer : null}
                onAnswer={(choice) => void answer(dates, choice)}
              />
            ))}
          </ul>
        </section>
      )}
      <p className="m-0 shrink-0 px-4 pb-1 pt-3 text-xs text-on-surface-variant" data-testid="plan-dravr-intro">
        {t(PLAN_SELF_KEYS.dravr.intro, { agent: agentName })}
      </p>
      <div className="min-h-0 flex-1">
        <EmbeddedChat
          conversationId={conversationId}
          onSelectConversation={keepThread}
          emptyState={emptyState}
          followOnOpen
          planSurface={surface}
          pendingComposerAction={conversationId === null ? null : composerAction}
          onPendingComposerActionConsumed={onComposerActionConsumed}
        />
      </div>
    </div>
  );
}
