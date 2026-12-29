// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the Discover edit sheet — load, save, delete, revert — and the update request it builds
// ABOUTME: Pins the three-state tool budget on the wire: absent inherits, a number pins, null clears

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { Agent } from '@pierre/shared-types';
import { i18n } from '@pierre/i18n';
import CoachEditSheet from '../CoachEditSheet';
import { DEFAULT_COACH_FORM_DATA, coachToFormData, formDataToUpdateRequest, type AgentFormData } from '../coachForm';
import { apiRefusal } from '../../../test/apiRefusal';

const getCoach = vi.fn();
const updateCoach = vi.fn();
const deleteCoach = vi.fn();
const listVersions = vi.fn();
const revertToVersion = vi.fn();

vi.mock('../../../services/api', () => ({
  coachesApi: {
    get: (...a: unknown[]) => getCoach(...a),
    update: (...a: unknown[]) => updateCoach(...a),
    delete: (...a: unknown[]) => deleteCoach(...a),
    listVersions: (...a: unknown[]) => listVersions(...a),
    diffVersion: vi.fn(),
    revertToVersion: (...a: unknown[]) => revertToVersion(...a),
  },
}));

const COACH_ID = 'coach-tempo';
const COACH_TITLE = 'Tempo Coach';

function storedCoach(overrides: Partial<Agent> = {}): Agent {
  return {
    id: COACH_ID,
    title: COACH_TITLE,
    description: 'Threshold work and race-week sharpening',
    system_prompt: 'You are a tempo coach.',
    category: 'Training',
    tags: ['tempo'],
    token_count: 40,
    is_favorite: false,
    use_count: 4,
    last_used_at: null,
    created_at: '2026-07-01T00:00:00Z',
    updated_at: '2026-08-01T10:00:00Z',
    is_system: false,
    visibility: 'private',
    is_assigned: true,
    forked_from: 'store-tempo',
    handle: 'tempo-coach',
    max_tool_iterations: 25,
    ...overrides,
  };
}

function renderSheet(onClose = vi.fn()) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      <CoachEditSheet agentId={COACH_ID} onClose={onClose} />
    </QueryClientProvider>,
  );
  return { onClose, queryClient };
}

describe('CoachEditSheet', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    getCoach.mockResolvedValue(storedCoach());
    updateCoach.mockImplementation(async (_id: string, request: Record<string, unknown>) =>
      storedCoach({ ...(request as Partial<Agent>) }),
    );
    deleteCoach.mockResolvedValue(undefined);
    listVersions.mockResolvedValue({ versions: [], current_version: 0, total: 0 });
  });

  it('loads the agent by id and hydrates the form from it', async () => {
    renderSheet();

    expect(await screen.findByRole('heading', { name: 'Edit Agent' })).toBeInTheDocument();
    expect(getCoach).toHaveBeenCalledWith(COACH_ID);
    expect(screen.getByPlaceholderText('e.g., Marathon Training Agent')).toHaveValue(COACH_TITLE);
    expect(screen.getByLabelText('Max tool iterations per turn')).toHaveValue(25);
  });

  it('saves through coachesApi.update with the update request and closes', async () => {
    const user = userEvent.setup();
    const { onClose } = renderSheet();
    await screen.findByRole('heading', { name: 'Edit Agent' });

    const description = screen.getByPlaceholderText('Brief description of what this agent specializes in');
    await user.clear(description);
    await user.type(description, 'Sharpening only');
    await user.click(screen.getByRole('button', { name: 'Save Changes' }));

    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(updateCoach).toHaveBeenCalledTimes(1);
    const [id, request] = updateCoach.mock.calls[0] as [string, Record<string, unknown>];
    expect(id).toBe(COACH_ID);
    expect(request.title).toBe(COACH_TITLE);
    expect(request.description).toBe('Sharpening only');
    // The stored pin rides along untouched — never the workspace default.
    expect(request.max_tool_iterations).toBe(25);
  });

  it('deletes through coachesApi.delete after confirmation and closes', async () => {
    const user = userEvent.setup();
    const { onClose } = renderSheet();
    await screen.findByRole('heading', { name: 'Edit Agent' });

    await user.click(screen.getByRole('button', { name: 'Delete this agent' }));
    // The form is a dialog too; the confirm over it is named by its heading.
    const dialog = screen.getByRole('dialog', { name: 'Delete Agent?' });
    expect(within(dialog).getByText('Delete Agent?')).toBeInTheDocument();
    expect(within(dialog).getByText(`Delete agent "${COACH_TITLE}"? This cannot be undone.`)).toBeInTheDocument();
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }));

    await waitFor(() => expect(deleteCoach).toHaveBeenCalledWith(COACH_ID));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(updateCoach).not.toHaveBeenCalled();
  });

  it('a refused delete shows the server\'s reason inside the dialog and keeps the sheet open', async () => {
    const user = userEvent.setup();
    const refusal = 'A coaching group still runs on this agent';
    deleteCoach.mockRejectedValueOnce(apiRefusal(400, { code: 'InvalidInput', message: refusal }));
    const { onClose } = renderSheet();
    await screen.findByRole('heading', { name: 'Edit Agent' });

    await user.click(screen.getByRole('button', { name: 'Delete this agent' }));
    await user.click(
      within(screen.getByRole('dialog', { name: 'Delete Agent?' })).getByRole('button', { name: 'Delete' }),
    );

    // What lies beside an aria-modal dialog is hidden from a screen reader.
    const sheet = screen.getByRole('dialog', { name: 'Edit Agent' });
    expect(await within(sheet).findByRole('alert')).toHaveTextContent(refusal);
    expect(screen.queryByRole('dialog', { name: 'Delete Agent?' })).not.toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('a refused save shows the server\'s reason and keeps the sheet open', async () => {
    const user = userEvent.setup();
    updateCoach.mockRejectedValueOnce(apiRefusal(400, { code: 'InvalidInput', message: 'The prompt is too long' }));
    const { onClose } = renderSheet();
    await screen.findByRole('heading', { name: 'Edit Agent' });

    await user.click(screen.getByRole('button', { name: 'Save Changes' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('The prompt is too long');
    expect(onClose).not.toHaveBeenCalled();
  });

  it('cancelling the confirmation keeps the agent', async () => {
    const user = userEvent.setup();
    const { onClose } = renderSheet();
    await screen.findByRole('heading', { name: 'Edit Agent' });

    await user.click(screen.getByRole('button', { name: 'Delete this agent' }));
    await user.click(within(screen.getByRole('dialog', { name: 'Delete Agent?' })).getByRole('button', { name: 'Cancel' }));

    expect(deleteCoach).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByRole('heading', { name: 'Edit Agent' })).toBeInTheDocument();
  });

  it('re-hydrates the form from the reverted agent, so a later save keeps the revert', async () => {
    const user = userEvent.setup();
    listVersions.mockResolvedValue({
      versions: [
        {
          version: 1,
          content_snapshot: { title: 'Threshold Coach' },
          change_summary: null,
          created_at: '2026-08-01T10:00:00Z',
          created_by_name: 'Ada',
        },
      ],
      current_version: 1,
      total: 1,
    });
    revertToVersion.mockResolvedValue({
      agent: storedCoach({ title: 'Threshold Coach' }),
      reverted_to_version: 1,
      new_version: 2,
    });
    renderSheet();
    await screen.findByRole('heading', { name: 'Edit Agent' });

    await user.click(await screen.findByTestId('agent-version-revert-1'));
    await user.click(
      within(screen.getByRole('dialog', { name: i18n.t('discover.versionRevertConfirmTitle', { version: 1 }) })).getByRole(
        'button',
        { name: i18n.t('discover.versionRevertConfirm') },
      ),
    );

    await waitFor(() =>
      expect(screen.getByPlaceholderText('e.g., Marathon Training Agent')).toHaveValue('Threshold Coach'),
    );
    expect(revertToVersion).toHaveBeenCalledWith(COACH_ID, 1);

    await user.click(screen.getByRole('button', { name: 'Save Changes' }));
    await waitFor(() => expect(updateCoach).toHaveBeenCalledTimes(1));
    expect((updateCoach.mock.calls[0] as [string, { title: string }])[1].title).toBe('Threshold Coach');
  });

  it('closes on Escape while the agent is still loading', async () => {
    getCoach.mockReturnValueOnce(new Promise(() => {}));
    const { onClose } = renderSheet();

    // The loading overlay is a layer of its own until the form's dialog takes over.
    expect(screen.getByRole('status', { name: 'Loading agent' })).toBeInTheDocument();
    await userEvent.setup().keyboard('{Escape}');
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('closes the load failure on Escape', async () => {
    getCoach.mockRejectedValueOnce(apiRefusal(404, { message: 'Coach coach-tempo not found' }));
    const { onClose } = renderSheet();

    const failure = await screen.findByRole('alertdialog');
    expect(failure).toContainElement(document.activeElement as HTMLElement);
    await userEvent.setup().keyboard('{Escape}');
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('closes the form on Escape once the agent has loaded', async () => {
    const { onClose } = renderSheet();
    expect(await screen.findByRole('dialog', { name: 'Edit Agent' })).toBeInTheDocument();

    await userEvent.setup().keyboard('{Escape}');
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('shows the load failure instead of an empty form', async () => {
    getCoach.mockRejectedValueOnce(apiRefusal(404, { message: 'Coach coach-tempo not found' }));
    renderSheet();

    expect(await screen.findByText("Couldn't load this agent")).toBeInTheDocument();
    expect(screen.getByText('Coach coach-tempo not found')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Edit Agent' })).not.toBeInTheDocument();
  });
});

describe('agent form → update request prompt', () => {
  it('sends the prompt it shows and not the stored instructions behind it', () => {
    const stored = { title: COACH_TITLE, system_prompt: 'Old.', instructions: 'Old.' } as Agent;
    const request = formDataToUpdateRequest({ ...coachToFormData(stored), system_prompt: 'New.' });

    expect(request.system_prompt).toBe('New.');
    expect('instructions' in request).toBe(false);
  });
});

describe('agent form → update request tool budget', () => {
  function filledForm(overrides: Partial<AgentFormData> = {}): AgentFormData {
    return {
      ...DEFAULT_COACH_FORM_DATA,
      title: COACH_TITLE,
      system_prompt: 'You are an expert marathon coach.',
      ...overrides,
    };
  }

  it('omits max_tool_iterations when the field is untouched', () => {
    const request = formDataToUpdateRequest(filledForm());

    expect(request.max_tool_iterations).toBeUndefined();
    expect('max_tool_iterations' in request).toBe(false);
    expect(request.title).toBe(COACH_TITLE);
  });

  it('sends max_tool_iterations when the user entered one', () => {
    const request = formDataToUpdateRequest(filledForm({ max_tool_iterations: 3 }));

    expect(request.max_tool_iterations).toBe(3);
  });

  it('sends an explicit null when the user cleared the box', () => {
    const request = formDataToUpdateRequest(filledForm({ max_tool_iterations: null }));

    // The key has to be PRESENT and null. Merely leaving it out is what the
    // untouched state does, and the server preserves an absent field — so an
    // omitted key would leave the agent's existing pin in place forever.
    expect('max_tool_iterations' in request).toBe(true);
    expect(request.max_tool_iterations).toBeNull();
  });

  it('carries data_requirements only while pre-fetch is enabled', () => {
    const enabled = formDataToUpdateRequest(
      filledForm({ prefetch_enabled: true, activity_count: 30, time_frame: '16w' }),
    );
    expect(enabled.data_requirements?.activities).toMatchObject({
      count: 30,
      time_frame: '16w',
      mode: 'summary',
    });

    const disabled = formDataToUpdateRequest(filledForm({ prefetch_enabled: false }));
    expect('data_requirements' in disabled).toBe(false);
  });
});
