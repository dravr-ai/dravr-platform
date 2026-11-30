// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Own plan domain API - the athlete's Plan tab over /api/me/plan: the read, day writes, their agent's proposals, « Envoyer », history, thread
// ABOUTME: Plan reads and write answers go through @pierre/shared-types parsers (the thread is a plain Conversation); editor bodies are the coach's own (carnet#1841)

import type { AxiosInstance } from 'axios';
import type {
  AddedSession,
  AddOrigin,
  DraftDayRequest,
  FamilyCatalogueResponse,
  HandDayRequest,
  MoveOrigin,
  MoveSessionRequest,
  OwnAddSessionRequest,
  OwnCallRequest,
  OwnPlanHistory,
  OwnPlanResponse,
  PlanThreadResponse,
  SendRequest,
  SendResponse,
  SendReviewResponse,
  SessionExpect,
  SessionPreview,
  SessionPreviewRequest,
  SubjectPlanHistoryQuery,
} from '@pierre/shared-types';
import {
  parseFamilyCatalogueResponse,
  parseOwnPlanHistory,
  parseOwnPlanResponse,
  parseSendResponse,
  parseSendReviewResponse,
  parseSessionPreview,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';
import { requireShape } from '../core/shape';

export type {
  OwnPlanHistory,
  OwnPlanResponse,
  PlanThreadResponse,
  SendRequest,
  SendResponse,
  SendReviewResponse,
};

/** The `?locale=` a read or write is worded in, or none: the server then uses the athlete's stored locale. */
function localeParams(locale?: string): { params: { locale: string } | undefined } {
  return { params: locale ? { locale } : undefined };
}

/**
 * Creates the athlete's own plan API methods bound to an axios instance.
 *
 * A write that lands answers the plan as `getOwnPlan` reads it after the
 * write. A write that lands nothing is a refusal with its status and
 * `details.reason`: 409 `session_moved` (the position no longer holds the
 * `expect` session: re-read the day), 409 `coach_call` (a call that is the
 * athlete's coach's, on `setOwnCall`), 422 `date_full`, `past_date`,
 * `last_session`, `nothing_to_restore`, `same_date` or `no_plan_week`, 404
 * `no_plan`, 400 `invalid_date`, `invalid_session` and a family build's own
 * refusals, and 403 `external_transport` for an outside credential.
 */
export function createOwnPlanApi(axios: AxiosInstance) {
  return {
    /**
     * `GET /api/me/plan` — the athlete's own plan: the live plan, the overlay
     * of what their agent changed unasked (« Proposé »), the proposed dates
     * grouped as they are answered, and what « Envoyer » would send.
     */
    async getOwnPlan(locale?: string): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.PLAN;
      const response = await axios.get<unknown>(endpoint, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `GET /api/me/plan/families` — the workout families « Idées » offers,
     * with each preset's evidence ranges, named in the athlete's locale.
     */
    async getOwnFamilies(locale?: string): Promise<FamilyCatalogueResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.FAMILIES;
      const response = await axios.get<unknown>(endpoint, localeParams(locale));
      return requireShape(parseFamilyCatalogueResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/session-preview` — the session a build makes for one
     * of the athlete's days, on their own anchors and in their units, with
     * what the kernel derives and the warn-only findings. Nothing is written.
     */
    async previewOwnSession(request: SessionPreviewRequest, locale?: string): Promise<SessionPreview> {
      const endpoint = ENDPOINTS.OWN_PLAN.SESSION_PREVIEW;
      const response = await axios.post<unknown>(endpoint, request, localeParams(locale));
      return requireShape(parseSessionPreview(response.data), endpoint);
    },

    /**
     * `GET /api/me/plan/history` — the changes made to the athlete's plan
     * from their Plan tab and by their agent there, newest first. `before`
     * (the oldest `created_at` held) reads the page after; `limit` is clamped
     * to 1..100 by the server, 50 when absent. 400 `invalid_before`.
     */
    async getOwnPlanHistory(query: SubjectPlanHistoryQuery = {}): Promise<OwnPlanHistory> {
      const endpoint = ENDPOINTS.OWN_PLAN.HISTORY;
      const params = {
        ...(query.before === undefined ? {} : { before: query.before }),
        ...(query.limit === undefined ? {} : { limit: query.limit }),
      };
      const response = await axios.get<unknown>(endpoint, {
        params: Object.keys(params).length > 0 ? params : undefined,
      });
      return requireShape(parseOwnPlanHistory(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/days/{date}/sessions` — a session added after the
     * date's entries of the live plan, built from a family or written by
     * hand. With no plan yet it starts the season, with no race. `origin`
     * says where the athlete added it from, for the add's telemetry; left
     * out, the body carries none and the server reads it as `unstated`.
     */
    async addOwnSession(
      date: string,
      session: AddedSession,
      locale?: string,
      origin?: AddOrigin,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY_SESSIONS(date);
      const body: OwnAddSessionRequest = origin === undefined ? session : { ...session, origin };
      const response = await axios.post<unknown>(endpoint, body, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `PUT /api/me/plan/days/{date}/{position}` — a family build saved over
     * session `position` of the date on the live plan; `expect` is the
     * session as the card showed it.
     */
    async saveOwnDay(
      date: string,
      position: number,
      build: DraftDayRequest,
      expect: SessionExpect,
      locale?: string,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY(date, position);
      const response = await axios.put<unknown>(endpoint, { build, expect }, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `PUT /api/me/plan/days/{date}/{position}/session` — session `position`
     * of the date written by hand, or made a rest entry named in the
     * athlete's locale.
     */
    async saveOwnHandDay(
      date: string,
      position: number,
      day: HandDayRequest,
      expect: SessionExpect,
      locale?: string,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY_HAND(date, position);
      const response = await axios.put<unknown>(endpoint, { day, expect }, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/days/{date}/{position}/restore` — session
     * `position` put back as it stood before the athlete's first edit, or
     * removed when they added it.
     */
    async restoreOwnDay(
      date: string,
      position: number,
      expect: SessionExpect,
      locale?: string,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY_RESTORE(date, position);
      const response = await axios.post<unknown>(endpoint, { expect }, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `PUT /api/me/plan/days/{date}/{position}/call` — the athlete's call on
     * session `position`, « C'est mon choix », made (`on`) or taken off: they
     * saw where its evidence stands and keep it. The session itself is left
     * as it stands. Refused as the other day writes are, and 409
     * `coach_call` when the session's call is their coach's, whether `on`
     * asks to make it theirs or to take it off: an athlete never replaces or
     * clears their coach's call, and nothing is written. Asking for the state
     * the session already holds answers the plan as it stands only when that
     * state is the athlete's own (their call, or none).
     */
    async setOwnCall(
      date: string,
      position: number,
      on: boolean,
      expect: SessionExpect,
      locale?: string,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY_CALL(date, position);
      const body: OwnCallRequest = { on, expect };
      const response = await axios.put<unknown>(endpoint, body, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/days/{date}/{position}/remove` — session `position`
     * removed from the live plan; never the date's last entry (422
     * `last_session`: make it a rest entry instead).
     */
    async removeOwnDay(
      date: string,
      position: number,
      expect: SessionExpect,
      locale?: string,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY_REMOVE(date, position);
      const response = await axios.post<unknown>(endpoint, { expect }, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/days/{date}/{position}/move` — session `position`
     * moved to `toDate` (`YYYY-MM-DD`), in one write over the one or two
     * weeks it touches. `origin` says where the athlete moved it from, for
     * the move's telemetry; left out, the body carries none and the server
     * reads it as `unstated`.
     */
    async moveOwnSession(
      date: string,
      position: number,
      expect: SessionExpect,
      toDate: string,
      locale?: string,
      origin?: MoveOrigin,
    ): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.DAY_MOVE(date, position);
      const body: MoveSessionRequest =
        origin === undefined ? { expect, to_date: toDate } : { expect, to_date: toDate, origin };
      const response = await axios.post<unknown>(endpoint, body, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/proposals/dates/{date}/accept` — what the athlete's
     * agent proposed on the date, and on the other date of a session it
     * moves, put on the live plan. A date that proposes nothing is answered
     * as the plan stands.
     */
    async acceptOwnProposal(date: string, locale?: string): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.PROPOSAL_ACCEPT(date);
      const response = await axios.post<unknown>(endpoint, undefined, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/proposals/dates/{date}/refuse` — the live entries
     * put back on the date of the overlay, and on the other date of a session
     * it moves. The live plan is never touched.
     */
    async refuseOwnProposal(date: string, locale?: string): Promise<OwnPlanResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.PROPOSAL_REFUSE(date);
      const response = await axios.post<unknown>(endpoint, undefined, localeParams(locale));
      return requireShape(parseOwnPlanResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/send/review` — what « Envoyer » would send, checked
     * against the provider: each entry says whether the athlete edited it
     * there, and `count` leaves those out. Nothing is written. Refused with
     * 409 `choose_calendar` (`details.calendars` the ones to choose among),
     * 422 `no_calendar`, 403 `coach_managed` or a provider's own gate.
     */
    async reviewOwnSend(): Promise<SendReviewResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.SEND_REVIEW;
      const response = await axios.post<unknown>(endpoint);
      return requireShape(parseSendReviewResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/send` — « Envoyer »: the live plan put on the
     * athlete's calendar, the entries they edited there left alone except on
     * the dates `replace_edited` names. Refused as the review is, and with
     * 403 `tenant_disabled` or 404 `no_plan`. The body is always sent: the
     * route reads a JSON body even when it names no date.
     */
    async sendOwnPlan(request: SendRequest = {}): Promise<SendResponse> {
      const endpoint = ENDPOINTS.OWN_PLAN.SEND;
      const response = await axios.post<unknown>(endpoint, request);
      return requireShape(parseSendResponse(response.data), endpoint);
    },

    /**
     * `POST /api/me/plan/thread` — the athlete's own plan thread, their Plan
     * tab's Dravr tab: the one they have, or one opened now bound to their
     * Home thread's agent. Never their personal thread; every call answers
     * the same thread.
     */
    async openOwnPlanThread(): Promise<PlanThreadResponse> {
      const response = await axios.post<PlanThreadResponse>(ENDPOINTS.OWN_PLAN.THREAD);
      return response.data;
    },
  };
}

export type OwnPlanApi = ReturnType<typeof createOwnPlanApi>;
