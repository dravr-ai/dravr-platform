// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Idées » on the athlete's own Plan tab — the families grouped by purpose, the sport filter, the day an idea lands on, the sport a day opens on
// ABOUTME: Habits are read off four weeks of recorded workouts, never stored: the day and sport they suggest are defaults the athlete changes in one tap (carnet#1843)

import type { Translate } from '@pierre/chat-utils';
import {
  addCivilDays,
  mondayOf,
  SESSION_SPORTS,
  type CalendarActivity,
  type CalendarResponse,
  type FamilyCatalogueResponse,
  type SessionBuild,
  type SessionPreview,
  type SessionSport,
  type WorkoutFamily,
} from '@pierre/shared-types';
import type { OwnCalendarDay, OwnCalendarWeek } from './ownPlanCalendar';
import { PLAN_SELF_KEYS } from './ownPlanKeys';
import { canAddSession, presetsForSport, selectFamily, selectPreset } from './sessionEditor';
import { quickSportOf, sameSport, type QuickSport } from './sessionSports';

/** How many weeks before this one the habits are read from. */
const HABIT_WEEKS = 4;

const DAYS_PER_WEEK = 7;

/** One weekday of the athlete's recent weeks. */
export interface WeekdayHabit {
  /** How many of the dates read on this weekday held a workout. */
  trained: number;
  /** How many dates on this weekday the read knows. */
  known: number;
  /** The sport recorded most on this weekday, as a one-tap sport word; `null` when none of its workouts is one. */
  sport: QuickSport | null;
}

/** When and what the athlete trained over the four weeks before this one. */
export interface AthleteHabits {
  /** One per weekday, Monday first. */
  weekdays: WeekdayHabit[];
  /** The one-tap sports recorded, most often first. */
  sports: QuickSport[];
}

/** Monday 0 to Sunday 6, for a `YYYY-MM-DD` date. */
function weekdayOf(date: string): number {
  return (new Date(`${date}T00:00:00Z`).getUTCDay() + 6) % DAYS_PER_WEEK;
}

/**
 * A workout's sport as the editor's one-tap word: its family as the server
 * reads it — a virtual ride is a ride — else the word its sport names, so
 * weight training is strength.
 */
function quickSportOfActivity(recorded: CalendarActivity): QuickSport | null {
  return recorded.family_sport ?? quickSportOf(recorded.activity.sport_type);
}

/** The most frequent word of `counts`, the first counted winning a tie; `null` when it is empty. */
function mostCounted(counts: ReadonlyMap<QuickSport, number>): QuickSport | null {
  let best: QuickSport | null = null;
  let bestCount = 0;
  for (const [sport, count] of counts) {
    if (count > bestCount) {
      best = sport;
      bestCount = count;
    }
  }
  return best;
}

/**
 * The athlete's habits from `calendar`, their calendar read: the four weeks
 * before the one holding `today`, the dates it knows of them only — a date
 * older than its cache's history says nothing. No read yet reads as no habit.
 */
export function habitsFrom(calendar: CalendarResponse | undefined, today: string): AthleteHabits {
  const trained = Array.from({ length: DAYS_PER_WEEK }, () => new Set<string>());
  const known = Array.from({ length: DAYS_PER_WEEK }, () => 0);
  const bySport = Array.from({ length: DAYS_PER_WEEK }, () => new Map<QuickSport, number>());
  const overall = new Map<QuickSport, number>();
  if (calendar !== undefined) {
    const end = mondayOf(today);
    const start = addCivilDays(end, -HABIT_WEEKS * DAYS_PER_WEEK);
    const knows = (date: string) => date >= start && date < end && date >= calendar.from && date <= calendar.to && date >= calendar.history_start;
    for (let offset = 0; offset < HABIT_WEEKS * DAYS_PER_WEEK; offset += 1) {
      const date = addCivilDays(start, offset);
      if (knows(date)) known[weekdayOf(date)] += 1;
    }
    for (const recorded of calendar.activities) {
      const { date } = recorded;
      if (!knows(date)) continue;
      const weekday = weekdayOf(date);
      trained[weekday].add(date);
      const sport = quickSportOfActivity(recorded);
      if (sport === null) continue;
      bySport[weekday].set(sport, (bySport[weekday].get(sport) ?? 0) + 1);
      overall.set(sport, (overall.get(sport) ?? 0) + 1);
    }
  }
  return {
    weekdays: trained.map((dates, weekday) => ({
      trained: dates.size,
      known: known[weekday],
      sport: mostCounted(bySport[weekday]),
    })),
    sports: [...overall.entries()].sort((a, b) => b[1] - a[1]).map(([sport]) => sport),
  };
}

/** Whether the athlete usually trains on this weekday: on at least half of the dates read of it. */
function habitual(habit: WeekdayHabit | undefined): boolean {
  return habit !== undefined && habit.trained > 0 && habit.trained * 2 >= habit.known;
}

/**
 * The sport a day opens on: the one the athlete usually does on `date`'s
 * weekday, else the one they record most, else `null`.
 */
export function usualSport(habits: AthleteHabits, date?: string): QuickSport | null {
  const habit = date === undefined ? undefined : habits.weekdays[weekdayOf(date)];
  if (habitual(habit) && habit?.sport) return habit.sport;
  return habits.sports[0] ?? null;
}

/** Whether a date is free for an idea: today or ahead, no session and no recorded workout on it, no proposal holding it. */
function isFree(day: OwnCalendarDay): boolean {
  return (
    day.timing !== 'past' &&
    !day.proposed &&
    canAddSession(day.entries) &&
    day.entries.every((entry) => entry.rest) &&
    day.offPlan.length === 0 &&
    day.statuses.every((status) => status.kind !== 'done')
  );
}

/**
 * The date « Ajouter le … » defaults to: the first free date of the
 * fortnight on a weekday the athlete usually does `sport` on, else the first
 * on a weekday they usually train, else the first free date. `null` when the
 * fortnight has none left.
 */
export function nextFreeDay(weeks: readonly OwnCalendarWeek[], habits: AthleteHabits, sport?: string): string | null {
  const free = weeks.flatMap((week) => week.days).filter(isFree);
  const habitOf = (day: OwnCalendarDay) => habits.weekdays[weekdayOf(day.date)];
  const forSport =
    sport === undefined
      ? undefined
      : free.find((day) => {
          const habit = habitOf(day);
          return habitual(habit) && habit.sport !== null && sameSport(habit.sport, sport);
        });
  return (forSport ?? free.find((day) => habitual(habitOf(day))) ?? free[0])?.date ?? null;
}

/** The sports « Idées » filters on: those a family is written for, in the editor's order. */
export function ideaSports(catalogue: FamilyCatalogueResponse): SessionSport[] {
  return SESSION_SPORTS.filter((sport) => catalogue.families.some((family) => family.sports.includes(sport)));
}

/** One idea: a family in one of its sports. */
export interface IdeaRow {
  family: WorkoutFamily;
  sport: SessionSport;
  /** What « Ajouter » adds: the family at its defaults, in a format written for this sport. */
  build: SessionBuild;
}

/** The ideas of one purpose. */
export interface IdeaGroup {
  /** The purpose in the reader's language; `null` for the families the catalogue names none for, headed « Autres séances ». */
  label: string | null;
  rows: IdeaRow[];
}

/** `family` at its defaults in `sport`: its default format when it is written for the sport, else its first that is. */
function ideaBuild(family: WorkoutFamily, sport: SessionSport): SessionBuild {
  const build = selectFamily(family, sport);
  if (build.sport === sport) return build;
  const preset = presetsForSport(family, sport)[0];
  return preset === undefined ? build : selectPreset({ ...build, sport }, preset);
}

/**
 * The ideas, one per family and sport, grouped by the purpose the reader
 * reads — the groups in the catalogue's order, the families with no purpose
 * label last under one heading — and only `sport`'s when one is picked.
 */
export function ideaGroups(catalogue: FamilyCatalogueResponse, sport: SessionSport | null): IdeaGroup[] {
  const groups = new Map<string | null, IdeaRow[]>();
  for (const family of catalogue.families) {
    const sports = SESSION_SPORTS.filter((own) => family.sports.includes(own) && (sport === null || own === sport));
    if (sports.length === 0) continue;
    const label = family.purpose_label?.trim() || null;
    const rows = groups.get(label) ?? [];
    rows.push(...sports.map((own) => ({ family, sport: own, build: ideaBuild(family, own) })));
    groups.set(label, rows);
  }
  const labelled = [...groups.entries()].filter(([label]) => label !== null);
  const other = groups.get(null);
  return [
    ...labelled.map(([label, rows]) => ({ label, rows })),
    ...(other === undefined ? [] : [{ label: null, rows: other }]),
  ];
}

/** What an idea's preview says about it, for its one line. */
export interface IdeaTarget {
  /** The session's length. */
  minutes: number;
  /** The target of its work — its first repeated step's, else its longest step's — as the server wrote it; `null` with no steps. */
  target: string | null;
  /** The targets rest on one of the athlete's anchors; otherwise they read in zones and RPE until a test sets one. */
  anchored: boolean;
}

/** The figures an idea's row shows, from its preview. */
export function ideaTarget(preview: SessionPreview): IdeaTarget {
  const work =
    preview.steps.find((step) => (step.repeat ?? 1) > 1) ??
    preview.steps.reduce<SessionPreview['steps'][number] | undefined>(
      (longest, step) => (longest === undefined || step.duration_seconds > longest.duration_seconds ? step : longest),
      undefined,
    );
  const target = work?.target_zone.trim() || null;
  return { minutes: preview.duration_min, target, anchored: preview.anchor !== undefined };
}

/** « 42 min · 285–300 W », or « 42 min · Z5 · repère en attente · un test le fixerait » with no anchor. */
export function ideaTargetLine(preview: SessionPreview, t: Translate): string {
  const { minutes, target, anchored } = ideaTarget(preview);
  return [t('plan.editor.minutes', { count: minutes }), target, anchored ? null : t(PLAN_SELF_KEYS.ideas.anchorPending)]
    .filter((part): part is string => part !== null)
    .join(' · ');
}
