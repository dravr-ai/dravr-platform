// ABOUTME: Wire shapes of the athlete's own plan routes under /api/me/plan — the read, their agent's proposals, what « Envoyer » sends, the history, the plan thread
// ABOUTME: Mirrors routes/chat/own_plan*.rs (carnet#1841); the session-editor bodies are the coach editor's own, and each parser refuses a body of any other shape

import type { Conversation } from './api.js';
import { PLAN_CHANGE_KINDS, parseChangeHistory, type ChangeEventOf, type PlanChangeKind } from './coach-plan.js';
import { isPlanStep, type AddedSession, type SessionExpect } from './session-editor.js';
import { isWorkoutPlan, type PlanStep, type WorkoutPlan } from './workout-plan.js';

/**
 * Why « Envoyer » is not offered: none of the athlete's connections writes a
 * calendar (`no_provider`), several do and none is chosen for Dravr's pushes
 * (`choose_calendar`), or their calendar is theirs only through their human
 * coach's link, whom it is for to write (`coach_managed`).
 */
export type SendBlockedReason = 'no_provider' | 'choose_calendar' | 'coach_managed';

/** What « Envoyer » would do with one calendar entry. */
export type PendingSendChange = 'create' | 'update' | 'withdraw';

/** A pending entry's kind: one session, or the note pinned to a whole week (dated its week's start). */
export type PendingSendEntryKind = 'session' | 'week_note';

/**
 * A calendar entry's sport as the push writes it: a snake_case key (`run`,
 * `ride`, `virtual_ride`, …), or `{ other }` naming a sport that has no key.
 */
export type CalendarSport = string | { other: string };

/** One calendar entry as Dravr writes it to the athlete's calendar provider (`PlannedSession` on the server). */
export interface PlannedCalendarEntry {
  /** Dravr's key for the entry on the provider, stable across sends. */
  external_id: string;
  kind: 'workout' | 'week_note';
  /** `YYYY-MM-DD`; a week note's is its week's first day. */
  date: string;
  /** Carried but unused for a week note. */
  sport: CalendarSport;
  /** The title the calendar shows. */
  name: string;
  /** Planned length; absent when the entry states none. */
  duration_seconds?: number;
  /** The prose the athlete reads on the entry, verbatim. */
  notes: string;
  /** The session's structure; empty for an entry carrying only the prose. */
  steps: PlanStep[];
}

/** One calendar entry « Envoyer » would create, update or withdraw. */
export interface PendingSendEntry {
  /** `YYYY-MM-DD`; a week note's is its week's start. */
  date: string;
  kind: PendingSendEntryKind;
  change: PendingSendChange;
  /** The entry as Dravr last wrote it; `null` for a create. */
  before: PlannedCalendarEntry | null;
  /** The entry as the plan wants it; `null` for a withdrawal. */
  after: PlannedCalendarEntry | null;
  /** The calendar backend it goes to (`intervals_icu`, …). */
  destination: string;
  /**
   * Only in the send review, which reads the provider: whether the athlete
   * changed the entry there after Dravr wrote it (« Modifiée sur
   * Intervals.icu »). Such an entry is left alone unless the send names its
   * date in `replace_edited`.
   */
  edited_on_provider?: boolean;
}

/** What the athlete's « Envoyer » would send, and whether they may: judged from Dravr's own ledger, no provider call. */
export interface PendingSend {
  /** Whether « Envoyer » is offered. */
  send_available: boolean;
  /** Why it is not; `null` when it is. */
  reason: SendBlockedReason | null;
  /** The calendar backend it writes; `null` with no calendar to write, or one still to choose. */
  destination: string | null;
  /** With `choose_calendar`, the calendars to choose among; absent when there are none. */
  calendars?: string[];
  /** One entry per calendar key it would change; empty with no destination. */
  entries: PendingSendEntry[];
}

/**
 * `GET /api/me/plan`: the athlete's own plan as their Plan tab reads it — the
 * live plan, the overlay of what their agent changed unasked over it
 * (« Proposé »), and what « Envoyer » would send. Every day write, accept and
 * refuse answers with this same read, taken after the write.
 */
export interface OwnPlanResponse {
  /** The athlete's civil date both plans are projected on, `YYYY-MM-DD`. */
  today: string;
  /** The live plan, as `GET /api/me/training-plan` shapes it; `null` with none. */
  live: WorkoutPlan | null;
  /** The live weeks with the weeks their agent wrote unasked in their place, in the same shape; `null` when it holds nothing. */
  draft: WorkoutPlan | null;
  /** The dates whose sessions the overlay changes over the live plan, `YYYY-MM-DD`, ascending: the dates shown « Proposé ». */
  proposed_dates: string[];
  /**
   * The proposed dates grouped as they are accepted or refused: a moved
   * session is `[from, to]`, every other date alone. Each proposed date is in
   * exactly one group, and accepting or refusing any date of a group answers
   * the whole group.
   */
  proposals: string[][];
  /** What « Envoyer » would send. */
  pending_send: PendingSend;
}

/** `POST /api/me/plan/send/review`: what « Envoyer » would send, checked against the provider. */
export interface SendReviewResponse {
  /** The pending send, each entry carrying `edited_on_provider`. */
  pending_send: PendingSend;
  /** The dates of the entries the athlete edited on the provider, `YYYY-MM-DD`, ascending: left alone unless named in `replace_edited`. */
  edited_on_provider: string[];
  /** How many dates the send changes as it stands, the edited ones left out: the N of « Envoyer (N) ». */
  count: number;
}

/** `POST /api/me/plan/send` body. */
export interface SendRequest {
  /**
   * The dates whose entry the athlete edited on the provider that the send
   * overwrites anyway (« Remplacer »), `YYYY-MM-DD`; absent overwrites none.
   */
  replace_edited?: string[];
}

/** What a send created, updated and removed on the calendar. */
export interface SendCounts {
  created: number;
  updated: number;
  removed: number;
}

/** Why a send left an entry alone. */
export type SendSkipReason = 'edited_on_provider';

/** An entry a send left alone. */
export interface SendSkipped {
  /** `YYYY-MM-DD`. */
  date: string;
  reason: SendSkipReason;
}

/**
 * Why a send failed to write an entry: the calendar answered with a refusal
 * (`provider_refused`), it could not be reached (`provider_unreachable`), or
 * Dravr's own record of the entry could not be written (`internal`).
 */
export type SendFailureReason = 'provider_refused' | 'provider_unreachable' | 'internal';

/** An entry the provider or the ledger refused. */
export interface SendFailed {
  /** `YYYY-MM-DD`. */
  date: string;
  reason: SendFailureReason;
}

/** `POST /api/me/plan/send` answered 200: what the send did, and what is still pending after it. */
export interface SendResponse {
  report: SendCounts;
  skipped: SendSkipped[];
  failed: SendFailed[];
  /** What « Envoyer » would send now. */
  pending_send: PendingSend;
}

/**
 * Where the athlete added a session from, for the add's telemetry
 * (`plan.self.session_added`, carnet#1845): an Idées row's « Ajouter le … »
 * (`idea`), an idea dropped on a date (`idea_dropped`), an idea opened in the
 * day sheet first with « Modifier avant d'ajouter » (`idea_edited`), or a
 * date's « + Séance » (`day_sheet`). Left out, or a word the server does not
 * know, it reads as `unstated`.
 */
export type AddOrigin = 'idea' | 'idea_dropped' | 'idea_edited' | 'day_sheet' | 'unstated';

/**
 * Where the athlete moved a session from, for the move's telemetry
 * (`plan.self.session_moved`, carnet#1845): dropped on the calendar
 * (`drag`), the editor's « Déplacer » (`sheet`), or the move toast's
 * « Annuler », which moves it back (`undo`). Left out, or a word the server
 * does not know, it reads as `unstated`.
 */
export type MoveOrigin = 'drag' | 'sheet' | 'undo' | 'unstated';

/** `POST /api/me/plan/days/{date}/sessions` body: the coach editor's add body, and where the athlete added it from. */
export type OwnAddSessionRequest = AddedSession & { origin?: AddOrigin };

/** `POST /api/me/plan/days/{date}/{position}/move` body: the session as the card showed it, the date it moves to, and where the athlete moved it from. */
export interface MoveSessionRequest {
  expect: SessionExpect;
  /** `YYYY-MM-DD`. */
  to_date: string;
  origin?: MoveOrigin;
}

/**
 * `PUT /api/me/plan/days/{date}/{position}/call` body: the athlete's call on
 * a session, « C'est mon choix », made (`on`) or taken off, and the session
 * as the card showed it. The session itself is left as it stands.
 */
export interface OwnCallRequest {
  on: boolean;
  expect: SessionExpect;
}

/** `POST /api/me/plan/thread`: the athlete's own plan thread, their Plan tab's Dravr tab. */
export interface PlanThreadResponse {
  /** The thread; its `plan_thread` is `true`. */
  conversation: Conversation;
  /** Whether this call opened it. */
  opened: boolean;
}

/**
 * A kind of change on the athlete's own plan: every kind the coach's history
 * names but `kept_at_default`, which only a coach's undecided draft records,
 * and the four only an athlete's own plan records — a session moved
 * (`day_move`), a proposal of their agent's accepted (`proposal_accept`),
 * weeks their agent saved on their live plan as they asked (`agent_save`),
 * and a send to their calendar (`send`).
 */
export type OwnPlanChangeKind =
  | Exclude<PlanChangeKind, 'kept_at_default'>
  | 'day_move'
  | 'proposal_accept'
  | 'agent_save'
  | 'send';

/** Who made a change to the athlete's own plan: the athlete from their Plan tab, or their agent. */
export type OwnPlanChangeSource = 'athlete' | 'agent';

/** One change to the athlete's own plan, as their Plan tab's history lists it. */
export type OwnPlanChangeEvent = ChangeEventOf<OwnPlanChangeKind, OwnPlanChangeSource>;

/** `GET /api/me/plan/history`: the changes made to the athlete's plan from their Plan tab and by their agent there, newest first. */
export interface OwnPlanHistory {
  events: OwnPlanChangeEvent[];
}

const OWN_PLAN_CHANGE_KINDS: readonly OwnPlanChangeKind[] = [
  ...PLAN_CHANGE_KINDS.filter((kind): kind is Exclude<PlanChangeKind, 'kept_at_default'> => kind !== 'kept_at_default'),
  'day_move',
  'proposal_accept',
  'agent_save',
  'send',
];

const OWN_PLAN_CHANGE_SOURCES: readonly OwnPlanChangeSource[] = ['athlete', 'agent'];

const SEND_BLOCKED_REASONS: readonly SendBlockedReason[] = ['no_provider', 'choose_calendar', 'coach_managed'];

const PENDING_SEND_CHANGES: readonly PendingSendChange[] = ['create', 'update', 'withdraw'];

const PENDING_SEND_ENTRY_KINDS: readonly PendingSendEntryKind[] = ['session', 'week_note'];

const CALENDAR_ENTRY_KINDS: readonly PlannedCalendarEntry['kind'][] = ['workout', 'week_note'];

const SEND_FAILURE_REASONS: readonly SendFailureReason[] = ['provider_refused', 'provider_unreachable', 'internal'];

const CIVIL_DATE = /^\d{4}-\d{2}-\d{2}$/;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isCivilDate(value: unknown): value is string {
  return typeof value === 'string' && CIVIL_DATE.test(value);
}

function isCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0;
}

function civilDates(value: unknown): string[] | null {
  if (!Array.isArray(value) || !value.every(isCivilDate)) return null;
  return [...value];
}

/** A list of strings (calendar backend names), or `null` when it is not one. */
function stringList(value: unknown): string[] | null {
  if (!Array.isArray(value) || !value.every((name): name is string => typeof name === 'string')) return null;
  return [...value];
}

function isCalendarSport(value: unknown): value is CalendarSport {
  return typeof value === 'string' || (isRecord(value) && typeof value.other === 'string');
}

/** A plan that is a card or none (null or omitted); `undefined` for anything else. */
function nullablePlan(value: unknown): WorkoutPlan | null | undefined {
  if (value === null || value === undefined) return null;
  return isWorkoutPlan(value) ? value : undefined;
}

/** A calendar entry or none (`null`); `undefined` for anything else. */
function nullableEntry(value: unknown): PlannedCalendarEntry | null | undefined {
  if (value === null) return null;
  if (
    !isRecord(value) ||
    typeof value.external_id !== 'string' ||
    !isCivilDate(value.date) ||
    !isCalendarSport(value.sport) ||
    typeof value.name !== 'string' ||
    typeof value.notes !== 'string' ||
    !Array.isArray(value.steps) ||
    !value.steps.every(isPlanStep)
  ) {
    return undefined;
  }
  const kind = CALENDAR_ENTRY_KINDS.find((known) => known === value.kind);
  const duration = value.duration_seconds;
  const durationOmitted = duration === undefined || duration === null;
  if (kind === undefined || (!durationOmitted && !isCount(duration))) return undefined;
  return {
    external_id: value.external_id,
    kind,
    date: value.date,
    sport: value.sport,
    name: value.name,
    ...(durationOmitted ? {} : { duration_seconds: duration }),
    notes: value.notes,
    steps: value.steps,
  };
}

function parsePendingSendEntry(value: unknown): PendingSendEntry | null {
  if (!isRecord(value) || !isCivilDate(value.date) || typeof value.destination !== 'string') return null;
  const kind = PENDING_SEND_ENTRY_KINDS.find((known) => known === value.kind);
  const change = PENDING_SEND_CHANGES.find((known) => known === value.change);
  const before = nullableEntry(value.before);
  const after = nullableEntry(value.after);
  const edited = value.edited_on_provider;
  if (
    kind === undefined ||
    change === undefined ||
    before === undefined ||
    after === undefined ||
    !(edited === undefined || typeof edited === 'boolean')
  ) {
    return null;
  }
  return {
    date: value.date,
    kind,
    change,
    before,
    after,
    destination: value.destination,
    ...(edited === undefined ? {} : { edited_on_provider: edited }),
  };
}

/** A pending send, or `null` when it breaks its contract. */
function parsePendingSend(value: unknown): PendingSend | null {
  if (
    !isRecord(value) ||
    typeof value.send_available !== 'boolean' ||
    !(value.destination === null || typeof value.destination === 'string') ||
    !Array.isArray(value.entries)
  ) {
    return null;
  }
  const reason = SEND_BLOCKED_REASONS.find((known) => known === value.reason);
  const calendars = value.calendars === undefined ? undefined : stringList(value.calendars);
  if ((value.reason !== null && reason === undefined) || calendars === null) return null;
  const entries: PendingSendEntry[] = [];
  for (const raw of value.entries) {
    const entry = parsePendingSendEntry(raw);
    if (entry === null) return null;
    entries.push(entry);
  }
  return {
    send_available: value.send_available,
    reason: reason ?? null,
    destination: value.destination,
    ...(calendars === undefined ? {} : { calendars }),
    entries,
  };
}

/** The own-plan read, or `null` when the body breaks its contract. */
export function parseOwnPlanResponse(body: unknown): OwnPlanResponse | null {
  if (!isRecord(body) || !isCivilDate(body.today) || !Array.isArray(body.proposals)) return null;
  const live = nullablePlan(body.live);
  const draft = nullablePlan(body.draft);
  const proposedDates = civilDates(body.proposed_dates);
  const pendingSend = parsePendingSend(body.pending_send);
  if (live === undefined || draft === undefined || proposedDates === null || pendingSend === null) return null;
  const proposals: string[][] = [];
  for (const raw of body.proposals) {
    const group = civilDates(raw);
    if (group === null || group.length === 0) return null;
    proposals.push(group);
  }
  return {
    today: body.today,
    live,
    draft,
    proposed_dates: proposedDates,
    proposals,
    pending_send: pendingSend,
  };
}

/** The send review, or `null` when the body breaks its contract. */
export function parseSendReviewResponse(body: unknown): SendReviewResponse | null {
  if (!isRecord(body) || !isCount(body.count)) return null;
  const pendingSend = parsePendingSend(body.pending_send);
  const edited = civilDates(body.edited_on_provider);
  if (pendingSend === null || edited === null) return null;
  return { pending_send: pendingSend, edited_on_provider: edited, count: body.count };
}

/** A send's 200 body, or `null` when it breaks its contract. */
export function parseSendResponse(body: unknown): SendResponse | null {
  if (!isRecord(body) || !isRecord(body.report) || !Array.isArray(body.skipped) || !Array.isArray(body.failed)) {
    return null;
  }
  const { report } = body;
  const pendingSend = parsePendingSend(body.pending_send);
  if (!isCount(report.created) || !isCount(report.updated) || !isCount(report.removed) || pendingSend === null) {
    return null;
  }
  const skipped: SendSkipped[] = [];
  for (const raw of body.skipped) {
    if (!isRecord(raw) || !isCivilDate(raw.date) || raw.reason !== 'edited_on_provider') return null;
    skipped.push({ date: raw.date, reason: raw.reason });
  }
  const failed: SendFailed[] = [];
  for (const raw of body.failed) {
    if (!isRecord(raw) || !isCivilDate(raw.date)) return null;
    const reason = SEND_FAILURE_REASONS.find((known) => known === raw.reason);
    if (reason === undefined) return null;
    failed.push({ date: raw.date, reason });
  }
  return {
    report: { created: report.created, updated: report.updated, removed: report.removed },
    skipped,
    failed,
    pending_send: pendingSend,
  };
}

/** The athlete's own plan history, or `null` when the body breaks its contract. */
export function parseOwnPlanHistory(body: unknown): OwnPlanHistory | null {
  return parseChangeHistory(body, OWN_PLAN_CHANGE_KINDS, OWN_PLAN_CHANGE_SOURCES);
}
