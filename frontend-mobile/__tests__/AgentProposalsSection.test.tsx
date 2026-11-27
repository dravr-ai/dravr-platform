// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Pins Connected apps' proposed records on the phone — grouped by app, each field by its label, confirm and reject one or all
// ABOUTME: The proposals API is mocked; words are read through i18n.t so they follow the catalogue (carnet#1544)

import React from 'react';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react-native';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { AgentProposal } from '@pierre/shared-types';

const mockList = jest.fn();
const mockReview = jest.fn();
jest.mock('../src/services/api', () => ({
  agentProposalsApi: {
    list: (state: string) => mockList(state),
    review: (ids: string[], decision: string) => mockReview(ids, decision),
  },
}));

import { AgentProposalsSection } from '../src/screens/settings/AgentProposalsSection';

function proposal(id: string, clientId: string, grantLive = true): AgentProposal {
  return {
    id,
    stream: 'health.vault.recovery.daily.summary',
    fields: { local_date: '2026-11-20', soreness: 2 },
    effectiveAt: '2026-11-20T12:00:00Z',
    tier: 'T1',
    reviewState: 'pending',
    createdAt: '2026-11-21T08:00:00Z',
    decidedAt: null,
    clientId,
    proposedBy: clientId === 'c1' ? 'Recovery app' : null,
    grantLive,
  };
}

function renderSection(): ReturnType<typeof render> {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <AgentProposalsSection />
    </QueryClientProvider>,
  );
}

describe('AgentProposalsSection', () => {
  beforeEach(() => {
    jest.clearAllMocks();
    mockReview.mockResolvedValue({ decided: [], reviewState: 'confirmed' });
  });

  it('says nothing waits when nothing was proposed', async () => {
    mockList.mockResolvedValue([]);
    renderSection();
    expect(await screen.findByTestId('agent-proposals-empty')).toHaveTextContent(i18n.t('agentProposals.empty'));
    expect(mockList).toHaveBeenCalledWith('pending');
  });

  it('lists each app under its name and each field by its label', async () => {
    mockList.mockResolvedValue([proposal('a', 'c1'), proposal('b', 'c2', false)]);
    renderSection();
    const row = await screen.findByTestId('agent-proposal-a');
    expect(row).toHaveTextContent(i18n.t('oauth.stepUp.stream.recoveryDaily'), { exact: false });
    expect(row).toHaveTextContent(`${i18n.t('healthFields.soreness')}: 2`, { exact: false });
    const first = screen.getByTestId('agent-proposals-app-c1');
    const second = screen.getByTestId('agent-proposals-app-c2');
    expect(within(first).getByText(i18n.t('agentProposals.proposedBy', { name: 'Recovery app' }))).toBeTruthy();
    expect(within(second).getByText(i18n.t('agentProposals.proposedBy', { name: 'c2' }))).toBeTruthy();
    // Only the app whose access ended says so.
    expect(within(second).getByText(i18n.t('oauth.agentWrite.revokedHint'))).toBeTruthy();
    expect(within(first).queryByText(i18n.t('oauth.agentWrite.revokedHint'))).toBeNull();
  });

  it('confirms one record and rejects all of one app', async () => {
    mockList.mockResolvedValue([proposal('a', 'c1'), proposal('c', 'c1'), proposal('b', 'c2')]);
    renderSection();
    fireEvent.press(await screen.findByTestId('agent-proposal-confirm-a'));
    await waitFor(() => expect(mockReview).toHaveBeenCalledWith(['a'], 'confirm'));
    fireEvent.press(screen.getByTestId('agent-proposals-reject-all-c1'));
    await waitFor(() => expect(mockReview).toHaveBeenLastCalledWith(['a', 'c'], 'reject'));
  });
});
