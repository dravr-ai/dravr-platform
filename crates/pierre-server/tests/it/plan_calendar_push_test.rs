// ABOUTME: Pure tests for the plan → calendar mapping: sport aliases, day rendering, desired-entry keys, the ledger diff
// ABOUTME: Also pins the RelativeIntensity grammar and the CalendarKey formats every calendar write depends on
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! The reconciler's decisions, judged without a provider or a database:
//! which plan days become which calendar entries under which keys, and what
//! a push would create, update, or remove against a given ledger.

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::models::periodization::{RpeRange, ThresholdBasis};
use pierre_core::models::{
    CalendarEventSource, CalendarKey, PlannedSession, PlannedSessionKind, PrescribedWorkout,
    RelativeIntensity, SportType, WorkoutStep,
};
use pierre_core::transport::TransportPolicy;
use pierre_memory::training_plans::{
    GoalRace, PlanStatus, PlanWeek, PlannedDay, RacePriority, TrainingPlan, WeekStatus,
};
use pierre_services::plan_calendar_push::{
    desired_entries, diff_against_ledger, entry_author, plan_day_session, plan_sport,
    week_note_session, DesiredEntry, KeyChange,
};
use pierre_services::plan_fueling::FuelingDisclosure;
use uuid::Uuid;

fn date(s: &str) -> CivilDate {
    CivilDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

fn day(
    date: &str,
    sport: &str,
    workout: &str,
    minutes: Option<u32>,
    intensity: &str,
) -> PlannedDay {
    PlannedDay {
        date: date.to_owned(),
        sport: sport.to_owned(),
        workout: workout.to_owned(),
        title: None,
        duration_min: minutes,
        intensity: intensity.to_owned(),
        steps: Vec::new(),
        fueling: None,
        template_slug: None,
        template_params: None,
        template_source: None,
        template_preset: None,
        envelope: None,
        coach_original: None,
        coach_added: false,
        coach_call: None,
    }
}

fn rest(date: &str) -> PlannedDay {
    day(date, "rest", "", None, "")
}

/// The steps of a classic threshold session as an agent states them: 15 min
/// warm-up, 3 × (8 min on / 4 min off), 10 min cool-down — 61 minutes.
fn threshold_steps() -> Vec<WorkoutStep> {
    let step = |label: &str, seconds: u32, zone: &str, repeat: u32| WorkoutStep {
        label: label.to_owned(),
        duration_seconds: seconds,
        distance_meters: None,
        target_zone: zone.to_owned(),
        repeat,
        repeat_group: None,
        note: None,
    };
    vec![
        step("Warm-up", 900, "Z1", 1),
        step("Work", 480, "88-93% FTP", 3),
        step("Recovery", 240, "Z1", 3),
        step("Cool-down", 600, "Z1", 1),
    ]
}

fn week(id: &str, week_start: &str, focus: &str, days: Vec<PlannedDay>) -> PlanWeek {
    PlanWeek {
        id: id.to_owned(),
        tenant_id: "t".to_owned(),
        user_id: "u".to_owned(),
        plan_id: "p".to_owned(),
        week_start: week_start.to_owned(),
        focus: focus.to_owned(),
        days,
        status: WeekStatus::Active,
        supersedes_id: None,
        adjustment_reason: String::new(),
        author_agent_id: None,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
        phase_index: None,
    }
}

/// A live ledger row as a push leaves one, carrying the entry's own hash.
fn live_row(user_id: Uuid, entry: &DesiredEntry) -> PrescribedWorkout {
    let now = Timestamp::now();
    PrescribedWorkout {
        id: Uuid::new_v4(),
        tenant_id: Uuid::new_v4(),
        user_id,
        agent_id: None,
        template_slug: None,
        sport: entry.session.sport.clone(),
        prescribed_for_date: entry.session.date,
        provider: "intervals_icu".to_owned(),
        provider_event_id: Some("1".to_owned()),
        external_id: Some(entry.session.external_id.clone()),
        source: entry.source,
        plan_week_id: Some(entry.plan_week_id.clone()),
        replaces_id: None,
        payload_hash: Some(entry.session.payload_hash().unwrap()),
        payload_json: serde_json::to_string(&entry.session).unwrap(),
        status: PrescribedWorkout::STATUS_PUSHED.to_owned(),
        created_at: now,
        updated_at: now,
        transport_policy: TransportPolicy::AnyTransport,
    }
}

#[test]
fn sports_are_read_the_way_coaches_write_them() {
    assert_eq!(plan_sport("vélo"), SportType::Ride);
    assert_eq!(plan_sport("Bike"), SportType::Ride);
    assert_eq!(plan_sport("mtb"), SportType::MountainBike);
    assert_eq!(plan_sport("gravel"), SportType::GravelRide);
    assert_eq!(plan_sport("course à pied"), SportType::Run);
    assert_eq!(plan_sport("trail"), SportType::TrailRunning);
    assert_eq!(plan_sport("natation"), SportType::Swim);
    assert_eq!(plan_sport("muscu"), SportType::StrengthTraining);
    assert_eq!(plan_sport("yoga"), SportType::Yoga);
    // Canonical snake-case names still resolve, and an unknown label is kept
    // rather than guessed at.
    assert_eq!(
        plan_sport("cross_country_skiing"),
        SportType::CrossCountrySkiing
    );
    assert_eq!(
        plan_sport("curling"),
        SportType::Other("curling".to_owned())
    );
}

#[test]
fn a_zoned_day_becomes_one_timed_step_and_a_prose_day_stays_prose() {
    let user = Uuid::new_v4();
    let zoned = plan_day_session(
        user,
        &day(
            "2026-09-07",
            "vélo",
            "2h endurance, low HR on climbs",
            Some(120),
            "Z2",
        ),
        0,
        &FuelingDisclosure::Shown,
    )
    .expect("a training day renders");
    assert_eq!(zoned.kind, PlannedSessionKind::Workout);
    assert_eq!(zoned.sport, SportType::Ride);
    assert_eq!(zoned.name, "2h endurance, low HR on climbs");
    assert_eq!(zoned.duration_seconds, Some(7200));
    assert_eq!(zoned.notes, "2h endurance, low HR on climbs\nZ2");
    assert_eq!(zoned.steps.len(), 1, "an in-grammar intensity is one step");
    assert_eq!(zoned.steps[0].duration_seconds, 7200);
    assert_eq!(zoned.steps[0].target_zone, "Z2");
    assert_eq!(
        zoned.steps[0].label,
        SportType::Ride.display_name(),
        "the cue is the sport, never prose that could carry a duration"
    );
    assert_eq!(
        zoned.external_id,
        CalendarKey::plan_day(user, date("2026-09-07"), 0)
    );

    // "3x8min @ 88-93% FTP" is interval structure the plan does not carry as
    // steps, so the day goes out timed and un-targeted rather than as one
    // wrong 60-minute block at 88-93 %.
    let prose = plan_day_session(
        user,
        &day(
            "2026-09-08",
            "run",
            "Intervals. Keep the recoveries easy",
            Some(60),
            "3x8min @ 88-93% FTP",
        ),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(prose.steps, []);
    assert_eq!(prose.duration_seconds, Some(3600));
    assert_eq!(prose.name, "Intervals", "the title is the first clause");

    // No duration means no step even with a zone, and a rest day is nothing.
    let untimed = plan_day_session(
        user,
        &day("2026-09-09", "run", "Easy jog", None, "Z2"),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(untimed.steps, []);
    assert_eq!(untimed.duration_seconds, None);
    assert!(plan_day_session(user, &rest("2026-09-10"), 0, &FuelingDisclosure::Shown).is_none());
}

#[test]
fn a_structured_day_renders_its_steps_and_sums_its_duration() {
    let user = Uuid::new_v4();
    let workout = "Threshold 3x8. Keep the recoveries easy";
    let mut structured = day("2026-09-08", "vélo", workout, Some(61), "Z4");
    structured.steps = threshold_steps();
    assert_eq!(WorkoutStep::total_seconds(&structured.steps), 3660);

    let session = plan_day_session(user, &structured, 0, &FuelingDisclosure::Shown)
        .expect("a structured day renders");
    assert_eq!(
        session.steps.len(),
        4,
        "the coach's steps, not one derived from the intensity"
    );
    assert_eq!(
        session.steps[0].label, "Warm-up",
        "the coach's cue, not the sport"
    );
    assert_eq!(session.steps[1].repeat, 3);
    assert_eq!(session.steps[1].target_zone, "88-93% FTP");
    assert_eq!(session.steps[2].duration_seconds, 240);
    assert_eq!(
        session.duration_seconds,
        Some(3660),
        "15 + 3×8 + 3×4 + 10 minutes, from the steps"
    );
    assert_eq!(session.notes, format!("{workout}\nZ4"));
    assert_eq!(
        session.name, "Ride 1 h 01 · 3×8 min",
        "a day with a main set and no title of its own is titled by its structure"
    );
    assert_eq!(session.sport, SportType::Ride);

    // Structure is content: the same day pushed as prose has a different
    // hash, so a re-push after the agent adds steps updates the entry —
    // and the prose day still gets its single intensity-derived step.
    let prose = plan_day_session(
        user,
        &day("2026-09-08", "vélo", workout, Some(61), "Z4"),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(prose.steps.len(), 1);
    assert_eq!(prose.steps[0].label, SportType::Ride.display_name());
    assert_ne!(
        prose.payload_hash().unwrap(),
        session.payload_hash().unwrap()
    );
}

#[test]
fn titles_are_bounded_and_fall_back_to_the_sport() {
    let user = Uuid::new_v4();
    let long = "a".repeat(80);
    let session = plan_day_session(
        user,
        &day("2026-09-07", "run", &long, Some(30), ""),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(
        session.name,
        "a".repeat(30),
        "a first word past 30 characters is cut at 30, with no ellipsis"
    );
    let blank = plan_day_session(
        user,
        &day("2026-09-07", "swim", "   ", Some(30), ""),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(blank.name, SportType::Swim.display_name());
}

/// The prose of the day that surfaced carnet#2019: Zwift copied the whole
/// first clause into its title, and Strava showed it after its own prefix.
const ZWIFT_PROSE: &str = "Zwift 1 h en endurance facile avec 5 sprints de 12 s, puis 10 min \
                           de retour au calme";

#[test]
fn a_days_own_title_goes_out_as_written_and_a_blank_one_is_no_title() {
    let user = Uuid::new_v4();
    let mut titled = day("2026-09-08", "vélo", ZWIFT_PROSE, Some(61), "Z4");
    titled.steps = threshold_steps();
    titled.title = Some("Seuil 3×8'".to_owned());
    let session = plan_day_session(user, &titled, 0, &FuelingDisclosure::Shown).unwrap();
    assert_eq!(
        session.name, "Seuil 3×8'",
        "bug: the day's own title is the calendar title, ahead of its structure"
    );
    assert_eq!(
        session.notes,
        format!("{ZWIFT_PROSE}\nZ4"),
        "the detail rides the notes, unchanged"
    );

    titled.title = Some("   ".to_owned());
    let blank = plan_day_session(user, &titled, 0, &FuelingDisclosure::Shown).unwrap();
    assert_eq!(
        blank.name, "Ride 1 h 01 · 3×8 min",
        "bug: a blank title is read as no title, and the structure titles the day"
    );

    let mut prose = day("2026-09-09", "vélo", ZWIFT_PROSE, Some(60), "Z2");
    prose.title = Some("  Endurance 1h + sprints ".to_owned());
    let trimmed = plan_day_session(user, &prose, 0, &FuelingDisclosure::Shown).unwrap();
    assert_eq!(
        trimmed.name, "Endurance 1h + sprints",
        "bug: the day's own title is not trimmed"
    );
}

#[test]
fn an_untitled_day_without_a_main_set_takes_its_first_clause_cut_between_words() {
    let user = Uuid::new_v4();
    // A zoned day goes out as one timed step, which is no main set.
    let zoned = plan_day_session(
        user,
        &day("2026-09-07", "vélo", ZWIFT_PROSE, Some(60), "Z2"),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(
        zoned.steps.len(),
        1,
        "premise: a zoned day goes out as one timed step"
    );
    assert_eq!(
        zoned.name, "Zwift 1 h en endurance facile",
        "bug: the first clause is cut to 30 characters between words, with no ellipsis"
    );
    assert!(
        zoned.name.chars().count() <= 30,
        "bug: a derived title runs past 30 characters"
    );

    // Steps without a repeated step are no main set either: the structure
    // would name only the sport and length.
    let steady_steps = vec![WorkoutStep {
        label: "Steady".to_owned(),
        duration_seconds: 3600,
        distance_meters: None,
        target_zone: "Z2".to_owned(),
        repeat: 1,
        repeat_group: None,
        note: None,
    }];
    let mut steady = day(
        "2026-09-08",
        "run",
        "Footing souple en aisance respiratoire. Garde le cardio bas",
        None,
        "Z2",
    );
    steady.steps = steady_steps;
    let session = plan_day_session(user, &steady, 0, &FuelingDisclosure::Shown).unwrap();
    assert_eq!(
        session.name, "Footing souple en aisance",
        "bug: steps with no repeat titled the day instead of its first clause"
    );
}

#[test]
fn a_week_note_keeps_its_sixty_character_title() {
    let user = Uuid::new_v4();
    let focus =
        "Bloc de seuil : trois séances clés, volume stable et récupération active le dimanche";
    let monday = date("2026-09-07");
    let note = week_note_session(user, &week("w", "2026-09-07", focus, Vec::new()), monday)
        .expect("a week with a focus pins a note");
    assert_eq!(
        note.name.chars().count(),
        60,
        "bug: a week note's title is not held to 60 characters"
    );
    assert!(
        note.name.ends_with('…'),
        "a week note marks its cut: {}",
        note.name
    );
    assert!(
        focus.starts_with(note.name.trim_end_matches('…')),
        "bug: a week note's title is not the start of its focus: {}",
        note.name
    );
}

#[test]
fn desired_entries_skip_the_past_and_rest_and_key_double_days_by_ordinal() {
    let user = Uuid::new_v4();
    let from = date("2026-09-09");
    let weeks = vec![
        week(
            "w1",
            "2026-09-07",
            "Volume back up",
            vec![
                day("2026-09-07", "ride", "Endurance", Some(60), "Z2"),
                day("2026-09-08", "run", "Easy", Some(40), "Z1"),
                rest("2026-09-09"),
                day("2026-09-10", "swim", "Technique", Some(45), ""),
                day("2026-09-10", "ride", "Brick after the swim", Some(60), "Z2"),
                day("2026-09-11", "ride", "Openers", Some(30), "tempo"),
            ],
        ),
        week(
            "w2",
            "2026-09-14",
            "Sharpen",
            vec![
                day("2026-09-14", "ride", "Threshold", Some(75), "threshold"),
                rest("2026-09-15"),
            ],
        ),
        week(
            "w3",
            "2026-09-21",
            "   ",
            vec![day("2026-09-21", "run", "Long", Some(90), "Z2")],
        ),
    ];
    let entries = desired_entries(user, &weeks, from, &FuelingDisclosure::Shown);
    let keys: Vec<&str> = entries
        .iter()
        .map(|e| e.session.external_id.as_str())
        .collect();
    assert_eq!(
        keys,
        [
            // w1 started before `from`, so no week note; its two past days and
            // the rest day are gone; the brick day yields ordinals 0 and 1.
            CalendarKey::plan_day(user, date("2026-09-10"), 0),
            CalendarKey::plan_day(user, date("2026-09-10"), 1),
            CalendarKey::plan_day(user, date("2026-09-11"), 0),
            // w2 starts on or after `from`, so its focus becomes a week note.
            CalendarKey::plan_week_note(user, date("2026-09-14")),
            CalendarKey::plan_day(user, date("2026-09-14"), 0),
            // w3 has a blank focus: no note.
            CalendarKey::plan_day(user, date("2026-09-21"), 0),
        ]
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
    );
    let note = &entries[3];
    assert_eq!(note.source, CalendarEventSource::PlanWeekNote);
    assert_eq!(note.session.kind, PlannedSessionKind::WeekNote);
    assert_eq!(note.session.name, "Sharpen");
    assert_eq!(note.plan_week_id, "w2");
    assert!(entries
        .iter()
        .filter(|e| e.source == CalendarEventSource::PlanDay)
        .all(|e| e.session.date >= from));
}

/// A season laid by `author`, with nothing else in it the ledger reads.
fn season_laid_by(author: Option<&str>) -> TrainingPlan {
    TrainingPlan {
        id: "p".to_owned(),
        tenant_id: "t".to_owned(),
        user_id: "u".to_owned(),
        author_agent_id: author.map(str::to_owned),
        goal_fact_id: None,
        goal_race: Some(GoalRace {
            name: "Fall race".to_owned(),
            date: "2026-11-01".to_owned(),
            discipline: "run".to_owned(),
            priority: RacePriority::A,
        }),
        races: Vec::new(),
        strategy: "base, then sharpen".to_owned(),
        flavour: None,
        season_start: None,
        season_end: None,
        phases: Vec::new(),
        status: PlanStatus::Active,
        supersedes_id: None,
        source_conversation_id: None,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
        transport_policy: TransportPolicy::AnyTransport,
    }
}

#[test]
fn a_two_author_season_names_each_weeks_author_on_its_ledger_rows() {
    let user = Uuid::new_v4();
    let from = date("2026-09-14");
    let mut by_taper = week(
        "w1",
        "2026-09-14",
        "Taper opener",
        vec![day("2026-09-15", "run", "Openers", Some(40), "tempo")],
    );
    by_taper.author_agent_id = Some("taper-builder-agent".to_owned());
    let by_nobody = week(
        "w2",
        "2026-09-21",
        "",
        vec![day("2026-09-22", "run", "Easy", Some(30), "Z1")],
    );
    let weeks = vec![by_taper, by_nobody];
    let entries = desired_entries(user, &weeks, from, &FuelingDisclosure::Shown);
    let season = season_laid_by(Some("endurance-agent"));

    let authors: Vec<(&str, Option<&str>)> = entries
        .iter()
        .map(|e| (e.plan_week_id.as_str(), entry_author(&season, &weeks, e)))
        .collect();
    assert_eq!(
        authors,
        [
            // The week note and the day of the taper's week name the taper.
            ("w1", Some("taper-builder-agent")),
            ("w1", Some("taper-builder-agent")),
            // A week no agent wrote falls back to the agent that laid the season.
            ("w2", Some("endurance-agent")),
        ]
    );

    // A season no agent laid leaves such a row naming nobody.
    let agnostic = season_laid_by(None);
    assert_eq!(entry_author(&agnostic, &weeks, &entries[2]), None);
    assert_eq!(
        entry_author(&agnostic, &weeks, &entries[0]),
        Some("taper-builder-agent")
    );
}

#[test]
fn the_ledger_diff_counts_creates_updates_unchanged_and_removals() {
    let user = Uuid::new_v4();
    let from = date("2026-09-07");
    let first = desired_entries(
        user,
        &[week(
            "w1",
            "2026-09-07",
            "",
            vec![
                day("2026-09-07", "ride", "Endurance", Some(60), "Z2"),
                day("2026-09-08", "run", "Easy", Some(40), "Z1"),
                day("2026-09-09", "swim", "Technique", Some(45), ""),
            ],
        )],
        from,
        &FuelingDisclosure::Shown,
    );
    assert_eq!(first.len(), 3);
    let ledger: Vec<PrescribedWorkout> = first.iter().map(|e| live_row(user, e)).collect();

    // Nothing changed: everything is unchanged.
    let same = diff_against_ledger(&first, &ledger).unwrap().preview();
    assert_eq!(
        (same.create, same.update, same.unchanged, same.remove),
        (0, 0, 3, 0)
    );
    assert!(!same.is_stale());

    // The week re-saved: Monday longer, Tuesday now rest, Thursday added.
    let adjusted = desired_entries(
        user,
        &[week(
            "w1b",
            "2026-09-07",
            "",
            vec![
                day("2026-09-07", "ride", "Endurance", Some(90), "Z2"),
                rest("2026-09-08"),
                day("2026-09-09", "swim", "Technique", Some(45), ""),
                day("2026-09-10", "run", "Strides", Some(30), "Z3"),
            ],
        )],
        from,
        &FuelingDisclosure::Shown,
    );
    let diff = diff_against_ledger(&adjusted, &ledger).unwrap();
    let changed = diff.preview();
    assert_eq!(
        (
            changed.create,
            changed.update,
            changed.unchanged,
            changed.remove
        ),
        (1, 1, 1, 1)
    );
    assert!(changed.is_stale());
    // The counts fold from one entry per key, each with what Dravr last wrote
    // and what the plan wants now (carnet#1841).
    let pending: Vec<(String, KeyChange, bool, bool)> = diff
        .pending()
        .map(|key| {
            (
                key.date.to_string(),
                key.change,
                key.before.is_some(),
                key.after.is_some(),
            )
        })
        .collect();
    assert_eq!(
        pending,
        [
            ("2026-09-07".to_owned(), KeyChange::Update, true, true),
            ("2026-09-10".to_owned(), KeyChange::Create, false, true),
            ("2026-09-08".to_owned(), KeyChange::Withdraw, true, false),
        ],
        "bug: each pending key names its date, its change, and its before and after"
    );
    let withdrawn = diff
        .pending()
        .find(|key| key.change == KeyChange::Withdraw)
        .unwrap();
    assert_eq!(
        withdrawn.before.as_ref().map(|entry| entry.name.as_str()),
        Some("Easy"),
        "bug: a withdrawal's before is the entry Dravr wrote, from the ledger's payload"
    );
    assert_eq!(
        withdrawn.kind,
        PlannedSessionKind::Workout,
        "bug: a withdrawal's kind is read from the entry Dravr wrote"
    );

    // Rows that are not plan rows never count: a single prescription on the
    // calendar is neither wanted nor unwanted by the plan.
    let mut prescription = live_row(user, &first[0]);
    prescription.source = CalendarEventSource::Prescription;
    prescription.external_id = Some(CalendarKey::prescription(prescription.id));
    let with_rx = diff_against_ledger(&first, &[prescription])
        .unwrap()
        .preview();
    assert_eq!((with_rx.create, with_rx.remove), (3, 0));
}

/// A percent band as the grammar parses it.
const fn band(low: u16, high: u16, threshold: Option<ThresholdBasis>) -> RelativeIntensity {
    RelativeIntensity::Percent {
        low,
        high,
        threshold,
    }
}

#[test]
fn the_intensity_grammar_is_closed() {
    use RelativeIntensity::{HeartRateZone, SweetSpot, Zone};
    let parsed = |s: &str| RelativeIntensity::parse(s);
    assert_eq!(parsed("Z2"), Some(Zone(2)));
    assert_eq!(parsed(" zone 4 "), Some(Zone(4)));
    assert_eq!(parsed("Z2 HR"), Some(HeartRateZone(2)));
    assert_eq!(parsed("Tempo"), Some(Zone(3)));
    assert_eq!(parsed("Threshold"), Some(Zone(4)));
    assert_eq!(parsed("VO2max"), Some(Zone(5)));
    assert_eq!(parsed("sweet spot"), Some(SweetSpot));
    assert_eq!(parsed("75%"), Some(band(75, 75, None)));
    assert_eq!(
        parsed("88-93% FTP"),
        Some(band(88, 93, Some(ThresholdBasis::Ftp)))
    );
    // A pace-family label names what the sport already decides, and an en
    // dash between a band's bounds is the hyphen a keyboard offered.
    assert_eq!(parsed("Z2 pace"), Some(Zone(2)));
    assert_eq!(parsed("zone 3 Pace"), Some(Zone(3)));
    assert_eq!(
        parsed("88\u{2013}93% FTP"),
        Some(band(88, 93, Some(ThresholdBasis::Ftp)))
    );
    // Outside the grammar: structure, inverted bands, absolute watts, prose.
    assert_eq!(parsed("3x8min @ 88-93% FTP"), None);
    assert_eq!(parsed("93-88%"), None);
    assert_eq!(parsed("250w"), None);
    assert_eq!(parsed("Z9"), None);
    assert_eq!(parsed("comfortably hard"), None);
    assert_eq!(parsed(""), None);
}

#[test]
fn a_band_keeps_the_threshold_it_names_and_rpe_is_a_band_of_its_own() {
    let parsed = |s: &str| RelativeIntensity::parse(s);
    // A bare band is of the sport's own family; a named threshold is kept, so
    // a calendar can state it whatever the sport.
    assert_eq!(
        parsed("95-100% threshold HR"),
        Some(band(95, 100, Some(ThresholdBasis::HeartRate)))
    );
    assert_eq!(
        parsed("90-95% LTHR"),
        Some(band(90, 95, Some(ThresholdBasis::HeartRate)))
    );
    assert_eq!(
        parsed("90-95% threshold pace"),
        Some(band(90, 95, Some(ThresholdBasis::Pace)))
    );
    assert_eq!(
        parsed("RPE 7"),
        Some(RelativeIntensity::Rpe(RpeRange { min: 7, max: 7 }))
    );
    assert_eq!(
        parsed("rpe 6-7"),
        Some(RelativeIntensity::Rpe(RpeRange { min: 6, max: 7 }))
    );
    // A heart-rate percent that does not say of which threshold, and an RPE
    // past the 1-10 scale, stay prose.
    assert_eq!(parsed("75% HR"), None);
    assert_eq!(parsed("RPE 11"), None);
}

#[test]
fn the_canonical_label_reads_back_to_the_value_that_wrote_it() {
    for label in ["Z2", "Z2 HR", "sweet spot", "75%", "88-93% FTP", "RPE 6-7"] {
        let value = RelativeIntensity::parse(label).unwrap();
        assert_eq!(value.to_string(), label);
        assert_eq!(RelativeIntensity::parse(&value.to_string()), Some(value));
    }
}

#[test]
fn calendar_keys_name_the_slot_not_the_row() {
    let user = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
    let rx = Uuid::parse_str("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap();
    assert_eq!(
        CalendarKey::plan_day(user, date("2026-09-07"), 1),
        "dravr:plan:11111111-2222-3333-4444-555555555555:2026-09-07:1"
    );
    assert_eq!(
        CalendarKey::plan_week_note(user, date("2026-09-07")),
        "dravr:plan:11111111-2222-3333-4444-555555555555:week:2026-09-07"
    );
    assert_eq!(
        CalendarKey::prescription(rx),
        "dravr:rx:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
    );
    assert!(CalendarKey::plan_day(user, date("2026-09-07"), 0)
        .starts_with(&CalendarKey::plan_prefix(user)));
    assert!(!CalendarKey::prescription(rx).starts_with(&CalendarKey::plan_prefix(user)));
}

#[test]
fn the_payload_hash_moves_with_the_content_and_only_the_content() {
    let user = Uuid::new_v4();
    let a = plan_day_session(
        user,
        &day("2026-09-07", "ride", "Endurance", Some(60), "Z2"),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    let b = plan_day_session(
        user,
        &day("2026-09-07", "ride", "Endurance", Some(60), "Z2"),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    let c = plan_day_session(
        user,
        &day("2026-09-07", "ride", "Endurance", Some(90), "Z2"),
        0,
        &FuelingDisclosure::Shown,
    )
    .unwrap();
    assert_eq!(a.payload_hash().unwrap(), b.payload_hash().unwrap());
    assert_ne!(a.payload_hash().unwrap(), c.payload_hash().unwrap());
    drop::<PlannedSession>(a);
}
