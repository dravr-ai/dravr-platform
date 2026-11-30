// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: « Envoyer » on the athlete's own Plan tab — the status word, N as the dates that change, the review's rows, « Remplacer », the refusals
// ABOUTME: What would be sent is the server's ledger and review; this only counts dates and words the answer, so the header and the review never disagree (carnet#1843)

import { countKey, type Translate } from '@pierre/chat-utils';
import { providerName, sciotteTargetForBackend } from '@pierre/shared-constants';
import type { PendingSend, PendingSendEntry, SendResponse, SendReviewResponse } from '@pierre/shared-types';
import { apiErrorStatus, refusalReason } from './apiError';
import { PLAN_SELF_KEYS } from './ownPlanKeys';

/** Where « Envoyer » stands, as the header's status and button show it. */
export type OwnSendState =
  /** N dates wait for the calendar: « Intervals.icu attend N changements ». */
  | { kind: 'waiting'; destination: string; count: number }
  /** Nothing waits: « À jour ». */
  | { kind: 'upToDate'; destination: string }
  /** None of the athlete's services takes workouts: the plan stays in Dravr. */
  | { kind: 'noProvider' }
  /** Several calendars take workouts and none is chosen for Dravr's pushes. */
  | { kind: 'chooseCalendar'; calendars: string[] }
  /** The calendar is the athlete's only through their human coach's link, whom it is for to write. */
  | { kind: 'coachManaged' };

/** How a calendar backend is named: `intervals_icu` → « Intervals.icu », a sciotte backend by the service it reaches. */
export function destinationName(backend: string): string {
  return providerName(sciotteTargetForBackend(backend) ?? backend);
}

/** How many dates `entries` change: two sessions on one date, or a session beside its week's note, are one. */
function uniqueDates(entries: readonly Pick<PendingSendEntry, 'date'>[]): number {
  return new Set(entries.map((entry) => entry.date)).size;
}

/** N in « Envoyer (N) » before the review reads the provider: the dates the ledger would change. */
export function pendingSendCount(pending: PendingSend): number {
  return uniqueDates(pending.entries);
}

/** Where « Envoyer » stands for `pending`, the read's pending send. */
export function ownSendState(pending: PendingSend): OwnSendState {
  if (pending.reason === 'coach_managed') return { kind: 'coachManaged' };
  if (pending.reason === 'choose_calendar') return { kind: 'chooseCalendar', calendars: pending.calendars ?? [] };
  if (pending.reason === 'no_provider' || pending.destination === null) return { kind: 'noProvider' };
  const destination = destinationName(pending.destination);
  const count = pendingSendCount(pending);
  return count === 0 ? { kind: 'upToDate', destination } : { kind: 'waiting', destination, count };
}

/** What the status dot says: its word, and the sentence a screen reader hears. */
export interface SendStatusWords {
  word: string;
  label: string;
}

/**
 * The status beside the dot for a calendar Dravr can write: « Intervals.icu
 * attend 3 changements », or « À jour » heard as « Intervals.icu est à
 * jour ». `null` for the blocked states, which draw their own line.
 */
export function sendStatusWords(state: OwnSendState, t: Translate, language: string): SendStatusWords | null {
  if (state.kind === 'waiting') {
    const word = t(countKey(state.count, language, PLAN_SELF_KEYS.send.waiting), {
      destination: state.destination,
      count: state.count,
    });
    return { word, label: word };
  }
  if (state.kind === 'upToDate') {
    return {
      word: t(PLAN_SELF_KEYS.send.upToDate),
      label: t(PLAN_SELF_KEYS.send.upToDateLong, { destination: state.destination }),
    };
  }
  return null;
}

/** The dates of the review the athlete edited on the provider and chose to overwrite, as the send names them, ascending. */
export function replaceEdited(review: SendReviewResponse, replace: ReadonlySet<string>): string[] {
  return review.edited_on_provider.filter((date) => replace.has(date));
}

/** « Remplacer » toggled on `date`: a new set, `date` in it when it was out and out when it was in. */
export function toggleReplace(replace: ReadonlySet<string>, date: string): Set<string> {
  const next = new Set(replace);
  if (!next.delete(date)) next.add(date);
  return next;
}

/**
 * N in the review's « Envoyer (N) »: the dates the send changes as it
 * stands — an entry edited on the provider left out unless its date is in
 * `replace` — counted as dates, so replacing an edited date adds it once.
 */
export function reviewSendCount(review: SendReviewResponse, replace: ReadonlySet<string>): number {
  return uniqueDates(
    review.pending_send.entries.filter((entry) => entry.edited_on_provider !== true || replace.has(entry.date)),
  );
}

/** One date of the send review: what goes to the calendar on it. */
export interface ReviewRow {
  /** `YYYY-MM-DD`; a week note's is its week's start. */
  date: string;
  /** The date's entries, in the order the review lists them. */
  entries: PendingSendEntry[];
  /** The athlete changed an entry of the date on the provider: it is left alone unless replaced. */
  editedOnProvider: boolean;
}

/** The review's rows: one per date, ascending, each with its entries. */
export function reviewRows(review: SendReviewResponse): ReviewRow[] {
  const byDate = new Map<string, PendingSendEntry[]>();
  for (const entry of review.pending_send.entries) {
    const entries = byDate.get(entry.date);
    if (entries) entries.push(entry);
    else byDate.set(entry.date, [entry]);
  }
  return [...byDate.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([date, entries]) => ({
      date,
      entries,
      editedOnProvider: entries.some((entry) => entry.edited_on_provider === true),
    }));
}

/** How many changes the calendar received from a send: what it created, updated and removed. */
export function sentChanges(response: Pick<SendResponse, 'report'>): number {
  const { created, updated, removed } = response.report;
  return created + updated + removed;
}

/** Why the review or the send was refused, as the review sheet answers it. */
export type SendRefusal =
  /** 409: several calendars take workouts; the athlete picks one, then the review runs again. */
  | { kind: 'chooseCalendar'; calendars: string[] }
  /** 422: none of the athlete's connections takes workouts: a line and the way to Connections. */
  | { kind: 'noCalendar' }
  /** 403: the athlete's human coach writes their calendar. */
  | { kind: 'coachManaged' }
  /** 403: sending to a calendar is turned off in the athlete's workspace. */
  | { kind: 'tenantDisabled' }
  /** Any other 403: the calendar's own gate said no. */
  | { kind: 'refused' }
  /** 404: there is no plan to send any more; the plan is read again. */
  | { kind: 'noPlan' }
  /** Anything else — the network, the server — which a retry may get past. */
  | { kind: 'failed' };

/** The calendars a `choose_calendar` refusal names in `details.calendars`. */
function refusalCalendars(error: unknown): string[] {
  const calendars = (error as { response?: { data?: { details?: { calendars?: unknown } } } } | null | undefined)
    ?.response?.data?.details?.calendars;
  return Array.isArray(calendars) ? calendars.filter((name): name is string => typeof name === 'string') : [];
}

/** What a refused send review or send comes to, from its `details.reason`, else its status. */
export function sendRefusal(error: unknown): SendRefusal {
  switch (refusalReason(error)) {
    case 'choose_calendar':
      return { kind: 'chooseCalendar', calendars: refusalCalendars(error) };
    case 'no_calendar':
      return { kind: 'noCalendar' };
    case 'coach_managed':
      return { kind: 'coachManaged' };
    case 'tenant_disabled':
      return { kind: 'tenantDisabled' };
    case 'no_plan':
      return { kind: 'noPlan' };
    default:
      return apiErrorStatus(error) === 403 ? { kind: 'refused' } : { kind: 'failed' };
  }
}
