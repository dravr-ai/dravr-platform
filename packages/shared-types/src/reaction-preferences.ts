// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The athlete's reaction choice wire shape — which workouts the agent reacts to when one syncs (carnet#2022)
// ABOUTME: Every activity, key sessions only, or off; with its parser and the default an athlete who chose nothing reads: key

/** Every choice, in the order it is offered. `off` is a real answer. */
export const REACTION_CHOICES = ['every', 'key', 'off'] as const;

/** Which of the athlete's workouts the agent reacts to when one syncs. */
export type ReactionChoice = (typeof REACTION_CHOICES)[number];

/**
 * Body of `GET /api/me/reactions`, of a `PUT`, and the answer to one: the
 * athlete's choice, stored per user.
 */
export interface ReactionPreferences {
  /** Every activity, key sessions only (long, hard, a race, or far off the plan), or none. */
  reactions: ReactionChoice;
}

/** What an athlete who chose nothing reads: key sessions only. */
export const DEFAULT_REACTION_CHOICE: ReactionChoice = 'key';

/** Whether `value` is one of the three choices. */
export function isReactionChoice(value: unknown): value is ReactionChoice {
  return typeof value === 'string' && (REACTION_CHOICES as readonly string[]).includes(value);
}

/** Read a `/api/me/reactions` body, or null when it is not one. */
export function parseReactionPreferences(body: unknown): ReactionPreferences | null {
  if (typeof body !== 'object' || body === null || Array.isArray(body)) return null;
  const { reactions } = body as Record<string, unknown>;
  if (!isReactionChoice(reactions)) return null;
  return { reactions };
}
