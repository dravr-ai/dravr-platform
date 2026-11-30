// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Connected apps' "Proposed records" — what outside apps proposed, grouped by app and labelled field by field
// ABOUTME: Confirm or Reject each record or all of one app's; nothing an app proposes is used until confirmed (carnet#1544)

import { useTranslation } from '@pierre/i18n';
import {
  AGENT_PROPOSALS_KEYS,
  agentFieldLabel,
  agentFieldValue,
  agentStreamLabelKey,
  describeApiError,
  groupByApp,
  type AgentDecision,
} from '@pierre/ui-logic';
import { formatDate } from '@pierre/chat-utils';
import type { AgentProposal } from '@pierre/shared-types';
import { Alert, Button, EmptyState, Section, useErrorToast } from '../ui';
import { useAgentDecision, useAgentProposals } from '../../hooks/useAgentProposals';

/** The anchor Connected apps links an app's line to. */
export const AGENT_PROPOSALS_ANCHOR = 'agent-proposals';

interface RecordRowProps {
  record: AgentProposal;
  busy: boolean;
  decide: (decision: AgentDecision) => void;
}

/** One proposed record: its stream, each field by its label, Confirm and Reject. */
function RecordRow({ record, busy, decide }: RecordRowProps) {
  const { t, language } = useTranslation();
  const labelId = `agent-proposal-${record.id}`;
  return (
    <li
      className="flex items-start justify-between gap-3 border-t ghost-border-faint py-3 first:border-t-0"
      data-testid={`agent-proposal-${record.id}`}
    >
      <div className="min-w-0">
        <p id={labelId} className="font-medium text-on-surface break-words">
          {t(agentStreamLabelKey(record.stream))}
        </p>
        <dl className="mt-1 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-sm">
          {Object.entries(record.fields).map(([field, value]) => (
            <div key={field} className="contents">
              <dt className="text-on-surface-variant">{agentFieldLabel(field, t)}</dt>
              <dd className="text-on-surface break-words">{agentFieldValue(value)}</dd>
            </div>
          ))}
        </dl>
        <p className="text-xs text-outline mt-1">{formatDate(record.createdAt, language)}</p>
      </div>
      <div className="flex flex-shrink-0 gap-2">
        <Button
          variant="primary"
          size="sm"
          disabled={busy}
          aria-describedby={labelId}
          onClick={() => decide({ ids: [record.id], decision: 'confirm' })}
          data-testid={`agent-proposal-confirm-${record.id}`}
        >
          {t(AGENT_PROPOSALS_KEYS.confirm)}
        </Button>
        <Button
          variant="danger-outline"
          size="sm"
          disabled={busy}
          aria-describedby={labelId}
          onClick={() => decide({ ids: [record.id], decision: 'reject' })}
          data-testid={`agent-proposal-reject-${record.id}`}
        >
          {t(AGENT_PROPOSALS_KEYS.reject)}
        </Button>
      </div>
    </li>
  );
}

/** The athlete's pending proposals, each app's under its name, with its own Confirm all and Reject all. */
export default function AgentProposalsSection() {
  const { t } = useTranslation();
  const { data: records, isLoading, error } = useAgentProposals('pending');
  const decision = useAgentDecision();
  const showErrorToast = useErrorToast();
  const decide = (answer: AgentDecision) =>
    decision.mutate(answer, {
      onError: (err: unknown) =>
        showErrorToast(t(AGENT_PROPOSALS_KEYS.failed), describeApiError(err, { t, fallbackKey: 'errors.unknown' })),
    });

  return (
    <Section title={t(AGENT_PROPOSALS_KEYS.title)} data-testid="agent-proposals">
      <div id={AGENT_PROPOSALS_ANCHOR}>
        {isLoading ? (
          <div className="flex justify-center py-6">
            <div className="pierre-spinner w-6 h-6"></div>
          </div>
        ) : error ? (
          <Alert tone="error" className="border">
            {describeApiError(error, { t, fallbackKey: AGENT_PROPOSALS_KEYS.failed })}
          </Alert>
        ) : records && records.length > 0 ? (
          <div className="space-y-6">
            {groupByApp(records).map((group) => {
              const ids = group.records.map((record) => record.id);
              return (
                <div key={group.clientId} data-testid={`agent-proposals-app-${group.clientId}`}>
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <p className="text-sm font-medium text-on-surface break-all">
                      {t(AGENT_PROPOSALS_KEYS.proposedBy, { name: group.name })}
                    </p>
                    <div className="flex gap-2">
                      <Button
                        variant="secondary"
                        size="sm"
                        disabled={decision.isPending}
                        onClick={() => decide({ ids, decision: 'confirm' })}
                        data-testid={`agent-proposals-confirm-all-${group.clientId}`}
                      >
                        {t(AGENT_PROPOSALS_KEYS.confirmAll, { name: group.name })}
                      </Button>
                      <Button
                        variant="danger-outline"
                        size="sm"
                        disabled={decision.isPending}
                        onClick={() => decide({ ids, decision: 'reject' })}
                        data-testid={`agent-proposals-reject-all-${group.clientId}`}
                      >
                        {t(AGENT_PROPOSALS_KEYS.rejectAll, { name: group.name })}
                      </Button>
                    </div>
                  </div>
                  {!group.grantLive && (
                    <p className="mt-1 text-xs text-on-surface-variant" data-testid={`agent-proposals-ended-${group.clientId}`}>
                      {t(AGENT_PROPOSALS_KEYS.revokedHint)}
                    </p>
                  )}
                  <ul className="mt-2">
                    {group.records.map((record) => (
                      <RecordRow key={record.id} record={record} busy={decision.isPending} decide={decide} />
                    ))}
                  </ul>
                </div>
              );
            })}
          </div>
        ) : (
          <EmptyState>{t(AGENT_PROPOSALS_KEYS.empty)}</EmptyState>
        )}
      </div>
    </Section>
  );
}
