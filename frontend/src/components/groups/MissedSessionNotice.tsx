// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Group info's one-time card telling a member sharing with a human coach that the coach is told of the planned sessions they missed
// ABOUTME: Its two answers are the missed-session check's own writes — keep on or turn off — and the server stamps either, which clears the card

import { useId } from 'react';
import { MISSED_SESSION_NOTICE_KEYS } from '@pierre/shared-constants';
import { useTranslation } from '@pierre/i18n';
import { Button, ALERT_TONE } from '../ui';

interface MissedSessionNoticeProps {
  /** The group's coach as the server names them. */
  coach: string;
  /** A coach-consents write is on its way, so neither answer can be given again. */
  disabled: boolean;
  /** The member's answer: keep the missed-session check on (`true`) or turn it off (`false`). */
  onAnswer: (keepOn: boolean) => void;
}

/**
 * Told once to a member sharing with a human coach who has not answered it
 * yet (`missed_session_notice_due`, carnet#1792): the coach is told when
 * their planned sessions go unmatched, which is on by default, and a member
 * who shared before the check existed was never told. The two answers carry
 * the same weight. "Keep on" answers `missed_session_check: true`, "Turn off"
 * answers `false`; the server stamps either, and its reply clears the card.
 */
export default function MissedSessionNotice({ coach, disabled, onAnswer }: MissedSessionNoticeProps) {
  const { t } = useTranslation();
  const titleId = useId();
  return (
    <div
      role="note"
      aria-labelledby={titleId}
      className={`${ALERT_TONE.info.tone} space-y-2 rounded-lg border p-3`}
      data-testid="missed-session-notice"
    >
      <p id={titleId} className="text-sm font-medium">
        {t(MISSED_SESSION_NOTICE_KEYS.title)}
      </p>
      <p className="text-sm">{t(MISSED_SESSION_NOTICE_KEYS.body, { coach })}</p>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          variant="tertiary"
          size="sm"
          disabled={disabled}
          onClick={() => onAnswer(true)}
          data-testid="missed-session-notice-keep-on"
        >
          {t(MISSED_SESSION_NOTICE_KEYS.keepOn)}
        </Button>
        <Button
          variant="tertiary"
          size="sm"
          disabled={disabled}
          onClick={() => onAnswer(false)}
          data-testid="missed-session-notice-turn-off"
        >
          {t(MISSED_SESSION_NOTICE_KEYS.turnOff)}
        </Button>
      </div>
    </div>
  );
}
