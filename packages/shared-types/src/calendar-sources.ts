// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// ABOUTME: The wire types of the calendars Dravr reads — the sources behind `/api/me/calendar-sources` (carnet#2035)
// ABOUTME: A source is a connected Google account (later Outlook or a subscription link); its calendars are read live

/** Where a source reads from. Only `google` connects in this phase. */
export type CalendarSourceKind = 'google' | 'microsoft' | 'link';

/**
 * Whether Dravr can read a source: `needs_reauth` asks the athlete to
 * reconnect it, `unreachable` to replace a link that no longer answers.
 */
export type CalendarSourceStatus = 'active' | 'needs_reauth' | 'unreachable';

/** One calendar of a connected account. */
export interface CalendarSourceCalendar {
  id: string;
  name: string;
  /** The account's own calendar. */
  primary: boolean;
  /** Whether Dravr counts it when it plans. */
  selected: boolean;
}

/** One connected source. */
export interface CalendarSource {
  id: string;
  kind: CalendarSourceKind;
  /** What the athlete recognises: the account's email, or a link's label. */
  account_hint: string;
  status: CalendarSourceStatus;
  /** Read live; empty while the source cannot be read. */
  calendars: CalendarSourceCalendar[];
}

/** `GET /api/me/calendar-sources`, and the answer to every change. */
export interface CalendarSourcesResponse {
  sources: CalendarSource[];
}

/** `GET /api/me/calendar-sources/connect/{kind}`: where to send the athlete. */
export interface CalendarConnectResponse {
  authorize_url: string;
}

/** One busy stretch, or one all-day item, on one day of the digest. */
export interface CalendarDigestEntry {
  /** Minutes after the day's local midnight it starts at; 0 for all day. */
  from_minute: number;
  /** Minutes after midnight it ends at, exclusive; 1440 runs to midnight. */
  to_minute: number;
  title: string | null;
  location: string | null;
}

/** One day of what Dravr sees, in the athlete's zone. */
export interface CalendarDigestDay {
  /** `YYYY-MM-DD`. */
  date: string;
  all_day: CalendarDigestEntry[];
  /** Earliest first, capped; `more` counts the rest. */
  busy: CalendarDigestEntry[];
  more: number;
}

/** A source Dravr could not read this time. */
export interface CalendarDigestFailure {
  kind: CalendarSourceKind;
  account_hint: string;
  needs_reconnect: boolean;
}

/** `GET /api/me/calendar-sources/digest`: what Dravr sees over the next days, read just now. */
export interface CalendarDigest {
  horizon_days: number;
  days: CalendarDigestDay[];
  failed: CalendarDigestFailure[];
}

/** `PUT /api/me/calendar-sources/{id}/selection`: the calendar ids that count. */
export interface CalendarSelectionRequest {
  calendars: string[];
}
