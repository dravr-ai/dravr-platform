// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Athlete domain API — the Home page's reads (recent activities, one activity's view and route, the plan, the calendar) and uploads
// ABOUTME: Each read checks the body with its shared-types parser, so a malformed answer is an error rather than a half-drawn card

import type { AxiosInstance } from 'axios';
import {
  parseActivityUploadResponse,
  parseHomePreferences,
  parsePhysiologyResponse,
  parseUnitPreferences,
  parseOwnCohort,
  parseWorkoutPreferences,
  parseReactionPreferences,
  parsePreferredCalendar,
  parseCheckInPreference,
  parseActivityDetailResponse,
  parseCalendarResponse,
  parseActivityRouteResponse,
  parseRecentActivitiesResponse,
  parseTrainingPlanResponse,
  parseTrainingStatusResponse,
  parseTrainingVolumeResponse,
  UPLOAD_PROVIDER,
  type ActivityDetailResponse,
  type ActivityUploadResponse,
  type ActivityRouteAnswer,
  type ActivityRouteResponse,
  type ActivityRouteUnavailableReason,
  type CalendarResponse,
  type HomeActivity,
  type HomePreferences,
  type HomePreferencesUpdate,
  type PhysiologyAnchorEdit,
  type PhysiologyResponse,
  type SportAnchorName,
  type SportFamily,
  type UnitPreferences,
  type OwnCohort,
  type WorkoutPreferences,
  type WorkoutPreferencesUpdate,
  type ReactionChoice,
  type ReactionPreferences,
  type PreferredCalendar,
  type UnitSystem,
  type CheckInCadence,
  type CheckInPreference,
  type RecentActivitiesResponse,
  type TrainingPlanResponse,
  type TrainingStatusResponse,
  type TrainingVolumeResponse,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';
import { requireShape } from '../core/shape';

// Re-export types for consumers
export type {
  ActivityDetailResponse,
  ActivityUploadResponse,
  CalendarResponse,
  ActivityRouteResponse,
  ActivityRouteUnavailableReason,
  HomeActivity,
  PhysiologyResponse,
  RecentActivitiesResponse,
  TrainingPlanResponse,
  TrainingStatusResponse,
  TrainingVolumeResponse,
};

/**
 * How long one route read may take on the wire before the client gives up on
 * it, whatever the transport's own default — which a transport may set to
 * minutes, for chat turns.
 *
 * Above the server's own bound on a route answer (25 s,
 * `ROUTE_READ_TIMEOUT_SECS` in pierre-server), which always answers a route,
 * a reason or `pending` in time; this one only fires on a connection that
 * stalled, so the map says it could not be loaded instead of loading for
 * minutes.
 */
export const ACTIVITY_ROUTE_REQUEST_TIMEOUT_MS = 30_000;

/** Options of one Home read. */
export interface HomeReadOptions {
  /**
   * The athlete's own retry after a failure: the server reads the provider
   * again at once, past the pause (recent activities) or the stored
   * `unavailable` answer (a route) that otherwise holds it off.
   */
  retry?: boolean;
}

/** Options of one recent-activities read. */
export interface RecentActivitiesReadOptions extends HomeReadOptions {
  /**
   * Only this sport's workouts, spelled as the training volume's weeks spell
   * it — the sport picked on Home's volume card. Omitted, every sport.
   */
  sport?: string;
}

/** Options of one route read. */
export interface ActivityRouteReadOptions extends HomeReadOptions {
  /**
   * The read is one of a Home list's burst of route reads: finding the
   * athlete's provider turn free, the server waits briefly for the rest of
   * the burst so the newest activity is read first. Any other read — an
   * activity view's own map — leaves it unset and is read at once.
   */
  burst?: boolean;
  signal?: AbortSignal;
}

/**
 * Creates the athlete API methods bound to an axios instance.
 */
export function createAthleteApi(axios: AxiosInstance) {
  return {
    /**
     * The athlete's newest activities, newest first, from the durable cache.
     *
     * Reading it never calls a provider. When the cache is older than the
     * freshness window the server starts a background refresh and answers
     * `stale: true`; ask again on the `HOME_STALE_REFETCH_DELAYS_MS` schedule.
     * `sync_failure` names a provider whose refresh failed after its last good
     * sync; the server leaves a failing provider alone for a pause, which the
     * athlete's `retry` reads past.
     * `limit` is clamped to 1..=20 by the server; omitted, it is 5. A `sport`
     * fills that limit with the sport's own workouts, however far back.
     */
    async getRecentActivities(
      limit?: number,
      options: RecentActivitiesReadOptions = {},
    ): Promise<RecentActivitiesResponse> {
      const params = {
        ...(limit === undefined ? {} : { limit }),
        ...(options.retry === true ? { retry: true } : {}),
        ...(options.sport === undefined ? {} : { sport: options.sport }),
      };
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.RECENT_ACTIVITIES, {
        params: Object.keys(params).length === 0 ? undefined : params,
      });
      return requireShape(parseRecentActivitiesResponse(response.data), ENDPOINTS.ATHLETE.RECENT_ACTIVITIES);
    },

    /**
     * Upload the `.fit` file of a completed workout: each session in it
     * becomes one of the athlete's activities, read by Home, the calendar,
     * the volume and the agent like a provider's. The bytes travel as the
     * raw body. Rejects with the server's status — 400 for a file that is not
     * a completed activity, 409 when every session in it is already held,
     * 413 past `ACTIVITY_UPLOAD_MAX_BYTES`.
     */
    async uploadActivityFile(file: ArrayBuffer | Uint8Array): Promise<ActivityUploadResponse> {
      const response = await axios.post<unknown>(ENDPOINTS.ATHLETE.ACTIVITY_UPLOAD, file, {
        headers: { 'Content-Type': 'application/octet-stream' },
        // The body is the file: no JSON serialization may touch it.
        transformRequest: [(data: unknown) => data],
      });
      return requireShape(parseActivityUploadResponse(response.data), ENDPOINTS.ATHLETE.ACTIVITY_UPLOAD);
    },

    /**
     * Delete one of the athlete's uploaded activities — `DELETE` on the
     * activity's own address under the `upload` provider. The file goes with
     * the last activity it became. Rejects with 404 for an id the athlete
     * did not upload.
     */
    async deleteUploadedActivity(activityId: string): Promise<void> {
      await axios.delete(ENDPOINTS.ATHLETE.ACTIVITY_DETAIL(UPLOAD_PROVIDER, activityId));
    },

    /**
     * One workout's own view — its Home row, the figures the server's cache
     * holds for it, its splits and laps — served from the cache. The one
     * provider call it can make is the workout's detail read, once per
     * workout while no copy of it has had one, which the server waits for a
     * few seconds at most. A workout the athlete does not hold answers 404.
     */
    async getActivityDetail(
      provider: string,
      activityId: string,
      options: { signal?: AbortSignal } = {},
    ): Promise<ActivityDetailResponse> {
      const endpoint = ENDPOINTS.ATHLETE.ACTIVITY_DETAIL(provider, activityId);
      const response = await axios.get<unknown>(endpoint, { signal: options.signal });
      return requireShape(parseActivityDetailResponse(response.data), endpoint);
    },

    /**
     * Link the conversation an activity's view opened to the activity, or
     * forget the link with `null`, so reopening the activity — on this device
     * or another — resumes that thread. Only the athlete's own conversation
     * can be linked; any other answers 404.
     */
    async linkActivityConversation(
      provider: string,
      activityId: string,
      conversationId: string | null,
    ): Promise<void> {
      await axios.put(ENDPOINTS.ATHLETE.ACTIVITY_CONVERSATION(provider, activityId), {
        conversation_id: conversationId,
      });
    },

    /**
     * One activity's route, ready for the map component, or the reason there
     * is none (`no_gps`, `too_short`) — a refusal is an answer, not an error —
     * or `unavailable` when a read finished without settling it, which the
     * server reads again on a later request, or at once for a `retry`; or
     * `pending` when no read has finished yet, with how long it can still
     * take by the server's bounds, which is asked again within that
     * (`readActivityRoute` in `@pierre/ui-logic`).
     *
     * The first read of an activity without a stored track may reach the
     * provider; every later read is served from the stored track. Bounded by
     * {@link ACTIVITY_ROUTE_REQUEST_TIMEOUT_MS}, and cancelled with `signal`.
     */
    async getActivityRoute(
      provider: string,
      activityId: string,
      options: ActivityRouteReadOptions = {},
    ): Promise<ActivityRouteAnswer> {
      const endpoint = ENDPOINTS.ATHLETE.ACTIVITY_ROUTE(provider, activityId);
      const params = {
        ...(options.retry === true ? { retry: true } : {}),
        ...(options.burst === true ? { burst: true } : {}),
      };
      const response = await axios.get<unknown>(endpoint, {
        params: Object.keys(params).length > 0 ? params : undefined,
        timeout: ACTIVITY_ROUTE_REQUEST_TIMEOUT_MS,
        signal: options.signal,
      });
      return requireShape(parseActivityRouteResponse(response.data), endpoint);
    },

    /**
     * The athlete's active plan as `/plan` shows it — the current and next
     * week — plus the athlete-local today it was projected for.
     *
     * `locale` names the flavour in the language the app is rendering, so the
     * card follows a language switch without waiting for the account to be
     * saved; omitted, the server uses the account's stored locale.
     */
    async getTrainingPlan(locale?: string): Promise<TrainingPlanResponse> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.TRAINING_PLAN, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parseTrainingPlanResponse(response.data), ENDPOINTS.ATHLETE.TRAINING_PLAN);
    },

    /**
     * The athlete's training status on their own today: form as a share of
     * their fitness and the band it falls in, the same reading for each day
     * of the trend, the recent load against their baseline, and the lighter
     * days that form calls for.
     *
     * Computed from the server's stored activities: reading it reaches no
     * provider. `form: null` is the server saying the stored history is too
     * thin to stand behind today, not a failed read.
     */
    async getTrainingStatus(): Promise<TrainingStatusResponse> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.TRAINING_STATUS);
      return requireShape(parseTrainingStatusResponse(response.data), ENDPOINTS.ATHLETE.TRAINING_STATUS);
    },

    /**
     * The athlete's distance, time, climbing and sessions per sport for each
     * Monday-to-Sunday week of the last twelve, on their own calendar.
     *
     * Summed by the server from its stored activities, one count per workout
     * whichever providers hold a copy; reading it reaches no provider. A week
     * before the stored history begins is absent from `weeks`, never a zero.
     */
    async getTrainingVolume(): Promise<TrainingVolumeResponse> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.TRAINING_VOLUME);
      return requireShape(parseTrainingVolumeResponse(response.data), ENDPOINTS.ATHLETE.TRAINING_VOLUME);
    },

    /**
     * What the athlete chose about Home. An athlete who chose nothing reads
     * the defaults: the plan suggestion is offered.
     */
    async getHomePreferences(): Promise<HomePreferences> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.HOME_PREFERENCES);
      return requireShape(parseHomePreferences(response.data), ENDPOINTS.ATHLETE.HOME_PREFERENCES);
    },

    /**
     * Change some of the athlete's Home choices; a field left out keeps what
     * is stored. Answers with every choice as it now stands.
     */
    async updateHomePreferences(prefs: HomePreferencesUpdate): Promise<HomePreferences> {
      const response = await axios.put<unknown>(ENDPOINTS.ATHLETE.HOME_PREFERENCES, prefs);
      return requireShape(parseHomePreferences(response.data), ENDPOINTS.ATHLETE.HOME_PREFERENCES);
    },

    /** The units the athlete reads: metric unless they chose imperial in Settings. */
    async getUnitPreferences(): Promise<UnitPreferences> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.UNITS);
      return requireShape(parseUnitPreferences(response.data), ENDPOINTS.ATHLETE.UNITS);
    },

    /** Store the athlete's Settings choice; answers as the read does. */
    async updateUnitPreferences(units: UnitSystem): Promise<UnitPreferences> {
      const response = await axios.put<unknown>(ENDPOINTS.ATHLETE.UNITS, { units });
      return requireShape(parseUnitPreferences(response.data), ENDPOINTS.ATHLETE.UNITS);
    },

    /**
     * The cohort the athlete is in, the last day it holds and whether it
     * holds now: Home's alpha banner reads it. An account in no cohort reads
     * `cohort: null`.
     */
    async getOwnCohort(): Promise<OwnCohort> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.COHORT);
      return requireShape(parseOwnCohort(response.data), ENDPOINTS.ATHLETE.COHORT);
    },

    /**
     * What the athlete chose about the workouts Dravr writes to their
     * provider calendar. An athlete who chose nothing reads the defaults:
     * Dravr credits itself in their names.
     */
    async getWorkoutPreferences(): Promise<WorkoutPreferences> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.WORKOUT_PREFERENCES);
      return requireShape(parseWorkoutPreferences(response.data), ENDPOINTS.ATHLETE.WORKOUT_PREFERENCES);
    },

    /**
     * Change some of the athlete's workout choices; a field left out keeps
     * what is stored. Answers with every choice as it now stands.
     */
    async updateWorkoutPreferences(change: WorkoutPreferencesUpdate): Promise<WorkoutPreferences> {
      const response = await axios.put<unknown>(ENDPOINTS.ATHLETE.WORKOUT_PREFERENCES, change);
      return requireShape(parseWorkoutPreferences(response.data), ENDPOINTS.ATHLETE.WORKOUT_PREFERENCES);
    },

    /**
     * Which of the athlete's workouts the agent reacts to when one syncs. An
     * athlete who chose nothing reads key sessions only.
     */
    async getReactionPreferences(): Promise<ReactionPreferences> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.REACTIONS);
      return requireShape(parseReactionPreferences(response.data), ENDPOINTS.ATHLETE.REACTIONS);
    },

    /** Store which workouts the agent reacts to — `off` included — and answer as the read does. */
    async updateReactionPreferences(reactions: ReactionChoice): Promise<ReactionPreferences> {
      const response = await axios.put<unknown>(ENDPOINTS.ATHLETE.REACTIONS, { reactions });
      return requireShape(parseReactionPreferences(response.data), ENDPOINTS.ATHLETE.REACTIONS);
    },

    /**
     * The athlete's own anchors per sport family — ride, run, swim, a family
     * holding none left out — each with what is stored (value, range, origin,
     * day, method, confidence) and the words the server writes for it: the
     * value as the envelope notice writes it, in the athlete's units, and who
     * set it. `locale` names the language the app is rendering, as the
     * training plan's does; omitted, the server uses the account's locale.
     */
    async getPhysiology(locale?: string): Promise<PhysiologyResponse> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.PHYSIOLOGY, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parsePhysiologyResponse(response.data), ENDPOINTS.ATHLETE.PHYSIOLOGY);
    },

    /**
     * Set one of the athlete's own anchors (carnet#1561), stored as theirs at
     * the confidence the edit states, and read the anchors back as
     * `getPhysiology` does. A value the server refuses — out of bounds, or
     * contradicting a stored one — rejects with its 400.
     */
    async updatePhysiologyAnchor(
      sport: SportFamily,
      anchor: SportAnchorName,
      edit: PhysiologyAnchorEdit,
      locale?: string,
    ): Promise<PhysiologyResponse> {
      const endpoint = ENDPOINTS.ATHLETE.PHYSIOLOGY_ANCHOR(sport, anchor);
      const response = await axios.put<unknown>(endpoint, edit, {
        params: locale ? { locale } : undefined,
      });
      return requireShape(parsePhysiologyResponse(response.data), endpoint);
    },

    /** The calendar Dravr's pushes go to, and the athlete's connected calendars to choose from. */
    async getPreferredCalendar(): Promise<PreferredCalendar> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.PREFERRED_CALENDAR);
      return requireShape(
        parsePreferredCalendar(response.data),
        ENDPOINTS.ATHLETE.PREFERRED_CALENDAR
      );
    },

    /** Record one of the athlete's connected calendars as the one Dravr writes to; answers as the read does. */
    async setPreferredCalendar(provider: string): Promise<PreferredCalendar> {
      const response = await axios.put<unknown>(ENDPOINTS.ATHLETE.PREFERRED_CALENDAR, { provider });
      return requireShape(
        parsePreferredCalendar(response.data),
        ENDPOINTS.ATHLETE.PREFERRED_CALENDAR
      );
    },

    /** Forget the choice, so a push with several calendars connected asks again. */
    async clearPreferredCalendar(): Promise<PreferredCalendar> {
      const response = await axios.delete<unknown>(ENDPOINTS.ATHLETE.PREFERRED_CALENDAR);
      return requireShape(
        parsePreferredCalendar(response.data),
        ENDPOINTS.ATHLETE.PREFERRED_CALENDAR
      );
    },

    /** How often the coach checks in on its own; `cadence` is null for an athlete who never chose. */
    async getCheckIn(): Promise<CheckInPreference> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.CHECK_IN);
      return requireShape(parseCheckInPreference(response.data), ENDPOINTS.ATHLETE.CHECK_IN);
    },

    /** Store how often the coach checks in — `off` included — and answer as the read does. */
    async updateCheckIn(cadence: CheckInCadence): Promise<CheckInPreference> {
      const response = await axios.put<unknown>(ENDPOINTS.ATHLETE.CHECK_IN, { cadence });
      return requireShape(parseCheckInPreference(response.data), ENDPOINTS.ATHLETE.CHECK_IN);
    },

    /**
     * The athlete's days `from..=to` (`YYYY-MM-DD`, at most 42 of them): the
     * cached workouts on each day, the plan's weeks over them, and the first
     * day the cache still holds in full (`history_start`). Served from the
     * server's cache and plan store; reading an older span starts no provider
     * fetch and no backfill. `locale` names a plan day's evidence chip and
     * relabel line in the language the app is rendering; omitted, the server
     * uses the account's stored locale.
     */
    async getCalendar(from: string, to: string, locale?: string): Promise<CalendarResponse> {
      const response = await axios.get<unknown>(ENDPOINTS.ATHLETE.CALENDAR, {
        params: locale ? { from, to, locale } : { from, to },
      });
      return requireShape(parseCalendarResponse(response.data), ENDPOINTS.ATHLETE.CALENDAR);
    },
  };
}

export type AthleteApi = ReturnType<typeof createAthleteApi>;
