// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Fixtures the Plan panel's tests share — an athlete's own plan read, four weeks of workouts, the family catalogue, a preview
// ABOUTME: Today is Wednesday 2026-11-25; the athlete rides on Tuesdays and runs on Thursdays, and the agent proposes Saturday and a moved pair (carnet#1843)

import type {
  CalendarActivity,
  CalendarResponse,
  FamilyCatalogueResponse,
  OwnPlanResponse,
  PhysiologyResponse,
  PlanDay,
  SessionPreview,
  SessionPreviewRequest,
  WorkoutPlan,
} from '@pierre/shared-types';
import { habitsFrom, ownPlanCalendarWeeks, type AthleteHabits, type OwnCalendarWeek } from '@pierre/ui-logic';

export const TODAY = '2026-11-25';

const EASY_RUN: PlanDay = { date: '2026-11-23', position: 0, sport: 'run', workout: 'Easy run', duration_min: 45, intensity: 'easy', rest: false };
const LONG_RIDE: PlanDay = { date: '2026-11-27', position: 0, sport: 'ride', workout: 'Long ride', duration_min: 90, intensity: 'Z2', rest: false };
const REST_SATURDAY: PlanDay = { date: '2026-11-28', position: 0, sport: 'rest', workout: 'Rest', intensity: '', rest: true };
const TEMPO_WEDNESDAY: PlanDay = { date: '2026-12-02', position: 0, sport: 'run', workout: 'Tempo run', duration_min: 50, intensity: 'tempo', rest: false };

function plan(days: PlanDay[]): WorkoutPlan {
  return {
    goal_race: null,
    phases: [],
    weeks: [
      { week_start: '2026-11-23', focus: 'Base', current: true, days: days.filter((day) => day.date < '2026-11-30') },
      { week_start: '2026-11-30', focus: 'Base', current: false, days: days.filter((day) => day.date >= '2026-11-30') },
    ],
    weeks_deferred: 0,
  };
}

/** The live plan, and the agent's unasked overlay: Saturday's rest becomes a tempo run, and next Wednesday's tempo moves to Friday. */
export function ownRead(overrides: Partial<OwnPlanResponse> = {}): OwnPlanResponse {
  return {
    today: TODAY,
    live: plan([EASY_RUN, LONG_RIDE, REST_SATURDAY, TEMPO_WEDNESDAY]),
    draft: plan([
      EASY_RUN,
      LONG_RIDE,
      { ...REST_SATURDAY, sport: 'run', workout: 'Tempo 3×10', duration_min: 60, intensity: 'tempo', rest: false },
      { ...TEMPO_WEDNESDAY, date: '2026-12-04' },
    ]),
    proposed_dates: ['2026-11-28', '2026-12-02', '2026-12-04'],
    proposals: [['2026-11-28'], ['2026-12-02', '2026-12-04']],
    pending_send: { send_available: true, reason: null, destination: 'intervals_icu', entries: [] },
    ...overrides,
  };
}

function workout(date: string, sport: 'ride' | 'run'): CalendarActivity {
  return {
    date,
    family_sport: sport,
    activity: {
      id: `${sport}-${date}`,
      provider: 'strava',
      name: `${sport} on ${date}`,
      sport_type: sport,
      start_date: `${date}T07:00:00Z`,
      duration_seconds: 3600,
      distance_meters: null,
    },
  } as CalendarActivity;
}

/** Four weeks of Tuesday rides and Thursday runs before this one, and Monday's easy run done. */
export function calendarRead(): CalendarResponse {
  const tuesdays = ['2026-10-27', '2026-11-03', '2026-11-10', '2026-11-17'];
  const thursdays = ['2026-10-29', '2026-11-05', '2026-11-12', '2026-11-19'];
  return {
    today: TODAY,
    from: '2026-10-26',
    to: '2026-12-06',
    history_start: '2026-10-01',
    activities: [
      ...tuesdays.map((date) => workout(date, 'ride')),
      ...thursdays.map((date) => workout(date, 'run')),
      workout('2026-11-23', 'run'),
    ],
    plan_weeks: null,
  } as CalendarResponse;
}

export function fortnight(read: OwnPlanResponse = ownRead()): { weeks: OwnCalendarWeek[]; habits: AthleteHabits } {
  const calendar = calendarRead();
  return { weeks: ownPlanCalendarWeeks(read, calendar), habits: habitsFrom(calendar, read.today) };
}

/** Three families: two purposes the reader reads, and one the catalogue names no purpose for. */
export const CATALOGUE: FamilyCatalogueResponse = {
  families: [
    {
      slug: 'vo2max-short',
      name: 'Short VO2max intervals',
      purpose: 'vo2max_short',
      purpose_label: 'VO2max, short intervals',
      sports: ['ride', 'run'],
      default_preset: 'ronnestad-30-15',
      presets: [
        {
          key: 'ronnestad-30-15',
          name: '30/15 (Rønnestad)',
          summary: 'Three sets of 30 s on, 15 s off.',
          sports: ['ride', 'run'],
          params: {
            ride: { sets: { min: 2, max: 4, default: 3 } },
            run: { sets: { min: 2, max: 3, default: 2 } },
          },
        },
      ],
    },
    {
      slug: 'endurance',
      name: 'Endurance',
      purpose: 'endurance',
      purpose_label: 'Endurance',
      sports: ['ride', 'run', 'swim'],
      default_preset: 'steady',
      presets: [
        {
          key: 'steady',
          name: 'Steady',
          sports: ['ride', 'run', 'swim'],
          params: {
            ride: { duration_minutes: { min: 30, max: 240, default: 90 } },
            run: { duration_minutes: { min: 30, max: 240, default: 60 } },
            swim: { duration_minutes: { min: 20, max: 90, default: 40 } },
          },
        },
      ],
    },
    {
      slug: 'sweet-spot',
      name: 'Sweet spot',
      purpose: 'sweet_spot',
      sports: ['ride'],
      default_preset: 'two-by-twenty',
      presets: [{ key: 'two-by-twenty', name: '2 × 20 min', sports: ['ride'], params: { ride: { sets: { min: 2, max: 3, default: 2 } } } }],
    },
  ],
};

/** What the kernel answers: a ride is written on the athlete's FTP, a swim on no anchor. */
export function previewFor(request: SessionPreviewRequest): SessionPreview {
  const anchored = request.sport !== 'swim';
  return {
    family: request.family,
    preset: request.preset ?? 'steady',
    sport: request.sport,
    duration_min: 42,
    steps: [
      { label: 'Warm-up', duration_seconds: 600, target_zone: 'Z1' },
      { label: 'Work', duration_seconds: 300, target_zone: anchored ? '285–300 W' : 'Z5', repeat: 4 },
    ],
    findings: [],
    ...(anchored ? { anchor: 'Anchor: FTP 280 W, your own.' } : {}),
  } as SessionPreview;
}

/** The athlete's anchors: an FTP on the bike and a threshold pace on foot. */
export const ANCHORS: PhysiologyResponse = {
  sports: [
    {
      sport: 'ride',
      anchors: [
        {
          anchor: 'ftp',
          unit: 'watts',
          value: 248,
          low: null,
          high: null,
          origin: 'athlete',
          as_of: '2026-11-01',
          method: null,
          confidence: 'high',
          value_text: '248 W',
          range_text: null,
          source_text: 'your own value',
        },
      ],
    },
    {
      sport: 'run',
      anchors: [
        {
          anchor: 'threshold_speed',
          unit: 'metres_per_second',
          value: 3.6,
          low: null,
          high: null,
          origin: 'athlete',
          as_of: '2026-11-01',
          method: null,
          confidence: 'high',
          value_text: '4:35 /km',
          range_text: null,
          source_text: 'your own value',
        },
      ],
    },
  ],
  offered: [],
};
