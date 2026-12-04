// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A running turn as the steps it has taken, the time it has run and the line it folds into when its reply lands
// ABOUTME: One reducer for the chat UI; a step's words are the key the server sent, the client only paints them

import type { AwaitingReply, Message, TurnProgress } from '@pierre/shared-types';

import { replyLandedSince } from './conversation';
import { countKey, type CountKeys } from './plural';
import type { TranslatableText } from './text';

/** How long a turn runs before its indicator shows the time it has taken. */
export const TURN_ELAPSED_AFTER_MS = 10_000;

/** How long a turn runs before its indicator says the athlete may leave. */
export const TURN_SAFE_TO_LEAVE_AFTER_MS = 45_000;

/** How often a client re-reads a thread the server says is still being answered. */
export const AWAITING_REPLY_POLL_MS = 4_000;

/** The ACP tool-call states that mean the call has not finished yet. */
const TOOL_RUNNING_STATES: ReadonlySet<string> = new Set(['Pending', 'InProgress']);

/**
 * The state a started tool call ends in when it never ran after all — the
 * server's safety check blocked it, or parked it for the athlete to confirm.
 * Not an ACP state: the platform's own tool loops report it.
 */
const TOOL_NOT_RUN = 'NotRun';

/** Stage status the server reports as a stage is entered. */
const STAGE_STARTED = 'started';

/** The stage in which the server reads the question and builds the prompt. */
const PROMPT_ASSEMBLY_STAGE = 'prompt_assembly';

/**
 * Catalogue keys of the turn's own phases, and of the step a tool call reads
 * as when its frame names none the client can use.
 *
 * What a tool call does for the athlete is the server's to say: each tool
 * `progress` frame carries its step key (`step`), and a finished turn's
 * telemetry the keys of every call it ran (`tool_steps`), from the one table
 * in `crates/pierre-tool-runtime/src/turn_step.rs` (carnet#1887). No client
 * maps a tool name to a step.
 */
export const TURN_STEP_KEYS = {
  thinking: 'chat.turn.step.thinking',
  readingQuestion: 'chat.turn.step.readingQuestion',
  analysing: 'chat.turn.step.analysing',
  writing: 'chat.turn.step.writing',
  lookingUp: 'chat.turn.step.lookingUp',
} as const;

/** The namespace every step key the server sends lives in. */
const TURN_STEP_NAMESPACE = 'chat.turn.step.';

/** The other words the indicator and the folded line are made of. */
export const TURN_TRAIL_KEYS = {
  elapsedSeconds: 'chat.turn.elapsedSeconds',
  elapsedMinutes: 'chat.turn.elapsedMinutes',
  elapsedHours: 'chat.turn.elapsedHours',
  safeToLeave: 'chat.turn.safeToLeave',
  foldedOne: 'chat.turn.foldedOne',
  foldedN: 'chat.turn.foldedN',
  foldedNoSteps: 'chat.turn.foldedNoSteps',
  showSteps: 'chat.turn.showSteps',
  hideSteps: 'chat.turn.hideSteps',
  stepDone: 'chat.turn.stepDone',
  stepsLabel: 'chat.turn.stepsLabel',
  tabTitle: 'chat.turn.tabTitle',
} as const;

/** The folded line's step count, singular and plural; both forms interpolate `{{count}}`. */
export const TURN_FOLDED_KEYS: CountKeys = {
  one: TURN_TRAIL_KEYS.foldedOne,
  many: TURN_TRAIL_KEYS.foldedN,
};

/**
 * The words of a tool call, from the step key the server sent with it.
 *
 * A frame from a server that names no step, or a key outside the step
 * namespace, reads as the generic "looking things up" — never as the tool's
 * own name.
 */
export function stepLabel(step: string | null | undefined): TranslatableText {
  return {
    key: typeof step === 'string' && step.startsWith(TURN_STEP_NAMESPACE) ? step : TURN_STEP_KEYS.lookingUp,
  };
}

/** One tool call the turn made. */
export interface TurnStep {
  /** The call's protocol id; unique within the turn. */
  id: string;
  /** What the step does, as a catalogue key. */
  label: TranslatableText;
  /** Whether the call has finished — completed, failed or cancelled alike. */
  done: boolean;
}

/** What the turn is doing between tool calls, or before the first. */
export type TurnPhase = 'readingQuestion' | 'thinking' | 'writing';

/** A turn in flight, or one that just ended, as its steps and its clock. */
export interface TurnTrail {
  /** When the turn started (epoch ms). */
  startedAt: number;
  /** The tool calls, in the order they started. */
  steps: TurnStep[];
  /** What the turn is doing when no tool call is running. */
  phase: TurnPhase;
  /** When the reply landed (epoch ms); `null` while the turn runs. */
  finishedAt: number | null;
}

/** Something that happened to a turn while it ran. */
export type TurnTrailEvent =
  /** A progress frame arrived on the turn's stream. */
  | { type: 'progress'; progress: TurnProgress }
  /** The reply's first words arrived: the agent is writing. */
  | { type: 'prose' }
  /**
   * The words streamed so far were taken back — they preceded a tool call,
   * or the reply is being written again: the agent is thinking once more.
   */
  | { type: 'retract' }
  /**
   * The turn ended at `at`. `toolSteps` is the finished turn's own record of
   * the calls it ran, as their step keys (`telemetry.tool_steps`), which may
   * name calls no progress frame announced — a runner that streams no tool
   * frames.
   */
  | { type: 'finished'; at: number; toolSteps?: readonly string[] };

/** A turn that started at `at` and has done nothing yet. */
export function startTurnTrail(at: number): TurnTrail {
  return { startedAt: at, steps: [], phase: 'thinking', finishedAt: null };
}

function applyProgress(trail: TurnTrail, progress: TurnProgress): TurnTrail {
  if (progress.kind === 'stage') {
    // Only the question-reading stage says something the athlete can follow;
    // every other stage is the model thinking, which is the default phase.
    if (progress.status !== STAGE_STARTED) return trail;
    const phase: TurnPhase = progress.title === PROMPT_ASSEMBLY_STAGE ? 'readingQuestion' : 'thinking';
    return phase === trail.phase ? trail : { ...trail, phase };
  }
  const index = trail.steps.findIndex(step => step.id === progress.id);
  if (progress.status === TOOL_NOT_RUN) {
    // A call that never ran is not a step the turn took: it leaves the trail
    // rather than being checked off.
    if (index === -1) return trail;
    return { ...trail, steps: trail.steps.filter(step => step.id !== progress.id) };
  }
  const done = !TOOL_RUNNING_STATES.has(progress.status);
  if (index === -1) {
    const step: TurnStep = { id: progress.id, label: stepLabel(progress.step), done };
    // A tool call means the question has been read; between calls the
    // model is thinking again.
    return { ...trail, steps: [...trail.steps, step], phase: 'thinking' };
  }
  const existing = trail.steps[index];
  if (existing.done === done) return trail;
  const steps = trail.steps.slice();
  steps[index] = { ...existing, done };
  return { ...trail, steps };
}

/** The tool calls a finished turn ran that no progress frame announced, as done steps. */
function unannouncedSteps(steps: readonly TurnStep[], toolSteps: readonly string[]): TurnStep[] {
  if (toolSteps.length <= steps.length) return [];
  return toolSteps.slice(steps.length).map((step, index) => ({
    id: `called-${steps.length + index}`,
    label: stepLabel(step),
    done: true,
  }));
}

/**
 * The trail after `event`.
 *
 * A tool call is added when it starts and checked off when it ends, whatever
 * way it ended — unless it ends never having run, which takes it off the
 * trail. The phase between calls is thinking, never a reset to the first
 * line. The finished turn closes every step.
 */
export function reduceTurnTrail(trail: TurnTrail, event: TurnTrailEvent): TurnTrail {
  if (trail.finishedAt !== null) return trail;
  switch (event.type) {
    case 'progress':
      return applyProgress(trail, event.progress);
    case 'prose':
      return trail.phase === 'writing' ? trail : { ...trail, phase: 'writing' };
    case 'retract':
      return trail.phase === 'writing' ? { ...trail, phase: 'thinking' } : trail;
    case 'finished': {
      const closed = trail.steps.map(step => (step.done ? step : { ...step, done: true }));
      return {
        ...trail,
        steps: [...closed, ...unannouncedSteps(closed, event.toolSteps ?? [])],
        finishedAt: Math.max(event.at, trail.startedAt),
      };
    }
  }
}

/**
 * One thread's trails: the running turn's, and those its replies fold into.
 *
 * `finished` is keyed by the assistant message each trail led to, and is kept
 * for the session only — the steps are not persisted, so a reload folds
 * nothing.
 */
export interface TurnTrails {
  /** The running turn's trail; `null` when no turn streams on this client. */
  live: TurnTrail | null;
  /** Finished trails, keyed by the reply they led to. */
  finished: ReadonlyMap<string, TurnTrail>;
}

/** What moves a thread's trails. Instants are passed in, so the reducer stays pure. */
export type TurnTrailsAction =
  | { type: 'begin'; at: number }
  | { type: 'event'; event: TurnTrailEvent }
  | { type: 'finish'; at: number; replyId: string | null; toolSteps?: readonly string[] }
  | { type: 'reset' };

/** A thread with no turn running and nothing folded. */
export const EMPTY_TURN_TRAILS: TurnTrails = { live: null, finished: new Map() };

/**
 * Move a thread's trails — the one state machine the thread hook holds.
 *
 * An event or a finish with no live turn changes nothing. A finish with the
 * reply's id closes the trail and keeps it to fold above that reply; without
 * one (a failure, a stop with nothing written) the trail is dropped. `reset`
 * forgets every trail, for when another thread opens. An action that changes
 * nothing returns the same state, so a hook re-renders only on a change.
 */
export function reduceTurnTrails(state: TurnTrails, action: TurnTrailsAction): TurnTrails {
  switch (action.type) {
    case 'begin':
      return { ...state, live: startTurnTrail(action.at) };
    case 'event': {
      if (state.live === null) return state;
      const live = reduceTurnTrail(state.live, action.event);
      return live === state.live ? state : { ...state, live };
    }
    case 'finish': {
      if (state.live === null) return state;
      if (action.replyId === null) return { ...state, live: null };
      const closed = reduceTurnTrail(state.live, {
        type: 'finished',
        at: action.at,
        toolSteps: action.toolSteps,
      });
      return { live: null, finished: new Map(state.finished).set(action.replyId, closed) };
    }
    case 'reset':
      return state.live === null && state.finished.size === 0 ? state : EMPTY_TURN_TRAILS;
  }
}

/** The step running now: the newest unfinished tool call, if any. */
export function runningStep(trail: TurnTrail): TurnStep | null {
  for (let i = trail.steps.length - 1; i >= 0; i -= 1) {
    if (!trail.steps[i].done) return trail.steps[i];
  }
  return null;
}

/**
 * The line that names what the turn is doing now.
 *
 * A running tool names itself; otherwise the phase does, and once a tool has
 * finished, thinking reads as analysing what it brought back.
 */
export function turnCurrentLine(trail: TurnTrail): TranslatableText {
  const running = runningStep(trail);
  if (running) return running.label;
  if (trail.phase === 'writing') return { key: TURN_STEP_KEYS.writing };
  if (trail.phase === 'readingQuestion' && trail.steps.length === 0) {
    return { key: TURN_STEP_KEYS.readingQuestion };
  }
  return { key: trail.steps.length > 0 ? TURN_STEP_KEYS.analysing : TURN_STEP_KEYS.thinking };
}

/** The finished tool calls, oldest first — the checked part of the trail. */
export function doneSteps(trail: TurnTrail): TurnStep[] {
  return trail.steps.filter(step => step.done);
}

/** How long the turn has run at `now`, never negative (a server clock ahead of ours). */
export function turnElapsedMs(startedAt: number, now: number): number {
  return Math.max(0, now - startedAt);
}

/**
 * A duration as the indicator prints it — "14 s", "2 min 14 s", "1 h 05 min".
 *
 * Catalogue keys rather than `Intl` unit formatting, which not every
 * JavaScript engine carries (adopted for the former React Native app).
 */
export function formatTurnDuration(ms: number): TranslatableText {
  const totalSeconds = Math.floor(Math.max(0, ms) / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return { key: TURN_TRAIL_KEYS.elapsedHours, params: { hours, minutes } };
  if (minutes > 0) return { key: TURN_TRAIL_KEYS.elapsedMinutes, params: { minutes, seconds } };
  return { key: TURN_TRAIL_KEYS.elapsedSeconds, params: { seconds } };
}

/** What the live indicator shows besides its steps, at `elapsedMs` into the turn. */
export interface TurnIndicator {
  /** The time the turn has run, once it is long enough to be worth saying. */
  elapsed: TranslatableText | null;
  /** The note that the athlete may leave and find the reply here. */
  safeToLeave: TranslatableText | null;
}

/** The indicator's timer and note at `elapsedMs` into a turn. */
export function turnIndicator(elapsedMs: number): TurnIndicator {
  return {
    elapsed: elapsedMs >= TURN_ELAPSED_AFTER_MS ? formatTurnDuration(elapsedMs) : null,
    safeToLeave: elapsedMs >= TURN_SAFE_TO_LEAVE_AFTER_MS ? { key: TURN_TRAIL_KEYS.safeToLeave } : null,
  };
}

/** The one line a finished turn folds into above its reply. */
export interface FoldedTrail {
  /** The line's key; its `duration` param is the resolved {@link FoldedTrail.duration}. */
  line: TranslatableText;
  /** How long the turn took, to resolve and pass as the line's `duration`. */
  duration: TranslatableText;
  /** The steps the line expands into. */
  steps: TurnStep[];
}

/**
 * What a finished turn folds into, or `null` when it is not worth a line —
 * a quick answer that called no tool.
 *
 * A turn with no step reads `foldedNoSteps`; otherwise [`countKey`] picks the
 * step count's form in `language`.
 */
export function foldTurnTrail(trail: TurnTrail, language: string | undefined): FoldedTrail | null {
  if (trail.finishedAt === null) return null;
  const tookMs = trail.finishedAt - trail.startedAt;
  const steps = doneSteps(trail);
  if (steps.length === 0 && tookMs < TURN_ELAPSED_AFTER_MS) return null;
  const count = steps.length;
  const key = count === 0 ? TURN_TRAIL_KEYS.foldedNoSteps : countKey(count, language, TURN_FOLDED_KEYS);
  return { line: { key, params: { count } }, duration: formatTurnDuration(tookMs), steps };
}

/**
 * When the reply the server says it is still writing was asked for (epoch
 * ms), or `null` when nothing is awaited.
 *
 * The flag is the server's, but the client may already hold the answer — a
 * re-read that raced the reply, or a cache the live turn wrote — so a reply
 * after the question in `transcript` settles it whatever the flag says.
 */
export function awaitedSince(
  awaiting: AwaitingReply | null | undefined,
  transcript: readonly Pick<Message, 'id' | 'role'>[],
): number | null {
  if (!awaiting) return null;
  const questionAt = transcript.findIndex(row => row.id === awaiting.question_id);
  if (questionAt !== -1) {
    const heldBefore = new Set(transcript.slice(0, questionAt).map(row => row.id));
    if (replyLandedSince(transcript, heldBefore)) return null;
  }
  const askedAt = Date.parse(awaiting.asked_at);
  return Number.isNaN(askedAt) ? null : askedAt;
}
