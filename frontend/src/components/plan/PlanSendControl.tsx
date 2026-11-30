// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Where « Envoyer » stands on the athlete's own plan — « Intervals.icu attend 3 changements » and the button naming the calendar, or « À jour »
// ABOUTME: In the header from lg, a bar at the foot of the page below it; no button with no calendar, nothing to send, or a coach who writes the calendar (carnet#1843)

import { clsx } from 'clsx';
import { useTranslation } from '@pierre/i18n';
import type { PendingSend } from '@pierre/shared-types';
import { PLAN_SELF_KEYS, ownSendState, sendStatusWords } from '@pierre/ui-logic';
import { Button } from '../ui';
import { InlineAction } from './PlanHeader';
import { PlanStatus } from './PlanStatus';

interface PlanSendControlProps {
  /** The read's pending send. */
  pending: PendingSend;
  /** In the page's header (`lg`), or the bar at the foot of the page column below it. */
  variant: 'header' | 'bar';
  /** « Envoyer » or « Choisir un calendrier »: open the send review. */
  onSend: () => void;
  /** « Connecter un calendrier »: go to Settings › Connections. */
  onConnect: () => void;
}

/**
 * The send's status and its one button. The status is a dot and its word —
 * the calendar waiting on N dates, or up to date; the button names the
 * calendar (« Envoyer sur Intervals.icu (3) », « Envoyer (3) » in the bar)
 * and is offered only while something waits for a calendar Dravr may write.
 * With no calendar that takes workouts, or one the athlete's coach writes,
 * one line says so instead.
 */
export function PlanSendControl({ pending, variant, onSend, onConnect }: PlanSendControlProps) {
  const { t, language } = useTranslation();
  const state = ownSendState(pending);
  const words = sendStatusWords(state, t, language);
  const bar = variant === 'bar';

  let content: React.JSX.Element;
  switch (state.kind) {
    case 'waiting':
    case 'upToDate':
      content = (
        <>
          {words !== null && (
            <PlanStatus
              tone={state.kind === 'waiting' ? 'waiting' : 'upToDate'}
              word={words.word}
              label={words.label === words.word ? undefined : words.label}
              className="min-w-0 text-xs text-on-surface-variant"
              testId="plan-send-status"
            />
          )}
          {state.kind === 'waiting' && (
            <Button size="sm" onClick={onSend} className={clsx('shrink-0', bar && 'min-h-11')} data-testid="plan-send">
              {bar
                ? t(PLAN_SELF_KEYS.send.buttonShort, { count: state.count })
                : t(PLAN_SELF_KEYS.send.button, {
                    destination: state.destination,
                    count: state.count,
                  })}
            </Button>
          )}
        </>
      );
      break;
    case 'chooseCalendar':
      content = (
        <Button
          size="sm"
          variant="secondary"
          onClick={onSend}
          className={clsx('shrink-0', bar && 'min-h-11')}
          data-testid="plan-send-choose"
        >
          {t(PLAN_SELF_KEYS.send.choose)}
        </Button>
      );
      break;
    case 'noProvider':
      content = (
        <p className="m-0 min-w-0 text-xs text-on-surface-variant" data-testid="plan-send-no-provider">
          {t(PLAN_SELF_KEYS.send.noProvider)} <InlineAction label={t(PLAN_SELF_KEYS.send.connect)} onClick={onConnect} />
        </p>
      );
      break;
    case 'coachManaged':
      content = (
        <p className="m-0 min-w-0 text-xs text-on-surface-variant" data-testid="plan-send-coach-managed">
          {t(PLAN_SELF_KEYS.send.coachManaged)}
        </p>
      );
      break;
  }

  return (
    <div
      className={clsx(
        'flex min-w-0 items-center gap-3',
        bar
          ? 'min-h-[56px] shrink-0 justify-between border-t ghost-border bg-surface px-4 py-1.5'
          : 'max-w-full flex-wrap justify-end',
      )}
      data-testid={bar ? 'plan-send-bar' : 'plan-send-header'}
    >
      {content}
    </div>
  );
}
