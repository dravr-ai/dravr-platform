// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The wire types of `/api/routines` — every routine a user has, built in or built with the agent, and a change to one (carnet#1793)
// ABOUTME: `controls` says what each row allows, so a client never decides from the kind what it may offer

/**
 * What a routine is: the two built-ins, one the user built with the agent, or
 * the unusual-break routine (`baseline_nudge`), which exists only once its
 * owner turned it on from its card in chat. That active row is their consent
 * to the pattern it learns: pausing or deleting it withdraws it.
 */
export type RoutineKind = 'check_in' | 'morning_brief' | 'custom' | 'baseline_nudge';

/**
 * Who a routine is about: its owner, or, for one a human coach built, one
 * athlete they coach or every athlete on their roster.
 */
export type RoutineScope = 'me' | 'athlete' | 'roster';

/** The athlete an `athlete` routine is about. */
export interface RoutineSubject {
  athlete_user_id: string;
  /** Their roster name. */
  name: string;
}

export type RoutineState = 'active' | 'paused';

export type RoutineDay = 'mon' | 'tue' | 'wed' | 'thu' | 'fri' | 'sat' | 'sun';

/**
 * What makes a routine run: days at an hour, or each activity its owner
 * syncs that its `event` lets through. Fixed when the routine is made.
 */
export type RoutineTriggerKind = 'schedule' | 'activity';

/** A sport a routine that runs after an activity may be about. */
export type RoutineSport = 'running' | 'cycling' | 'swimming';

/** Which activities run an `activity` routine: both null is every one. */
export interface RoutineEvent {
  sport: RoutineSport | null;
  /** The shortest activity, 10 to 600 minutes: moving time for a ride or a road run, total time for any other. */
  min_minutes: number | null;
}

/**
 * What a routine's last firing did: it posted; its reply was `withheld` or it
 * found nothing (`empty`), both "nothing to report"; a gate `held` it; or it
 * was `skipped` for lack of anything to run on.
 */
export type RoutineRunOutcome = 'posted' | 'withheld' | 'empty' | 'held' | 'skipped';

/** A routine's last run. */
export interface RoutineLastRun {
  /** RFC 3339. */
  ran_at: string;
  outcome: RoutineRunOutcome;
}

/** What the caller may do to one routine. */
export interface RoutineControls {
  pause: boolean;
  resume: boolean;
  days: boolean;
  hour: boolean;
  /** Its sport and shortest activity can be changed: an `activity` routine's. */
  event: boolean;
  instruction: boolean;
  push: boolean;
  /** False for a built-in: it can be paused, never removed. */
  delete: boolean;
}

/** One routine of the caller's. */
export interface RoutineItem {
  id: string;
  kind: RoutineKind;
  /** Null for a built-in: the client names it from its kind. */
  title: string | null;
  scope: RoutineScope;
  /**
   * The athlete an `athlete` routine is about, while they are a live member
   * of a group the caller coaches; null otherwise. Never whether they share
   * anything: the roster already shows who is on it, and this says no more.
   */
  subject: RoutineSubject | null;
  state: RoutineState;
  trigger: RoutineTriggerKind;
  /** The activities that run it; null for a `schedule` routine. */
  event: RoutineEvent | null;
  /** Empty for an `activity` routine. */
  days: RoutineDay[];
  /** Owner-local hour, 5 to 23; null for an `activity` routine. */
  hour: number | null;
  /** IANA zone the hour is read on; "UTC" when the owner has set none. */
  zone: string;
  /** What a user-built routine does; null for a built-in. */
  instruction: string | null;
  /** It asks its owner a question, so it always posts. */
  asks: boolean;
  /** Its post also notifies. */
  push: boolean;
  controls: RoutineControls;
  last_run: RoutineLastRun | null;
  /** RFC 3339, or null while nothing is due (a paused routine, an `activity` one). */
  next_run: string | null;
  /**
   * The unusual-break routine is on and reading nothing, because its owner
   * shares their training with a human coach; it resumes when that sharing
   * ends. False for every other routine.
   */
  standing_by: boolean;
}

/** `GET /api/routines`: every routine, and where the caller stands against the limit. */
export interface RoutineList {
  routines: RoutineItem[];
  /** The caller's active user-built routines. */
  active_custom: number;
  /** The most that may be active at once. */
  max_active_custom: number;
  /**
   * The caller has no unusual-break routine and could ask their agent for
   * one: no human coach receives their training.
   */
  baseline_available: boolean;
}

/** `PATCH /api/routines/{id}`: only the fields given move. */
export interface RoutineUpdate {
  paused?: boolean;
  days?: RoutineDay[];
  hour?: number;
  /** An `activity` routine's filter, whole; refused on a `schedule` one. */
  event?: RoutineEvent;
  instruction?: string;
  title?: string;
  push?: boolean;
}

/**
 * `DELETE /api/routines/{id}`: `removed` is false for a built-in, which was
 * paused instead and comes back as `routine`.
 */
export interface RoutineRemoval {
  removed: boolean;
  routine: RoutineItem | null;
}
