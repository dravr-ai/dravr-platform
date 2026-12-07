// ABOUTME: Read-only Google Calendar client: the account's calendars and the events of a window, start/end/title/location only
// ABOUTME: Parsing is pure and tested on recorded answers; the HTTP calls are thin and never log a token (carnet#2035)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Google Calendar, read-only.
//!
//! Dravr reads an athlete's calendars when it plans, and keeps nothing it
//! read. Every events request names the fields it wants (`fields=`), so a
//! description, a guest list or an attachment never reaches the server, and
//! asks Google to expand recurring events (`singleEvents=true`), so no
//! recurrence rule is interpreted here.

use std::fmt::Display;
use std::time::Duration;

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::http_client::{api_client, SharedHttpClient, SharedHttpError};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

/// The Google Calendar API this client reads.
pub const GOOGLE_CALENDAR_API: &str = "https://www.googleapis.com/calendar/v3";

/// Events per page Google is asked for; its own ceiling is 2500.
const EVENTS_PAGE_SIZE: &str = "250";

/// Pages read before a window is cut short: 2000 events in a few weeks is a
/// shared resource calendar, not a person's, and planning needs no more.
const MAX_PAGES: usize = 8;

/// How long one Google request may take before the read gives up on it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

/// The service name errors carry.
const SERVICE: &str = "google_calendar";

/// When an event starts or ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventTime {
    /// A timed event's instant.
    At(Timestamp),
    /// An all-day event's civil date; an all-day event ends on the day after
    /// its last day, as Google states it.
    Day(CivilDate),
}

/// One event of a calendar, as much of it as Dravr reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    /// When it starts.
    pub start: EventTime,
    /// When it ends.
    pub end: EventTime,
    /// Whether it takes the athlete's time; an event marked free does not.
    pub busy: bool,
    /// Its title, which whoever sent the invite may have written.
    pub title: Option<String>,
    /// Its location, likewise.
    pub location: Option<String>,
    /// The calendar it came from.
    pub calendar_id: String,
}

impl CalendarEvent {
    /// Whether it lasts whole days rather than hours.
    #[must_use]
    pub const fn is_all_day(&self) -> bool {
        matches!(self.start, EventTime::Day(_))
    }
}

/// One calendar of the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarInfo {
    /// Google's id for it.
    pub id: String,
    /// The name the athlete sees in Google Calendar.
    pub name: String,
    /// Whether it is the account's own calendar.
    pub primary: bool,
    /// Whether it counts until the athlete says otherwise: every calendar
    /// but holidays and birthdays, which rarely say when the athlete is busy.
    pub suggested: bool,
}

/// A read-only Google Calendar client.
#[derive(Debug, Clone)]
pub struct GoogleCalendarClient {
    base: String,
    http: &'static SharedHttpClient,
}

impl Default for GoogleCalendarClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GoogleCalendarClient {
    /// A client of the real API.
    #[must_use]
    pub fn new() -> Self {
        Self::with_base(GOOGLE_CALENDAR_API)
    }

    /// A client of another base URL, for a test server.
    #[must_use]
    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            http: api_client(),
        }
    }

    /// The id of the account's own calendar, which is the account's email:
    /// what a source is keyed by and what the athlete recognises.
    ///
    /// # Errors
    /// [`AppError::auth_invalid`] when Google refuses the token, an external
    /// service error otherwise.
    pub async fn primary_calendar_id(&self, access_token: &SecretString) -> AppResult<String> {
        let url = format!("{}/calendars/primary", self.base);
        let body = self.get(access_token, &url, &[("fields", "id")]).await?;
        parse_primary_id(&body)
    }

    /// Every calendar of the account.
    ///
    /// # Errors
    /// As [`Self::primary_calendar_id`].
    pub async fn list_calendars(
        &self,
        access_token: &SecretString,
    ) -> AppResult<Vec<CalendarInfo>> {
        let url = format!("{}/users/me/calendarList", self.base);
        let mut calendars = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![(
                "fields",
                "items(id,summary,summaryOverride,primary),nextPageToken",
            )];
            if let Some(token) = page_token.as_deref() {
                query.push(("pageToken", token));
            }
            let body = self.get(access_token, &url, &query).await?;
            let (page, next) = parse_calendar_list(&body)?;
            calendars.extend(page);
            match next {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }
        Ok(calendars)
    }

    /// The events of one calendar that overlap `[from, to)`, recurring ones
    /// expanded by Google, cancelled ones left out.
    ///
    /// # Errors
    /// As [`Self::primary_calendar_id`].
    pub async fn read_window(
        &self,
        access_token: &SecretString,
        calendar_id: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<Vec<CalendarEvent>> {
        let url = format!(
            "{}/calendars/{}/events",
            self.base,
            urlencoding::encode(calendar_id)
        );
        let (time_min, time_max) = (from.to_rfc3339(), to.to_rfc3339());
        let mut events = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![
                ("singleEvents", "true"),
                ("orderBy", "startTime"),
                ("timeMin", time_min.as_str()),
                ("timeMax", time_max.as_str()),
                ("maxResults", EVENTS_PAGE_SIZE),
                (
                    "fields",
                    "items(start,end,summary,location,status,transparency),nextPageToken",
                ),
            ];
            if let Some(token) = page_token.as_deref() {
                query.push(("pageToken", token));
            }
            let body = self.get(access_token, &url, &query).await?;
            let (page, next) = parse_events(&body, calendar_id)?;
            events.extend(page);
            match next {
                Some(next) => page_token = Some(next),
                None => break,
            }
        }
        Ok(events)
    }

    async fn get(
        &self,
        access_token: &SecretString,
        url: &str,
        query: &[(&str, &str)],
    ) -> AppResult<String> {
        let response = self
            .http
            .get(url)
            .bearer_auth(access_token.expose_secret())
            .query(query)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                AppError::external_service(SERVICE, transport_error("request failed", e))
            })?;
        let status = response.status();
        if status.as_u16() == 401 {
            return Err(AppError::auth_invalid(
                "Google Calendar refused the access token",
            ));
        }
        if !status.is_success() {
            return Err(AppError::external_service(
                SERVICE,
                format!("Google Calendar answered HTTP {status}"),
            ));
        }
        response.text().await.map_err(|e| {
            AppError::external_service(SERVICE, transport_error("unreadable answer", e))
        })
    }
}

/// A transport error without the URL reqwest names in it: an events URL
/// carries the calendar id, which for an account's own calendar is the
/// athlete's email, and these errors reach WARN log lines.
fn transport_error(what: &str, e: impl Into<SharedHttpError>) -> String {
    match e.into() {
        SharedHttpError::Reqwest(e) => format!("{what}: {}", e.without_url()),
        // A middleware's own error is not shown: it may quote the request.
        SharedHttpError::Middleware(_) => {
            format!("{what}: the HTTP middleware refused the request")
        }
    }
}

/// Where a Google grant is withdrawn.
pub const GOOGLE_REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";

/// Withdraw the grant a token belongs to, so the athlete's Google account no
/// longer lists Dravr: a refresh token withdraws every token of the grant.
///
/// # Errors
/// An external service error when Google does not confirm it; a token
/// Google already forgot answers 400 and counts as withdrawn.
pub async fn revoke_google_grant(endpoint: &str, token: &SecretString) -> AppResult<()> {
    let response = api_client()
        .post(endpoint)
        .form(&[("token", token.expose_secret())])
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| AppError::external_service(SERVICE, format!("revoke failed: {e}")))?;
    let status = response.status();
    if status.is_success() || status.as_u16() == 400 {
        return Ok(());
    }
    Err(AppError::external_service(
        SERVICE,
        format!("Google answered HTTP {status} to a revoke"),
    ))
}

#[derive(Deserialize)]
struct PrimaryCalendar {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CalendarListPage {
    #[serde(default)]
    items: Vec<CalendarListItem>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CalendarListItem {
    id: String,
    summary: Option<String>,
    summary_override: Option<String>,
    #[serde(default)]
    primary: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventsPage {
    #[serde(default)]
    items: Vec<EventItem>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct EventItem {
    status: Option<String>,
    summary: Option<String>,
    location: Option<String>,
    transparency: Option<String>,
    start: Option<EventDate>,
    end: Option<EventDate>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventDate {
    date_time: Option<String>,
    date: Option<String>,
}

fn malformed(what: &str, e: impl Display) -> AppError {
    AppError::external_service(SERVICE, format!("malformed {what}: {e}"))
}

/// The account's own calendar id from `calendars/primary`.
fn parse_primary_id(body: &str) -> AppResult<String> {
    serde_json::from_str::<PrimaryCalendar>(body)
        .map(|calendar| calendar.id)
        .map_err(|e| malformed("primary calendar", e))
}

/// One page of `calendarList`, and the next page's token.
fn parse_calendar_list(body: &str) -> AppResult<(Vec<CalendarInfo>, Option<String>)> {
    let page: CalendarListPage =
        serde_json::from_str(body).map_err(|e| malformed("calendar list", e))?;
    let calendars = page
        .items
        .into_iter()
        .map(|item| {
            let suggested = !is_holiday_or_birthdays(&item.id);
            CalendarInfo {
                name: item
                    .summary_override
                    .or(item.summary)
                    .unwrap_or_else(|| item.id.clone()),
                primary: item.primary,
                suggested: suggested || item.primary,
                id: item.id,
            }
        })
        .collect();
    Ok((calendars, page.next_page_token))
}

/// Whether a calendar is one of Google's holiday or birthday calendars.
fn is_holiday_or_birthdays(id: &str) -> bool {
    id.ends_with("#holiday@group.v.calendar.google.com")
        || id.ends_with("#contacts@group.v.calendar.google.com")
}

/// One page of `events`, and the next page's token. An event Google marks
/// cancelled, or one without a start or end, is left out.
fn parse_events(body: &str, calendar_id: &str) -> AppResult<(Vec<CalendarEvent>, Option<String>)> {
    let page: EventsPage = serde_json::from_str(body).map_err(|e| malformed("events", e))?;
    let mut events = Vec::with_capacity(page.items.len());
    for item in page.items {
        if item.status.as_deref() == Some("cancelled") {
            continue;
        }
        let (Some(start), Some(end)) = (item.start, item.end) else {
            continue;
        };
        events.push(CalendarEvent {
            start: event_time(&start)?,
            end: event_time(&end)?,
            busy: item.transparency.as_deref() != Some("transparent"),
            title: item.summary.filter(|s| !s.trim().is_empty()),
            location: item.location.filter(|s| !s.trim().is_empty()),
            calendar_id: calendar_id.to_owned(),
        });
    }
    Ok((events, page.next_page_token))
}

fn event_time(date: &EventDate) -> AppResult<EventTime> {
    if let Some(at) = date.date_time.as_deref() {
        return Timestamp::parse_from_rfc3339(at)
            .map(EventTime::At)
            .map_err(|e| malformed("event time", e));
    }
    if let Some(day) = date.date.as_deref() {
        return day
            .parse::<CivilDate>()
            .map(EventTime::Day)
            .map_err(|e| malformed("event date", e));
    }
    Err(malformed("event time", "neither dateTime nor date"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from `calendarList.list` (ids and names changed).
    const CALENDAR_LIST: &str = r#"{
      "items": [
        {"id": "athlete@example.com", "summary": "athlete@example.com", "summaryOverride": "Phil", "primary": true},
        {"id": "family123@group.calendar.google.com", "summary": "Famille"},
        {"id": "fr.canadian#holiday@group.v.calendar.google.com", "summary": "Jours fériés au Canada"},
        {"id": "addressbook#contacts@group.v.calendar.google.com", "summary": "Anniversaires"}
      ],
      "nextPageToken": "page-2"
    }"#;

    /// Recorded from `events.list` with `singleEvents=true` (titles changed).
    const EVENTS: &str = r#"{
      "items": [
        {"status": "confirmed", "summary": "Travail", "start": {"dateTime": "2026-12-10T08:30:00-05:00"}, "end": {"dateTime": "2026-12-10T15:00:00-05:00"}},
        {"status": "confirmed", "summary": "Paris", "location": "CDG", "start": {"date": "2026-12-11"}, "end": {"date": "2026-12-13"}},
        {"status": "confirmed", "summary": "Bloc perso", "transparency": "transparent", "start": {"dateTime": "2026-12-10T12:00:00-05:00"}, "end": {"dateTime": "2026-12-10T13:00:00-05:00"}},
        {"status": "cancelled", "summary": "Annulé", "start": {"dateTime": "2026-12-10T18:00:00-05:00"}, "end": {"dateTime": "2026-12-10T19:00:00-05:00"}},
        {"status": "confirmed", "summary": "  ", "start": {"dateTime": "2026-12-12T09:00:00Z"}, "end": {"dateTime": "2026-12-12T10:00:00Z"}}
      ]
    }"#;

    #[test]
    fn the_calendar_list_suggests_all_but_holidays_and_birthdays() {
        let (calendars, next) = parse_calendar_list(CALENDAR_LIST).expect("parses");
        assert_eq!(
            next.as_deref(),
            Some("page-2"),
            "bug: the next page's token is lost"
        );
        let suggested: Vec<_> = calendars
            .iter()
            .map(|c| (c.name.as_str(), c.primary, c.suggested))
            .collect();
        assert_eq!(
            suggested,
            vec![
                ("Phil", true, true),
                ("Famille", false, true),
                ("Jours fériés au Canada", false, false),
                ("Anniversaires", false, false),
            ],
            "bug: holidays or birthdays are suggested, or another calendar is not"
        );
    }

    #[test]
    fn events_keep_times_titles_and_busyness_and_drop_the_cancelled() {
        let (events, next) = parse_events(EVENTS, "athlete@example.com").expect("parses");
        assert_eq!(next, None, "bug: a last page reads as having a next one");
        assert_eq!(events.len(), 4, "the cancelled event is left out");

        let work = &events[0];
        assert_eq!(
            work.title.as_deref(),
            Some("Travail"),
            "bug: an event's title is lost"
        );
        assert!(
            work.busy && !work.is_all_day(),
            "bug: a timed busy event reads as free or all day"
        );
        assert_eq!(
            work.start,
            EventTime::At(Timestamp::parse_from_rfc3339("2026-12-10T13:30:00Z").expect("ts")),
            "bug: a timed event's start is not its instant"
        );

        let trip = &events[1];
        assert!(trip.is_all_day(), "bug: an all-day event reads as timed");
        assert_eq!(
            trip.location.as_deref(),
            Some("CDG"),
            "bug: an event's location is lost"
        );
        assert_eq!(
            trip.end,
            EventTime::Day("2026-12-13".parse().expect("date")),
            "bug: an all-day event's end is not the day Google names"
        );

        assert!(!events[2].busy, "an event marked free takes no time");
        assert_eq!(events[3].title, None, "a blank title reads as none");
        assert!(
            events
                .iter()
                .all(|e| e.calendar_id == "athlete@example.com"),
            "bug: an event is not tagged with the calendar it came from"
        );
    }

    #[test]
    fn the_primary_id_is_the_accounts_email() {
        assert_eq!(
            parse_primary_id(r#"{"id":"athlete@example.com"}"#).expect("parses"),
            "athlete@example.com",
            "bug: the primary calendar's id is not read"
        );
    }

    #[test]
    fn a_malformed_answer_is_an_error_not_an_empty_calendar() {
        assert!(
            parse_events("<html>", "c").is_err(),
            "bug: an answer that is not JSON reads as an empty calendar"
        );
        assert!(
            parse_calendar_list("{\"items\": 3}").is_err(),
            "bug: a malformed calendar list reads as an empty one"
        );
    }
}
