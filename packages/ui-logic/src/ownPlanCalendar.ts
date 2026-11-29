// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's own Plan tab calendar — this week and next from their today, each session paired with the workout that did it, the week's totals
// ABOUTME: Layout and pairing only: the plan is the server's own read, the workouts the calendar read's; a session pairs with a workout of its family as the server reads both (carnet#1843)

import { countKey, type Translate } from '@pierre/chat-utils';
import {
  addCivilDays,
  mondayOf,
  weekDays,
  type CalendarActivity,
  type CalendarResponse,
  type HomeActivity,
  type OwnPlanResponse,
  type PlanDay,
  type PlanWeek,
  type WorkoutPlan,
} from '@pierre/shared-types';
import { formatCivilDate } from './homeFormat';
import { PLAN_SELF_KEYS } from './ownPlanKeys';
import type { PlanCalendarDay, PlanCalendarWeek, PlanDateTiming } from './planWorkspace';
import { canAddSession } from './sessionEditor';
import { sameSport } from './sessionSports';

/** How many weeks the Plan tab draws: the athlete's this week and next. */
const FORTNIGHT_WEEKS = 2;

const DAYS_PER_WEEK = 7;

/** What became of one planned entry, against the workouts the athlete recorded on its date. */
export type OwnSessionStatus =
  /** A workout of the session's sport, or of its family, was recorded on its date. */
  | { kind: 'done'; activity: HomeActivity }
  /** The date has passed and no such workout was recorded: « Pas faite ». */
  | { kind: 'missed' }
  /** Today or ahead, and nothing paired with it yet. */
  | { kind: 'planned' }
  /** A rest entry: nothing to do, so nothing pairs with it. */
  | { kind: 'rest' }
  /** A past date whose workouts are not known — the calendar is not read, or the date is older than its cache — so it is never called missed. */
  | { kind: 'unknown' };

/** One date's entries paired with its workouts. */
export interface DayPairing {
  /** Each entry's status, index for index with the entries. */
  statuses: OwnSessionStatus[];
  /** The workouts no entry paired with, oldest first: « Faite, hors plan ». */
  offPlan: HomeActivity[];
}

/** Whether `recorded` is a workout of the session `entry`'s own sport word. */
function sameSportAs(entry: PlanDay, recorded: CalendarActivity): boolean {
  return sameSport(entry.sport, recorded.activity.sport_type);
}

/**
 * Whether `recorded` is a workout of the session `entry`'s family, each
 * family as the server reads it (dravr-cageux): the session's
 * `family_sport`, the workout's on the calendar read. A planned ride counts
 * a virtual ride, a planned run a trail run.
 */
function sameFamilyAs(entry: PlanDay, recorded: CalendarActivity): boolean {
  return entry.family_sport !== undefined && entry.family_sport === recorded.family_sport;
}

/**
 * A date's entries paired with the workouts recorded on it. Each session
 * takes the first workout of its own sport, then a session still unpaired
 * takes the first of its family as the server reads both — a planned ride
 * counts a virtual ride — so two sessions never claim one workout. An
 * unpaired session reads « Pas faite » once its date has passed, and stays
 * planned today and ahead; every workout left over is « Faite, hors plan ».
 *
 * `activities` are the calendar read's entries on the date, or `null` when
 * the date's workouts are not known: a past session then reads `unknown`,
 * never missed.
 */
export function pairDayActivities(
  entries: readonly PlanDay[],
  activities: readonly CalendarActivity[] | null,
  timing: PlanDateTiming,
): DayPairing {
  const recorded = activities ?? [];
  const claimed = new Set<number>();
  const paired: (HomeActivity | null)[] = entries.map(() => null);
  for (const matches of [sameSportAs, sameFamilyAs]) {
    entries.forEach((entry, index) => {
      if (entry.rest || paired[index] !== null) return;
      const found = recorded.findIndex((workout, at) => !claimed.has(at) && matches(entry, workout));
      if (found === -1) return;
      claimed.add(found);
      paired[index] = recorded[found].activity;
    });
  }
  const statuses = entries.map((entry, index): OwnSessionStatus => {
    const activity = paired[index];
    if (entry.rest) return { kind: 'rest' };
    if (activity !== null) return { kind: 'done', activity };
    if (timing !== 'past') return { kind: 'planned' };
    return activities === null ? { kind: 'unknown' } : { kind: 'missed' };
  });
  return { statuses, offPlan: recorded.filter((_, at) => !claimed.has(at)).map((workout) => workout.activity) };
}

/** What a proposed entry replaces on the live plan, for « était … »; `null` where nothing differs. */
export type OwnWas =
  | { kind: 'rest' }
  | { kind: 'workout'; workout: string }
  | { kind: 'minutes'; minutes: number };

/**
 * What the proposed `entry` replaces: the live entry at its place on the
 * date. A different session is named by its workout, the same one by the
 * length it had; `null` when the live plan held nothing there — a session the
 * agent adds — or the two read the same.
 */
export function proposalWas(entry: PlanDay, live: PlanDay | undefined): OwnWas | null {
  if (live === undefined) return null;
  if (live.rest) return entry.rest ? null : { kind: 'rest' };
  if (entry.rest || live.workout !== entry.workout || !sameSport(live.sport, entry.sport)) {
    return { kind: 'workout', workout: live.workout };
  }
  if (live.duration_min !== undefined && live.duration_min !== entry.duration_min) {
    return { kind: 'minutes', minutes: live.duration_min };
  }
  return null;
}

/** « était 75 min », « était Course facile », « était Repos ». */
export function wasLine(was: OwnWas, t: Translate): string {
  const value =
    was.kind === 'rest'
      ? t('chat.restDay')
      : was.kind === 'workout'
        ? was.workout
        : t('plan.editor.minutes', { count: was.minutes });
  return t(PLAN_SELF_KEYS.was, { value });
}

/** One date of the Plan tab's calendar. */
export interface OwnCalendarDay extends PlanCalendarDay {
  /** Each entry's status, index for index with `entries`. */
  statuses: OwnSessionStatus[];
  /** The workouts recorded on the date that no entry paired with, oldest first. */
  offPlan: HomeActivity[];
  /** On a proposed date, what each entry replaces, index for index with `entries`; empty on every other date. */
  was: (OwnWas | null)[];
  /** On a proposed date, the live plan's entries the proposal replaces; empty on every other date. */
  liveEntries: PlanDay[];
  /** The other dates of this date's proposal — a session the agent moves is answered on both of its dates — in date order. */
  pairedDates: string[];
  /** « + Séance » is offered: today or ahead, room for another entry, and no proposal holding the date. */
  canAdd: boolean;
}

/** One week of the Plan tab's calendar, Monday to Sunday. */
export interface OwnCalendarWeek extends PlanCalendarWeek {
  days: OwnCalendarDay[];
  /** The plan holds this week; a week it does not is drawn with its seven dates empty. */
  covered: boolean;
}

/** Where `date` sits against `today`; both are `YYYY-MM-DD`, which order as text. */
function timingOf(date: string, today: string): PlanDateTiming {
  if (date === today) return 'today';
  return date < today ? 'past' : 'ahead';
}

/** Every entry the plan holds on `date`, in order, whichever of its weeks carries it. */
function entriesOn(plan: WorkoutPlan | null, date: string): PlanDay[] {
  if (plan === null) return [];
  return plan.weeks.flatMap((week) => week.days.filter((day) => day.date === date));
}

/** The plan's week starting `monday`, if it holds one. */
function weekOf(plan: WorkoutPlan | null, monday: string): PlanWeek | undefined {
  return plan?.weeks.find((week) => week.week_start === monday);
}

/**
 * The workouts recorded on `date`, or `null` when the calendar read does not
 * know them: not read yet, a date outside the days it read, or one older than
 * the first its cache holds in full.
 */
function activitiesOn(calendar: CalendarResponse | undefined, date: string): CalendarActivity[] | null {
  if (calendar === undefined || date < calendar.from || date > calendar.to || date < calendar.history_start) {
    return null;
  }
  return calendar.activities.filter((entry) => entry.date === date);
}

/**
 * The Plan tab's two weeks: the athlete's this week and next, from the
 * read's `today`, each with its seven dates whether the plan holds the week
 * or not — a plan that starts next week leaves this week's dates empty. A
 * proposed date shows what the agent proposes, with what it replaces; every
 * other date shows the live plan. Each session is paired with the workout
 * that did it from `calendar`, the athlete's calendar read over the same days
 * (`undefined` while it is read).
 */
export function ownPlanCalendarWeeks(read: OwnPlanResponse, calendar: CalendarResponse | undefined): OwnCalendarWeek[] {
  const { today } = read;
  const proposed = new Set(read.proposed_dates);
  const groupOf = new Map<string, readonly string[]>();
  for (const group of read.proposals) for (const date of group) groupOf.set(date, group);
  const thisMonday = mondayOf(today);
  return Array.from({ length: FORTNIGHT_WEEKS }, (_, index) => {
    const monday = addCivilDays(thisMonday, index * DAYS_PER_WEEK);
    const planWeek = weekOf(read.live, monday) ?? weekOf(read.draft, monday);
    const week: PlanWeek = planWeek ?? { week_start: monday, focus: '', current: index === 0, days: [] };
    const days = weekDays(monday).map((date): OwnCalendarDay => {
      const timing = timingOf(date, today);
      const isProposed = proposed.has(date);
      const live = entriesOn(read.live, date);
      const entries = isProposed ? entriesOn(read.draft, date) : live;
      const { statuses, offPlan } = pairDayActivities(entries, activitiesOn(calendar, date), timing);
      return {
        date,
        entries,
        proposed: isProposed,
        timing,
        statuses,
        offPlan,
        was: isProposed ? entries.map((entry, at) => proposalWas(entry, live[at])) : [],
        liveEntries: isProposed ? live : [],
        pairedDates: (groupOf.get(date) ?? []).filter((other) => other !== date).sort(),
        canAdd: timing !== 'past' && !isProposed && canAddSession(entries),
      };
    });
    return { week, days, covered: planWeek !== undefined };
  });
}

/** A week's planned and recorded time, for « Prévu : … · Fait : … ». */
export interface WeekTotals {
  /** The sessions' stated lengths, rest entries and sessions stating none left out. */
  plannedSeconds: number;
  /** Every workout recorded on the week's dates, a paired one and one outside the plan alike. */
  doneSeconds: number;
}

/** The planned and recorded time of one calendar week. */
export function weekTotals(week: Pick<OwnCalendarWeek, 'days'>): WeekTotals {
  let plannedSeconds = 0;
  let doneSeconds = 0;
  for (const day of week.days) {
    for (const entry of day.entries) {
      if (!entry.rest && entry.duration_min !== undefined) plannedSeconds += entry.duration_min * 60;
    }
    for (const status of day.statuses) if (status.kind === 'done') doneSeconds += status.activity.duration_seconds;
    for (const activity of day.offPlan) doneSeconds += activity.duration_seconds;
  }
  return { plannedSeconds, doneSeconds };
}

/** The current week's past dates, as the phone folds them into one row. */
export interface PastFold {
  /** The folded dates, oldest first. */
  dates: string[];
  /** Sessions paired with a workout. */
  done: number;
  /** Sessions whose date passed with none. */
  missed: number;
  /** Workouts recorded outside the plan. */
  offPlan: number;
}

/** What folds of `week`: its dates before today; `null` when none has passed. */
export function pastFoldSummary(week: Pick<OwnCalendarWeek, 'days'>): PastFold | null {
  const past = week.days.filter((day) => day.timing === 'past');
  if (past.length === 0) return null;
  const count = (kind: OwnSessionStatus['kind']) =>
    past.reduce((sum, day) => sum + day.statuses.filter((status) => status.kind === kind).length, 0);
  return {
    dates: past.map((day) => day.date),
    done: count('done'),
    missed: count('missed'),
    offPlan: past.reduce((sum, day) => sum + day.offPlan.length, 0),
  };
}

/** « lun.–mer. · 1 faite · 1 pas faite »: the folded dates' span, then each count that is not zero. */
export function pastFoldLine(fold: PastFold, t: Translate, language: string): string {
  const weekday = (date: string) => formatCivilDate(date, language, { weekday: 'short' });
  const first = fold.dates[0];
  const last = fold.dates[fold.dates.length - 1];
  const span = first === last ? weekday(first) : `${weekday(first)}–${weekday(last)}`;
  const counts = (
    [
      [fold.done, PLAN_SELF_KEYS.fold.done],
      [fold.missed, PLAN_SELF_KEYS.fold.missed],
      [fold.offPlan, PLAN_SELF_KEYS.fold.offPlan],
    ] as const
  )
    .filter(([count]) => count > 0)
    .map(([count, keys]) => t(countKey(count, language, keys), { count }));
  return [span, ...counts].join(' · ');
}

/** One date a session can be moved or added to, as the editor's « Jour » and the ideas' date menu list it. */
export interface OwnDateChoice {
  /** `YYYY-MM-DD`. */
  date: string;
  /** The athlete's today: « {{date}} · aujourd'hui ». */
  today: boolean;
  /** The date holds as many entries as a date takes: « {{date}} · complet ». */
  full: boolean;
  /** A proposal holds the date until it is answered. */
  proposed: boolean;
  /** The date the session sits on now. */
  current: boolean;
  /** A move or an add can land on it. */
  available: boolean;
}

/**
 * The calendar's dates from today on, as choices for a session on `current`
 * (the date it sits on; none for an add). A past date is never one; a full
 * date, a proposed one and `current` itself are listed but not available,
 * so the athlete sees why a date cannot take it.
 */
export function ownDateChoices(weeks: readonly OwnCalendarWeek[], current?: string): OwnDateChoice[] {
  return weeks
    .flatMap((week) => week.days)
    .filter((day) => day.timing !== 'past')
    .map((day) => {
      const full = !canAddSession(day.entries);
      const isCurrent = day.date === current;
      return {
        date: day.date,
        today: day.timing === 'today',
        full,
        proposed: day.proposed,
        current: isCurrent,
        available: !full && !day.proposed && !isCurrent,
      };
    });
}
