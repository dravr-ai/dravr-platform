// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Agent proposals domain API — what outside apps proposed for the athlete, by state, and the athlete's confirm or reject
// ABOUTME: Each answer is checked with its shared-types parser; only the athlete's own session may call these routes (carnet#1544)

import type { AxiosInstance } from 'axios';
import {
  parseAgentProposalList,
  parseAgentReviewAnswer,
  type AgentProposal,
  type AgentReviewAnswer,
  type AgentReviewDecision,
  type AgentReviewState,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';
import { requireShape } from '../core/shape';

export type { AgentProposal, AgentReviewAnswer, AgentReviewDecision, AgentReviewState };

/** Creates the agent proposals API methods bound to an axios instance. */
export function createAgentProposalsApi(axios: AxiosInstance) {
  return {
    /** The athlete's proposed records in `state`, newest first. */
    async list(state: AgentReviewState = 'pending'): Promise<AgentProposal[]> {
      const endpoint = ENDPOINTS.AGENT_PROPOSALS.LIST;
      const response = await axios.get<unknown>(endpoint, { params: { state } });
      return requireShape(parseAgentProposalList(response.data), endpoint);
    },

    /** Decide `ids`: each still pending moves to `decision`'s state; the answer names those decided. */
    async review(ids: string[], decision: AgentReviewDecision): Promise<AgentReviewAnswer> {
      const endpoint = ENDPOINTS.AGENT_PROPOSALS.REVIEW;
      const response = await axios.post<unknown>(endpoint, { ids, decision });
      return requireShape(parseAgentReviewAnswer(response.data), endpoint);
    },
  };
}

export type AgentProposalsApi = ReturnType<typeof createAgentProposalsApi>;
