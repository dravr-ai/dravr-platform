// ABOUTME: The chat turn envelope every surface reads — reply blocks, telemetry, and the terminal turn shape
// ABOUTME: Mirrors crates/pierre-server/src/routes/chat/turn_response.rs; shared verbatim by web and mobile

import type { Message } from './api.js';
import type { DraftState, PlanSubject } from './coach-plan.js';

/**
 * Interactive control attached to a turn, carried inside an `actions` reply
 * block.
 *
 * Frontends render each action as a clickable button; clicking a `postback`
 * re-sends `value` as the user's next message, flowing back through the same
 * dispatcher.
 */
export interface ChatMessageAction {
  /** User-visible button label. */
  label: string;
  /**
   * Action kind. `"postback"` means the frontend should send `value`
   * as the next chat message. `"url"` means open `value` in a browser.
   * Unknown types should be ignored.
   */
  action_type: string;
  /**
   * For `postback`: the text to send as the next user message
   * (e.g. `/agent add @handle`), or a suggestion's opaque postback
   * (`ex:0:1`) the server resolves into its words — show the `label` for it
   * until the turn's `user_message` arrives. For `url`: the absolute URL.
   */
  value: string;
}

/**
 * How the athlete produced a message, as the client saw it (carnet#828).
 *
 * Read by analytics only. There is no `use_case`: a tapped suggestion sends
 * its postback and the server names it — a client never claims one.
 */
export type MessageOrigin = 'typed' | 'draft' | 'chip';

/** How a client dispatches one message beyond its text. */
export interface TurnSendOptions {
  /**
   * What the athlete's bubble shows until the server echoes the line it wrote
   * — a tapped suggestion's label in place of the postback it sends.
   */
  display?: string;
  /** How the athlete produced the message; absent means typed. */
  origin?: MessageOrigin;
}

/**
 * `POST /api/chat/conversations/{id}/messages` body.
 *
 * Mirrors `SendMessageRequest` in `routes/chat/dto.rs`.
 */
export interface SendMessageRequest {
  content: string;
  /** How the athlete produced the message; absent means typed. */
  origin?: MessageOrigin;
  /**
   * The id of a group room entry the message quotes — a coach's "Adjust plan
   * from this" on their athlete's message (carnet#1249). Accepted only in the
   * caller's own thread about that athlete; the server copies the words from
   * the room, never from the client.
   */
  quote_entry_id?: string;
}

/** One flagged claim, ready to render as a chip. */
export interface ReplyVerdictChip {
  /** The claim's own sentence, verbatim. */
  claim: string;
  /** `true` when the claim violated a deterministic bound. */
  contradicted: boolean;
}

/**
 * One consent to AI use the athlete can give from under a reply: a read on
 * the turn withheld that provider's data because the consent is not given.
 *
 * Mirrors the `ai_consent` block of `ReplyBlockResponse` in
 * `routes/chat/turn_response.rs`; a history row carries the same list.
 */
export interface AiConsentOffer {
  /** The consent key `PUT /api/providers/{provider}/ai-consent` takes (`garmin`). */
  provider: string;
  /** The connected services the withheld recordings came through (`intervals_icu`); empty when none. */
  relayed_through: string[];
}

/** A platform notice attached to a turn. */
export type ReplyNotice = {
  kind: 'quota_warning';
  level: 'approaching' | 'burst';
  current: number;
  limit: number;
  resets_at: string;
};

/**
 * One renderable piece of an assistant reply.
 *
 * The server has already decided which pieces this surface gets: it read the
 * surface's render capabilities and produced this ordered list. Clients lay
 * out what they are given and reconstruct nothing — there is no "if
 * activity_list is present, draw a panel" sniffing left to do.
 */
export type ReplyBlock =
  | { type: 'prose'; text: string }
  /** A chart or table, already resolved into positioned primitives. */
  | { type: 'scene'; scene_blocks: string }
  /** A chart to fetch as an image. */
  | { type: 'scene_image'; url: string; mime_type: string; caption?: string }
  /**
   * A schema-validated workout plan, rendered as a card. In a coach's plan
   * thread the card can show the coach's draft for the thread's athlete:
   * `subject` names that athlete and `draft` is where the draft stands. Both
   * are absent on every other card.
   */
  | { type: 'workout_plan'; plan: unknown; subject?: PlanSubject; draft?: DraftState | null }
  /** The athlete's activities, rendered as their own panel. */
  | { type: 'activity_list'; text: string }
  /** Claim-verification results attached to the reply. */
  | { type: 'verdicts'; chips: ReplyVerdictChip[] }
  /** Controls the athlete can press. */
  | { type: 'actions'; title?: string; actions: ChatMessageAction[] }
  /** A provider connection needs re-authorizing. */
  | {
      type: 'reconnect';
      provider: string;
      display_name: string;
      url: string;
      /** Why, said beside the control; empty when the reply's prose says it. */
      text: string;
    }
  /**
   * A switch per consent to AI use the turn's reads were withheld for, so the
   * athlete can give it under the reply (carnet#1968).
   */
  | { type: 'ai_consent'; consents: AiConsentOffer[] }
  /**
   * What the envelope check found on this turn's sessions, in the platform's
   * own translated sentences: a heading, then one line per session. The
   * agent can explain a warning but never drop it.
   */
  | { type: 'envelope_notice'; heading: string; lines: string[] }
  /** A platform notice about the turn. */
  | { type: 'notice'; notice: ReplyNotice };

/** Cost and provenance facts about a turn. Not for rendering. */
export interface TurnTelemetry {
  model: string;
  provider_name: string;
  tool_calls_count: number;
  tools_called: string[];
  /**
   * What each of `tools_called` did for the athlete, as its step's catalogue
   * key (`chat.turn.step.*`), in the same order.
   */
  tool_steps: string[];
  execution_time_ms: number;
  /** Request parameters the serving provider reported ignoring; absent when it honored all of them. */
  provider_warnings?: string[];
}

/** The assistant side of a turn. */
export interface AssistantTurn {
  /** The persisted assistant message — the durable transcript row. */
  message: Message;
  /** What to render, in order. */
  blocks: ReplyBlock[];
  /**
   * Finish reason. `"command"` marks a turn a slash-command handler answered
   * rather than the LLM, so a client can skip LLM-specific treatments.
   */
  finish_reason?: string;
}

/**
 * One completed chat turn, exactly as the wire carries it.
 *
 * The terminal document of a turn on every in-app surface: the whole body of
 * a single-JSON answer, and the payload of the `done` frame when the same
 * turn is delivered progressively. Both come out of one server-side egress,
 * so a client never has two shapes to reconcile.
 */
export interface TurnEnvelope {
  /** Correlation id matching the server's log lines for this turn. */
  turn_id: string;
  user_message: Message;
  assistant: AssistantTurn;
  conversation_updated_at: string;
  /**
   * The conversation the athlete is now on, when the turn moved them.
   *
   * Absent on every ordinary turn. `/reset` sets it: the thread this turn was
   * posted to is archived and the next one belongs here, so a client that
   * reads back an id different from the one it posted to opens that thread.
   * `/group create` sets it when it files the new group's chat beside the
   * thread, and the command's own rows are filed there, not in the thread
   * posted to.
   */
  rotated_to_conversation_id?: string;
  /**
   * The divider of the topic this turn opened, when `/reset` was typed in the
   * athlete's personal thread. Nothing rotates — the athlete stays on the
   * thread — but the divider was written before the turn's own rows, so a
   * client that reads this re-reads the thread to draw it in place.
   */
  opened_topic_divider_id?: string;
  /**
   * The opening an agent posted because this turn bound it into the thread
   * (`/agent add`, or `/group create` adopting the thread).
   *
   * Absent on every other turn. The row is already in the transcript, after
   * the command's answer, with its starter questions in `actions`; a client
   * appends it after `assistant` instead of re-reading the thread.
   */
  welcome_message?: Message;
  telemetry: TurnTelemetry;
}

/**
 * Something the turn is doing, observed while it was still running.
 *
 * Each event is a snapshot of that activity's latest known state, so a
 * consumer can either accumulate by `id` or simply render the most recent one
 * it received. Mirrors `pierre_services::chat_stream::TurnProgress`.
 */
export interface TurnProgress {
  /**
   * Whether this is a pipeline stage the turn passes through, or a tool the
   * model asked for. The two read differently to an athlete — a stage says
   * what the agent is doing, a tool names what it is looking at.
   */
  kind: 'stage' | 'tool';
  /** Stable id: the stage's name, or the tool call's protocol id. */
  id: string;
  /** The stage name, or the tool's name as the call reports it. Never shown. */
  title: string;
  /**
   * Latest state, in the producer's own vocabulary: `"started"` /
   * `"finished"` for a stage, and the ACP call state (`"Pending"`,
   * `"InProgress"`, `"Completed"`, …) for a tool.
   */
  status: string;
  /**
   * For a tool, what the call does for the athlete, as the catalogue key
   * (`chat.turn.step.*`) the server chose for the tool; absent on a stage.
   * The one source of a step's words (carnet#1887).
   */
  step?: string;
}

/**
 * The caller's question a turn is still answering, as the newest window of a
 * thread's messages reports it. Mirrors `AwaitingReply` in
 * `crates/pierre-server/src/routes/chat/dto.rs`.
 *
 * A turn runs on past the request that started it, so a client that reloads
 * mid-turn learns from this that a reply is still coming.
 */
export interface AwaitingReply {
  /** Id of the question row. */
  question_id: string;
  /** When the question was asked (RFC 3339), as its row carries it. */
  asked_at: string;
}
