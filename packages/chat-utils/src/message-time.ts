// ABOUTME: The clock and the day a message row shows — one rule, in the reader's locale
// ABOUTME: A 24-hour time inside the bubble, a day pill between days, and the grouping window for consecutive rows

import type { MessageAudience, RoomAttribution } from '@pierre/shared-types';
import { clock24, dayDiff } from './date-buckets';
import { runAuthorOf } from './room-thread';

/** What deciding whether two rows run together reads off each. */
interface GroupableRow {
  role: string;
  created_at?: string | null;
  room?: RoomAttribution | null;
  audience?: MessageAudience | null;
  answered_by?: string | null;
}

/** Rows from the same author closer than this are drawn as one group. */
export const MESSAGE_GROUP_WINDOW_MS = 5 * 60 * 1000;

/**
 * The time a bubble shows: `16:18`, on the same 24-hour clock the list row
 * uses, spelled by `Intl` in `locale`. An unparseable stamp yields an empty
 * string rather than `Invalid Date` inside a bubble.
 */
export function formatMessageTime(iso: string, locale: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return clock24(date, locale);
}

/** The local calendar day a stamp falls on, `YYYY-MM-DD`; empty when unparseable. */
export function localDayKey(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  const month = String(date.getMonth() + 1).padStart(2, '0');
  const day = String(date.getDate()).padStart(2, '0');
  return `${date.getFullYear()}-${month}-${day}`;
}

/**
 * What the day pill above a run of messages says.
 *
 * Today and yesterday are words the client owns (they are translated by its
 * own corpus); any earlier day is the full date, spelled by `Intl` in
 * `locale`, with the year only once it is not this one.
 */
export type DayLabel =
  | { kind: 'today' }
  | { kind: 'yesterday' }
  | { kind: 'date'; label: string };

export function dayLabelFor(iso: string, locale: string, now: Date = new Date()): DayLabel {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return { kind: 'date', label: '' };
  const days = dayDiff(now, date);
  if (days <= 0) return { kind: 'today' };
  if (days === 1) return { kind: 'yesterday' };
  const label = new Intl.DateTimeFormat(
    locale,
    date.getFullYear() === now.getFullYear()
      ? { weekday: 'long', day: 'numeric', month: 'long' }
      : { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' },
  ).format(date);
  return { kind: 'date', label };
}

/**
 * Whether two consecutive rows belong to one visual group: the same author,
 * on the same day, within {@link MESSAGE_GROUP_WINDOW_MS} of each other.
 *
 * In a group thread the author of a room row is the member it belongs to, not
 * its role, so two members' consecutive lines each keep their own author line,
 * and a coach's private row never groups with a row the room reads.
 */
export function isSameMessageGroup(
  previous: GroupableRow,
  next: GroupableRow,
): boolean {
  if (runAuthorOf(previous) !== runAuthorOf(next)) return false;
  // Two agents answering one after the other are two authors (carnet#1836).
  // A row that names no agent (a platform notice, a row from before the field)
  // is headed with the thread's agent, so it splits nothing on its own.
  if (
    previous.role === 'assistant' &&
    next.role === 'assistant' &&
    previous.answered_by != null &&
    next.answered_by != null &&
    previous.answered_by !== next.answered_by
  ) {
    return false;
  }
  if (!previous.created_at || !next.created_at) return false;
  const a = Date.parse(previous.created_at);
  const b = Date.parse(next.created_at);
  if (Number.isNaN(a) || Number.isNaN(b)) return false;
  if (localDayKey(previous.created_at) !== localDayKey(next.created_at)) return false;
  return Math.abs(b - a) <= MESSAGE_GROUP_WINDOW_MS;
}
