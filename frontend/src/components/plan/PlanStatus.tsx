// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Plan tab's one status pattern — an 8px dot in a feedback tone followed by the word that says it (DESIGN.md « Status »)
// ABOUTME: Never a tinted chip, never coloured text; a longer spoken label replaces the word for a screen reader when one is given (carnet#1843)

import { clsx } from 'clsx';

export type PlanStatusTone =
  | 'proposed'
  | 'waiting'
  | 'upToDate'
  | 'done'
  | 'missed'
  | 'planned'
  | 'offPlan'
  | 'added'
  | 'edited';

/**
 * The dot each tone draws. A filled dot is something that happened or waits on
 * the athlete; a ring is a session that has not happened (`planned`) or one done
 * outside the plan (`offPlan`, done but not one of the plan's). Every unsent
 * change — the send's own status, an added or edited session — shares the
 * `warning` dot, so « à envoyer » reads the same everywhere.
 */
const DOT: Record<PlanStatusTone, string> = {
  proposed: 'bg-info',
  waiting: 'bg-warning',
  upToDate: 'bg-success',
  done: 'bg-success',
  missed: 'bg-error',
  planned: 'border-[1.5px] border-outline',
  offPlan: 'border-[1.5px] border-success',
  added: 'bg-warning',
  edited: 'bg-warning',
};

interface PlanStatusProps {
  tone: PlanStatusTone;
  /** The word shown beside the dot: « Proposé », « À jour », « Faite · 82 min ». */
  word: string;
  /** What a screen reader hears instead of the word, when the word alone is too short to stand on its own. */
  label?: string;
  /** Type size and colour come from the context the status sits in; the word never takes the tone's hue. */
  className?: string;
  /**
   * Let the word wrap onto more lines instead of cutting it with an ellipsis —
   * in a narrow place such as a calendar's day cell. The dot stays beside the
   * first line.
   */
  wrap?: boolean;
  testId?: string;
}

export function PlanStatus({ tone, word, label, className, wrap = false, testId }: PlanStatusProps) {
  const wordClass = wrap ? 'min-w-0 whitespace-normal break-words' : 'truncate';
  return (
    <span
      className={clsx('inline-flex min-w-0 gap-1.5', wrap ? 'items-start' : 'items-center', className)}
      data-testid={testId}
      data-tone={tone}
    >
      <span
        aria-hidden="true"
        data-plan-status-dot=""
        className={clsx('h-2 w-2 shrink-0 rounded-full', wrap && 'mt-1', DOT[tone])}
      />
      {label === undefined ? (
        <span className={wordClass}>{word}</span>
      ) : (
        <>
          <span aria-hidden="true" className={wordClass}>
            {word}
          </span>
          <span className="sr-only">{label}</span>
        </>
      )}
    </span>
  );
}
