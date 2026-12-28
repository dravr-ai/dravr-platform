// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: E2E for the athlete Home — sign-in lands on it, the rail logo leads back, a day drafts in its conversation, an activity opens its view
// ABOUTME: Runs against mocked /api/me reads shaped like the server's; a stale cache is followed up on a schedule that ends

import { test, expect, type Page } from '@playwright/test';
import { HOME_STALE_REFETCH_DELAYS_MS } from '@pierre/shared-constants';
import { fulfillCalendar, setupDashboardMocks, loginToDashboard, mockHomeFirstArrival, mockHomeReturning } from './test-helpers';

const TODAY = '2026-09-24';

/** A build-phase plan: today (Thursday) is a tempo run, tomorrow a rest day. */
const PLAN = {
  goal_race: { name: 'Montreal Marathon', date: '2026-11-22', discipline: 'run_marathon', priority: 'A' },
  phases: [
    {
      kind: 'build',
      start: '2026-09-14',
      end: '2026-10-26',
      weeks: 6,
      purpose: 'raise the ceiling',
      intent: 'two hard days, the rest easy',
      current: true,
    },
  ],
  current_phase_index: 0,
  weeks: [
    {
      week_start: '2026-09-21',
      focus: 'threshold volume',
      phase_index: 0,
      current: true,
      days: [
        { date: '2026-09-21', sport: 'run', workout: 'Easy run', duration_min: 40, intensity: 'Z2', rest: false },
        {
          date: '2026-09-24',
          sport: 'run',
          workout: 'Tempo run',
          duration_min: 50,
          intensity: 'threshold',
          rest: false,
          steps: [
            { label: 'Warm-up', duration_seconds: 900, target_zone: 'Z1' },
            { label: 'Tempo', duration_seconds: 1500, target_zone: 'Z3' },
          ],
          fueling: { carbs_g_per_h: 40, fluid_ml_per_h: 500 },
        },
        { date: '2026-09-25', sport: 'rest', workout: '', intensity: '', rest: true },
      ],
    },
    {
      week_start: '2026-09-28',
      focus: 'absorb the block',
      phase_index: 0,
      current: false,
      days: [],
    },
  ],
  weeks_deferred: 4,
};

function activity(id: string, overrides: Record<string, unknown> = {}) {
  return {
    id,
    provider: 'strava',
    name: 'Morning run',
    sport_type: 'run',
    start_date: '2026-09-18T11:00:00Z',
    duration_seconds: 3600,
    distance_meters: 10200,
    elevation_gain_meters: 85,
    has_gps: true,
    summary_polyline: null,
    attribution: null,
    ...overrides,
  };
}

const ACTIVITIES = [
  activity('act-5', {
    name: 'Long ride',
    sport_type: 'ride',
    start_date: '2026-09-20T13:00:00Z',
    duration_seconds: 13260,
    distance_meters: 92400,
    elevation_gain_meters: 820,
  }),
  activity('act-4', { name: 'Tempo Tuesday', summary_polyline: '_p~iF~ps|U_ulLnnqC_mqNvxq`@' }),
  activity('act-3', { name: 'Hill repeats', start_date: '2026-09-16T11:00:00Z' }),
  // Its route was read once and the recording held no GPS.
  activity('act-2', { name: 'Trainer spin', sport_type: 'virtual_ride', has_gps: false, start_date: '2026-09-15T22:00:00Z' }),
  // Garmin's activity list carries no position and this route was never
  // read: the row says it may have one, and the route endpoint answers.
  activity('act-1', { name: 'Lake loop', provider: 'garmin', has_gps: true, start_date: '2026-09-14T11:00:00Z' }),
];

const ROUTE = {
  coordinates: [
    [45.5, -73.6],
    [45.51, -73.61],
    [45.52, -73.63],
  ],
  bounds: { min_latitude: 45.5, max_latitude: 45.52, min_longitude: -73.63, max_longitude: -73.6 },
  elevation_meters: null,
  distances_meters: [0, 1400, 3100],
  climbs: [],
  // Home's routes carry no title: the row or the view names the activity above the map.
  title: null,
  source_tool: 'strava',
};

const CONVERSATION = {
  id: 'conv-home-draft',
  title: 'New conversation',
  agent_id: null,
  created_at: '2026-09-24T10:00:00Z',
  updated_at: '2026-09-24T10:00:00Z',
  message_count: 0,
  unread_count: 0,
  last_message: null,
};

/** One provider of `GET /api/providers`: connected and healthy unless the spec says otherwise. */
function provider(slug: string, displayName: string, overrides: Record<string, unknown> = {}) {
  return {
    provider: slug,
    display_name: displayName,
    requires_oauth: true,
    connected: true,
    needs_reauth: false,
    capabilities: ['activities'],
    consent_required: false,
    ...overrides,
  };
}

interface HomeAnswers {
  plan?: unknown;
  recent?: Array<Record<string, unknown>>;
  connected?: boolean;
  /** The whole provider list, for a spec that needs more than one Strava. */
  providers?: Array<Record<string, unknown>>;
  /** The route answers in order, the last repeating; a drawn route when absent. */
  routes?: Array<Record<string, unknown>>;
  /**
   * The answers to the athlete's route retry (`?retry=true`), which the server
   * reads past its stored answer; the plain answers when absent.
   */
  retriedRoutes?: Array<Record<string, unknown>>;
  /**
   * The answers to the athlete's sync retry (`?retry=true`), which the server
   * refreshes past its pause; the plain answers when absent.
   */
  retriedRecent?: Array<Record<string, unknown>>;
  /** The training status; a mid-block athlete's when absent. */
  status?: Record<string, unknown>;
}

/** A mid-block athlete: five days of trend crossing the zero line, a load ratio, no lighter day called for. */
const STATUS = {
  today: TODAY,
  form: { band: 'heavy_block', pct_of_fitness: -22 },
  trend: [
    { date: '2026-09-20', band: 'productive', pct_of_fitness: -12 },
    { date: '2026-09-21', band: 'balanced', pct_of_fitness: -4 },
    { date: '2026-09-22', band: 'fresh', pct_of_fitness: 6 },
    { date: '2026-09-23', band: 'productive', pct_of_fitness: -15 },
    { date: TODAY, band: 'heavy_block', pct_of_fitness: -22 },
  ],
  load_ratio: { ratio: 1.37, acute_days: 7, chronic_days: 28 },
  recovery_days: 0,
};

/**
 * The Home reads and a provider status, registered after the shared mocks so
 * they win. `recent` is a sequence: each read takes the next answer and the
 * last one repeats, so a spec can script a stale answer and its refresh.
 * Returns the recent-activities call counter and the route calls seen.
 */
async function mockHome(page: Page, answers: HomeAnswers = {}) {
  const recent = answers.recent ?? [
    { activities: ACTIVITIES, as_of: '2026-09-24T08:15:00Z', sync_failure: null, stale: false },
  ];
  const routes = answers.routes ?? [{ route: ROUTE, reason: null }];
  const retriedRoutes = answers.retriedRoutes ?? routes;
  const retriedRecent = answers.retriedRecent ?? recent;
  const providers = answers.providers ?? [provider('strava', 'Strava', { connected: answers.connected ?? true })];
  const calls = { recent: 0, retriedRecent: 0, routes: [] as string[] };
  await page.route('**/api/providers', async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ providers }) });
  });
  await page.route('**/api/me/training-plan**', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ plan: answers.plan === undefined ? PLAN : answers.plan, today: TODAY }),
    });
  });
  await page.route('**/api/me/training-status', async (route) => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(answers.status ?? STATUS),
    });
  });
  await page.route('**/api/me/calendar**', (route) =>
    fulfillCalendar(route, {
      today: TODAY,
      plan: answers.plan === undefined ? PLAN : answers.plan,
      activities: recent[0].activities,
    }),
  );
  await page.route('**/api/me/activities/recent**', async (route) => {
    const retried = new URL(route.request().url()).searchParams.get('retry') === 'true';
    const body = retried
      ? retriedRecent[Math.min(calls.retriedRecent, retriedRecent.length - 1)]
      : recent[Math.min(calls.recent, recent.length - 1)];
    if (retried) {
      calls.retriedRecent += 1;
    } else {
      calls.recent += 1;
    }
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
  });
  await page.route('**/api/me/activities/*/*/route**', async (route) => {
    const url = new URL(route.request().url());
    const retried = url.searchParams.get('retry') === 'true';
    const plainReads = calls.routes.filter((path) => !path.endsWith('?retry=true')).length;
    const retriedReads = calls.routes.length - plainReads;
    const body = retried
      ? retriedRoutes[Math.min(retriedReads, retriedRoutes.length - 1)]
      : routes[Math.min(plainReads, routes.length - 1)];
    calls.routes.push(`${url.pathname}${url.search}`);
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(body) });
  });
  // Keep the map hermetic: the basemap is a third-party tile server, and the
  // figure, its caption and the source line are what the page owns.
  await page.route(/openfreemap\.org/, (route) => route.abort());
  return calls;
}

/** The conversation a draft opens, and its empty transcript. */
async function mockConversationCreate(page: Page) {
  await page.route(`**/api/chat/conversations/${CONVERSATION.id}/messages**`, async (route) => {
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ messages: [] }) });
  });
  // On Home a new chat is a topic in the athlete's one thread; with none yet,
  // the topic forges it (carnet#840).
  await page.route('**/api/chat/personal/topics', async (route) => {
    await route.fulfill({
      status: 201,
      contentType: 'application/json',
      body: JSON.stringify({ conversation: { ...CONVERSATION, personal: true }, divider: null }),
    });
  });
  await page.route(/\/api\/chat\/conversations(\?.*)?$/, async (route, request) => {
    if (request.method() === 'POST') {
      await route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(CONVERSATION) });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ conversations: [], total: 0, limit: 50, offset: 0 }),
    });
  });
}

/**
 * An athlete whose personal thread already holds a conversation, and a server
 * that creates each new chat as a conversation of its own (carnet#1473): the
 * list holds the personal thread and every chat created since, newest first,
 * and each new one's transcript is its agent's welcome alone. Records every
 * create and every topic opened.
 */
async function mockPersonalThreadWithHistory(page: Page) {
  const personal = {
    id: 'conv-personal',
    title: 'Training',
    agent_id: null,
    group_id: null,
    personal: true,
    created_at: '2026-09-20T10:00:00Z',
    updated_at: '2026-09-20T10:05:00Z',
    message_count: 2,
    unread_count: 0,
  };
  const history = [
    { id: 'msg-old-1', conversation_id: personal.id, role: 'assistant', content: 'How did the long run feel?', created_at: '2026-09-20T10:00:00Z' },
    { id: 'msg-old-2', conversation_id: personal.id, role: 'user', content: 'Felt strong until 25 km.', created_at: '2026-09-20T10:05:00Z' },
  ];
  const created: Array<Record<string, unknown>> = [];
  const topics: string[] = [];
  const conversations: Array<Record<string, unknown>> = [personal];

  await page.route('**/api/chat/personal/topics', async (route) => {
    topics.push(route.request().url());
    await route.fulfill({ status: 500, contentType: 'application/json', body: '{}' });
  });
  await page.route(/\/api\/chat\/conversations(\?.*)?$/, async (route, request) => {
    if (request.method() === 'POST') {
      created.push((request.postDataJSON() ?? {}) as Record<string, unknown>);
      const id = `conv-${created.length + 1}`;
      const row = {
        ...personal,
        id,
        title: `Chat ${created.length}`,
        personal: false,
        message_count: 1,
        created_at: `2026-09-24T1${created.length}:00:00Z`,
        updated_at: `2026-09-24T1${created.length}:00:00Z`,
      };
      conversations.unshift(row);
      await route.fulfill({ status: 201, contentType: 'application/json', body: JSON.stringify(row) });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ conversations, total: conversations.length, limit: 50, offset: 0 }),
    });
  });
  await page.route(/\/api\/chat\/conversations\/[^/]+\/messages(\?.*)?$/, async (route, request) => {
    if (request.method() !== 'GET') {
      await route.fallback();
      return;
    }
    const id = new URL(request.url()).pathname.split('/')[4] ?? '';
    const messages =
      id === personal.id
        ? history
        : [{ id: `msg-welcome-${id}`, conversation_id: id, role: 'assistant', content: `Welcome to ${id}`, created_at: '2026-09-24T12:00:00Z' }];
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ messages }) });
  });
  return { created, topics };
}

/** `GET /api/me/activities/strava/act-4` — the Tempo Tuesday row's view, with its splits. */
const TEMPO_DETAIL = {
  activity: ACTIVITIES[1],
  average_heart_rate: 158,
  max_heart_rate: 176,
  average_speed_mps: 2.8333,
  max_speed_mps: 4.1,
  average_power: null,
  calories: 712,
  splits: [
    {
      index: 1,
      distance_meters: 1000,
      elapsed_time_seconds: 362,
      moving_time_seconds: 355,
      elevation_difference_meters: 6,
      average_speed_mps: 2.8169,
      average_heart_rate: 151,
    },
    {
      index: 2,
      distance_meters: 1000,
      elapsed_time_seconds: 350,
      moving_time_seconds: null,
      elevation_difference_meters: -4,
      average_speed_mps: 2.8571,
      average_heart_rate: 160,
    },
  ],
  laps: [],
  conversation_id: null,
};

/** A marathon's worth of the Tempo Tuesday view: forty-two one-kilometre splits. */
const MARATHON_DETAIL = {
  ...TEMPO_DETAIL,
  splits: Array.from({ length: 42 }, (_, index) => ({
    index: index + 1,
    distance_meters: 1000,
    elapsed_time_seconds: 355 + (index % 7),
    moving_time_seconds: 352 + (index % 7),
    elevation_difference_meters: (index % 5) - 2,
    average_speed_mps: 1000 / (352 + (index % 7)),
    average_heart_rate: 150 + (index % 12),
  })),
};

const RECOVERY_REPLY = 'Keep tomorrow easy: 40 minutes in Z1, then strides.';

/**
 * The activity reads and the chat turn its questions go out on. Every
 * activity's view answers with `details[id]`, or 404 when the spec gives
 * none, naming the thread its view linked (`links`), as the server's detail
 * does; each turn is recorded and answered with {@link RECOVERY_REPLY}, and a
 * read of the thread afterwards holds every turn sent, as the server's does.
 */
async function mockActivityView(page: Page, details: Record<string, unknown> = { 'act-4': TEMPO_DETAIL }) {
  const sent: string[] = [];
  const links: Record<string, string | null> = {};
  const transcript: Array<Record<string, unknown>> = [];
  await page.route(/\/api\/me\/activities\/[^/]+\/[^/?]+(\?.*)?$/, async (route) => {
    const id = decodeURIComponent(new URL(route.request().url()).pathname.split('/').pop() ?? '');
    if (id === 'recent') {
      await route.fallback();
      return;
    }
    const body = details[id];
    await route.fulfill(
      body === undefined
        ? { status: 404, contentType: 'application/json', body: JSON.stringify({ message: 'not found' }) }
        : {
            status: 200,
            contentType: 'application/json',
            body: JSON.stringify({ ...(body as object), conversation_id: links[id] ?? null }),
          },
    );
  });
  await page.route(/\/api\/me\/activities\/[^/]+\/[^/]+\/conversation$/, async (route, request) => {
    const segments = new URL(request.url()).pathname.split('/');
    const id = decodeURIComponent(segments[segments.length - 2] ?? '');
    const link = JSON.parse(request.postData() ?? '{}') as { conversation_id: string | null };
    links[id] = link.conversation_id;
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(link) });
  });
  await page.route(`**/api/chat/conversations/${CONVERSATION.id}/messages**`, async (route, request) => {
    if (request.method() !== 'POST') {
      if (transcript.length === 0) {
        await route.fallback();
        return;
      }
      await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ messages: transcript }) });
      return;
    }
    const content = (JSON.parse(request.postData() ?? '{}') as { content: string }).content;
    sent.push(content);
    const n = sent.length;
    const turn = {
      turn_id: '00000000-0000-4000-8000-000000000676',
      user_message: {
        id: `msg-user-676-${n}`,
        conversation_id: CONVERSATION.id,
        role: 'user',
        content,
        created_at: '2026-09-24T10:05:00Z',
      },
      assistant: {
        message: {
          id: `msg-assistant-676-${n}`,
          conversation_id: CONVERSATION.id,
          role: 'assistant',
          content: RECOVERY_REPLY,
          created_at: '2026-09-24T10:05:02Z',
        },
        blocks: [{ type: 'prose', text: RECOVERY_REPLY }],
        finish_reason: 'stop',
      },
      conversation_updated_at: '2026-09-24T10:05:02Z',
      telemetry: { model: 'test', provider_name: 'test', tool_calls_count: 0, tools_called: [], execution_time_ms: 10 },
    };
    transcript.push(turn.user_message, turn.assistant.message);
    await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(turn) });
  });
  return Object.assign(sent, { links });
}

async function signInAthlete(page: Page) {
  await setupDashboardMocks(page, { role: 'user', email: 'alice@acme.com', displayName: 'Alice Test' });
}

async function login(page: Page) {
  await loginToDashboard(page);
  await expect(page.getByTestId('home-page')).toBeVisible();
}

test.describe('Athlete Home', () => {
  // carnet#1528 (P5·A): the lead speaks first — the thread opens on its
  // welcome, with the figures it read and its starters as ink links — and
  // Today leads with what to do next.
  test('a first arrival opens on the lead’s welcome and Today on Getting started, and a first step goes out as a turn', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockHomeFirstArrival(page);
    await login(page);

    const panel = page.getByTestId('home-today-panel');
    const started = panel.getByTestId('home-getting-started');
    await expect(started).toBeVisible();
    await expect(started.getByTestId('home-getting-started-count')).toHaveText('1 of 5');
    await expect(started.getByTestId('home-getting-started-row-connect')).toHaveAttribute('data-state', 'done');
    // The board's order: Connect first, then the questions the wizard left to Home (carnet#1530).
    await expect(started.locator('li[data-testid^="home-getting-started-row-"]')).toHaveCount(5);
    expect(
      await started
        .locator('li[data-testid^="home-getting-started-row-"]')
        .evaluateAll((rows) => rows.map((row) => row.getAttribute('data-testid')?.replace('home-getting-started-row-', ''))),
    ).toEqual(['connect', 'about_me_more', 'check_in', 'meet_team', 'last_workout']);
    await expect(started.getByTestId('home-getting-started-row-about_me_more')).toHaveAttribute('aria-current', 'step');
    await expect(started.getByTestId('home-getting-started-row-about_me_more')).toContainText('Your goal and your why');
    await expect(started.getByTestId('home-getting-started-row-meet_team')).toContainText(
      'Reply to Endurance in your thread',
    );

    // The message that row points at is there: the lead's welcome, with what
    // it read of the synced history and its starters as links.
    const welcome = page.getByTestId('message-row').first();
    await expect(welcome).toContainText('I read your last 90 days: 46 sessions');
    await expect(welcome).toContainText('You can change any time: type /agent.');
    await expect(welcome.getByTestId('welcome-starters').getByRole('button')).toHaveText([
      'My last workout',
      'My last 6 weeks',
      'What can you see?',
    ]);
    await expect(welcome.getByTestId('welcome-commands').getByRole('button')).toHaveText(['Change agent']);
    // A first arrival has no meter: the whole list is in Today.
    await expect(page.getByTestId('home-getting-started-meter')).toHaveCount(0);

    // Your team is one folded row under the status; Manage unfolds it.
    const team = panel.getByTestId('home-team');
    await expect(team.getByTestId('home-team-names')).toHaveText('Endurance, Fuelling, and Recovery');
    await team.getByRole('button', { name: 'Manage your team' }).click();
    await expect(team.getByTestId('home-team-lead')).toContainText('Leads your thread');
    await expect(team.getByTestId('home-team-member')).toHaveText([/@fuelling/, /@recovery/]);
    // Getting started, then today's session, then Your team.
    await expect(panel.getByTestId('home-today')).toBeVisible();
    const order = await panel
      .locator('[data-testid="home-getting-started"], [data-testid="home-team"], [data-testid="home-today"]')
      .evaluateAll((sections) => sections.map((section) => section.getAttribute('data-testid')));
    expect(order).toEqual(['home-getting-started', 'home-today', 'home-team']);
    await expect(panel.locator('.btn-primary')).toHaveCount(0);

    const sent = page.waitForRequest(
      (request) => request.method() === 'POST' && /\/api\/chat\/conversations\/[^/]+\/messages/.test(request.url()),
    );
    await started.getByTestId('home-getting-started-row-meet_team').getByRole('button').click();
    expect((await sent).postDataJSON()).toMatchObject({ content: 'gs:3:meet_team' });
  });

  test('an athlete with no team is offered Pick your team, which opens the picker over Home', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await login(page);

    const team = page.getByTestId('home-today-panel').getByTestId('home-team');
    await expect(team.getByTestId('home-team-empty')).toHaveText(/No team yet\./);
    await team.getByTestId('home-team-pick').click();
    await expect(page.getByRole('dialog', { name: 'Pick your team' })).toBeVisible();
  });

  test('Getting started hides on the server and Settings brings it back; Find more leads to Discover', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockHomeFirstArrival(page);
    await login(page);

    const panel = page.getByTestId('home-today-panel');
    const put = page.waitForRequest(
      (request) => request.method() === 'PUT' && request.url().includes('/api/me/home-preferences'),
    );
    await panel.getByRole('button', { name: 'Hide Getting started' }).click();
    expect((await put).postDataJSON()).toEqual({ getting_started_hidden: true });
    await expect(panel.getByTestId('home-getting-started')).toHaveCount(0);
    await expect(panel.getByTestId('home-team')).toBeVisible();

    await panel.getByTestId('home-team').getByRole('button', { name: 'Manage your team' }).click();
    await panel.getByTestId('home-team').getByRole('button', { name: 'Find more' }).click();
    await expect(page).toHaveURL(/#discover/);
  });

  // carnet#1528 (P5·C): once the athlete has answered the welcome, Today
  // leads with today's session and Getting started is one slim line under
  // the header, whose Continue opens the next step.
  test('a returning athlete gets Today first and the Getting started meter under the header', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockHomeReturning(page);
    await login(page);

    const meter = page.getByTestId('home-getting-started-meter');
    await expect(meter).toContainText('3 of 5');
    await expect(meter).toContainText('Next step: Your goal and your why');
    const panel = page.getByTestId('home-today-panel');
    await expect(panel.getByTestId('home-team')).toBeVisible();
    await expect(panel.getByTestId('home-status')).toBeVisible();
    await expect(panel.getByTestId('home-getting-started')).toHaveCount(0);
    const order = await panel
      .locator('[data-testid="home-today"], [data-testid="home-week"], [data-testid="home-status"], [data-testid="home-team"]')
      .evaluateAll((sections) => sections.map((section) => section.getAttribute('data-testid')));
    expect(order).toEqual(['home-today', 'home-week', 'home-status', 'home-team']);

    await meter.getByTestId('home-getting-started-meter-continue').click();
    await expect(page.getByRole('dialog', { name: 'Your goal and your why' })).toBeVisible();
  });

  test('sign-in lands on Home: today, the week, and the latest activities', async ({ page }) => {
    await signInAthlete(page);
    const calls = await mockHome(page);
    await login(page);

    await expect(page).toHaveURL(/#home$/);
    await expect(page.getByRole('heading', { level: 2, name: 'Home' })).toBeVisible();
    await expect(page.getByTestId('home-today-session-0')).toContainText('Tempo run');
    await expect(page.getByTestId('home-today-session-0')).toContainText('Build · week 2');
    await expect(page.getByTestId('home-tomorrow')).toContainText('Rest');
    await expect(page.getByTestId(`home-week-day-${TODAY}`)).toHaveAttribute('aria-current', 'date');
    await expect(page.getByTestId('home-next-week')).toContainText('absorb the block');

    await expect(page.getByRole('figure', { name: 'Map of the recorded route' })).toBeVisible();
    await expect(page.getByTestId('home-activity-row')).toHaveCount(4);
    // The polyline row and the two rows the route endpoint answers for.
    await expect(page.getByTestId('route-sketch')).toHaveCount(3);
    // The latest and the two rows without a polyline — never the row with
    // one, nor the row whose route held no GPS.
    await expect.poll(() => [...calls.routes].sort()).toEqual([
      '/api/me/activities/garmin/act-1/route?burst=true',
      '/api/me/activities/strava/act-3/route?burst=true',
      '/api/me/activities/strava/act-5/route?burst=true',
    ]);
    await expect(page.getByTestId('provider-reconnect-banner')).toHaveCount(0);
    // The rail marks Home as the page the athlete is on.
    await expect(page.getByTestId('icon-rail').getByRole('button', { name: 'Home', exact: true }).last()).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  test('a sport picked on the weekly volume filters the recent activities, read from the server, and All sports brings every one back', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    // Registered after the shared mocks, so these win: a run and ride week,
    // and a recent list that answers by the sport the request names.
    const sportsAsked: Array<string | null> = [];
    await page.route('**/api/me/training-volume', async (route) => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          today: TODAY,
          weeks: [
            {
              week_start: '2026-09-21',
              sports: [
                { sport_type: 'run', activities: 3, distance_meters: 30_000, duration_seconds: 10_800, elevation_gain_meters: 85 },
                { sport_type: 'ride', activities: 1, distance_meters: 92_400, duration_seconds: 13_260, elevation_gain_meters: 820 },
              ],
            },
          ],
          garmin_contribution: null,
        }),
      });
    });
    await page.route('**/api/me/activities/recent**', async (route) => {
      const sport = new URL(route.request().url()).searchParams.get('sport');
      sportsAsked.push(sport);
      const activities = sport === null ? ACTIVITIES : ACTIVITIES.filter((row) => row.sport_type === sport);
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ activities, as_of: '2026-09-24T08:15:00Z', sync_failure: null, stale: false }),
      });
    });
    await login(page);

    const list = page.getByTestId('home-activities');
    await expect(list.getByTestId('home-activity-row')).toHaveCount(4);
    await page.getByTestId('home-volume').getByRole('tab', { name: 'Ride' }).click();

    await expect.poll(() => sportsAsked.at(-1)).toBe('ride');
    await expect(list.getByTestId('home-activity-latest')).toContainText('Long ride');
    await expect(list.getByTestId('home-activity-row')).toHaveCount(0);

    await page.getByTestId('home-volume').getByRole('tab', { name: 'All sports' }).click();
    await expect(list.getByTestId('home-activity-row')).toHaveCount(4);
  });

  test('the training status names the band, form as a share of fitness, its trend, the load and the recovery', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await login(page);

    const status = page.getByTestId('home-status');
    await expect(status.getByRole('heading', { level: 3, name: 'Training status' })).toBeVisible();
    await expect(page.getByTestId('home-status-band')).toHaveText('Heavy block');
    await expect(page.getByTestId('home-status-form')).toHaveText('Form -22% of your fitness');
    await expect(page.getByTestId('home-status-load')).toHaveText('Last 7 days: 1.4× your 28-day average');
    await expect(page.getByTestId('home-status-recovery')).toHaveText('Your form calls for no extra lighter day.');

    const chart = status.getByRole('img', {
      name: 'Form as a share of your fitness from Sep 20 to Sep 24: from -12% to -22%',
    });
    await expect(chart).toBeVisible();
    // Five days served out of the window the server aims for: the label says the four days the line covers.
    await expect(status).toContainText('Your form over the last 4 days');
    await expect(status).not.toContainText('42 days');
    // The chart is as wide as the reading column and a real line: its path spans the box.
    const box = await chart.boundingBox();
    const column = await status.boundingBox();
    expect(Math.round(box?.width ?? 0)).toBe(Math.round(column?.width ?? -1));
    const line = await chart.locator('path').boundingBox();
    expect(line?.width ?? 0).toBeGreaterThan((box?.width ?? 0) * 0.9);

    // Pointing at a day reads it out; leaving the chart puts the hint back.
    const readout = page.getByTestId('home-status-trend-readout');
    await expect(readout).toContainText('Above the line');
    await page.mouse.move((box?.x ?? 0) + (box?.width ?? 0) / 2, (box?.y ?? 0) + (box?.height ?? 0) / 2);
    await expect(readout).toHaveText('Tue, Sep 22 · +6% · Fresh');
    await page.mouse.move(0, 0);
    await expect(readout).toContainText('Above the line');
  });

  test('too little history says so, with no band, figure or chart', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page, {
      status: { today: TODAY, form: null, trend: [], load_ratio: null, recovery_days: null },
    });
    await login(page);

    await expect(page.getByTestId('home-status-empty')).toContainText(
      'Not enough training history yet to read your form.',
    );
    await expect(page.getByTestId('home-status-reading')).toHaveCount(0);
    await expect(page.getByTestId('home-status-trend')).toHaveCount(0);
  });

  test('the rail logo leads back to Home from anywhere', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await login(page);

    await page.getByTestId('icon-rail').getByRole('button', { name: 'Groups', exact: true }).click();
    await expect(page).toHaveURL(/#chat$/);
    await expect(page.getByTestId('home-page')).toHaveCount(0);

    await page.getByTestId('rail-logo-home').click();
    await expect(page).toHaveURL(/#home$/);
    await expect(page.getByTestId('home-page')).toBeVisible();
  });

  // carnet#1473: "+" is a new conversation, not a topic in the one personal
  // thread rebound to another agent — so each "+" is a different page, and
  // the personal thread is still there, untouched, behind History.
  test('"+" → New chat opens a different conversation each time, holding only its welcome, and History leads back to the personal thread', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    const traffic = await mockPersonalThreadWithHistory(page);
    await login(page);

    await expect(page.getByText('How did the long run feel?')).toBeVisible();

    const newChat = async () => {
      await page.getByTestId('thread-header').getByRole('button', { name: 'New', exact: true }).click();
      await page
        .getByRole('menu', { name: 'Start a conversation' })
        .getByRole('menuitem', { name: 'New chat' })
        .click();
    };

    await newChat();
    await expect(page).toHaveURL(/#home\/chat\/conv-2$/);
    const rows = page.getByTestId('message-row');
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toContainText('Welcome to conv-2');
    await expect(page.getByText('How did the long run feel?')).toHaveCount(0);

    await newChat();
    await expect(page).toHaveURL(/#home\/chat\/conv-3$/);
    await expect(rows).toHaveCount(1);
    await expect(rows.first()).toContainText('Welcome to conv-3');

    // The personal thread was never touched: no topic, no rebind.
    expect(traffic.created).toHaveLength(2);
    expect(traffic.topics).toHaveLength(0);

    // And it is one tap back, behind History, as it was.
    await page.getByTestId('home-history-button').click();
    await page
      .getByRole('dialog', { name: 'History' })
      .locator('[data-testid="conversation-row"]', { hasText: 'Training' })
      .click();
    await expect(page).toHaveURL(/#home\/chat\/conv-personal$/);
    await expect(page.getByText('How did the long run feel?')).toBeVisible();
    await expect(page.getByText('Felt strong until 25 km.')).toBeVisible();
  });

  test('no plan offers a quiet "Build my plan" link, which drafts the request in Home\'s own conversation', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page, { plan: null });
    await mockConversationCreate(page);
    await login(page);

    const empty = page.getByTestId('home-plan-empty');
    await expect(empty).toContainText('No training plan yet');
    // Not everyone wants a plan, so the offer is an ink link beside a way to
    // set it aside, never the page's filled button (carnet#820).
    await expect(page.getByTestId('home-page').locator('.btn-primary')).toHaveCount(0);
    await expect(empty.getByTestId('home-plan-hide')).toBeVisible();
    // Without a plan the week still shows what was done (carnet#708).
    await expect(page.getByTestId('home-week-no-plan')).toBeVisible();

    await empty.getByRole('button', { name: 'Build my plan' }).click();
    await expect(page).toHaveURL(/#home\/chat\/conv-home-draft$/);
    await expect(page.getByPlaceholder('Message Dravr...').first()).toHaveValue(
      'Build me a training plan for my goal race.',
    );
  });

  test("a marathon's splits scroll inside their own frame, beside the map on a wide screen and capped on a narrow one, and the question field is on screen on arrival", async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockActivityView(page, { 'act-4': MARATHON_DETAIL });
    await login(page);

    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    const view = page.getByTestId('activity-view');
    const frame = view.getByTestId('activity-splits-scroll');
    await expect(frame.getByRole('row')).toHaveCount(43);
    const ask = view.getByTestId('activity-ask');
    await expect(ask).toBeVisible();

    /** Where the pieces sit, and how much of the splits their frame shows. */
    const measure = () =>
      page.evaluate(() => {
        const rect = (testId: string) => {
          const box = document.querySelector(`[data-testid="${testId}"]`)?.getBoundingClientRect();
          if (!box) throw new Error(`no ${testId} on the page`);
          return { top: box.top, bottom: box.bottom, left: box.left, right: box.right };
        };
        const scroller = document.querySelector('[data-testid="activity-scroll"]');
        const splits = document.querySelector('[data-testid="activity-splits-scroll"]');
        if (!scroller || !splits) throw new Error('the activity view is not on the page');
        return {
          ask: rect('activity-ask'),
          panel: rect('activity-details'),
          when: rect('activity-when'),
          chat: rect('activity-chat'),
          frameHeight: splits.clientHeight,
          frameContent: splits.scrollHeight,
          pageScrollTop: scroller.scrollTop,
          sideways: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          viewport: { width: window.innerWidth, height: window.innerHeight },
        };
      });

    // Wide: the panel is beside the map, not above the chat, and the field
    // is inside the viewport with the page still at its top.
    const wide = await measure();
    expect(wide.viewport.width).toBeGreaterThanOrEqual(1024);
    expect(wide.pageScrollTop).toBe(0);
    expect(wide.panel.left).toBeGreaterThanOrEqual(wide.when.right);
    expect(wide.panel.top).toBeLessThan(wide.chat.top);
    expect(wide.panel.bottom).toBeLessThanOrEqual(wide.viewport.height + 1);
    expect(wide.frameContent).toBeGreaterThan(wide.frameHeight);
    expect(wide.ask.top).toBeGreaterThanOrEqual(0);
    expect(wide.ask.bottom).toBeLessThanOrEqual(wide.viewport.height);
    expect(wide.sideways).toBeLessThanOrEqual(1);

    // The frame scrolls its own rows: the last split comes into view while
    // the page stays where it was and the header row stays on top.
    await frame.getByRole('row').last().scrollIntoViewIfNeeded();
    await expect(frame.getByRole('row').last()).toBeInViewport();
    await expect(frame.getByRole('columnheader').first()).toBeInViewport();
    expect((await measure()).pageScrollTop).toBe(0);

    // Narrow: one column again, the chat straight after the map and the
    // figures and capped splits under it, so the field is on screen on
    // arrival at tablet and at phone width alike.
    for (const size of [{ width: 800, height: 900 }, { width: 390, height: 844 }]) {
      await page.setViewportSize(size);
      await frame.evaluate((el) => {
        el.scrollTop = 0;
      });
      const narrow = await measure();
      expect(narrow.pageScrollTop).toBe(0);
      expect(narrow.chat.top).toBeGreaterThan(narrow.when.bottom);
      expect(narrow.panel.top).toBeGreaterThanOrEqual(narrow.chat.bottom);
      expect(narrow.ask.top).toBeGreaterThanOrEqual(0);
      expect(narrow.ask.bottom).toBeLessThanOrEqual(narrow.viewport.height);
      await expect(ask).toBeInViewport({ ratio: 1 });
      expect(narrow.frameHeight).toBeLessThanOrEqual(256);
      expect(narrow.frameContent).toBeGreaterThan(narrow.frameHeight);
      expect(narrow.sideways).toBeLessThanOrEqual(1);
    }
    // Nothing covers the field at phone width — the bottom bar included.
    await ask.getByRole('textbox').click({ trial: true });
  });

  test("on a short wide window the side panel starts under the header, scrolls as a whole, and keeps the figures and a few rows of each table", async ({ page }) => {
    const laps = Array.from({ length: 12 }, (_, index) => ({
      index: index + 1,
      distance_meters: 3500,
      elapsed_time_seconds: 1240 + index,
      moving_time_seconds: 1235 + index,
      elevation_gain_meters: 12,
      average_speed_mps: 2.83,
      average_heart_rate: 155,
      max_heart_rate: 168,
      average_power: null,
    }));
    await signInAthlete(page);
    await mockHome(page);
    await mockActivityView(page, { 'act-4': { ...MARATHON_DETAIL, laps } });
    await login(page);
    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    const view = page.getByTestId('activity-view');
    await expect(view.getByTestId('activity-laps-scroll').getByRole('row')).toHaveCount(13);

    for (const size of [{ width: 1280, height: 500 }, { width: 1024, height: 600 }]) {
      await page.setViewportSize(size);
      await view.getByTestId('activity-details').evaluate((el) => {
        el.scrollTop = 0;
      });
      // The resize lands a frame later than the call returns: measure once
      // the panel has taken the new height.
      await expect
        .poll(() => view.getByTestId('activity-details').evaluate((el) => el.getBoundingClientRect().bottom))
        .toBeLessThanOrEqual(size.height + 1);
      const short = await page.evaluate(() => {
        const node = (testId: string) => {
          const el = document.querySelector(`[data-testid="${testId}"]`);
          if (!el) throw new Error(`no ${testId} on the page`);
          return el;
        };
        const rect = (testId: string) => {
          const box = node(testId).getBoundingClientRect();
          return { top: box.top, bottom: box.bottom, left: box.left, right: box.right };
        };
        const panel = node('activity-details');
        return {
          headerBottom: node('activity-back').parentElement?.getBoundingClientRect().bottom ?? -1,
          panel: rect('activity-details'),
          panelHeight: panel.clientHeight,
          panelContent: panel.scrollHeight,
          figures: rect('activity-figures'),
          splits: rect('activity-splits'),
          laps: rect('activity-laps'),
          splitsFrame: node('activity-splits-scroll').clientHeight,
          lapsFrame: node('activity-laps-scroll').clientHeight,
          overflowDown: document.documentElement.scrollHeight - window.innerHeight,
          sideways: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          viewportHeight: window.innerHeight,
        };
      });
      // Pinned from the header's own bottom edge to the window's.
      expect(Math.abs(short.panel.top - short.headerBottom)).toBeLessThanOrEqual(1);
      expect(short.panel.bottom).toBeLessThanOrEqual(short.viewportHeight + 1);
      // The figures are whole and on screen; nothing sits on anything else.
      expect(short.figures.top).toBeGreaterThanOrEqual(short.panel.top);
      expect(short.figures.bottom).toBeLessThanOrEqual(short.viewportHeight);
      expect(short.splits.top).toBeGreaterThanOrEqual(short.figures.bottom);
      expect(short.laps.top).toBeGreaterThanOrEqual(short.splits.bottom);
      // Each table keeps about five rows, so the panel scrolls rather than
      // squeezing them to nothing or spilling out of the window.
      expect(short.splitsFrame).toBeGreaterThanOrEqual(150);
      expect(short.lapsFrame).toBeGreaterThanOrEqual(150);
      expect(short.panelContent).toBeGreaterThan(short.panelHeight);
      expect(short.overflowDown).toBeLessThanOrEqual(0);
      expect(short.sideways).toBeLessThanOrEqual(1);
      await view.getByTestId('activity-laps-scroll').getByRole('row').last().scrollIntoViewIfNeeded();
      await expect(view.getByTestId('activity-laps-scroll').getByRole('row').last()).toBeInViewport();
      expect(await view.getByTestId('activity-scroll').evaluate((el) => el.scrollTop)).toBe(0);
    }
  });

  test('an athlete on imperial units reads Home and the activity view in miles (carnet#835)', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockActivityView(page);
    // The athlete chose imperial in Settings.
    await page.route('**/api/me/units**', (route) =>
      route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ units: 'imperial' }),
      }),
    );
    await login(page);

    await expect(page.getByTestId('home-activity-row').first()).toContainText(' mi');
    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    const view = page.getByTestId('activity-view');
    await expect(view.getByTestId('activity-figure-distance')).toContainText('6.34 mi');
    await expect(view.getByTestId('activity-figure-average_speed')).toContainText('/mi');
  });

  test("tapping an activity opens its view: the map, its figures and splits, then a chat whose question goes out and is answered there", async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockConversationCreate(page);
    const sent = await mockActivityView(page);
    const created: string[] = [];
    page.on('request', (request) => {
      if (request.method() === 'POST' && /\/api\/chat\/conversations(\?.*)?$/.test(request.url())) {
        created.push(request.url());
      }
    });
    await login(page);

    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    await expect(page).toHaveURL(/#home\/activity\/strava\/act-4$/);
    const view = page.getByTestId('activity-view');
    await expect(view.getByTestId('activity-title')).toHaveText('Tempo Tuesday');
    await expect(view.getByRole('figure', { name: 'Map of the recorded route' })).toBeVisible();
    await expect(view.getByTestId('activity-figure-distance')).toContainText('10.20 km');
    await expect(view.getByTestId('activity-figure-duration')).toContainText('1h');
    await expect(view.getByTestId('activity-figure-average_speed')).toContainText('5:53 /km');
    await expect(view.getByTestId('activity-figure-average_heart_rate')).toContainText('158 bpm');
    await expect(view.getByTestId('activity-figure-calories')).toContainText('712 kcal');
    await expect(view.getByTestId('activity-figure-average_power')).toHaveCount(0);
    await expect(view.getByTestId('activity-splits').getByRole('row')).toHaveCount(3);
    await expect(view.getByTestId('activity-prompts').getByRole('button')).toHaveText([
      'Analyze this effort',
      'Compare with my recent ones',
      'Recovery advice',
      'What to adjust',
    ]);

    await view.getByTestId('activity-prompt-recovery').click();
    // The question and its reply land in the view's own chat, under the questions.
    const chat = view.getByTestId('embedded-chat');
    await expect(chat.getByText(RECOVERY_REPLY)).toBeVisible();
    await expect(chat.getByText(/^What recovery do you advise after my activity “Tempo Tuesday” from .+\?$/)).toBeVisible();
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatch(/^What recovery do you advise after my activity “Tempo Tuesday” from .+\?$/);
    await expect(page).toHaveURL(/#home\/activity\/strava\/act-4$/);

    // Back to Home and into the same activity again: its thread comes back
    // with it, and the next question goes to that thread, not a new one.
    await view.getByTestId('activity-back').click();
    await expect(page.getByTestId('home-page')).toBeVisible();
    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    await expect(page).toHaveURL(/#home\/activity\/strava\/act-4$/);
    const reopened = page.getByTestId('activity-view').getByTestId('embedded-chat');
    await expect(reopened.getByText(/^What recovery do you advise after my activity “Tempo Tuesday” from .+\?$/)).toBeVisible();
    await expect(reopened.getByText(RECOVERY_REPLY)).toBeVisible();
    await page.getByTestId('activity-prompt-adjust').click();
    await expect.poll(() => sent.length).toBe(2);
    expect(created).toHaveLength(1);
    // The thread is linked to the activity on the server, not only in this
    // page's memory: a fresh load of the app — nothing cached, as on another
    // device — opens the same thread, and a question goes to it.
    expect(sent.links['act-4']).toBe(CONVERSATION.id);
    await login(page);
    await page.getByTestId('home-activity-row').first().getByRole('button').click();
    const afterReload = page.getByTestId('activity-view').getByTestId('embedded-chat');
    await expect(afterReload.getByText(/^What recovery do you advise after my activity “Tempo Tuesday” from .+\?$/)).toBeVisible();
    await page.getByTestId('activity-prompt-analyze').click();
    await expect.poll(() => sent.length).toBe(3);
    expect(created).toHaveLength(1);

    await page.goBack();
    await expect(page).toHaveURL(/#home$/);
    await expect(page.getByTestId('home-page')).toBeVisible();
  });

  test('the latest card opens its view too, and a deep link to an activity the athlete does not hold says so', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockActivityView(page, { 'act-5': { ...TEMPO_DETAIL, activity: ACTIVITIES[0], splits: [] } });
    await login(page);

    await page.getByTestId('home-activity-latest').getByRole('button', { name: /Long ride/ }).click();
    await expect(page).toHaveURL(/#home\/activity\/strava\/act-5$/);
    await expect(page.getByTestId('activity-title')).toHaveText('Long ride');
    // A ride reads a speed, not a pace.
    await expect(page.getByTestId('activity-figure-average_speed')).toContainText('10.2 km/h');
    await expect(page.getByTestId('activity-splits')).toHaveCount(0);

    await page.goto('/#home/activity/strava/not-mine');
    await expect(page.getByTestId('activity-not-found')).toContainText("This activity isn't among your synced activities.");
    await page.getByTestId('activity-back').click();
    await expect(page).toHaveURL(/#home$/);
  });

  test("a .fit upload goes up as the file's own bytes and joins the list; its view deletes it behind a confirmation", async ({ page }) => {
    const uploadId = `${'a'.repeat(64)}-0`;
    const uploaded = activity(uploadId, {
      provider: 'upload',
      name: '',
      sport_type: 'ride',
      start_date: '2026-09-23T07:00:00Z',
      duration_seconds: 600,
      distance_meters: 4792,
      elevation_gain_meters: null,
      has_gps: false,
    });
    await signInAthlete(page);
    await mockHome(page);
    await mockActivityView(page, {
      'act-4': TEMPO_DETAIL,
      [uploadId]: { ...TEMPO_DETAIL, activity: uploaded, splits: [], calories: null },
    });
    // The server's side of the upload: the list holds the upload from the
    // moment it is stored until it is deleted. Registered after mockHome and
    // mockActivityView so these answers win.
    let held = false;
    let recentReads = 0;
    await page.route('**/api/me/activities/recent**', async (route) => {
      recentReads += 1;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          activities: held ? [uploaded, ...ACTIVITIES] : ACTIVITIES,
          as_of: '2026-09-24T08:15:00Z',
          sync_failure: null,
          stale: false,
        }),
      });
    });
    const posted: Array<{ contentType: string | undefined; bytes: number[] }> = [];
    await page.route('**/api/me/activities/upload', async (route, request) => {
      if (request.method() !== 'POST') {
        await route.fallback();
        return;
      }
      posted.push({
        contentType: request.headers()['content-type'],
        bytes: Array.from(request.postDataBuffer() ?? []),
      });
      held = true;
      await route.fulfill({
        status: 201,
        contentType: 'application/json',
        body: JSON.stringify({ activities: [uploaded], already_held: [] }),
      });
    });
    const deleted: string[] = [];
    await page.route(/\/api\/me\/activities\/upload\/[^/?]+$/, async (route, request) => {
      if (request.method() !== 'DELETE') {
        await route.fallback();
        return;
      }
      deleted.push(new URL(request.url()).pathname);
      held = false;
      await route.fulfill({ status: 204, body: '' });
    });
    await login(page);
    const section = page.getByTestId('home-activities');
    await expect(section.getByTestId('home-activity-row')).toHaveCount(ACTIVITIES.length - 1);
    const readsBeforeUpload = recentReads;

    // The bytes travel as the body itself, not as JSON or a form.
    await section.getByTestId('home-upload-action-input').setInputFiles({
      name: 'ride.fit',
      mimeType: 'application/octet-stream',
      buffer: Buffer.from([14, 16, 1, 2]),
    });
    await expect(section.getByTestId('home-upload-status')).toHaveText('Workout added to your activities.');
    expect(posted).toEqual([{ contentType: 'application/octet-stream', bytes: [14, 16, 1, 2] }]);
    // The list is read again and the upload now leads it.
    await expect.poll(() => recentReads).toBeGreaterThan(readsBeforeUpload);
    await expect(section.getByTestId('home-activity-row')).toHaveCount(ACTIVITIES.length);

    // A provider's activity offers no Delete; the upload's view does.
    await page.goto('/#home/activity/strava/act-4');
    await expect(page.getByTestId('activity-title')).toHaveText('Tempo Tuesday');
    await expect(page.getByTestId('activity-delete')).toHaveCount(0);
    await page.goto(`/#home/activity/upload/${uploadId}`);
    await expect(page.getByTestId('activity-figure-distance')).toContainText('4.79 km');
    await page.getByTestId('activity-delete').click();
    const dialog = page.getByRole('dialog');
    await expect(dialog.getByText('Delete this activity?')).toBeVisible();
    expect(deleted).toEqual([]);
    await dialog.getByRole('button', { name: 'Delete' }).click();

    await expect(page).toHaveURL(/#home$/);
    expect(deleted).toEqual([`/api/me/activities/upload/${uploadId}`]);
    await expect(page.getByTestId('home-activities').getByTestId('home-activity-row')).toHaveCount(
      ACTIVITIES.length - 1,
    );
  });

  test('a plan day opens to its steps, and its question drafts in chat', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockConversationCreate(page);
    await login(page);

    await page.getByTestId(`home-week-day-${TODAY}`).click();
    const detail = page.getByTestId('home-week-detail');
    // The steps wait under their count until asked for (carnet#1840).
    await expect(detail.getByText('Warm-up · 15 min · Z1')).toBeHidden();
    await detail.getByRole('button', { name: '2 steps' }).click();
    await expect(detail.getByText('Warm-up · 15 min · Z1')).toBeVisible();
    // The link's words are short; the question it drafts names the session.
    await detail.getByRole('button', { name: 'Why this session?' }).click();
    await expect(page.getByPlaceholder('Message Dravr...').first()).toHaveValue(
      /^Walk me through my session on .+: Tempo run$/,
    );
  });

  test("today's session offers a route, and the question drafts in chat naming the session", async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockConversationCreate(page);
    await login(page);

    const link = page.getByTestId('home-today-route-0');
    await expect(link).toHaveText('Find a route for this session');
    await link.click();
    await expect(page.getByPlaceholder('Message Dravr...').first()).toHaveValue(
      /^Suggest a route close to where I am for my session on .+: Tempo run$/,
    );
  });

  test('no provider connected asks for one and leads to the connections pane', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page, { connected: false, recent: [{ activities: [], as_of: null, stale: false }] });
    await login(page);

    const prompt = page.getByTestId('home-connect-provider');
    await expect(prompt).toContainText('Connect a fitness provider to see your recent activities here.');
    await prompt.getByRole('button', { name: 'Connect' }).click();
    await expect(page).toHaveURL(/#settings\/connections$/);
  });

  test('a connection to reconnect is named by the shell banner on every tab, and leads to the connections pane', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page, {
      providers: [
        provider('strava', 'Strava'),
        provider('garmin', 'Garmin', { needs_reauth: true }),
        // A disconnected provider is never named, whatever its flag says.
        provider('coros', 'COROS', { connected: false, needs_reauth: true }),
      ],
      recent: [{ activities: ACTIVITIES, as_of: '2026-09-22T06:00:00Z', stale: false }],
    });
    await mockConversationCreate(page);
    await login(page);

    const banner = page.getByTestId('provider-reconnect-banner');
    await expect(banner).toBeVisible();
    await expect(banner).toHaveAttribute('role', 'alert');
    await expect(banner).toContainText('Reconnect needed');
    await expect(banner).toContainText('Reconnect Garmin to see your new activities.');
    await expect(banner).not.toContainText('COROS');
    // It sits above the page, and the card below does not say it again.
    const bannerBox = await banner.boundingBox();
    const homeBox = await page.getByTestId('home-page').boundingBox();
    expect(bannerBox).not.toBeNull();
    expect(homeBox).not.toBeNull();
    expect(bannerBox?.y ?? Infinity).toBeLessThan(homeBox?.y ?? 0);
    await expect(page.getByTestId('home-activities')).not.toContainText('Reconnect');
    await expect(page.getByTestId('home-connect-provider')).toHaveCount(0);
    // What the cache holds stays on the page.
    await expect(page.getByTestId('home-activities')).toContainText('Last synced:');
    await expect(page.getByTestId('home-activity-row')).toHaveCount(4);

    // Another tab: the strip stays.
    await page.getByTestId('icon-rail').getByRole('button', { name: 'Groups', exact: true }).click();
    await expect(page).toHaveURL(/#chat$/);
    await expect(page.getByTestId('home-page')).toHaveCount(0);
    await expect(banner).toBeVisible();
    await expect(banner).toContainText('Reconnect Garmin to see your new activities.');

    await banner.getByRole('button', { name: 'Reconnect' }).click();
    await expect(page).toHaveURL(/#settings\/connections$/);
    // The connections pane still carries it until the connection is renewed.
    await expect(banner).toBeVisible();
  });

  test('the strips above the dashboard start right of the rail, so none of their text runs under it', async ({ page, context }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockConversationCreate(page);
    await login(page);
    await expect(page.getByTestId('home-activity-row')).toHaveCount(4);

    const railRight = async () => {
      const rail = await page.getByTestId('icon-rail').boundingBox();
      expect(rail).not.toBeNull();
      return (rail?.x ?? 0) + (rail?.width ?? 0);
    };
    const startsAfterRail = async (testId: string) => {
      const strip = await page.getByTestId(testId).boundingBox();
      expect(strip).not.toBeNull();
      expect(strip?.x ?? 0).toBeGreaterThanOrEqual(await railRight());
    };

    // Chromium offers an install the page defers; the banner answers it.
    await page.evaluate(() => window.dispatchEvent(new Event('beforeinstallprompt')));
    await expect(page.getByTestId('install-banner')).toBeVisible();
    await startsAfterRail('install-banner');

    await context.setOffline(true);
    await expect(page.getByTestId('offline-banner')).toBeVisible();
    await startsAfterRail('offline-banner');
    await context.setOffline(false);
  });

  test('a healthy connection raises no reconnect banner on any tab', async ({ page }) => {
    await signInAthlete(page);
    await mockHome(page);
    await mockConversationCreate(page);
    await login(page);

    await expect(page.getByTestId('home-activity-row')).toHaveCount(4);
    await expect(page.getByTestId('provider-reconnect-banner')).toHaveCount(0);
    await page.getByTestId('icon-rail').getByRole('button', { name: 'Groups', exact: true }).click();
    await expect(page).toHaveURL(/#chat$/);
    await expect(page.getByTestId('provider-reconnect-banner')).toHaveCount(0);
  });

  test('a stale cache is asked for again until an answer is fresh, each ask after its own delay', async ({ page }) => {
    await page.clock.install({ time: new Date('2026-09-24T10:00:00Z') });
    await signInAthlete(page);
    // The token provider's refresh lands within seconds; the session-read one
    // takes longer, and the cache stays stale until it has answered too.
    const fromToken = activity('act-6', { name: 'Lunch run', start_date: '2026-09-24T09:00:00Z' });
    const fromSession = activity('act-7', {
      name: 'Dawn ride',
      provider: 'garmin',
      sport_type: 'ride',
      start_date: '2026-09-24T09:30:00Z',
    });
    const calls = await mockHome(page, {
      recent: [
        { activities: ACTIVITIES, as_of: '2026-09-22T06:00:00Z', stale: true },
        { activities: [fromToken, ...ACTIVITIES.slice(0, 4)], as_of: '2026-09-22T06:00:00Z', stale: true },
        {
          activities: [fromSession, fromToken, ...ACTIVITIES.slice(0, 3)],
          as_of: '2026-09-24T10:00:40Z',
          stale: false,
        },
      ],
    });
    await login(page);

    const section = page.getByTestId('home-activities');
    const latest = page.getByTestId('home-activity-latest');
    // The list's top row says new activities are on their way, in words a
    // screen reader hears politely, above the rows the cache already holds.
    const fetching = section.getByTestId('home-activities-fetching');
    await expect(fetching).toBeVisible();
    await expect(fetching).toHaveText('Fetching your latest activities…');
    await expect(fetching).toHaveAttribute('role', 'status');
    await expect(fetching).toHaveAttribute('aria-live', 'polite');
    await expect(section.getByRole('listitem').first()).toContainText('Fetching your latest activities…');
    await expect(latest).toContainText('Long ride');
    expect(calls.recent).toBe(1);

    const [first, second, ...unused] = HOME_STALE_REFETCH_DELAYS_MS;

    // First follow-up: still stale, so the page keeps saying it is checking.
    await page.clock.fastForward(first);
    await expect(latest).toContainText('Lunch run');
    await expect(fetching).toBeVisible();
    expect(calls.recent).toBe(2);

    // Second follow-up, one wider delay on: the fresh answer ends the
    // schedule, and its rows take the fetching row's place.
    await page.clock.fastForward(second);
    await expect(latest).toContainText('Dawn ride');
    await expect(section).toContainText('Last synced:');
    await expect(fetching).toHaveCount(0);
    expect(calls.recent).toBe(3);

    // Never a poll: the delays the schedule had left ask for nothing more.
    for (const delay of unused) {
      await page.clock.fastForward(delay);
    }
    await expect(section).toContainText('Last synced:');
    expect(calls.recent).toBe(3);
  });

  test('a cache that stays stale is asked for once per delay, then the page says when it last synced', async ({ page }) => {
    await page.clock.install({ time: new Date('2026-09-24T10:00:00Z') });
    await signInAthlete(page);
    const delays = HOME_STALE_REFETCH_DELAYS_MS;
    // Every answer is stale. Each one names its latest row after its place in
    // the sequence, so the spec can see the page has taken an answer in
    // before it moves the clock to the next ask.
    const answers = Array.from({ length: delays.length + 1 }, (_, index) => ({
      activities: [{ ...ACTIVITIES[0], name: `Long ride, read ${index + 1}` }, ...ACTIVITIES.slice(1)],
      as_of: '2026-09-22T06:00:00Z',
      stale: true,
    }));
    const calls = await mockHome(page, { recent: answers });
    await login(page);

    const section = page.getByTestId('home-activities');
    const latest = page.getByTestId('home-activity-latest');
    const fetching = section.getByTestId('home-activities-fetching');
    await expect(latest).toContainText('Long ride, read 1');
    await expect(fetching).toBeVisible();

    for (const [index, delay] of delays.entries()) {
      // Halfway through its delay the ask has not gone out. The page's clock
      // also runs on its own between the jumps, so the spec stops well short
      // of the delay; the hook's own test pins it to the millisecond.
      await page.clock.fastForward(delay / 2);
      expect(calls.recent).toBe(index + 1);
      await expect(fetching).toBeVisible();
      // The athlete is still here: a pointer move keeps the idle watch from
      // holding the ask back.
      await page.mouse.move(40 + index, 40);
      await page.clock.fastForward(delay / 2);
      await expect(latest).toContainText(`Long ride, read ${index + 2}`);
      expect(calls.recent).toBe(index + 2);
    }

    // The schedule ended on a stale answer: the rows stay, with their sync time.
    await expect(section).toContainText('Last synced:');
    await expect(fetching).toHaveCount(0);
    await expect(page.getByTestId('home-activity-row')).toHaveCount(4);

    // Never a poll: however long the page stays open, nothing more is asked.
    await page.clock.fastForward(delays[delays.length - 1]);
    await expect(section).toContainText('Last synced:');
    expect(calls.recent).toBe(delays.length + 1);
  });

  // The server's contract after a failed sync: while the failing provider is
  // paused its answer is not stale and names the failure; the retry's own
  // answer is stale — the refresh it started is running — and still names
  // it; the schedule's first follow-up, one delay after the retry, brings the
  // fresh answer that clears it.
  test.describe('in UTC, so the sync time on the card is the one the answer carries', () => {
    test.use({ timezoneId: 'UTC' });

    test('a failed sync names its provider and last good sync once, and a retry clears it on the schedule', async ({ page }) => {
      await page.clock.install({ time: new Date('2026-09-24T12:10:00Z') });
      await signInAthlete(page);
      const failure = {
        provider: 'strava',
        provider_name: 'Strava',
        failed_at: '2026-09-24T12:04:00Z',
        last_synced_at: '2026-09-24T06:15:00Z',
      };
      const calls = await mockHome(page, {
        recent: [
          { activities: ACTIVITIES, as_of: '2026-09-24T08:15:00Z', sync_failure: failure, stale: false },
          { activities: ACTIVITIES, as_of: '2026-09-24T12:30:00Z', sync_failure: null, stale: false },
        ],
        retriedRecent: [{ activities: ACTIVITIES, as_of: '2026-09-24T08:15:00Z', sync_failure: failure, stale: true }],
      });
      await login(page);

      const section = page.getByTestId('home-activities');
      const failed = page.getByTestId('home-sync-failed');
      const fetching = section.getByTestId('home-activities-fetching');
      await expect(failed).toBeVisible();
      // The failure and the fetching row are never on the card together.
      await expect(fetching).toHaveCount(0);
      await expect(failed).toHaveAttribute('role', 'alert');
      await expect(failed).toContainText('Strava · Sync failed');
      await expect(failed).not.toContainText('Last synced');
      // One time on the card: Strava's own last good sync, not the newest sync of any provider.
      await expect(section.getByText(/Last synced:/)).toHaveCount(1);
      await expect(section.getByText(/Last synced:/)).toContainText('06:15');
      await expect(page.getByTestId('home-activity-row')).toHaveCount(4);
      expect(calls.recent).toBe(1);

      await failed.getByTestId('home-sync-retry').click();
      await expect.poll(() => calls.retriedRecent).toBe(1);
      await expect(fetching).toBeVisible();
      await expect(failed).toHaveCount(0);

      await page.mouse.move(40, 40);
      await page.clock.fastForward(HOME_STALE_REFETCH_DELAYS_MS[0]);
      await expect.poll(() => calls.recent).toBe(2);
      await expect(failed).toHaveCount(0);
      await expect(section).toContainText('Last synced:');
      await expect(fetching).toHaveCount(0);
    });
  });

  // The server keeps an `unavailable` answer for ten minutes: a plain re-ask
  // gets it again, and only the retry, which it reads past, can draw.
  test('a route the server could not read says so and draws the map once a retry reads past it', async ({ page }) => {
    await signInAthlete(page);
    const calls = await mockHome(page, {
      routes: [{ route: null, reason: 'unavailable' }],
      retriedRoutes: [{ route: ROUTE, reason: null }],
    });
    await login(page);

    const latest = page.getByTestId('home-activity-latest');
    const failed = latest.getByTestId('home-route-failed');
    await expect(failed).toContainText("The map couldn't be loaded.");
    await expect(latest).not.toContainText('Loading the map…');
    await expect(latest).not.toContainText('This activity recorded no GPS track.');

    await failed.getByRole('button', { name: 'Retry' }).click();
    await expect(page.getByRole('figure', { name: 'Map of the recorded route' })).toBeVisible();
    expect(calls.routes.filter((path) => path.endsWith('/act-5/route?retry=true'))).toHaveLength(1);
  });

  test('a retried route the provider still cannot serve keeps saying the map could not be loaded', async ({ page }) => {
    await signInAthlete(page);
    const calls = await mockHome(page, { routes: [{ route: null, reason: 'unavailable' }] });
    await login(page);

    const latest = page.getByTestId('home-activity-latest');
    const failed = latest.getByTestId('home-route-failed');
    await expect(failed).toBeVisible();
    await failed.getByRole('button', { name: 'Retry' }).click();
    await expect.poll(() => calls.routes.filter((path) => path.endsWith('?retry=true')).length).toBe(1);
    await expect(latest.getByTestId('home-route-failed')).toContainText("The map couldn't be loaded.");
    await expect(latest).not.toContainText('This activity recorded no GPS track.');
  });
});
