// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The binding of the shared agent proposals hooks over this client's API — the records by state, and decisions
// ABOUTME: A decision rereads every state; the API is reached when a hook runs, so importing it touches no client

import { createAgentProposalsHooks } from '@pierre/ui-logic';
import { agentProposalsApi } from '../services/api/agentProposals';

export const { useAgentProposals, useAgentDecision } = createAgentProposalsHooks({
  list: (state) => agentProposalsApi.list(state),
  review: (ids, decision) => agentProposalsApi.review(ids, decision),
});
