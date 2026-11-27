// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the agent proposals domain — the routes each call sends, and a body of any other shape refused
// ABOUTME: Runs the real domain over a stub axios, so web and mobile share what is pinned here

import { describe, expect, it, vi } from 'vitest';
import type { AxiosInstance } from 'axios';
import { createAgentProposalsApi } from '../src/domains/agentProposals';

const RECORD = {
  id: 'agent-k1',
  stream: 'health.vault.recovery.daily.summary',
  fields: { local_date: '2026-11-20', soreness: 2 },
  effective_at: '2026-11-20T12:00:00Z',
  tier: 'T1',
  review_state: 'pending',
  created_at: '2026-11-21T08:00:00Z',
  decided_at: null,
  client_id: 'client-1',
  proposed_by: 'Recovery app',
  grant_live: true,
};

function stubAxios(data: unknown) {
  const get = vi.fn().mockResolvedValue({ data });
  const post = vi.fn().mockResolvedValue({ data });
  const api = createAgentProposalsApi({ get, post } as unknown as AxiosInstance);
  return { get, post, api };
}

describe('agentProposals domain', () => {
  it('lists one state and reads each record', async () => {
    const { get, api } = stubAxios({ records: [RECORD] });
    const records = await api.list('pending');
    expect(get).toHaveBeenCalledWith('/api/me/agent-proposals', { params: { state: 'pending' } });
    expect(records).toEqual([
      {
        id: 'agent-k1',
        stream: 'health.vault.recovery.daily.summary',
        fields: { local_date: '2026-11-20', soreness: 2 },
        effectiveAt: '2026-11-20T12:00:00Z',
        tier: 'T1',
        reviewState: 'pending',
        createdAt: '2026-11-21T08:00:00Z',
        decidedAt: null,
        clientId: 'client-1',
        proposedBy: 'Recovery app',
        grantLive: true,
      },
    ]);
  });

  it('refuses a record of another shape', async () => {
    const { api } = stubAxios({ records: [{ ...RECORD, review_state: 'maybe' }] });
    await expect(api.list()).rejects.toThrow();
  });

  it('sends the review payload and reads the ids decided', async () => {
    const { post, api } = stubAxios({ decided: ['agent-k1'], review_state: 'confirmed' });
    await expect(api.review(['agent-k1'], 'confirm')).resolves.toEqual({
      decided: ['agent-k1'],
      reviewState: 'confirmed',
    });
    expect(post).toHaveBeenCalledWith('/api/me/agent-proposals/review', {
      ids: ['agent-k1'],
      decision: 'confirm',
    });
  });
});
