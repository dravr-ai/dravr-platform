// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
//
// ABOUTME: Unit tests for StoreScreen component
// ABOUTME: Tests browsing, filtering, searching, install → hint → Open chat, team membership, fork-on-edit and the pick modes

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import StoreScreen from '../StoreScreen';
import { apiRefusal } from '../../test/apiRefusal';

// Mock the store API - define mock data inline to avoid hoisting issues
vi.mock('../../services/api', () => ({
  // The header's notifications bell reads the unread count.
  notificationsApi: { getUnreadCount: async () => ({ unread_count: 0 }) },
  storeApi: {
    browse: vi.fn().mockResolvedValue({
      agents: [
        {
          id: 'coach-1',
          title: 'Marathon Training Coach',
          description: 'A comprehensive marathon training program',
          category: 'training',
          tags: ['marathon', 'running', 'endurance'],
          sample_prompts: ['What should my weekly mileage be?'],
          token_count: 1200,
          install_count: 75,
          icon_url: null,
          published_at: '2024-01-15T00:00:00Z',
          author_id: 'author-123',
        },
        {
          id: 'coach-2',
          title: 'Nutrition Expert',
          description: 'Personalized nutrition advice',
          category: 'nutrition',
          tags: ['diet', 'macros', 'meal-planning'],
          sample_prompts: ['How many calories should I eat?'],
          token_count: 800,
          install_count: 120,
          icon_url: null,
          published_at: '2024-01-20T00:00:00Z',
          author_id: 'author-456',
        },
        {
          id: 'coach-3',
          title: 'Recovery Coach',
          description: 'Optimize your recovery',
          category: 'recovery',
          tags: ['sleep', 'stretching', 'rest'],
          sample_prompts: ['How long should I sleep?'],
          token_count: 600,
          install_count: 45,
          icon_url: null,
          published_at: '2024-01-25T00:00:00Z',
          author_id: 'author-789',
        },
      ],
      total: 3,
      metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
    }),
    search: vi.fn().mockResolvedValue({
      agents: [
        {
          id: 'coach-1',
          title: 'Marathon Training Coach',
          description: 'A comprehensive marathon training program',
          category: 'training',
          tags: ['marathon', 'running', 'endurance'],
          sample_prompts: ['What should my weekly mileage be?'],
          token_count: 1200,
          install_count: 75,
          icon_url: null,
          published_at: '2024-01-15T00:00:00Z',
          author_id: 'author-123',
        },
      ],
      query: 'marathon',
      metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
    }),
    get: vi.fn().mockResolvedValue({
      id: 'coach-1',
      title: 'Marathon Training Coach',
      description: 'A comprehensive marathon training program',
      category: 'training',
      tags: ['marathon', 'running', 'endurance'],
      sample_prompts: ['What should my weekly mileage be?'],
      system_prompt: 'You are an expert marathon coach...',
      token_count: 1200,
      install_count: 75,
      icon_url: null,
      published_at: '2024-01-15T00:00:00Z',
      created_at: '2024-01-10T00:00:00Z',
      author_id: 'author-123',
      publish_status: 'published',
      is_own: false,
    }),
    // Installing a system agent makes no copy: the response is the listing
    // itself, now on the athlete's team, with this install counted.
    install: vi.fn().mockResolvedValue({
      message: 'Coach installed successfully',
      agent: {
        id: 'coach-1',
        title: 'Marathon Training Coach',
        description: 'A comprehensive marathon training program',
        category: 'training',
        tags: ['marathon', 'running', 'endurance'],
        sample_prompts: ['What should my weekly mileage be?'],
        token_count: 1200,
        install_count: 76,
        icon_url: null,
        published_at: '2024-01-15T00:00:00Z',
        author_id: 'author-123',
        handle: 'marathon-training-coach',
      },
      metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
    }),
    uninstall: vi.fn().mockResolvedValue({
      message: 'Coach uninstalled successfully',
      source_agent_id: 'coach-1',
      metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
    }),
  },
  coachesApi: {
    list: vi.fn().mockResolvedValue({
      agents: [],
      total: 0,
      metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
    }),
    get: vi.fn(),
    update: vi.fn(),
    delete: vi.fn(),
    fork: vi.fn(),
  },
  chatApi: {
    createConversation: vi.fn().mockResolvedValue({ id: 'conv-new', title: 'Chat' }),
    openPersonalTopic: vi.fn().mockResolvedValue({
      conversation: { id: 'conv-personal', title: 'Marathon Coach', personal: true },
      divider: null,
    }),
    getPersonalConversation: vi.fn(),
  },
}));

import { storeApi, coachesApi, chatApi } from '../../services/api';
import { networkFailure } from '../../test/apiRefusal';

const metadata = () => ({ timestamp: new Date().toISOString(), api_version: '1.0' });

// A system agent on the athlete's team is the listing itself: same id, no
// `forked_from`, `is_assigned` set. Mirrors GET /api/agents on a live server.
const coach1OnTeam = {
  id: 'coach-1',
  title: 'Marathon Training Coach',
  description: 'A comprehensive marathon training program',
  system_prompt: 'You are an expert marathon coach...',
  category: 'training',
  tags: ['marathon', 'running', 'endurance'],
  token_count: 1200,
  is_favorite: false,
  use_count: 3,
  last_used_at: '2024-02-02T00:00:00Z',
  created_at: '2024-01-10T00:00:00Z',
  updated_at: '2024-01-10T00:00:00Z',
  is_system: true,
  visibility: 'public',
  is_assigned: true,
  handle: 'marathon-training-coach',
};

// The same system agent merely used, never added: still in the list, but not
// on the team.
const coach1UsedOnly = { ...coach1OnTeam, is_assigned: false };

// A copy exists only once the athlete edits: fresh id, `forked_from` pointing
// at the listing, the membership moved onto it.
const editedCopyOfCoach1 = {
  id: 'edited-copy-1',
  title: 'Marathon Training Coach',
  description: 'A comprehensive marathon training program',
  system_prompt: 'You are an expert marathon coach...',
  category: 'training',
  tags: ['marathon', 'running', 'endurance'],
  token_count: 1200,
  is_favorite: false,
  use_count: 0,
  last_used_at: null,
  created_at: '2024-02-01T00:00:00Z',
  updated_at: '2024-02-01T00:00:00Z',
  is_system: false,
  visibility: 'private',
  is_assigned: true,
  forked_from: 'coach-1',
  handle: 'marathon-training-coach',
};

const mockOnNavigate = vi.fn();

function renderStoreScreen(props: { ownCoachId?: string | null } = {}) {
  const queryClient = new QueryClient({
    defaultOptions: {
      queries: { retry: false },
      mutations: { retry: false },
    },
  });

  return render(
    <QueryClientProvider client={queryClient}>
      <StoreScreen onNavigate={mockOnNavigate} ownCoachId={props.ownCoachId} />
    </QueryClientProvider>
  );
}

/** Open the Marathon listing's detail view from the store grid. */
async function openMarathonListing(user: ReturnType<typeof userEvent.setup>) {
  const grid = await screen.findByTestId('store-coach-grid');
  await user.click(within(grid).getByText('Marathon Training Coach'));
}

describe('StoreScreen', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    // clearAllMocks keeps implementations, so re-establish the default of "no
    // agent installed" that the installed-state tests override.
    vi.mocked(coachesApi.list).mockResolvedValue({
      agents: [],
      total: 0,
      metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
    });
    vi.mocked(coachesApi.get).mockResolvedValue(editedCopyOfCoach1);
    vi.mocked(coachesApi.fork).mockResolvedValue(editedCopyOfCoach1);
    // An athlete with no thread of their own yet, unless a test gives them one.
    vi.mocked(chatApi.getPersonalConversation).mockResolvedValue(null);
    vi.mocked(chatApi.createConversation).mockResolvedValue({ id: 'conv-new', title: 'Chat' } as never);
  });

  describe('rendering', () => {
    it('should render the header with subtitle', async () => {
      renderStoreScreen();
      expect(screen.getByText('Find AI agents')).toBeInTheDocument();
    });

    it('should render the search input', async () => {
      renderStoreScreen();
      expect(screen.getByPlaceholderText('Search agents...')).toBeInTheDocument();
    });

    it('should render category filter buttons', async () => {
      renderStoreScreen();
      expect(screen.getByText('All')).toBeInTheDocument();
      expect(screen.getByText('Training')).toBeInTheDocument();
      expect(screen.getByText('Nutrition')).toBeInTheDocument();
      expect(screen.getByText('Recovery')).toBeInTheDocument();
    });

    it('should render sort options', async () => {
      renderStoreScreen();
      expect(screen.getByText('Popular')).toBeInTheDocument();
      expect(screen.getByText('Newest')).toBeInTheDocument();
      expect(screen.getByText('A-Z')).toBeInTheDocument();
    });

    it('should render agent cards after loading', async () => {
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
        expect(screen.getByText('Nutrition Expert')).toBeInTheDocument();
        expect(screen.getByText('Recovery Coach')).toBeInTheDocument();
      });
    });

    it('should display agent user counts', async () => {
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('75 users')).toBeInTheDocument();
        expect(screen.getByText('120 users')).toBeInTheDocument();
        expect(screen.getByText('45 users')).toBeInTheDocument();
      });
    });

    it('should display agent categories as badges', async () => {
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getAllByText('Training').length).toBeGreaterThan(0);
        expect(screen.getAllByText('Nutrition').length).toBeGreaterThan(0);
        expect(screen.getAllByText('Recovery').length).toBeGreaterThan(0);
      });
    });

    it('should display agent tags', async () => {
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('marathon')).toBeInTheDocument();
        expect(screen.getByText('running')).toBeInTheDocument();
        expect(screen.getByText('diet')).toBeInTheDocument();
      });
    });
  });

  describe('filtering', () => {
    it('should call browse with popular sort by default', async () => {
      renderStoreScreen();

      await waitFor(() => {
        expect(storeApi.browse).toHaveBeenCalledWith(
          expect.objectContaining({
            sort_by: 'popular',
          })
        );
      });
    });

    it('should filter by category when clicked', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
      });

      await user.click(screen.getByRole('button', { name: 'Training' }));

      await waitFor(() => {
        expect(storeApi.browse).toHaveBeenCalledWith(
          expect.objectContaining({
            category: 'training',
          })
        );
      });
    });

    it('should change sort when option is clicked', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
      });

      await user.click(screen.getByRole('button', { name: 'Newest' }));

      await waitFor(() => {
        expect(storeApi.browse).toHaveBeenCalledWith(
          expect.objectContaining({
            sort_by: 'newest',
          })
        );
      });
    });
  });

  describe('search', () => {
    it('should search agents when text is entered', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      const searchInput = screen.getByPlaceholderText('Search agents...');
      await user.type(searchInput, 'marathon');

      await waitFor(
        () => {
          expect(storeApi.search).toHaveBeenCalledWith('marathon', 50);
        },
        { timeout: 1000 }
      );
    });

    it('should clear search when X button is clicked', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      const searchInput = screen.getByPlaceholderText('Search agents...');
      await user.type(searchInput, 'marathon');

      await waitFor(() => {
        expect(searchInput).toHaveValue('marathon');
      });

      // Find and click clear button (it appears after typing)
      const buttons = screen.getAllByRole('button');
      const clearButton = buttons.find(
        (btn) => btn.querySelector('svg path[d*="6 18L18 6"]') !== null
      );
      if (clearButton) {
        await user.click(clearButton);
        await waitFor(() => {
          expect(searchInput).toHaveValue('');
        });
      }
    });
  });

  describe('navigation', () => {
    it('should open detail view when an agent card is clicked', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
      });

      await user.click(screen.getByText('Marathon Training Coach'));

      // Detail view should show the Add Agent button and System Prompt section
      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Add Agent' })).toBeInTheDocument();
      });
    });
  });

  describe('empty state', () => {
    it('should show empty state when no agents', async () => {
      vi.mocked(storeApi.browse).mockResolvedValueOnce({
        agents: [],
        total: 0,
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      });

      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Store is empty')).toBeInTheDocument();
      });
    });

    it('should show search empty state when no search results', async () => {
      vi.mocked(storeApi.search).mockResolvedValueOnce({
        agents: [],
        query: 'nonexistent',
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      });

      const user = userEvent.setup();
      renderStoreScreen();

      const searchInput = screen.getByPlaceholderText('Search agents...');
      await user.type(searchInput, 'nonexistent');

      await waitFor(
        () => {
          expect(screen.getByText('No agents found')).toBeInTheDocument();
        },
        { timeout: 1000 }
      );
    });
  });

  describe('failed store fetch', () => {
    it('should show a retry error state instead of the empty-store copy', async () => {
      vi.mocked(storeApi.browse).mockRejectedValueOnce(networkFailure());

      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText("Couldn't load the store")).toBeInTheDocument();
      });

      // The confident-but-wrong empty state must not be shown for a failure.
      expect(screen.queryByText('Store is empty')).not.toBeInTheDocument();
      expect(screen.queryByText('No published agents available yet')).not.toBeInTheDocument();
      // The catalogue's sentence, never axios's own English message.
      expect(screen.getByText('Network error. Check your connection.')).toBeInTheDocument();
      expect(screen.queryByText('Network Error')).not.toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Try Again' })).toBeInTheDocument();
    });

    it('should reload the agent grid when Try Again is clicked', async () => {
      vi.mocked(storeApi.browse).mockRejectedValueOnce(new Error('Network Error'));

      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Try Again' })).toBeInTheDocument();
      });

      await user.click(screen.getByRole('button', { name: 'Try Again' }));

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
        expect(screen.getByText('Nutrition Expert')).toBeInTheDocument();
      });
      expect(screen.queryByText("Couldn't load the store")).not.toBeInTheDocument();
    });
  });

  describe('no agent list of its own', () => {
    it('renders the catalogue straight under the search box, with no pinned agents', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({
        agents: [coach1OnTeam],
        total: 1,
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      });

      renderStoreScreen();

      expect(await screen.findByText('Nutrition Expert')).toBeInTheDocument();
      expect(screen.queryByRole('region', { name: /Your agents/ })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Create Agent' })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Import Agent' })).not.toBeInTheDocument();
    });
  });

  describe('post-install hint', () => {
    it('replaces the success banner with the hint that teaches /agent add @handle', async () => {
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Add Agent' }));

      const hint = await screen.findByTestId('post-install-hint');
      expect(hint).toHaveTextContent(
        'Use it in any chat: /agent add @marathon-training-coach — or mention @marathon-training-coach for one turn',
      );
      expect(storeApi.install).toHaveBeenCalledWith('coach-1');
      expect(screen.queryByText(/has been added to your agents/)).not.toBeInTheDocument();
    });

    it('Open chat with no thread yet opens the personal thread bound to the installed agent and routes Home', async () => {
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Add Agent' }));
      await screen.findByTestId('post-install-hint');

      await user.click(screen.getByRole('button', { name: 'Open chat' }));

      // Bound to the agent the install put on the team — the listing itself,
      // no copy — so the server posts the agent's welcome. It is the
      // athlete's first chat, so it becomes their personal thread.
      await waitFor(() => {
        expect(chatApi.openPersonalTopic).toHaveBeenCalledWith({ agent_id: 'coach-1' });
      });
      expect(chatApi.createConversation).not.toHaveBeenCalled();
      await waitFor(() => {
        expect(mockOnNavigate).toHaveBeenCalledWith('home/chat/conv-personal');
      });
      expect(screen.queryByTestId('post-install-hint')).not.toBeInTheDocument();
    });

    // carnet#1473: a chat with the new agent is its own thread beside the
    // personal one, which keeps the agent it has.
    it('Open chat with a personal thread opens a new conversation bound to the installed agent and routes Home', async () => {
      vi.mocked(chatApi.getPersonalConversation).mockResolvedValue({ id: 'conv-personal', personal: true } as never);
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Add Agent' }));
      await screen.findByTestId('post-install-hint');

      await user.click(screen.getByRole('button', { name: 'Open chat' }));

      await waitFor(() => {
        expect(chatApi.createConversation).toHaveBeenCalledWith({ agent_id: 'coach-1' });
      });
      expect(chatApi.openPersonalTopic).not.toHaveBeenCalled();
      await waitFor(() => {
        expect(mockOnNavigate).toHaveBeenCalledWith('home/chat/conv-new');
      });
      expect(screen.queryByTestId('post-install-hint')).not.toBeInTheDocument();
    });

    it('Open chat at the conversation cap says so and stays on the hint', async () => {
      vi.mocked(chatApi.getPersonalConversation).mockResolvedValue({ id: 'conv-personal', personal: true } as never);
      vi.mocked(chatApi.createConversation).mockRejectedValue({
        response: { status: 429, data: { details: { limit_type: 'max_active_conversations', limit: 20 } } },
      });
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Add Agent' }));
      await screen.findByTestId('post-install-hint');

      await user.click(screen.getByRole('button', { name: 'Open chat' }));

      expect(
        await screen.findByText(
          "You've reached your limit of 20 active conversations. Delete one from the sidebar to start a new chat.",
        ),
      ).toBeInTheDocument();
      expect(mockOnNavigate).not.toHaveBeenCalledWith(expect.stringMatching(/^home\/chat\//));
    });

    it('Open chat refused by the server shows its reason and stays on the hint', async () => {
      vi.mocked(chatApi.getPersonalConversation).mockResolvedValue({ id: 'conv-personal', personal: true } as never);
      vi.mocked(chatApi.createConversation).mockRejectedValueOnce(
        apiRefusal(400, { message: 'This agent is no longer available' }),
      );
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Add Agent' }));
      await screen.findByTestId('post-install-hint');

      await user.click(screen.getByRole('button', { name: 'Open chat' }));

      expect(await screen.findByRole('alert')).toHaveTextContent('This agent is no longer available');
      expect(screen.getByTestId('post-install-hint')).toBeInTheDocument();
      expect(mockOnNavigate).not.toHaveBeenCalledWith(expect.stringMatching(/^home\/chat\//));
    });

    it('Dismiss hides the hint and leaves the agent installed', async () => {
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Add Agent' }));
      await screen.findByTestId('post-install-hint');

      await user.click(screen.getByRole('button', { name: 'Dismiss' }));

      expect(screen.queryByTestId('post-install-hint')).not.toBeInTheDocument();
      expect(chatApi.openPersonalTopic).not.toHaveBeenCalled();
      expect(chatApi.createConversation).not.toHaveBeenCalled();
      expect(storeApi.uninstall).not.toHaveBeenCalled();
    });
  });

  describe('edit sheet', () => {
    it('forks a listing on the team on first edit and opens the sheet on the copy', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [coach1OnTeam], total: 1, metadata: metadata() });
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await user.click(await screen.findByRole('button', { name: 'Edit agent' }));

      expect(await screen.findByRole('heading', { name: 'Edit Agent' })).toBeInTheDocument();
      // The listing is not the athlete's to edit: the edit forks it, then
      // opens the editor on the copy the fork returned.
      expect(coachesApi.fork).toHaveBeenCalledWith('coach-1');
      expect(coachesApi.get).toHaveBeenCalledWith('edited-copy-1');
      expect(coachesApi.get).not.toHaveBeenCalledWith('coach-1');
      expect(screen.getByRole('button', { name: 'Delete this agent' })).toBeInTheDocument();
    });

    it('opens an already edited copy without forking again', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [editedCopyOfCoach1], total: 1, metadata: metadata() });
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await user.click(await screen.findByRole('button', { name: 'Edit agent' }));

      expect(await screen.findByRole('heading', { name: 'Edit Agent' })).toBeInTheDocument();
      expect(coachesApi.get).toHaveBeenCalledWith('edited-copy-1');
      expect(coachesApi.fork).not.toHaveBeenCalled();
    });

    it('surfaces a refused fork and opens no sheet', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [coach1OnTeam], total: 1, metadata: metadata() });
      vi.mocked(coachesApi.fork).mockRejectedValueOnce(apiRefusal(404, { message: 'Agent not found' }));
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await user.click(await screen.findByRole('button', { name: 'Edit agent' }));

      expect(await screen.findByRole('alert')).toHaveTextContent('Agent not found');
      expect(screen.queryByRole('heading', { name: 'Edit Agent' })).not.toBeInTheDocument();
      expect(coachesApi.get).not.toHaveBeenCalled();
    });

    it('offers no Edit agent on a listing the athlete has not installed', async () => {
      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await screen.findByRole('button', { name: 'Add Agent' });
      expect(screen.queryByRole('button', { name: 'Edit agent' })).not.toBeInTheDocument();
    });

    it('mounts the sheet for the ownCoachId route and hands the route back on close', async () => {
      const user = userEvent.setup();
      renderStoreScreen({ ownCoachId: 'edited-copy-1' });

      expect(await screen.findByRole('heading', { name: 'Edit Agent' })).toBeInTheDocument();
      expect(coachesApi.get).toHaveBeenCalledWith('edited-copy-1');

      await user.click(screen.getByRole('button', { name: 'Cancel' }));

      expect(mockOnNavigate).toHaveBeenCalledWith('discover');
    });
  });

  describe('installed state', () => {
    it('shows Remove for a store agent on the athlete\'s team', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [coach1OnTeam], total: 1, metadata: metadata() });

      const user = userEvent.setup();
      renderStoreScreen();

      await openMarathonListing(user);

      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Remove' })).toBeInTheDocument();
      });
      expect(screen.queryByRole('button', { name: 'Add Agent' })).not.toBeInTheDocument();
    });

    it('removes a membership by the listing id — there is no copy', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [coach1OnTeam], total: 1, metadata: metadata() });
      const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true);

      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await user.click(await screen.findByRole('button', { name: 'Remove' }));

      await waitFor(() => {
        expect(storeApi.uninstall).toHaveBeenCalledWith('coach-1');
      });

      confirmSpy.mockRestore();
    });

    it('removes an edited copy by the copy id, not the store listing id', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [editedCopyOfCoach1], total: 1, metadata: metadata() });
      const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true);

      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await user.click(await screen.findByRole('button', { name: 'Remove' }));

      await waitFor(() => {
        expect(storeApi.uninstall).toHaveBeenCalledWith('edited-copy-1');
      });

      confirmSpy.mockRestore();
    });

    it.each([
      ['the server\'s reason', apiRefusal(400, { code: 'InvalidInput', message: 'A coaching group runs this agent' }), 'A coaching group runs this agent'],
      ['the catalogue sentence when the server gives none', apiRefusal(400), 'Failed to remove agent'],
    ])('a refused removal shows %s and keeps the agent', async (_label, refusal, shown) => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [editedCopyOfCoach1], total: 1, metadata: metadata() });
      vi.mocked(storeApi.uninstall).mockRejectedValueOnce(refusal);
      const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValue(true);

      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);
      await user.click(await screen.findByRole('button', { name: 'Remove' }));

      expect(await screen.findByRole('alert')).toHaveTextContent(shown);
      expect(screen.getByRole('button', { name: 'Remove' })).toBeEnabled();

      confirmSpy.mockRestore();
    });

    it('offers neither Add, Remove nor Edit on the author\'s own listing', async () => {
      // The author's own published agent is on their team as their creation
      // (an owner membership), not as a Store install: nothing to add or remove.
      const ownCoach1 = { ...coach1OnTeam, is_system: false, visibility: 'private' };
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [ownCoach1], total: 1, metadata: metadata() });
      vi.mocked(storeApi.get).mockResolvedValueOnce({
        id: 'coach-1',
        title: 'Marathon Training Coach',
        description: 'A comprehensive marathon training program',
        category: 'training',
        tags: ['marathon', 'running', 'endurance'],
        sample_prompts: ['What should my weekly mileage be?'],
        system_prompt: 'You are an expert marathon coach...',
        token_count: 1200,
        install_count: 75,
        icon_url: null,
        published_at: '2024-01-15T00:00:00Z',
        created_at: '2024-01-10T00:00:00Z',
        author_id: null,
        publish_status: 'published',
        is_own: true,
      });

      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      expect(await screen.findByText('You are an expert marathon coach...')).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Add Agent' })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Remove' })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Edit agent' })).not.toBeInTheDocument();
    });

    it('shows Add Agent for a system agent the athlete has only used', async () => {
      // Usage keeps counters on a row that is not a membership: the agent is
      // listed but not on the team, so the listing is still to add.
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [coach1UsedOnly], total: 1, metadata: metadata() });

      const user = userEvent.setup();
      renderStoreScreen();
      await openMarathonListing(user);

      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Add Agent' })).toBeInTheDocument();
      });
      expect(screen.queryByRole('button', { name: 'Remove' })).not.toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Edit agent' })).not.toBeInTheDocument();
    });

    it('shows Add Agent when the listing is not on the team', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
      });
      await user.click(screen.getByText('Marathon Training Coach'));

      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Add Agent' })).toBeInTheDocument();
      });
      expect(screen.queryByRole('button', { name: 'Remove' })).not.toBeInTheDocument();
    });
  });

  describe('failed install', () => {
    it('should surface the server error instead of failing silently', async () => {
      vi.mocked(storeApi.install).mockRejectedValueOnce(
        apiRefusal(400, { message: 'Coach Marathon Training Coach is already installed' })
      );

      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
      });
      await user.click(screen.getByText('Marathon Training Coach'));

      await waitFor(() => {
        expect(screen.getByRole('button', { name: 'Add Agent' })).toBeInTheDocument();
      });
      await user.click(screen.getByRole('button', { name: 'Add Agent' }));

      expect(await screen.findByRole('alert')).toHaveTextContent(
        'Coach Marathon Training Coach is already installed',
      );
    });
  });

  describe('system prompt preview', () => {
    it('should clamp the preview with a line-clamp class Tailwind emits', async () => {
      const user = userEvent.setup();
      renderStoreScreen();

      await waitFor(() => {
        expect(screen.getByText('Marathon Training Coach')).toBeInTheDocument();
      });
      await user.click(screen.getByText('Marathon Training Coach'));

      const preview = await screen.findByText('You are an expert marathon coach...');
      const clampClass = Array.from(preview.classList).find((c) => c.startsWith('line-clamp-'));

      // Tailwind 3's default lineClamp scale is 1-6 and the project config does
      // not extend it, so anything outside that range is never emitted.
      expect(clampClass).toBeDefined();
      const clampLines = Number(clampClass?.replace('line-clamp-', ''));
      expect(clampLines).toBeGreaterThanOrEqual(1);
      expect(clampLines).toBeLessThanOrEqual(6);
    });
  });

  describe('details in the app language', () => {
    it('writes the token count and the publish date in French', async () => {
      const listing = await storeApi.get('coach-1');
      const original = vi.mocked(storeApi.get).getMockImplementation();
      // Midday UTC, so the calendar day is the same in every test runner's zone.
      vi.mocked(storeApi.get).mockResolvedValue({ ...listing, published_at: '2024-01-15T12:00:00Z' });
      await i18n.changeLanguage('fr');
      try {
        const user = userEvent.setup();
        renderStoreScreen();
        await openMarathonListing(user);

        expect(await screen.findByText('15 janv. 2024')).toBeInTheDocument();
        expect(screen.getByText(/^1\s200$/)).toBeInTheDocument();
        expect(screen.queryByText('1/15/2024')).not.toBeInTheDocument();
      } finally {
        await i18n.changeLanguage('en');
        vi.mocked(storeApi.get).mockImplementation(original!);
      }
    });

    // carnet#1212: the count picked its form with an inline `=== 1`, so a
    // listing nobody installed read « 0 utilisateurs ». countKey reads French
    // 0 and 1 in the singular.
    it('counts a listing\'s users in the French singular for 0 and 1', async () => {
      const original = vi.mocked(storeApi.browse).getMockImplementation();
      const page = await (original as () => ReturnType<typeof storeApi.browse>)();
      const [first, second, third] = page.agents;
      vi.mocked(storeApi.browse).mockResolvedValue({
        ...page,
        agents: [
          { ...first, install_count: 0 },
          { ...second, install_count: 1 },
          { ...third, install_count: 2 },
        ],
      });
      await i18n.changeLanguage('fr');
      try {
        renderStoreScreen();
        const counts = await screen.findAllByTestId('coach-install-count');
        expect(counts.map((node) => node.textContent)).toEqual(['0 utilisateur', '1 utilisateur', '2 utilisateurs']);
      } finally {
        await i18n.changeLanguage('en');
        vi.mocked(storeApi.browse).mockImplementation(original!);
      }
    });

    it('counts the open listing\'s users in the French singular for 0', async () => {
      const listing = await storeApi.get('coach-1');
      const original = vi.mocked(storeApi.get).getMockImplementation();
      vi.mocked(storeApi.get).mockResolvedValue({ ...listing, install_count: 0 });
      await i18n.changeLanguage('fr');
      try {
        const user = userEvent.setup();
        renderStoreScreen();
        await openMarathonListing(user);
        await waitFor(() =>
          expect(screen.getAllByTestId('coach-install-count').map((node) => node.textContent)).toContain(
            '0 utilisateur',
          ),
        );
      } finally {
        await i18n.changeLanguage('en');
        vi.mocked(storeApi.get).mockImplementation(original!);
      }
    });
  });

  describe('pick modes (the team step\'s sheets)', () => {
    function renderPicking(
      mode: 'pickTeam' | 'pickLead',
      props: { pickedIds?: string[]; onPick?: ReturnType<typeof vi.fn> } = {},
    ) {
      const onPick = props.onPick ?? vi.fn();
      const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      render(
        <QueryClientProvider client={queryClient}>
          <StoreScreen mode={mode} onPick={onPick} pickedIds={props.pickedIds} onNavigate={mockOnNavigate} />
        </QueryClientProvider>,
      );
      return onPick;
    }

    it('hands the listing back on Add to my team and installs nothing', async () => {
      const user = userEvent.setup();
      const onPick = renderPicking('pickTeam');
      const grid = await screen.findByTestId('store-coach-grid');
      const rows = within(grid).getAllByTestId('coach-card');
      await user.click(within(rows[1]).getByRole('button', { name: 'Add to my team' }));

      expect(onPick).toHaveBeenCalledTimes(1);
      expect(onPick.mock.calls[0][0]).toMatchObject({ id: 'coach-2', title: 'Nutrition Expert' });
      expect(storeApi.install).not.toHaveBeenCalled();
      expect(chatApi.openPersonalTopic).not.toHaveBeenCalled();
      expect(chatApi.createConversation).not.toHaveBeenCalled();
      expect(mockOnNavigate).not.toHaveBeenCalled();
      // A pick never opens the detail view.
      expect(screen.queryByText('You are an expert marathon coach...')).not.toBeInTheDocument();
    });

    it('drops the Discover header and bell: the sheet carries the title', async () => {
      renderPicking('pickTeam');
      await screen.findByTestId('store-coach-grid');
      expect(screen.queryByText('Find AI agents')).not.toBeInTheDocument();
      expect(screen.getByRole('searchbox', { name: /search/i })).toBeInTheDocument();
    });

    it('shows an agent already on the list, or already on the saved team, as on your team', async () => {
      vi.mocked(coachesApi.list).mockResolvedValue({ agents: [coach1OnTeam], total: 1, metadata: metadata() });
      renderPicking('pickTeam', { pickedIds: ['coach-3'] });
      const grid = await screen.findByTestId('store-coach-grid');
      const rows = within(grid).getAllByTestId('coach-card');
      await waitFor(() => expect(within(rows[0]).getByText('On your team')).toBeInTheDocument());
      expect(within(rows[0]).queryByRole('button')).not.toBeInTheDocument();
      expect(within(rows[2]).getByText('On your team')).toBeInTheDocument();
      expect(within(rows[1]).getByRole('button', { name: 'Add to my team' })).toBeInTheDocument();
    });

    it('offers every other agent to lead and marks the current lead', async () => {
      const user = userEvent.setup();
      const onPick = renderPicking('pickLead', { pickedIds: ['coach-1'] });
      const grid = await screen.findByTestId('store-coach-grid');
      const rows = within(grid).getAllByTestId('coach-card');
      expect(within(rows[0]).getByText('Leads your thread')).toBeInTheDocument();
      await user.click(within(rows[2]).getByRole('button', { name: 'Choose Recovery Coach to lead your thread' }));
      expect(onPick.mock.calls[0][0]).toMatchObject({ id: 'coach-3' });
      expect(storeApi.install).not.toHaveBeenCalled();
    });

    it('never offers an agent written for a human coach', async () => {
      const page = await storeApi.browse({});
      vi.mocked(storeApi.browse).mockResolvedValueOnce({
        ...page,
        agents: [...page.agents, { ...page.agents[0], id: 'roster', title: 'Roster Agent', tags: ['coach-tool'] }],
      });
      renderPicking('pickLead');
      await screen.findByTestId('store-coach-grid');
      expect(screen.getByText('Recovery Coach')).toBeInTheDocument();
      expect(screen.queryByText('Roster Agent')).not.toBeInTheDocument();
    });
  });
});
