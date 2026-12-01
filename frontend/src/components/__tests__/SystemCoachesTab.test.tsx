// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The Agents tab: the edit form sends only the fields a system agent stores, every refused action shows why
// ABOUTME: The structured sections an agent carries are shown elsewhere, never echoed back for the server to refuse

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within, act } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { Agent, User } from '../../types/api';
import SystemCoachesTab from '../SystemCoachesTab';
import { apiRefusal } from '../../test/apiRefusal';

const AGENT: Agent = {
  id: 'agent-1',
  title: 'Marathon Agent',
  description: 'Paces marathons',
  system_prompt: 'You answer marathon questions.',
  category: 'training',
  tags: ['marathon'],
  token_count: 10,
  is_favorite: false,
  use_count: 0,
  last_used_at: null,
  created_at: '2026-11-01T00:00:00Z',
  updated_at: '2026-11-01T00:00:00Z',
  is_system: true,
  visibility: 'tenant',
  purpose: 'Pace a marathon',
  when_to_use: 'Before a race',
  instructions: 'Answer briefly',
  example_inputs: 'How fast?',
  example_outputs: '5:00/km',
  success_criteria: 'The athlete finishes',
};

vi.mock('../../services/api', () => ({
  adminApi: {
    getSystemCoaches: vi.fn(),
    getAllUsers: vi.fn().mockResolvedValue([]),
    getCoachAssignments: vi.fn().mockResolvedValue({ assignments: [] }),
    createSystemCoach: vi.fn(),
    getSystemCoach: vi.fn(),
    updateSystemCoach: vi.fn(),
    deleteSystemCoach: vi.fn(),
    assignCoachToUsers: vi.fn(),
    unassignCoachFromUsers: vi.fn(),
  },
}));

const { adminApi } = await import('../../services/api');

function renderTab() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={queryClient}>
      <SystemCoachesTab />
    </QueryClientProvider>,
  );
}

describe('SystemCoachesTab edit form', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(adminApi.getSystemCoaches).mockResolvedValue({
      agents: [AGENT],
      total: 1,
      metadata: { timestamp: '', api_version: '' },
    });
    vi.mocked(adminApi.updateSystemCoach).mockResolvedValue(AGENT);
    vi.mocked(adminApi.getSystemCoach).mockResolvedValue(AGENT);
  });

  it('saves only what a system agent stores', async () => {
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: /Edit/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Save Changes' }));

    await waitFor(() => expect(adminApi.updateSystemCoach).toHaveBeenCalledTimes(1));
    const [id, body] = vi.mocked(adminApi.updateSystemCoach).mock.calls[0];
    expect(id).toBe('agent-1');
    expect(Object.keys(body).sort()).toEqual(
      ['category', 'description', 'system_prompt', 'tags', 'title'],
    );
  });

  it('closes the assign-users dialog on Escape and hands focus back to its button', async () => {
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    const assign = await screen.findByRole('button', { name: /Assign Users/ });
    assign.focus();
    fireEvent.click(assign);

    const dialog = screen.getByRole('dialog', { name: 'Assign Users to Agent' });
    expect(dialog).toContainElement(document.activeElement as HTMLElement);
    fireEvent.keyDown(document, { key: 'Escape' });

    expect(screen.queryByRole('dialog', { name: 'Assign Users to Agent' })).not.toBeInTheDocument();
    expect(assign).toHaveFocus();
  });
});

// carnet#1923: an agent a coaching group runs cannot be deleted, and the admin
// reads the server's reason on the agent's own page.
describe('SystemCoachesTab delete', () => {
  const REFUSAL = 'A coaching group still runs on this agent: move the group to another agent first';
  const refusal = apiRefusal(400, { code: 'InvalidInput', message: REFUSAL });
  const OTHER: Agent = { ...AGENT, id: 'agent-2', title: 'Trail Agent' };

  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    vi.mocked(adminApi.getSystemCoaches).mockResolvedValue({
      agents: [AGENT, OTHER],
      total: 2,
      metadata: { timestamp: '', api_version: '' },
    });
  });

  afterEach(() => {
    vi.mocked(window.confirm).mockRestore();
  });

  it('shows the server\'s refusal and keeps the agent open', async () => {
    vi.mocked(adminApi.deleteSystemCoach).mockRejectedValue(refusal);
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(REFUSAL);
    expect(adminApi.deleteSystemCoach).toHaveBeenCalledWith('agent-1');
    expect(screen.getByRole('heading', { name: 'Marathon Agent' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Delete' })).toBeEnabled();
  });

  it('does not carry one agent\'s refusal over to the next one opened', async () => {
    vi.mocked(adminApi.deleteSystemCoach).mockRejectedValue(refusal);
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));
    await screen.findByRole('alert');

    fireEvent.click(screen.getByRole('button', { name: 'Back to Agents' }));
    fireEvent.click(await screen.findByText('Trail Agent'));

    expect(await screen.findByRole('heading', { name: 'Trail Agent' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('holds Back and Edit until the delete is answered, so its refusal is read', async () => {
    let refuse: (reason: unknown) => void = () => {};
    vi.mocked(adminApi.deleteSystemCoach).mockReturnValue(new Promise((_, reject) => { refuse = reject; }));
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));

    expect(await screen.findByRole('button', { name: 'Deleting...' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Back to Agents' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Edit' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Assign Users' })).toBeDisabled();

    refuse(refusal);
    expect(await screen.findByRole('alert')).toHaveTextContent(REFUSAL);
    expect(screen.getByRole('button', { name: 'Back to Agents' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Edit' })).toBeEnabled();
  });

  it('drops the refusal when the agent is edited', async () => {
    vi.mocked(adminApi.deleteSystemCoach).mockRejectedValue(refusal);
    vi.mocked(adminApi.updateSystemCoach).mockResolvedValue(AGENT);
    vi.mocked(adminApi.getSystemCoach).mockResolvedValue(AGENT);
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));
    await screen.findByRole('alert');

    fireEvent.click(screen.getByRole('button', { name: 'Edit' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Save Changes' }));

    expect(await screen.findByRole('heading', { name: 'Marathon Agent' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('returns to the list with no error when the delete succeeds', async () => {
    vi.mocked(adminApi.deleteSystemCoach).mockResolvedValue(undefined);
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));

    expect(await screen.findByText('Trail Agent')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

function user(overrides: Partial<User>): User {
  return {
    id: 'user',
    email: 'user@example.com',
    is_admin: false,
    role: 'user',
    tier: 'starter',
    created_at: '2026-11-01T00:00:00Z',
    ...overrides,
  };
}

describe('SystemCoachesTab refusals', () => {
  const REFUSAL = 'The server says why';
  const refusal = apiRefusal(400, { code: 'InvalidInput', message: REFUSAL });
  const OTHER: Agent = { ...AGENT, id: 'agent-2', title: 'Trail Agent' };

  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(window, 'confirm').mockReturnValue(true);
    vi.mocked(adminApi.getSystemCoaches).mockResolvedValue({
      agents: [AGENT, OTHER],
      total: 2,
      metadata: { timestamp: '', api_version: '' },
    });
    vi.mocked(adminApi.getAllUsers).mockResolvedValue([
      user({ id: 'u1', email: 'rider@example.com', user_status: 'active' }),
    ]);
    vi.mocked(adminApi.getCoachAssignments).mockResolvedValue({ agent_id: 'agent-1', assignments: [] });
  });

  afterEach(() => {
    vi.mocked(window.confirm).mockRestore();
    vi.mocked(adminApi.getCoachAssignments).mockResolvedValue({ agent_id: 'agent-1', assignments: [] });
  });

  it('a refused create shows the reason in the form, and the next form opens without it', async () => {
    vi.mocked(adminApi.createSystemCoach).mockRejectedValue(refusal);
    renderTab();
    await screen.findByText('Marathon Agent');
    fireEvent.click(screen.getByRole('button', { name: 'Create Agent' }));
    fireEvent.change(screen.getByLabelText('Title *'), { target: { value: 'Ultra Agent' } });
    fireEvent.change(screen.getByLabelText('System Prompt *'), { target: { value: 'You pace ultras.' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create Agent' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(REFUSAL);
    expect(screen.getByLabelText('Title *')).toHaveValue('Ultra Agent');

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Create Agent' }));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('a refused save shows the reason in the form, which waits for the answer to close', async () => {
    let refuse: (reason: unknown) => void = () => {};
    vi.mocked(adminApi.updateSystemCoach).mockReturnValue(new Promise((_, reject) => { refuse = reject; }));
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Save Changes' }));

    expect(await screen.findByRole('button', { name: 'Saving...' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Back to Agents' })).toBeDisabled();

    refuse(refusal);
    expect(await screen.findByRole('alert')).toHaveTextContent(REFUSAL);

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }));
    expect(await screen.findByRole('button', { name: 'Save Changes' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('a save answered after its agent was closed does not open it again', async () => {
    let arrive: (saved: Agent) => void = () => {};
    vi.mocked(adminApi.updateSystemCoach).mockResolvedValue(AGENT);
    vi.mocked(adminApi.getSystemCoach).mockReturnValue(new Promise((resolve) => { arrive = resolve; }));
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Save Changes' }));
    await screen.findByRole('heading', { name: 'Marathon Agent' });
    fireEvent.click(screen.getByRole('button', { name: 'Back to Agents' }));
    fireEvent.click(await screen.findByText('Trail Agent'));

    await act(async () => arrive(AGENT));
    expect(screen.getByRole('heading', { name: 'Trail Agent' })).toBeInTheDocument();
  });

  it('a refused assignment shows the reason in the dialog, which waits for the answer to close', async () => {
    let refuse: (reason: unknown) => void = () => {};
    vi.mocked(adminApi.assignCoachToUsers).mockReturnValue(new Promise((_, reject) => { refuse = reject; }));
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Assign Users' }));
    const dialog = screen.getByRole('dialog', { name: 'Assign Users to Agent' });
    fireEvent.click(await within(dialog).findByRole('checkbox'));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Assign Selected' }));

    expect(await within(dialog).findByRole('button', { name: 'Assigning...' })).toBeDisabled();
    expect(within(dialog).getByRole('button', { name: 'Cancel' })).toBeDisabled();
    fireEvent.keyDown(document, { key: 'Escape' });

    refuse(refusal);
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(REFUSAL);
    expect(adminApi.assignCoachToUsers).toHaveBeenCalledWith('agent-1', ['u1']);

    fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    fireEvent.click(screen.getByRole('button', { name: 'Assign Users' }));
    expect(screen.getByRole('dialog', { name: 'Assign Users to Agent' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('a refused removal of an assignment shows the reason, and not on the next agent opened', async () => {
    vi.mocked(adminApi.getCoachAssignments).mockResolvedValue({
      agent_id: 'agent-1',
      assignments: [{ user_id: 'u1', user_email: 'rider@example.com', assigned_at: '2026-11-01T00:00:00Z' }],
    });
    vi.mocked(adminApi.unassignCoachFromUsers).mockRejectedValue(refusal);
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: 'Remove assignment' }));

    expect(await screen.findByRole('alert')).toHaveTextContent(REFUSAL);
    expect(adminApi.unassignCoachFromUsers).toHaveBeenCalledWith('agent-1', ['u1']);
    expect(screen.getByText('rider@example.com')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Back to Agents' }));
    fireEvent.click(await screen.findByText('Trail Agent'));
    expect(await screen.findByRole('heading', { name: 'Trail Agent' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});

describe('SystemCoachesTab badges', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('tags a git-synced agent as a success and any other source in the muted tone', async () => {
    vi.mocked(adminApi.getSystemCoaches).mockResolvedValue({
      agents: [
        { ...AGENT, id: 'agent-git', title: 'Synced Agent', source: 'contremaitre' },
        { ...AGENT, id: 'agent-seed', title: 'Seeded Agent', source: 'seed' },
      ],
      total: 2,
      metadata: { timestamp: '', api_version: '' },
    });
    renderTab();

    expect(await screen.findByText('git')).toHaveClass('badge-success');
    expect(screen.getByText('seed')).toHaveClass('badge-secondary');
  });

  it('draws an active user as a success and any other status in the muted tone in the assign dialog', async () => {
    vi.mocked(adminApi.getSystemCoaches).mockResolvedValue({
      agents: [AGENT],
      total: 1,
      metadata: { timestamp: '', api_version: '' },
    });
    vi.mocked(adminApi.getAllUsers).mockResolvedValue([
      user({ id: 'u1', email: 'active@example.com', user_status: 'active' }),
      user({ id: 'u2', email: 'suspended@example.com', user_status: 'suspended' }),
    ]);
    renderTab();
    fireEvent.click(await screen.findByText('Marathon Agent'));
    fireEvent.click(await screen.findByRole('button', { name: /Assign Users/ }));

    expect(await screen.findByText('active')).toHaveClass('badge-success');
    expect(screen.getByText('suspended')).toHaveClass('badge-secondary');
  });
});
