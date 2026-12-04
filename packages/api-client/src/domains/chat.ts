// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Chat domain API - conversations, history, feedback, and the single turn send
// ABOUTME: sendTurn is the ONE way any surface puts a message on the wire and reads the turn back

import { AxiosError, type AxiosInstance } from 'axios';
import type {
  AthletePlanResponse,
  AwaitingReply,
  ChatMessageAction,
  ClaimVerdict,
  CommandCatalogueResponse,
  CommandEntry,
  Conversation,
  ConversationParticipant,
  ConversationParticipantsResponse,
  AddedSession,
  DraftDayRequest,
  HandDayRequest,
  SessionExpect,
  FamilyCatalogueResponse,
  Message,
  MessageFeedbackEntry,
  MessageOrigin,
  PhysiologyAnchorEdit,
  PhysiologyResponse,
  PublishSubjectPlanRequest,
  PublishSubjectPlanResult,
  SendMessageRequest,
  SessionPreview,
  SessionPreviewRequest,
  SportAnchorName,
  SportFamily,
  StartersResponse,
  SubjectPlanHistory,
  SubjectPlanHistoryQuery,
  SubjectPlanResponse,
  TurnEnvelope,
  UseCaseStarter,
} from '@pierre/shared-types';
import {
  parseAthletePlanResponse,
  parseFamilyCatalogueResponse,
  parsePhysiologyResponse,
  parsePlanPublishConflict,
  parsePublishedSubjectPlan,
  parseSessionPreview,
  parseSubjectPlanHistory,
  parseSubjectPlanResponse,
} from '@pierre/shared-types';
import type { PlatformAdapter } from '../types/platform';
import { ENDPOINTS } from '../core/endpoints';
import { requireShape } from '../core/shape';
import { readBodyProgressively } from '../core/body-reader';
import {
  parseTurnBody,
  TurnIdleAbortedError,
  TurnRequestError,
  type TurnCallbacks,
} from '../core/turn-stream';
import { readHeader, recoverFromRefusal } from '../core/auth-challenge';

// Re-export types for consumers
export type {
  AthletePlanResponse,
  ChatMessageAction,
  ClaimVerdict,
  CommandCatalogueResponse,
  CommandEntry,
  Conversation,
  ConversationParticipant,
  ConversationParticipantsResponse,
  Message,
  MessageFeedbackEntry,
  PublishSubjectPlanRequest,
  PublishSubjectPlanResult,
  SubjectPlanHistory,
  SubjectPlanHistoryQuery,
  SubjectPlanResponse,
  TurnEnvelope,
  UseCaseStarter,
};

export interface ConversationsResponse {
  conversations: Conversation[];
  /** How many conversations the caller takes part in, not the page length. */
  total: number;
}

export interface MessagesResponse {
  messages: Message[];
  /**
   * The caller's own thumbs up/down feedback on the returned messages, keyed
   * by `message_id`. Absent/empty when the caller has left no feedback in the
   * conversation. Clients hydrate their per-message feedback state from this.
   */
  feedback?: MessageFeedbackEntry[];
  /**
   * Whether older messages remain before the first one returned. A thread is
   * read in windows from the newest back; the next window is asked for with
   * `before` set to the oldest message held.
   */
  has_more?: boolean;
  /**
   * The caller's question a turn is still answering, or `null`. Set only on
   * the newest window: a client that reloaded mid-turn shows the reply as
   * coming and re-reads the thread until it lands or this turns `null`.
   * Optional because a cache entry the client wrote itself may not carry it.
   */
  awaiting_reply?: AwaitingReply | null;
}

/** Which window of a thread to read. */
export interface MessageWindow {
  /** Messages per window (the server clamps it to 1–200; 100 when absent). */
  limit?: number;
  /** The oldest message already held: the window holds the ones before it. */
  before?: string;
  /**
   * Read without counting as read: the caller's thread is off screen (a
   * hidden tab), so the read marker stays put and a missed reply still
   * badges the thread. Only the newest window ever moves the marker.
   */
  peek?: boolean;
}

/**
 * The claim verdicts attached to one conversation's messages.
 *
 * The same `claim_verdicts` rows the admin read returns; this endpoint stays
 * inside the chat domain so the chat UI can render chips and open a drawer
 * without going through the admin permission gate.
 */
export interface ChatVerdictsResponse {
  /** One row per flagged claim, newest first. */
  verdicts: ClaimVerdict[];
  /** How many rows the conversation has in total. */
  total: number;
}

/** What the server answers a stop with. */
export interface StopTurnResponse {
  /**
   * `true` when the running turn was closed with the stopped notice. `false`
   * when there was nothing left to stop — the reply had already landed.
   */
  stopped: boolean;
}

/**
 * The reply's resolved scenes, when the surface draws them inline.
 *
 * The one block a client reads off the finished envelope rather than through
 * `sendTurn`'s `onBlock` walk: it goes into the persisted transcript row the
 * client builds from `onDone`, not into a panel keyed beside it.
 */
export function replySceneBlocks(turn: TurnEnvelope): string | undefined {
  const block = turn.assistant.blocks.find(b => b.type === 'scene');
  return block?.type === 'scene' ? block.scene_blocks : undefined;
}

/**
 * Everything {@link ChatApi.sendTurn} accepts beyond the message itself.
 *
 * The callbacks are the turn's only outcome channel — `sendTurn` resolves
 * either way, having called exactly one of `onDone` / `onError`.
 */
export interface SendTurnOptions extends TurnCallbacks {
  /**
   * Aborts the turn's request and drops its open body.
   *
   * The client's idle contract owns one: a tab left alone with a turn still
   * streaming holds a server instance warm indefinitely, so the idle watch
   * aborts it once the client has gone the full idle threshold without an
   * interaction. Only the stream stops — the server finishes the turn and
   * persists its reply regardless, and the client re-reads the conversation
   * when the athlete returns. `onError` receives a sentence that says so
   * rather than the runtime's own abort text.
   */
  signal?: AbortSignal;
  /**
   * How the athlete produced the message: a pre-filled draft, a chip beside
   * their data, or typed (the default, and what an absent value means).
   */
  origin?: MessageOrigin;
  /**
   * The id of the group room entry the message quotes (`quote_entry_id`) — a
   * coach's "Adjust plan from this" on their athlete's room message, sent to
   * the coach's own thread about that athlete (carnet#1249). The server reads
   * the words from the room; a quote it will not carry refuses the whole
   * send with a `details.reason` (`RoomQuoteRefusalReason`).
   */
  quoteEntryId?: string;
}

/** The body one turn is posted with: the message, and only the options it carries. */
function sendMessageBody(content: string, options?: SendTurnOptions): SendMessageRequest {
  return {
    content,
    ...(options?.origin ? { origin: options.origin } : {}),
    ...(options?.quoteEntryId ? { quote_entry_id: options.quoteEntryId } : {}),
  };
}

/**
 * Build the headers one turn goes out with.
 *
 * `sendTurn` is the one request in the package that bypasses the axios
 * instance — it needs the raw body to read frames from — so the interceptor's
 * work is done here instead: the bearer token where the platform stores one
 * (mobile), the CSRF token, and the client-platform header that decides which
 * in-app `SurfaceId` the turn resolves to server-side.
 */
async function turnHeaders(adapter: PlatformAdapter): Promise<Record<string, string>> {
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    // Ask for frames. The server opens an event stream when the surface
    // declares a delta channel and answers a slash command with a single
    // JSON document regardless; one parser reads both.
    Accept: 'text/event-stream, application/json',
    'X-Client-Platform': adapter.platform,
  };
  const token = await adapter.authStorage.getToken();
  if (token) headers.Authorization = `Bearer ${token}`;
  const csrf = await adapter.authStorage.getCsrfToken();
  if (csrf) headers['X-CSRF-Token'] = csrf;
  return headers;
}

/** Turn a refused request into the error a caller can both read and format. */
async function requestFailure(response: Response): Promise<TurnRequestError> {
  const body = (await response.json().catch(() => null)) as
    | { message?: string; error?: string }
    | null;
  const message = body?.message ?? body?.error ?? `The server answered ${response.status}.`;
  return new TurnRequestError(message, response.status, body);
}

/**
 * Run the session recovery a refused turn is owed.
 *
 * `sendTurn` bypasses the axios instance, so it also bypassed the response
 * interceptor that clears a dead session and drives re-authentication — on the
 * one endpoint an athlete spends the whole session in. A credential that went
 * insufficient mid-conversation therefore drew an error bubble in the thread
 * and nothing else: no sign-out, no login screen, and the next message drew
 * the same bubble.
 *
 * Calls the same recovery the interceptor calls, rather than agreeing with it,
 * so there is no second opinion about which refusals re-authentication fixes
 * and neither path can sign an athlete out of a role they simply do not hold.
 */
async function recoverFromRefusedTurn(
  adapter: PlatformAdapter,
  response: Response,
  failure: TurnRequestError
): Promise<void> {
  await recoverFromRefusal(
    adapter,
    response.status,
    readHeader(response.headers, 'www-authenticate'),
    failure
  );
}

/** What onboarding's Start, or an athlete's first chat, asks of the personal thread. */
export interface OpenTopicOptions {
  /** The agent the topic is with, when the athlete picked one. */
  agent_id?: string;
  /** The athlete sends the topic's first line at once (a tapped starter), so
   *  the agent's welcome, which offers the same starters, is not posted. */
  athlete_speaks_first?: boolean;
}

/** The topic `openPersonalTopic` opened. */
export interface OpenTopicResponse {
  /** The personal thread, as it stands with the topic opened. */
  conversation: Conversation;
  /** The divider row the topic opened with; absent when the current topic
   *  held no turn yet, so it already was the fresh start a divider marks. */
  divider?: Message | null;
}

export interface CreateConversationOptions {
  /** A title the athlete typed. Omitted, the server names the thread after
   *  its group, else its agent, else the moment it started, in the athlete's
   *  language — so no client invents a title of its own. */
  title?: string;
  model?: string;
  /** Coach to attach to the conversation; the coach's system_prompt
   *  is resolved server-side at runtime. */
  agent_id?: string;
  /** Coaching group to scope the conversation to. When set, the
   *  server-side prompt-assembly stage injects group context (member
   *  roster, peer training data subject to per-member consent,
   *  role-aware summaries). The caller must be an active member of
   *  the group; the REST endpoint rejects non-members with 403. */
  group_id?: string;
  /** The thread is created to carry the athlete's first line at once (a
   *  composer that creates its thread on send, a prompt queued before any
   *  thread existed). The agent bound to it then posts no welcome — the
   *  athlete spoke first, and its first reply introduces it. */
  athlete_speaks_first?: boolean;
}

/**
 * Creates the chat API methods bound to an axios instance.
 *
 * The adapter comes along because one method — {@link ChatApi.sendTurn} —
 * reads a response body frame by frame, which axios cannot do in a browser.
 * It carries the platform's body reader and the auth material the axios
 * interceptors would otherwise have attached.
 */
export function createChatApi(axios: AxiosInstance, adapter: PlatformAdapter) {
  return {
    /**
     * List all conversations for the current user.
     */
    async getConversations(limit = 50, offset = 0): Promise<ConversationsResponse> {
      const response = await axios.get<ConversationsResponse>(
        `${ENDPOINTS.CHAT.CONVERSATIONS}?limit=${limit}&offset=${offset}`
      );
      return response.data;
    },

    /**
     * List the slash commands this caller may actually run.
     *
     * The server resolves the listing per caller through the same availability
     * predicates `/help` asks each handler, so the palette a client builds from
     * this never offers a command the caller would be refused. Pass the open
     * conversation so group-scoped commands answer for the group that
     * conversation is bound to rather than the caller's first group.
     */
    async listCommands(conversationId?: string): Promise<CommandEntry[]> {
      const url = conversationId
        ? `${ENDPOINTS.COMMANDS}?conversation_id=${encodeURIComponent(conversationId)}`
        : ENDPOINTS.COMMANDS;
      const response = await axios.get<CommandCatalogueResponse>(url);
      return response.data.commands;
    },

    /**
     * The use-case starters an empty thread offers, ranked from the athlete's
     * state for the agent a new thread would be bound to — at most three.
     *
     * Each read counts as one showing of them, which is how the server
     * retires a starter the athlete keeps passing over: ask once per time
     * the empty thread is drawn, not on every focus.
     */
    async listStarters(): Promise<UseCaseStarter[]> {
      const response = await axios.get<StartersResponse>(ENDPOINTS.CHAT.STARTERS);
      return response.data.starters;
    },

    /**
     * Create a new conversation.
     */
    async createConversation(options?: CreateConversationOptions): Promise<Conversation> {
      const response = await axios.post<Conversation>(
        ENDPOINTS.CHAT.CONVERSATIONS,
        options ?? {}
      );
      return response.data;
    },

    /**
     * The caller's personal thread: the one continuous conversation Home
     * opens. The server resolves it — adopting the athlete's newest thread of
     * their own the first time — so every client and every server job agrees
     * on which thread it is. `null` for an athlete who has none yet: nothing
     * is forged for a look, and "+" or a starter opens it.
     */
    async getPersonalConversation(): Promise<Conversation | null> {
      const response = await axios.get<{ conversation: Conversation | null }>(
        ENDPOINTS.CHAT.PERSONAL
      );
      return response.data.conversation ?? null;
    },

    /**
     * Open a new topic in the personal thread — onboarding's Start, and the
     * first chat of an athlete who has no personal thread yet (it forges one).
     * A divider row, after which the coach reads the thread afresh; with
     * `agent_id` the thread is rebound to that agent, whose welcome opens the
     * topic. No cap applies. A new chat once the thread exists is
     * `createConversation` instead, which leaves this thread as it was
     * (carnet#1473).
     */
    async openPersonalTopic(options?: OpenTopicOptions): Promise<OpenTopicResponse> {
      const response = await axios.post<OpenTopicResponse>(
        ENDPOINTS.CHAT.PERSONAL_TOPICS,
        options ?? {}
      );
      return response.data;
    },

    /**
     * The caller's conversation in a group's room: the one they already hold
     * there, else one the server opens now. Asking again returns the same
     * room, so a second tap never makes a second one. 403 when the caller is
     * neither a member nor the group's human coach.
     */
    async openGroupRoom(groupId: string): Promise<Conversation> {
      const response = await axios.post<Conversation>(ENDPOINTS.CHAT.GROUP_ROOM(groupId));
      return response.data;
    },

    /**
     * Open the caller's plan thread for one athlete of a group they coach —
     * the one thread per coach per athlete where the coach works on that
     * athlete's plan (carnet#1070). The server checks the coaching link by id
     * (the caller is the group's coach, the athlete a live member who shares
     * with them, one home tenant) and answers the existing thread, un-archived,
     * or a new one bound to the group's agent. A failed check is a refusal
     * (403 / 404 / 409), never a thread.
     */
    async openAthleteThread(athleteUserId: string, groupId: string): Promise<Conversation> {
      const response = await axios.post<Conversation>(ENDPOINTS.CHAT.ATHLETE_THREAD(athleteUserId), {
        group_id: groupId,
      });
      return response.data;
    },

    /**
     * A coached athlete's live plan as their coach reads it from Group info,
     * read-only and without opening the plan thread (carnet#1244). `live` is
     * `null` when the athlete has no published plan. The coaching-link
     * refusals (403 / 404 / 409) reject, and so does 403 `plans_disabled`
     * when the athlete's workspace turned plans off.
     */
    async getAthletePlan(athleteUserId: string, groupId: string): Promise<AthletePlanResponse> {
      const endpoint = ENDPOINTS.CHAT.ATHLETE_PLAN(athleteUserId);
      const response = await axios.get<unknown>(endpoint, { params: { group_id: groupId } });
      return requireShape(parseAthletePlanResponse(response.data), endpoint);
    },

    /**
     * A coached athlete's thresholds per sport as their coach reads them from
     * Group info (carnet#1561), worded in the coach's language and units. The
     * coaching-link refusals (403 / 404 / 409) reject, 403
     * `coach_sharing_revoked` among them.
     */
    async getAthletePhysiology(athleteUserId: string, groupId: string, locale?: string): Promise<PhysiologyResponse> {
      const endpoint = ENDPOINTS.CHAT.ATHLETE_PHYSIOLOGY(athleteUserId);
      const response = await axios.get<unknown>(endpoint, {
        params: locale ? { group_id: groupId, locale } : { group_id: groupId },
      });
      return requireShape(parsePhysiologyResponse(response.data), endpoint);
    },

    /**
     * Set one of a coached athlete's thresholds as their coach, stored as set
     * by a coach, the athlete told; answers as `getAthletePhysiology` does. A
     * value the server refuses rejects with its 400, a coaching-link refusal
     * with its own status.
     */
    async updateAthletePhysiologyAnchor(
      athleteUserId: string,
      groupId: string,
      sport: SportFamily,
      anchor: SportAnchorName,
      edit: PhysiologyAnchorEdit,
      locale?: string,
    ): Promise<PhysiologyResponse> {
      const endpoint = ENDPOINTS.CHAT.ATHLETE_PHYSIOLOGY_ANCHOR(athleteUserId, sport, anchor);
      const response = await axios.put<unknown>(endpoint, edit, {
        params: locale ? { group_id: groupId, locale } : { group_id: groupId },
      });
      return requireShape(parsePhysiologyResponse(response.data), endpoint);
    },

    /**
     * The plan thread's athlete as the coach reads them: their live plan and
     * the coach's draft over it, with where that draft stands. 404 for a
     * thread bound to no athlete; the coaching-link refusals otherwise.
     */
    async getSubjectPlan(conversationId: string): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_PLAN(conversationId);
      const response = await axios.get<unknown>(endpoint);
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /**
     * Publish the coach's draft as the athlete's live plan; the athlete is
     * notified. The athlete's plan having moved under the draft — a week both
     * changed, or a re-laid season — is answered 409 `plan_publish_conflict`,
     * which resolves as a `conflict` result rather than rejecting: the coach
     * decides what happens next, and `overwrite_athlete_changes` is how they
     * publish anyway. Every other refusal rejects as usual.
     */
    async publishSubjectPlan(
      conversationId: string,
      request: PublishSubjectPlanRequest,
    ): Promise<PublishSubjectPlanResult> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_PLAN_PUBLISH(conversationId);
      const response = await axios.post<unknown>(endpoint, request, {
        validateStatus: (status) => (status >= 200 && status < 300) || status === 409,
      });
      if (response.status === 409) {
        const conflict = parsePlanPublishConflict(response.data);
        if (conflict === null) {
          // A 409 that is not the conflict is a refusal like any other, and
          // rejects in the shape every caller already classifies.
          throw new AxiosError(
            `${endpoint} refused with 409`,
            AxiosError.ERR_BAD_REQUEST,
            response.config,
            response.request,
            response,
          );
        }
        return { status: 'conflict', conflict };
      }
      return { status: 'published', published: requireShape(parsePublishedSubjectPlan(response.data), endpoint) };
    },

    /**
     * Throw the coach's draft away. The athlete's live plan stays as it is
     * and nothing reaches them. 404 `no_draft` when there is none.
     */
    async discardSubjectPlanDraft(conversationId: string): Promise<void> {
      await axios.delete(ENDPOINTS.CHAT.SUBJECT_PLAN_DRAFT(conversationId));
    },

    /**
     * The workout families the plan thread's athlete's agent offers, with
     * each preset's evidence ranges, for the coach's "build from family"
     * editor (carnet#1515). Names and purpose labels in the coach's locale.
     */
    async getSubjectFamilies(conversationId: string, locale?: string): Promise<FamilyCatalogueResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_FAMILIES(conversationId);
      const response = await axios.get<unknown>(endpoint, { params: locale ? { locale } : undefined });
      return requireShape(parseFamilyCatalogueResponse(response.data), endpoint);
    },

    /**
     * The session a build makes for one of the athlete's days: its steps on
     * the athlete's stored anchors, what the kernel derives, and the
     * warn-only envelope findings. Nothing is saved; a value outside the
     * preset's range is measured, never refused (D3).
     */
    async previewSubjectSession(
      conversationId: string,
      request: SessionPreviewRequest,
      locale?: string,
    ): Promise<SessionPreview> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_SESSION_PREVIEW(conversationId);
      const response = await axios.post<unknown>(endpoint, request, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSessionPreview(response.data), endpoint);
    },

    /**
     * Save a build over session `position` of a date in the coach's draft of
     * the athlete's plan, opening the draft from the live plan when the coach
     * holds none. `expect` is the session as the card showed it; a position
     * that now holds another session is refused (409 `session_moved`). The
     * athlete sees nothing until the coach publishes. Answers the subject plan
     * as `getSubjectPlan` reads it after the write.
     */
    async saveSubjectDraftDay(
      conversationId: string,
      date: string,
      position: number,
      build: DraftDayRequest,
      expect: SessionExpect,
      locale?: string,
    ): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_DAY(conversationId, date, position);
      const response = await axios.put<unknown>(endpoint, { build, expect }, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /**
     * Save a session the coach wrote by hand, or a rest day, over session
     * `position` of a date in the coach's draft (carnet#1714, #1716). The
     * draft keeps the session as it stood before the coach's first edit.
     */
    async saveSubjectDraftHandDay(
      conversationId: string,
      date: string,
      position: number,
      day: HandDayRequest,
      expect: SessionExpect,
      locale?: string,
    ): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_HAND_DAY(conversationId, date, position);
      const response = await axios.put<unknown>(endpoint, { day, expect }, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /**
     * Put session `position` back as it stood before the coach's first edit,
     * or remove it when the coach added it (carnet#1714, #1716).
     */
    async restoreSubjectDraftDay(
      conversationId: string,
      date: string,
      position: number,
      expect: SessionExpect,
      locale?: string,
    ): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_DAY_RESTORE(conversationId, date, position);
      const response = await axios.post<unknown>(endpoint, { expect }, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /** Remove session `position` from a date that holds more than one, in the coach's draft (carnet#1716). */
    async removeSubjectDraftDay(
      conversationId: string,
      date: string,
      position: number,
      expect: SessionExpect,
      locale?: string,
    ): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_DAY_REMOVE(conversationId, date, position);
      const response = await axios.post<unknown>(endpoint, { expect }, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /**
     * Make (`on`) or take off the coach's call on session `position` of a
     * date in the coach's draft, « C'est mon choix » (carnet#1814), opening
     * the draft from the live plan when the coach holds none. The session
     * itself is left as it stands; `expect` is the session as the card showed
     * it (409 `session_moved` otherwise). Answers the subject plan as
     * `getSubjectPlan` reads it after the write.
     */
    async setSubjectDraftDayCoachCall(
      conversationId: string,
      date: string,
      position: number,
      on: boolean,
      expect: SessionExpect,
      locale?: string,
    ): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_DAY_COACH_CALL(conversationId, date, position);
      const response = await axios.put<unknown>(endpoint, { on, expect }, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /** Add a session at the end of a date's entries in the coach's draft, marked as the coach's (carnet#1716). */
    async addSubjectDraftSession(
      conversationId: string,
      date: string,
      session: AddedSession,
      locale?: string,
    ): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_SESSIONS(conversationId, date);
      const response = await axios.post<unknown>(endpoint, session, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /**
     * Put the live plan's entries back on a date of the coach's draft, whole,
     * in place of every entry the draft holds there — the workspace's
     * « Refuser » on a date the agent proposed (carnet#1815). Names no
     * session: a date already holding the live entries, or a coach with no
     * draft, is answered as it stands and opens no draft. Answers the subject
     * plan as `getSubjectPlan` reads it after the write.
     */
    async revertSubjectDraftDate(conversationId: string, date: string, locale?: string): Promise<SubjectPlanResponse> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_DRAFT_DATE_REVERT(conversationId, date);
      const response = await axios.post<unknown>(endpoint, undefined, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseSubjectPlanResponse(response.data), endpoint);
    },

    /**
     * The changes the coach and the thread's agent made to the athlete's plan
     * in the coach's workspace, newest first (carnet#1815): each day write,
     * each save the agent made into the draft, each publish and discard, with
     * the dates it touched. `before` (the oldest `created_at` held) reads the
     * page after; `limit` is clamped to 1..100 by the server.
     */
    async getSubjectPlanHistory(
      conversationId: string,
      query: SubjectPlanHistoryQuery = {},
    ): Promise<SubjectPlanHistory> {
      const endpoint = ENDPOINTS.CHAT.SUBJECT_PLAN_HISTORY(conversationId);
      const params = {
        ...(query.before === undefined ? {} : { before: query.before }),
        ...(query.limit === undefined ? {} : { limit: query.limit }),
      };
      const response = await axios.get<unknown>(endpoint, {
        params: Object.keys(params).length > 0 ? params : undefined,
      });
      return requireShape(parseSubjectPlanHistory(response.data), endpoint);
    },

    /**
     * Update a conversation (e.g., change title).
     */
    async updateConversation(
      conversationId: string,
      updates: { title?: string }
    ): Promise<Conversation> {
      const response = await axios.put<Conversation>(
        ENDPOINTS.CHAT.CONVERSATION(conversationId),
        updates
      );
      return response.data;
    },

    /**
     * Delete a conversation.
     */
    async deleteConversation(conversationId: string): Promise<void> {
      await axios.delete(ENDPOINTS.CHAT.CONVERSATION(conversationId));
    },

    /**
     * Get one window of a conversation's messages, oldest first: the newest
     * by default, or the one before `window.before`.
     */
    async getConversationMessages(
      conversationId: string,
      window: MessageWindow = {}
    ): Promise<MessagesResponse> {
      const params: Record<string, string | number> = {};
      if (window.limit !== undefined) params.limit = window.limit;
      if (window.before) params.before = window.before;
      if (window.peek) params.peek = 'true';
      const response = await axios.get<MessagesResponse>(
        ENDPOINTS.CHAT.MESSAGES(conversationId),
        { params }
      );
      return response.data;
    },

    /**
     * Who is in a conversation, owner first. 404 when the caller is not a
     * participant — the same answer a stranger gets from every conversation
     * route, so a thread's existence is never disclosed outside it.
     */
    async listParticipants(conversationId: string): Promise<ConversationParticipant[]> {
      const response = await axios.get<ConversationParticipantsResponse>(
        ENDPOINTS.CHAT.PARTICIPANTS(conversationId)
      );
      return response.data.participants;
    },

    /**
     * Add a user to a conversation the caller participates in. The user must
     * be a member of the conversation's tenant (403 otherwise); re-adding an
     * existing participant is idempotent and returns their row as it stands.
     */
    async addParticipant(
      conversationId: string,
      userId: string,
    ): Promise<ConversationParticipant> {
      const response = await axios.post<ConversationParticipant>(
        ENDPOINTS.CHAT.PARTICIPANTS(conversationId),
        { user_id: userId },
      );
      return response.data;
    },

    /**
     * Remove a member from a conversation the caller participates in. The
     * owner cannot be removed (400); a user who is not in the thread is a 404.
     */
    async removeParticipant(conversationId: string, userId: string): Promise<void> {
      await axios.delete(ENDPOINTS.CHAT.PARTICIPANT(conversationId, userId));
    },

    /**
     * Advance the caller's read marker on a conversation — up to
     * `upToMessageId`, or to the newest `user`/`assistant` row when omitted.
     * A room thread names `upToEntryId` instead: the newest room entry it
     * shows, which never lands in the caller's own conversation (carnet#1988);
     * naming it wins over a message id, since the server refuses both.
     * Monotonic server-side: re-marking an older row than the marker already
     * covers changes nothing, so two tabs racing cannot resurrect unread rows.
     * A caller who is not a participant, and an entry of another room, get 404.
     */
    async markConversationRead(
      conversationId: string,
      upToMessageId?: string,
      upToEntryId?: string
    ): Promise<void> {
      await axios.post(
        ENDPOINTS.CHAT.READ(conversationId),
        upToEntryId ? { up_to_entry_id: upToEntryId } : { up_to_message_id: upToMessageId }
      );
    },

    /**
     * Clear the caller's read marker — mark the thread unread, so every
     * `user`/`assistant` row counts as unread again until it is opened.
     * Idempotent for a participant; a stranger gets 404.
     */
    async markConversationUnread(conversationId: string): Promise<void> {
      await axios.delete(ENDPOINTS.CHAT.READ(conversationId));
    },

    /**
     * Fetch the claim verdicts attached to the messages in a
     * conversation. Returns an empty array if the verification pipeline
     * has not produced any verdicts yet (or the feature is disabled).
     */
    async getConversationVerdicts(conversationId: string): Promise<ChatVerdictsResponse> {
      const response = await axios.get<ChatVerdictsResponse>(
        ENDPOINTS.CHAT.VERDICTS(conversationId)
      );
      return response.data;
    },

    /**
     * Send one turn and read it back.
     *
     * The only way any surface puts a chat message on the wire. Web and
     * mobile call this same method, over the same request, through the same
     * frame parser — which is what makes a server-side capability reach both
     * clients instead of whichever one its author happened to be editing.
     *
     * The callbacks describe the turn as it unfolds: `onProgress` for tool
     * calls the pipeline observed, `onDelta` for assistant text arriving
     * ahead of the reply (the Copilot ACP and Anthropic API heads produce
     * it) and `onRetract` when that text turns out not to be the reply, then
     * exactly one terminal callback — `onBlock` for each renderable piece of
     * the finished reply followed by `onDone`, or `onError`. It resolves
     * rather than rejecting, because the callbacks already carry the outcome.
     *
     * Everything the caller learns rides this one response body. There is no
     * second stream to open and no run id to correlate.
     */
    async sendTurn(
      conversationId: string,
      content: string,
      options?: SendTurnOptions,
    ): Promise<void> {
      let turn: TurnEnvelope;
      try {
        const response = await fetch(
          `${axios.defaults.baseURL ?? ''}${ENDPOINTS.CHAT.MESSAGES(conversationId)}`,
          {
            method: 'POST',
            headers: await turnHeaders(adapter),
            body: JSON.stringify(sendMessageBody(content, options)),
            credentials: adapter.turnCredentials,
            signal: options?.signal,
          },
        );
        if (!response.ok) {
          // Recover before the throw: the caller's `onError` renders the
          // refusal, but only this path can act on it, and a caller that just
          // re-rendered a stranded session would never learn it was stranded.
          const failure = await requestFailure(response);
          await recoverFromRefusedTurn(adapter, response, failure);
          throw failure;
        }
        // `onBlock` is dispatched by the body reader, not here: a streamed
        // turn fires each block as the server decides it, and a single-JSON
        // answer walks the envelope's list. One place, both shapes.
        turn = await parseTurnBody(readBodyProgressively(response), {
          onDelta: options?.onDelta,
          onRetract: options?.onRetract,
          onProgress: options?.onProgress,
          onBlock: options?.onBlock,
        });
      } catch (error) {
        if (options?.signal?.aborted) {
          options.onError?.(new TurnIdleAbortedError());
          return;
        }
        options?.onError?.(
          error instanceof Error ? error : new Error('The turn could not be sent.'),
        );
        return;
      }

      options?.onDone?.(turn);
    },

    /**
     * Stop the turn answering the caller's latest message.
     *
     * Dropping the stream never stops a turn — the server finishes it and
     * stores the reply regardless — so this is the only way to end one. The
     * server closes the question with a short "stopped" notice and the open
     * `sendTurn` stream ends on `onDone` carrying that notice as the
     * assistant's message, so the caller renders a stopped turn through the
     * path it already renders every turn with.
     *
     * @returns whether a running turn was stopped; `false` when the reply had
     *   already landed and the stream is about to deliver it.
     */
    async stopTurn(conversationId: string): Promise<boolean> {
      const response = await axios.post<StopTurnResponse>(ENDPOINTS.CHAT.STOP(conversationId));
      return response.data.stopped;
    },

    /**
     * Set (or update) the caller's thumbs up/down feedback on a message.
     *
     * Upsert keyed on (message, user): re-rating overwrites the prior value
     * and refreshes the optional reason. Pass `comment` to capture a
     * "what went wrong?" note (typically only on a thumbs-down). The server
     * returns 404 if the message is not in a conversation the caller owns.
     */
    async submitMessageFeedback(
      conversationId: string,
      messageId: string,
      rating: 'up' | 'down',
      comment?: string,
    ): Promise<MessageFeedbackEntry> {
      const response = await axios.post<MessageFeedbackEntry>(
        ENDPOINTS.CHAT.MESSAGE_FEEDBACK(conversationId, messageId),
        { rating, comment },
      );
      return response.data;
    },

    /**
     * Clear the caller's feedback on a message (thumbs toggle-off).
     * Idempotent — succeeds even when no feedback was stored.
     */
    async deleteMessageFeedback(conversationId: string, messageId: string): Promise<void> {
      await axios.delete(ENDPOINTS.CHAT.MESSAGE_FEEDBACK(conversationId, messageId));
    },
  };
}

export type ChatApi = ReturnType<typeof createChatApi>;
