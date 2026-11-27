// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The wire shapes of what outside apps proposed for the athlete to review: one record each, and the review's answer
// ABOUTME: With their parsers: a body of any other shape reads as null, never as a half-filled record (owl Data Model §2.5)

/** Where a proposed record stands with the athlete. */
export type AgentReviewState = 'pending' | 'confirmed' | 'rejected';

/** Every state, in the order the clients offer them. */
export const AGENT_REVIEW_STATES: readonly AgentReviewState[] = ['pending', 'confirmed', 'rejected'];

/** The athlete's answer on a proposed record. */
export type AgentReviewDecision = 'confirm' | 'reject';

/** One record an outside app proposed, as `GET /api/me/agent-proposals` serves it. */
export interface AgentProposal {
  /** The record's id. */
  id: string;
  /** owl's stream name, with its `health.vault.` prefix (`health.vault.recovery.daily.summary`). */
  stream: string;
  /** The proposed row: owl's field names and their values. */
  fields: Record<string, unknown>;
  /** The row's time (RFC 3339), `null` for a record no date applies to. */
  effectiveAt: string | null;
  /** The stream's tier (`T0` to `T2`). */
  tier: string;
  /** Where it stands. */
  reviewState: AgentReviewState;
  /** When it was proposed (RFC 3339). */
  createdAt: string;
  /** When the athlete decided it, `null` while pending. */
  decidedAt: string | null;
  /** The app that proposed it. */
  clientId: string;
  /** The app's registered name, `null` once the app is deleted. */
  proposedBy: string | null;
  /** Whether the app may still propose records. */
  grantLive: boolean;
}

/** The answer of `POST /api/me/agent-proposals/review`. */
export interface AgentReviewAnswer {
  /** The ids decided now; one already decided is left out. */
  decided: string[];
  /** The state they moved to. */
  reviewState: AgentReviewState;
}

/** The prefix every stream name carries on the wire. */
export const AGENT_STREAM_PREFIX = 'health.vault.';

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isState(value: unknown): value is AgentReviewState {
  return typeof value === 'string' && AGENT_REVIEW_STATES.includes(value as AgentReviewState);
}

function optString(value: unknown): string | null | undefined {
  if (value === null || value === undefined) return null;
  return typeof value === 'string' ? value : undefined;
}

/** Read one proposed record, or `null` for any other shape. */
export function parseAgentProposal(value: unknown): AgentProposal | null {
  if (!isRecord(value)) return null;
  const effectiveAt = optString(value.effective_at);
  const decidedAt = optString(value.decided_at);
  const proposedBy = optString(value.proposed_by);
  if (
    typeof value.id !== 'string' ||
    typeof value.stream !== 'string' ||
    !value.stream.startsWith(AGENT_STREAM_PREFIX) ||
    !isRecord(value.fields) ||
    typeof value.tier !== 'string' ||
    !isState(value.review_state) ||
    typeof value.created_at !== 'string' ||
    typeof value.client_id !== 'string' ||
    typeof value.grant_live !== 'boolean' ||
    effectiveAt === undefined ||
    decidedAt === undefined ||
    proposedBy === undefined
  ) {
    return null;
  }
  return {
    id: value.id,
    stream: value.stream,
    fields: value.fields,
    effectiveAt,
    tier: value.tier,
    reviewState: value.review_state,
    createdAt: value.created_at,
    decidedAt,
    clientId: value.client_id,
    proposedBy,
    grantLive: value.grant_live,
  };
}

/** Read a `GET /api/me/agent-proposals` body: its records, or `null` for any other shape. */
export function parseAgentProposalList(body: unknown): AgentProposal[] | null {
  if (!isRecord(body) || !Array.isArray(body.records)) return null;
  const records: AgentProposal[] = [];
  for (const value of body.records) {
    const record = parseAgentProposal(value);
    if (record === null) return null;
    records.push(record);
  }
  return records;
}

/** Read a `POST /api/me/agent-proposals/review` body, or `null` for any other shape. */
export function parseAgentReviewAnswer(body: unknown): AgentReviewAnswer | null {
  if (
    !isRecord(body) ||
    !Array.isArray(body.decided) ||
    !body.decided.every((id) => typeof id === 'string') ||
    !isState(body.review_state)
  ) {
    return null;
  }
  return { decided: body.decided as string[], reviewState: body.review_state };
}

/** owl's stream name without its prefix (`recovery.daily.summary`). */
export function agentStreamName(stream: string): string {
  return stream.startsWith(AGENT_STREAM_PREFIX) ? stream.slice(AGENT_STREAM_PREFIX.length) : stream;
}
