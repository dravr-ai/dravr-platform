// ABOUTME: Shared TypeScript types for common API structures
// ABOUTME: Chat types, prompt suggestions, and common response patterns

import type { CorrectedReply, SoloAthlete, TranscriptSpeaker } from './groups.js';
import type { RoomQuote } from './room-quote.js';
import type { AiConsentOffer, ChatMessageAction } from './turn.js';

// ========== CHAT TYPES ==========

/**
 * The newest row of a conversation, as a list row shows it.
 *
 * Mirrors `LastMessageResponse` in `routes/chat/dto.rs`.
 */
export interface ConversationLastMessage {
  /**
   * One line of the row's content: visual markers stripped, whitespace
   * collapsed, at most 120 characters.
   */
  preview: string;
  /** `user` or `assistant` — the only roles the list query reads. */
  role: 'user' | 'assistant';
  /** When the row was written (ISO 8601). */
  created_at: string;
}

/** A conversation in the chat system */
export interface Conversation {
  id: string;
  /** What every list row and thread header prints: the server names a new
   *  thread after its group, else its agent, else the moment it started, and
   *  a rename replaces that. */
  title: string | null;
  /** Model used for this conversation */
  model?: string;
  /** Coach ID if conversation uses an agent; resolves to the agent's
   *  system_prompt at runtime via the coaches table. */
  agent_id?: string | null;
  /** The attached agent's catalogue `@handle`, when it has one. List rows only. */
  agent_handle?: string | null;
  /** The attached agent's title, when the agent still exists. List rows only. */
  agent_title?: string | null;
  /** Coaching group ID if the conversation is group-scoped. When set,
   *  prompt assembly injects group context (members, peer training data
   *  subject to per-member consent). NULL for personal 1:1 chats. */
  group_id?: string | null;
  /** That group's name, when the group still exists. List rows only. */
  group_name?: string | null;
  /** Total tokens used in conversation */
  total_tokens?: number;
  /** Number of messages in conversation */
  message_count: number;
  /** Channel of origin: `web`/`mobile` for an in-app chat, or a messaging
   *  channel (`telegram`/`whatsapp`/…). The one signal behind the channel
   *  glyph (see `resolveChannelOrigin` in `@pierre/chat-utils`); the title
   *  names the room or the agent, never the channel. */
  channel_type?: string | null;
  /**
   * When `/reset` archived the thread (RFC 3339); null while it is active.
   * An archived thread holds none of the owner's `max_active_conversations`
   * slots, so deleting it frees nothing. List rows only.
   */
  archived_at?: string | null;
  /**
   * Whether this is the caller's personal thread: the one continuous
   * conversation Home opens, the coach posts into, and "+" or `/reset`
   * divide into topics instead of replacing. At most one per athlete.
   */
  personal?: boolean;
  /**
   * Whether this is the caller's own plan thread: the Plan tab's Dravr tab,
   * one per athlete, bound to their personal thread's agent and never their
   * personal thread itself (carnet#1841).
   */
  plan_thread?: boolean;
  /**
   * The athlete a coach's plan thread is bound to (carnet#1070): the one
   * thread per coach per athlete where the coach works on that athlete's
   * plan. Null for every other thread. The three `subject_*` fields are set
   * together or not at all.
   */
  subject_user_id?: string | null;
  /** The group whose coaching link scopes the plan thread to its athlete. */
  subject_group_id?: string | null;
  /** The athlete's name as the server spells it, for the row and the header. */
  subject_display_name?: string | null;
  /**
   * For the group's human coach: the one athlete of the room this row is,
   * or of the group this plan thread is bound through when the thread is
   * about them (carnet#1817) — the athlete whose workspace the row opens.
   * Absent for every other row and reader. List rows only.
   *
   * Mirrors `ConversationSummaryResponse.solo_athlete` in
   * `crates/pierre-server/src/routes/chat/dto.rs`.
   */
  solo_athlete?: SoloAthlete;
  /** When conversation was created */
  created_at: string;
  /** When conversation was last updated */
  updated_at: string;
  /** When last message was sent */
  last_message_at?: string | null;
  /**
   * The newest `user`/`assistant` row, shaped for the row preview; absent
   * for an empty conversation. List rows only.
   */
  last_message?: ConversationLastMessage | null;
  /**
   * `user`/`assistant` rows the caller has not read — every row when they
   * have never opened the thread. List rows only.
   */
  unread_count?: number;
}

/** What a participant may do beyond reading and posting. */
export type ConversationParticipantRole = 'owner' | 'member';

/**
 * One user who can read and post in a conversation.
 *
 * The owner is a participant like anyone else; the role only decides who may
 * delete the thread (the owner) and who may be removed from it (members).
 */
export interface ConversationParticipant {
  user_id: string;
  role: ConversationParticipantRole;
  /** The participant who added this one; the owner names themself. */
  added_by: string;
  /** When the membership was written (ISO 8601). */
  added_at: string;
}

/** The participants of one conversation, owner first. */
export interface ConversationParticipantsResponse {
  participants: ConversationParticipant[];
}

/**
 * A message role.
 *
 * `user` / `assistant` / `system` are the user-facing conversational turns.
 * `tool_call` / `tool_result` are internal LLM plumbing rows — they hold raw
 * `<tool_call>` / `<tool_result>` XML scaffolding the model uses to call tools
 * and read their output. They are persisted in the same `chat_messages` table
 * (so messaging-channel conversations replay correctly) but MUST NOT be
 * rendered in any user-facing thread. Use `filterDisplayMessages` from
 * `@pierre/chat-utils` to drop them before display.
 */
export type MessageRole =
  | 'user'
  | 'assistant'
  | 'system'
  | 'tool_call'
  | 'tool_result';

/** A message in a conversation */
export interface Message {
  id: string;
  /** Conversation this message belongs to */
  conversation_id?: string;
  role: MessageRole;
  content: string;
  token_count?: number;
  created_at: string;
  /**
   * Schema-validated structured payload (JSON string) extracted from a
   * builder-coach reply (e.g. a structured-workout plan). When present,
   * clients render it as a rich card instead of the raw text.
   */
  /** Resolved visual blocks: JSON-encoded `RenderBlock[]` from @pierre/scene-types. */
  scene_blocks?: string;
  /**
   * Why this row ended: the provider's own reason for an LLM row, or one of
   * the platform's stamps — `command` marks a slash-command turn (both the
   * `/…` line and its answer).
   */
  finish_reason?: string;
  /**
   * The controls a persisted command reply carried, so a reload draws the
   * same buttons the live turn did. Absent on a live turn, whose controls
   * ride the block list instead.
   */
  actions?: MessageActions;
  /**
   * The envelope notice a reply carried, so a reload draws it again. Absent
   * on a live turn, whose notice rides the block list instead.
   */
  envelope_notice?: EnvelopeNotice;
  /**
   * The consent switches a reply carried (carnet#1968), so a reload draws
   * them again. Absent on a live turn, whose switches ride the block list.
   */
  ai_consent?: MessageAiConsent;
  /**
   * The channel the turn that wrote this row came over (`web`, `mobile`,
   * `telegram`, …). The personal thread is shared with the athlete's
   * messaging DM, so a row from a messaging app is tagged with it. Absent on
   * a row no turn wrote.
   */
  channel_type?: string;
  /** Model used for assistant messages */
  model?: string;
  /** Execution time in milliseconds */
  execution_time_ms?: number;
  /** Error flag for failed message responses */
  isError?: boolean;
  /**
   * On an error row: sending the same question again may get past the
   * failure, so the row offers a Retry. False or absent on a failure a retry
   * would only repeat — a quota, a refusal, a lapsed session, the idle stop —
   * and on a question the server already stored.
   */
  retryable?: boolean;
  /**
   * On an assistant row: whether its turn was blocked by the Guardian, or
   * called a tool that writes, is irreversible or cannot be classified, whether
   * or not the call succeeded. Sending the question again is a new turn on a
   * fresh budget, so read this through `canRegenerateReply` in
   * `@pierre/chat-utils`. Absent or null when nobody knows: a row from before
   * the field, or one no model turn wrote.
   */
  turn_attempted_write?: boolean | null;
  /**
   * On an assistant row: the `agents.id` of the agent that answered, stored with
   * the reply. A thread where an `@mention` hands one turn to another agent heads
   * that reply with the agent that spoke, not with the thread's own. Absent or
   * null on a row no agent spoke and on rows from before the field: the client
   * falls back to the thread's agent.
   */
  answered_by?: string | null;
  /**
   * `answered_by`'s title in the reader's locale, resolved when the row is
   * served so a rename or a translation reaches old replies. Absent when the
   * agent can no longer be read: the client then uses the thread's agent.
   */
  answered_by_title?: string | null;
  /**
   * Set on a row a group thread shows from the room rather than from the
   * caller's own conversation — another member's words, the agent's reply to
   * them, or an entry the author's sharing consent withholds. Absent on every
   * row of the caller's own conversation.
   */
  room?: RoomAttribution;
  /**
   * The athlete's room words a coach's question quotes (carnet#1249), as the
   * server copied them from the room when the question was sent. Absent on
   * every other row.
   */
  quote?: RoomQuote;
  /**
   * Who sees the row in a coach's group room (carnet#1249): `private` on a
   * row of the coach's own thread about the room's one athlete, which
   * `composeRoomThread` draws inline and only the coach and the agent read.
   * Absent reads as `room`; read it through `audienceOf` in
   * `@pierre/chat-utils`.
   */
  audience?: MessageAudience;
}

/**
 * Who sees a row of a coach's group room: everyone in the room, or the coach
 * and the agent alone (the coach's thread about the room's one athlete).
 */
export type MessageAudience = 'room' | 'private';

/**
 * Who a room row in a group thread belongs to.
 *
 * Built by `composeRoomThread` in `@pierre/chat-utils` from a
 * `GroupTranscriptEntry`; the web app draws a row carrying it with the
 * author's name, and a withheld one as a placeholder.
 */
export interface RoomAttribution {
  /** A member's own words, or the agent's reply to one. */
  speaker: TranscriptSpeaker;
  /** The member the entry is attributed to; `null` when withheld. */
  author_user_id: string | null;
  /** That member's display name, else their email; `null` when withheld. */
  author_name: string | null;
  /** Attributed to the reader: their own words, or the agent's reply to them. */
  own: boolean;
  /** The author's sharing consent withholds the entry: the row has no words to show. */
  withheld: boolean;
  /** The reply a coach's correction is linked to; `null` on every other row. */
  corrects?: CorrectedReply | null;
  /**
   * The name of the coach who wrote a correction — never the group's current
   * coach; `null` on every other row and when that coach's account is gone.
   */
  corrector_name?: string | null;
}

/**
 * What the envelope check found on a reply's sessions, as the platform wrote it.
 *
 * Mirrors `EnvelopeNoticeResponse` in `routes/chat/dto.rs`; the same shape a
 * live turn's `envelope_notice` reply block carries.
 */
export interface EnvelopeNotice {
  /** The notice's heading, in the athlete's locale. */
  heading: string;
  /** One line per session. */
  lines: string[];
}

/**
 * The consents to AI use a reply offered under it, as the platform stored them.
 *
 * Mirrors the `ai_consent` field of `MessageResponse` in `routes/chat/dto.rs`;
 * the same list a live turn's `ai_consent` reply block carries.
 */
export interface MessageAiConsent {
  /** One offer per consent, in the order the reply showed them. */
  consents: AiConsentOffer[];
}

/**
 * The controls persisted with a command reply.
 *
 * Mirrors `MessageActionsResponse` in `routes/chat/dto.rs`; the same shape a
 * live turn's `actions` reply block carries.
 */
export interface MessageActions {
  /** Label for the group, e.g. a picker's card title. */
  title?: string;
  /** The controls, in order. */
  actions: ChatMessageAction[];
}

/**
 * A user's thumbs up/down feedback on a single assistant message.
 *
 * Returned parallel to the messages list (not nested on {@link Message}) so
 * clients hydrate their feedback state directly from the conversation load,
 * and echoed back from the feedback upsert endpoint.
 */
export interface MessageFeedbackEntry {
  /** Message the feedback is attached to. */
  message_id: string;
  /** Rating value. */
  rating: 'up' | 'down';
  /** Optional free-text reason captured on a thumbs-down. */
  comment?: string | null;
}

// ========== PROMPT SUGGESTIONS ==========

/**
 * The canonical six fitness-adapted health pillars — the single source of truth
 * for per-user context, pillar-tagged facts, and prompt categorization. Mirrors
 * the Rust `Pillar` enum. Distinct from the coach-marketplace `AgentCategory`.
 */
export type ActivityPillar =
  | 'training_and_movement'
  | 'fuelling'
  | 'sleep_and_recovery'
  | 'mental_resilience'
  | 'community_and_connection'
  | 'recovery_optimisation';

// ========== COMMON RESPONSE TYPES ==========

/** Standard API metadata */
export interface ApiMetadata {
  timestamp: string;
  api_version: string;
}

/** Standard paginated response structure */
export interface PaginatedResponse<T> {
  items: T[];
  next_cursor: string | null;
  has_more: boolean;
  metadata: ApiMetadata;
}

/** Standard list response structure */
export interface ListResponse<T> {
  items: T[];
  total: number;
  metadata: ApiMetadata;
}

// ========== SLASH COMMANDS ==========

/**
 * One slash command the calling athlete may run.
 *
 * Every field comes out of the server's `commands/**\/*.md` frontmatter by way
 * of the registry `/help` reads, so a client that renders these is showing the
 * same catalogue messaging shows — never a copy of it.
 */
export interface CommandEntry {
  /** Catalogue id and handler-registry key (`group-invite`). */
  name: string;
  /** The string the athlete types (`/group invite`). */
  command: string;
  /**
   * Argument signature (`yes|no`, `[week|today]`), or `null` for a command
   * that takes no arguments.
   */
  args: string | null;
  /** One-line description — the same text `/help` prints. */
  description: string;
  /** Domain grouping (`general`, `group`, `coach`, `data`, …). */
  domain: string;
}

/**
 * One use-case starter an empty thread offers (carnet#829).
 *
 * Mirrors `StarterResponse` in `routes/chat/dto.rs`.
 */
export interface UseCaseStarter {
  /** The catalogue id (`connect`, `last_workout`). */
  id: string;
  /** What the link shows, in the athlete's language. */
  label: string;
  /**
   * What a tap sends as the thread's first line: `uc:<slot>:<id>`. The server
   * resolves it into the command or the question it stands for, so the
   * athlete's bubble shows `label` until the turn echoes those words.
   */
  postback: string;
}

/** Response for `GET /api/chat/starters`. Mirrors `StartersResponse`. */
export interface StartersResponse {
  /** At most three, ranked from the athlete's state, in slot order. */
  starters: UseCaseStarter[];
}

/** Response for `GET /api/commands`. */
export interface CommandCatalogueResponse {
  /**
   * The caller's runnable commands, ordered by domain then command string.
   *
   * Empty is a real answer: a server built without a command catalogue has
   * none to offer, and a client that then shows no palette is correct.
   */
  commands: CommandEntry[];
}
