// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for Connected apps' proposed records — grouped by app, each field by its label, confirm and reject one or all
// ABOUTME: The proposals API is mocked at its own module; words are read through i18n.t so they follow the catalogue

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import type { AgentProposal } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import AgentProposalsSection from '../AgentProposalsSection';

const list = vi.fn();
const review = vi.fn();

vi.mock('../../../services/api/agentProposals', () => ({
  agentProposalsApi: {
    list: (...a: unknown[]) => list(...a),
    review: (...a: unknown[]) => review(...a),
  },
}));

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

function renderSection() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <AgentProposalsSection />
      </ToastProvider>
    </QueryClientProvider>,
  );
}

describe('AgentProposalsSection', () => {
  beforeEach(() => {
    list.mockReset();
    review.mockReset();
    review.mockResolvedValue({ decided: [], reviewState: 'confirmed' });
  });

  it('says nothing waits when nothing was proposed', async () => {
    list.mockResolvedValue([]);
    renderSection();
    expect(await screen.findByText(i18n.t('agentProposals.empty'))).toBeInTheDocument();
    expect(list).toHaveBeenCalledWith('pending');
  });

  it('lists each app under its name, each field by its label', async () => {
    list.mockResolvedValue([proposal('a', 'c1'), proposal('b', 'c2', false)]);
    renderSection();
    const first = await screen.findByTestId('agent-proposals-app-c1');
    expect(within(first).getByText(i18n.t('agentProposals.proposedBy', { name: 'Recovery app' }))).toBeInTheDocument();
    const row = within(first).getByTestId('agent-proposal-a');
    expect(within(row).getByText(i18n.t('oauth.stepUp.stream.recoveryDaily'))).toBeInTheDocument();
    expect(within(row).getByText(i18n.t('healthFields.soreness'))).toBeInTheDocument();
    expect(within(row).getByText('2')).toBeInTheDocument();
    // An app with no name is named by its id; one whose access ended says so.
    const second = screen.getByTestId('agent-proposals-app-c2');
    expect(within(second).getByText(i18n.t('agentProposals.proposedBy', { name: 'c2' }))).toBeInTheDocument();
    expect(within(second).getByTestId('agent-proposals-ended-c2')).toHaveTextContent(
      i18n.t('oauth.agentWrite.revokedHint'),
    );
    expect(within(first).queryByTestId('agent-proposals-ended-c1')).toBeNull();
  });

  it('confirms one record and rejects all of one app', async () => {
    const user = userEvent.setup();
    list.mockResolvedValue([proposal('a', 'c1'), proposal('c', 'c1'), proposal('b', 'c2')]);
    renderSection();
    await user.click(await screen.findByTestId('agent-proposal-confirm-a'));
    expect(review).toHaveBeenCalledWith(['a'], 'confirm');
    await user.click(screen.getByTestId('agent-proposals-reject-all-c1'));
    expect(review).toHaveBeenLastCalledWith(['a', 'c'], 'reject');
    // A decision rereads the list.
    expect(list.mock.calls.length).toBeGreaterThan(1);
  });
});
