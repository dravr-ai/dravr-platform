// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the Plan panel's agent tab — the own plan thread opened once, a composer action held until it is open, the proposals strip's answers
// ABOUTME: The thread itself is the chat surface's (EmbeddedChat, stubbed here at its props); the strip's Accepter / Refuser answer a whole group (carnet#1843)

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import { QUERY_KEYS } from '@pierre/shared-constants';
import type { PendingComposerAction, WorkspacePlanSurface } from '../../chat/types';
import { ToastProvider } from '../../ui';
import { DravrTab } from '../DravrTab';
import { refusal } from './ownPlanFixtures';
import { fortnight, ownRead } from './panelFixtures';

const api = vi.hoisted(() => ({
  openOwnPlanThread: vi.fn(),
  acceptOwnProposal: vi.fn(),
  refuseOwnProposal: vi.fn(),
}));

vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    openOwnPlanThread: (...a: unknown[]) => api.openOwnPlanThread(...a),
    acceptOwnProposal: (...a: unknown[]) => api.acceptOwnProposal(...a),
    refuseOwnProposal: (...a: unknown[]) => api.refuseOwnProposal(...a),
  },
}));

// The thread is the chat surface's own component, covered by its own tests:
// here it shows what the tab hands it.
vi.mock('../../chat/EmbeddedChat', () => ({
  default: (props: {
    conversationId: string | null;
    pendingComposerAction?: PendingComposerAction | null;
    planSurface?: WorkspacePlanSurface | null;
    emptyState: React.ReactNode;
  }) => (
    <div
      data-testid="thread"
      data-conversation={props.conversationId ?? ''}
      data-action={props.pendingComposerAction?.text ?? ''}
      data-surface={props.planSurface?.kind ?? ''}
    >
      {props.conversationId === null && props.emptyState}
      {props.planSurface && (
        <button type="button" onClick={props.planSurface.onShowCalendar}>
          card
        </button>
      )}
    </div>
  ),
}));

const THREAD = { id: 'conv-own-plan', title: 'Plan', plan_thread: true } as never;

function renderTab({
  read = ownRead(),
  composerAction = null,
  client,
}: { read?: ReturnType<typeof ownRead>; composerAction?: PendingComposerAction | null; client?: QueryClient } = {}) {
  const queryClient =
    client ?? new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
  const onShowCalendar = vi.fn();
  const onComposerActionConsumed = vi.fn();
  const { weeks } = fortnight(read);
  const tab = (
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <DravrTab
          plan={read}
          weeks={weeks}
          agentName="Dravr"
          onShowCalendar={onShowCalendar}
          composerAction={composerAction}
          onComposerActionConsumed={onComposerActionConsumed}
        />
      </ToastProvider>
    </QueryClientProvider>
  );
  const rendered = render(tab);
  return { ...rendered, queryClient, onShowCalendar, tab };
}

describe('DravrTab', () => {
  beforeEach(() => {
    api.openOwnPlanThread.mockResolvedValue({ conversation: THREAD, opened: false });
    api.acceptOwnProposal.mockResolvedValue(ownRead({ proposals: [], proposed_dates: [] }));
    api.refuseOwnProposal.mockResolvedValue(ownRead({ proposals: [], proposed_dates: [] }));
  });

  afterEach(() => vi.clearAllMocks());

  it('opens the own plan thread once, however often the tab mounts', async () => {
    const { unmount, queryClient } = renderTab();
    await waitFor(() => expect(screen.getByTestId('thread')).toHaveAttribute('data-conversation', 'conv-own-plan'));
    unmount();

    renderTab({ client: queryClient });
    expect(screen.getByTestId('thread')).toHaveAttribute('data-conversation', 'conv-own-plan');
    expect(api.openOwnPlanThread).toHaveBeenCalledTimes(1);
  });

  it('draws the thread beside the calendar: its plan cards lead back to it', async () => {
    const user = userEvent.setup();
    const { onShowCalendar } = renderTab();

    const thread = await screen.findByTestId('thread');
    expect(thread).toHaveAttribute('data-surface', 'own');
    await user.click(within(thread).getByRole('button', { name: 'card' }));
    expect(onShowCalendar).toHaveBeenCalledTimes(1);
  });

  it('holds a composer action until the thread is open, so it never starts a conversation of its own', async () => {
    let open: (value: unknown) => void = () => undefined;
    api.openOwnPlanThread.mockReturnValue(new Promise((resolve) => (open = resolve)));
    renderTab({ composerAction: { kind: 'send', text: 'Build me a plan' } });

    expect(screen.getByTestId('thread')).toHaveAttribute('data-action', '');
    open({ conversation: THREAD, opened: true });
    await waitFor(() => expect(screen.getByTestId('thread')).toHaveAttribute('data-action', 'Build me a plan'));
  });

  it('offers to open the thread again when it could not be opened', async () => {
    const user = userEvent.setup();
    api.openOwnPlanThread.mockRejectedValueOnce(new Error('down'));
    renderTab();

    await user.click(await screen.findByTestId('plan-dravr-retry'));
    await waitFor(() => expect(screen.getByTestId('thread')).toHaveAttribute('data-conversation', 'conv-own-plan'));
    expect(api.openOwnPlanThread).toHaveBeenCalledTimes(2);
  });

  it('lists each open proposal with what it puts on its dates', async () => {
    renderTab();

    const strip = screen.getByTestId('plan-proposals');
    const rows = within(strip).getAllByRole('listitem');
    expect(rows.map((row) => row.getAttribute('data-testid'))).toEqual([
      'plan-proposal-2026-11-28',
      'plan-proposal-2026-12-02',
    ]);
    expect(rows[0]).toHaveTextContent('Tempo 3×10');
    expect(rows[1]).toHaveTextContent('Tempo run');
  });

  it('accepts a proposal by its date', async () => {
    const user = userEvent.setup();
    renderTab();

    await user.click(screen.getByTestId('plan-proposal-accept-2026-11-28'));
    await waitFor(() => expect(api.acceptOwnProposal).toHaveBeenCalledWith('2026-11-28', 'en'));
    expect(api.refuseOwnProposal).not.toHaveBeenCalled();
  });

  it('refuses a moved session once, for both of its dates', async () => {
    const user = userEvent.setup();
    renderTab();

    await user.click(screen.getByTestId('plan-proposal-refuse-2026-12-02'));
    await waitFor(() => expect(api.refuseOwnProposal).toHaveBeenCalledTimes(1));
    expect(api.refuseOwnProposal).toHaveBeenCalledWith('2026-12-02', 'en');
  });

  it("says a refused answer in the refusal's words, as the calendar does, and reads the plan again when it moved", async () => {
    const user = userEvent.setup();
    api.acceptOwnProposal.mockRejectedValue(refusal(409, 'session_moved'));
    const { queryClient } = renderTab();
    queryClient.setQueryData(QUERY_KEYS.ownPlan.read('en'), ownRead());

    await user.click(screen.getByTestId('plan-proposal-accept-2026-11-28'));
    expect(await screen.findByText(i18n.t('plan.editor.sessionMoved'))).toBeInTheDocument();
    expect(queryClient.getQueryState(QUERY_KEYS.ownPlan.read('en'))?.isInvalidated).toBe(true);
  });

  it('draws no strip when nothing waits on the athlete', () => {
    renderTab({ read: ownRead({ proposals: [], proposed_dates: [] }) });
    expect(screen.queryByTestId('plan-proposals')).toBeNull();
  });

  describe('copy', () => {
    it('says the agent proposes and the athlete accepts', () => {
      renderTab();
      expect(screen.getByTestId('plan-proposals')).toHaveTextContent('Dravr proposes, yours to accept');
    });
  });
});
