// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The top of the athlete's own Plan tab — « Mon plan », the goal race or the line asking for one, the send control from lg — and the line an empty plan opens on
// ABOUTME: No route sets the goal race, so « Ajouter une course » hands the ask to the agent; an empty plan offers to have the agent build one (carnet#1843)

import type { ReactNode } from 'react';
import { useTranslation } from '@pierre/i18n';
import type { PlanGoalRace } from '@pierre/shared-types';
import { PLAN_SELF_KEYS, formatCivilDate } from '@pierre/ui-logic';

/** The goal race's date with its year: « 30 avr. 2027 ». */
const RACE_DATE: Intl.DateTimeFormatOptions = {
  day: 'numeric',
  month: 'short',
  year: 'numeric',
};

/** An inline ink action after a sentence, at the 44px floor below `lg`: the Plan tab's one link-like button. */
export function InlineAction({ label, onClick, testId }: { label: string; onClick: () => void; testId?: string }) {
  return (
    <button
      type="button"
      onClick={onClick}
      data-testid={testId}
      className="rounded font-medium text-primary transition-colors hover:text-primary-hover focus-ring touch-target"
    >
      {label}
    </button>
  );
}

/** What the line under the title says, once the plan is read. */
export interface PlanGoalLine {
  /** The plan's goal race, when it names one. */
  goal: PlanGoalRace | null;
  /** The athlete has a live plan — sessions they added started one — so a missing race reads as the plan's start, not as no plan. */
  started: boolean;
  /** « Ajouter une course »: ask the agent, in the Dravr tab's composer. */
  onAddRace: () => void;
}

interface PlanHeaderProps {
  /** The line under the title; none while the plan is read. */
  line: PlanGoalLine | null;
  /** The send control, from `lg`; below it the send sits in a bar at the foot of the page. */
  send: ReactNode;
}

/** The goal race and its date, or the line asking for one with « Ajouter une course ». */
function GoalLine({ goal, started, onAddRace }: PlanGoalLine) {
  const { t, language } = useTranslation();
  if (goal !== null) {
    return (
      <p className="m-0 min-w-0 text-xs text-on-surface-variant" data-testid="plan-goal">
        {t('plan.card.goalRace')} <span className="font-medium text-on-surface">{goal.name}</span>
        {' · '}
        <span className="font-mono">{formatCivilDate(goal.date, language, RACE_DATE)}</span>
      </p>
    );
  }
  return (
    <p className="m-0 min-w-0 text-xs text-on-surface-variant" data-testid={started ? 'plan-start-line' : 'plan-goal'}>
      {t(started ? PLAN_SELF_KEYS.planStart : PLAN_SELF_KEYS.noGoal)}
      {' · '}
      <InlineAction label={t(PLAN_SELF_KEYS.addRace)} onClick={onAddRace} testId="plan-add-race" />
    </p>
  );
}

/**
 * « Mon plan » and one line under it: the goal race and its date, or,
 * with none, « Pas encore d'objectif » — « Ces séances commencent ton plan »
 * once sessions the athlete added started one — each with « Ajouter une
 * course ». The send control sits on the right from `lg`.
 */
export function PlanHeader({ line, send }: PlanHeaderProps) {
  const { t } = useTranslation();
  return (
    <header className="flex min-h-[52px] shrink-0 flex-wrap items-center gap-x-4 gap-y-1 border-b ghost-border px-4 py-2 lg:px-6">
      <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-3 gap-y-0.5">
        <h1 className="m-0 shrink-0 font-display text-xl font-semibold tracking-tight text-on-surface">
          {t(PLAN_SELF_KEYS.title)}
        </h1>
        {line !== null && <GoalLine {...line} />}
      </div>
      {send}
    </header>
  );
}

interface PlanIntroProps {
  /**
   * `firstVisit`: no plan, no anchors and no recorded workouts — the ideas
   * are written in zones and RPE. `empty`: no plan, but recorded workouts,
   * which stay on the calendar as « Faite, hors plan ».
   */
  kind: 'firstVisit' | 'empty';
  /** The name the athlete's agent goes by. */
  agentName: string;
  /** « Demander à {agent} de bâtir un plan ». */
  onBuild: () => void;
}

/** The one sentence an empty plan opens on, with its one action: have the agent build a plan. */
export function PlanIntro({ kind, agentName, onBuild }: PlanIntroProps) {
  const { t } = useTranslation();
  return (
    <p
      className="m-0 text-sm text-on-surface-variant"
      data-testid={kind === 'firstVisit' ? 'plan-first-visit' : 'plan-empty-intro'}
    >
      {t(kind === 'firstVisit' ? PLAN_SELF_KEYS.firstVisit : PLAN_SELF_KEYS.emptyIntro)}{' '}
      <InlineAction
        label={t(PLAN_SELF_KEYS.buildWithDravr, { agent: agentName })}
        onClick={onBuild}
        testId="plan-build-with-dravr"
      />
    </p>
  );
}
