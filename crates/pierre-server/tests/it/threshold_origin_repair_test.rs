// ABOUTME: Pins the one-time repair giving a profile row saved before carnet#2155 its mirrored thresholds' origins
// ABOUTME: A coach's or an app's still-mirrored threshold gets its entry once; the athlete's own and a changed value stay

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Before carnet#2155 a coach's or an app's per-sport anchor was mirrored
//! onto the profile row with no provenance, which reads as the athlete's
//! own. The pass gives each such row the entry the mirror writes today, once.

use std::sync::Arc;

use dravr_tronc::dates::CivilDate;
use pierre_core::models::periodization::{AnchorConfidence, AnchorValue, SportFamily};
use pierre_core::models::{
    MeasurementKind, MetricProvenance, SportAnchor, SportAnchorName, SportType,
    UserPhysiologicalProfile, COACH_STATED_ORIGIN,
};
use pierre_mcp_server::services::threshold_origin_repair::{
    run_threshold_origin_repair_pass, ThresholdOriginRepairReport, ARMED, DONE, DONE_SETTING_KEY,
};
use pierre_mcp_server::tools::runtime_adapter::into_runtime;
use uuid::Uuid;

use crate::common;

fn day(year: i32, month: u32, date: u32) -> CivilDate {
    CivilDate::from_ymd(year, month, date).expect("fixture date")
}

/// A ride anchor as `origin` set it, of `kind`, on 20 November.
fn ride_anchor(
    anchor: SportAnchorName,
    value: f32,
    origin: &str,
    kind: MeasurementKind,
) -> SportAnchor {
    SportAnchor {
        sport: SportFamily::Ride,
        anchor,
        kind,
        value: AnchorValue {
            value,
            low: None,
            high: None,
            origin: Some(origin.to_owned()),
            as_of: Some(day(2026, 11, 20)),
            method: None,
            confidence: AnchorConfidence::Low,
        },
    }
}

#[tokio::test]
async fn a_coachs_still_mirrored_threshold_gets_its_origin_once_and_nothing_else_moves() {
    let resources = common::create_test_server_resources().await.unwrap();
    let email = format!("origin-repair-{}@example.com", Uuid::new_v4());
    let (user_id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "starter")
            .await
            .unwrap();
    let profiles = &resources.common.repos.user_physiological_profile;
    // Saved before carnet#2155: the coach's FTP and threshold HR mirrored
    // with no entry, a max HR the athlete changed since the coach set one,
    // and an app's estimated threshold pace nobody mirrored.
    let mut saved = UserPhysiologicalProfile::new(user_id, SportType::Ride);
    saved.ftp_watts = Some(262);
    saved.threshold_hr = Some(168);
    saved.max_hr = Some(195);
    saved.threshold_stated_on.ftp_watts = Some(day(2026, 11, 20));
    profiles
        .upsert_user_physiological_profile(tenant, user_id, &saved)
        .await
        .unwrap();
    for anchor in [
        ride_anchor(
            SportAnchorName::Ftp,
            262.0,
            COACH_STATED_ORIGIN,
            MeasurementKind::Estimated,
        ),
        ride_anchor(
            SportAnchorName::ThresholdHeartRate,
            168.0,
            COACH_STATED_ORIGIN,
            MeasurementKind::Measured,
        ),
        ride_anchor(
            SportAnchorName::MaxHeartRate,
            190.0,
            COACH_STATED_ORIGIN,
            MeasurementKind::Estimated,
        ),
    ] {
        profiles
            .upsert_sport_anchor(tenant, user_id, &anchor)
            .await
            .unwrap();
    }
    let database = Arc::clone(&resources.agent.database);
    let runtime = into_runtime(&resources);
    let setting = || async {
        database
            .get_system_setting(DONE_SETTING_KEY)
            .await
            .unwrap()
            .map(|setting| setting.value)
    };

    // The first pass only arms the repair: a rollout's old revision may
    // still be serving.
    let armed = run_threshold_origin_repair_pass(&database, &runtime)
        .await
        .unwrap();
    assert_eq!(
        armed,
        ThresholdOriginRepairReport {
            armed: true,
            ..ThresholdOriginRepairReport::default()
        },
        "bug: the first pass repaired rows while an old revision may still serve"
    );
    assert_eq!(setting().await.as_deref(), Some(ARMED));
    assert!(
        profiles
            .get_user_physiological_profile(tenant, user_id)
            .await
            .unwrap()
            .expect("the saved row")
            .threshold_provenance
            .is_empty(),
        "bug: arming the repair wrote a row"
    );

    let report = run_threshold_origin_repair_pass(&database, &runtime)
        .await
        .unwrap();

    assert_eq!(
        report,
        ThresholdOriginRepairReport {
            repaired: 1,
            unchanged: 0,
            failed: 0,
            armed: false,
            recorded: true,
        },
        "bug: the one row owing origins was not the only one written"
    );
    let row = profiles
        .get_user_physiological_profile(tenant, user_id)
        .await
        .unwrap()
        .expect("the repaired row");
    let coach = |kind| {
        Some(MetricProvenance {
            kind,
            origin: Some(COACH_STATED_ORIGIN.to_owned()),
            as_of: Some(day(2026, 11, 20)),
        })
    };
    assert_eq!(
        row.threshold_provenance.ftp_watts,
        coach(MeasurementKind::Estimated),
        "bug: the coach's FTP still reads as the athlete's own"
    );
    assert_eq!(
        row.threshold_stated_on.ftp_watts, None,
        "bug: the coach's FTP keeps a day the athlete stated it"
    );
    assert_eq!(
        row.threshold_provenance.threshold_hr,
        coach(MeasurementKind::Measured),
        "bug: the coach's threshold HR still reads as the athlete's own"
    );
    assert_eq!(
        (row.max_hr, row.threshold_provenance.max_hr.as_ref()),
        (Some(195), None),
        "bug: the max HR the athlete changed since the coach's was given to the coach"
    );
    assert_eq!(
        (row.ftp_watts, row.threshold_hr),
        (Some(262), Some(168)),
        "bug: the repair moved a threshold's value"
    );
    assert_eq!(
        setting().await.as_deref(),
        Some(DONE),
        "bug: a pass that repaired everyone did not record it"
    );

    let again = run_threshold_origin_repair_pass(&database, &runtime)
        .await
        .unwrap();
    assert_eq!(
        again,
        ThresholdOriginRepairReport::default(),
        "bug: the recorded repair ran again"
    );
}
