// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Unit cover for the proposals labels both clients render — each stream's catalogue key, field values, records by app
// ABOUTME: Pure functions: the hooks are covered by each client's screen tests

import { describe, expect, it } from 'vitest';
import type { AgentProposal } from '@pierre/shared-types';
import { agentFieldValue, agentStreamLabelKey, groupByApp } from '../src/agentProposalsHook';

function proposal(id: string, clientId: string, proposedBy: string | null, grantLive: boolean): AgentProposal {
  return {
    id,
    stream: 'health.vault.recovery.daily.summary',
    fields: { soreness: 2 },
    effectiveAt: null,
    tier: 'T1',
    reviewState: 'pending',
    createdAt: '2026-11-21T08:00:00Z',
    decidedAt: null,
    clientId,
    proposedBy,
    grantLive,
  };
}

describe('agent proposals labels', () => {
  it('names each stream by its step-up label key', () => {
    expect(agentStreamLabelKey('health.vault.recovery.daily.summary')).toBe('oauth.stepUp.stream.recoveryDaily');
    expect(agentStreamLabelKey('health.vault.activity.daily.summary')).toBe('oauth.stepUp.stream.activityDaily');
    expect(agentStreamLabelKey('health.vault.training.load.summary')).toBe('oauth.stepUp.stream.trainingLoad');
    expect(agentStreamLabelKey('health.vault.workout.summary')).toBe('oauth.stepUp.stream.workout');
    expect(agentStreamLabelKey('health.vault.medications.summary')).toBe('oauth.stepUp.stream.medications');
  });

  it('reads a value as a person would', () => {
    expect(agentFieldValue(2)).toBe('2');
    expect(agentFieldValue(['a', 'b'])).toBe('a, b');
    expect(agentFieldValue({ value: 60, scheme: 'score' })).toBe('value: 60, scheme: score');
    expect(agentFieldValue(true)).toBe('true');
  });

  it('groups records by app, its name or else its id, live while any record says so', () => {
    const groups = groupByApp([
      proposal('a', 'c1', 'Recovery app', false),
      proposal('b', 'c2', null, true),
      proposal('c', 'c1', 'Recovery app', true),
    ]);
    expect(groups.map((group) => [group.clientId, group.name, group.grantLive, group.records.map((r) => r.id)])).toEqual([
      ['c1', 'Recovery app', true, ['a', 'c']],
      ['c2', 'c2', true, ['b']],
    ]);
  });
});
