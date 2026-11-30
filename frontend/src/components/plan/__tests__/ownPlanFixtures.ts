// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Wire-shaped answers for the Plan tab's page, calendar, drag and send-review suites — the own plan read, the calendar read, the send review and its answer
// ABOUTME: One athlete's fortnight from Thursday 26 November 2026: done, missed and off-plan days, an edit, an add, a proposal and a moved session's pair

import type {
  CalendarResponse,
  HomeActivity,
  OwnPlanResponse,
  PendingSend,
  PendingSendEntry,
  PlanDay,
  PhysiologyResponse,
  SendResponse,
  SendReviewResponse,
  WorkoutPlan,
} from '@pierre/shared-types';

/** The athlete's today in every fixture: a Thursday. */
export const TODAY = '2026-11-26';

export function day(date: string, workout: string, extra: Partial<PlanDay> = {}): PlanDay {
  return { date, sport: 'ride', workout, duration_min: 60, intensity: 'Z2', rest: false, ...extra };
}

/** Five sessions on one date: the most a date holds, so it offers no « + Séance ». */
const FULL_DATE = [0, 1, 2, 3, 4].map((position) => day('2026-12-02', `Block ${position + 1}`, { position }));

/**
 * The live fortnight: a done ride Monday, a missed run Tuesday, nothing
 * planned Wednesday (a swim done outside the plan), today's ride edited, an
 * added run Friday, the long ride Saturday, threshold intervals the next
 * Tuesday and a full Wednesday.
 */
function liveWeeks(): WorkoutPlan['weeks'] {
  return [
    {
      week_start: '2026-11-23',
      focus: 'Base',
      current: true,
      days: [
        day('2026-11-23', 'Endurance ride'),
        day('2026-11-24', 'Easy run', { sport: 'run', duration_min: 45 }),
        day('2026-11-26', 'Tempo ride', { duration_min: 75, edited: { workout: 'Endurance ride', rest: false } }),
        day('2026-11-27', 'Hill repeats', { sport: 'run', duration_min: 50, added: true }),
        day('2026-11-28', 'Long ride', { duration_min: 180 }),
        day('2026-11-29', 'Recovery spin', { duration_min: 40 }),
      ],
    },
    {
      week_start: '2026-11-30',
      focus: 'Build',
      current: false,
      days: [day('2026-12-01', 'Threshold intervals', { sport: 'run', duration_min: 60 }), ...FULL_DATE],
    },
  ];
}

function plan(weeks: WorkoutPlan['weeks'], goal: boolean): WorkoutPlan {
  return {
    goal_race: goal ? { name: 'Gravel Traka', date: '2027-04-30', discipline: 'gravel', priority: 'A' } : null,
    phases: goal
      ? [
          { kind: 'base', start: '2026-11-16', end: '2026-12-14', weeks: 4, purpose: '', intent: '', current: true },
          { kind: 'build', start: '2026-12-14', end: '2027-02-22', weeks: 10, purpose: '', intent: '', current: false },
        ]
      : [],
    weeks,
    weeks_deferred: 0,
  } as WorkoutPlan;
}

/** The agent's overlay: Saturday's long ride shortened, Tuesday's intervals moved to Thursday. */
function draftWeeks(): WorkoutPlan['weeks'] {
  const [one, two] = liveWeeks();
  return [
    {
      ...one,
      days: one.days.map((entry) => (entry.date === '2026-11-28' ? { ...entry, duration_min: 150 } : entry)),
    },
    {
      ...two,
      days: [
        ...two.days.filter((entry) => entry.date !== '2026-12-01'),
        day('2026-12-03', 'Threshold intervals', { sport: 'run', duration_min: 60 }),
      ],
    },
  ];
}

function entry(date: string, name: string, change: PendingSendEntry['change'] = 'update'): PendingSendEntry {
  const written = {
    external_id: `dravr-${date}-0`,
    kind: 'workout' as const,
    date,
    sport: 'ride',
    name,
    duration_seconds: 3600,
    notes: '',
    steps: [],
  };
  return {
    date,
    kind: 'session',
    change,
    before: change === 'create' ? null : { ...written, name: `${name} (before)` },
    after: change === 'withdraw' ? null : written,
    destination: 'intervals_icu',
  };
}

/** Two dates waiting for Intervals.icu: today's edited ride and Friday's added run. */
export function pendingSend(overrides: Partial<PendingSend> = {}): PendingSend {
  return {
    send_available: true,
    reason: null,
    destination: 'intervals_icu',
    entries: [entry('2026-11-26', 'Tempo ride'), entry('2026-11-27', 'Hill repeats', 'create')],
    ...overrides,
  };
}

/** The own plan read, with the agent's proposals over it. */
export function ownPlan(overrides: Partial<OwnPlanResponse> = {}, goal = true): OwnPlanResponse {
  return {
    today: TODAY,
    live: plan(liveWeeks(), goal),
    draft: plan(draftWeeks(), goal),
    proposed_dates: ['2026-11-28', '2026-12-01', '2026-12-03'],
    proposals: [['2026-11-28'], ['2026-12-01', '2026-12-03']],
    pending_send: pendingSend(),
    ...overrides,
  };
}

/** The read with no plan at all and nothing to send. */
export function emptyPlan(): OwnPlanResponse {
  return {
    today: TODAY,
    live: null,
    draft: null,
    proposed_dates: [],
    proposals: [],
    pending_send: pendingSend({ entries: [] }),
  };
}

export function activity(id: string, sport: string, name: string, seconds: number): HomeActivity {
  return {
    id,
    provider: 'strava',
    name,
    sport_type: sport,
    start_date: '2026-11-23T07:00:00Z',
    duration_seconds: seconds,
    distance_meters: null,
    elevation_gain_meters: null,
    has_gps: false,
    summary_polyline: null,
    attribution: null,
  } as HomeActivity;
}

/** The calendar read over the four weeks before this one and the fortnight: Monday's ride, Wednesday's swim. */
export function calendarRead(withActivities = true): CalendarResponse {
  return {
    today: TODAY,
    from: '2026-10-26',
    to: '2026-12-06',
    history_start: '2026-01-01',
    activities: withActivities
      ? [
          { date: '2026-11-23', family_sport: 'ride', activity: activity('a1', 'ride', 'Morning ride', 3720) },
          { date: '2026-11-25', family_sport: 'swim', activity: activity('a2', 'swim', 'Pool session', 1800) },
        ]
      : [],
    plan_weeks: null,
  } as CalendarResponse;
}

export function physiology(withAnchors: boolean): PhysiologyResponse {
  return {
    sports: withAnchors
      ? [
          {
            sport: 'ride',
            anchors: [
              {
                anchor: 'ftp',
                unit: 'watts',
                value: 250,
                low: null,
                high: null,
                origin: 'athlete',
                as_of: null,
                method: null,
                confidence: 'high',
                value_text: '250 W',
                range_text: null,
                source_text: 'your own value',
              },
            ],
          },
        ]
      : [],
    offered: [],
  } as PhysiologyResponse;
}

/** The review of `ownPlan().pending_send`: Friday's run was edited on Intervals.icu, so N counts today only. */
export function sendReview(): SendReviewResponse {
  const pending = pendingSend();
  return {
    pending_send: {
      ...pending,
      entries: pending.entries.map((item) =>
        item.date === '2026-11-27' ? { ...item, edited_on_provider: true } : { ...item, edited_on_provider: false },
      ),
    },
    edited_on_provider: ['2026-11-27'],
    count: 1,
  };
}

export function sendAnswer(overrides: Partial<SendResponse> = {}): SendResponse {
  return {
    report: { created: 0, updated: 1, removed: 0 },
    skipped: [{ date: '2026-11-27', reason: 'edited_on_provider' }],
    failed: [],
    pending_send: pendingSend({ entries: [] }),
    ...overrides,
  };
}

/** An axios-shaped refusal, as the api client rethrows it. */
export function refusal(status: number, reason: string, details: Record<string, unknown> = {}): Error {
  return Object.assign(new Error(reason), {
    isAxiosError: true,
    response: { status, data: { error: reason, details: { reason, ...details } } },
  });
}
