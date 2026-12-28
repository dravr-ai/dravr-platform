// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Agent info for the open thread — title, @handle, category, description and the agent actions
// ABOUTME: Changing sends /agent and removing sends /agent remove; editing opens the agent's Discover sheet

import { ArrowLeftRight, AtSign, Pencil, UserMinus } from 'lucide-react';
import { COMMAND_DRAFTS } from '@pierre/shared-constants';
import type { Agent } from '@pierre/shared-types';
import { Button } from '../ui';
import { Trans, useTranslation } from '@pierre/i18n';

interface CoachInfoPanelProps {
  /** The agent bound to the conversation. */
  coach: Agent;
  /** Send a turn in the open conversation — how `/agent remove` is issued. */
  onSendCommand: (text: string) => void;
  /** Open this agent's Discover edit sheet, `discover/<agentId>`. */
  onEditCoach: (agentId: string) => void;
}

/**
 * Who this thread is talking to.
 *
 * The agent is not managed from chat: t('chat.changeAgent') sends `/agent`,
 * whose card swaps it in one tap, and t('chat.removeFromChat') sends
 * `/agent remove`, both down the same command pipeline a typed command takes, and
 * editing leaves for the agent's Discover detail, which owns the edit sheet.
 * A system agent belongs to the catalogue, so it offers no edit.
 */
export default function CoachInfoPanel({
  coach,
  onSendCommand,
  onEditCoach,
}: CoachInfoPanelProps) {
  const { t } = useTranslation();
  return (
    <div className="space-y-5" data-testid="coach-info-panel">
      <section>
        <h4 className="text-xs font-semibold text-outline mb-1">{t('chat.agentPanelTitle')}</h4>
        <p className="text-base font-semibold text-on-surface">{coach.title}</p>
        {coach.handle && (
          <p className="text-sm text-primary font-mono mt-0.5" data-testid="coach-info-handle">
            @{coach.handle}
          </p>
        )}
        <p className="text-xs text-outline mt-1">{coach.category}</p>
      </section>

      {coach.description && (
        <section>
          <h4 className="text-xs font-semibold text-outline mb-1">
            {t('chat.whatItDoesSection')}
          </h4>
          <p className="text-sm text-on-surface-variant">{coach.description}</p>
        </section>
      )}

      {coach.handle && (
        <section className="rounded-lg bg-surface-container-low p-3">
          <p className="flex items-start gap-2 text-xs text-on-surface-variant">
            <AtSign className="w-3.5 h-3.5 mt-0.5 flex-shrink-0 text-primary" aria-hidden="true" />
            <span data-testid="coach-info-mention">
              <Trans
                i18nKey="chat.mentionInAnyChat"
                values={{ handle: `@${coach.handle}` }}
                components={{ handle: <span className="font-mono text-on-surface" /> }}
              />
            </span>
          </p>
        </section>
      )}

      <section className="space-y-2">
        <Button
          variant="secondary"
          className="w-full"
          onClick={() => onSendCommand(COMMAND_DRAFTS.agentList)}
          data-testid="coach-info-change"
        >
          <span className="flex items-center justify-center gap-2">
            <ArrowLeftRight className="w-4 h-4" aria-hidden="true" />
            {t('chat.changeAgent')}
          </span>
        </Button>
        <Button
          variant="secondary"
          className="w-full"
          onClick={() => onSendCommand(COMMAND_DRAFTS.coachRemove)}
          data-testid="coach-info-remove"
        >
          <span className="flex items-center justify-center gap-2">
            <UserMinus className="w-4 h-4" aria-hidden="true" />
            {t('chat.removeFromChat')}
          </span>
        </Button>
        {!coach.is_system && (
          <Button
            variant="secondary"
            className="w-full"
            onClick={() => onEditCoach(coach.id)}
            data-testid="coach-info-edit"
          >
            <span className="flex items-center justify-center gap-2">
              <Pencil className="w-4 h-4" aria-hidden="true" />
              {t('chat.editAgent')}
            </span>
          </Button>
        )}
      </section>
    </div>
  );
}
