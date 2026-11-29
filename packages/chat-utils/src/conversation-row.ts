// ABOUTME: The one conversation-list row model both clients render — kind, initials, preview, time, unread
// ABOUTME: Built from a GET /api/chat/conversations row so web and mobile derive every field the same way

import type { Conversation } from '@pierre/shared-types';
import { clock24, dayDiff } from './date-buckets';
import { resolveChannelOrigin, type MessageChannelOrigin } from './conversation';

/**
 * What a row is, for the glyph before the title and the preview rule.
 *
 * Precedence is group > subject > channel > coach > plain: a group thread
 * bound to a coach is still a group row, a coach's plan thread for one
 * athlete (`subject`, carnet#1070) is about that athlete before it is about
 * the group's agent it runs on, and a Telegram DM with a coach attached still
 * shows where it comes from before whom it talks to.
 */
export type ConversationKind = 'group' | 'subject' | 'channel' | 'coach' | 'plain';

/**
 * The avatar palette, in slot order — the hue each `avatarSlot` value names.
 *
 * The hash below picks an index; this list says what the index means, and it
 * is the only place that does. Each client binds the hue to its own tokens
 * (a Tailwind pair on web, a fill and its ink on the phone), but neither
 * client orders the palette itself: the same thread hashes to the same slot
 * everywhere, and the slot has to mean the same hue everywhere for that to be
 * the same colour.
 */
export const AVATAR_SLOT_HUES = [
  'primary',
  'activity',
  'nutrition',
  'recovery',
  'mobility',
  'tertiary',
] as const;

/** One of the hues an avatar slot can name. */
export type AvatarSlotHue = (typeof AVATAR_SLOT_HUES)[number];

/** How many avatar colours a client provides; {@link avatarSlot} indexes into them. */
export const AVATAR_SLOTS = AVATAR_SLOT_HUES.length;

/**
 * The i18n keys behind the words this model cannot spell itself.
 *
 * A shared package has no translator, so each client resolves these with its
 * own `t()` into a {@link ConversationRowLabels} and hands that to
 * {@link buildConversationRow} — one key set, so web and mobile read the same
 * catalogue entries for the same row.
 */
export const CONVERSATION_ROW_LABEL_KEYS = {
  /** What prefixes the athlete's own last line. */
  you: 'chat.previewYou',
  /** What a group row calls a coach that no longer exists. */
  coach: 'chat.previewAgent',
  /** What a row shows when the conversation carries no title. */
  untitled: 'app.untitledChat',
} as const;

/** The locale-dependent inputs a row is built with, resolved by the client. */
export interface ConversationRowLabels {
  /** BCP 47 tag the timestamp's weekday and month are spelled in, e.g. `fr`. */
  locale: string;
  /** `You` — prefixes the athlete's own last line, on every kind of row. */
  you: string;
  /** `Coach` — names the speaker in a group row whose coach no longer exists. */
  coach: string;
  /** `Untitled chat` — the title of a thread that carries none. */
  untitled: string;
}

/**
 * Resolve {@link CONVERSATION_ROW_LABEL_KEYS} into the labels a row is built
 * with, through the caller's own `t()`.
 *
 * Both clients wrote this memo body themselves — ten identical lines, comment
 * included — even though the key set was already shared. The keys are only
 * half the rule; which ones a row needs is the other half.
 */
export function conversationRowLabels(
  t: (key: string) => string,
  locale: string,
): ConversationRowLabels {
  return {
    locale,
    you: t(CONVERSATION_ROW_LABEL_KEYS.you),
    coach: t(CONVERSATION_ROW_LABEL_KEYS.coach),
    untitled: t(CONVERSATION_ROW_LABEL_KEYS.untitled),
  };
}

/** One row of the unified conversation list, ready to draw. */
export interface ConversationRowModel {
  id: string;
  kind: ConversationKind;
  /**
   * The title as displayed — never empty. The stored title, which the server
   * names after the room or the agent the thread is with, or the athlete
   * renamed; the untitled label when it carries none.
   */
  title: string;
  /**
   * The attached coach's catalogue handle, without the `@`, when it has one
   * and the title does not already name that coach — a 1:1 thread titled with
   * its agent's name would otherwise print the agent twice on one line.
   */
  agentHandle: string | null;
  /** The attached coach's title, when the coach still exists. */
  agentTitle: string | null;
  /** The group's name, for a group row. */
  groupName: string | null;
  /** The group's id, for a group row: what the row's coach-seat line is read from. */
  groupId: string | null;
  /**
   * The athlete a coach's plan thread is about, when the title does not
   * already name them — the row would otherwise print the athlete twice.
   */
  subjectName: string | null;
  /** Messaging origin for the channel badge; null for an in-app thread. */
  channel: MessageChannelOrigin | null;
  /** Up to two letters for the avatar circle. */
  initials: string;
  /** Index into the client's avatar palette, `0..AVATAR_SLOTS-1`. */
  avatarSlot: number;
  /** One line under the title; empty for a thread with no message yet. */
  preview: string;
  /** Right-aligned relative time of the last activity. */
  timestamp: string;
  /** `user`/`assistant` rows the caller has not read. */
  unreadCount: number;
  /** ISO 8601 of the last activity — what `timestamp` is stamped from. */
  lastActivityAt: string;
  /**
   * ISO 8601 of the last touch — what {@link sortRowsByActivity} orders on.
   * The later of the conversation's `updated_at` and its last message: the
   * server touches `updated_at` on every message and when a coach opens a
   * thread, and lists newest `updated_at` first, so a thread just opened
   * heads both lists although its last message is older.
   */
  listedAt: string;
  /**
   * `/reset` archived the thread: it holds none of the athlete's conversation
   * slots, and a turn into it has to take one back. Both lists mark the row so
   * a refusal at the cap does not come as a surprise.
   */
  archived: boolean;
}

/** The kind a row is, by the precedence documented on {@link ConversationKind}. */
export function deriveKind(conversation: Conversation): ConversationKind {
  if (conversation.group_id) return 'group';
  if (conversation.subject_user_id) return 'subject';
  if (resolveChannelOrigin(conversation)) return 'channel';
  if (conversation.agent_id) return 'coach';
  return 'plain';
}

/**
 * Where a conversation lives in the app. A room with other people is the
 * Groups tab's, and so is a coach's plan thread for one of a group's
 * athletes, listed beside the group it is scoped to; everything that is only
 * the athlete and Dravr — a plain thread, a specialist agent's, a Telegram or
 * WhatsApp DM — is the athlete's own, on Home.
 */
export type ConversationScope = 'groups' | 'personal';

/** The side of the app a row of this kind belongs to — see {@link ConversationScope}. */
export function scopeOfKind(kind: ConversationKind): ConversationScope {
  return kind === 'group' || kind === 'subject' ? 'groups' : 'personal';
}

/**
 * Whether a conversation is drawn as a row of a conversation list, or counted
 * in a list's unread badge.
 *
 * The athlete's own plan thread is not (carnet#1843): it is the Plan tab's
 * conversation with Dravr, opened only from there. Bound to the personal
 * agent, it would otherwise derive as a `coach` row and land in Home's
 * history beside the personal thread, as a second conversation with the
 * same agent. It stays in the loaded list itself, which the open thread
 * reads its header from.
 */
export function listsConversation(conversation: Pick<Conversation, 'plan_thread'>): boolean {
  return conversation.plan_thread !== true;
}

// Punctuation a title may open a word with (`«Plan»`, `"Tempo"`, `@coach`),
// or a word that is punctuation alone (the dash in `Tri — longue distance`),
// that must not become an initial: ASCII and Latin-1 punctuation and symbols,
// and the General Punctuation block (dashes, curly quotes, bullets,
// ellipsis). Written as ranges rather than `\p{P}`, which the phone's engine
// is not guaranteed to read.
const LEADING_PUNCTUATION =
  /^[\u0021-\u002F\u003A-\u0040\u005B-\u0060\u007B-\u007E\u00A1-\u00BF\u00D7\u00F7\u2010-\u2027\u2030-\u205E]+/;

/**
 * Up to two letters for the avatar circle: the first character of the first
 * two words, upper-cased. A word of punctuation alone counts for nothing, so
 * `Tri — longue distance` reads `TL`. A single word yields one letter; a
 * title with no letter at all yields `?`.
 */
export function initialsFor(title: string): string {
  const letters: string[] = [];
  for (const word of title.trim().split(/\s+/)) {
    const first = Array.from(word.replace(LEADING_PUNCTUATION, ''))[0];
    if (first) letters.push(first);
    if (letters.length === 2) break;
  }
  return letters.length === 0 ? '?' : letters.join('').toUpperCase();
}

/**
 * FNV-1a over a string, 32-bit. Chosen for the avatar colour because two
 * clients on two runtimes must land the same thread on the same colour
 * without sharing state — a hash of the row's stable identity does that.
 */
function fnv1a(key: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < key.length; i += 1) {
    hash ^= key.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash;
}

/**
 * Which of the client's avatar colours the row gets.
 *
 * Keyed on the athlete for a coach's plan thread — the same key a member row
 * hashes, so the athlete wears one colour in Group info and in the list — on
 * the group for a group row and the coach for a coach row, so every thread
 * with the same group or coach shares a colour, and on the conversation id
 * otherwise. Deterministic: the same row lands on the same slot on every
 * device, and {@link AVATAR_SLOT_HUES} makes that slot the same hue.
 */
export function avatarSlot(
  conversation: Pick<Conversation, 'id' | 'agent_id' | 'group_id' | 'subject_user_id'>,
): number {
  const key =
    conversation.subject_user_id || conversation.group_id || conversation.agent_id || conversation.id;
  return fnv1a(key) % AVATAR_SLOTS;
}

/**
 * The one-line preview under the title.
 *
 * The athlete's own rows read `You: …` everywhere. A coach's reply carries the
 * coach's name only in a group row, where more than one voice speaks; in a
 * 1:1 thread the title already says who answered. Empty for a thread with no
 * message yet. `labels` supplies the `You` and the fallback `Coach` in the
 * reader's language.
 */
export function previewFor(
  conversation: Conversation,
  labels: Pick<ConversationRowLabels, 'you' | 'coach'>,
): string {
  const last = conversation.last_message;
  if (!last) return '';
  if (last.role === 'user') return `${labels.you}: ${last.preview}`;
  if (deriveKind(conversation) === 'group') {
    return `${conversation.agent_title || labels.coach}: ${last.preview}`;
  }
  return last.preview;
}

/**
 * The relative time a list row shows on the right, the way every messaging
 * app does it: the clock time today, the weekday within the last week, and
 * the date beyond that — with the year only once it is not this one.
 *
 * The clock is always 24-hour `HH:mm`, whatever the locale, so the row agrees
 * with the dated title the server stamps on a thread with nothing to be named
 * after; the weekday and the month are spelled by `Intl` in `locale`. `now`
 * is injectable so a test can pin the buckets. An unparseable stamp yields an
 * empty string rather than `Invalid Date` in a row.
 */
export function formatListTimestamp(iso: string, locale: string, now: Date = new Date()): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  const days = dayDiff(now, date);
  if (days <= 0) return clock24(date, locale);
  if (days < 7) return new Intl.DateTimeFormat(locale, { weekday: 'short' }).format(date);
  return new Intl.DateTimeFormat(
    locale,
    date.getFullYear() === now.getFullYear()
      ? { month: 'short', day: 'numeric' }
      : { month: 'short', day: 'numeric', year: 'numeric' },
  ).format(date);
}

/**
 * Build the row for one list entry.
 *
 * The title is the stored one: the server names a thread after its room or
 * its agent when it is created, and a rename replaces that, so the row has
 * nothing to derive. Last activity is the newest message when there is one
 * and the conversation's own `updated_at` otherwise, so a renamed empty
 * thread still stamps sensibly. The row sorts on the later of the two, as the
 * server lists it (see {@link ConversationRowModel.listedAt}). `labels` carries the reader's
 * locale and the three words the row cannot spell on its own (see
 * {@link CONVERSATION_ROW_LABEL_KEYS}).
 */
export function buildConversationRow(
  conversation: Conversation,
  labels: ConversationRowLabels,
  now: Date = new Date(),
): ConversationRowModel {
  const title = conversation.title?.trim() || labels.untitled;
  const agentTitle = conversation.agent_title?.trim() || null;
  const lastActivityAt = conversation.last_message?.created_at ?? conversation.updated_at;
  const kind = deriveKind(conversation);
  const subject = kind === 'subject' ? conversation.subject_display_name?.trim() || null : null;
  return {
    id: conversation.id,
    kind,
    title,
    // A plan thread runs on its group's agent, which the row has no reason to
    // name: the athlete it is about is what tells two of them apart.
    agentHandle:
      kind === 'subject' || title === agentTitle ? null : conversation.agent_handle || null,
    agentTitle: conversation.agent_title || null,
    groupName: conversation.group_name || null,
    groupId: kind === 'group' ? conversation.group_id ?? null : null,
    subjectName: subject !== null && !title.includes(subject) ? subject : null,
    channel: resolveChannelOrigin(conversation),
    initials: initialsFor(title),
    avatarSlot: avatarSlot(conversation),
    preview: previewFor(conversation, labels),
    timestamp: formatListTimestamp(lastActivityAt, labels.locale, now),
    unreadCount: Math.max(0, conversation.unread_count ?? 0),
    lastActivityAt,
    listedAt: laterInstant(lastActivityAt, conversation.updated_at),
    archived: Boolean(conversation.archived_at),
  };
}

function instantMs(iso: string): number {
  const time = Date.parse(iso);
  return Number.isNaN(time) ? 0 : time;
}

function laterInstant(a: string, b: string): string {
  return instantMs(b) > instantMs(a) ? b : a;
}

function activityTime(row: ConversationRowModel): number {
  return instantMs(row.listedAt);
}

/** The rows newest activity first. Returns a new array; the input is untouched. */
export function sortRowsByActivity<R extends ConversationRowModel>(rows: readonly R[]): R[] {
  return [...rows].sort((a, b) => activityTime(b) - activityTime(a));
}

/**
 * The rows a search box keeps: a case-insensitive substring match on the
 * title, the coach handle, the athlete a plan thread is about, or the
 * preview. A leading `@` on the query is the mention grammar, not part of the
 * handle. An empty query keeps every row.
 */
export function filterRows<R extends ConversationRowModel>(rows: readonly R[], query: string): R[] {
  const needle = query.trim().replace(/^@/, '').toLowerCase();
  if (!needle) return [...rows];
  return rows.filter(
    (row) =>
      row.title.toLowerCase().includes(needle) ||
      (row.agentHandle !== null && row.agentHandle.toLowerCase().includes(needle)) ||
      (row.subjectName !== null && row.subjectName.toLowerCase().includes(needle)) ||
      row.preview.toLowerCase().includes(needle),
  );
}
