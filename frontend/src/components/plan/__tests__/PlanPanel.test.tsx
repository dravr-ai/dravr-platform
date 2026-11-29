// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests the Plan tab's side panel — its three tabs and the proposal count, the aside and the sheet, the openers below lg, and Historique
// ABOUTME: Historique words each change « when · who · what », the athlete as « Toi » and the agent by its name (carnet#1843)

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { OwnPlanHistory } from '@pierre/shared-types';
import { ToastProvider } from '../../ui';
import PlanPanel, { PlanPanelOpeners } from '../PlanPanel';
import type { PlanPanelProps, PlanPanelTab } from '../types';
import { ANCHORS, CATALOGUE, fortnight, ownRead } from './panelFixtures';

const api = vi.hoisted(() => ({
  getOwnFamilies: vi.fn(),
  getOwnPlanHistory: vi.fn(),
  openOwnPlanThread: vi.fn(),
}));

vi.mock('../../../services/api', () => ({
  ownPlanApi: {
    getOwnFamilies: (...a: unknown[]) => api.getOwnFamilies(...a),
    getOwnPlanHistory: (...a: unknown[]) => api.getOwnPlanHistory(...a),
    openOwnPlanThread: (...a: unknown[]) => api.openOwnPlanThread(...a),
  },
}));

vi.mock('../../chat/EmbeddedChat', () => ({
  default: (props: { conversationId: string | null }) => (
    <div data-testid="thread" data-conversation={props.conversationId ?? ''} />
  ),
}));

const HISTORY: OwnPlanHistory = {
  events: [
    { kind: 'day_add', source: 'athlete', dates: ['2026-11-26'], created_at: '2026-11-24T08:00:00Z' },
    { kind: 'agent_draft', source: 'agent', dates: ['2026-11-28'], created_at: '2026-11-23T08:00:00Z' },
  ],
} as OwnPlanHistory;

function renderPanel(props: Partial<PlanPanelProps> & { sheet?: { onClose: () => void } } = {}) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const { weeks, habits } = fortnight();
  const onTab = vi.fn();
  const all: PlanPanelProps & { sheet?: { onClose: () => void } } = {
    tab: 'ideas',
    onTab,
    plan: ownRead(),
    weeks,
    habits,
    anchors: ANCHORS,
    agentName: 'Dravr',
    onOpenEditor: vi.fn(),
    onShowCalendar: vi.fn(),
    composerAction: null,
    onComposerActionConsumed: vi.fn(),
    ...props,
  };
  render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <PlanPanel {...all} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { onTab };
}

describe('PlanPanel', () => {
  beforeEach(() => {
    api.getOwnFamilies.mockResolvedValue(CATALOGUE);
    api.getOwnPlanHistory.mockResolvedValue(HISTORY);
    api.openOwnPlanThread.mockResolvedValue({ conversation: { id: 'conv-own-plan' }, opened: false });
  });

  afterEach(() => vi.clearAllMocks());

  it('names its three tabs, the agent by its name with the proposals waiting on the athlete', async () => {
    renderPanel();

    const tabs = within(screen.getByRole('tablist')).getAllByRole('tab');
    expect(tabs.map((tab) => tab.id)).toEqual([
      'plan-panel-tab-ideas',
      'plan-panel-tab-dravr',
      'plan-panel-tab-history',
    ]);
    expect(tabs[1]).toHaveTextContent('Dravr2');
    expect(tabs[2]).toHaveTextContent('History');
    expect(tabs[0]).toHaveAttribute('aria-selected', 'true');
    expect(await screen.findByTestId('plan-ideas-tab')).toBeInTheDocument();
  });

  it('hands the page the tab picked', async () => {
    const user = userEvent.setup();
    const { onTab } = renderPanel();

    await user.click(screen.getByRole('tab', { name: 'History' }));
    expect(onTab).toHaveBeenCalledWith('history');
  });

  it('opens the agent tab on the own plan thread', async () => {
    renderPanel({ tab: 'dravr' });

    expect(await screen.findByTestId('plan-dravr-tab')).toBeInTheDocument();
    expect(await screen.findByTestId('thread')).toHaveAttribute('data-conversation', 'conv-own-plan');
  });

  it('lists the changes: the athlete as You, the agent by its name', async () => {
    renderPanel({ tab: 'history' });

    const events = await screen.findAllByTestId('plan-history-event');
    expect(events).toHaveLength(2);
    expect(events[0]).toHaveTextContent('You');
    expect(events[1]).toHaveTextContent('Dravr');
    expect(api.getOwnPlanHistory).toHaveBeenCalledWith({ limit: 50 });
  });

  it('sits beside the calendar as an aside from lg', () => {
    renderPanel();
    expect(screen.getByTestId('plan-panel-aside').tagName).toBe('ASIDE');
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('is a sheet below lg, closed by its own button', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    renderPanel({ sheet: { onClose } });

    const sheet = screen.getByTestId('plan-panel-sheet');
    expect(sheet).toHaveAttribute('role', 'dialog');
    expect(within(sheet).getByTestId('plan-panel')).toBeInTheDocument();
    expect(screen.queryByTestId('plan-panel-aside')).toBeNull();
    await user.click(within(sheet).getByRole('button', { name: 'Close' }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('PlanPanelOpeners', () => {
  it('opens the sheet on each tab from a 44px button, with the proposals waiting', async () => {
    const user = userEvent.setup();
    const onOpen = vi.fn<(tab: PlanPanelTab) => void>();
    render(<PlanPanelOpeners agentName="Dravr" plan={ownRead()} onOpen={onOpen} />);

    const row = screen.getByTestId('plan-panel-open');
    const buttons = within(row).getAllByRole('button');
    expect(buttons.map((button) => button.getAttribute('data-testid'))).toEqual([
      'plan-open-ideas',
      'plan-open-dravr',
      'plan-open-history',
    ]);
    buttons.forEach((button) => expect(button).toHaveClass('min-h-11'));
    expect(buttons[1]).toHaveTextContent('Dravr2');

    await user.click(buttons[2]);
    expect(onOpen).toHaveBeenCalledWith('history');
  });
});
