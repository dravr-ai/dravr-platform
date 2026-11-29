// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Avant d'envoyer sur Intervals.icu » — the dates the send changes, before → after, the check lines, « Remplacer », the send and how it went
// ABOUTME: The review reads the calendar first; « C'est mon choix » saves the call on the day; a failed date is sent again with one « Réessayer » (carnet#1843)

import { useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from '@pierre/i18n';
import type { OwnPlanResponse, PlanDay, SendResponse } from '@pierre/shared-types';
import { countKey, prePublishChecks, type PrePublishItem } from '@pierre/chat-utils';
import {
  PLAN_SELF_KEYS,
  ROW_DATE,
  destinationName,
  formatCivilDate,
  ownSendState,
  replaceEdited,
  reviewRows,
  reviewSendCount,
  sendRefusal,
  sentChanges,
  sessionExpect,
  toggleReplace,
  type SendRefusal,
} from '@pierre/ui-logic';
import { Button, Sheet } from '../ui';
import { useIsMobile } from '../../hooks/useBreakpoint';
import { usePreferredCalendar } from '../../hooks/usePreferredCalendar';
import { useOwnPlanReread, useSendOwnPlan, useSendReview, useSetOwnCall } from '../../hooks/useOwnPlan';
import { PrePublishCheck } from '../coach-home/workspace/PrePublishCheck';
import { InlineAction } from './PlanHeader';
import { SendReviewRows } from './SendReviewRows';
import type { OwnEditorOpening } from './types';
import { useWriteRefused } from './useWriteRefused';

interface SendReviewSheetProps {
  /** The plan read the sheet was opened from: its pending send, its live plan for the check lines. */
  read: OwnPlanResponse;
  /** The name the athlete's agent goes by. */
  agentName: string;
  onClose: () => void;
  /** « Connecter un calendrier »: go to Settings › Connections. */
  onConnect: () => void;
  /** « Revoir » on a check line: the review steps aside and the editor opens on the session. */
  onReview: (opening: OwnEditorOpening) => void;
}

/** Whether the athlete kept `day` as their call, « C'est mon choix ». */
function athleteCalled(day: PlanDay): boolean {
  return day.athlete_call === true;
}

/**
 * The send review. It asks the calendar what the send would change and lists
 * it date by date; a date the athlete changed on the calendar is left alone
 * unless « Remplacer » is on, and N counts only what goes. The sessions that
 * rest on convention or sit outside their evidence are asked about first,
 * « C'est mon choix » saving the athlete's call on the day. After the send
 * it says what the calendar received, which edited dates were left as they
 * were, and which dates did not go, with one « Réessayer » for what still
 * waits. A calendar still to choose, none to send to, a coach who writes it
 * or a workspace that turned sending off each get their own line.
 */
export default function SendReviewSheet({ read, agentName, onClose, onConnect, onReview }: SendReviewSheetProps) {
  const { t, language } = useTranslation();
  const isMobile = useIsMobile();
  const readState = ownSendState(read.pending_send);
  const choosingFromRead = readState.kind === 'chooseCalendar';
  const review = useSendReview(!choosingFromRead);
  const send = useSendOwnPlan(language);
  const setCall = useSetOwnCall(language);
  const preferred = usePreferredCalendar('');
  const reread = useOwnPlanReread();
  const refused = useWriteRefused();
  const [replace, setReplace] = useState<ReadonlySet<string>>(() => new Set());
  const [outcome, setOutcome] = useState<SendResponse | null>(null);
  const [sendError, setSendError] = useState<unknown>(null);
  const [chosen, setChosen] = useState<string | null>(null);
  const footer = useRef<HTMLDivElement>(null);
  // A calendar chosen here is being stored: the review waits until it is.
  const sawUpdating = useRef(false);

  const answer = review.data;
  const refusal: SendRefusal | null =
    sendError !== null ? sendRefusal(sendError) : review.isError ? sendRefusal(review.error) : null;
  const calendars = choosingFromRead
    ? readState.calendars
    : refusal?.kind === 'chooseCalendar'
      ? refusal.calendars
      : null;
  const backend = answer?.pending_send.destination ?? read.pending_send.destination;
  const destination = backend === null ? null : destinationName(backend);
  const named = destination ?? t(PLAN_SELF_KEYS.send.choose);

  // A calendar chosen here is stored first; once it is, the plan's pending
  // send names it and the review asks that calendar.
  const refetchReview = review.refetch;
  useEffect(() => {
    if (chosen === null) return;
    if (preferred.isUpdating) {
      sawUpdating.current = true;
      return;
    }
    if (!sawUpdating.current) return;
    sawUpdating.current = false;
    setChosen(null);
    if (preferred.saveFailed) return;
    setSendError(null);
    reread();
    void refetchReview();
  }, [chosen, preferred.isUpdating, preferred.saveFailed, reread, refetchReview]);

  const rows = useMemo(() => (answer === undefined ? [] : reviewRows(answer)), [answer]);
  // The check asks about the pending dates only, and never again about a
  // session the athlete already kept as their call (`coach_call` is a coach's
  // call, which `prePublishChecks` already leaves out).
  const checks = useMemo(() => {
    if (read.live === null || rows.length === 0) return [];
    const pending = new Set(rows.map((row) => row.date));
    return prePublishChecks(read.live, read.today).filter(
      (item) => pending.has(item.day.date) && !athleteCalled(item.day),
    );
  }, [read.live, read.today, rows]);
  const count = answer === undefined ? 0 : reviewSendCount(answer, replace);

  const keep = async (item: PrePublishItem): Promise<boolean> => {
    try {
      await setCall.mutateAsync({
        date: item.day.date,
        position: item.position,
        expect: sessionExpect(item.day),
        on: true,
      });
      return true;
    } catch (error) {
      refused(error, t(PLAN_SELF_KEYS.check.keepFailed), item.day.date);
      return false;
    }
  };

  const sendNow = async () => {
    if (send.isPending) return;
    setSendError(null);
    const overwrite = answer === undefined ? [] : replaceEdited(answer, replace);
    try {
      setOutcome(await send.mutateAsync(overwrite.length > 0 ? { replace_edited: overwrite } : {}));
    } catch (error) {
      setSendError(error);
      if (sendRefusal(error).kind === 'noPlan') reread();
    }
  };

  const rowDate = (date: string) => formatCivilDate(date, language, ROW_DATE);

  let body: React.JSX.Element;
  if (calendars !== null) {
    body = (
      <div className="flex flex-col gap-3 px-4 py-3" data-testid="plan-review-choose">
        <p className="m-0 text-sm text-on-surface">{t(PLAN_SELF_KEYS.send.chooseCalendar, { agent: agentName })}</p>
        <div className="flex flex-wrap gap-2">
          {calendars.map((calendar) => (
            <Button
              key={calendar}
              size="sm"
              variant="secondary"
              disabled={preferred.isUpdating}
              onClick={() => {
                setChosen(calendar);
                preferred.choose(calendar);
              }}
              data-testid={`plan-review-use-${calendar}`}
            >
              {t(PLAN_SELF_KEYS.send.useCalendar, {
                destination: destinationName(calendar),
              })}
            </Button>
          ))}
        </div>
        {preferred.saveFailed && (
          <p role="alert" className="m-0 text-xs text-error">
            {t('settings.preferredCalendarSaveFailed')}
          </p>
        )}
      </div>
    );
  } else if (outcome !== null) {
    const changes = sentChanges(outcome);
    body = (
      <div className="flex flex-col gap-3 px-4 py-3">
        {changes > 0 && (
          <p role="status" className="m-0 text-sm text-on-surface" data-testid="plan-review-sent">
            {t(countKey(changes, language, PLAN_SELF_KEYS.review.sent), {
              destination: named,
              count: changes,
            })}
          </p>
        )}
        {outcome.skipped.length > 0 && (
          <p className="m-0 text-sm text-on-surface-variant" data-testid="plan-review-skipped">
            {t(countKey(outcome.skipped.length, language, PLAN_SELF_KEYS.review.skipped), {
              count: outcome.skipped.length,
              destination: named,
            })}
          </p>
        )}
        {outcome.failed.length > 0 && (
          <div className="flex flex-col gap-2" data-testid="plan-review-failed">
            <p role="alert" className="m-0 text-sm font-medium text-on-surface">
              {t(countKey(outcome.failed.length, language, PLAN_SELF_KEYS.review.failedDates), {
                count: outcome.failed.length,
              })}
            </p>
            <ul className="m-0 flex list-none flex-col gap-1 p-0">
              {outcome.failed.map((failure) => (
                <li
                  key={failure.date}
                  className="flex flex-wrap gap-x-2 text-sm"
                  data-testid={`plan-review-failed-${failure.date}`}
                >
                  <span className="font-mono text-on-surface">{rowDate(failure.date)}</span>
                  <span className="text-on-surface-variant">
                    {t(PLAN_SELF_KEYS.review.reason[failure.reason], {
                      destination: named,
                      agent: agentName,
                    })}
                  </span>
                </li>
              ))}
            </ul>
            <p className="m-0 text-xs text-on-surface-variant">{t(PLAN_SELF_KEYS.review.retryHint)}</p>
          </div>
        )}
      </div>
    );
  } else if (refusal !== null) {
    body = (
      <div className="px-4 py-3" data-testid={`plan-review-refused-${refusal.kind}`}>
        {refusal.kind === 'noCalendar' ? (
          <p className="m-0 text-sm text-on-surface">
            {t(PLAN_SELF_KEYS.send.noProvider)} <InlineAction label={t(PLAN_SELF_KEYS.send.connect)} onClick={onConnect} />
          </p>
        ) : refusal.kind === 'coachManaged' ? (
          <p className="m-0 text-sm text-on-surface" data-testid="plan-send-coach-managed">
            {t(PLAN_SELF_KEYS.send.coachManaged)}
          </p>
        ) : refusal.kind === 'tenantDisabled' ? (
          <p className="m-0 text-sm text-on-surface">{t(PLAN_SELF_KEYS.send.tenantDisabled)}</p>
        ) : refusal.kind === 'refused' ? (
          <p className="m-0 text-sm text-on-surface">{t(PLAN_SELF_KEYS.send.refused, { destination: named })}</p>
        ) : (
          <p className="m-0 text-sm text-on-surface">
            {t(PLAN_SELF_KEYS.review.failed, { destination: named })}{' '}
            <InlineAction
              label={t('common.retry')}
              onClick={() => {
                if (sendError !== null) void sendNow();
                else void review.refetch();
              }}
              testId="plan-review-reload"
            />
          </p>
        )}
      </div>
    );
  } else if (answer === undefined) {
    body = (
      <p role="status" className="m-0 px-4 py-3 text-sm text-on-surface-variant" data-testid="plan-review-loading">
        {t(PLAN_SELF_KEYS.review.loading, { destination: named })}
      </p>
    );
  } else if (rows.length === 0) {
    body = (
      <p className="m-0 px-4 py-3 text-sm text-on-surface-variant" data-testid="plan-review-empty">
        {t(PLAN_SELF_KEYS.review.empty, { destination: named })}
      </p>
    );
  } else {
    body = (
      <div className="flex flex-col gap-4 px-4 py-3">
        <p className="m-0 text-sm text-on-surface-variant">{t(PLAN_SELF_KEYS.review.intro, { destination: named })}</p>
        <PrePublishCheck
          variant="own"
          agentName={agentName}
          items={checks}
          onKeep={keep}
          keeping={setCall.isPending}
          onReview={(item) => onReview({ day: item.day, entries: item.entries, mode: 'edit' })}
          onCleared={() => footer.current?.querySelector('button')?.focus()}
        />
        <SendReviewRows
          rows={rows}
          destination={named}
          replace={replace}
          onToggle={(date) => setReplace((current) => toggleReplace(current, date))}
        />
      </div>
    );
  }

  // The send's button stays at the foot of the sheet: the review's own, or « Réessayer » for dates that did not go.
  const retrying = outcome !== null && outcome.failed.length > 0;
  const offersSend =
    calendars === null && refusal === null && answer !== undefined && rows.length > 0 && outcome === null;

  return (
    <Sheet
      side={isMobile ? 'bottom' : 'right'}
      width="lg"
      title={destination === null ? named : t(PLAN_SELF_KEYS.review.title, { destination })}
      onClose={onClose}
      data-testid="plan-review"
    >
      <div className="flex min-h-full flex-col">
        <div className="flex-1">{body}</div>
        {(offersSend || retrying || outcome !== null) && (
          <div
            ref={footer}
            className="sticky bottom-0 flex flex-wrap items-center justify-end gap-3 border-t ghost-border bg-surface px-4 py-3"
          >
            {offersSend && (
              <Button
                onClick={() => void sendNow()}
                disabled={count === 0 || send.isPending}
                data-testid="plan-review-send"
              >
                {send.isPending
                  ? t(PLAN_SELF_KEYS.review.sending)
                  : t(PLAN_SELF_KEYS.send.button, {
                      destination: named,
                      count,
                    })}
              </Button>
            )}
            {retrying && (
              <Button
                onClick={() => void sendNow()}
                disabled={send.isPending}
                data-testid="plan-review-retry"
              >
                {send.isPending ? t(PLAN_SELF_KEYS.review.sending) : t('common.retry')}
              </Button>
            )}
            {outcome !== null && !retrying && (
              <Button
                variant="secondary"
                onClick={onClose}
                data-testid="plan-review-close"
              >
                {t('common.close')}
              </Button>
            )}
          </div>
        )}
      </div>
    </Sheet>
  );
}
