// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The in-thread card for a turn refused at the monthly replies — own plan, coach's pool or spent extras cap
// ABOUTME: Says when the replies come back and, where the reader can buy more, takes them to the Usage page

import { useId } from 'react';
import { formatDate } from '@pierre/chat-utils';
import { useTranslation } from '@pierre/i18n';
import type { ReplyLimitCardModel } from '@pierre/ui-logic';
import { useBillingSurface } from '../../hooks/useBillingSurface';
import { USAGE_ROUTE } from '../../constants/surfaceLayout';
import { BADGE_TONE } from '../ui';

interface ReplyLimitCardProps {
  card: ReplyLimitCardModel;
  /** Take the card down, as the plain failure line's Dismiss does. */
  onDismiss: () => void;
}

/** The Usage tab, where plans and extra replies are bought. */
function openUsage(): void {
  window.location.hash = `#${USAGE_ROUTE}`;
}

/** The one action the card offers, by its kind; `null` when there is nothing to buy. */
function primaryActionKey(card: ReplyLimitCardModel): string | null {
  switch (card.kind) {
    case 'own':
      return 'billing.limitCard.upgrade';
    case 'extrasCap':
      return 'billing.limitCard.raiseCap';
    case 'pool':
      // The coach's pool: the reader cannot raise it, so nothing is sold here.
      return null;
  }
}

/**
 * Drawn in the agent's voice where the failure line would be. The athlete's
 * own spent allowance offers the plans (and, when their plan sells extra
 * replies they have not turned on, those); a spent extras cap offers to raise
 * it; a coach's pool names the coach's plan and offers nothing. The purchase
 * buttons show only while the Usage page is offered (`useBillingSurface`):
 * with paid plans closed, `#usage` would land on the default tab.
 */
export default function ReplyLimitCard({ card, onDismiss }: ReplyLimitCardProps) {
  const { t, language } = useTranslation();
  const titleId = useId();
  const usage = useBillingSurface();
  const date = formatDate(card.resetsAt, language);

  const headline =
    card.kind === 'pool'
      ? t('humanCoach.billing.poolReached', { date })
      : t('billing.limitCard.title', { limit: card.limit });
  const actionKey = usage.shown ? primaryActionKey(card) : null;
  const offersExtras = usage.shown && card.kind === 'own' && card.extras?.state === 'off';

  return (
    <div
      role="group"
      aria-labelledby={titleId}
      className="w-fit max-w-full rounded-lg border ghost-border px-4 py-3"
      data-testid="reply-limit-card"
      data-kind={card.kind}
    >
      <p id={titleId} className="text-sm font-medium leading-relaxed text-on-surface text-pretty max-w-prose">
        {headline}
      </p>
      {card.kind === 'own' ? (
        <p className="mt-1 text-sm leading-relaxed text-on-surface-variant">
          {t('billing.limitCard.resets', { date })}
        </p>
      ) : null}
      {card.kind === 'extrasCap' ? (
        <p className="mt-1 text-sm leading-relaxed text-on-surface-variant text-pretty max-w-prose">
          {t('billing.limitCard.capReached', { cap: card.extras?.cap ?? 0, date })}
        </p>
      ) : null}
      <p className="mt-1 text-sm leading-relaxed text-on-surface-variant text-pretty max-w-prose">
        {t('billing.limitCard.commands')}
      </p>
      <div className="mt-3 flex flex-wrap items-center gap-4">
        {actionKey !== null ? (
          <button
            type="button"
            onClick={openUsage}
            data-testid="reply-limit-card-action"
            className={`${BADGE_TONE.primary.tone} ${BADGE_TONE.primary.hover} touch-target inline-flex items-center rounded-lg px-3 py-1.5 text-sm font-medium transition-colors focus-ring`}
          >
            {t(actionKey)}
          </button>
        ) : null}
        {offersExtras ? (
          <button
            type="button"
            onClick={openUsage}
            data-testid="reply-limit-card-extras"
            className="touch-target rounded text-sm font-medium text-primary hover:text-primary-hover hover:underline focus-ring"
          >
            {t('billing.limitCard.turnOnExtras')}
          </button>
        ) : null}
        <button
          type="button"
          onClick={onDismiss}
          className="touch-target rounded text-sm font-medium text-on-surface-variant hover:text-on-surface hover:underline focus-ring"
        >
          {t('chat.dismiss')}
        </button>
      </div>
    </div>
  );
}
