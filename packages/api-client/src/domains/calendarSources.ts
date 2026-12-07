// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: Calendar sources domain API — connect, list, choose and disconnect the calendars Dravr reads (carnet#2035)
// ABOUTME: Every change answers the same shape the list does, so a client replaces its cached sources with the answer

import type { AxiosInstance } from 'axios';
import type {
  CalendarConnectResponse,
  CalendarDigest,
  CalendarSelectionRequest,
  CalendarSourceKind,
  CalendarSourcesResponse,
} from '@pierre/shared-types';
import { ENDPOINTS } from '../core/endpoints';

export type {
  CalendarConnectResponse,
  CalendarDigest,
  CalendarSelectionRequest,
  CalendarSourceKind,
  CalendarSourcesResponse,
};

/**
 * Creates the calendar sources API bound to an axios instance. Every route
 * answers 404 while the feature is off for the caller.
 */
export function createCalendarSourcesApi(axios: AxiosInstance) {
  return {
    /** The athlete's connected sources and each one's calendars, read live from the provider. */
    async list(): Promise<CalendarSourcesResponse> {
      const response = await axios.get<CalendarSourcesResponse>(ENDPOINTS.CALENDAR_SOURCES.LIST);
      return response.data;
    },

    /**
     * Where to send the athlete to connect a `kind` account. The provider then
     * returns them to the server's `/api/calendar-sources/callback/{kind}`,
     * which sends them on to `returnTo` (the iPhone app) or the web app's
     * `/oauth-callback` page with `provider=calendar_<kind>`.
     */
    async connectUrl(kind: CalendarSourceKind, returnTo?: string): Promise<CalendarConnectResponse> {
      const response = await axios.get<CalendarConnectResponse>(ENDPOINTS.CALENDAR_SOURCES.CONNECT(kind), {
        params: returnTo === undefined ? undefined : { return_to: returnTo },
      });
      return response.data;
    },

    /** What Dravr sees over the next days, read live from every source, in the athlete's zone. */
    async digest(): Promise<CalendarDigest> {
      const response = await axios.get<CalendarDigest>(ENDPOINTS.CALENDAR_SOURCES.DIGEST);
      return response.data;
    },

    /** Record which of a source's calendars count. */
    async setSelection(id: string, body: CalendarSelectionRequest): Promise<CalendarSourcesResponse> {
      const response = await axios.put<CalendarSourcesResponse>(ENDPOINTS.CALENDAR_SOURCES.SELECTION(id), body);
      return response.data;
    },

    /** Forget a source; the server withdraws its grant at the provider. */
    async disconnect(id: string): Promise<CalendarSourcesResponse> {
      const response = await axios.delete<CalendarSourcesResponse>(ENDPOINTS.CALENDAR_SOURCES.SOURCE(id));
      return response.data;
    },
  };
}

export type CalendarSourcesApi = ReturnType<typeof createCalendarSourcesApi>;
