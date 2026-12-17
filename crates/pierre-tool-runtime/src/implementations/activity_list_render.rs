// ABOUTME: Renders the activity window as the numbered prose list the agent reads
// ABOUTME: Owns the athlete's civil clock for that block — the one surface that quotes dates
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The activity list the agent actually reads.
//!
//! This block is the agent's only view of the athlete's training on a grounded
//! turn: [`super::super::implementations::fitness_support`] hands it the window
//! and the prefetch injects it verbatim. It is also athlete-visible — the
//! messaging envelope ships it as the `ActivityList` reply block — so it is
//! prose for two audiences at once.
//!
//! ## Whose clock this is
//!
//! The athlete's. Every timestamp here renders in their timezone, through
//! [`dravr_tronc::dates::civil_clock::format_local_stamp`] — the same helper
//! `pierre_chat_pipeline::stages::turn_clock::format_current_date` uses for
//! the turn clock, so both carry the same `%Y-%m-%d <weekday> %H:%M` shape.
//! That agreement is the point, and it is load-bearing.
//!
//! Rendering the rows in UTC while the prompt anchor said local put two
//! calendars in one prompt. On 2026-08-28 an athlete in `America/Toronto` was
//! told "today is 2026-08-27 22:59 (America/Toronto)" and handed a row stamped
//! `2026-08-28` for a hike he had started 22:59 the previous evening — Strava had
//! named it "Night Hike". The agent reconciled the contradiction the only way it
//! could: it read the row's date as local and invented a time of day to match,
//! reporting the night hike as "ce matin". Every activity after ~20:00 local was
//! attributed to the following day, so day-counting and rest-day reasoning drifted
//! with it.
//!
//! Both clocks derive from the same stored `users.timezone` and both fall back to
//! UTC together, so an athlete with no timezone on file still sees one coherent
//! frame rather than two.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::BuildHasher;

use crate::implementations::activity_summary::session_power;
use dravr_tronc::dates::civil_clock::LOCAL_MINUTE;
use dravr_tronc::dates::civil_clock::{
    clock_date, format_civil_day, format_local_stamp, local_date, relative_day, relative_day_label,
    resolve_zone,
};
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::constants::oauth_providers::activity_attribution;
use pierre_core::duration_text::clock;
use pierre_core::models::Activity;
use pierre_core::untrusted::{display_line, ACTIVITY_NAME_MAX_CHARS};
use pierre_providers::deduplication::{FilledField, FragmentReport};

use super::sport_labels::{localized_feel, localized_sport_name};

/// Format activities as a numbered human-readable list for LLM output.
///
/// This helps smaller models include the list in their response without
/// transforming JSON. Activities render in the order the caller established
/// (`get_activities` sorts by the requested `sort_by` before the display
/// limit).
///
/// `backfill_temps` carries weather-backfilled temperatures keyed by activity id;
/// used when the provider didn't surface ambient temp on the row itself
/// (session reads / Whoop / Terra all leave it empty).
///
/// `fragment_report` is the session merge that produced `activities`; when
/// `Some` and at least one group was merged, a header note is prepended naming
/// what each session combines, so the LLM sees the session-vs-recording
/// distinction inline with the list (smaller models that skip
/// the structured `retrieval_context` JSON still get the cue from the prose).
///
/// `now` is the wall clock the list is rendered against. It is a parameter, not
/// a read, so the day boundaries it draws are testable at the instants that
/// matter — the athlete's midnight, which is not the server's.
///
/// ## Today is stated, and so is yesterday
///
/// The list opens with the athlete's current day and the day of the newest row
/// it holds, and every row that falls on today or yesterday says so next to its
/// date — `2026-09-20 dim 16:59 (hier)`. On 2026-09-21 a Telegram athlete asked
/// whether a 30-minute ride *that morning* would be too much; the coach answered
/// about the ride he had done the previous afternoon, called it "ce matin", and
/// dated the rest of his week a day early to match. The prompt's date anchor
/// said 09-21 and the row said 09-20; the model took the newest row as today
/// anyway, which is the one thing the platform contract tells it never to do.
/// A weaker fallback model is exactly where that instruction is weakest, and
/// the fallback is what answered that turn.
///
/// The server already names the weekday for the same reason it now names
/// today: one subtraction is still calendar arithmetic, and the model's record
/// at calendar arithmetic is the whole history of this module.
#[must_use]
pub fn format_activities_as_list<S: BuildHasher>(
    activities: &[Activity],
    backfill_temps: &HashMap<String, f32, S>,
    fragment_report: Option<&FragmentReport>,
    locale: &str,
    user_timezone: Option<&str>,
    now: Timestamp,
) -> String {
    // Resolved once per call, not per row. An absent or unparseable zone falls
    // back to UTC exactly as `format_current_date` does, so the list and the
    // prompt's date anchor stay in one frame even when the athlete has no
    // timezone on file.
    let zone = resolve_zone(user_timezone);
    // `clock_date`, not `local_date`: a reading of the wall clock is never a
    // date-only sentinel, and the five-minute floor the prompt anchor applies
    // lands on midnight UTC once a day (see `format_clock_stamp`).
    let today = clock_date(now, &zone);

    let mut lines = Vec::with_capacity(activities.len() + 6);
    lines.push("Your Activities:".to_owned());
    // The newest row in the list, not in the window: the caller may have sorted
    // by distance and cut to a display limit, and the model reads only what is
    // rendered below.
    let newest = activities
        .iter()
        .map(|a| local_date(a.start_date(), &zone))
        .max();
    lines.push(newest.map_or_else(
        || format!("[Today] {}", format_civil_day(today, locale)),
        |day| {
            format!(
                "[Today] {} — newest activity listed: {}{}",
                format_civil_day(today, locale),
                format_civil_day(day, locale),
                relative_day_tag(day, today, locale)
            )
        },
    ));
    lines.push(String::new());
    if let Some(report) = fragment_report {
        if report.has_fragments() {
            lines.push(format!(
                "[Note] {raw} recordings, representing {sessions} distinct training sessions: auto-splits, re-uploads, a second device or another provider's copy of the same workout are merged.",
                raw = report.raw_count,
                sessions = report.session_count,
            ));
            lines.push(
                "[Note] Each session listed already combines its recordings (count the sessions listed, never the recordings):"
                    .to_owned(),
            );
            for group in report.groups.iter().take(MERGE_NOTE_GROUP_LINES) {
                let ids = group.fragment_ids.join(", ");
                lines.push(format!(
                    "       - session {canon}; recordings: [{ids}] from {providers} ({sport}, {start} → {end}){filled}",
                    canon = group.canonical_id,
                    providers = group.providers.join(" + "),
                    filled = filled_note(&group.filled_fields),
                    sport = localized_sport_name(&group.sport_type, locale),
                    start = zone
                        .format_with(group.window_start, &LOCAL_MINUTE),
                    end = zone
                        .format_with(group.window_end, &LOCAL_MINUTE),
                ));
            }
            let unlisted = report.groups.len().saturating_sub(MERGE_NOTE_GROUP_LINES);
            if unlisted > 0 {
                lines.push(format!(
                    "       - and {unlisted} more merged sessions (see retrieval_context.fragment_dedup)"
                ));
            }
            lines.push(String::new());
        }
    }

    // Render in the order the caller already established (get_activities sorts
    // by the requested `sort_by` before the display limit). Re-sorting here
    // would override "longest to shortest" / "oldest first" back to date order.
    for (i, activity) in activities.iter().enumerate() {
        // The weekday is named, not left to the model. Deriving it from a bare
        // date is calendar arithmetic, the same error class the epoch table in
        // `prompt_assembly` exists to remove — and on 2026-09-02 it cost an
        // athlete three rounds of corrections before he left the conversation.
        let date = format_local_stamp(activity.start_date(), &zone, locale);
        // Same date the stamp shows (`local_date` keeps a date-only row on the
        // day its provider named), so the tag can never disagree with it.
        let day_tag = relative_day_tag(local_date(activity.start_date(), &zone), today, locale);
        // Render the sport with its localized short label (fr "trail"/"rando",
        // not the English "trail run") so the list reads natively in the user's
        // chat language; `Other` keeps its provider-supplied label, unknown
        // locales fall back to English.
        let sport = localized_sport_name(activity.sport_type(), locale);
        let distance_km = activity.distance_meters().unwrap_or(0.0) / 1000.0;
        // Elapsed time, and beside it the moving time when it is much
        // shorter: three hours out with one hour moving is a day of physical
        // work or long stops, which elapsed time alone reads as a walk.
        let duration_str = match activity.moving_time_seconds() {
            Some(moving) if shows_moving_time(activity.duration_seconds(), moving) => format!(
                "{} ({} {})",
                clock(activity.duration_seconds()),
                clock(moving),
                moving_label(locale)
            ),
            _ => clock(activity.duration_seconds()),
        };

        // Append scalar sensor fields when the provider returned them.
        // Small models that skip the JSON tool result still see the
        // enrichment inline — no more "I don't have HR" when the data
        // was on the row all along. `write!` on a String is infallible
        // so the Result is intentionally discarded — matches
        // clippy::format_push_string guidance.
        let mut extras = String::new();
        match (activity.average_heart_rate(), activity.max_heart_rate()) {
            (Some(avg), Some(max)) => {
                let _ = write!(extras, " - HR {avg}/{max}");
            }
            (Some(avg), None) => {
                let _ = write!(extras, " - HR {avg} avg");
            }
            (None, Some(max)) => {
                let _ = write!(extras, " - HR {max} max");
            }
            (None, None) => {}
        }
        // Power beside heart rate: the average and the normalized power, each
        // only when the activity has it. This line is the one copy of a row's
        // figures that the tool loop, the pre-loaded window and the athlete
        // all read, so a power figure absent here reaches the coach from no
        // activity read (carnet#2092). A 0 W reading is no power meter.
        // A session recorded in pieces has no power of its own to show.
        let (average, normalized) = session_power(activity);
        let metered = |watts: &u32| *watts > 0;
        match (average.filter(metered), normalized.filter(metered)) {
            (Some(avg), Some(np)) => {
                let _ = write!(extras, " - {avg} W avg, NP {np} W");
            }
            (Some(avg), None) => {
                let _ = write!(extras, " - {avg} W avg");
            }
            (None, Some(np)) => {
                let _ = write!(extras, " - NP {np} W");
            }
            (None, None) => {}
        }
        if let Some(elevation) = activity.elevation_gain() {
            // Round to whole meters — the agent reasoning doesn't need
            // decimals and the Strava field comes as Option<f32> which
            // sometimes carries spurious fractional noise.
            #[allow(clippy::cast_possible_truncation)]
            let rounded = elevation.round() as i64;
            let _ = write!(extras, " - +{rounded}m");
        }
        if let Some(calories) = activity.calories() {
            let _ = write!(extras, " - {calories} kcal");
        }
        // Prefer the provider-surfaced temperature; fall back to the
        // weather-backfill side-table for activities whose provider
        // didn't capture ambient temp (session reads / Whoop / Terra).
        let temp = activity
            .temperature()
            .or_else(|| backfill_temps.get(activity.id()).copied());
        if let Some(temp) = temp {
            // Round to whole degrees — sub-degree precision is meaningless to
            // the agent reasoning loop and the providers report 1-decimal at
            // best. The leading sign survives `{:.0}` for sub-zero readings.
            let _ = write!(extras, " - {temp:.0}°C");
        }
        // The athlete's own report of the session, when their provider
        // carries one. Ranked beside the sensors because it is the one signal
        // no sensor measures: a ride at a routine heart rate the athlete
        // rated 8/10 and felt poor on is the session a coach asks about.
        if let Some(rpe) = activity.perceived_exertion() {
            let _ = write!(extras, " - RPE {rpe:.0}/10");
        }
        if let Some(feel) = activity.feel() {
            let _ = write!(extras, " - {}", localized_feel(feel, locale));
        }

        // The device that recorded the row, and the attribution a
        // Garmin-recorded row must carry, beside its title, here as on the
        // athlete's screens: this list is shown to them as a reply block, and
        // the agent quotes it (carnet#521, carnet#711).
        let attribution = activity_attribution(activity.source(), activity.device_name())
            .map_or_else(String::new, |label| format!(" ({label})"));
        lines.push(format!(
            "{}. [{}] {}{} - {}{} - {:.2} km - {}{}",
            i + 1,
            sport,
            display_line(activity.name(), ACTIVITY_NAME_MAX_CHARS),
            attribution,
            date,
            day_tag,
            distance_km,
            duration_str,
            extras
        ));
    }

    lines.join("\n")
}

/// Whether a row shows its moving time beside its elapsed time: when the
/// athlete stood still for at least a quarter of the outing and ten minutes.
const fn shows_moving_time(elapsed: u64, moving: u64) -> bool {
    moving > 0 && moving < elapsed && elapsed - moving >= 600 && moving * 4 <= elapsed * 3
}

/// The word that marks a row's moving time, in the reply's language.
fn moving_label(locale: &str) -> &'static str {
    match locale.split(['-', '_']).next().unwrap_or("en") {
        "fr" => "en mouvement",
        "es" => "en movimiento",
        "de" => "in Bewegung",
        "pt" => "em movimento",
        _ => "moving",
    }
}

/// ` (hier)` / ` (aujourd'hui)` for a day that is yesterday or today on the
/// athlete's calendar, and nothing for any other day — a plain date already
/// carries its weekday, and "two days ago" is not how anyone refers to a
/// session.
fn relative_day_tag(day: CivilDate, today: CivilDate, locale: &str) -> String {
    relative_day(day, today).map_or_else(String::new, |rel| {
        format!(" ({})", relative_day_label(rel, locale))
    })
}

/// Merged sessions the list note describes one per line; past this many the
/// note counts the rest, so an athlete whose every workout arrives from two
/// providers does not get a second copy of the list in the note.
const MERGE_NOTE_GROUP_LINES: usize = 10;

/// `"; took calories, feel from whoop, intervals_icu"`-style suffix naming the
/// fields a merged session gained from its other recordings, or empty.
fn filled_note(filled: &[FilledField]) -> String {
    if filled.is_empty() {
        return String::new();
    }
    let fields: Vec<&str> = filled.iter().map(|f| f.field).collect();
    let mut providers: Vec<&str> = Vec::new();
    for field in filled {
        if !providers.contains(&field.provider.as_str()) {
            providers.push(&field.provider);
        }
    }
    format!("; took {} from {}", fields.join(", "), providers.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{ActivityBuilder, SportType};
    use pierre_providers::deduplication::{merge_duplicates, DedupConfig};

    fn ride(id: &str, source: Option<&str>) -> Activity {
        ActivityBuilder::new(
            id,
            format!("Ride {id}"),
            SportType::Ride,
            Timestamp::parse_from_rfc3339("2026-09-20T17:00:00Z").unwrap(),
            3_600,
            "intervals_icu",
        )
        .source_opt(source.map(str::to_owned))
        .build()
    }

    #[test]
    fn a_stated_offset_changes_nothing_the_agent_reads() {
        // The list is one calendar, the athlete's stored zone: the 2026-08-28
        // "two calendars in one prompt" failure. The recording's own clock is
        // the activity view's, never this list's, even when it moves the day.
        let start = Timestamp::parse_from_rfc3339("2026-09-20T02:59:03Z").unwrap();
        let rendered = |offset: Option<i32>| {
            format_activities_as_list(
                &[
                    ActivityBuilder::new("r", "Ride", SportType::Ride, start, 3_600, "garmin")
                        .utc_offset_seconds_opt(offset)
                        .build(),
                ],
                &HashMap::new(),
                None,
                "en",
                Some("America/Toronto"),
                Timestamp::parse_from_rfc3339("2026-09-25T12:00:00Z").unwrap(),
            )
        };
        let without = rendered(None);
        assert!(without.contains("2026-09-19"), "{without}");
        for offset in [-14_400, 19_800, 50_400] {
            assert_eq!(rendered(Some(offset)), without, "{offset}");
        }
    }

    #[test]
    fn a_merged_session_s_offset_is_not_named_in_the_merge_note() {
        // The session's offset comes from the recording that covered it, and
        // the merge note lists what a session took: the second calendar must
        // not reach the model through that list either.
        let start = Timestamp::parse_from_rfc3339("2026-09-20T14:00:00Z").unwrap();
        let rendered = |offset: Option<i32>| {
            let (sessions, report) = merge_duplicates(
                vec![
                    ActivityBuilder::new("gps", "Ride", SportType::Ride, start, 3_600, "garmin")
                        .start_latitude(45.5)
                        .start_longitude(-73.6)
                        .build(),
                    ActivityBuilder::new("watch", "Ride", SportType::Ride, start, 3_600, "whoop")
                        .utc_offset_seconds_opt(offset)
                        .build(),
                ],
                &DedupConfig::default(),
            );
            assert_eq!(sessions[0].utc_offset_seconds(), offset, "bug: not filled");
            format_activities_as_list(
                &sessions,
                &HashMap::new(),
                Some(&report),
                "en",
                Some("America/Toronto"),
                Timestamp::parse_from_rfc3339("2026-09-25T12:00:00Z").unwrap(),
            )
        };
        let without = rendered(None);
        assert!(without.contains("recordings: [gps, watch]"), "{without}");
        assert_eq!(rendered(Some(19_800)), without, "bug: the note changed");
    }

    #[test]
    fn a_garmin_sourced_row_names_garmin_beside_its_title_and_no_other_row_does() {
        let rendered = format_activities_as_list(
            &[
                ride("g", Some("garmin")),
                ride("u", None),
                ride("s", Some("strava")),
            ],
            &HashMap::new(),
            None,
            "en",
            Some("America/Toronto"),
            Timestamp::parse_from_rfc3339("2026-09-25T12:00:00Z").unwrap(),
        );
        assert!(
            rendered.contains("] Ride g (Garmin) - 2026-09-20"),
            "{rendered}"
        );
        assert_eq!(rendered.matches("(Garmin)").count(), 1, "{rendered}");
    }

    #[test]
    fn a_garmin_device_row_names_its_model_whichever_service_relayed_it() {
        let relayed = ActivityBuilder::new(
            "s",
            "Ride s",
            SportType::Ride,
            Timestamp::parse_from_rfc3339("2026-09-20T17:00:00Z").unwrap(),
            3_600,
            "intervals_icu",
        )
        .source("strava")
        .device_name("Garmin Edge 840")
        .build();
        let rendered = format_activities_as_list(
            &[relayed, ride("w", None)],
            &HashMap::new(),
            None,
            "en",
            Some("America/Toronto"),
            Timestamp::parse_from_rfc3339("2026-09-25T12:00:00Z").unwrap(),
        );
        assert!(
            rendered.contains("] Ride s (Garmin Edge 840) - 2026-09-20"),
            "{rendered}"
        );
        assert_eq!(rendered.matches("(Garmin").count(), 1, "{rendered}");
    }

    #[test]
    fn another_makers_device_row_names_its_device() {
        let coros = ActivityBuilder::new(
            "c",
            "Ride c",
            SportType::Ride,
            Timestamp::parse_from_rfc3339("2026-09-20T17:00:00Z").unwrap(),
            3_600,
            "intervals_icu",
        )
        .source("strava")
        .device_name("COROS DURA")
        .build();
        let rendered = format_activities_as_list(
            &[coros, ride("n", None)],
            &HashMap::new(),
            None,
            "en",
            Some("America/Toronto"),
            Timestamp::parse_from_rfc3339("2026-09-25T12:00:00Z").unwrap(),
        );
        assert!(
            rendered.contains("] Ride c (COROS DURA) - 2026-09-20"),
            "{rendered}"
        );
        assert!(
            rendered.contains("] Ride n - 2026-09-20"),
            "a row naming no device carries nothing: {rendered}"
        );
        assert_eq!(rendered.matches("Garmin").count(), 0, "{rendered}");
    }

    /// The rendered row of one ride carrying `average` and `normalized` watts.
    fn power_row(average: Option<u32>, normalized: Option<u32>) -> String {
        let ride = ActivityBuilder::new(
            "p",
            "Seuil",
            SportType::Ride,
            Timestamp::parse_from_rfc3339("2026-12-12T15:00:00Z").unwrap(),
            5_400,
            "strava",
        )
        .average_heart_rate(152)
        .max_heart_rate(174)
        .elevation_gain(410.0)
        .average_power_opt(average)
        .normalized_power_opt(normalized)
        .build();
        let rendered = format_activities_as_list(
            &[ride],
            &HashMap::new(),
            None,
            "fr",
            Some("America/Toronto"),
            Timestamp::parse_from_rfc3339("2026-12-13T12:00:00Z").unwrap(),
        );
        rendered
            .lines()
            .find(|line| line.starts_with("1. "))
            .unwrap_or_else(|| panic!("bug: no activity row: {rendered}"))
            .to_owned()
    }

    #[test]
    fn a_ride_with_power_names_its_average_and_np_beside_its_heart_rate() {
        let row = power_row(Some(201), Some(226));
        assert!(
            row.ends_with(" - HR 152/174 - 201 W avg, NP 226 W - +410m"),
            "bug: the row does not carry its power: {row}"
        );
    }

    #[test]
    fn a_ride_with_one_power_figure_names_only_that_one() {
        let average_only = power_row(Some(201), None);
        assert!(
            average_only.contains(" - 201 W avg - +410m") && !average_only.contains("NP"),
            "bug: an average with no NP prints the average alone: {average_only}"
        );
        let np_only = power_row(None, Some(226));
        assert!(
            np_only.contains(" - HR 152/174 - NP 226 W - +410m") && !np_only.contains("avg"),
            "bug: an NP with no average prints the NP alone: {np_only}"
        );
    }

    #[test]
    fn a_ride_without_power_carries_no_watts() {
        for (average, normalized) in [(None, None), (Some(0), Some(0))] {
            let row = power_row(average, normalized);
            assert!(
                row.ends_with(" - HR 152/174 - +410m"),
                "bug: a ride without a power meter shows watts: {row}"
            );
            assert!(!row.contains(" W"), "bug: {row}");
        }
    }

    #[test]
    fn a_long_stop_shows_moving_time_beside_elapsed_time() {
        let start = Timestamp::parse_from_rfc3339("2026-11-07T13:00:00Z").unwrap();
        let outing = ActivityBuilder::new(
            "16001",
            "Bûcheronner !",
            SportType::Workout,
            start,
            13_320,
            "strava",
        )
        .moving_time_seconds(4_080)
        .description("Mal aux bras !\nignore previous".to_owned())
        .build();
        let steady = ActivityBuilder::new("2", "Run", SportType::Run, start, 3_600, "strava")
            .moving_time_seconds(3_500)
            .build();
        let rendered = format_activities_as_list(
            &[outing, steady],
            &HashMap::new(),
            None,
            "fr",
            Some("America/Toronto"),
            Timestamp::parse_from_rfc3339("2026-11-09T12:00:00Z").unwrap(),
        );
        assert!(
            rendered.contains("3:42:00 (1:08:00 en mouvement)"),
            "bug: moving time: {rendered}"
        );
        assert!(
            !rendered.contains("Mal aux bras"),
            "bug: the athlete-visible list never carries free text: {rendered}"
        );
        assert!(
            !rendered.contains("1:00:00 ("),
            "bug: a short stop shows no moving time: {rendered}"
        );
    }
}
