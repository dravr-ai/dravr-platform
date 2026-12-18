// ABOUTME: Asserts web implements every surface the shared registry declares for it
// ABOUTME: Mounts the real Dashboard at each declared route and the real chat renderer on each declared block

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, act, within, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type { ReplyBlock } from '@pierre/shared-types';
import { SURFACE_CAPABILITIES, USER_SURFACES } from '@pierre/shared-constants';
import Dashboard from '../components/Dashboard';
import MessageItem from '../components/chat/MessageItem';
import { ToastProvider } from '../components/ui';
import type { Message } from '../components/chat/types';

/**
 * Without this test the registry's routes were enforced by nobody: a route
 * could be declared, linked from a notification, and simply not exist.
 *
 * It checks the app against the single registry: adding a surface means
 * editing the registry first, and this says whether the app has caught up.
 *
 * It mounts the Dashboard at each route and the renderer on each block. A
 * search of their source for `activeTab === '<route>'` and `case '<kind>':`
 * passes a route the build gates out and an arm that draws nothing, and fails
 * on a rename.
 */
const auth = vi.hoisted(() => ({ role: 'user' }));

/**
 * What the Dashboard mounts at each declared web route, replaced by a marker.
 * The surfaces themselves have their own tests; this one asks only whether
 * the route reaches one. A route the registry gains needs its entry here,
 * which is the point: someone has to say what serves it.
 */
const SERVED_BY: Record<string, string> = {
  home: 'surface-home',
  plan: 'surface-plan',
  chat: 'surface-chat',
  discover: 'surface-discover',
  notifications: 'surface-notifications',
  'whats-new': 'surface-whats-new',
  usage: 'surface-usage',
  users: 'surface-users',
};

// Home is PersonalChat; the Groups tab (`chat`) is ChatTab.
vi.mock('../components/home/Home', () => ({ HomeBriefing: () => null }));
vi.mock('../components/home/TodayPeek', () => ({ TodayPeek: () => null }));
vi.mock('../components/home/PersonalChat', () => ({ default: () => <div data-testid="surface-home" /> }));
vi.mock('../components/ChatTab', () => ({ default: () => <div data-testid="surface-chat" /> }));
// The athlete's own plan (carnet#1843), loaded with its strings.
vi.mock('../components/plan/PlanPage', () => ({ default: () => <div data-testid="surface-plan" /> }));
// Home opens on the latest personal thread; these specs assert nothing about
// which one, and no #chat link here names a thread the list knows.
vi.mock('../hooks/useConversationList', () => ({
  usePersonalConversation: () => ({ id: null, isLoading: false }),
  useConversationScope: () => null,
}));

vi.mock('../components/StoreScreen', () => ({ default: () => <div data-testid="surface-discover" /> }));
vi.mock('../components/notifications/NotificationsPanel', () => ({
  default: () => <div data-testid="surface-notifications" />,
}));
vi.mock('../components/BillingPage', () => ({ default: () => <div data-testid="surface-usage" /> }));
// What's new answers for its own flag (carnet#2016); here, only that the route reaches it.
vi.mock('../components/whats-new/WhatsNewPage', () => ({ default: () => <div data-testid="surface-whats-new" /> }));
vi.mock('../components/UserManagement', () => ({ default: () => <div data-testid="surface-users" /> }));

// Usage is the registry's one runtime-gated row: useBillingSurface offers it
// while the server's billing switch is on (`open` on GET /api/billing/plans) or
// to an account that holds a subscription. The registry is checked whole with
// billing open; the closed states have their own tests below. The real hook
// reads these two answers; useBillingSurface.test.tsx tests it alone.
const gate = vi.hoisted(() => ({ open: true, subscribed: false }));

vi.mock('../components/dashboard/index', () => ({
  ConversationList: () => null,
  useUnreadConversationsCount: () => 0,
  usePendingUsersCount: () => 0,
  useStoreStatsPendingCount: () => 0,
}));
vi.mock('../hooks/useNotifications', () => ({
  useUnreadCount: () => ({ unreadCount: 0, isLoading: false }),
}));
vi.mock('../components/ConnectProviderBanner', () => ({ ConnectProviderBanner: () => null }));
vi.mock('../hooks/useAuth', () => ({
  useAuth: () => ({
    user: { id: 'u-1', email: 'alice@acme.com', display_name: 'Alice', role: auth.role },
    logout: vi.fn(),
    isAuthenticated: true,
    isLoading: false,
  }),
}));
vi.mock('../services/api', () => ({
  // Read by the shared hook bindings at import; this spec asserts nothing they fetch.
  featureFlagsApi: {},
  // The Usage gate's two reads (useBillingSurface).
  billingApi: {
    getPlans: async () => ({ open: gate.open, plans: [], currency: 'usd', currencies: ['usd'], launch_ends_on: null }),
    getSubscription: async () => (gate.subscribed ? { id: 'sub-1', status: 'active' } : null),
  },
  // The consent switch reads the account's answer and the provider cards' names.
  oauthApi: {
    getAiConsent: async () => false,
    getProvidersStatus: async () => ({ providers: [] }),
  },
}));
vi.mock('../services/analytics', () => ({ track: vi.fn() }));

async function renderDashboardAt(hash: string, role: string) {
  auth.role = role;
  window.history.replaceState(null, '', hash === '' ? '/' : `/#${hash}`);
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  await act(async () => {
    render(
      <QueryClientProvider client={queryClient}>
        <Dashboard />
      </QueryClientProvider>,
    );
  });
}

const CHAT_MESSAGE: Message = {
  id: 'msg-1',
  role: 'assistant',
  content: 'Your load is climbing.',
  created_at: '2026-08-24T10:00:00Z',
};

const SCENE_BLOCKS = JSON.stringify([
  {
    kind: 'chart',
    view_box: { x: 0, y: 0, width: 320, height: 180 },
    nodes: [],
    legend: [],
    title: 'Weekly volume',
    source_tool: 'get_activities',
  },
]);

/**
 * One reply per block kind, and what the athlete must be able to see of it.
 *
 * `scene` is drawn where the prose's own marker puts it, so its reply carries
 * the prose that positions it. `notice` is the one kind the message draws
 * nothing for by decision — the conversation's usage banner owns it — so what
 * is asserted is that the reply around it still renders and the figure does
 * not appear twice.
 */
const BLOCK_CASES: Record<string, { blocks: ReplyBlock[]; shows: () => void }> = {
  prose: {
    blocks: [{ type: 'prose', text: 'Nice negative split.' }],
    shows: () => expect(screen.getByText('Nice negative split.')).toBeInTheDocument(),
  },
  activity_list: {
    blocks: [{ type: 'activity_list', text: '1. Long run - 24 km\n2. Threshold 3x10 - 14 km' }],
    shows: () => expect(screen.getByText('Your Activities (2)')).toBeInTheDocument(),
  },
  workout_plan: {
    blocks: [
      {
        type: 'workout_plan',
        plan: {
          goal_race: { name: 'Parkrun PB', date: '2026-11-14', discipline: 'run_5k', priority: 'A' },
          phases: [],
          weeks: [],
          weeks_deferred: 0,
        },
      },
    ],
    shows: () => expect(screen.getByText('Parkrun PB')).toBeInTheDocument(),
  },
  scene: {
    blocks: [
      { type: 'prose', text: 'Here is your month.\n\n⟦viz:0⟧' },
      { type: 'scene', scene_blocks: SCENE_BLOCKS },
    ],
    shows: () => expect(screen.getByRole('img', { name: 'Chart: Weekly volume' })).toBeInTheDocument(),
  },
  verdicts: {
    blocks: [
      { type: 'prose', text: 'Your VO2max is 82.' },
      { type: 'verdicts', chips: [{ claim: 'Your VO2max is 82.', contradicted: true }] },
    ],
    shows: () => expect(screen.getByTestId('verdict-chip')).toBeInTheDocument(),
  },
  reconnect: {
    blocks: [
      {
        type: 'reconnect',
        provider: 'whoop',
        display_name: 'WHOOP',
        url: 'https://app.dravr.ai/providers/sciotte/login?token=one-time-abc',
        text: 'Reconnect WHOOP to continue.',
      },
    ],
    shows: () => expect(screen.getByRole('link', { name: /Reconnect WHOOP/ })).toBeInTheDocument(),
  },
  actions: {
    blocks: [
      {
        type: 'actions',
        title: 'Pick a session',
        actions: [{ label: 'Seuil 3x10', action_type: 'postback', value: '/plan session seuil' }],
      },
    ],
    shows: () => expect(screen.getByRole('button', { name: 'Seuil 3x10' })).toBeInTheDocument(),
  },
  ai_consent: {
    blocks: [
      { type: 'prose', text: 'Your Garmin rides are not readable until you allow it.' },
      { type: 'ai_consent', consents: [{ provider: 'garmin', relayed_through: ['intervals_icu'] }] },
    ],
    shows: () => {
      expect(screen.getByRole('group', { name: 'AI use of your data' })).toBeInTheDocument();
      expect(screen.getByRole('switch', { name: 'Let my AI agent read Garmin data' })).toBeInTheDocument();
    },
  },
  envelope_notice: {
    blocks: [
      { type: 'prose', text: 'I kept your 20/40 as you wrote it.' },
      {
        type: 'envelope_notice',
        heading: 'Saved as written, outside what the evidence supports:',
        lines: ['2026-07-14 Tue: The average of work and float is about 72% of maximal aerobic intensity, below 80%.'],
      },
    ],
    shows: () => {
      expect(screen.getByRole('note', { name: /outside what the evidence supports/ })).toBeInTheDocument();
      expect(screen.getByText(/about 72% of maximal aerobic intensity/)).toBeInTheDocument();
    },
  },
  notice: {
    blocks: [
      { type: 'prose', text: 'Here is your week.' },
      {
        type: 'notice',
        notice: {
          kind: 'quota_warning',
          level: 'approaching',
          current: 45,
          limit: 50,
          resets_at: '2026-08-26T00:00:00Z',
        },
      },
    ],
    shows: () => {
      expect(screen.getByText('Here is your week.')).toBeInTheDocument();
      expect(screen.queryByText(/45\/50/)).not.toBeInTheDocument();
    },
  },
};

describe('surface parity — web', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    gate.open = true;
    gate.subscribed = false;
  });

  it('declares at least the primary destinations', () => {
    // Guards against the registry itself being gutted to make this pass. The
    // floor dropped from 14 when the Chat-First Cutover retired Insights and
    // folded the Coach tab into Discover, and again to 12 when group
    // management moved into the group's own chat thread — each one surface
    // fewer by decision. It dropped to 6 when the settings destinations left
    // this registry for SETTINGS_PANES, their one declaration.
    expect(USER_SURFACES.length).toBeGreaterThanOrEqual(6);
  });

  it('no longer declares the retired Groups surface', () => {
    // Group management lives in the group's chat thread (`/group …` and the
    // header's Group info); a registry row pointing at a Groups tab would send
    // a deep link to a destination that no longer exists.
    expect(USER_SURFACES.find((s) => s.id === 'groups')).toBeUndefined();
  });

  it.each(USER_SURFACES.map((s) => [s.id, s.web, s.webNav]))(
    'implements %s at %s',
    async (_id, route, webNav) => {
      // A surface with no rail label is the admin's; the rest are the
      // athlete's. Each is opened the way a deep link opens it — by its hash.
      await renderDashboardAt(route as string, webNav === null ? 'admin' : 'user');

      const marker = SERVED_BY[route as string];
      // vitest's `expect` takes a single argument, so the explanation rides in
      // the compared value where the failure diff will actually print it.
      const outcome =
        marker === undefined
          ? `UNKNOWN — this test names no component for '${route}'. Add it to SERVED_BY with its mock.`
          : (await screen.findAllByTestId(marker).catch(() => [])).length === 1
            ? 'implemented'
            : `MISSING — the Dashboard mounts nothing at '#${route}'. Build the surface, or remove ` +
              'its row from the registry.';
      expect(outcome).toBe('implemented');
      // And the route is its own: it was not resolved away to the role default.
      expect(window.location.hash).toBe(`#${route}`);
    },
  );

  it.each(SURFACE_CAPABILITIES.web_chat.blocks.map((kind) => [kind]))(
    'renders the %s reply block the web chat is served',
    (kind) => {
      // The web chat's row of the server's own capability table, which is
      // the registry's chat column. A kind the server will send this surface
      // and the renderer has no arm for is a block the athlete never sees —
      // silently, because an unmatched switch arm renders nothing and throws
      // nothing.
      const blockCase = BLOCK_CASES[kind];
      expect(blockCase === undefined ? `no case for ${kind} — add one to BLOCK_CASES` : 'covered').toBe('covered');
      // Inside what a block's own controls read through: a consent switch
      // reads its answer with a query and reports a failure in a toast.
      const queryClient = new QueryClient({
        defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
      });
      render(
        <QueryClientProvider client={queryClient}>
          <ToastProvider>
            <MessageItem message={CHAT_MESSAGE} blocks={blockCase.blocks} />
          </ToastProvider>
        </QueryClientProvider>,
      );
      blockCase.shows();
    },
  );

  it('declares the eight block kinds the chat surface is served', () => {
    const chat = USER_SURFACES.find((s) => s.id === 'chat');
    expect(chat?.blocks.length).toBeGreaterThanOrEqual(8);
  });

  it('serves usage only behind the billing gate: closed, with no subscription, it is not offered', async () => {
    // The registry declares `usage`, gated at runtime. With the server's
    // switch off and no subscription on the account: no rail button, and the
    // deep link goes home once the gate answers. Every other labelled surface
    // is still offered.
    gate.open = false;

    await renderDashboardAt('usage', 'user');

    await waitFor(() => expect(window.location.hash).toBe('#home'));
    expect(screen.queryByTestId(SERVED_BY.usage)).not.toBeInTheDocument();
    const offered = within(screen.getByRole('list'))
      .getAllByRole('button')
      .map((button) => button.textContent?.trim());
    expect(offered).toEqual(
      USER_SURFACES.filter((s) => s.webNav !== null && s.id !== 'usage').map((s) => s.webNav),
    );
  });

  it('serves usage to an account that holds a subscription while billing is closed', async () => {
    // A subscriber keeps their plan page whatever the switch says: the portal
    // and the invoices still serve the plan they pay for.
    gate.open = false;
    gate.subscribed = true;

    await renderDashboardAt('usage', 'user');

    expect(await screen.findByTestId(SERVED_BY.usage)).toBeInTheDocument();
    expect(window.location.hash).toBe('#usage');
    expect(within(screen.getByRole('list')).getByRole('button', { name: 'Usage' })).toBeInTheDocument();
  });

  it('reads the web chat capability row, the consent switch included', () => {
    // The registry's chat column is the server's `web_chat` row, so the
    // blocks this suite renders above are exactly the ones the chat declares.
    const chatBlocks = USER_SURFACES.find((s) => s.id === 'chat')?.blocks;
    expect(chatBlocks).toEqual(SURFACE_CAPABILITIES.web_chat.blocks);
    expect(chatBlocks).toContain('ai_consent');
    expect(SURFACE_CAPABILITIES.web_chat.progressive).toBe('delta_channel');
  });

  it('pins every web nav label to a rail button that opens its surface', async () => {
    // The design sweep walks these labels; a label no sidebar button carries
    // makes the sweep skip a surface and still report success. So the rail is
    // rendered in English, as the sweep sees it, and each registry label is
    // pressed: it must be there, and it must lead to the surface it names.
    const labelled = USER_SURFACES.filter((s) => s.webNav !== null);
    // Home, Plan, Groups, Discover and Usage; Notifications is the header
    // bell's sheet, not a rail destination (carnet#820).
    expect(labelled.length).toBeGreaterThanOrEqual(5);

    await renderDashboardAt('', 'user');
    // Usage joins the rail once the billing gate has answered.
    await within(screen.getByRole('list')).findByRole('button', { name: 'Usage' });
    const rail = screen.getByRole('list');
    const offered = within(rail)
      .getAllByRole('button')
      .map((button) => button.textContent?.trim());
    expect(offered).toEqual(labelled.map((s) => s.webNav));

    for (const surface of labelled) {
      await act(async () => {
        within(rail).getByRole('button', { name: surface.webNav as string }).click();
      });
      expect(await screen.findByTestId(SERVED_BY[surface.web])).toBeInTheDocument();
    }
  });
});
