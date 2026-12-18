// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The mocked server the athlete's own Plan tab runs against — a stateful /api/me/plan that applies each write and answers the read after it
// ABOUTME: Dated from today (this week and next); adds, edits, restores, moves, proposals, the send review and the send behave as the routes do (carnet#1843)

import type { Page, Route } from '@playwright/test';
import type {
  AddedSession,
  HandDayRequest,
  OwnPlanChangeEvent,
  OwnPlanResponse,
  PendingSend,
  PendingSendEntry,
  PlanDay,
  PlanWeek,
  SendRequest,
  SessionBuild,
  SessionExpect,
  WorkoutPlan,
} from '@pierre/shared-types';
import { civilDayNumber } from '@pierre/ui-logic';
import { dayOffset } from '../src/test/coachRosterFixtures';
import { localToday } from './coach-home-mocks';
import { APP_SHELL_TIMEOUT_MS, PHYSIOLOGY_OFFERED, fulfillCalendar } from './test-helpers';

/** The athlete's own plan thread, the Plan tab's Dravr tab. */
export const OWN_PLAN_THREAD_ID = 'conv-own-plan';
const AGENT_ID = 'agent-dravr';
const DESTINATION = 'intervals_icu';

/** What a scenario starts from. Every date is an offset from this week's Monday. */
export interface OwnPlanScenario {
  /**
   * The day the server reads the plan on; this machine's today when absent.
   * The page dates every day from the read, so a spec that needs past days
   * this week (a Monday has none) names a later weekday here.
   */
  today?: string;
  /** A live fortnight, or no plan yet. */
  plan?: boolean;
  /** Whether the athlete has anchors (physiology rows) the ideas are written on. */
  anchors?: boolean;
  /** Past activities and history events: the athlete is not new. */
  history?: boolean;
  /** Dravr proposes a change on these Monday offsets, one group each (next week's dates are always ahead). */
  proposals?: number[][];
  /** Sessions the athlete edited before Dravr proposed, `[offset, position]`, still unsent. */
  ownEdits?: [number, number][];
  /** Sessions the athlete added, `[offset, position]`, still unsent. */
  ownAdds?: [number, number][];
  /** Where the send goes; `null` when no service of theirs takes workouts. */
  destination?: string | null;
  /** Dates (Monday offsets) the athlete changed on the provider since the last send. */
  editedOnProvider?: number[];
  /** Dates (Monday offsets) the provider refuses on the next send. */
  sendFailsOn?: number[];
}

/**
 * A fortnight with every state the page draws: Dravr's proposal next
 * Tuesday, an unsent edit next Friday that the provider also changed, an
 * unsent add next Saturday whose send fails, done, missed and off-plan days.
 * The design sweep and the accessibility spec both open it.
 */
export const OWN_PLAN_FORTNIGHT: OwnPlanScenario = {
  plan: true,
  history: true,
  proposals: [[8]],
  ownEdits: [[11, 0]],
  ownAdds: [[12, 0]],
  editedOnProvider: [11],
  sendFailsOn: [12],
};

/** What the page sent, for a spec to assert on. */
export interface OwnPlanTraffic {
  /** Every write to the plan, in order: adds, saves, restores, moves, proposals, sends. */
  writes: { method: string; path: string; body: unknown }[];
  sends: SendRequest[];
  reviews: number;
  threadOpens: number;
}

/** The Monday of the week `today` falls in. */
export function ownPlanMonday(today = localToday()): string {
  const weekday = new Date(civilDayNumber(today) * 86_400_000).getUTCDay();
  return dayOffset(today, -((weekday + 6) % 7));
}

/** The date `offset` days after this week's Monday. */
export function ownPlanDate(offset: number, today = localToday()): string {
  return dayOffset(ownPlanMonday(today), offset);
}

/** Today at `hours:minutes`, `daysAgo` days back, on this device's clock. */
function at(hours: number, minutes: number, daysAgo = 0): string {
  const now = new Date();
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo, hours, minutes).toISOString();
}

/** The family the server names a planned day's sport by: the mock's days are ride, run or swim, their own family. */
function familySportOf(sport: string): Pick<PlanDay, 'family_sport'> {
  return sport === 'ride' || sport === 'run' || sport === 'swim' ? { family_sport: sport } : {};
}

function session(date: string, sport: string, workout: string, minutes: number, intensity: string): PlanDay {
  return { date, position: 0, sport, workout, duration_min: minutes, intensity, rest: false, ...familySportOf(sport) };
}

/** The athlete's own fortnight: four sessions a week, ride and run. */
function fortnight(monday: string): PlanDay[] {
  const d = (offset: number) => dayOffset(monday, offset);
  return [
    session(d(0), 'ride', 'Endurance ride', 75, 'Z2'),
    session(d(2), 'run', 'Easy run with strides', 45, 'Z1–Z2'),
    session(d(4), 'ride', 'Sweet spot 3 × 12', 70, 'sweet spot'),
    session(d(6), 'ride', 'Long endurance ride', 150, 'Z2'),
    session(d(7), 'ride', 'Endurance ride', 75, 'Z2'),
    session(d(8), 'run', 'Tempo run 2 × 15', 55, 'tempo'),
    session(d(10), 'run', 'Easy run', 40, 'Z1–Z2'),
    session(d(11), 'ride', 'VO2max 5 × 4', 65, 'VO2max'),
    session(d(13), 'ride', 'Long ride with climbs', 180, 'Z2–Z3'),
  ];
}

/** What Dravr proposes instead on a date: an easier day. */
function proposedOn(date: string): PlanDay {
  return session(date, 'ride', 'Recovery spin', 45, 'Z1');
}

/** The workout families « Idées » offers, as `GET /api/me/plan/families` answers them. */
const FAMILY_CATALOGUE = {
  families: [
    {
      slug: 'endurance_steady',
      name: 'Endurance — steady',
      purpose: 'endurance',
      purpose_label: 'aerobic endurance',
      sports: ['ride', 'run'],
      default_preset: 'steady_60',
      presets: [{ key: 'steady_60', name: 'Steady 60 min', sports: ['ride', 'run'], params: {} }],
    },
    {
      slug: 'threshold_blocks',
      name: 'Threshold — long blocks',
      purpose: 'threshold',
      purpose_label: 'threshold',
      sports: ['ride', 'run'],
      default_preset: '3x10',
      presets: [{ key: '3x10', name: '3 × 10 min', sports: ['ride', 'run'], params: {} }],
    },
    {
      slug: 'vo2max_short',
      name: 'VO2max — short intervals',
      purpose: 'vo2max_short',
      purpose_label: 'short-interval VO2max work',
      sports: ['ride', 'run'],
      default_preset: '30_15',
      presets: [
        {
          key: '30_15',
          name: '30/15 (Rønnestad)',
          sports: ['ride', 'run'],
          params: {
            ride: { sets: { min: 2, max: 4, default: 3 }, reps: { min: 10, max: 13, default: 13 } },
            run: { sets: { min: 2, max: 3, default: 2 }, reps: { min: 10, max: 13, default: 13 } },
          },
        },
      ],
    },
  ],
};

type CatalogueFamily = (typeof FAMILY_CATALOGUE.families)[number];

function familyOf(slug: string): CatalogueFamily {
  return FAMILY_CATALOGUE.families.find((family) => family.slug === slug) ?? FAMILY_CATALOGUE.families[0];
}

const FAMILY_MINUTES: Record<string, number> = { endurance_steady: 60, threshold_blocks: 70, vo2max_short: 50 };

/** The kernel's measure of a build: a warm-up, the work, a cool-down, nothing outside the evidence. */
function preview(build: SessionBuild) {
  const family = familyOf(build.family);
  const minutes = FAMILY_MINUTES[family.slug] ?? 60;
  return {
    family: family.slug,
    preset: build.preset ?? family.default_preset,
    sport: build.sport,
    duration_min: minutes,
    steps: [
      { label: 'Warm-up', duration_seconds: 900, target_zone: 'easy' },
      { label: 'Work', duration_seconds: (minutes - 25) * 60, target_zone: family.purpose_label },
      { label: 'Cool-down', duration_seconds: 600, target_zone: 'easy' },
    ],
    derived: {
      sets: 1,
      reps: 1,
      work_seconds: (minutes - 25) * 60,
      rest_seconds: 0,
      on_time_minutes: minutes - 25,
      total_minutes: minutes,
      aerobic_max: 'FTP',
    },
    findings: [],
  };
}

/** The session a family build writes on a date. */
function builtDay(date: string, build: SessionBuild): PlanDay {
  const family = familyOf(build.family);
  const preset = family.presets.find((candidate) => candidate.key === (build.preset ?? family.default_preset)) ?? family.presets[0];
  return {
    date,
    position: 0,
    sport: build.sport,
    family_sport: build.sport,
    workout: `${family.name} — ${preset.name}`,
    duration_min: FAMILY_MINUTES[family.slug] ?? 60,
    intensity: family.purpose_label,
    rest: false,
    template_slug: family.slug,
    template_source: 'catalogue',
    template_preset: preset.key,
  };
}

/** The session a hand-written day writes on a date. */
function handDay(date: string, day: HandDayRequest): PlanDay {
  if (day.rest) return { date, position: 0, sport: 'rest', workout: 'Rest', intensity: '', rest: true };
  return {
    date,
    position: 0,
    sport: day.sport,
    ...familySportOf(day.sport),
    workout: day.workout,
    ...(day.duration_min === undefined ? {} : { duration_min: day.duration_min }),
    intensity: day.intensity,
    rest: false,
    steps: day.steps,
  };
}

/** The athlete's recent activities, sports spelled as the server spells them: what pairs with the past sessions, and one done outside the plan. */
function activities(monday: string, today: string) {
  // `family_sport` is not an activity field: fulfillCalendar lifts it onto the calendar entry, as the server sends it.
  const row = (id: string, date: string, sport: string, name: string, minutes: number, family: string | null = sport) => ({
    family_sport: family,
    id,
    provider: 'strava',
    name,
    sport_type: sport,
    start_date: `${date}T07:30:00Z`,
    duration_seconds: minutes * 60,
    distance_meters: null,
    elevation_gain_meters: null,
    has_gps: false,
  });
  const rows = [
    // Four weeks of habits: rides on Mondays and Saturdays, runs on Wednesdays.
    ...[1, 2, 3, 4].flatMap((weeksAgo) => [
      row(`ride-mon-${weeksAgo}`, dayOffset(monday, -7 * weeksAgo), 'ride', 'Morning ride', 80),
      row(`run-wed-${weeksAgo}`, dayOffset(monday, -7 * weeksAgo + 2), 'run', 'Easy run', 42),
      row(`ride-sat-${weeksAgo}`, dayOffset(monday, -7 * weeksAgo + 5), 'ride', 'Long ride', 140),
    ]),
    // This week: Monday's ride done as a virtual ride; Tuesday's swim was never planned.
    row('ride-this-mon', monday, 'virtual_ride', 'Zwift endurance', 82, 'ride'),
    row('swim-this-tue', dayOffset(monday, 1), 'swim', 'Pool swim', 40),
  ];
  return rows.filter((activity) => activity.start_date.slice(0, 10) < today);
}

/** The history the athlete arrives with: last week's send and an earlier save Dravr made on request. */
function pastHistory(monday: string): OwnPlanChangeEvent[] {
  return [
    { kind: 'send', source: 'athlete', dates: [dayOffset(monday, -7), dayOffset(monday, -5)], created_at: at(19, 4, 6) },
    { kind: 'agent_save', source: 'agent', dates: [dayOffset(monday, -5)], created_at: at(8, 15, 8) },
  ];
}

/** A session as it stands once sent or moved: no « Ajoutée » or « Modifiée » mark. */
function unmarked(day: PlanDay): PlanDay {
  const clean = { ...day };
  delete clean.added;
  delete clean.edited;
  return clean;
}

const json = (body: unknown, status = 200) => ({ status, contentType: 'application/json', body: JSON.stringify(body) });

const refusal = (status: number, reason: string, message: string) =>
  json({ error: status === 409 ? 'conflict' : 'unprocessable', message, details: { reason } }, status);

/**
 * Mock every `/api/me/plan*` route, the plan thread's messages, the calendar
 * read and the anchors from a scenario. The state is kept between calls: a
 * write changes what the next read answers, as the server's overlay does.
 * Register after `setupDashboardMocks`, so these routes win.
 */
export async function mockOwnPlan(page: Page, scenario: OwnPlanScenario = {}): Promise<OwnPlanTraffic> {
  const today = scenario.today ?? localToday();
  const monday = ownPlanMonday(today);
  const destination = scenario.destination === undefined ? DESTINATION : scenario.destination;
  const traffic: OwnPlanTraffic = { writes: [], sends: [], reviews: 0, threadOpens: 0 };

  // ---- the state the routes share ----
  const live = new Map<string, PlanDay[]>();
  let hasPlan = scenario.plan === true;
  if (hasPlan) {
    for (const day of fortnight(monday)) live.set(day.date, [...(live.get(day.date) ?? []), day]);
  }
  /** What each edited or added session was before the athlete changed it (`null` for an added one). */
  const originals = new Map<PlanDay, PlanDay | null>();
  const changedDates = new Set<string>();
  for (const [offset, position] of scenario.ownEdits ?? []) {
    const date = dayOffset(monday, offset);
    const entries = live.get(date) ?? [];
    const before = entries[position];
    if (before === undefined) continue;
    const after: PlanDay = { ...before, workout: `${before.workout}, shortened`, duration_min: (before.duration_min ?? 60) - 15, edited: { workout: before.workout, rest: before.rest } };
    entries[position] = after;
    originals.set(after, before);
    changedDates.add(date);
  }
  for (const [offset] of scenario.ownAdds ?? []) {
    const date = dayOffset(monday, offset);
    const added: PlanDay = { ...session(date, 'run', 'Hill sprints 8 × 10 s', 40, 'sprints'), added: true };
    live.set(date, [...(live.get(date) ?? []), added]);
    originals.set(added, null);
    changedDates.add(date);
  }
  let proposals: string[][] = (scenario.proposals ?? []).map((group) => group.map((offset) => dayOffset(monday, offset)));
  const editedOnProvider = new Set((scenario.editedOnProvider ?? []).map((offset) => dayOffset(monday, offset)));
  const failsOn = new Set((scenario.sendFailsOn ?? []).map((offset) => dayOffset(monday, offset)));
  const events: OwnPlanChangeEvent[] = scenario.history === true ? pastHistory(monday) : [];

  const record = (kind: OwnPlanChangeEvent['kind'], dates: string[], source: OwnPlanChangeEvent['source'] = 'athlete') => {
    events.unshift({ kind, source, dates, created_at: new Date().toISOString() });
  };

  /** The days of a date, positions numbered as the read names them. */
  const numbered = (date: string, entries: PlanDay[]): PlanDay[] =>
    entries.map((entry, position) => ({ ...entry, date, position }));

  const weeksOf = (days: Map<string, PlanDay[]>): PlanWeek[] =>
    [0, 7].map((start) => ({
      week_start: dayOffset(monday, start),
      focus: 'Base building',
      current: start === 0,
      days: [0, 1, 2, 3, 4, 5, 6].flatMap((offset) => {
        const date = dayOffset(monday, start + offset);
        return numbered(date, days.get(date) ?? []);
      }),
    }));

  const planOf = (days: Map<string, PlanDay[]>): WorkoutPlan => ({
    goal_race: null,
    phases: [],
    weeks: weeksOf(days),
    weeks_deferred: 0,
  });

  const proposedDates = () => proposals.flat().sort();

  const draft = (): WorkoutPlan | null => {
    if (proposals.length === 0) return null;
    const days = new Map(live);
    for (const date of proposedDates()) days.set(date, [proposedOn(date)]);
    return planOf(days);
  };

  const calendarEntry = (day: PlanDay) => ({
    external_id: `dravr-${day.date}-${day.position ?? 0}`,
    kind: 'workout' as const,
    date: day.date,
    sport: day.sport,
    name: day.workout,
    duration_seconds: (day.duration_min ?? 0) * 60,
    notes: '',
    steps: [],
  });

  const pendingEntries = (): PendingSendEntry[] =>
    [...changedDates].sort().flatMap((date): PendingSendEntry[] => {
      const entries = numbered(date, live.get(date) ?? []);
      const anyAdded = entries.some((entry) => entry.added === true);
      const edited = editedOnProvider.has(date);
      const base = { date, kind: 'session' as const, destination: destination ?? DESTINATION, ...(edited ? { edited_on_provider: true } : {}) };
      if (entries.length === 0) return [{ ...base, change: 'withdraw' as const, before: null, after: null }];
      return entries.map((entry) => ({
        ...base,
        change: anyAdded && entry.added === true ? ('create' as const) : ('update' as const),
        before: entry.added === true ? null : calendarEntry({ ...entry, workout: entry.edited?.workout ?? entry.workout }),
        after: calendarEntry(entry),
      }));
    });

  const pendingSend = (): PendingSend =>
    destination === null
      ? { send_available: false, reason: 'no_provider', destination: null, entries: [] }
      : { send_available: true, reason: null, destination, entries: pendingEntries() };

  const read = (): OwnPlanResponse => ({
    today,
    live: hasPlan ? planOf(live) : null,
    draft: draft(),
    proposed_dates: proposedDates(),
    proposals,
    pending_send: pendingSend(),
  });

  /** The session `position` of `date`, if the calendar's `expect` still names it. */
  const sessionAt = (date: string, position: number, expect: SessionExpect | undefined): PlanDay | null => {
    const entry = live.get(date)?.[position];
    if (entry === undefined || expect === undefined) return null;
    return entry.workout === expect.workout && entry.sport === expect.sport ? entry : null;
  };

  const replace = (date: string, position: number, next: PlanDay) => {
    const entries = [...(live.get(date) ?? [])];
    const before = entries[position];
    const original = originals.has(before) ? originals.get(before) ?? null : before;
    const marked: PlanDay =
      original === null
        ? { ...next, added: true }
        : { ...next, edited: { workout: original.workout, rest: original.rest } };
    entries[position] = marked;
    live.set(date, entries);
    originals.delete(before);
    originals.set(marked, original);
    changedDates.add(date);
  };

  // ---- the routes ----
  await page.route('**/api/me/plan**', async (route: Route) => {
    const request = route.request();
    const method = request.method();
    const path = new URL(request.url()).pathname;
    const body = request.postData() === null ? undefined : (request.postDataJSON() as unknown);
    // Reads, previews, the review and the thread write nothing; the rest are the plan's writes.
    const writesNothing = ['/api/me/plan/session-preview', '/api/me/plan/send/review', '/api/me/plan/thread'];
    if (method !== 'GET' && !writesNothing.includes(path)) traffic.writes.push({ method, path, body });

    if (method === 'GET' && path === '/api/me/plan') return route.fulfill(json(read()));
    if (method === 'GET' && path === '/api/me/plan/families') return route.fulfill(json(FAMILY_CATALOGUE));
    if (method === 'GET' && path === '/api/me/plan/history') return route.fulfill(json({ events }));
    if (method === 'POST' && path === '/api/me/plan/session-preview') {
      return route.fulfill(json(preview(body as SessionBuild)));
    }
    if (method === 'POST' && path === '/api/me/plan/thread') {
      traffic.threadOpens += 1;
      return route.fulfill(
        json({
          conversation: {
            id: OWN_PLAN_THREAD_ID,
            title: 'My plan',
            agent_id: AGENT_ID,
            group_id: null,
            plan_thread: true,
            message_count: 0,
            total_tokens: 0,
            created_at: at(8, 0, 9),
            updated_at: at(8, 0, 9),
          },
          opened: false,
        }),
      );
    }
    if (method === 'POST' && path === '/api/me/plan/send/review') {
      traffic.reviews += 1;
      const pending = pendingSend();
      const edited = [...new Set(pending.entries.filter((entry) => entry.edited_on_provider === true).map((entry) => entry.date))];
      const dates = new Set(pending.entries.map((entry) => entry.date));
      return route.fulfill(json({ pending_send: pending, edited_on_provider: edited, count: dates.size - edited.length }));
    }
    if (method === 'POST' && path === '/api/me/plan/send') {
      const sent = (body ?? {}) as SendRequest;
      traffic.sends.push(sent);
      const replaced = new Set(sent.replace_edited ?? []);
      const dates = [...changedDates].sort();
      const skipped = dates.filter((date) => editedOnProvider.has(date) && !replaced.has(date));
      const failed = dates.filter((date) => failsOn.has(date) && !skipped.includes(date));
      const delivered = dates.filter((date) => !skipped.includes(date) && !failed.includes(date));
      for (const date of delivered) {
        changedDates.delete(date);
        editedOnProvider.delete(date);
        live.set(
          date,
          (live.get(date) ?? []).map((entry) => {
            originals.delete(entry);
            return unmarked(entry);
          }),
        );
      }
      // A failed date goes on the next try: the provider answered this once.
      for (const date of failed) failsOn.delete(date);
      if (delivered.length > 0) record('send', delivered);
      return route.fulfill(
        json({
          report: { created: 0, updated: delivered.length, removed: 0 },
          skipped: skipped.map((date) => ({ date, reason: 'edited_on_provider' })),
          failed: failed.map((date) => ({ date, reason: 'provider_unreachable' })),
          pending_send: pendingSend(),
        }),
      );
    }

    const proposal = /^\/api\/me\/plan\/proposals\/dates\/([\d-]+)\/(accept|refuse)$/.exec(path);
    if (method === 'POST' && proposal !== null) {
      const [, date, verb] = proposal;
      const group = proposals.find((candidate) => candidate.includes(date));
      if (group === undefined) return route.fulfill(refusal(404, 'no_proposal', 'Nothing is proposed on that date.'));
      proposals = proposals.filter((candidate) => candidate !== group);
      if (verb === 'accept') {
        for (const proposed of group) {
          live.set(proposed, [proposedOn(proposed)]);
          changedDates.add(proposed);
        }
        record('proposal_accept', group);
      } else {
        // Refusing puts the live entries back: an unsent edit of the athlete's stays as it was.
        record('date_revert', group);
      }
      return route.fulfill(json(read()));
    }

    const add = /^\/api\/me\/plan\/days\/([\d-]+)\/sessions$/.exec(path);
    if (method === 'POST' && add !== null) {
      const date = add[1];
      const added = body as AddedSession;
      const day = 'build' in added ? builtDay(date, added.build) : handDay(date, added.day);
      const marked: PlanDay = { ...day, added: true };
      hasPlan = true;
      live.set(date, [...(live.get(date) ?? []), marked]);
      originals.set(marked, null);
      changedDates.add(date);
      record('day_add', [date]);
      return route.fulfill(json(read()));
    }

    const day = /^\/api\/me\/plan\/days\/([\d-]+)\/(\d+)(?:\/(session|restore|remove|move|call))?$/.exec(path);
    if (day !== null) {
      const [, date, rawPosition, action] = day;
      const position = Number(rawPosition);
      const { expect } = (body ?? {}) as { expect?: SessionExpect };
      const current = sessionAt(date, position, expect);
      if (current === null) {
        return route.fulfill(refusal(409, 'session_moved', `Session ${position + 1} on ${date} is no longer the one shown.`));
      }
      if (method === 'PUT' && action === undefined) {
        replace(date, position, builtDay(date, (body as { build: SessionBuild }).build));
        record('day_edit', [date]);
      } else if (method === 'PUT' && action === 'session') {
        replace(date, position, handDay(date, (body as { day: HandDayRequest }).day));
        record('day_edit', [date]);
      } else if (method === 'POST' && action === 'restore') {
        const original = originals.get(current);
        if (original === undefined) return route.fulfill(refusal(422, 'nothing_to_restore', 'Nothing to put back.'));
        const entries = [...(live.get(date) ?? [])];
        if (original === null) entries.splice(position, 1);
        else entries[position] = original;
        originals.delete(current);
        live.set(date, entries);
        if (!entries.some((entry) => originals.has(entry))) changedDates.delete(date);
        record('day_restore', [date]);
      } else if (method === 'POST' && action === 'remove') {
        const entries = (live.get(date) ?? []).filter((_, index) => index !== position);
        live.set(date, entries);
        originals.delete(current);
        changedDates.add(date);
        record('day_remove', [date]);
      } else if (method === 'POST' && action === 'move') {
        const { to_date: toDate } = body as { to_date: string };
        if (toDate === date) return route.fulfill(refusal(422, 'same_date', 'The session is already on that date.'));
        if (toDate < today) return route.fulfill(refusal(422, 'past_date', 'That day has passed.'));
        live.set(date, (live.get(date) ?? []).filter((_, index) => index !== position));
        // A moved session carries no mark: the move copies it, as the server does.
        originals.delete(current);
        live.set(toDate, [...(live.get(toDate) ?? []), { ...unmarked(current), date: toDate }]);
        changedDates.add(date);
        changedDates.add(toDate);
        record('day_move', [date, toDate]);
      } else if (method === 'PUT' && action === 'call') {
        const { on } = body as { on: boolean };
        const entries = [...(live.get(date) ?? [])];
        const called: PlanDay = { ...current, coach_call: on };
        entries[position] = called;
        if (originals.has(current)) {
          originals.set(called, originals.get(current) ?? null);
          originals.delete(current);
        }
        live.set(date, entries);
        record('coach_call', [date]);
      }
      return route.fulfill(json(read()));
    }

    return route.fulfill(json({ error: 'not_found', message: `No mock for ${method} ${path}` }, 404));
  });

  // The plan thread's messages: Dravr's opening line, nothing asked yet.
  await page.route(`**/api/chat/conversations/${OWN_PLAN_THREAD_ID}/messages**`, (route) =>
    route.fulfill(
      json({
        messages: [
          {
            id: 'msg-own-plan-1',
            role: 'assistant',
            content: 'This is where we work on your plan. Ask me to change a week, or to build one.',
            created_at: at(8, 0, 9),
          },
        ],
      }),
    ),
  );

  // The calendar the page pairs done and planned sessions on, and reads habits from.
  await page.route('**/api/me/calendar**', (route) =>
    fulfillCalendar(route, {
      today,
      plan: hasPlan ? planOf(live) : null,
      activities: scenario.history === true ? activities(monday, today) : [],
    }),
  );

  if (scenario.anchors === false) {
    await page.route('**/api/me/physiology**', (route) =>
      route.fulfill(json({ sports: [], offered: PHYSIOLOGY_OFFERED })),
    );
  }

  return traffic;
}

/**
 * Open the Plan tab through its route, as a link or the rail does, without
 * reloading the app. Waits for the athlete shell first: the sign-in screen
 * has a `main` too, so a sign-in still landing would take the hash.
 */
export async function openPlanTab(page: Page): Promise<void> {
  await page.getByTestId('icon-rail').waitFor({ state: 'attached', timeout: APP_SHELL_TIMEOUT_MS });
  await page.evaluate(() => {
    window.location.hash = '#plan';
  });
}
