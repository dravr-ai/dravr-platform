// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Who the Dashboard offers « Plan » to — on the rail after Home and in the phone's five-slot bottom bar — and where #plan goes for everyone else
// ABOUTME: An athlete, a coached athlete and a coach who trains get it; a coach who does not train and the admin console never do, and their #plan resolves to their default (carnet#1843)

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, act, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { i18n } from '@pierre/i18n';
import Dashboard from '../Dashboard';

type Session = {
  id: string;
  email: string;
  display_name: string;
  role: string;
  manages_roster: boolean;
};

const session = vi.hoisted(() => ({
  user: { id: 'u-1', email: 'lea@acme.com', display_name: 'Léa', role: 'user', manages_roster: false } as Session,
  viewMode: null as 'admin' | 'athlete' | null,
}));
const onboarding = vi.hoisted(() => ({
  status: { needs_provider_connection: false, steps: [] as { step_id: string; status: string }[], trains: null as boolean | null, coaches_others: false },
}));
const viewport = vi.hoisted(() => ({ mobile: false }));
// Every lazy string group the Dashboard asked for since this file loaded: the
// page's import is a React.lazy, which loads once per module life.
const lazyGroups = vi.hoisted(() => ({ asked: [] as string[] }));
const linked = vi.hoisted(() => ({ scope: null as 'groups' | 'personal' | 'plan' | null }));
const planPage = vi.hoisted(() => ({ throws: false }));

vi.mock('../../i18n/lazyStrings', () => ({
  loadLazyStrings: (group: string) => {
    lazyGroups.asked.push(group);
    return Promise.resolve();
  },
}));
vi.mock('../plan/PlanPage', () => ({
  default: () => {
    if (planPage.throws) throw new Error('the plan page failed to render');
    return <div data-testid="plan-page">Plan surface</div>;
  },
}));
vi.mock('../../hooks/useBreakpoint', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../hooks/useBreakpoint')>()),
  useIsMobile: () => viewport.mobile,
  useIsTablet: () => false,
  useIsDesktop: () => !viewport.mobile,
}));
vi.mock('../dashboard/index', () => ({
  ConversationList: () => null,
  useUnreadConversationsCount: () => 0,
  usePendingUsersCount: () => 0,
  useStoreStatsPendingCount: () => 0,
}));
vi.mock('../../hooks/useNotifications', () => ({
  useUnreadCount: () => ({ unreadCount: 0, isLoading: false }),
}));
vi.mock('../home/PersonalChat', () => ({ default: () => <div data-testid="home-tab">Home surface</div> }));
vi.mock('../coach-home/PendingCoachHome', () => ({ default: () => <div data-testid="pending-coach-home" /> }));
vi.mock('../coach-home/CoachHome', () => ({ default: () => <div data-testid="coach-home" /> }));
vi.mock('../ChatTab', () => ({ default: () => <div data-testid="chat-tab" /> }));
vi.mock('../UserManagement', () => ({ default: () => <div data-testid="users-tab" /> }));
vi.mock('../home/Home', () => ({ HomeBriefing: () => null }));
vi.mock('../home/TodayPeek', () => ({ TodayPeek: () => null }));
vi.mock('../../hooks/useConversationList', () => ({
  usePersonalConversation: () => ({ id: null, isLoading: false }),
  useConversationScope: (conversationId: string | null) => (conversationId === null ? null : linked.scope),
}));
vi.mock('../ConnectProviderBanner', () => ({ ConnectProviderBanner: () => null }));
vi.mock('../../hooks/useAuth', () => ({
  useAuth: () => ({
    user: session.user,
    viewMode: session.viewMode,
    chooseViewMode: vi.fn(),
    logout: vi.fn(),
    updateUser: vi.fn(),
    isAuthenticated: true,
    isLoading: false,
  }),
}));
vi.mock('../../services/api', () => ({
  featureFlagsApi: {},
  userApi: {
    getOnboardingStatus: () => Promise.resolve(onboarding.status),
    getCoachAccessRequest: () => Promise.resolve({ request: null }),
  },
}));
vi.mock('../../services/analytics', () => ({ track: vi.fn() }));

/** A coach who answered « I coach others » alone: the athlete steps are waived. */
const WAIVED = [
  { step_id: 'about_you', status: 'not_applicable' },
  { step_id: 'parq', status: 'not_applicable' },
];

const label = (key: string): string => i18n.t(key);

async function renderAt(hash: string) {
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
  // The onboarding status answers after the first paint; a coach's role reads from it.
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

/** The rail's destinations, in order: the buttons of its list (the logo above it is not one). */
function railNames(): string[] {
  return within(within(screen.getByTestId('icon-rail')).getByRole('list'))
    .getAllByRole('button')
    .map((button) => button.getAttribute('aria-label') ?? '');
}

/** The phone's bottom bar, in order: the primary navigation that is not inside the rail. */
function bottomBarNames(): string[] {
  const rail = screen.getByTestId('icon-rail');
  const bar = screen
    .getAllByRole('navigation', { name: label('shell.mobileNavPrimary') })
    .find((nav) => !rail.contains(nav));
  if (bar === undefined) throw new Error('no bottom bar');
  return within(bar)
    .getAllByRole('button')
    .map((button) => button.getAttribute('aria-label') ?? '');
}

function asAthlete() {
  session.user = { id: 'u-1', email: 'lea@acme.com', display_name: 'Léa', role: 'user', manages_roster: false };
  session.viewMode = null;
  onboarding.status = { needs_provider_connection: false, steps: [], trains: null, coaches_others: false };
}

describe('Dashboard — the « Plan » tab', () => {
  beforeEach(() => {
    asAthlete();
    viewport.mobile = false;
    linked.scope = null;
    planPage.throws = false;
  });

  it("puts « Plan » on an athlete's rail, right after Home", async () => {
    await renderAt('');
    const names = railNames();
    const home = names.indexOf(label('nav.home'));
    expect(home).toBeGreaterThanOrEqual(0);
    expect(names[home + 1]).toBe(label('nav.plan'));
  });

  it('gives an athlete five slots on a phone: Home · Plan · Groups · Discover · Menu', async () => {
    viewport.mobile = true;
    await renderAt('');
    expect(bottomBarNames()).toEqual([
      label('nav.home'),
      label('nav.plan'),
      label('nav.groups'),
      label('nav.discover'),
      label('shell.mobileNavOpen'),
    ]);
  });

  it('opens the Plan page at #plan, with its strings loaded alongside', async () => {
    await renderAt('plan');
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
    expect(window.location.hash).toBe('#plan');
    expect(lazyGroups.asked).toContain('plan');
    expect(screen.queryByTestId('home-tab')).toBeNull();
  });

  it('opens the Plan page from its rail button', async () => {
    await renderAt('');
    await act(async () => {
      within(screen.getByTestId('icon-rail')).getByRole('button', { name: label('nav.plan') }).click();
    });
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
    expect(window.location.hash).toBe('#plan');
  });

  it('keeps « Plan » for an athlete a human coach follows', async () => {
    // Being coached in a group changes nothing the shell reads: the athlete
    // edits their own plan, and the coach's publish meets their edits (Phase 1).
    session.user = { ...session.user, email: 'lea@traka.club' };
    onboarding.status = { needs_provider_connection: false, steps: [], trains: null, coaches_others: false };
    await renderAt('plan');
    expect(railNames()).toContain(label('nav.plan'));
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
  });

  it('gives a coach who trains their own « Plan », with coach access or waiting for it', async () => {
    session.user = { ...session.user, manages_roster: true };
    onboarding.status = { needs_provider_connection: false, steps: [], trains: null, coaches_others: true };
    await renderAt('plan');
    expect(railNames()).toContain(label('nav.plan'));
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
  });

  it('gives a pending coach who trains their own « Plan »', async () => {
    onboarding.status = { needs_provider_connection: false, steps: [], trains: null, coaches_others: true };
    await renderAt('plan');
    expect(railNames()).toContain(label('nav.plan'));
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
  });

  it('offers a coach who does not train no « Plan », and takes their #plan Home', async () => {
    session.user = { ...session.user, manages_roster: true };
    onboarding.status = { needs_provider_connection: false, steps: WAIVED, trains: false, coaches_others: true };
    viewport.mobile = true;
    await renderAt('plan');
    expect(screen.queryByTestId('plan-page')).toBeNull();
    expect(railNames()).not.toContain(label('nav.plan'));
    expect(bottomBarNames()).not.toContain(label('nav.plan'));
    expect(window.location.hash).toBe('#home');
  });

  it("takes a pending coach's #plan Home once their status says they do not train", async () => {
    // Until the status answers they read as an athlete; the answer withdraws the tab.
    onboarding.status = { needs_provider_connection: false, steps: WAIVED, trains: false, coaches_others: true };
    await renderAt('plan');
    expect(screen.queryByTestId('plan-page')).toBeNull();
    expect(railNames()).not.toContain(label('nav.plan'));
    expect(window.location.hash).toBe('#home');
  });

  it('offers the admin console no « Plan », and takes its #plan to Users', async () => {
    session.user = { id: 'a-1', email: 'admin@acme.com', display_name: 'Admin', role: 'admin', manages_roster: false };
    session.viewMode = 'admin';
    await renderAt('plan');
    expect(screen.queryByTestId('plan-page')).toBeNull();
    expect(screen.queryByRole('button', { name: label('nav.plan') })).toBeNull();
    expect(window.location.hash).toBe('#users');
  });

  it('gives an admin in the athlete app the athlete\'s « Plan »', async () => {
    session.user = { id: 'a-1', email: 'admin@acme.com', display_name: 'Admin', role: 'admin', manages_roster: false };
    session.viewMode = 'athlete';
    await renderAt('plan');
    expect(railNames()).toContain(label('nav.plan'));
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
  });

  it('opens a link to the own plan thread on the Plan tab, never as a Home thread', async () => {
    linked.scope = 'plan';
    await renderAt('chat/conv-plan-thread');
    expect(await screen.findByTestId('plan-page')).toBeInTheDocument();
    expect(window.location.hash).toBe('#plan');
  });

  it('says the page failed in words the entry carries, with a reload', async () => {
    // The fallback renders when the page or its strings failed, so it can name
    // no key of the lazy group: French would print it raw.
    planPage.throws = true;
    const quiet = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderAt('plan');
    const failed = await screen.findByTestId('plan-page-failed');
    expect(failed).toHaveTextContent('Something went wrong');
    expect(within(failed).getByRole('button', { name: 'Retry' })).toBeInTheDocument();
    quiet.mockRestore();
  });
});
