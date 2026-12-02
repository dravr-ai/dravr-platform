// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The mocked `/api/routines` for the Routines section specs — a list that answers a change as the server does, the limit included (carnet#1793)
// ABOUTME: Kept apart from the spec so the design sweep can draw the same list; a coach's list adds routines about their athletes (carnet#1886)

import type { Page } from '@playwright/test';
import type { RoutineControls, RoutineItem, RoutineList, RoutineUpdate } from '@pierre/shared-types';

const CUSTOM: RoutineControls = { pause: true, resume: true, days: true, hour: true, event: false, instruction: true, push: true, delete: true };
const AFTER_ACTIVITY: RoutineControls = { ...CUSTOM, days: false, hour: false, event: true };
const BRIEF: RoutineControls = { pause: true, resume: true, days: false, hour: true, event: false, instruction: false, push: false, delete: false };
const CHECK_IN: RoutineControls = { pause: true, resume: false, days: false, hour: false, event: false, instruction: false, push: false, delete: false };
/** The unusual-break routine: a pause, an hour while it is on, a delete, and never a resume. */
const NUDGE: RoutineControls = { pause: true, resume: false, days: false, hour: true, event: false, instruction: false, push: false, delete: true };

/** A routine with the pause and resume its state allows, as the server answers them: one or the other, never both. */
function inState(routine: RoutineItem): RoutineItem {
  const active = routine.state === 'active';
  return { ...routine, controls: { ...routine.controls, pause: active, resume: !active && routine.controls.resume } };
}

const EVERY_DAY: RoutineItem['days'] = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];
const MAX_ACTIVE = 3;

/** An instant `hoursAgo` before now, so "today" and "yesterday" read true whenever the spec runs. */
function ago(hours: number): string {
  return new Date(Date.now() - hours * 3_600_000).toISOString();
}

function item(over: Partial<RoutineItem> & Pick<RoutineItem, 'id' | 'kind'>): RoutineItem {
  return inState({
    title: null,
    scope: 'me',
    subject: null,
    state: 'active',
    trigger: 'schedule',
    event: null,
    days: EVERY_DAY,
    hour: 7,
    zone: 'America/Toronto',
    instruction: null,
    asks: false,
    push: true,
    controls: CUSTOM,
    last_run: null,
    next_run: null,
    standing_by: false,
    ...over,
  });
}

/** A coach's list: the check-in, the brief, and three routines of their own, one paused and one that runs after an activity. */
export function populatedRoutines(): RoutineItem[] {
  return [
    item({ id: 'r-check-in', kind: 'check_in', days: ['mon', 'wed', 'fri'], controls: CHECK_IN, last_run: { ran_at: ago(3), outcome: 'posted' } }),
    item({ id: 'r-brief', kind: 'morning_brief', scope: 'roster', hour: 6, controls: BRIEF, last_run: { ran_at: ago(4), outcome: 'empty' } }),
    item({
      id: 'r-week',
      kind: 'custom',
      title: 'Sunday week review',
      days: ['sun'],
      hour: 18,
      instruction: 'Review my week: total hours, the hardest session, and how my sleep held up. Then ask me how my legs feel.',
      asks: true,
      last_run: { ran_at: ago(30), outcome: 'posted' },
    }),
    item({
      id: 'r-long-ride',
      kind: 'custom',
      title: 'Long ride fuelling check',
      state: 'paused',
      days: ['sat'],
      hour: 16,
      instruction: 'After my Saturday long ride, tell me whether I ate enough for its duration.',
      last_run: { ran_at: ago(24 * 9), outcome: 'held' },
    }),
    item({
      id: 'r-run-pace',
      kind: 'custom',
      title: 'Easy run check',
      trigger: 'activity',
      event: { sport: 'running', min_minutes: 30 },
      days: [],
      hour: null,
      instruction: 'Tell me whether I kept this run easy enough, from my heart rate.',
      controls: AFTER_ACTIVITY,
      last_run: { ran_at: ago(5), outcome: 'empty' },
    }),
  ];
}

/**
 * A human coach's list with routines about their athletes (carnet#1886): one
 * about an athlete on their roster, one about the roster, and one, paused,
 * whose athlete is no longer on it and so is not named.
 */
export function coachRoutines(): RoutineItem[] {
  return [
    ...populatedRoutines().filter((routine) => routine.kind !== 'custom'),
    item({
      id: 'r-alex',
      kind: 'custom',
      scope: 'athlete',
      subject: { athlete_user_id: 'u-alex', name: 'Alex Tremblay' },
      title: 'Alex’s week',
      days: ['mon'],
      hour: 7,
      instruction: 'Summarise Alex’s last seven days and tell me the one thing to raise with her.',
      last_run: { ran_at: ago(6), outcome: 'posted' },
    }),
    item({
      id: 'r-roster',
      kind: 'custom',
      scope: 'roster',
      title: 'Friday roster',
      days: ['fri'],
      hour: 16,
      instruction: 'Tell me who trained less than usual this week.',
      last_run: { ran_at: ago(26), outcome: 'skipped' },
    }),
    item({
      id: 'r-former',
      kind: 'custom',
      scope: 'athlete',
      subject: null,
      title: 'Morning load check',
      state: 'paused',
      days: ['tue', 'thu'],
      hour: 6,
      instruction: 'Tell me whether the load of the last three days is above their usual level.',
      last_run: { ran_at: ago(24 * 12), outcome: 'skipped' },
    }),
  ];
}

/**
 * A self-coached athlete's list with the unusual-break routine (carnet#1793):
 * on by default, or as `over` says (paused, or standing by while they share
 * with a human coach).
 */
export function nudgeRoutines(over: Partial<RoutineItem> = {}): RoutineItem[] {
  const hourMoves = (over.state ?? 'active') === 'active';
  return [
    ...builtInRoutines(),
    item({
      id: 'r-nudge',
      kind: 'baseline_nudge',
      hour: 9,
      controls: { ...NUDGE, hour: hourMoves },
      last_run: { ran_at: ago(2), outcome: 'empty' },
      ...over,
    }),
  ];
}

/** An athlete's list before they have built anything: the check-in alone. */
export function builtInRoutines(): RoutineItem[] {
  return populatedRoutines().filter((routine) => routine.kind === 'check_in');
}

function listOf(routines: RoutineItem[], selfCoached = false): RoutineList {
  return {
    routines,
    active_custom: routines.filter((routine) => routine.kind === 'custom' && routine.state === 'active').length,
    max_active_custom: MAX_ACTIVE,
    // One is on offer to an athlete no human coach reads, until they have one.
    baseline_available: selfCoached && !routines.some((routine) => routine.kind === 'baseline_nudge'),
  };
}

/** What the page sent, for a spec to assert on. */
export interface RoutineCalls {
  patched: { id: string; body: RoutineUpdate }[];
  deleted: string[];
}

/**
 * Serve `/api/routines` over a list held in memory: a PATCH answers the
 * routine with the change applied, a resume past the limit is refused with
 * 409 `routine_limit`, and a DELETE removes a user-built routine. The
 * unusual-break routine is paused and deleted as the server does it, and a
 * resume of it is refused with 409 `needs_card`. `selfCoached` says the
 * athlete could turn one on, so a list without one offers it.
 */
export async function mockRoutines(
  page: Page,
  start: RoutineItem[],
  cadence: string | null = 'three_per_week',
  selfCoached = false,
): Promise<RoutineCalls> {
  let routines = start;
  const calls: RoutineCalls = { patched: [], deleted: [] };
  const json = (status: number, body: unknown) => ({ status, contentType: 'application/json', body: JSON.stringify(body) });

  await page.route('**/api/me/check-in', (route) => route.fulfill(json(200, { cadence })));
  await page.route('**/api/routines', (route) => route.fulfill(json(200, listOf(routines, selfCoached))));
  await page.route('**/api/routines/*', async (route, request) => {
    const id = decodeURIComponent(new URL(request.url()).pathname.split('/').pop() ?? '');
    const current = routines.find((routine) => routine.id === id);
    if (current === undefined) return route.fulfill(json(404, { message: 'unknown routine' }));
    if (request.method() === 'DELETE') {
      calls.deleted.push(id);
      routines = routines.filter((routine) => routine.id !== id);
      return route.fulfill(json(200, { removed: true, routine: null }));
    }
    const body = request.postDataJSON() as RoutineUpdate;
    calls.patched.push({ id, body });
    if (body.paused === false && current.kind === 'custom' && listOf(routines).active_custom >= MAX_ACTIVE) {
      const active = listOf(routines).active_custom;
      return route.fulfill(
        json(409, { code: 'ResourceLocked', message: 'routine limit', details: { reason: 'routine_limit', active, max: MAX_ACTIVE } }),
      );
    }
    if (body.paused === false && current.kind === 'baseline_nudge') {
      return route.fulfill(json(409, { code: 'ResourceLocked', message: 'needs a card', details: { reason: 'needs_card' } }));
    }
    const customControls = current.trigger === 'activity' ? AFTER_ACTIVITY : CUSTOM;
    const builtInControls = current.kind === 'morning_brief' ? BRIEF : CHECK_IN;
    // Paused, the unusual-break routine has no hour to move: a new card turns it back on.
    const nudgeControls = { ...NUDGE, hour: body.paused === undefined ? current.state === 'active' : !body.paused };
    const kindControls =
      current.kind === 'custom' ? customControls : current.kind === 'baseline_nudge' ? nudgeControls : builtInControls;
    const next: RoutineItem = inState({
      ...current,
      controls: kindControls,
      state: body.paused === undefined ? current.state : body.paused ? 'paused' : 'active',
      days: body.days ?? current.days,
      hour: body.hour ?? current.hour,
      event: body.event ?? current.event,
      instruction: body.instruction ?? current.instruction,
      title: body.title ?? current.title,
      push: body.push ?? current.push,
    });
    routines = routines.map((routine) => (routine.id === id ? next : routine));
    return route.fulfill(json(200, next));
  });
  return calls;
}
