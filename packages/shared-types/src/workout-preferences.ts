// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's workout preferences wire shape — whether Dravr credits itself in the workouts it writes (carnet#2019)
// ABOUTME: With its parser and the default an athlete who chose nothing reads: the credit on

/**
 * Body of `GET /api/me/workout-preferences`, and the answer to a `PUT`: what
 * the athlete chose about the workouts Dravr writes to their provider
 * calendar, stored per user.
 */
export interface WorkoutPreferences {
  /**
   * Dravr credits itself (" · Dravr") in the name of a workout it writes to
   * the athlete's provider calendar. On until the athlete turns it off.
   */
  credit_dravr: boolean;
}

/**
 * Body of `PUT /api/me/workout-preferences`: the choices to change. The
 * server merges, so a field left out keeps what is stored.
 */
export type WorkoutPreferencesUpdate = Partial<WorkoutPreferences>;

/** What an athlete who chose nothing reads: the credit on. */
export const DEFAULT_WORKOUT_PREFERENCES: Readonly<WorkoutPreferences> = Object.freeze({
  credit_dravr: true,
});

/** Read a `/api/me/workout-preferences` body, or null when it is not one. */
export function parseWorkoutPreferences(body: unknown): WorkoutPreferences | null {
  if (typeof body !== 'object' || body === null || Array.isArray(body)) return null;
  const { credit_dravr: creditDravr } = body as Record<string, unknown>;
  if (typeof creditDravr !== 'boolean') return null;
  return { credit_dravr: creditDravr };
}
