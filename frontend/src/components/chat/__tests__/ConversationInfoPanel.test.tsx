// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the header info drawer's four shapes — Group info, a plan thread's athlete, Agent info, and a plain thread
// ABOUTME: Pins the shape read off the conversation, /agent remove, the sheet's trap, scrim and focus return, and a confirm taking Escape first

import { useState } from 'react';
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { Conversation } from '@pierre/shared-types';
import { i18n } from '@pierre/i18n';
import ConversationInfoPanel from '../ConversationInfoPanel';
import { ToastProvider } from '../../ui';

const listCoaches = vi.fn();
const listParticipants = vi.fn();
const getGroup = vi.fn();

vi.mock('../../../services/api', () => ({
  coachesApi: { list: (...a: unknown[]) => listCoaches(...a) },
  chatApi: {
    listParticipants: (...a: unknown[]) => listParticipants(...a),
    addParticipant: vi.fn(),
    removeParticipant: vi.fn(),
  },
  groupsApi: { getGroup: (...a: unknown[]) => getGroup(...a) },
}));

// The real panel opens a ConfirmDialog over the drawer (leave, remove a
// member); the stand-in keeps one so the stack can be exercised.
vi.mock('../../groups/GroupInfoPanel', async () => {
  const { useState } = await import('react');
  const { ConfirmDialog } = await vi.importActual<typeof import('../../ui')>('../../ui');
  return {
    default: function GroupInfoPanel({ groupId }: { groupId: string }) {
      const [confirming, setConfirming] = useState(false);
      return (
        <div data-testid="group-info-panel">
          group {groupId}
          <button type="button" onClick={() => setConfirming(true)}>
            Leave group
          </button>
          <ConfirmDialog
            isOpen={confirming}
            onClose={() => setConfirming(false)}
            onConfirm={() => setConfirming(false)}
            title="Leave the group?"
            message="You stop seeing its threads."
          />
        </div>
      );
    },
  };
});

const COACH = {
  id: 'coach-1',
  title: 'Marathon Coach',
  description: 'Builds a marathon block around your long run.',
  category: 'endurance',
  handle: 'marathon-coach',
  is_system: false,
  system_prompt: '',
  tags: [],
  token_count: 0,
  is_favorite: false,
  use_count: 0,
  last_used_at: null,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
};

function conversation(overrides: Partial<Conversation> = {}): Conversation {
  return {
    id: 'conv-1',
    title: 'Sunday long run',
    message_count: 2,
    created_at: '2026-08-01T00:00:00Z',
    updated_at: '2026-08-01T00:00:00Z',
    ...overrides,
  };
}

function renderPanel(conv: Conversation, extra: { openParticipants?: boolean } = {}) {
  const handlers = {
    onClose: vi.fn(),
    onSendCommand: vi.fn(),
    onEditCoach: vi.fn(),
    onRename: vi.fn(),
    onDelete: vi.fn(),
    onThreadGone: vi.fn(),
  };
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      <ToastProvider>
        <ConversationInfoPanel conversation={conv} {...handlers} {...extra} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return handlers;
}

describe('ConversationInfoPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    listCoaches.mockResolvedValue({ agents: [COACH] });
    listParticipants.mockResolvedValue([
      { user_id: 'owner-1', role: 'owner', added_by: 'owner-1', added_at: '2026-08-01T00:00:00Z' },
    ]);
  });

  it('draws Group info for a group-scoped thread', async () => {
    renderPanel(conversation({ group_id: 'group-7', group_name: 'Sunday Riders', agent_id: 'coach-1' }));

    expect(await screen.findByTestId('group-info-panel')).toHaveTextContent('group group-7');
    expect(screen.getByRole('dialog', { name: 'Group info' })).toBeInTheDocument();
    expect(screen.queryByTestId('coach-info-panel')).toBeNull();
  });

  it("draws a coach's plan thread as its athlete and their group, with no group or agent controls", async () => {
    getGroup.mockResolvedValue({ id: 'group-7', name: 'Sunday Riders' });
    renderPanel(
      conversation({
        title: 'Marathon Coach',
        agent_id: 'coach-1',
        subject_user_id: 'user-alice',
        subject_group_id: 'group-7',
        subject_display_name: 'Alice Runner',
      }),
    );

    expect(screen.getByRole('dialog', { name: 'Athlete plan' })).toBeInTheDocument();
    expect(screen.getByTestId('subject-info-name')).toHaveTextContent('Alice Runner');
    expect(await screen.findByTestId('subject-info-group')).toHaveTextContent('Sunday Riders');
    expect(getGroup).toHaveBeenCalledWith('group-7');
    // Not the group surface, not the agent the thread runs on, not the plain rows.
    expect(screen.queryByTestId('group-info-panel')).toBeNull();
    expect(screen.queryByTestId('coach-info-panel')).toBeNull();
    expect(screen.queryByTestId('conversation-info-delete')).toBeNull();
  });

  it('draws Agent info with the title, handle and mention hint for an agent thread', async () => {
    renderPanel(conversation({ agent_id: 'coach-1' }));

    expect(await screen.findByTestId('coach-info-panel')).toBeInTheDocument();
    expect(screen.getByRole('dialog', { name: 'Agent info' })).toBeInTheDocument();
    expect(screen.getByText('Marathon Coach')).toBeInTheDocument();
    expect(screen.getByTestId('coach-info-handle')).toHaveTextContent('@marathon-coach');
    expect(screen.getByText('endurance')).toBeInTheDocument();
    expect(screen.getByTestId('coach-info-mention')).toHaveTextContent(
      'Mention @marathon-coach in any chat to bring this agent in for one turn.',
    );
  });

  it('says the mention hint as one French sentence, the handle styled inside it', async () => {
    await i18n.changeLanguage('fr');
    try {
      renderPanel(conversation({ agent_id: 'coach-1' }));

      const mention = await screen.findByTestId('coach-info-mention');
      expect(mention).toHaveTextContent(
        'Mentionne @marathon-coach dans n’importe quel chat pour faire intervenir cet agent le temps d’une réponse.',
      );
      expect(mention.querySelector('.font-mono')).toHaveTextContent('@marathon-coach');
    } finally {
      await i18n.changeLanguage('en');
    }
  });

  it('sends /agent, the card that swaps the agent, from Change agent', async () => {
    const user = userEvent.setup();
    const handlers = renderPanel(conversation({ agent_id: 'coach-1' }));

    await user.click(await screen.findByTestId('coach-info-change'));

    expect(handlers.onSendCommand).toHaveBeenCalledWith('/agent');
  });

  it('sends /agent remove when the agent is removed from the chat', async () => {
    const user = userEvent.setup();
    const handlers = renderPanel(conversation({ agent_id: 'coach-1' }));

    await user.click(await screen.findByTestId('coach-info-remove'));

    expect(handlers.onSendCommand).toHaveBeenCalledWith('/agent remove');
  });

  it('routes Edit agent to the agent Discover detail, and hides it for a system agent', async () => {
    const user = userEvent.setup();
    const handlers = renderPanel(conversation({ agent_id: 'coach-1' }));

    await user.click(await screen.findByTestId('coach-info-edit'));
    expect(handlers.onEditCoach).toHaveBeenCalledWith('coach-1');

    listCoaches.mockResolvedValue({ agents: [{ ...COACH, is_system: true }] });
    renderPanel(conversation({ id: 'conv-2', agent_id: 'coach-1' }));
    await waitFor(() => expect(screen.getAllByTestId('coach-info-panel')).toHaveLength(2));
    expect(screen.getAllByTestId('coach-info-edit')).toHaveLength(1);
  });

  it('draws rename, participants and delete for a plain thread', async () => {
    const user = userEvent.setup();
    const handlers = renderPanel(conversation());

    expect(await screen.findByTestId('plain-info-panel')).toBeInTheDocument();
    expect(screen.getByRole('dialog', { name: 'Chat info' })).toBeInTheDocument();

    const title = screen.getByTestId('conversation-info-title');
    await user.clear(title);
    await user.type(title, 'Track night');
    await user.click(screen.getByTestId('conversation-info-rename'));
    expect(handlers.onRename).toHaveBeenCalledWith('Track night');

    // Delete is a quiet row: it asks first, and the danger is drawn in the confirm.
    const deleteRow = screen.getByTestId('conversation-info-delete');
    expect(deleteRow).not.toHaveClass('btn-danger');
    await user.click(deleteRow);
    expect(handlers.onDelete).not.toHaveBeenCalled();
    const dialogs = await screen.findAllByRole('dialog');
    const confirm = dialogs[dialogs.length - 1];
    expect(confirm).toHaveTextContent('Delete this chat?');
    await user.click(within(confirm).getByRole('button', { name: 'Delete' }));
    expect(handlers.onDelete).toHaveBeenCalledTimes(1);
  });

  it('draws the drawer as a sheet over the scrim, with a close target of at least 32px', async () => {
    renderPanel(conversation());

    const sheet = await screen.findByRole('dialog', { name: 'Chat info' });
    expect(sheet).toHaveAttribute('aria-modal', 'true');
    expect(document.querySelector('.bg-scrim\\/60')).not.toBeNull();
    expect(document.querySelector('.bg-black\\/60')).toBeNull();
    // h-11 w-11: 44px, over the 32px desktop floor (DESIGN.md "Layout").
    expect(within(sheet).getByRole('button', { name: 'Close' })).toHaveClass('h-11', 'w-11');
  });

  it('keeps Tab inside the drawer, and gives focus back to the thread title on Escape', async () => {
    const user = userEvent.setup();
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });

    function Host() {
      const [open, setOpen] = useState(false);
      return (
        <QueryClientProvider client={queryClient}>
          <ToastProvider>
            <button type="button" onClick={() => setOpen(true)}>
              Sunday long run
            </button>
            <button type="button">behind the drawer</button>
            {open && (
              <ConversationInfoPanel
                conversation={conversation()}
                onClose={() => setOpen(false)}
                onSendCommand={vi.fn()}
                onEditCoach={vi.fn()}
                onRename={vi.fn()}
                onDelete={vi.fn()}
                onThreadGone={vi.fn()}
              />
            )}
          </ToastProvider>
        </QueryClientProvider>
      );
    }
    render(<Host />);

    const title = screen.getByRole('button', { name: 'Sunday long run' });
    await user.click(title);
    const sheet = await screen.findByRole('dialog', { name: 'Chat info' });
    await screen.findByTestId('conversation-info-title');

    // However far the keyboard walks, it never reaches the page behind.
    for (let step = 0; step < 12; step += 1) {
      await user.tab();
      expect(sheet).toContainElement(document.activeElement as HTMLElement);
    }

    await user.keyboard('{Escape}');
    expect(screen.queryByRole('dialog', { name: 'Chat info' })).toBeNull();
    expect(document.activeElement).toBe(title);
  });

  it('refuses a rename that changes nothing', async () => {
    renderPanel(conversation());
    expect(await screen.findByTestId('conversation-info-rename')).toBeDisabled();
  });

  it('opens the participants control expanded when the "+" menu asked for it', async () => {
    renderPanel(conversation(), { openParticipants: true });

    const list = await screen.findByRole('list', { name: 'Participant list' });
    await waitFor(() => expect(list).toHaveTextContent('owner-1 · owner'));
  });

  it('folds a participants list it opened with on the first Escape, and closes on the next', async () => {
    const user = userEvent.setup();
    // The panel and the list inside it mount in the same render, and the
    // list's effect runs first: by push order alone the panel would take the
    // Escape.
    const handlers = renderPanel(conversation(), { openParticipants: true });
    await screen.findByRole('list', { name: 'Participant list' });

    await user.keyboard('{Escape}');
    expect(screen.queryByRole('list', { name: 'Participant list' })).not.toBeInTheDocument();
    expect(handlers.onClose).not.toHaveBeenCalled();

    await user.keyboard('{Escape}');
    expect(handlers.onClose).toHaveBeenCalledTimes(1);
  });

  it('closes on Escape', async () => {
    const user = userEvent.setup();
    const handlers = renderPanel(conversation());

    await screen.findByTestId('plain-info-panel');
    await user.keyboard('{Escape}');

    expect(handlers.onClose).toHaveBeenCalled();
  });

  it('stays open under a confirm dialog that Escape closes', async () => {
    const user = userEvent.setup();
    const handlers = renderPanel(conversation({ group_id: 'group-7', group_name: 'Sunday Riders', agent_id: 'coach-1' }));

    await user.click(await screen.findByRole('button', { name: 'Leave group' }));
    expect(screen.getByRole('dialog', { name: 'Leave the group?' })).toBeInTheDocument();

    await user.keyboard('{Escape}');
    // carnet#1553: the panel listened on `window` and closed with the
    // confirm dialog over it.
    expect(screen.queryByRole('dialog', { name: 'Leave the group?' })).not.toBeInTheDocument();
    expect(screen.getByTestId('conversation-info-panel')).toBeInTheDocument();
    expect(handlers.onClose).not.toHaveBeenCalled();

    await user.keyboard('{Escape}');
    expect(handlers.onClose).toHaveBeenCalledTimes(1);
  });
});
