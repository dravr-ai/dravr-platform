// ABOUTME: What the light reaction to a landed workout reads: the workout through the athlete's AI terms, and whether it is key
// ABOUTME: Its usual session, intensity factor, planned duration and decoupling feed the key-session rule; it words the data line (carnet#2022)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The light reaction's read (carnet#2022).
//!
//! The reaction runs no tool: the platform reads the workout and hands the
//! model what it read. So the read is made the way a tool's would be: as a
//! read for a model ([`ai_scope::for_model`]) under the athlete's AI consents
//! ([`under_ai_consent`]), inside a tracked platform job
//! ([`ai_scope::tracking`], [`ai_scope::serve_over`]), and through the
//! athlete's provider terms ([`ai_scope::filter_activities`]): a workout
//! their terms or their consents keep from the agent is not read, and the
//! reaction does not run. What the read touched — the workouts, their
//! profile, their plan — is stamped on the post it feeds
//! ([`SessionRead::provenance`]).
//!
//! The same read says whether the workout is a key session
//! ([`dravr_cageux::key_session`]): its usual session from the athlete's
//! other workouts of the last four weeks, its intensity factor (a ride's
//! against their saved FTP, ahead of the one its provider recorded), the
//! duration their plan held for the day, and its aerobic decoupling when its
//! samples are stored.

use dravr_cageux::key_session::{
    key_session, session_seconds, usual_session_seconds, KeyReason, SessionContext,
};
use dravr_cageux::metrics::MetricsCalculator;
use dravr_cageux::visitor::{DecouplingDetector, TimeSeriesExt};
use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_core::duration_text;
use pierre_core::models::{Activity, SportType, UnitSystem};
use pierre_core::transport::Transport;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_services::live_activities::LandedSession;
use pierre_services::notification_text;
use pierre_services::plan_card::{try_load_plan_weeks_between, PlanSpan};
use pierre_services::provider_notice::under_ai_consent;
use pierre_tool_runtime::implementations::sport_labels::localized_sport_name;
use tracing::warn;

use crate::mcp::resources::ServerContext;
use crate::services::post_delivery::PostAthlete;

/// How far back the athlete's usual session is read.
const USUAL_WINDOW: Elapsed = Elapsed::days(28);

/// The most workouts read for the usual session.
const WINDOW_LIMIT: i64 = 200;

/// What the light reaction read of one landed workout.
pub(crate) struct SessionRead {
    /// The workout, as the athlete's terms let the agent see it.
    pub activity: Activity,
    /// Why it is a key session; `None` when it is not one.
    pub key: Option<KeyReason>,
    /// Its intensity factor, when known: a ride's power against the athlete's
    /// saved FTP, ahead of the one its provider recorded.
    pub intensity_factor: Option<f64>,
    /// What the read touched, stamped on the post it feeds.
    pub provenance: Provenance,
}

/// Read `session` for `athlete` at `now`. `None` (logged when it is a
/// failure) when the workout is not stored, or their terms keep it from the
/// agent.
pub(crate) async fn read_session(
    resources: &ServerContext,
    athlete: PostAthlete,
    session: &LandedSession,
    zone: &Zone,
    now: Timestamp,
) -> Option<SessionRead> {
    let provenance = Provenance::default();
    // Every read the reaction is written from is a read for a model, as a
    // tool's is (carnet#723): over a platform job (carnet#724), under the
    // athlete's AI consents (carnet#726), and tracked so the post is stamped
    // with what it touched (carnet#769). Boxed before the scopes wrap it, so
    // each wrapper carries a pointer rather than the read's whole state.
    let tracked = ai_scope::tracking(
        provenance.clone(),
        Box::pin(read_workout(resources, athlete, session, zone, now)),
    );
    let (activity, context) = ai_scope::serve_over(
        Transport::PlatformJob,
        ai_scope::for_model(under_ai_consent(
            &resources.common.repos,
            athlete.tenant_id.as_uuid(),
            athlete.user_id,
            tracked,
        )),
    )
    .await?;
    Some(SessionRead {
        key: key_session(&activity, &context),
        intensity_factor: context.intensity_factor,
        activity,
        provenance,
    })
}

/// The landed workout and what it is judged on, read inside the scopes
/// [`read_session`] sets. `None` (logged when it is a failure) when the
/// workout is not stored, or the athlete's terms keep it from the agent.
async fn read_workout(
    resources: &ServerContext,
    athlete: PostAthlete,
    session: &LandedSession,
    zone: &Zone,
    now: Timestamp,
) -> Option<(Activity, SessionContext)> {
    let terms = resources.fitness.provider_registry.as_ref();
    let window = match resources
        .common
        .repos
        .activity_cache
        .get_cached_activities(
            athlete.user_id,
            &athlete.tenant_id,
            None,
            session.start - USUAL_WINDOW,
            now,
            WINDOW_LIMIT,
        )
        .await
    {
        Ok(window) => window,
        Err(e) => {
            warn!(error = %e, "Landing read: the athlete's workouts are unreadable");
            return None;
        }
    };
    // The landed workout is found among the copies the athlete's terms let
    // the agent read, before any merging: a second source's copy of the same
    // ride must not take its place. Its usual session is read from the other
    // workouts, each counted once however many sources hold it.
    let (landed, others): (Vec<Activity>, Vec<Activity>) =
        ai_scope::filter_activities(terms, window)
            .into_iter()
            .partition(|activity| is_landed(activity, session));
    let activity = landed.into_iter().next()?;
    let (others, _) = merge_duplicates(others, &DedupConfig::from_env());
    let usual = usual_session_seconds(
        &others
            .iter()
            .filter(|other| other.start_date() < session.start)
            .map(session_seconds)
            .collect::<Vec<_>>(),
    );
    let context = SessionContext {
        usual_session_seconds: usual,
        intensity_factor: intensity_factor(resources, athlete, &activity).await,
        planned_seconds: planned_seconds(resources, athlete, session, zone, now).await,
        decoupling_percent: decoupling(resources, athlete, session).await,
    };
    Some((activity, context))
}

/// Whether `activity` is the landed `session`: the same provider and id.
fn is_landed(activity: &Activity, session: &LandedSession) -> bool {
    activity.provider() == session.provider && activity.id() == session.activity_id
}

/// The workout's intensity factor as dravr-cageux reads it with the FTP of the
/// athlete's profile; `None` when the agent may read no profile (logged when
/// unreadable).
async fn intensity_factor(
    resources: &ServerContext,
    athlete: PostAthlete,
    activity: &Activity,
) -> Option<f64> {
    let profile = match resources
        .common
        .repos
        .user_physiological_profile
        .get_user_physiological_profile(athlete.tenant_id, athlete.user_id)
        .await
    {
        // Admitted as every reader of the stored profile admits it: its
        // stamp, the sources it was set from, and the read of it, recorded
        // on the post (carnet#769, carnet#1157).
        Ok(profile) => profile.filter(ai_scope::admit_profile)?,
        Err(e) => {
            warn!(error = %e, "Landing read: the athlete's profile is unreadable");
            return None;
        }
    };
    let calculator = MetricsCalculator {
        ftp: profile.ftp_watts.map(f64::from),
        ..MetricsCalculator::new()
    };
    calculator
        .calculate_metrics(activity)
        .ok()
        .and_then(|metrics| metrics.intensity_factor)
}

/// How long the athlete's plan held for the workout's day, in seconds, when
/// they hold an active plan with a session that day (logged when
/// unreadable).
async fn planned_seconds(
    resources: &ServerContext,
    athlete: PostAthlete,
    session: &LandedSession,
    zone: &Zone,
    now: Timestamp,
) -> Option<f64> {
    let day = zone.date_at(session.start);
    let span = PlanSpan {
        today: zone.date_at(now),
        from: day,
        to: day,
    };
    let weeks = match try_load_plan_weeks_between(
        &resources.common.repos,
        athlete.tenant_id,
        athlete.user_id,
        span,
        &resources.mcp.messaging_strings_registry,
        // Only the day's duration is read: the card's words are not shown.
        "en",
    )
    .await
    {
        Ok(weeks) => weeks?,
        Err(e) => {
            warn!(error = %e, "Landing read: the athlete's plan is unreadable");
            return None;
        }
    };
    let date = day.to_string();
    weeks
        .iter()
        .flat_map(|week| week.days.iter())
        .find(|card| card.date == date && !card.rest)
        .and_then(|card| card.duration_min)
        .map(|minutes| f64::from(minutes) * 60.0)
}

/// The workout's aerobic decoupling, in percent, when its samples are stored
/// (logged when unreadable).
async fn decoupling(
    resources: &ServerContext,
    athlete: PostAthlete,
    session: &LandedSession,
) -> Option<f64> {
    let stream = match resources
        .common
        .repos
        .activity_streams
        .get_activity_streams(
            &athlete.tenant_id,
            athlete.user_id,
            &session.provider,
            &session.activity_id,
        )
        .await
    {
        Ok(stream) => stream?,
        Err(e) => {
            warn!(error = %e, "Landing read: the workout's samples are unreadable");
            return None;
        }
    };
    let mut detector = DecouplingDetector::default();
    stream.accept(&mut detector);
    detector.decoupling_percentage()
}

/// The duration the athlete is shown, in seconds: the moving time, else the
/// elapsed time. It differs from [`session_seconds`] on purpose. The athlete
/// reads it as their own app shows it, and it matches the pace beside it, which
/// is over the moving time. Whether the session is long is judged by
/// cageux's rule, which counts the moving time only for a ride or a road run.
fn shown_seconds(activity: &Activity) -> f64 {
    activity
        .moving_time_seconds()
        .unwrap_or_else(|| activity.duration_seconds()) as f64
}

/// The workout in one line for the athlete, in `locale` and `units`: sport,
/// duration, distance, pace for a run or power for a ride, heart rate.
pub(crate) fn worded_line(activity: &Activity, locale: &str, units: UnitSystem) -> String {
    let mut parts = vec![
        localized_sport_name(activity.sport_type(), locale),
        duration_text(shown_seconds(activity)),
    ];
    if let Some(metres) = activity.distance_meters().filter(|metres| *metres > 0.0) {
        parts.push(distance_text(metres, units, locale));
    }
    if is_run(activity.sport_type()) {
        if let Some(pace) = activity
            .average_speed()
            .and_then(|speed| pace_text(speed, units))
        {
            parts.push(pace);
        }
    } else if let Some(watts) = activity
        .normalized_power()
        .or_else(|| activity.average_power())
    {
        parts.push(format!("{watts} W"));
    }
    if let Some(bpm) = activity.average_heart_rate() {
        parts.push(format!("{bpm} bpm"));
    }
    parts.join(" · ")
}

/// A duration as `1 h 02`, or `45 min` under an hour.
fn duration_text(seconds: f64) -> String {
    let minutes = (seconds / 60.0).round() as u64;
    if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {:02}", minutes / 60, minutes % 60)
    }
}

/// A distance in kilometres or miles, to a tenth, in `locale`'s notation:
/// `31.4 km`, `31,4 km` in French.
fn distance_text(metres: f64, units: UnitSystem, locale: &str) -> String {
    let distance = units.distance_from_km(metres / 1_000.0);
    format!(
        "{} {}",
        notification_text::decimal(distance, locale),
        units.distance_symbol()
    )
}

/// A pace per kilometre or mile, as `5:12 /km`; `None` without a speed.
fn pace_text(metres_per_second: f64, units: UnitSystem) -> Option<String> {
    if !metres_per_second.is_finite() || metres_per_second <= 0.0 {
        return None;
    }
    // The metres in one of the athlete's distance units.
    let unit_metres = 1_000.0 / units.distance_from_km(1.0);
    let seconds = (unit_metres / metres_per_second).round() as u64;
    Some(format!(
        "{}:{:02} /{}",
        seconds / 60,
        seconds % 60,
        units.distance_symbol()
    ))
}

/// Whether the sport is read by its pace rather than its power.
const fn is_run(sport: &SportType) -> bool {
    matches!(
        sport,
        SportType::Run
            | SportType::VirtualRun
            | SportType::TrailRunning
            | SportType::Walk
            | SportType::Hike
    )
}

/// The facts the light reaction's turn is written from, in `locale` and
/// `units`: exact figures, each named, never the rounded data line the
/// athlete reads. A duration is a clock to the second
/// ([`duration_text::clock`]) and power says whether it is normalized or
/// average, so the reply quotes what was measured (carnet#1015). Then why the
/// workout is key, and its intensity factor when known.
pub(crate) fn facts(read: &SessionRead, locale: &str, units: UnitSystem) -> String {
    let activity = &read.activity;
    let mut facts = vec![
        localized_sport_name(activity.sport_type(), locale),
        format!(
            "duration {}",
            duration_text::clock(shown_seconds(activity) as u64)
        ),
    ];
    if let Some(metres) = activity.distance_meters().filter(|metres| *metres > 0.0) {
        facts.push(format!("distance {}", distance_text(metres, units, locale)));
    }
    if let Some(pace) = activity
        .average_speed()
        .filter(|_| is_run(activity.sport_type()))
        .and_then(|speed| pace_text(speed, units))
    {
        facts.push(format!("average pace {pace}"));
    }
    if let Some(watts) = activity.normalized_power() {
        facts.push(format!("normalized power {watts} W"));
    } else if let Some(watts) = activity.average_power() {
        facts.push(format!("average power {watts} W"));
    }
    if let Some(bpm) = activity.average_heart_rate() {
        facts.push(format!("average heart rate {bpm} bpm"));
    }
    if let Some(key) = read.key {
        facts.push(format!("key session: {}", key.as_str()));
    }
    if let Some(factor) = read.intensity_factor {
        facts.push(format!("intensity factor {factor:.2}"));
    }
    facts.join("; ")
}

#[cfg(test)]
mod tests {
    use dravr_cageux::models::ActivityBuilder;

    use super::*;

    /// A 2 h hike the watch had moving 50 minutes.
    fn slow_hike() -> Activity {
        ActivityBuilder::new(
            "hike".to_owned(),
            "Hike".to_owned(),
            SportType::Hike,
            Timestamp::now(),
            2 * 3_600,
            "garmin".to_owned(),
        )
        .moving_time_seconds(50 * 60)
        .build()
    }

    #[test]
    fn a_long_hike_is_key_by_its_total_time_and_shows_its_moving_time() {
        let hike = slow_hike();
        assert_eq!(
            key_session(&hike, &SessionContext::default()),
            Some(KeyReason::Long),
            "bug: a 2 h hike with a short moving time was not announced as a key session"
        );
        let line = worded_line(&hike, "en", UnitSystem::Metric);
        assert!(
            line.contains("50 min") && !line.contains("2 h"),
            "bug: the athlete must be shown the moving time their app shows, got {line}"
        );
        let read = SessionRead {
            activity: hike,
            key: Some(KeyReason::Long),
            intensity_factor: None,
            provenance: Provenance::default(),
        };
        let told = facts(&read, "en", UnitSystem::Metric);
        assert!(
            told.contains("duration 0:50:00") && told.contains("key session: long"),
            "bug: the model must be told the moving time the athlete reads, got {told}"
        );
    }

    #[test]
    fn durations_read_in_minutes_then_hours() {
        assert_eq!(
            duration_text(45.0 * 60.0),
            "45 min",
            "bug: under an hour reads in minutes"
        );
        assert_eq!(
            duration_text(62.0 * 60.0),
            "1 h 02",
            "bug: past an hour reads in hours and two-digit minutes"
        );
        assert_eq!(
            duration_text(150.0 * 60.0),
            "2 h 30",
            "bug: two and a half hours"
        );
    }

    #[test]
    fn distance_and_pace_follow_the_athletes_units_and_language() {
        assert_eq!(
            distance_text(31_400.0, UnitSystem::Metric, "en"),
            "31.4 km",
            "bug: a metric distance in English"
        );
        assert_eq!(
            distance_text(31_400.0, UnitSystem::Metric, "fr"),
            "31,4 km",
            "bug: a French distance must use the decimal comma"
        );
        assert_eq!(
            distance_text(16_093.44, UnitSystem::Imperial, "en"),
            "10.0 mi",
            "bug: an imperial distance reads in miles"
        );
        // 3.2 m/s is 5:13 a kilometre, 8:23 a mile.
        assert_eq!(
            pace_text(3.2, UnitSystem::Metric).as_deref(),
            Some("5:13 /km"),
            "bug: a metric pace"
        );
        assert_eq!(
            pace_text(3.2, UnitSystem::Imperial).as_deref(),
            Some("8:23 /mi"),
            "bug: an imperial pace reads per mile"
        );
        assert_eq!(
            pace_text(0.0, UnitSystem::Metric),
            None,
            "bug: no speed, no pace"
        );
    }
}
