// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: A user's routines on both clients — each one's name, schedule and last run in words, the limit they stand against, and the edit a sheet sends (carnet#1793)
// ABOUTME: Pure over the client's own t(): the list is parsed where it comes in, a row this build cannot draw is left out, and a change is the list the server will answer

import { instantMs } from '@pierre/shared-types';
import type {
  RoutineDay,
  RoutineEvent,
  RoutineItem,
  RoutineKind,
  RoutineList,
  RoutineRunOutcome,
  RoutineScope,
  RoutineSport,
  RoutineState,
  RoutineSubject,
  RoutineTriggerKind,
  RoutineUpdate,
} from '@pierre/shared-types';
import { apiErrorStatus, refusalCode, refusalReason } from './apiError';
import { BRIEF_HOURS, briefHourLabel } from './coachBrief';
import type { Translate } from './homeFormat';

/** The week as a routine's days are listed: Monday first, as the server orders them. */
export const ROUTINE_DAYS: readonly RoutineDay[] = ['mon', 'tue', 'wed', 'thu', 'fri', 'sat', 'sun'];

/** Every hour a routine can run at, earliest first: 05 through 23, the brief's own range. */
export const ROUTINE_HOURS: readonly number[] = BRIEF_HOURS;

/** How long what a user-built routine does may be, in characters once its whitespace is collapsed. */
export const ROUTINE_INSTRUCTION_MIN = 10;
export const ROUTINE_INSTRUCTION_MAX = 500;

/** The longest name a user-built routine may carry. */
export const ROUTINE_TITLE_MAX = 60;

/** The shortest activity a routine that runs after one may ask for, in minutes. */
export const ROUTINE_EVENT_MINUTES_MIN = 10;
export const ROUTINE_EVENT_MINUTES_MAX = 600;

/** The sports a routine that runs after an activity may be about, as its sheet lists them. */
export const ROUTINE_SPORTS: readonly RoutineSport[] = ['running', 'cycling', 'swimming'];

/** The catalogue keys the Routines section reads, in one table for web and mobile. */
export const ROUTINE_KEYS = {
  title: 'routines.settings.title',
  description: 'routines.settings.description',
  activeCount: 'routines.settings.activeCount',
  loading: 'routines.settings.loading',
  loadFailed: 'routines.settings.loadFailed',
  retry: 'routines.settings.retry',
  empty: 'routines.settings.empty',
  emptyCoach: 'routines.settings.emptyCoach',
  emptyLink: 'routines.settings.emptyLink',
  zone: 'routines.settings.zone',
  untitled: 'routines.settings.name.untitled',
  stateActive: 'routines.settings.state.active',
  statePaused: 'routines.settings.state.paused',
  stateOff: 'routines.settings.state.off',
  schedule: 'routines.settings.schedule',
  everyDay: 'routines.settings.days.everyDay',
  weekdays: 'routines.settings.days.weekdays',
  weekends: 'routines.settings.days.weekends',
  asks: 'routines.settings.asks',
  lastRunNever: 'routines.settings.lastRun.never',
  whenToday: 'routines.settings.when.today',
  whenYesterday: 'routines.settings.when.yesterday',
  whenDate: 'routines.settings.when.date',
  toggle: 'routines.settings.toggle',
  editLabel: 'routines.settings.editLabel',
  limitReached: 'routines.settings.limitReached',
  saveFailed: 'routines.settings.saveFailed',
  editorTitle: 'routines.settings.editor.title',
  nameLabel: 'routines.settings.editor.nameLabel',
  daysLabel: 'routines.settings.editor.daysLabel',
  hourLabel: 'routines.settings.editor.hourLabel',
  instructionLabel: 'routines.settings.editor.instructionLabel',
  instructionHint: 'routines.settings.editor.instructionHint',
  coachInstructionHint: 'routines.settings.editor.coachInstructionHint',
  aboutLabel: 'routines.settings.editor.aboutLabel',
  aboutAthlete: 'routines.settings.about.athlete',
  aboutRoster: 'routines.settings.about.roster',
  aboutFormerAthlete: 'routines.settings.about.formerAthlete',
  pushLabel: 'routines.settings.editor.pushLabel',
  noDay: 'routines.settings.editor.noDay',
  instructionLength: 'routines.settings.editor.instructionLength',
  sportLabel: 'routines.settings.editor.sportLabel',
  minLabel: 'routines.settings.editor.minLabel',
  anySport: 'routines.settings.editor.anySport',
  minRange: 'routines.settings.editor.minRange',
  briefMore: 'routines.settings.editor.briefMore',
  builtIn: 'routines.settings.editor.builtIn',
  delete: 'routines.settings.editor.delete',
  deleteTitle: 'routines.settings.delete.title',
  deleteBody: 'routines.settings.delete.body',
  deleteFailed: 'routines.settings.deleteFailed',
  deleted: 'routines.settings.deleted',
  baselinePaused: 'routines.settings.baseline.paused',
  baselineStandingBy: 'routines.settings.baseline.standingBy',
  baselinePointer: 'routines.settings.baseline.pointer',
  baselineDeleteConfirm: 'routines.settings.baseline.deleteConfirm',
} as const;

/** What each sport is called in the sheet's picker. */
export const ROUTINE_SPORT_NAME_KEY: Record<RoutineSport, string> = {
  running: 'routines.settings.editor.sportRunning',
  cycling: 'routines.settings.editor.sportCycling',
  swimming: 'routines.settings.editor.sportSwimming',
};

/**
 * When a routine that runs after an activity runs: one whole sentence per
 * sport, with and without a shortest activity, so no language has to agree
 * an article with a sport's name.
 */
export const ROUTINE_EVENT_KEY: Record<RoutineSport | 'any', { plain: string; timed: string }> = {
  any: { plain: 'routines.settings.event.any', timed: 'routines.settings.event.anyMin' },
  running: { plain: 'routines.settings.event.running', timed: 'routines.settings.event.runningMin' },
  cycling: { plain: 'routines.settings.event.cycling', timed: 'routines.settings.event.cyclingMin' },
  swimming: { plain: 'routines.settings.event.swimming', timed: 'routines.settings.event.swimmingMin' },
};

/** What each built-in is called; a user-built routine carries its own title. */
export const ROUTINE_BUILT_IN_NAME_KEY: Record<Exclude<RoutineKind, 'custom'>, string> = {
  check_in: 'routines.settings.name.checkIn',
  morning_brief: 'routines.settings.name.morningBrief',
  baseline_nudge: 'routines.settings.name.baselineNudge',
};

/** What each built-in does, where a user-built routine shows its instruction. */
export const ROUTINE_BUILT_IN_ABOUT_KEY: Record<Exclude<RoutineKind, 'custom'>, string> = {
  check_in: 'routines.settings.about.checkIn',
  morning_brief: 'routines.settings.about.morningBrief',
  baseline_nudge: 'routines.settings.about.baselineNudge',
};

/**
 * The line each run outcome reads under. A withheld reply and an empty run
 * are one thing to the owner: it ran and had nothing to report.
 *
 * A held run reads under the brief's own "Held back at {{time}}", which gives
 * no reason: the list is not told why a gate held a run (quiet hours, a
 * conversation under way, the day's cap on unprompted posts, a window that
 * closed), so a line naming one of them would be false for the others.
 */
export const ROUTINE_LAST_RUN_KEY: Record<RoutineRunOutcome, string> = {
  posted: 'routines.settings.lastRun.posted',
  empty: 'routines.settings.lastRun.empty',
  withheld: 'routines.settings.lastRun.empty',
  held: 'coachHome.brief.status_held',
  skipped: 'routines.settings.lastRun.skipped',
};

const KINDS: readonly RoutineKind[] = ['check_in', 'morning_brief', 'custom', 'baseline_nudge'];
const TRIGGERS: readonly RoutineTriggerKind[] = ['schedule', 'activity'];
const STATES: readonly RoutineState[] = ['active', 'paused'];
const SCOPES: readonly RoutineScope[] = ['me', 'athlete', 'roster'];
const OUTCOMES = Object.keys(ROUTINE_LAST_RUN_KEY) as readonly RoutineRunOutcome[];
const CONTROLS = ['pause', 'resume', 'days', 'hour', 'instruction', 'push', 'delete'] as const;

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object';
}

/** Whether a value names the athlete a routine is about. */
function isRoutineSubject(value: unknown): value is RoutineSubject {
  return isRecord(value) && typeof value.athlete_user_id === 'string' && typeof value.name === 'string';
}

/** Whether a value is the filter of a routine that runs after an activity. */
function isRoutineEvent(value: unknown): value is RoutineEvent {
  return (
    isRecord(value) &&
    (value.sport === null || ROUTINE_SPORTS.includes(value.sport as RoutineSport)) &&
    (value.min_minutes === null || typeof value.min_minutes === 'number')
  );
}

/**
 * Whether one row is a routine this client can draw: a kind, state and
 * outcome it has words for, days it knows, and every control answered. A
 * row that says what makes it run must say one this client knows: a
 * schedule with its hour, or an activity with its filter.
 */
export function isRoutineItem(value: unknown): value is RoutineItem {
  if (!isRecord(value)) return false;
  const trigger = value.trigger ?? 'schedule';
  if (!TRIGGERS.includes(trigger as RoutineTriggerKind)) return false;
  const whenOk = trigger === 'activity' ? isRoutineEvent(value.event) : typeof value.hour === 'number';
  const run = value.last_run;
  const runOk =
    run === null ||
    (isRecord(run) && typeof run.ran_at === 'string' && OUTCOMES.includes(run.outcome as RoutineRunOutcome));
  const controls = value.controls;
  return (
    typeof value.id === 'string' &&
    KINDS.includes(value.kind as RoutineKind) &&
    STATES.includes(value.state as RoutineState) &&
    (value.title === null || typeof value.title === 'string') &&
    Array.isArray(value.days) &&
    value.days.every((day) => ROUTINE_DAYS.includes(day as RoutineDay)) &&
    whenOk &&
    typeof value.zone === 'string' &&
    (value.instruction === null || typeof value.instruction === 'string') &&
    isRecord(controls) &&
    CONTROLS.every((control) => typeof controls[control] === 'boolean') &&
    runOk
  );
}

/**
 * The list an answer carries, or null when it is not one (the HTML page a
 * proxy answers an unknown route with, a server that predates the route).
 * A row this build cannot draw — a kind a newer server added — is left out
 * and the rest stands, as the server itself skips a row it does not know.
 * A row from a server that predates activity routines says nothing of what
 * makes it run: it is a scheduled one, and is read as such. One from a
 * server that predates routines about athletes names no subject: it is read
 * as naming none. One from a server that predates the unusual-break routine
 * says nothing of standing by, nor of whether one is available: both read
 * as no.
 */
export function parseRoutineList(value: unknown): RoutineList | null {
  if (!isRecord(value) || !Array.isArray(value.routines)) return null;
  if (typeof value.active_custom !== 'number' || typeof value.max_active_custom !== 'number') return null;
  return {
    routines: value.routines.filter(isRoutineItem).map((routine) => ({
      ...routine,
      scope: SCOPES.includes(routine.scope) ? routine.scope : 'me',
      subject: isRoutineSubject(routine.subject) ? routine.subject : null,
      trigger: routine.trigger ?? 'schedule',
      event: routine.event ?? null,
      controls: { ...routine.controls, event: routine.controls.event ?? false },
      standing_by: routine.standing_by === true,
    })),
    active_custom: value.active_custom,
    max_active_custom: value.max_active_custom,
    baseline_available: value.baseline_available === true,
  };
}

/** A routine's name: its own title, or what its built-in kind is called. */
export function routineTitle(t: Translate, routine: Pick<RoutineItem, 'kind' | 'title'>): string {
  const own = routine.title?.trim();
  if (own) return own;
  return t(routine.kind === 'custom' ? ROUTINE_KEYS.untitled : ROUTINE_BUILT_IN_NAME_KEY[routine.kind]);
}

/** What a routine does: its instruction, or what its built-in kind is for. */
export function routineAbout(t: Translate, routine: Pick<RoutineItem, 'kind' | 'instruction'>): string | null {
  if (routine.kind !== 'custom') return t(ROUTINE_BUILT_IN_ABOUT_KEY[routine.kind]);
  return routine.instruction;
}

/** Whether a routine is the unusual-break routine, whose active row is its owner's consent. */
export function isBaselineNudge(routine: Pick<RoutineItem, 'kind'>): boolean {
  return routine.kind === 'baseline_nudge';
}

/**
 * What the unusual-break routine says of itself beyond its state: that it is
 * paused and reads nothing, with the one way to turn it back on (asking the
 * agent, since a new card is what grants it), or that it is on hold while
 * its owner shares their training with a human coach. Null for a routine
 * that is on and reading, and for every other kind.
 */
export function routineConsentNote(t: Translate, routine: Pick<RoutineItem, 'kind' | 'state' | 'standing_by'>): string | null {
  if (!isBaselineNudge(routine)) return null;
  if (routine.state === 'paused') return t(ROUTINE_KEYS.baselinePaused);
  return routine.standing_by ? t(ROUTINE_KEYS.baselineStandingBy) : null;
}

/**
 * What deleting a routine does, as its confirmation says it: the
 * unusual-break routine stops reading its owner's pattern; any other stops
 * running and loses its history.
 */
export function routineDeleteWords(t: Translate, routine: Pick<RoutineItem, 'kind'>): string {
  return t(isBaselineNudge(routine) ? ROUTINE_KEYS.baselineDeleteConfirm : ROUTINE_KEYS.deleteBody);
}

/**
 * Who a routine a human coach built is about: "About Alex Tremblay", "About
 * your athletes", or that its athlete is no longer on their roster. Null for
 * a routine about its owner and for a built-in, which say nothing of it.
 *
 * It says who, never what they share: an athlete on the roster is named
 * whether or not the routine can read them.
 */
export function routineAboutWords(t: Translate, routine: Pick<RoutineItem, 'kind' | 'scope' | 'subject'>): string | null {
  if (routine.kind !== 'custom') return null;
  if (routine.scope === 'roster') return t(ROUTINE_KEYS.aboutRoster);
  if (routine.scope !== 'athlete') return null;
  const name = routine.subject?.name.trim();
  return name ? t(ROUTINE_KEYS.aboutAthlete, { name }) : t(ROUTINE_KEYS.aboutFormerAthlete);
}

/**
 * The hint under what a routine does: a routine about athletes reads what
 * they share with its owner, any other reads its owner's own data.
 */
export function routineInstructionHintKey(routine: Pick<RoutineItem, 'scope'>): string {
  return routine.scope === 'me' ? ROUTINE_KEYS.instructionHint : ROUTINE_KEYS.coachInstructionHint;
}

/** Whether a list is a human coach's: every coach has the brief, and nobody else does. */
export function listIsCoachs(list: Pick<RoutineList, 'routines'>): boolean {
  return list.routines.some((routine) => routine.kind === 'morning_brief');
}

/** 2024-01-01 was a Monday: the reference week a weekday's name is read from. */
const REFERENCE_MONDAY_MS = Date.UTC(2024, 0, 1);
const MS_PER_DAY = 86_400_000;

/** A weekday's name in the reader's language: `short` in a schedule, `long` as a control's name. */
export function routineDayName(day: RoutineDay, language: string, width: 'short' | 'long'): string {
  const at = new Date(REFERENCE_MONDAY_MS + ROUTINE_DAYS.indexOf(day) * MS_PER_DAY);
  return new Intl.DateTimeFormat(language, { weekday: width, timeZone: 'UTC' }).format(at);
}

/** A routine's days in week order, whatever order they came in. */
function orderedDays(days: readonly RoutineDay[]): RoutineDay[] {
  return ROUTINE_DAYS.filter((day) => days.includes(day));
}

/**
 * The days a routine runs on: every day, weekdays, weekends, or the days by
 * their short names in week order.
 */
export function routineDaysWords(t: Translate, language: string, days: readonly RoutineDay[]): string {
  const set = orderedDays(days);
  const key = set.join(' ');
  if (set.length === ROUTINE_DAYS.length) return t(ROUTINE_KEYS.everyDay);
  if (key === 'mon tue wed thu fri') return t(ROUTINE_KEYS.weekdays);
  if (key === 'sat sun') return t(ROUTINE_KEYS.weekends);
  return set.map((day) => routineDayName(day, language, 'short')).join(', ');
}

/** When a scheduled routine runs: its days and its hour, as `HH:00`. */
export function routineScheduleWords(
  t: Translate,
  language: string,
  routine: { days: readonly RoutineDay[]; hour: number },
): string {
  return t(ROUTINE_KEYS.schedule, {
    days: routineDaysWords(t, language, routine.days),
    time: briefHourLabel(routine.hour),
  });
}

/** When a routine that runs after an activity runs: "After every ride of 90 min or more". */
export function routineEventWords(t: Translate, event: RoutineEvent): string {
  const keys = ROUTINE_EVENT_KEY[event.sport ?? 'any'];
  return event.min_minutes === null ? t(keys.plain) : t(keys.timed, { minutes: event.min_minutes });
}

/**
 * When a routine runs, whatever makes it run: after which activities, or on
 * which days at which hour. Null for a row that says neither, which the list
 * then draws without the line.
 */
export function routineWhenWords(
  t: Translate,
  language: string,
  routine: Pick<RoutineItem, 'trigger' | 'event' | 'days' | 'hour'>,
): string | null {
  if (routine.trigger === 'activity') return routine.event === null ? null : routineEventWords(t, routine.event);
  return routine.hour === null ? null : routineScheduleWords(t, language, { days: routine.days, hour: routine.hour });
}

/**
 * A formatter on the routine's own zone, the one its hour is read on. A zone
 * this runtime does not know falls back to the device's, rather than failing
 * the row.
 */
function zoned(language: string, zone: string, options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  try {
    return new Intl.DateTimeFormat(language, { ...options, timeZone: zone });
  } catch (error) {
    if (error instanceof RangeError) return new Intl.DateTimeFormat(language, options);
    throw error;
  }
}

/** The civil day an instant falls on in a zone, as days since the epoch. */
function civilDayNumber(ms: number, zone: string): number {
  const parts = zoned('en-US', zone, { year: 'numeric', month: 'numeric', day: 'numeric' }).formatToParts(new Date(ms));
  const part = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Math.round(Date.UTC(part('year'), part('month') - 1, part('day')) / MS_PER_DAY);
}

const RUN_TIME: Intl.DateTimeFormatOptions = { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' };
const RUN_DATE: Intl.DateTimeFormatOptions = { day: 'numeric', month: 'short' };

/**
 * A routine's last run in words, on the routine's own zone: "Sent today at
 * 07:00", "Ran yesterday at 07:00: nothing to report", or that it has not run
 * yet. A held run says when and nothing more: "Held back at 07:00" today,
 * with its date after it on any other day. `now` is the reader's clock, in
 * milliseconds.
 */
export function routineLastRunWords(
  t: Translate,
  language: string,
  routine: Pick<RoutineItem, 'last_run' | 'zone'>,
  now: number,
): string {
  const run = routine.last_run;
  if (run === null) return t(ROUTINE_KEYS.lastRunNever);
  const ms = instantMs(run.ran_at);
  if (Number.isNaN(ms)) return t(ROUTINE_KEYS.lastRunNever);
  const time = zoned(language, routine.zone, RUN_TIME).format(new Date(ms));
  const daysAgo = civilDayNumber(now, routine.zone) - civilDayNumber(ms, routine.zone);
  if (run.outcome === 'held') {
    const date = zoned(language, routine.zone, RUN_DATE).format(new Date(ms));
    return t(ROUTINE_LAST_RUN_KEY.held, { time: daysAgo === 0 ? time : `${time}, ${date}` });
  }
  const when =
    daysAgo === 0
      ? t(ROUTINE_KEYS.whenToday, { time })
      : daysAgo === 1
        ? t(ROUTINE_KEYS.whenYesterday, { time })
        : t(ROUTINE_KEYS.whenDate, { time, date: zoned(language, routine.zone, RUN_DATE).format(new Date(ms)) });
  return t(ROUTINE_LAST_RUN_KEY[run.outcome], { when });
}

/** The user-built routines of a list: the ones the limit counts. */
export function customRoutines(list: RoutineList): RoutineItem[] {
  return list.routines.filter((routine) => routine.kind === 'custom');
}

/** Where the user stands against the limit: "2 of 3 active". */
export function routineActiveCountWords(t: Translate, list: Pick<RoutineList, 'active_custom' | 'max_active_custom'>): string {
  return t(ROUTINE_KEYS.activeCount, { active: list.active_custom, max: list.max_active_custom });
}

/** The zones a list's hours are read on: one, unless the server ever answers several. */
export function routineZones(routines: readonly Pick<RoutineItem, 'zone'>[]): string[] {
  return [...new Set(routines.map((routine) => routine.zone))];
}

/**
 * One routine as the server will answer a change, for showing it before the
 * answer lands: `paused` moves the state, and each field given replaces the
 * stored one.
 */
export function applyRoutineUpdate(routine: RoutineItem, update: RoutineUpdate): RoutineItem {
  return {
    ...routine,
    state: update.paused === undefined ? routine.state : update.paused ? 'paused' : 'active',
    days: update.days ?? routine.days,
    hour: update.hour ?? routine.hour,
    event: update.event ?? routine.event,
    instruction: update.instruction ?? routine.instruction,
    title: update.title ?? routine.title,
    push: update.push ?? routine.push,
  };
}

/** The count of active user-built routines a list holds. */
function activeCustom(routines: readonly RoutineItem[]): number {
  return routines.filter((routine) => routine.kind === 'custom' && routine.state === 'active').length;
}

/** The list with one routine replaced by `next`, and the active count read again from its rows. */
export function withRoutine(list: RoutineList, next: RoutineItem): RoutineList {
  const routines = list.routines.map((routine) => (routine.id === next.id ? next : routine));
  return { ...list, routines, active_custom: activeCustom(routines) };
}

/**
 * The list without one routine, and the active count read again from its
 * rows. Deleting the unusual-break routine makes one available again, unless
 * it was standing by: its owner then shares with a human coach.
 */
export function withoutRoutine(list: RoutineList, routineId: string): RoutineList {
  const removed = list.routines.find((routine) => routine.id === routineId);
  const routines = list.routines.filter((routine) => routine.id !== routineId);
  const baseline_available =
    removed !== undefined && isBaselineNudge(removed) ? !removed.standing_by : list.baseline_available;
  return { ...list, routines, active_custom: activeCustom(routines), baseline_available };
}

/**
 * Whether a refused change is the limit on active routines: a 409 that is
 * not the check-in's own refusal. The reason is read wherever the server
 * names it, and a bare 409 on a resume is read as the limit too.
 */
export function isRoutineLimitRefusal(error: unknown): boolean {
  if (apiErrorStatus(error) !== 409) return false;
  const named = refusalReason(error) ?? refusalCode(error);
  return named === undefined || named === 'routine_limit';
}

/** What an edit sheet holds while its owner changes a routine. */
export interface RoutineDraft {
  title: string;
  days: RoutineDay[];
  hour: number;
  /** The sport of the activities that run it; null for any. */
  sport: RoutineSport | null;
  /** The shortest activity as its field holds it: digits, or empty for any. */
  minMinutes: string;
  instruction: string;
  push: boolean;
}

/** The draft an edit sheet opens on: the routine as it stands. */
export function routineDraft(routine: RoutineItem): RoutineDraft {
  return {
    title: routine.title ?? '',
    days: orderedDays(routine.days),
    // An activity routine has no hour; the sheet never draws this one for it.
    hour: routine.hour ?? ROUTINE_HOURS[0],
    sport: routine.event?.sport ?? null,
    minMinutes: routine.event?.min_minutes?.toString() ?? '',
    instruction: routine.instruction ?? '',
    push: routine.push,
  };
}

/** The draft with one day switched on or off, in week order. */
export function withDay(days: readonly RoutineDay[], day: RoutineDay, on: boolean): RoutineDay[] {
  return ROUTINE_DAYS.filter((d) => (d === day ? on : days.includes(d)));
}

/** An instruction as the server counts it: whitespace collapsed, ends trimmed. */
export function collapseInstruction(instruction: string): string {
  return instruction.replace(/\s+/g, ' ').trim();
}

/** What keeps a draft from being saved; only the fields the routine lets its owner change are judged. */
export interface RoutineDraftProblems {
  noDay: boolean;
  /** The shortest activity is neither empty nor whole minutes in range. */
  minRange: boolean;
  instructionLength: boolean;
}

/**
 * The shortest activity a draft's field asks for: null for an empty field
 * (any length), `undefined` for anything that is not whole minutes in range.
 */
export function draftMinMinutes(text: string): number | null | undefined {
  const trimmed = text.trim();
  if (trimmed === '') return null;
  if (!/^\d{1,4}$/.test(trimmed)) return undefined;
  const minutes = Number(trimmed);
  return minutes >= ROUTINE_EVENT_MINUTES_MIN && minutes <= ROUTINE_EVENT_MINUTES_MAX ? minutes : undefined;
}

export function routineDraftProblems(routine: RoutineItem, draft: RoutineDraft): RoutineDraftProblems {
  const length = [...collapseInstruction(draft.instruction)].length;
  return {
    noDay: routine.controls.days && draft.days.length === 0,
    minRange: routine.controls.event && draftMinMinutes(draft.minMinutes) === undefined,
    instructionLength:
      routine.controls.instruction && (length < ROUTINE_INSTRUCTION_MIN || length > ROUTINE_INSTRUCTION_MAX),
  };
}

/**
 * The change a draft asks for: only the fields that moved, and only those
 * the routine's controls allow. An activity routine's filter is sent whole,
 * as the server replaces it whole. Empty when nothing changed. A name is the
 * owner's to change wherever the instruction is, and an emptied one is not
 * sent: the routine keeps the name it has.
 */
export function routineDraftUpdate(routine: RoutineItem, draft: RoutineDraft): RoutineUpdate {
  const update: RoutineUpdate = {};
  const { controls } = routine;
  if (controls.days && draft.days.join(' ') !== orderedDays(routine.days).join(' ')) update.days = draft.days;
  if (controls.hour && draft.hour !== routine.hour) update.hour = draft.hour;
  if (controls.event) {
    const minutes = draftMinMinutes(draft.minMinutes);
    const held = routine.event ?? { sport: null, min_minutes: null };
    // A field that does not read is a problem the sheet shows; it is never sent.
    if (minutes !== undefined && (draft.sport !== held.sport || minutes !== held.min_minutes)) {
      update.event = { sport: draft.sport, min_minutes: minutes };
    }
  }
  if (controls.instruction) {
    const instruction = collapseInstruction(draft.instruction);
    if (instruction !== collapseInstruction(routine.instruction ?? '')) update.instruction = instruction;
    const title = draft.title.trim();
    if (title !== '' && title !== (routine.title ?? '')) update.title = title;
  }
  if (controls.push && draft.push !== routine.push) update.push = draft.push;
  return update;
}
