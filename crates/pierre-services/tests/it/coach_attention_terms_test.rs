// ABOUTME: An athlete held for the Terms they owe raises no attention reason, whatever their signals say
// ABOUTME: The same signals on a sharer raise reasons, so the hold is what silences them (carnet#1081, phase C1)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(missing_docs, clippy::unwrap_used)]

use std::collections::BTreeMap;

use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_config::coach_home::CoachHomeConfig;
use pierre_core::models::groups::FormMorning;
use pierre_core::models::FormBand;
use pierre_services::coach_attention::{attention_reasons, AttentionInputs, TrainingSignals};
use pierre_services::coach_roster::{RosterAthleteStatus, RosterGroupRef, RosterJoin};

const THRESHOLDS: CoachHomeConfig = CoachHomeConfig {
    days_without_activity: 5,
    fatigue_streak_mornings: 2,
    new_member_days: 14,
    missed_planned_days: 2,
    missed_lookback_days: 14,
    baseline_min_break_days: 3,
};

fn at(s: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(s).unwrap()
}

fn date(s: &str) -> CivilDate {
    CivilDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

/// Signals that ask for the coach today: a dead source, nothing for eight
/// days, and two mornings of deep fatigue.
fn worrying<'a>(
    sources: &'a BTreeMap<String, Timestamp>,
    dead: &'a [String],
    refused: &'a BTreeMap<String, Timestamp>,
    mornings: &'a [FormMorning],
) -> TrainingSignals<'a> {
    TrainingSignals {
        computed_at: at("2026-10-30T06:30:00Z"),
        form: Some((FormBand::DeepFatigue, date("2026-10-30"))),
        days_since_last_activity: Some(8),
        last_activity_per_source: sources,
        needs_reconnect: dead,
        refused_since: refused,
        stale: false,
        deep_fatigue_mornings: mornings,
        last_session: Some(("Ride", 11_100)),
    }
}

#[test]
fn an_athlete_held_for_the_terms_raises_no_attention_reason() {
    let join = RosterJoin {
        at: at("2026-01-01T00:00:00Z"),
        group: RosterGroupRef {
            id: "g".to_owned(),
            name: "Squad".to_owned(),
        },
    };
    let zone = Zone::utc();
    let sources = BTreeMap::from([("garmin".to_owned(), at("2026-10-22T07:00:00Z"))]);
    let dead = ["garmin".to_owned()];
    let refused = BTreeMap::new();
    let mornings = [
        FormMorning {
            days_ago: 0,
            form_pct: -40.0,
        },
        FormMorning {
            days_ago: 1,
            form_pct: -38.0,
        },
    ];
    let inputs = |status| AttentionInputs {
        status,
        sharing_stopped_at: None,
        joined: &join,
        now: at("2026-10-30T12:00:00Z"),
        today: date("2026-10-30"),
        zone: &zone,
        training: Some(worrying(&sources, &dead, &refused, &mornings)),
        plan_read: true,
        plan: None,
        draft: None,
        replies: &[],
        missed_sessions: None,
        breaks: None,
    };

    let shared = attention_reasons(&inputs(RosterAthleteStatus::Shared), &THRESHOLDS);
    assert!(
        !shared.is_empty(),
        "bug: the premise failed: these signals raise no reason for a sharer"
    );
    let held = attention_reasons(&inputs(RosterAthleteStatus::TermsPending), &THRESHOLDS);
    assert!(
        held.is_empty(),
        "bug: an athlete held for the Terms raised reasons from data the coach may not read: {held:#?}"
    );
}
