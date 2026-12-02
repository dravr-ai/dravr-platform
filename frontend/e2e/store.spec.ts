// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Playwright E2E tests for Agent Store functionality.
// ABOUTME: Tests browsing, searching, filtering, viewing details, install → hint → Open chat, uninstall, and fork-on-edit.

import { test, expect, type Page } from '@playwright/test';
import { setupDashboardMocks, loginToDashboard } from './test-helpers';

// Mock store coach data
const mockStoreCoaches = [
  {
    id: 'store-coach-1',
    title: 'Marathon Training Coach',
    description: 'A comprehensive marathon training program with weekly schedules',
    category: 'training',
    tags: ['marathon', 'running', 'endurance'],
    sample_prompts: ['What should my weekly mileage be?', 'How do I taper for race day?'],
    token_count: 1200,
    install_count: 75,
    icon_url: null,
    published_at: '2024-01-15T00:00:00Z',
    author_id: 'author-123',
    handle: 'marathon-training-coach',
  },
  {
    id: 'store-coach-2',
    title: 'Nutrition Expert',
    description: 'Personalized nutrition advice and meal planning',
    category: 'nutrition',
    tags: ['diet', 'macros', 'meal-planning'],
    sample_prompts: ['How many calories should I eat?', 'What should I eat before a race?'],
    token_count: 800,
    install_count: 120,
    icon_url: null,
    published_at: '2024-01-20T00:00:00Z',
    author_id: 'author-456',
  },
  {
    id: 'store-coach-3',
    title: 'Recovery Coach',
    description: 'Optimize your recovery and prevent injuries',
    category: 'recovery',
    tags: ['sleep', 'stretching', 'rest'],
    sample_prompts: ['How long should I sleep?', 'What stretches help after running?'],
    token_count: 600,
    install_count: 45,
    icon_url: null,
    published_at: '2024-01-25T00:00:00Z',
    author_id: 'author-789',
  },
];

// Mock coach detail with system_prompt
const mockCoachDetail = {
  ...mockStoreCoaches[0],
  system_prompt:
    'You are an expert marathon training coach. Help athletes prepare for marathon races with personalized training plans based on their current fitness level and goals.',
  created_at: '2024-01-10T00:00:00Z',
  publish_status: 'published',
};

// The athlete's agent-list row for a store coach on their team, as
// GET /api/agents serialises it. Installing a system agent makes no copy: the
// row is the listing itself, `is_assigned` because it is on the team.
function membershipOf(storeCoach: (typeof mockStoreCoaches)[number]) {
  return {
    id: storeCoach.id,
    title: storeCoach.title,
    description: storeCoach.description,
    system_prompt: mockCoachDetail.system_prompt,
    category: storeCoach.category,
    tags: storeCoach.tags,
    sample_prompts: storeCoach.sample_prompts,
    token_count: storeCoach.token_count,
    is_favorite: false,
    use_count: 0,
    last_used_at: null as string | null,
    created_at: '2024-01-10T00:00:00Z',
    updated_at: '2024-01-10T00:00:00Z',
    is_system: true,
    visibility: 'public',
    is_assigned: true,
    forked_from: undefined as string | undefined,
    handle: storeCoach.handle,
  };
}

// A copy exists only once the athlete edits a coach on their team: a fresh id
// with `forked_from` pointing back at the listing, the membership moved onto it.
function editedCopyOf(storeCoach: (typeof mockStoreCoaches)[number]) {
  return {
    ...membershipOf(storeCoach),
    id: `edited-copy-of-${storeCoach.id}`,
    created_at: '2024-02-01T00:00:00Z',
    updated_at: '2024-02-01T00:00:00Z',
    is_system: false,
    visibility: 'private',
    forked_from: storeCoach.id as string | undefined,
    // The copy answers to its origin's catalogue handle.
    handle: storeCoach.handle,
  };
}

type TeamEntry = ReturnType<typeof membershipOf>;

async function setupStoreMocks(
  page: Page,
  options: { emptyStore?: boolean; installed?: string[]; edited?: string[]; failStore?: boolean } = {}
) {
  const { emptyStore = false, installed = [], edited = [], failStore = false } = options;
  // The athlete's team, as the server holds it: `installed` listings sit on
  // it as themselves, `edited` ones as the athlete's copy. An install adds a
  // membership, a fork swaps it for a copy, an uninstall removes the entry, so
  // the coach list and the installations endpoint answer the next fetch the
  // way the real server does.
  const team: TeamEntry[] = [
    ...mockStoreCoaches.filter((c) => installed.includes(c.id)).map(membershipOf),
    ...mockStoreCoaches.filter((c) => edited.includes(c.id)).map(editedCopyOf),
  ];

  // Set up base dashboard mocks for regular user
  await setupDashboardMocks(page, { role: 'user' });

  // "Open chat" on the post-install hint, for an athlete with no thread of
  // their own yet, opens a topic bound to the agent, which forges their
  // personal thread (carnet#840). One who has a thread gets a new
  // conversation beside it instead (carnet#1473).
  await page.route('**/api/chat/personal/topics', async (route) => {
    const { agent_id: agentId } = route.request().postDataJSON() as { agent_id?: string };
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      body: JSON.stringify({
        conversation: {
          id: 'conv-from-hint',
          title: 'Chat Aug 26 9:00 PM',
          model: null,
          total_tokens: 0,
          agent_id: agentId ?? null,
          channel_type: null,
          personal: true,
          created_at: '2026-08-26T21:00:00Z',
          updated_at: '2026-08-26T21:00:00Z',
          message_count: 0,
        },
        divider: null,
      }),
    });
  });

  // Mock user coaches endpoint (required for sidebar, and the source of the
  // `is_assigned` / `forked_from` mapping the store uses to recognize a coach
  // on the team). The regex also matches the `?include_hidden=true&personalize=true`
  // variant while leaving sub-paths like /api/agents/<id> to the mocks below.
  await page.route(/\/api\/agents(\?.*)?$/, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        agents: team,
        total: team.length,
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      }),
    });
  });

  // One agent of the athlete's own, as the edit sheet loads it.
  await page.route(/\/api\/agents\/[^/?]+$/, async (route) => {
    const pathId = new URL(route.request().url()).pathname.split('/').pop() ?? '';
    const entry = team.find((a) => a.id === pathId);
    if (route.request().method() !== 'GET' || !entry) {
      await route.fallback();
      return;
    }
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(entry) });
  });

  // The first edit of a coach on the team forks it: the copy replaces the
  // membership on the team and comes back 201, the way POST /api/agents/{id}/fork does.
  await page.route(/\/api\/agents\/[^/]+\/fork$/, async (route) => {
    const pathId = new URL(route.request().url()).pathname.split('/').slice(-2)[0] ?? '';
    const index = team.findIndex((a) => a.id === pathId);
    const source = mockStoreCoaches.find((c) => c.id === pathId);
    if (route.request().method() !== 'POST' || index === -1 || !source) {
      await route.fulfill({
        status: 404,
        contentType: 'application/json',
        body: JSON.stringify({ code: 'ResourceNotFound', message: 'The requested resource was not found' }),
      });
      return;
    }
    const copy = editedCopyOf(source);
    team.splice(index, 1, copy);
    await route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(copy) });
  });

  // Mock store installations endpoint (must come before /api/store/agents/*)
  await page.route('**/api/store/installations', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        agents: team,
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      }),
    });
  });


  // Mock store search endpoint
  await page.route('**/api/store/search**', async (route) => {
    const url = new URL(route.request().url());
    const query = url.searchParams.get('q') || '';

    const agents = emptyStore
      ? []
      : mockStoreCoaches.filter(
          (c) =>
            c.title.toLowerCase().includes(query.toLowerCase()) ||
            c.description.toLowerCase().includes(query.toLowerCase()) ||
            c.tags.some((t) => t.toLowerCase().includes(query.toLowerCase()))
        );

    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        agents,
        query,
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      }),
    });
  });

  // Mock individual coach detail and install/uninstall endpoints
  // This pattern matches /api/store/agents/{id} and /api/store/agents/{id}/install
  await page.route('**/api/store/agents/*/**', async (route) => {
    const url = route.request().url();
    const pathId = url.split('/api/store/agents/')[1]?.split('/')[0] ?? '';

    // Install takes the store listing id and rejects a second install,
    // whether the listing sits on the team as itself or as an edited copy.
    if (url.includes('/install') && route.request().method() === 'POST') {
      if (team.some((a) => a.id === pathId || a.forked_from === pathId)) {
        await route.fulfill({
          status: 400,
          contentType: 'application/json',
          body: JSON.stringify({
            code: 'InvalidInput',
            message: `Coach ${pathId} is already installed`,
          }),
        });
        return;
      }
      // A system agent goes on the team as itself — no copy — and the
      // response is the listing with this install counted.
      const source = mockStoreCoaches.find((c) => c.id === pathId);
      if (source) {
        team.push(membershipOf(source));
      }
      await route.fulfill({
        status: 201,
        contentType: 'application/json',
        body: JSON.stringify({
          message: 'Coach installed successfully',
          agent: source ? { ...source, install_count: source.install_count + 1 } : null,
          metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
        }),
      });
      return;
    }

    // Uninstall takes the team entry's id: the listing id for a membership,
    // the copy id for an edited copy. The server 404s on anything else —
    // including the listing id while the athlete holds a copy of it.
    if (url.includes('/install') && route.request().method() === 'DELETE') {
      const entry = team.find((a) => a.id === pathId);
      if (!entry) {
        await route.fulfill({
          status: 404,
          contentType: 'application/json',
          body: JSON.stringify({
            code: 'ResourceNotFound',
            message: 'The requested resource was not found',
          }),
        });
        return;
      }
      team.splice(team.indexOf(entry), 1);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          message: 'Coach uninstalled successfully',
          source_agent_id: entry.forked_from ?? entry.id,
          metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
        }),
      });
      return;
    }

    await route.continue();
  });

  // Mock individual coach GET endpoint (must be separate for single segment match)
  await page.route(/\/api\/store\/agents\/[^/]+$/, async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(mockCoachDetail),
    });
  });

  // Mock store browse endpoint (handles query params)
  await page.route(/\/api\/store\/agents(\?.*)?$/, async (route) => {
    if (failStore) {
      await route.fulfill({
        status: 500,
        contentType: 'application/json',
        body: JSON.stringify({
          code: 'InternalError',
          message: 'Store listing query failed',
        }),
      });
      return;
    }

    const url = new URL(route.request().url());
    const category = url.searchParams.get('category');
    const sortBy = url.searchParams.get('sort_by');

    let agents = emptyStore ? [] : [...mockStoreCoaches];

    // Apply category filter
    if (category && category !== 'all') {
      agents = agents.filter((c) => c.category === category);
    }

    // Apply sort
    if (sortBy === 'newest') {
      agents.sort((a, b) => new Date(b.published_at).getTime() - new Date(a.published_at).getTime());
    } else if (sortBy === 'title') {
      agents.sort((a, b) => a.title.localeCompare(b.title));
    } else {
      // Default: popular (by install_count)
      agents.sort((a, b) => b.install_count - a.install_count);
    }

    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        agents,
        next_cursor: null,
        has_more: false,
        metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
      }),
    });
  });
}

test.describe('Agent Store Access', () => {
  test('displays Discover button in sidebar', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });

    // Should see Discover button in sidebar
    await expect(page.getByRole('button', { name: 'Discover', exact: true })).toBeVisible({ timeout: 5000 });
  });

  test('opens the Agent Store when the button is clicked', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });

    // Click Discover button
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    // Should see the store header. The description is a translated string
    // now, so the assertion goes through the header's testid and pins the
    // English copy the suite runs in.
    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
  });
});

test.describe('Agent Store Browse', () => {
  test('displays coaches in store', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    // Wait for store to load
    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });

    // Should display coach cards
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });
    await expect(page.getByText('Nutrition Expert')).toBeVisible();
    await expect(page.getByText('Recovery Coach')).toBeVisible();
  });

  test('displays coach user counts', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Should display user counts
    await expect(page.getByText('75 users')).toBeVisible();
    await expect(page.getByText('120 users')).toBeVisible();
    await expect(page.getByText('45 users')).toBeVisible();
  });

  test('displays coach category badges', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Should display category badges
    await expect(page.getByText('training').first()).toBeVisible();
    await expect(page.getByText('nutrition').first()).toBeVisible();
    await expect(page.getByText('recovery').first()).toBeVisible();
  });

  test('displays coach tags', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Should display tags
    await expect(page.getByText('marathon', { exact: true })).toBeVisible();
    await expect(page.getByText('running', { exact: true })).toBeVisible();
    await expect(page.getByText('diet', { exact: true })).toBeVisible();
  });

  test('displays end-of-list indicator when all coaches are shown', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Mock returns has_more: false, so end-of-list indicator should appear
    await expect(page.getByText("You've seen all agents")).toBeVisible({ timeout: 5000 });
  });

  test('shows empty state when store is empty', async ({ page }) => {
    await setupStoreMocks(page, { emptyStore: true });
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    // Should show empty state
    await expect(page.getByText('Store is empty')).toBeVisible({ timeout: 10000 });
  });
});

test.describe('Agent Store Pagination', () => {
  test('loads more coaches on scroll with cursor pagination', async ({ page }) => {
    // Mock coaches for pagination - first page and second page. Discover has
    // no pinned coaches above the grid, so the first page has to be tall
    // enough on its own to keep the sentinel below the fold: a page that fits
    // the viewport is paged in the moment it renders, and the scroll this
    // test exercises never happens.
    const fillerCoaches = Array.from({ length: 16 }, (slot, index) => ({
      ...mockStoreCoaches[1],
      id: `store-coach-filler-${index}`,
      title: `Catalogue Coach ${index + 1}`,
    }));
    const page1Coaches = [...mockStoreCoaches.slice(0, 2), ...fillerCoaches];
    const page2Coach = mockStoreCoaches[2];

    // Set up base dashboard mocks
    await setupDashboardMocks(page, { role: 'user' });

    // Mock user coaches endpoint
    await page.route('**/api/agents', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ agents: [], total: 0 }),
      });
    });

    // Mock store installations endpoint
    await page.route('**/api/store/installations', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          agents: [],
          metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
        }),
      });
    });


    // Track requests to verify cursor is sent
    let requestCount = 0;

    // Mock store browse endpoint with cursor pagination
    await page.route(/\/api\/store\/agents(\?.*)?$/, async (route) => {
      const url = new URL(route.request().url());
      const cursor = url.searchParams.get('cursor');
      requestCount++;

      if (!cursor) {
        // First page - return first 2 coaches with cursor
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            agents: page1Coaches,
            next_cursor: 'test-cursor-page-2',
            has_more: true,
            metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
          }),
        });
      } else {
        // Second page - return last coach with no more
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            agents: [page2Coach],
            next_cursor: null,
            has_more: false,
            metadata: { timestamp: new Date().toISOString(), api_version: '1.0' },
          }),
        });
      }
    });

    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });

    // Should display first page coaches
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });
    await expect(page.getByText('Nutrition Expert')).toBeVisible();

    // Bring the sentinel into view to trigger infinite scroll. Discover scrolls
    // inside its own pane — the filters and grid share one scroll container —
    // so the window itself never moves.
    await page.getByText('Scroll for more').scrollIntoViewIfNeeded();

    // Wait for second page to load
    await page.waitForTimeout(1000);

    // Should now also display the third coach from page 2
    await expect(page.getByText('Recovery Coach')).toBeVisible({ timeout: 5000 });

    // Verify multiple requests were made (initial + pagination)
    expect(requestCount).toBeGreaterThanOrEqual(2);
  });
});

test.describe('Agent Store Filtering', () => {
  test('displays category filter buttons', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });

    // Should display category filters (use exact: true to avoid matching coach cards)
    await expect(page.getByRole('button', { name: 'All', exact: true })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Training', exact: true })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Nutrition', exact: true })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Recovery', exact: true })).toBeVisible();
  });

  test('filters by category when clicked', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Click Training filter (use exact: true to avoid matching coach cards)
    await page.getByRole('button', { name: 'Training', exact: true }).click();

    await page.waitForTimeout(500);

    // Should show only training coach
    await expect(page.getByText('Marathon Training Coach')).toBeVisible();
  });

  test('displays sort options', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });

    // Should display sort options
    await expect(page.getByRole('button', { name: 'Popular' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Newest' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'A-Z' })).toBeVisible();
  });

  test('changes sort when option is clicked', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Click Newest sort
    await page.getByRole('button', { name: 'Newest' }).click();

    await page.waitForTimeout(500);

    // Agents should be displayed (sorted by newest, but we just verify they're still visible)
    await expect(page.getByText('Recovery Coach')).toBeVisible();
  });
});

test.describe('Agent Store Search', () => {
  test('displays search input', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByPlaceholder('Search agents...')).toBeVisible({ timeout: 10000 });
  });

  test('searches coaches when text is entered', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Type in search
    await page.getByPlaceholder('Search agents...').fill('marathon');

    // Wait for debounced search
    await page.waitForTimeout(500);

    // Should show marathon coach
    await expect(page.getByText('Marathon Training Coach')).toBeVisible();
  });

  test('shows no results message for non-matching search', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);

    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Type in search that won't match
    await page.getByPlaceholder('Search agents...').fill('nonexistent');

    // Wait for debounced search
    await page.waitForTimeout(500);

    // Should show no results message
    await expect(page.getByText('No agents found')).toBeVisible({ timeout: 5000 });
  });
});

test.describe('Agent Store Detail View', () => {
  test('opens coach detail when card is clicked', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Click on coach card to open detail view
    await page.getByText('Marathon Training Coach').click();

    // Should show the Add Agent button in detail view
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });
  });

  test('displays coach details', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Click on coach to see detail
    await page.getByText('Marathon Training Coach').click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });

    // Should display coach details
    await expect(page.getByText('Sample Prompts')).toBeVisible();
    await expect(page.getByText('System Prompt')).toBeVisible();
    await expect(page.getByText('Details')).toBeVisible();
    await expect(page.getByText('Token Count')).toBeVisible();
  });

  test('displays system prompt preview text', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Click on coach to see detail
    await page.getByText('Marathon Training Coach').click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });

    // Should display the system prompt text preview content
    await expect(page.getByText('System Prompt')).toBeVisible();
    await expect(page.getByText(/expert marathon training coach/i)).toBeVisible();
  });

  test('displays token count value in details section', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Click on coach to see detail
    await page.getByText('Marathon Training Coach').click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });

    // Should display token count label and value
    await expect(page.getByText('Token Count')).toBeVisible();
    await expect(page.getByText('1,200')).toBeVisible();
  });

  test('back button returns to store browse', async ({ page }) => {
    await setupStoreMocks(page);
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    // An installed agent is pinned above the store too; open the listing.
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });
    await listing.click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });

    // Click back button
    await page.getByRole('button', { name: 'Back to Store' }).click();

    // Should return to store browse view - use h2 heading specifically to avoid matching both h1 and h2
    await expect(page.getByTestId('tab-header-description')).toHaveText('Find AI agents', { timeout: 5000 });
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 5000 });
  });
});

test.describe('Agent Store Add/Remove', () => {
  test('shows Add button for an agent not in the library', async ({ page }) => {
    await setupStoreMocks(page, { installed: [] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    // An installed agent is pinned above the store too; open the listing.
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });
    await listing.click();

    // Should show the Add Agent button
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });
  });

  test('adds the agent when Add is clicked', async ({ page }) => {
    await setupStoreMocks(page, { installed: [] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Navigate to detail view and click Add
    await page.getByText('Marathon Training Coach').click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });
    await page.getByRole('button', { name: 'Add Agent' }).click();

    // Installing ends with the hint, not a banner
    await expect(page.getByTestId('post-install-hint')).toBeVisible({ timeout: 5000 });
  });

  test('shows the post-install hint that teaches /agent add @handle', async ({ page }) => {
    await setupStoreMocks(page, { installed: [] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Navigate to detail view and install
    await page.getByText('Marathon Training Coach').click();
    await page.getByRole('button', { name: 'Add Agent' }).click();

    // The hint names the command and the mention, with the agent's own handle
    const hint = page.getByTestId('post-install-hint');
    await expect(hint).toBeVisible({ timeout: 5000 });
    await expect(hint).toContainText('Use it in any chat: /agent add @marathon-training-coach');
    await expect(hint).toContainText('or mention @marathon-training-coach for one turn');
    await expect(page.getByText(/has been added to your agents/)).toHaveCount(0);

    // Dismiss hides it and leaves the agent installed. By test id: the
    // connect-provider banner above the pane carries its own "Dismiss".
    await page.getByTestId('post-install-dismiss').click();
    await expect(hint).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });
  });

  test('shows Remove button for an agent in the library', async ({ page }) => {
    // Mock with store-coach-1 already installed
    await setupStoreMocks(page, { installed: ['store-coach-1'] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    // An installed agent is pinned above the store too; open the listing.
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });
    await listing.click();

    // Wait for detail view to fully load (indicated by System Prompt section)
    await expect(page.getByText('System Prompt')).toBeVisible({ timeout: 5000 });

    // Should show Remove button since the agent is installed (longer timeout for queries to complete)
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });
  });

  test('shows confirmation dialog when Remove is clicked', async ({ page }) => {
    await setupStoreMocks(page, { installed: ['store-coach-1'] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    // An installed agent is pinned above the store too; open the listing.
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });
    await listing.click();

    // Wait for detail view to fully load
    await expect(page.getByText('System Prompt')).toBeVisible({ timeout: 5000 });
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });

    // Set up dialog listener before clicking
    let dialogMessage = '';
    page.on('dialog', async (dialog) => {
      dialogMessage = dialog.message();
      await dialog.dismiss(); // Dismiss for this test
    });

    // Click Remove
    await page.getByRole('button', { name: 'Remove' }).click();

    // Should have shown confirmation dialog
    await page.waitForTimeout(500);
    expect(dialogMessage).toContain('Remove Agent');
  });

  test('removes the agent when confirmed', async ({ page }) => {
    await setupStoreMocks(page, { installed: ['store-coach-1'] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    // An installed agent is pinned above the store too; open the listing.
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });
    await listing.click();

    // Wait for detail view to fully load
    await expect(page.getByText('System Prompt')).toBeVisible({ timeout: 5000 });
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });

    // Accept dialog when shown
    page.on('dialog', async (dialog) => {
      await dialog.accept();
    });

    // Click Remove
    await page.getByRole('button', { name: 'Remove' }).click();

    // Should show success message
    await expect(page.getByText(/has been removed from your library/)).toBeVisible({ timeout: 5000 });
  });

  test('uninstall of a membership addresses the store listing id — there is no copy', async ({ page }) => {
    await setupStoreMocks(page, { installed: ['store-coach-1'] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });

    await listing.click();
    await expect(page.getByText('System Prompt')).toBeVisible({ timeout: 5000 });
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });

    const deleteUrls: string[] = [];
    page.on('request', (request) => {
      if (request.method() === 'DELETE' && request.url().includes('/install')) {
        deleteUrls.push(request.url());
      }
    });
    page.on('dialog', async (dialog) => {
      await dialog.accept();
    });

    await page.getByRole('button', { name: 'Remove' }).click();
    await expect(page.getByText(/has been removed from your library/)).toBeVisible({ timeout: 5000 });

    expect(deleteUrls).toHaveLength(1);
    expect(deleteUrls[0]).toContain('/api/store/agents/store-coach-1/install');
  });

  test('uninstall of an edited copy addresses the copy id, not the store listing id', async ({ page }) => {
    await setupStoreMocks(page, { edited: ['store-coach-1'] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    const listing = page.getByTestId('store-coach-grid').getByText('Marathon Training Coach');
    await expect(listing).toBeVisible({ timeout: 10000 });

    await listing.click();
    await expect(page.getByText('System Prompt')).toBeVisible({ timeout: 5000 });
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });

    const deleteUrls: string[] = [];
    page.on('request', (request) => {
      if (request.method() === 'DELETE' && request.url().includes('/install')) {
        deleteUrls.push(request.url());
      }
    });
    page.on('dialog', async (dialog) => {
      await dialog.accept();
    });

    await page.getByRole('button', { name: 'Remove' }).click();
    await expect(page.getByText(/has been removed from your library/)).toBeVisible({ timeout: 5000 });

    expect(deleteUrls).toHaveLength(1);
    expect(deleteUrls[0]).toContain('/api/store/agents/edited-copy-of-store-coach-1/install');
  });
});

test.describe('Agent Store Failures', () => {
  test('shows a retry error state when the store request fails', async ({ page }) => {
    await setupStoreMocks(page, { failStore: true });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    // The app's QueryClient keeps React Query's default 3 retries with
    // exponential backoff, so the terminal error state lands ~7s after the
    // first failure
    await expect(page.getByText("Couldn't load the store")).toBeVisible({ timeout: 30000 });

    // A failed request must not claim the store has no published coaches
    await expect(page.getByText('Store is empty')).toHaveCount(0);
    await expect(page.getByText('No published agents available yet')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Try Again' })).toBeVisible();
  });

  test('surfaces a failed install instead of showing nothing', async ({ page }) => {
    await setupStoreMocks(page, { installed: [] });
    // Registered after setupStoreMocks so it wins over the success handler
    await page.route('**/api/store/agents/store-coach-1/install', async (route) => {
      if (route.request().method() === 'POST') {
        await route.fulfill({
          status: 400,
          contentType: 'application/json',
          body: JSON.stringify({
            code: 'InvalidInput',
            message: 'Coach Marathon Training Coach is already installed',
          }),
        });
        return;
      }
      await route.continue();
    });

    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    await page.getByText('Marathon Training Coach').click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });
    await page.getByRole('button', { name: 'Add Agent' }).click();

    // The banner carries the server's own reason, so the failure is visible
    // rather than a spinner that stops
    await expect(page.getByText('Coach Marathon Training Coach is already installed')).toBeVisible({ timeout: 5000 });
    await expect(page.getByTestId('post-install-hint')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible();
  });
});

test.describe('Agent Store Navigation', () => {
  test('Open chat on the hint, with no thread yet, opens the athlete\'s personal thread bound to the installed agent and lands on it', async ({ page }) => {
    await setupStoreMocks(page, { installed: [] });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await expect(page.getByText('Marathon Training Coach')).toBeVisible({ timeout: 10000 });

    // Navigate to detail view and install
    await page.getByText('Marathon Training Coach').click();
    await expect(page.getByRole('button', { name: 'Add Agent' })).toBeVisible({ timeout: 5000 });
    await page.getByRole('button', { name: 'Add Agent' }).click();
    await expect(page.getByTestId('post-install-hint')).toBeVisible({ timeout: 5000 });

    const opened = page.waitForRequest(
      (request) => request.method() === 'POST' && request.url().includes('/api/chat/personal/topics'),
    );
    await page.getByTestId('post-install-open-chat').click();
    // Bound to the agent the install put on the team — the listing itself, no
    // copy — so the server posts the agent's welcome. The athlete's first
    // chat becomes their personal thread.
    expect((await opened).postDataJSON()).toEqual({ agent_id: mockStoreCoaches[0].id });

    // The athlete's thread on Home is the route: Discover has no agent list to return to.
    await expect(page).toHaveURL(/#home\/chat\/conv-from-hint$/, { timeout: 10000 });
    await expect(page.getByTestId('post-install-hint')).toHaveCount(0);
  });

  // carnet#1473: the personal thread keeps its own agent; the new one gets a
  // conversation of its own.
  test('Open chat on the hint, with a personal thread, opens a new conversation bound to the installed agent and lands on it', async ({ page }) => {
    await setupStoreMocks(page, { installed: [] });
    const personal = {
      id: 'conv-personal',
      title: 'Dravr',
      agent_id: null,
      group_id: null,
      personal: true,
      message_count: 4,
      unread_count: 0,
      created_at: '2026-08-20T10:00:00Z',
      updated_at: '2026-08-20T10:00:00Z',
    };
    const created: Array<Record<string, unknown>> = [];
    const topics: string[] = [];
    await page.route('**/api/chat/personal/topics', async (route) => {
      topics.push(route.request().url());
      await route.fallback();
    });
    await page.route(/\/api\/chat\/conversations(\?.*)?$/, async (route, request) => {
      if (request.method() === 'POST') {
        const body = request.postDataJSON() as Record<string, unknown>;
        created.push(body);
        await route.fulfill({
          status: 201,
          contentType: 'application/json',
          body: JSON.stringify({ ...personal, id: 'conv-marathon', personal: false, agent_id: body.agent_id, message_count: 1 }),
        });
        return;
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ conversations: [personal], total: 1, limit: 50, offset: 0 }),
      });
    });
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();
    await page.getByText('Marathon Training Coach').click();
    await page.getByRole('button', { name: 'Add Agent' }).click();
    await expect(page.getByTestId('post-install-hint')).toBeVisible({ timeout: 5000 });

    await page.getByTestId('post-install-open-chat').click();

    await expect(page).toHaveURL(/#home\/chat\/conv-marathon$/, { timeout: 10000 });
    expect(created).toEqual([{ agent_id: mockStoreCoaches[0].id }]);
    expect(topics).toHaveLength(0);
  });

  test('the first Edit agent forks the listing on the team, and Remove then removes the copy', async ({ page }) => {
    // Start with the agent on the team as itself: no copy yet
    await setupStoreMocks(page, { installed: ['store-coach-1'] });
    const copy = editedCopyOf(mockStoreCoaches[0]);
    await loginToDashboard(page);
    await page.waitForSelector('main', { timeout: 10000 });
    await page.getByRole('button', { name: 'Discover', exact: true }).click();

    // Discover keeps no agent list of its own: no pinned section, no
    // "View My Agents", only the catalogue.
    await expect(page.getByRole('region', { name: /Your agents/ })).toHaveCount(0);
    await expect(page.getByText('View My Agents')).toHaveCount(0);

    // A listing on the team can be edited from here: the first edit forks it
    // into the athlete's own copy and opens the editor on that copy.
    await page.getByTestId('store-coach-grid').getByText('Marathon Training Coach').click();
    await expect(page.getByText('System Prompt')).toBeVisible({ timeout: 5000 });
    await expect(page.getByRole('button', { name: 'Edit agent' })).toBeVisible({ timeout: 10000 });
    const forked = page.waitForRequest(
      (request) => request.method() === 'POST' && request.url().includes('/api/agents/store-coach-1/fork'),
    );
    const loadedCopy = page.waitForRequest(
      (request) => request.method() === 'GET' && request.url().endsWith(`/api/agents/${copy.id}`),
    );
    await page.getByRole('button', { name: 'Edit agent' }).click();
    await forked;
    await loadedCopy;
    await expect(page.getByRole('heading', { name: 'Edit Agent' })).toBeVisible({ timeout: 5000 });
    await expect(page.getByPlaceholder('e.g., Marathon Training Agent')).toHaveValue('Marathon Training Coach');
    await expect(page.getByRole('button', { name: 'Delete this agent' })).toBeVisible();
    await page.getByRole('button', { name: 'Cancel' }).click();
    await expect(page.getByRole('heading', { name: 'Edit Agent' })).toBeHidden();

    // The membership moved onto the copy, so Remove now uninstalls the copy.
    await expect(page.getByRole('button', { name: 'Remove' })).toBeVisible({ timeout: 10000 });
    page.on('dialog', async (dialog) => {
      await dialog.accept();
    });
    const removed = page.waitForRequest(
      (request) => request.method() === 'DELETE' && request.url().includes('/install'),
    );
    await page.getByRole('button', { name: 'Remove' }).click();

    expect((await removed).url()).toContain(`/api/store/agents/${copy.id}/install`);
    await expect(page.getByText(/has been removed from your library/)).toBeVisible({ timeout: 5000 });
  });
});
