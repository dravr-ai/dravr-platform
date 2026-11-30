// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Tests for the own Plan tab's calendar — the fortnight anchored on today, each session paired with the workout that did it, proposals, totals, the fold
// ABOUTME: The read and the calendar answer are wire-shaped fixtures; words go through a translator that names its key, so no copy is pinned here

import { describe, expect, it } from 'vitest';
import type { Translate } from '@pierre/chat-utils';
import type {
  CalendarActivity,
  CalendarResponse,
  HomeActivity,
  OwnPlanResponse,
  PlanDay,
  PlanWeek,
  SessionSport,
  WorkoutPlan,
} from '@pierre/shared-types';
import {
  ownDateChoices,
  ownPlanCalendarWeeks,
  pairDayActivities,
  pastFoldLine,
  pastFoldSummary,
  proposalWas,
  wasLine,
  weekTotals,
} from '../src/ownPlanCalendar';

/** A translator that says which key and values it was asked for, so the words are pinned apart from the catalogue's copy. */
const t: Translate = (key, params) => (params === undefined ? key : `${key}${JSON.stringify(params)}`);

/** Thursday: this week runs Monday 23 to Sunday 29 November, next week to Sunday 6 December. */
const TODAY = '2026-11-26';

function session(date: string, overrides: Partial<PlanDay> = {}): PlanDay {
  return { date, sport: 'ride', workout: 'Endurance 90', intensity: 'Z2', rest: false, duration_min: 90, ...overrides };
}

function rest(date: string): PlanDay {
  return { date, sport: '', workout: '', intensity: '', rest: true };
}

function week(weekStart: string, days: PlanDay[], current = false): PlanWeek {
  return { week_start: weekStart, focus: 'Base', current, days };
}

function plan(weeks: PlanWeek[]): WorkoutPlan {
  return { goal_race: null, phases: [], weeks, weeks_deferred: 0 };
}

function read(overrides: Partial<OwnPlanResponse> = {}): OwnPlanResponse {
  return {
    today: TODAY,
    live: null,
    draft: null,
    proposed_dates: [],
    proposals: [],
    pending_send: { send_available: false, reason: 'no_provider', destination: null, entries: [] },
    ...overrides,
  };
}

function activity(id: string, sport: string, seconds: number): HomeActivity {
  return {
    id,
    provider: 'strava',
    name: `Workout ${id}`,
    sport_type: sport,
    start_date: '2026-11-24T07:00:00Z',
    duration_seconds: seconds,
    distance_meters: null,
    elevation_gain_meters: null,
    has_gps: false,
    summary_polyline: null,
    attribution: null,
  };
}

/** A workout on the calendar read on `date`, with the family the server reads its sport as (`null` outside the three). */
function workout(date: string, family: SessionSport | null, done: HomeActivity): CalendarActivity {
  return { date, family_sport: family, activity: done };
}

/** A workout recorded on Tuesday 24 November, as `pairDayActivities` is handed the date's entries. */
function tuesday(id: string, sport: string, seconds: number, family: SessionSport | null): CalendarActivity {
  return workout('2026-11-24', family, activity(id, sport, seconds));
}

function calendar(entries: CalendarActivity[], historyStart = '2026-01-01'): CalendarResponse {
  return {
    today: TODAY,
    from: '2026-10-26',
    to: '2026-12-06',
    history_start: historyStart,
    activities: entries,
    plan_weeks: null,
    garmin_contribution: null,
  };
}

describe('ownPlanCalendarWeeks — the fortnight', () => {
  it('draws this week empty when the plan card starts next week, and next week from the plan', () => {
    // `select_active_weeks` skips ended weeks and takes two: a plan whose first week is next week holds no this-week.
    const live = plan([
      week('2026-11-30', [session('2026-11-30'), session('2026-12-02', { sport: 'run', workout: 'Tempo' })]),
      week('2026-12-07', [session('2026-12-08')]),
    ]);
    const weeks = ownPlanCalendarWeeks(read({ live }), undefined);

    expect(weeks.map((w) => w.week.week_start)).toEqual(['2026-11-23', '2026-11-30']);
    expect(weeks[0].covered).toBe(false);
    expect(weeks[0].week.current).toBe(true);
    expect(weeks[0].days.map((day) => day.date)).toEqual([
      '2026-11-23', '2026-11-24', '2026-11-25', '2026-11-26', '2026-11-27', '2026-11-28', '2026-11-29',
    ]);
    expect(weeks[0].days.every((day) => day.entries.length === 0)).toBe(true);
    expect(weeks[1].covered).toBe(true);
    expect(weeks[1].week.focus).toBe('Base');
    expect(weeks[1].days[0].entries.map((entry) => entry.workout)).toEqual(['Endurance 90']);
    expect(weeks[1].days[2].entries.map((entry) => entry.workout)).toEqual(['Tempo']);
  });

  it('times each date against the read\'s today, and offers « + Séance » only from today on', () => {
    const weeks = ownPlanCalendarWeeks(read(), undefined);
    const [wed, thu, fri] = weeks[0].days.slice(2, 5);
    expect([wed.timing, thu.timing, fri.timing]).toEqual(['past', 'today', 'ahead']);
    expect([wed.canAdd, thu.canAdd, fri.canAdd]).toEqual([false, true, true]);
  });

  it('offers no « + Séance » on a date already holding as many entries as a date takes', () => {
    const full = Array.from({ length: 5 }, (_, position) => session('2026-11-27', { position }));
    const weeks = ownPlanCalendarWeeks(read({ live: plan([week('2026-11-23', full, true)]) }), undefined);
    expect(weeks[0].days[4].entries).toHaveLength(5);
    expect(weeks[0].days[4].canAdd).toBe(false);
  });

  it('shows what the agent proposes on a proposed date, with what it replaces, locked until answered', () => {
    const live = plan([
      week('2026-11-23', [session('2026-11-27', { workout: 'Endurance 90' }), session('2026-11-28', { duration_min: 75 })], true),
    ]);
    const draft = plan([
      week(
        '2026-11-23',
        [session('2026-11-27', { workout: 'Sweet spot 3 × 12', duration_min: 75 }), session('2026-11-28', { duration_min: 60 })],
        true,
      ),
    ]);
    const weeks = ownPlanCalendarWeeks(
      read({ live, draft, proposed_dates: ['2026-11-27', '2026-11-28'], proposals: [['2026-11-27', '2026-11-28']] }),
      undefined,
    );
    const [friday, saturday] = weeks[0].days.slice(4, 6);

    expect(friday.proposed).toBe(true);
    expect(friday.entries.map((entry) => entry.workout)).toEqual(['Sweet spot 3 × 12']);
    expect(friday.liveEntries.map((entry) => entry.workout)).toEqual(['Endurance 90']);
    expect(friday.was).toEqual([{ kind: 'workout', workout: 'Endurance 90' }]);
    expect(friday.pairedDates).toEqual(['2026-11-28']);
    expect(friday.canAdd).toBe(false);
    expect(saturday.was).toEqual([{ kind: 'minutes', minutes: 75 }]);
    expect(saturday.pairedDates).toEqual(['2026-11-27']);
  });

  it('shows the live plan on every date the draft does not propose', () => {
    const live = plan([week('2026-11-23', [session('2026-11-27', { workout: 'Live ride' })], true)]);
    const draft = plan([week('2026-11-23', [session('2026-11-27', { workout: 'Drafted ride' })], true)]);
    const weeks = ownPlanCalendarWeeks(read({ live, draft }), undefined);
    expect(weeks[0].days[4].proposed).toBe(false);
    expect(weeks[0].days[4].entries.map((entry) => entry.workout)).toEqual(['Live ride']);
    expect(weeks[0].days[4].was).toEqual([]);
  });

  it('pairs each date\'s sessions with the calendar read\'s workouts on it', () => {
    const live = plan([
      week(
        '2026-11-23',
        [
          session('2026-11-23', { family_sport: 'ride' }),
          session('2026-11-24', { sport: 'run', workout: 'Easy 40', family_sport: 'run' }),
        ],
        true,
      ),
    ]);
    const weeks = ownPlanCalendarWeeks(
      read({ live }),
      calendar([
        workout('2026-11-23', 'ride', activity('a1', 'virtual_ride', 4_920)),
        workout('2026-11-25', 'swim', activity('a2', 'swim', 1_800)),
      ]),
    );
    const [monday, tuesday, wednesday] = weeks[0].days;
    expect(monday.statuses).toEqual([{ kind: 'done', activity: activity('a1', 'virtual_ride', 4_920) }]);
    expect(tuesday.statuses).toEqual([{ kind: 'missed' }]);
    expect(wednesday.offPlan.map((done) => done.id)).toEqual(['a2']);
  });

  it('calls no past session missed while the calendar is read, or on a date older than its history', () => {
    const live = plan([week('2026-11-23', [session('2026-11-23'), session('2026-11-25')], true)]);
    expect(ownPlanCalendarWeeks(read({ live }), undefined)[0].days[0].statuses).toEqual([{ kind: 'unknown' }]);
    const pruned = ownPlanCalendarWeeks(read({ live }), calendar([], '2026-11-24'));
    expect(pruned[0].days[0].statuses).toEqual([{ kind: 'unknown' }]);
    expect(pruned[0].days[2].statuses).toEqual([{ kind: 'missed' }]);
  });
});

describe('pairDayActivities — done, missed, outside the plan', () => {
  it('counts a virtual ride for a planned ride, and a trail run for a planned run, because the server says they are of its family', () => {
    const paired = pairDayActivities(
      [
        session('2026-11-24', { family_sport: 'ride' }),
        session('2026-11-24', { sport: 'run', workout: 'Easy 40', position: 1, family_sport: 'run' }),
      ],
      [tuesday('r', 'trail_running', 2_400, 'run'), tuesday('v', 'Virtual Ride', 3_600, 'ride')],
      'past',
    );
    expect(paired.statuses.map((status) => (status.kind === 'done' ? status.activity.id : status.kind))).toEqual(['v', 'r']);
    expect(paired.offPlan).toEqual([]);
  });

  it('pairs a family on the wire\'s word alone: a workout the server names no family for never counts for a session of one', () => {
    const paired = pairDayActivities(
      [session('2026-11-24', { family_sport: 'ride' })],
      [tuesday('unnamed', 'virtual_ride', 3_600, null)],
      'past',
    );
    expect(paired.statuses).toEqual([{ kind: 'missed' }]);
    expect(paired.offPlan.map((done) => done.id)).toEqual(['unnamed']);

    // A session outside the three pairs with its own sport only: two sports without a family are not one family.
    const noFamily = pairDayActivities(
      [session('2026-11-24', { sport: 'strength', workout: 'Gym' })],
      [tuesday('walk', 'walk', 1_800, null), tuesday('lift', 'strength', 2_400, null)],
      'past',
    );
    expect(noFamily.statuses.map((status) => (status.kind === 'done' ? status.activity.id : status.kind))).toEqual(['lift']);
    expect(noFamily.offPlan.map((done) => done.id)).toEqual(['walk']);
    const walkOnly = pairDayActivities(
      [session('2026-11-24', { sport: 'strength', workout: 'Gym' })],
      [tuesday('walk', 'walk', 1_800, null)],
      'past',
    );
    expect(walkOnly.statuses).toEqual([{ kind: 'missed' }]);
  });

  it('pairs a session with its own sport first, so a family match never takes another session\'s workout', () => {
    const paired = pairDayActivities(
      [
        session('2026-11-24', { sport: 'ride', family_sport: 'ride' }),
        session('2026-11-24', { sport: 'virtual_ride', position: 1, family_sport: 'ride' }),
      ],
      [tuesday('virtual', 'virtual_ride', 3_600, 'ride'), tuesday('road', 'ride', 5_400, 'ride')],
      'past',
    );
    expect(paired.statuses.map((status) => (status.kind === 'done' ? status.activity.id : status.kind))).toEqual([
      'road',
      'virtual',
    ]);
  });

  it('reads a past session nothing paired with « Pas faite », and keeps every leftover workout off the plan', () => {
    const paired = pairDayActivities(
      [session('2026-11-24', { sport: 'swim', workout: 'Drills', family_sport: 'swim' })],
      [tuesday('one', 'ride', 3_600, 'ride'), tuesday('two', 'run', 1_200, 'run')],
      'past',
    );
    expect(paired.statuses).toEqual([{ kind: 'missed' }]);
    expect(paired.offPlan.map((done) => done.id)).toEqual(['one', 'two']);
  });

  it('never lets two sessions claim one workout: the second of the family is missed, a second workout is off the plan', () => {
    const twoSessions = pairDayActivities(
      [session('2026-11-24'), session('2026-11-24', { position: 1 })],
      [tuesday('only', 'ride', 3_600, 'ride')],
      'past',
    );
    expect(twoSessions.statuses.map((status) => status.kind)).toEqual(['done', 'missed']);

    const twoWorkouts = pairDayActivities(
      [session('2026-11-24')],
      [tuesday('a', 'ride', 60, 'ride'), tuesday('b', 'ride', 60, 'ride')],
      'past',
    );
    expect(twoWorkouts.offPlan.map((done) => done.id)).toEqual(['b']);
  });

  it('keeps today\'s and a later session planned until a workout pairs with it, and a rest entry at rest', () => {
    expect(pairDayActivities([session('2026-11-26')], [], 'today').statuses).toEqual([{ kind: 'planned' }]);
    expect(pairDayActivities([session('2026-11-27')], null, 'ahead').statuses).toEqual([{ kind: 'planned' }]);
    const resting = pairDayActivities([rest('2026-11-24')], [tuesday('walk', 'ride', 600, 'ride')], 'past');
    expect(resting.statuses).toEqual([{ kind: 'rest' }]);
    expect(resting.offPlan.map((done) => done.id)).toEqual(['walk']);
  });

  it('pairs through the family a session states even when its sport word names none', () => {
    const paired = pairDayActivities(
      [session('2026-11-24', { sport: 'home trainer', family_sport: 'ride' })],
      [tuesday('z', 'virtual_ride', 3_000, 'ride')],
      'past',
    );
    expect(paired.statuses.map((status) => status.kind)).toEqual(['done']);
  });
});

describe('proposalWas and wasLine — « était … »', () => {
  it('names what the live entry at the same place was, and nothing where it reads the same or held nothing', () => {
    const live = session('2026-11-27', { duration_min: 75 });
    expect(proposalWas(session('2026-11-27', { duration_min: 60 }), live)).toEqual({ kind: 'minutes', minutes: 75 });
    expect(proposalWas(session('2026-11-27', { workout: 'VO2' }), live)).toEqual({ kind: 'workout', workout: 'Endurance 90' });
    expect(proposalWas(session('2026-11-27'), rest('2026-11-27'))).toEqual({ kind: 'rest' });
    expect(proposalWas(rest('2026-11-27'), live)).toEqual({ kind: 'workout', workout: 'Endurance 90' });
    expect(proposalWas(session('2026-11-27', { duration_min: 75 }), live)).toBeNull();
    expect(proposalWas(session('2026-11-27'), undefined)).toBeNull();
  });

  it('words each kind through « était {{value}} »', () => {
    expect(wasLine({ kind: 'minutes', minutes: 75 }, t)).toBe('plan.self.was{"value":"plan.editor.minutes{\\"count\\":75}"}');
    expect(wasLine({ kind: 'rest' }, t)).toBe('plan.self.was{"value":"chat.restDay"}');
    expect(wasLine({ kind: 'workout', workout: 'Endurance 90' }, t)).toBe('plan.self.was{"value":"Endurance 90"}');
  });
});

describe('weekTotals — « Prévu : … · Fait : … »', () => {
  it('sums the sessions\' stated lengths and every workout recorded in the week, paired or not', () => {
    const live = plan([
      week(
        '2026-11-23',
        [
          session('2026-11-23', { duration_min: 90 }),
          rest('2026-11-24'),
          session('2026-11-25', { sport: 'run', duration_min: 40 }),
          session('2026-11-27', { duration_min: undefined }),
        ],
        true,
      ),
    ]);
    const [thisWeek] = ownPlanCalendarWeeks(
      read({ live }),
      calendar([
        workout('2026-11-23', 'ride', activity('paired', 'ride', 4_920)),
        workout('2026-11-24', 'swim', activity('extra', 'swim', 1_800)),
      ]),
    );
    expect(weekTotals(thisWeek)).toEqual({ plannedSeconds: 130 * 60, doneSeconds: 4_920 + 1_800 });
  });
});

describe('pastFoldSummary and pastFoldLine — the phone\'s folded past days', () => {
  const live = plan([
    week('2026-11-23', [session('2026-11-23'), session('2026-11-24'), session('2026-11-26')], true),
  ]);
  const cal = calendar([
    workout('2026-11-23', 'ride', activity('done', 'ride', 3_600)),
    workout('2026-11-25', 'run', activity('off1', 'run', 1_200)),
    workout('2026-11-25', 'swim', activity('off2', 'swim', 1_200)),
  ]);

  it('counts the dates before today: done, not done and outside the plan', () => {
    const [thisWeek, nextWeek] = ownPlanCalendarWeeks(read({ live }), cal);
    expect(pastFoldSummary(thisWeek)).toEqual({
      dates: ['2026-11-23', '2026-11-24', '2026-11-25'],
      done: 1,
      missed: 1,
      offPlan: 2,
    });
    expect(pastFoldSummary(nextWeek)).toBeNull();
  });

  it('reads the span of weekdays, then each count that is not zero', () => {
    expect(pastFoldLine({ dates: ['2026-11-23', '2026-11-24', '2026-11-25'], done: 1, missed: 0, offPlan: 2 }, t, 'en')).toBe(
      'Mon–Wed · plan.self.fold.doneOne{"count":1} · plan.self.fold.offPlanN{"count":2}',
    );
    expect(pastFoldLine({ dates: ['2026-11-23'], done: 0, missed: 0, offPlan: 0 }, t, 'en')).toBe('Mon');
  });
});

describe('ownDateChoices — the dates a session can go to', () => {
  it('lists today on, saying which date is today, full, proposed or the session\'s own, and which can take it', () => {
    const full = Array.from({ length: 5 }, (_, position) => session('2026-11-28', { position }));
    const live = plan([week('2026-11-23', [session('2026-11-27'), ...full], true)]);
    const draft = plan([week('2026-11-30', [session('2026-11-30', { workout: 'Proposed' })])]);
    const weeks = ownPlanCalendarWeeks(read({ live, draft, proposed_dates: ['2026-11-30'], proposals: [['2026-11-30']] }), undefined);
    const choices = ownDateChoices(weeks, '2026-11-27');

    expect(choices[0]).toEqual({
      date: '2026-11-26',
      today: true,
      full: false,
      proposed: false,
      current: false,
      available: true,
    });
    expect(choices).toHaveLength(11);
    const byDate = new Map(choices.map((choice) => [choice.date, choice]));
    expect(byDate.get('2026-11-27')).toMatchObject({ current: true, available: false });
    expect(byDate.get('2026-11-28')).toMatchObject({ full: true, available: false });
    expect(byDate.get('2026-11-30')).toMatchObject({ proposed: true, available: false });
    expect(byDate.get('2026-12-01')).toMatchObject({ available: true });
    expect(byDate.has('2026-11-25')).toBe(false);
  });
});
