// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for « Idées » on the own Plan tab — families grouped by purpose and filtered by sport, habits read off four weeks, the default day and sport
// ABOUTME: The catalogue, the calendar answer and the preview are wire-shaped fixtures; words go through a translator that names its key

import { describe, expect, it } from 'vitest';
import type { Translate } from '@pierre/chat-utils';
import type {
  CalendarResponse,
  FamilyCatalogueResponse,
  HomeActivity,
  OwnPlanResponse,
  PlanDay,
  SessionPreview,
  SessionSport,
  WorkoutFamily,
} from '@pierre/shared-types';
import { ownPlanCalendarWeeks } from '../src/ownPlanCalendar';
import {
  habitsFrom,
  ideaGroups,
  ideaSports,
  ideaTarget,
  ideaTargetLine,
  nextFreeDay,
  usualSport,
  type AthleteHabits,
} from '../src/ownPlanIdeas';

/** A translator that says which key and values it was asked for, so the words are pinned apart from the catalogue's copy. */
const t: Translate = (key, params) => (params === undefined ? key : `${key}${JSON.stringify(params)}`);

/** Thursday 26 November: the habits are read from Monday 26 October to Sunday 22 November. */
const TODAY = '2026-11-26';

const RANGE = { min: 2, max: 6, default: 4 };

function family(slug: string, overrides: Partial<WorkoutFamily> = {}): WorkoutFamily {
  return {
    slug,
    name: slug,
    purpose: 'vo2max_short',
    purpose_label: 'VO2max',
    sports: ['ride', 'run'],
    default_preset: `${slug}-default`,
    presets: [{ key: `${slug}-default`, name: 'Default', sports: ['ride', 'run'], params: { ride: { sets: RANGE }, run: { sets: RANGE } } }],
    ...overrides,
  };
}

const CATALOGUE: FamilyCatalogueResponse = {
  families: [
    family('30-15'),
    family('endurance', { purpose: 'endurance', purpose_label: 'Endurance', sports: ['ride', 'run', 'swim'] }),
    family('4x4', { purpose: 'vo2max_long', purpose_label: 'VO2max' }),
    family('drills', { purpose: 'technique', purpose_label: undefined, sports: ['swim'] }),
  ],
};

function activity(id: string, sport: string): HomeActivity {
  return {
    id,
    provider: 'garmin',
    name: id,
    sport_type: sport,
    start_date: '2026-11-01T07:00:00Z',
    duration_seconds: 3_600,
    distance_meters: null,
    elevation_gain_meters: null,
    has_gps: false,
    summary_polyline: null,
    attribution: null,
  };
}

/** `[date, sport, family]` per workout: the family as the server reads the sport, `null` outside the three. */
function calendar(entries: [string, string, SessionSport | null][], historyStart = '2026-01-01'): CalendarResponse {
  return {
    today: TODAY,
    from: '2026-10-26',
    to: '2026-12-06',
    history_start: historyStart,
    activities: entries.map(([date, sport, family], index) => ({
      date,
      family_sport: family,
      activity: activity(`a${index}`, sport),
    })),
    plan_weeks: null,
    garmin_contribution: null,
  };
}

/** Rides on the four Saturdays and runs on three of the four Tuesdays read, plus one stray Thursday swim. */
const HABITS_CALENDAR = calendar([
  ['2026-10-31', 'ride', 'ride'],
  ['2026-11-07', 'virtual_ride', 'ride'],
  ['2026-11-14', 'ride', 'ride'],
  ['2026-11-21', 'gravel_ride', 'ride'],
  ['2026-10-27', 'run', 'run'],
  ['2026-11-03', 'run', 'run'],
  ['2026-11-17', 'trail_running', 'run'],
  ['2026-11-05', 'swim', 'swim'],
  // This week's workouts say nothing about habits.
  ['2026-11-24', 'swim', 'swim'],
]);

describe('habitsFrom — four weeks of workouts', () => {
  it('counts, per weekday, the dates trained among the dates known, and the sport done most on it', () => {
    const habits = habitsFrom(HABITS_CALENDAR, TODAY);
    expect(habits.weekdays[5]).toEqual({ trained: 4, known: 4, sport: 'ride' });
    expect(habits.weekdays[1]).toEqual({ trained: 3, known: 4, sport: 'run' });
    expect(habits.weekdays[3]).toEqual({ trained: 1, known: 4, sport: 'swim' });
    expect(habits.weekdays[0]).toEqual({ trained: 0, known: 4, sport: null });
    expect(habits.sports).toEqual(['ride', 'run', 'swim']);
  });

  it('knows only the dates the cache still holds, and reads no calendar as no habit', () => {
    const habits = habitsFrom(calendar([['2026-11-21', 'ride', 'ride']], '2026-11-16'), TODAY);
    expect(habits.weekdays[5]).toEqual({ trained: 1, known: 1, sport: 'ride' });
    expect(habitsFrom(undefined, TODAY)).toEqual({
      weekdays: Array.from({ length: 7 }, () => ({ trained: 0, known: 0, sport: null })),
      sports: [],
    });
  });

  it('reads a workout by the family the server names for it, whatever its sport word', () => {
    const habits = habitsFrom(calendar([['2026-11-07', 'Indoor trainer session', 'ride'], ['2026-11-14', 'virtual_ride', null]]), TODAY);
    expect(habits.sports).toEqual(['ride']);
    expect(habits.weekdays[5]).toEqual({ trained: 2, known: 4, sport: 'ride' });
  });

  it('reads weight training as strength, and leaves a workout no chip names out of the sports', () => {
    const habits = habitsFrom(calendar([['2026-11-02', 'weight_training', null], ['2026-11-09', 'walk', null]]), TODAY);
    expect(habits.sports).toEqual(['strength']);
    expect(habits.weekdays[0]).toEqual({ trained: 2, known: 4, sport: 'strength' });
  });
});

describe('usualSport — the sport a day opens on', () => {
  const habits = habitsFrom(HABITS_CALENDAR, TODAY);

  it('is the sport of the date\'s weekday when the athlete usually trains on it, else the one recorded most', () => {
    expect(usualSport(habits, '2026-12-01')).toBe('run');
    expect(usualSport(habits, '2026-11-28')).toBe('ride');
    // One Thursday swim in four is no habit.
    expect(usualSport(habits, '2026-12-03')).toBe('ride');
    expect(usualSport(habits)).toBe('ride');
    expect(usualSport(habitsFrom(undefined, TODAY), '2026-12-01')).toBeNull();
  });
});

describe('nextFreeDay — where « Ajouter le … » lands', () => {
  const session = (date: string, overrides: Partial<PlanDay> = {}): PlanDay => ({
    date,
    sport: 'ride',
    workout: 'Endurance',
    intensity: 'Z2',
    rest: false,
    ...overrides,
  });
  const read = (days: PlanDay[], proposed: string[] = []): OwnPlanResponse => ({
    today: TODAY,
    live: { goal_race: null, phases: [], weeks: [{ week_start: '2026-11-23', focus: '', current: true, days }], weeks_deferred: 0 },
    draft: null,
    proposed_dates: proposed,
    proposals: proposed.map((date) => [date]),
    pending_send: { send_available: false, reason: 'no_provider', destination: null, entries: [] },
  });
  const habits = habitsFrom(HABITS_CALENDAR, TODAY);

  it('takes the first free date on a weekday the athlete usually does the sport', () => {
    const weeks = ownPlanCalendarWeeks(read([session('2026-11-28')]), undefined);
    // Saturday 28 holds a session, so the next Saturday rides, and the next Tuesday runs.
    expect(nextFreeDay(weeks, habits, 'ride')).toBe('2026-12-05');
    expect(nextFreeDay(weeks, habits, 'run')).toBe('2026-12-01');
  });

  it('falls back to a usual training day, then to the first free date', () => {
    const weeks = ownPlanCalendarWeeks(read([]), undefined);
    expect(nextFreeDay(weeks, habits, 'swim')).toBe('2026-11-28');
    expect(nextFreeDay(weeks, habitsFrom(undefined, TODAY))).toBe(TODAY);
  });

  it('passes over a date that holds a session, a workout already done, or a proposal, and keeps a rest day free', () => {
    const noHabit: AthleteHabits = habitsFrom(undefined, TODAY);
    const restOnly: PlanDay = { date: '2026-11-28', sport: '', workout: '', intensity: '', rest: true };
    const weeks = ownPlanCalendarWeeks(
      read([session('2026-11-27'), restOnly], ['2026-11-29']),
      calendar([['2026-11-26', 'run', 'run']]),
    );
    expect(nextFreeDay(weeks, noHabit)).toBe('2026-11-28');
  });

  it('answers none when the fortnight has no free date left', () => {
    const everyDay = Array.from({ length: 14 }, (_, offset) => {
      const date = new Date(Date.UTC(2026, 10, 23 + offset)).toISOString().slice(0, 10);
      return session(date);
    });
    const live: OwnPlanResponse['live'] = {
      goal_race: null,
      phases: [],
      weeks: [
        { week_start: '2026-11-23', focus: '', current: true, days: everyDay.slice(0, 7) },
        { week_start: '2026-11-30', focus: '', current: false, days: everyDay.slice(7) },
      ],
      weeks_deferred: 0,
    };
    const weeks = ownPlanCalendarWeeks({ ...read([]), live }, undefined);
    expect(nextFreeDay(weeks, habits, 'ride')).toBeNull();
  });
});

describe('ideaSports and ideaGroups — the families as « Idées » lists them', () => {
  it('filters on the sports a family is written for, in the editor\'s order', () => {
    expect(ideaSports(CATALOGUE)).toEqual(['ride', 'run', 'swim']);
    expect(ideaSports({ families: [family('only-run', { sports: ['run'] })] })).toEqual(['run']);
  });

  it('groups one row per family and sport under the purpose the reader reads, the unnamed purposes last', () => {
    const groups = ideaGroups(CATALOGUE, null);
    expect(groups.map((group) => group.label)).toEqual(['VO2max', 'Endurance', null]);
    expect(groups[0].rows.map((row) => `${row.family.slug}/${row.sport}`)).toEqual([
      '30-15/ride',
      '30-15/run',
      '4x4/ride',
      '4x4/run',
    ]);
    expect(groups[2].rows.map((row) => `${row.family.slug}/${row.sport}`)).toEqual(['drills/swim']);
  });

  it('keeps only the picked sport\'s rows, and drops a group left empty', () => {
    const groups = ideaGroups(CATALOGUE, 'swim');
    expect(groups.map((group) => group.label)).toEqual(['Endurance', null]);
    expect(groups.flatMap((group) => group.rows.map((row) => row.sport))).toEqual(['swim', 'swim']);
  });

  it('builds each row at its family\'s defaults, in a format written for the row\'s sport', () => {
    const swimOnlyPreset = family('mixed', {
      sports: ['ride', 'swim'],
      default_preset: 'bike',
      presets: [
        { key: 'bike', name: 'Bike', sports: ['ride'], params: { ride: { sets: RANGE } } },
        { key: 'pool', name: 'Pool', sports: ['swim'], params: { swim: { reps: { min: 4, max: 12, default: 8 } } } },
      ],
    });
    const [group] = ideaGroups({ families: [swimOnlyPreset] }, null);
    expect(group.rows.map((row) => row.build)).toEqual([
      { family: 'mixed', preset: 'bike', sport: 'ride', params: { sets: 4 } },
      { family: 'mixed', preset: 'pool', sport: 'swim', params: { reps: 8 } },
    ]);
  });
});

describe('ideaTarget and ideaTargetLine — an idea\'s one line', () => {
  const preview = (overrides: Partial<SessionPreview> = {}): SessionPreview => ({
    family: '30-15',
    preset: '30-15-default',
    sport: 'ride',
    duration_min: 42,
    steps: [
      { label: 'Warm up', duration_seconds: 900, target_zone: 'Z2' },
      { label: 'Work', duration_seconds: 30, target_zone: '380–400 W', repeat: 13 },
      { label: 'Cool down', duration_seconds: 600, target_zone: 'Z1' },
    ],
    findings: [],
    anchor: 'Anchor: FTP 280 W, your own.',
    ...overrides,
  });

  it('names the work set\'s target, and the longest step\'s for a session with no repeated set', () => {
    expect(ideaTarget(preview())).toEqual({ minutes: 42, target: '380–400 W', anchored: true });
    const steady = preview({ steps: [{ label: 'Warm up', duration_seconds: 600, target_zone: 'Z1' }, { label: 'Steady', duration_seconds: 3_000, target_zone: 'Z2' }] });
    expect(ideaTarget(steady).target).toBe('Z2');
    expect(ideaTarget(preview({ steps: [] })).target).toBeNull();
  });

  it('says the anchor is pending when the targets rest on none', () => {
    expect(ideaTargetLine(preview(), t)).toBe('plan.editor.minutes{"count":42} · 380–400 W');
    expect(ideaTargetLine(preview({ anchor: undefined }), t)).toBe(
      'plan.editor.minutes{"count":42} · 380–400 W · plan.self.ideas.anchorPending',
    );
  });
});
