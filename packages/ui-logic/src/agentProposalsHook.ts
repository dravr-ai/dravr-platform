// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: React Query hooks over what outside apps proposed for the athlete — the records by state, and confirm or reject
// ABOUTME: With the labels both clients render: each stream and field by its catalogue line, the records grouped by app

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { AgentProposalsApi } from '@pierre/api-client';
import {
  agentStreamName,
  type AgentProposal,
  type AgentReviewDecision,
  type AgentReviewState,
} from '@pierre/shared-types';

/** The catalogue keys both clients' proposals surfaces render. */
export const AGENT_PROPOSALS_KEYS = {
  title: 'agentProposals.title',
  empty: 'agentProposals.empty',
  proposedBy: 'agentProposals.proposedBy',
  confirm: 'agentProposals.confirm',
  reject: 'agentProposals.reject',
  confirmAll: 'agentProposals.confirmAll',
  rejectAll: 'agentProposals.rejectAll',
  confirmed: 'agentProposals.confirmed',
  rejected: 'agentProposals.rejected',
  revokedHint: 'oauth.agentWrite.revokedHint',
  connectedApp: 'tokens.connectedAppsAgentWrite',
  failed: 'healthRecords.failed',
} as const;

/** A translator. */
type Translate = (key: string, params?: Record<string, string | number>) => string;

/**
 * The catalogue key of a stream's label: the step-up screen's line for it,
 * `oauth.stepUp.stream.<name>` with owl's name camel-cased and its `summary`
 * suffix dropped (`recovery.daily.summary` → `recoveryDaily`).
 */
export function agentStreamLabelKey(stream: string): string {
  const parts = agentStreamName(stream)
    .split('.')
    .filter((part) => part !== 'summary');
  const camel = parts.map((part, i) => (i === 0 ? part : part.charAt(0).toUpperCase() + part.slice(1))).join('');
  return `oauth.stepUp.stream.${camel}`;
}

/** A proposed field's label (`healthFields.soreness`). */
export function agentFieldLabel(field: string, t: Translate): string {
  return t(`healthFields.${field}`);
}

/** A field's value, as a reader reads it: a list joined, an object as its own fields, a flag as yes or no. */
export function agentFieldValue(value: unknown): string {
  if (Array.isArray(value)) return value.map(agentFieldValue).join(', ');
  if (value !== null && typeof value === 'object') {
    return Object.entries(value as Record<string, unknown>)
      .map(([key, inner]) => `${key}: ${agentFieldValue(inner)}`)
      .join(', ');
  }
  return String(value);
}

/** One app's records, as the screen lists them. */
export interface AgentProposalGroup {
  /** The app that proposed them. */
  clientId: string;
  /** Its registered name, else its id. */
  name: string;
  /** Whether it may still propose records. */
  grantLive: boolean;
  /** Its records, newest first. */
  records: AgentProposal[];
}

/** `records` grouped by the app that proposed them, in the order the apps first appear. */
export function groupByApp(records: AgentProposal[]): AgentProposalGroup[] {
  const groups = new Map<string, AgentProposalGroup>();
  for (const record of records) {
    const group = groups.get(record.clientId) ?? {
      clientId: record.clientId,
      name: record.proposedBy ?? record.clientId,
      grantLive: false,
      records: [],
    };
    group.grantLive = group.grantLive || record.grantLive;
    group.records.push(record);
    groups.set(record.clientId, group);
  }
  return [...groups.values()];
}

/** One decision on a set of records. */
export interface AgentDecision {
  /** The records decided. */
  ids: string[];
  /** Confirm or reject. */
  decision: AgentReviewDecision;
}

/**
 * The proposals hooks over `api`. A decision moves records between states,
 * so it rereads every state, after a refusal too.
 */
export function createAgentProposalsHooks(api: Pick<AgentProposalsApi, 'list' | 'review'>) {
  function useAgentProposals(state: AgentReviewState = 'pending', enabled = true) {
    return useQuery({
      queryKey: QUERY_KEYS.agentProposals.list(state),
      queryFn: () => api.list(state),
      enabled,
    });
  }

  function useAgentDecision() {
    const queryClient = useQueryClient();
    return useMutation({
      mutationFn: ({ ids, decision }: AgentDecision) => api.review(ids, decision),
      onSettled: () => queryClient.invalidateQueries({ queryKey: QUERY_KEYS.agentProposals.all }),
    });
  }

  return { useAgentProposals, useAgentDecision };
}

export type AgentProposalsHooks = ReturnType<typeof createAgentProposalsHooks>;
