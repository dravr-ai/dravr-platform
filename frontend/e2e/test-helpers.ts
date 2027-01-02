// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Shared test helper functions for Playwright E2E tests.
// ABOUTME: Provides reusable authentication mocks and login helpers.

import fs from 'fs';
import path from 'path';
import type { Page, Route } from '@playwright/test';
import type { UserRole } from '@pierre/shared-types';

/** The token screen's rail label. The admin rail is English in every session. */
export const TOKENS_TAB_LABEL = 'API Tokens';

/** What an admin's sign-in does at the mode picker (carnet#1631); `ask` leaves it to the spec. */
type ViewModeAtSignIn = 'admin' | 'athlete' | 'ask';

/** The option each page's admin sign-in picks; a page absent here signs in an athlete. */
const VIEW_MODE_AT_SIGN_IN = new WeakMap<Page, 'admin' | 'athlete'>();

/**
 * Have every later admin sign-in on this page pick `mode` at the picker the
 * app shows an admin after each sign-in, or leave the picker up (`ask`).
 * `setupDashboardMocks` calls it for its role; a spec that mocks an admin's
 * sign-in by hand calls it itself.
 */
export function pickViewModeAtSignIn(page: Page, mode: ViewModeAtSignIn): void {
  if (mode === 'ask') {
    VIEW_MODE_AT_SIGN_IN.delete(page);
  } else {
    VIEW_MODE_AT_SIGN_IN.set(page, mode);
  }
}

interface UserOptions {
  role?: UserRole;
  /**
   * The mode an admin's sign-in picks (carnet#1631): the console by default,
   * so an admin spec opens where it always did; `ask` leaves the picker up.
   * Ignored for a non-admin, who is never asked.
   */
  viewMode?: ViewModeAtSignIn;
  email?: string;
  displayName?: string;
  status?: 'active' | 'pending' | 'suspended';
  /** The user holds coach access (`manages_roster`): Home opens on their athletes (carnet#1253). */
  managesRoster?: boolean;
  /**
   * Skip the default `/api/providers` mock below, leaving the spec's own the
   * only handler for that route.
   *
   * A spec cannot achieve this by registering its own route instead. Playwright
   * matches handlers newest-first, so one registered before `loginAsUser` loses
   * to the default; and one registered after it wins too late, because the
   * providers query has already been answered and cached under
   * `QUERY_KEYS.providers.status()` by then — leaving the screen under test
   * showing the default payload no matter what the spec mocked. Opting out is
   * what lets a spec own the answer from the very first request, including
   * while it is still in flight.
   */
  skipProvidersRoute?: boolean;
  /**
   * The athlete's language, which the server words its own content in — the
   * empty thread's starters (`GET /api/chat/starters`). English when absent;
   * a spec that switches the app to another language passes it here too, so
   * the mocked server agrees with the chrome it is swept against.
   */
  language?: string;
}

/**
 * The onboarding status of a fully onboarded user: a provider connected, the
 * PAR-Q answered and the agent step answered. The agent step is derived from
 * server state (carnet#1042), so a status with no step record would route
 * every spec to the proposal; a PAR-Q with no `complete` row would make Home's
 * « Build my plan » open the health check first (carnet#1530).
 */
export const ONBOARDED_STATUS = {
  needs_provider_connection: false,
  steps: [
    { step_id: 'parq', status: 'complete' },
    { step_id: 'coach_proposal', status: 'complete' },
  ],
  // No role answer among those rows, so the server reads `trains` as unknown.
  trains: null,
  // In no coach's group: the plan is theirs.
  self_coached: true,
};

/**
 * Every anchor each sport family can hold, with its unit, as the server lists
 * it beside the anchors (carnet#1561): what an edit may set.
 */
export const PHYSIOLOGY_OFFERED = [
  {
    sport: 'ride',
    anchors: [
      { anchor: 'ftp', unit: 'watts' },
      { anchor: 'critical_power', unit: 'watts' },
      { anchor: 'map', unit: 'watts' },
      { anchor: 'max_heart_rate', unit: 'beats_per_minute' },
      { anchor: 'threshold_heart_rate', unit: 'beats_per_minute' },
    ],
  },
  {
    sport: 'run',
    anchors: [
      { anchor: 'ftp', unit: 'watts' },
      { anchor: 'critical_power', unit: 'watts' },
      { anchor: 'map', unit: 'watts' },
      { anchor: 'critical_speed', unit: 'metres_per_second' },
      { anchor: 'vvo2max', unit: 'metres_per_second' },
      { anchor: 'threshold_speed', unit: 'metres_per_second' },
      { anchor: 'max_heart_rate', unit: 'beats_per_minute' },
      { anchor: 'threshold_heart_rate', unit: 'beats_per_minute' },
    ],
  },
  {
    sport: 'swim',
    anchors: [
      { anchor: 'critical_speed', unit: 'metres_per_second' },
      { anchor: 'vvo2max', unit: 'metres_per_second' },
      { anchor: 'threshold_speed', unit: 'metres_per_second' },
      { anchor: 'max_heart_rate', unit: 'beats_per_minute' },
      { anchor: 'threshold_heart_rate', unit: 'beats_per_minute' },
    ],
  },
];

/**
 * `GET /api/me/physiology` for an athlete who stated an FTP, measured a bike
 * MAP and holds an estimated run critical speed: a value the athlete stated,
 * which reads as their own number (carnet#2094), a measured value with its
 * stated range, and a low-confidence range, worded in
 * `language` as the server words them — the estimate, range and source
 * phrases are the shared corpus's `messaging.envelope` strings (carnet#1516).
 * Read from disk rather than imported, as `mockStarters` reads it; a language
 * the corpus has no bundle for answers in English, as the server does.
 */
export function physiologyFixture(language = 'en') {
  const locales = path.resolve(process.cwd(), '../packages/i18n/src/locales');
  const lang = fs.existsSync(path.join(locales, language, 'translation.json')) ? language : 'en';
  const corpus = JSON.parse(
    fs.readFileSync(path.join(locales, lang, 'translation.json'), 'utf-8'),
  ) as { messaging: { envelope: Record<string, string> } };
  const phrase = (key: string, ...args: string[]): string =>
    args.reduce((text, arg, slot) => text.replace(`{${slot}}`, arg), corpus.messaging.envelope[key]);
  const own = phrase('source_own');
  return {
    sports: [
      {
        sport: 'ride',
        anchors: [
          {
            anchor: 'ftp', unit: 'watts', value: 285, low: null, high: null, origin: 'athlete',
            as_of: '2026-10-20', method: null, confidence: 'low',
            value_text: '285 W', range_text: null, source_text: own,
          },
          {
            anchor: 'map', unit: 'watts', value: 380, low: 365, high: 395, origin: 'lab',
            as_of: '2026-11-02', method: 'ramp peak', confidence: 'high',
            value_text: '380 W', range_text: '365–395 W', source_text: phrase('source_from', 'lab'),
          },
          {
            anchor: 'max_heart_rate', unit: 'beats_per_minute', value: 188, low: null, high: null,
            origin: 'athlete', as_of: null, method: null, confidence: 'low',
            value_text: '188 bpm', range_text: null, source_text: own,
          },
        ],
      },
      {
        sport: 'run',
        anchors: [
          {
            anchor: 'critical_speed', unit: 'metres_per_second', value: 4, low: 3.92, high: 4.08,
            origin: 'intervals.icu', as_of: '2026-10-28', method: null, confidence: 'low',
            value_text: phrase('anchor_range', '4:05', '4:15/km'), range_text: null,
            source_text: phrase('source_from', 'intervals.icu'),
          },
        ],
      },
    ],
    offered: PHYSIOLOGY_OFFERED,
  };
}

/** The anchors an English-speaking athlete is shown. */
export const PHYSIOLOGY_FIXTURE = physiologyFixture('en');

/**
 * Stubs that EVERY E2E test needs but many spec-local login helpers
 * never added — pin the theme to light + return sane defaults for the
 * feature-flag endpoints introduced in e25417e6. Call from any spec-local
 * `loginAsX` helper to avoid having the FeatureFlagsPanel fetch break
 * downstream assertions.
 */
export async function applyTestStubs(page: Page) {
  await page.addInitScript(() => {
    try {
      // Pin theme=light only if a spec hasn't already chosen one.
      // theme.spec.ts intentionally sets dark to test that path.
      if (window.localStorage.getItem('dravr.theme') === null) {
        window.localStorage.setItem('dravr.theme', 'light');
      }
    } catch { /* */ }
  });
  await page.route('**/api/me/features', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        flags: { api_tokens: true },
        known: [
          { key: 'api_tokens', description: 'API Tokens tab', default_enabled: false },
        ],
      }),
    });
  });
  // Billing is open (the server's billing_launch.open), so the rail offers
  // Usage as it does once paid plans launch. A spec that needs the catalogue
  // or the closed switch routes this after the stubs (billing-mocks.ts), and
  // Playwright answers with the route registered last.
  await page.route('**/api/billing/plans', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ open: true, plans: [], currency: 'usd', currencies: ['usd'], launch_ends_on: null }),
    });
  });
  // The same gate reads the account's subscription on every page load. None
  // unless a spec says so: the server's 404, which the api-client reads as no
  // subscription. Unmocked, the dev server's 401 would sign the athlete out.
  await page.route('**/api/billing/subscription', async (route) => {
    await route.fulfill({
      status: 404,
      contentType: 'application/json',
      body: JSON.stringify({ code: 'ResourceNotFound', message: 'Subscription not found', timestamp: '2026-01-01T00:00:00Z' }),
    });
  });
  // The plan step is read once per signed-in load and asked before the app.
  // Unless a spec asks for it, the account has already chosen: the app opens
  // as it did before the step existed.
  await page.route('**/api/billing/plan-step', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ ask: false, reason: 'chose_starter', chosen: 'starter' }),
    });
  });
  await page.route('**/api/admin/users/*/features', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ rows: [], known: [] }),
    });
  });
  await page.route('**/api/admin/tenants/*/features', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ rows: [], known: [] }),
    });
  });
  // The user drawer reads each cohort's listing (carnet#2026). An empty
  // cohort unless a spec says otherwise: unmocked, the dev server's 401 would
  // sign the admin out mid-test.
  await page.route('**/api/admin/cohorts/*', async (route) => {
    const cohort = new URL(route.request().url()).pathname.split('/').pop() ?? 'alpha';
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        success: true,
        message: `0 member(s) of the ${cohort} cohort, 0 active`,
        data: { cohort, members: [], total: 0, active: 0 },
      }),
    });
  });
  // Every page load of an active account asks the server to join the group
  // invite it holds (carnet#1648). Nothing is held unless a spec says so: the
  // invite specs register their own answer after this one, which wins.
  await page.route('**/api/chat/groups/join', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ outcome: 'none' }),
    });
  });
  // What the server holds for the account (carnet#1650): nothing, unless a
  // spec says so. Only the read; a spec's own route answers the hold (PUT).
  await page.route('**/api/user/group-invite', async (route) => {
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ held: null }),
    });
  });
  // The athlete Home page, where a regular user lands after sign-in — so
  // every spec that signs one in reaches it, including the spec-local login
  // helpers that skip `setupDashboardMocks`. The defaults are an athlete with
  // no plan, no training status and an empty activity cache: the page's honest empty states, never
  // invented rows. `home.spec.ts` registers its own answers after these, which
  // win.
  await page.route('**/api/me/training-plan**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ plan: null, today: new Date().toISOString().slice(0, 10) }),
    });
  });
  await page.route('**/api/me/training-status', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        today: new Date().toISOString().slice(0, 10),
        form: null,
        trend: [],
        load_ratio: null,
        recovery_days: null,
      }),
    });
  });
  await page.route('**/api/me/training-volume', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ today: new Date().toISOString().slice(0, 10), weeks: [] }),
    });
  });
  // Home's stored choices (carnet#820, carnet#1098): the plan suggestion and
  // Getting started are shown; a PUT merges the choices it names, as the
  // server does, and answers with every choice as it now stands.
  let homePreferences = { plan_suggestion_hidden: false, getting_started_hidden: false };
  await page.route('**/api/me/home-preferences', async (route) => {
    if (route.request().method() === 'PUT') {
      homePreferences = { ...homePreferences, ...(route.request().postDataJSON() as Partial<typeof homePreferences>) };
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(homePreferences),
    });
  });
  // Getting started (carnet#1098): the mocked athlete is an established one,
  // every first step done over a week ago, so the section is gone. A spec of
  // a first arrival overrides this with `mockHomeFirstArrival`.
  await page.route('**/api/me/getting-started', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(GETTING_STARTED_DONE),
    });
  });
  // The athlete's own cohort (carnet#2026): in none unless a spec says
  // otherwise, so Home shows no alpha banner. Unmocked, the dev server's 401
  // would sign the athlete out mid-test.
  await page.route('**/api/me/cohort', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ cohort: null, until: null, active: false, founding_offer: false }),
    });
  });
  // The athlete's units (carnet#835, carnet#1044): metric until a PUT
  // chooses otherwise; a PUT answers with what it stored.
  await page.route('**/api/me/units**', async (route) => {
    const request = route.request();
    const update = request.method() === 'PUT' ? (request.postDataJSON() as { units: string }) : null;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ units: update?.units === 'imperial' ? 'imperial' : 'metric' }),
    });
  });
  // The athlete's workout preferences (carnet#2019): Dravr credits itself on
  // the workouts it writes until a PUT turns it off; a PUT merges the choices
  // it names, as the server does, and answers with every choice as it stands.
  let workoutPreferences = { credit_dravr: true };
  await page.route('**/api/me/workout-preferences', async (route) => {
    if (route.request().method() === 'PUT') {
      workoutPreferences = {
        ...workoutPreferences,
        ...(route.request().postDataJSON() as Partial<typeof workoutPreferences>),
      };
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(workoutPreferences),
    });
  });
  // Which workouts the agent reacts to (carnet#2022): key sessions until a
  // PUT chooses otherwise; a PUT answers with what it stored, as the server does.
  let reactions = { reactions: 'key' };
  await page.route('**/api/me/reactions', async (route) => {
    if (route.request().method() === 'PUT') {
      reactions = route.request().postDataJSON() as typeof reactions;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(reactions),
    });
  });
  // The Routines section of Settings (carnet#1793): no routine until a spec
  // serves its own list with `mockRoutines`.
  await page.route('**/api/routines', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ routines: [], active_custom: 0, max_active_custom: 3, baseline_available: false }),
    });
  });
  await page.route('**/api/me/activities/recent**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ activities: [], as_of: null, stale: false }),
    });
  });
  await page.route('**/api/me/calendar**', (route) =>
    fulfillCalendar(route, { today: new Date().toISOString().slice(0, 10), plan: null }),
  );
  // The athlete's own Plan tab (carnet#1843), which the user sweep opens from
  // the rail: no plan yet, no service taking workouts, no change made, no
  // family offered. `own-plan-mocks.ts` serves a whole plan; its routes,
  // registered later, win.
  await page.route('**/api/me/plan**', async (route) => {
    const path = new URL(route.request().url()).pathname;
    const now = new Date().toISOString();
    const body =
      path === '/api/me/plan/families'
        ? { families: [] }
        : path === '/api/me/plan/history'
          ? { events: [] }
          : path === '/api/me/plan/thread'
            ? {
                conversation: {
                  id: 'conv-own-plan',
                  title: 'My plan',
                  agent_id: null,
                  group_id: null,
                  plan_thread: true,
                  message_count: 0,
                  created_at: now,
                  updated_at: now,
                },
                opened: false,
              }
            : {
                today: now.slice(0, 10),
                live: null,
                draft: null,
                proposed_dates: [],
                proposals: [],
                pending_send: { send_available: false, reason: 'no_provider', destination: null, entries: [] },
              };
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
  });
  await page.route('**/api/me/activities/*/*/route', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ route: null, reason: 'no_gps' }),
    });
  });
  // The gear ledger (carnet#711): an athlete who declared no pair, so an
  // activity view's shoe picker and Settings › Shoes show their empty states.
  await page.route('**/api/me/gear', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ gear: [] }) });
  });
  await page.route('**/api/me/activities/*/*/gear', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ gear_id: null, source: null }),
    });
  });
  // The athlete's anchors (carnet#1516): a profile-row FTP at low confidence,
  // a measured bike MAP with its range, and an estimated run critical speed,
  // so Settings › Physiology shows every row shape in the design sweep. The
  // server words them in the locale the request names, so the mock does too.
  await page.route('**/api/me/physiology**', async (route) => {
    const locale = new URL(route.request().url()).searchParams.get('locale') ?? 'en';
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(physiologyFixture(locale)),
    });
  });

  // Default onboarding status for spec-local login helpers that skip
  // `setupDashboardMocks`. Specs exercising the forced-onboarding flow
  // override with `needs_provider_connection: true` before calling login.
  await page.route('**/api/me/onboarding-status', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(ONBOARDED_STATUS),
    });
  });
}

/** What a mocked `GET /api/me/calendar` answers from. */
export interface CalendarMock {
  today: string;
  /** The plan card the spec mocks (anything with `weeks`), or null for no plan. */
  plan: unknown;
  /** Home rows the spec mocks; each is placed on the UTC day of its start. */
  activities?: unknown;
  /** The first day the mocked cache holds in full; 180 days before today when omitted. */
  historyStart?: string;
}

function civilDaysAfter(date: string, days: number): string {
  const ms = Date.parse(`${date}T00:00:00Z`) + days * 86_400_000;
  return new Date(ms).toISOString().slice(0, 10);
}

function startedRows(value: unknown): Array<{ start_date: string }> {
  return Array.isArray(value)
    ? value.filter((row): row is { start_date: string } => typeof row?.start_date === 'string')
    : [];
}

function planWeeksOf(plan: unknown): Array<{ week_start: string }> | null {
  if (typeof plan !== 'object' || plan === null || !Array.isArray((plan as { weeks?: unknown }).weeks)) return null;
  return (plan as { weeks: unknown[] }).weeks.filter(
    (week): week is { week_start: string } => typeof (week as { week_start?: unknown })?.week_start === 'string',
  );
}

/**
 * Answer a calendar read the way the server does from the spec's own plan
 * and activity mocks: the activities on the asked days, oldest first, and the
 * plan weeks overlapping them — so the week strip and the month sheet show
 * what the spec's Today and activity list show. The fixtures start their
 * activities away from midnight, so the UTC day is the athlete's day.
 */
export async function fulfillCalendar(route: Route, mock: CalendarMock) {
  const url = new URL(route.request().url());
  const from = url.searchParams.get('from') ?? mock.today;
  const to = url.searchParams.get('to') ?? mock.today;
  const historyStart = mock.historyStart ?? civilDaysAfter(mock.today, -180);
  const activities = startedRows(mock.activities)
    .map((activity) => {
      // A mock may name the family the server pairs the activity by; the
      // server sends it on the entry, null for a sport outside the families.
      const { family_sport: family = null, ...rest } = activity as typeof activity & { family_sport?: string | null };
      return { date: activity.start_date.slice(0, 10), activity: rest, family_sport: family };
    })
    .filter((entry) => entry.date >= from && entry.date <= to && entry.date >= historyStart)
    .sort((a, b) => a.activity.start_date.localeCompare(b.activity.start_date));
  const planWeeks =
    planWeeksOf(mock.plan)?.filter((week) => week.week_start <= to && civilDaysAfter(week.week_start, 6) >= from) ??
    null;
  await route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify({
      today: mock.today,
      time_zone: 'America/Toronto',
      from,
      to,
      history_start: historyStart,
      activities,
      plan_weeks: planWeeks,
    }),
  });
}

/** The use cases every mocked dashboard is offered, in rank order. */
const MOCK_STARTER_IDS = ['connect', 'about_me_more', 'can_see'];

/**
 * The starters `GET /api/chat/starters` answers, worded in `language` as the
 * server words them: each label is the use case's own in the shared corpus.
 * Read from disk rather than imported, as the locale sweep reads it, since
 * Playwright's loader refuses the package's JSON imports.
 */
function mockStarters(language = 'en'): { id: string; label: string; postback: string }[] {
  const corpus = JSON.parse(
    fs.readFileSync(
      path.resolve(process.cwd(), '../packages/i18n/src/locales', language, 'translation.json'),
      'utf-8',
    ),
  ) as { use_cases: Record<string, { label: string }> };
  return MOCK_STARTER_IDS.map((id, slot) => ({
    id,
    label: corpus.use_cases[id].label,
    postback: `uc:${slot}:${id}`,
  }));
}

/** The starters an English-speaking mocked dashboard is offered. */
export const MOCK_STARTERS = mockStarters('en');

/** The thread a mocked server forges for an athlete with none of their own. */
export const MOCK_FORGED_PERSONAL_ID = 'conv-personal';

interface MockedListRow {
  id: string;
  group_id?: string | null;
  personal?: boolean;
  updated_at?: string;
  last_message?: { created_at?: string } | null;
}

/** The thread a mocked server forges when a first chat finds the athlete has none. */
function mockForgedPersonalThread(): Record<string, unknown> {
  return {
    id: MOCK_FORGED_PERSONAL_ID,
    title: 'Dravr',
    agent_id: null,
    group_id: null,
    personal: true,
    message_count: 0,
    total_tokens: 0,
    created_at: '2026-10-01T09:00:00Z',
    updated_at: '2026-10-01T09:00:00Z',
  };
}

/**
 * The athlete's personal thread as a mocked server finds it (carnet#840): the
 * row flagged `personal`, else the newest row with no group, else `null`. The
 * list is read with the page's own fetch, which the page's routes answer, so
 * whichever list mock a spec registered is the one adopted from; a page that
 * cannot fetch (mid-navigation) finds none.
 */
async function mockPersonalThread(page: Page): Promise<Record<string, unknown> | null> {
  let rows: MockedListRow[];
  try {
    rows = await page.evaluate(async () => {
      const response = await fetch('/api/chat/conversations?limit=50&offset=0');
      if (!response.ok) return [];
      const body = (await response.json()) as { conversations?: MockedListRow[] };
      return body.conversations ?? [];
    });
  } catch {
    return null;
  }
  const activity = (row: MockedListRow) => row.last_message?.created_at ?? row.updated_at ?? '';
  const own = rows
    .filter((row) => !row.group_id)
    .sort((a, b) => activity(b).localeCompare(activity(a)));
  const chosen = rows.find((row) => row.personal) ?? own[0];
  return chosen ? { ...chosen, personal: true } : null;
}

/**
 * Sets up common API mocks for authenticated dashboard access.
 * This must be called BEFORE navigating to any page.
 */
export async function setupDashboardMocks(page: Page, userOptions: UserOptions = {}) {
  const {
    role = 'admin',
    email = 'admin@test.com',
    displayName = 'Test Admin',
    status = 'active',
    managesRoster = false,
    skipProvidersRoute = false,
    language = 'en',
    viewMode = 'admin',
  } = userOptions;

  pickViewModeAtSignIn(page, role === 'admin' ? viewMode : 'ask');

  // Theme pin + feature-flag stubs shared with spec-local helpers.
  await applyTestStubs(page);

  // Mock the first-party token endpoint: the hosted sign-in's code exchange
  // (grant_type=authorization_code), which answers what the password grant did.
  await page.route('**/oauth/token', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        access_token: 'test-jwt-token',
        token_type: 'Bearer',
        expires_in: 86400,
        csrf_token: 'test-csrf-token',
        user: {
          id: 'user-123',
          user_id: 'user-123',
          email,
          display_name: displayName,
          role,
          is_admin: role === 'admin',
          user_status: status,
          tier: 'professional',
          tenant_id: 'user-123',
          manages_roster: managesRoster,
        },
      }),
    });
  });

  // Mock analytics
  await page.route('**/api/dashboard/analytics**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ daily_usage: [] }),
    });
  });

  // Mock pending users
  await page.route('**/api/admin/pending-users', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ success: true, message: 'Retrieved 0 pending users', data: { count: 0, users: [] } }),
    });
  });

  // Mock admin users list
  await page.route('**/api/admin/users**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ success: true, message: 'Retrieved users', data: { users: [], total: 0, has_more: false } }),
    });
  });

  // Mock user stats endpoint (used by UserHome component for non-admin users)
  await page.route('**/api/user/stats', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        connected_providers: 1,
        activities_synced: 42,
        days_active: 7,
      }),
    });
  });

  // Mock MCP tokens endpoint (used by MCPTokensTab for non-admin users)
  await page.route('**/api/user/mcp-tokens', async (route, request) => {
    if (request.method() === 'GET') {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ tokens: [] }),
      });
    } else {
      await route.fallback();
    }
  });

  // Mock chat conversations endpoint. Rows carry the unified-list shape —
  // coach handle/title, group id/name, last_message and unread_count — so a
  // spec that overrides this with its own rows starts from the real contract.
  // A POST creates a conversation as the server does — a new chat beside an
  // athlete's personal thread (carnet#1473) — bound to the agent it names.
  let created = 0;
  await page.route('**/api/chat/conversations**', async (route, request) => {
    if (request.method() === 'POST' && /\/api\/chat\/conversations$/.test(new URL(request.url()).pathname)) {
      created += 1;
      const body = (request.postDataJSON() ?? {}) as { agent_id?: string };
      await route.fulfill({
        status: 201,
        contentType: 'application/json',
        body: JSON.stringify({
          id: `conv-new-${created}`,
          title: 'New chat',
          agent_id: body.agent_id ?? null,
          group_id: null,
          message_count: 0,
          total_tokens: 0,
          created_at: '2026-10-01T09:00:00Z',
          updated_at: '2026-10-01T09:00:00Z',
        }),
      });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ conversations: [], total: 0, limit: 50, offset: 0 }),
    });
  });

  // The athlete's personal thread (carnet#840), found the way the server
  // finds it: the thread flagged personal, else the newest one of their own the
  // list holds, else none — a look forges nothing, so Home opens on its empty
  // pane. The list is read through the page's own fetch, so a spec's list mock
  // — registered after this one — is the list it adopts from. An athlete's
  // first chat opens a topic, forging the thread the server would; once they
  // have one, "+" creates a conversation beside it instead (carnet#1473).
  await page.route('**/api/chat/personal', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ conversation: await mockPersonalThread(page) }),
    });
  });
  await page.route('**/api/chat/personal/topics', async (route) => {
    const conversation = (await mockPersonalThread(page)) ?? mockForgedPersonalThread();
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      body: JSON.stringify({
        conversation,
        divider: {
          id: `divider-${Date.now()}`,
          role: 'system',
          content: '',
          finish_reason: 'divider',
          created_at: new Date().toISOString(),
        },
      }),
    });
  });

  // The use-case starters the empty thread offers (carnet#829), as the server
  // ranks them for an athlete with nothing connected yet, in their language.
  const starters = mockStarters(language);
  await page.route('**/api/chat/starters', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ starters }),
    });
  });

  // The read marker the open thread advances, and the mark-unread that clears
  // it. Registered after the list route so it wins the more specific path.
  await page.route('**/api/chat/conversations/*/read', async (route) => {
    await route.fulfill({ status: 204, body: '' });
  });
  // The own plan thread the Plan tab's Dravr tab opens (carnet#1843): nothing said yet.
  await page.route('**/api/chat/conversations/conv-own-plan/messages**', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ messages: [] }) });
  });

  // Mock user OAuth apps endpoint
  await page.route('**/api/users/oauth-apps', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ apps: [] }),
    });
  });

  // Mock A2A clients endpoint (used by A2AClientList in MCPTokensTab)
  await page.route('**/a2a/clients', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify([]),
    });
  });

  // Mock A2A client individual endpoints
  await page.route('**/a2a/clients/*', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({}),
    });
  });

  // Mock admin store stats endpoint (used by Coach Store tab badge)
  await page.route('**/api/admin/store/stats', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        pending_count: 0,
        published_count: 0,
        rejected_count: 0,
        total_installs: 0,
        rejection_rate: 0,
      }),
    });
  });

  // Mock usage status endpoint (used by UsageWarningBanner in chat)
  await page.route('**/api/usage/status', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        daily: {
          messages: { allowed: true, current: 0, limit: 50, warning: false, burst_zone: false, resets_at: '2026-02-19T00:00:00Z' },
          tool_calls: { allowed: true, current: 0, limit: 100, warning: false, burst_zone: false, resets_at: '2026-02-19T00:00:00Z' },
          tokens: { allowed: true, current: 0, limit: 500000, warning: false, burst_zone: false, resets_at: '2026-02-19T00:00:00Z' },
        },
        weekly: {
          messages: { allowed: true, current: 0, limit: 250, warning: false, burst_zone: false, resets_at: '2026-02-23T00:00:00Z' },
          tool_calls: { allowed: true, current: 0, limit: 500, warning: false, burst_zone: false, resets_at: '2026-02-23T00:00:00Z' },
          tokens: { allowed: true, current: 0, limit: 2000000, warning: false, burst_zone: false, resets_at: '2026-02-23T00:00:00Z' },
        },
        resources: { agents: 0, max_agents: 3, conversations: 0, max_conversations: 20 },
      }),
    });
  });

  // Mock admin LLM consumption endpoint (used by LlmConsumptionPanel)
  await page.route('**/admin/usage/llm-consumption**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        summary: { total_tokens: 0, total_calls: 0, estimated_cost_usd: 0 },
        breakdown: [],
        daily_series: [],
      }),
    });
  });

  // Mock admin tool-usage endpoint (Tool Usage panel in the Analytics tab)
  await page.route('**/admin/tool-usage**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        summary: { total_invocations: 0, unique_tools: 0, turns_with_tools: 0 },
        breakdown: [],
        days: 30,
      }),
    });
  });

  // Mock providers status (needed by ChatTab and ProviderConnectionCards)
  // Default: no connected providers. A spec that needs to control this —
  // including controlling *when* the answer arrives — passes
  // `skipProvidersRoute` and registers its own.
  if (!skipProvidersRoute) {
    await page.route('**/api/providers', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ providers: [] }),
      });
    });
  }

  // Default onboarding status: a fully onboarded user. Specs exercising the
  // forced-onboarding flow override this with `needs_provider_connection: true`
  // via their own `page.route('**/api/me/onboarding-status', …)` call placed
  // BEFORE `loginToDashboard` so the override wins.
  await page.route('**/api/me/onboarding-status', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(ONBOARDED_STATUS),
    });
  });

  // Mock coaches (the chat header and the @handle palette read this list)
  await page.route('**/api/agents**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ agents: [], total: 0, metadata: { timestamp: new Date().toISOString(), api_version: 'v1' } }),
    });
  });

  // Mock an agent's version history (the edit sheet lists it): a never-edited
  // agent has none. Registered after the list mock so it wins for this sub-path.
  await page.route('**/api/agents/*/versions', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ versions: [], current_version: 0, total: 0 }),
    });
  });

  // Mock notifications (needed by sidebar NotificationBell + feed dropdown).
  // Pattern uses `notifications**` (no slash before **) so it also matches the
  // bare `/api/notifications?limit=10` feed query — the slash variant excluded
  // it and a 401 from the dev server fired the auth-failure event, logging the
  // user back out mid-test.
  await page.route('**/api/notifications**', async (route) => {
    const url = route.request().url();
    if (url.includes('unread-count')) {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ count: 0 }),
      });
    } else {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ data: [], total: 0, unread_count: 0 }),
      });
    }
  });

  // Mock store endpoints (needed by Discover tab)
  await page.route('**/api/store/**', async (route) => {
    const url = route.request().url();
    if (url.includes('/installations')) {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ agents: [], metadata: { timestamp: new Date().toISOString(), api_version: 'v1' } }),
      });
    } else if (url.includes('/categories')) {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ categories: [], metadata: { timestamp: new Date().toISOString(), api_version: 'v1' } }),
      });
    } else {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ agents: [], next_cursor: null, has_more: false, metadata: { timestamp: new Date().toISOString(), api_version: 'v1' } }),
      });
    }
  });

}

/**
 * One user for the admin console's list, and the endpoints their detail drawer
 * reads. An unmocked or wrongly shaped one takes the drawer down with it.
 */
export async function mockAdminUserDrawer(page: Page, createdAt: string) {
  const user = {
    id: 'user-alice',
    email: 'alice@acme.com',
    display_name: 'Alice Athlete',
    is_admin: false,
    role: 'user',
    user_status: 'active',
    tier: 'starter',
    tenant_id: 'tenant-acme',
    created_at: createdAt,
    last_active: createdAt,
  };
  const reply = (body: unknown) => ({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
  await page.route('**/api/admin/users**', async (route) => {
    if (/\/api\/admin\/users(\?|$)/.test(route.request().url())) {
      await route.fulfill(reply({ success: true, message: 'ok', data: { users: [user], total: 1, total_count: 1, has_more: false } }));
    } else {
      await route.fallback();
    }
  });
  await page.route('**/admin/users/*/rate-limit', (route) =>
    route.fulfill(reply({
      data: {
        user_id: user.id,
        tier: 'starter',
        rate_limits: { monthly: { limit: 10000, used: 500, remaining: 9500 } },
        reset_times: { monthly_reset: createdAt },
        override_active: false,
        override_note: null,
      },
    })),
  );
  await page.route('**/admin/users/*/activity**', (route) =>
    route.fulfill(reply({ data: { user_id: user.id, period_days: 30, total_requests: 0, top_tools: [] } })),
  );
  await page.route('**/api/admin/users/*/admin-profile**', (route) =>
    route.fulfill(reply({
      user_id: user.id,
      coaching_persona: 'casual',
      default_coach_id: null,
      installed_agents: [],
      joined_groups: [],
    })),
  );
  await page.route('**/api/admin/users/*/features', (route) =>
    route.fulfill(reply({ rows: [], known: [] })),
  );
  const row = (call_type: string, total_tokens: number, calls: number, cost_usd: number) => ({
    provider: 'anthropic',
    model: 'claude-sonnet-5-5',
    call_type,
    total_tokens,
    prompt_tokens: total_tokens,
    completion_tokens: 0,
    calls,
    cost_usd,
  });
  await page.route('**/api/admin/users/*/usage**', (route) =>
    route.fulfill(reply({
      user_id: user.id,
      from: createdAt,
      total_cost_usd: 0.2,
      daily: [],
      by_model: [
        row('chat', 216461, 6, 0.19),
        row('memory_extraction', 8269, 3, 0.0063),
        row('claim_judge', 3248, 3, 0.0061),
        row('compaction_summary', 1339, 3, 0.0048),
      ],
    })),
  );
}

/**
 * How long to wait for the app shell to appear on first navigation.
 *
 * This is a wait on Vite's on-demand transform of the app, not an assertion
 * about the page. Playwright starts a fresh dev server per run
 * (`reuseExistingServer: false`) and several workers hit it cold at once, so
 * the first render routinely takes longer than the 10s this used to allow —
 * producing failures that moved between specs from run to run and looked like
 * real a11y regressions. Nothing here is asserted on time; a genuinely missing
 * form still fails, just after a wait that a cold machine can actually meet.
 *
 * Kept well inside the 60s per-test timeout in `playwright.config.ts`. Setting
 * the two equal is its own bug: one slow login consumes the entire budget and
 * the failure resurfaces further down as a click timing out on an element the
 * test was never going to reach.
 */
export const APP_SHELL_TIMEOUT_MS = 20000;

/**
 * The login screen's sign-in button. By test id, not by name: the label is
 * translated, so matching "Sign in" tied every spec to the chrome being
 * English, and the French sweeps could not sign in at all.
 */
export const SIGN_IN_BUTTON = '[data-testid="sign-in-button"]';

/**
 * Stand in for the server's hosted sign-in (carnet#787).
 *
 * The app sends the athlete to `/oauth2/authorize`; the real server shows its
 * login page there and, once the password is accepted, redirects back to the
 * `redirect_uri` the app sent with a code and the app's own `state`. This
 * answers that navigation with the redirect directly — or with `error` when a
 * spec needs a refused sign-in (`access_denied` is a suspended account). The
 * password form itself is the server's, tested on the Rust side.
 */
export async function mockHostedSignIn(page: Page, outcome: { error?: string } = {}) {
  await page.route('**/oauth2/authorize**', async (route) => {
    const request = new URL(route.request().url());
    const redirectUri = request.searchParams.get('redirect_uri');
    if (!redirectUri) {
      await route.fulfill({ status: 400, contentType: 'text/plain', body: 'redirect_uri missing' });
      return;
    }
    const callback = new URL(redirectUri);
    if (outcome.error) {
      callback.searchParams.set('error', outcome.error);
    } else {
      callback.searchParams.set('code', 'e2e-code');
    }
    callback.searchParams.set('state', request.searchParams.get('state') ?? '');
    await route.fulfill({ status: 302, headers: { location: callback.toString() } });
  });
}

/** Wait for the login screen: its sign-in button is painted. */
export async function waitForLoginScreen(page: Page, timeout = APP_SHELL_TIMEOUT_MS) {
  await page.locator(SIGN_IN_BUTTON).waitFor({ state: 'visible', timeout });
}

/**
 * Sign in from the login screen the way an athlete does: press the button,
 * pass through the (mocked) hosted sign-in, and return to the app once the
 * callback has redeemed its code and left `/auth/callback`.
 *
 * Installs the hosted-sign-in mock unless the spec already installed its own
 * (pass `mockHostedPage: false`), and expects `**\/oauth/token` to be mocked
 * for the code exchange — `setupDashboardMocks` does that.
 */
export async function signInThroughHostedPage(page: Page, options: { mockHostedPage?: boolean } = {}) {
  if (options.mockHostedPage !== false) {
    await mockHostedSignIn(page);
  }
  await waitForLoginScreen(page);
  // The callback is seen as the navigation commits, not at its `load`: the
  // callback redeems its code and leaves `/auth/callback` as soon as its
  // script runs, which can be before `load` on a slow page (the extension
  // spec serves the app through a proxy), and a wait for `load` then never
  // sees the callback's URL.
  await Promise.all([
    page.waitForURL((url) => url.pathname === '/auth/callback', {
      timeout: APP_SHELL_TIMEOUT_MS,
      waitUntil: 'commit',
    }),
    page.locator(SIGN_IN_BUTTON).click(),
  ]);
  await page.waitForURL((url) => url.pathname !== '/auth/callback', { timeout: APP_SHELL_TIMEOUT_MS });
  // An admin is asked, at every sign-in, which app to open (carnet#1631). A
  // refused sign-in comes back to the login screen instead, and is left there.
  const mode = VIEW_MODE_AT_SIGN_IN.get(page);
  if (mode) {
    const picker = page.getByTestId('view-mode-picker');
    await picker.or(page.locator(SIGN_IN_BUTTON)).first().waitFor({ timeout: APP_SHELL_TIMEOUT_MS });
    if (await picker.isVisible()) {
      await page.getByTestId(`view-mode-${mode}`).click();
    }
  }
}

/**
 * Signs in through the login screen and the mocked hosted sign-in.
 * Requires setupDashboardMocks() to be called first; the user is the one
 * setupDashboardMocks was given.
 */
export async function loginToDashboard(page: Page) {
  await page.goto('/');
  await signInThroughHostedPage(page);

  // Wait for dashboard to load - wait for main content area which only exists after successful login
  // Note: 'text=Dravr' would match login page's "Dravr" title, so use 'main' instead
  await page.waitForSelector('main', { timeout: APP_SHELL_TIMEOUT_MS });
  await page.waitForTimeout(300);
}

/**
 * Opens the athlete's own conversation the way a signed-in athlete does: it
 * is Home, where sign-in lands, so this waits for Home's personal surface —
 * pressing Home in the primary navigation first when another tab is open.
 * Only the visible one of the rail and the bottom bar is clicked.
 */
export async function openHome(page: Page) {
  if (!/#home(\/|$)/.test(new URL(page.url()).hash)) {
    await page
      .getByRole('navigation', { name: 'Primary navigation' })
      .getByRole('button', { name: 'Home', exact: true })
      .filter({ visible: true })
      .first()
      .click();
  }
  await page.waitForURL(/#home(\/|$)/, { timeout: APP_SHELL_TIMEOUT_MS });
  await page.getByTestId('home-page').waitFor({ timeout: APP_SHELL_TIMEOUT_MS });
}

/**
 * Opens one of the athlete's own conversations by title, the way an athlete
 * does on Home: the History sheet lists them, and picking a row opens it and
 * closes the sheet. Works whichever thread Home opened on.
 */
export async function openPersonalConversation(page: Page, title: string) {
  await openHome(page);
  await page.getByTestId('home-history-button').click();
  const history = page.getByRole('dialog', { name: 'History' });
  await history.getByTestId('conversation-row').filter({ hasText: title }).first().click();
  await history.waitFor({ state: 'hidden', timeout: APP_SHELL_TIMEOUT_MS });
}

/**
 * Opens the Groups tab — the rooms the athlete shares with other people — from
 * the primary navigation. The tab keeps the `chat` route.
 */
export async function openGroups(page: Page) {
  await page
    .getByRole('navigation', { name: 'Primary navigation' })
    .getByRole('button', { name: 'Groups', exact: true })
    .filter({ visible: true })
    .first()
    .click();
  await page.waitForURL(/#chat(\/|$)/, { timeout: APP_SHELL_TIMEOUT_MS });
}

/**
 * Answers the consents a connect asks in a dialog before it leaves for an
 * authorization (`ConnectConsentDialog`) the way an athlete does: Garmin's two
 * boxes (carnet#1157/#1390), or the one Garmin AI box a relay of Garmin
 * recordings offers — Intervals.icu, the Strava app (carnet#1953). A connect
 * through the account sign-in asks them inside the sign-in instead. Ticks the
 * boxes named by their consent key (`garmin`, `garmin_workout_transfer`),
 * none by default, then presses Continue. The dialog loads on the tap, so
 * this waits for it, and returns once it is gone.
 */
export async function answerConnectConsents(page: Page, ticked: readonly string[] = []) {
  const list = page.getByTestId('connect-consent-list');
  await list.waitFor({ state: 'visible', timeout: APP_SHELL_TIMEOUT_MS });
  for (const key of ticked) {
    await page.getByTestId(`connect-consent-${key}`).check();
  }
  await page.getByTestId('connect-consent-continue').click();
  await list.waitFor({ state: 'detached' });
}

/**
 * Navigates to a specific dashboard tab by clicking the sidebar button.
 */
export async function navigateToTab(page: Page, tabName: string) {
  // Try multiple selectors in order of preference:
  // 1. Button with span containing tab name (some UI versions)
  // 2. Button with generic/div containing tab name (current UI)
  // 3. Button containing the text anywhere (handles badges like "2 Users")
  // 4. Button with title attribute (collapsed sidebar)

  const selectors = [
    page.locator('button').filter({ has: page.locator(`span:has-text("${tabName}")`) }),
    page.locator('button').filter({ has: page.locator(`div:has-text("${tabName}")`) }),
    page.locator(`button:has-text("${tabName}")`),
    page.locator(`button[title="${tabName}"]`),
  ];

  for (const selector of selectors) {
    const isVisible = await selector.first().isVisible().catch(() => false);
    if (isVisible) {
      await selector.first().click();
      await page.waitForTimeout(300);
      return;
    }
  }

  // If none of the selectors worked, try clicking by accessible name (handles "2 Users" case)
  const buttonByName = page.getByRole('button', { name: new RegExp(`.*${tabName}.*`, 'i') });
  await buttonByName.click();
  await page.waitForTimeout(300);
}

/**
 * Shorthand for setting up mocks and logging in as an admin.
 */
export async function setupAndLoginAsAdmin(page: Page) {
  await setupDashboardMocks(page, { role: 'admin' });
  await loginToDashboard(page);
}

/**
 * Shorthand for setting up mocks and logging in as a regular user.
 */
export async function setupAndLoginAsUser(page: Page) {
  await setupDashboardMocks(page, { role: 'user' });
  await loginToDashboard(page);
}

/** Getting started for an athlete whose first steps were all done weeks ago: the section is gone. */
const GETTING_STARTED_DONE = {
  rows: ['connect', 'meet_team', 'last_workout', 'about_me_more', 'check_in'].map((id, index) => ({
    id,
    order: index + 1,
    eligible: true,
    done: true,
    current: false,
    postback: index === 0 ? null : `gs:${index + 1}:${id}`,
  })),
  done_count: 5,
  total: 5,
  folded_at: '2026-01-05T08:00:00Z',
  hidden: false,
};

/**
 * Getting started on a first arrival, in the server's order (carnet#1530, the
 * board's order): data connected, the goal and the why next, the cadence, then
 * the flows. The PAR-Q was answered at onboarding, so no health-check row.
 */
const GETTING_STARTED_FIRST_ARRIVAL = {
  rows: [
    { id: 'connect', order: 1, eligible: true, done: true, current: false, postback: null },
    { id: 'about_me_more', order: 2, eligible: true, done: false, current: true, postback: null },
    { id: 'check_in', order: 3, eligible: true, done: false, current: false, postback: null },
    { id: 'meet_team', order: 4, eligible: true, done: false, current: false, postback: 'gs:3:meet_team' },
    { id: 'last_workout', order: 5, eligible: true, done: false, current: false, postback: 'gs:4:last_workout' },
  ],
  done_count: 1,
  total: 5,
  folded_at: null,
  hidden: false,
};

/** The first-arrival team: the lead the thread is bound to and the two members the rules ticked. */
const FIRST_ARRIVAL_TEAM = [
  { id: 'agent-endurance', title: 'Endurance', handle: 'endurance', description: 'Plans and reads every session', category: 'training' },
  { id: 'agent-fuelling', title: 'Fuelling', handle: 'fuelling', description: 'long days, race food', category: 'nutrition' },
  { id: 'agent-recovery', title: 'Recovery', handle: 'recovery', description: 'sleep, HRV, load', category: 'recovery' },
].map((agent) => ({
  ...agent,
  system_prompt: '',
  tags: [],
  token_count: 0,
  is_favorite: false,
  use_count: 0,
  last_used_at: null,
  created_at: '2026-10-01T00:00:00Z',
  updated_at: '2026-10-01T00:00:00Z',
  is_system: true,
  is_assigned: true,
}));

/** The same first arrival before any provider is connected: Connect is the next step. */
const GETTING_STARTED_NO_PROVIDER = {
  ...GETTING_STARTED_FIRST_ARRIVAL,
  rows: GETTING_STARTED_FIRST_ARRIVAL.rows.map((row) =>
    row.id === 'connect'
      ? { ...row, done: false, current: true }
      : row.id === 'last_workout'
        ? { ...row, eligible: false, postback: null }
        : { ...row, current: false },
  ),
  done_count: 0,
};

/**
 * A returning athlete's Getting started (carnet#1528): they answered the
 * lead's welcome and set a cadence, so Meet your team and the check-in are
 * done and the goal and the why is next.
 */
const GETTING_STARTED_RETURNING = {
  ...GETTING_STARTED_FIRST_ARRIVAL,
  rows: GETTING_STARTED_FIRST_ARRIVAL.rows.map((row) =>
    row.id === 'meet_team' || row.id === 'check_in' ? { ...row, done: true, postback: null } : row,
  ),
  done_count: 3,
};

/** The thread Home opens on in these mocks: the athlete's personal thread, led by Endurance. */
const HOME_THREAD_ID = 'conv-home';

/** Fill a server-rendered template's positional `{n}` slots, as the server's `format_template` does. */
function fillTemplate(template: string, ...args: string[]): string {
  return template.replace(/\{(\d+)\}/g, (slot, index: string) => args[Number(index)] ?? slot);
}

interface WelcomeCorpus {
  app: Record<string, string>;
  use_cases: Record<string, { label: string }>;
  messaging: { agent_welcome: Record<string, string> };
}

function englishCorpus(): WelcomeCorpus {
  const file = path.resolve(process.cwd(), '../packages/i18n/src/locales/en/translation.json');
  return JSON.parse(fs.readFileSync(file, 'utf-8')) as WelcomeCorpus;
}

/**
 * The lead's first welcome as the server writes it at the team step
 * (carnet#1528): the greeting and the role, what it can see, the figure line
 * read from synced history when `history` is set, the team, and how to change
 * who leads, with its three ranked starters and "Change agent" as the row's
 * actions. Every sentence is the English corpus's, so the mock reads what the
 * server would write.
 */
function firstWelcomeRow(history: boolean) {
  const corpus = englishCorpus();
  const w = corpus.messaging.agent_welcome;
  const sport = (key: string) => corpus.app[key];
  const figures = [
    fillTemplate(w.figures_read, '90', '46', `${sport('sportRun')} 38, ${sport('sportRide')} 6, ${sport('sportSwim')} 2`),
    fillTemplate(w.figures_per_week, '4'),
    fillTemplate(w.figures_last, `${sport('sportRun')}, ${fillTemplate(w.figures_distance_time, '21.4 km', '1:52:14')}`),
  ].join(' ');
  const content = [
    fillTemplate(w.greeting, 'Endurance', 'Plans and reads every session.'),
    w.can_see,
    history ? figures : null,
    fillTemplate(w.team_many, fillTemplate(w.list_and, 'Fuelling', 'Recovery')),
    w.change_line,
  ]
    .filter((line): line is string => line !== null)
    .join('\n\n');
  const starters = history ? ['last_workout', 'load', 'can_see'] : ['connect', 'can_see', 'zone2'];
  return {
    id: 'welcome-home',
    role: 'assistant',
    content,
    finish_reason: 'agent_welcome',
    created_at: '2026-10-21T07:42:00Z',
    actions: {
      title: w.starters_title,
      actions: [
        ...starters.map((id, slot) => ({
          label: corpus.use_cases[id].label,
          action_type: 'postback',
          value: `uc:${slot}:${id}`,
        })),
        { label: w.change_label, action_type: 'postback', value: '/agent' },
      ],
    },
  };
}

/**
 * Serve `messages` as the Home thread's transcript, and the thread as the one
 * row of the conversation list, whose agent names the thread's header; every
 * other call falls through.
 */
async function mockHomeThread(page: Page, messages: unknown[]): Promise<void> {
  await page.route(`**/api/chat/conversations/${HOME_THREAD_ID}/messages**`, async (route) => {
    if (route.request().method() !== 'GET') {
      await route.fallback();
      return;
    }
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ messages, feedback: [] }) });
  });
  await page.route('**/api/chat/conversations**', async (route) => {
    const url = new URL(route.request().url());
    if (route.request().method() !== 'GET' || url.pathname !== '/api/chat/conversations') {
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        conversations: [
          {
            id: HOME_THREAD_ID,
            title: 'Endurance',
            agent_id: 'agent-endurance',
            agent_title: 'Endurance',
            group_id: null,
            personal: true,
            channel_type: 'web',
            message_count: messages.length,
            total_tokens: 0,
            unread_count: 0,
            created_at: '2026-10-21T07:40:00Z',
            updated_at: '2026-10-21T07:50:20Z',
          },
        ],
        total: 1,
        limit: 50,
        offset: 0,
      }),
    });
  });
}

/** The provider list a mocked Home reads: Strava, connected or not. */
async function mockHomeProvider(page: Page, connected: boolean): Promise<void> {
  await page.route('**/api/providers', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        providers: [{ provider: 'strava', display_name: 'Strava', connected, capabilities: [] }],
      }),
    });
  });
}

/**
 * A first arrival on Home (carnet#1098, carnet#1528): the personal thread
 * opens on the lead's welcome, Getting started open on Meet your team, a team
 * of three led by Endurance, a daily check-in. With `provider: false` nothing
 * is connected yet: Connect is the next step and the welcome reads no figures.
 * Call after `setupDashboardMocks` so these routes win.
 */
export async function mockHomeFirstArrival(page: Page, { provider = true }: { provider?: boolean } = {}): Promise<void> {
  const gettingStarted = provider ? GETTING_STARTED_FIRST_ARRIVAL : GETTING_STARTED_NO_PROVIDER;
  await page.route('**/api/me/getting-started', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(gettingStarted) });
  });
  await mockHomeProvider(page, provider);
  await mockHomeThread(page, [firstWelcomeRow(provider)]);
  await mockHomeShell(page);
}

/**
 * A returning athlete on Home (carnet#1528, P5·C): they answered the lead's
 * welcome — the agent's reply to it is the thread's latest message — so Today
 * leads with today's session and Getting started is the meter under the
 * header. Call after `setupDashboardMocks` so these routes win.
 */
export async function mockHomeReturning(page: Page): Promise<void> {
  await page.route('**/api/me/getting-started', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(GETTING_STARTED_RETURNING) });
  });
  await mockHomeProvider(page, true);
  await mockHomeThread(page, [
    firstWelcomeRow(true),
    {
      id: 'reply-athlete',
      role: 'user',
      content: 'Thanks! How did my long run on Sunday look?',
      created_at: '2026-10-21T07:50:00Z',
    },
    {
      id: 'reply-agent',
      role: 'assistant',
      content:
        'Steady: 21.4 km in 1:52:14, and your last third was as even as your first. Keep this week easy; tomorrow is your tempo, 25 minutes at threshold.',
      finish_reason: 'stop',
      created_at: '2026-10-21T07:50:20Z',
    },
  ]);
  await mockHomeShell(page);
}

/** The reads every mocked Home shares: the cadence, the onboarding record, the team and the personal thread. */
async function mockHomeShell(page: Page): Promise<void> {
  await page.route('**/api/me/check-in', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ cadence: 'daily' }) });
  });
  await page.route('**/api/me/onboarding-status', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ ...ONBOARDED_STATUS, pillars_covered: 2, pillars_total: 7 }),
    });
  });
  await page.route('**/api/agents**', async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname !== '/api/agents') {
      await route.fallback();
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        agents: FIRST_ARRIVAL_TEAM,
        total: FIRST_ARRIVAL_TEAM.length,
        metadata: { timestamp: new Date().toISOString(), api_version: 'v1' },
      }),
    });
  });
  await page.route('**/api/chat/personal', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        conversation: {
          id: HOME_THREAD_ID,
          title: 'Endurance',
          agent_id: 'agent-endurance',
          personal: true,
          channel_type: 'web',
          unread_count: 0,
          created_at: '2026-10-21T07:40:00Z',
          updated_at: '2026-10-21T07:42:00Z',
        },
      }),
    });
  });
}

/**
 * A browser whose passkey prompt answers at once with a fixed assertion, as a
 * platform authenticator would after the athlete confirms. The real ceremony
 * runs in e2e-real/step-up-approval.real.spec.ts.
 */
export async function stubPasskeyPrompt(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const bytes = (...values: number[]) => new Uint8Array(values).buffer;
    const credential = {
      id: 'cred-a',
      rawId: bytes(251, 255),
      type: 'public-key',
      response: {
        authenticatorData: bytes(1, 2, 3),
        clientDataJSON: bytes(123, 125),
        signature: bytes(4, 5),
        userHandle: null,
      },
      getClientExtensionResults: () => ({}),
    };
    Object.defineProperty(navigator, 'credentials', {
      value: { get: async () => credential },
      configurable: true,
    });
  });
}
