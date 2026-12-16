// ABOUTME: Critical power, W′, critical speed and D′ land on the profile only with whether they were measured
// ABOUTME: Pins the provenance round-trip, the full-row upsert keeping them, and every refusal set_physiology owes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#714. Vekta, intervals.icu and WKO all model a critical power from
//! training data; a lab or a 3-minute all-out test measures one. The profile
//! keeps that difference, because "your CP is 312 W" and "Vekta estimates your
//! CP at 312 W" are different claims and only the second is true of a model
//! output.
//!
//! The upsert writes every column from `EXCLUDED.*`, so a column missing from
//! any of the INSERT list, the VALUES, the SET list or the SELECT is nulled by
//! the next unrelated save. `an_ftp_save_keeps_the_stored_critical_power` is
//! the guard on that.

use anyhow::Result;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::models::{MeasurementKind, TenantId, UserPhysiologicalProfile};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalToolExecutor};
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

use crate::common;
use dravr_tronc::dates::Elapsed;

async fn create_executor() -> Result<Arc<UniversalToolExecutor>> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    Ok(Arc::new(
        UniversalToolExecutor::new(resources).with_scopes(OAuthScope::self_grant()),
    ))
}

async fn create_test_user(executor: &UniversalToolExecutor) -> Result<(Uuid, String)> {
    let email = format!("critical_power_{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(executor.resources.database(), &email).await?;
    let tenant = executor
        .resources
        .repos()
        .tenants
        .get_all()
        .await?
        .into_iter()
        .find(|t| t.owner_user_id == user_id)
        .ok_or_else(|| anyhow::anyhow!("user should have a tenant"))?;
    Ok((user_id, tenant.id.to_string()))
}

fn make_request(params: Value, user_id: Uuid, tenant_id: &str) -> UniversalRequest {
    UniversalRequest {
        tool_name: "set_physiology".to_owned(),
        parameters: params,
        user_id: user_id.to_string(),
        protocol: "test".to_owned(),
        tenant_id: Some(tenant_id.to_owned()),
    }
}

async fn set_physiology(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant_id: &str,
    params: Value,
) -> Result<Value> {
    let response = executor
        .execute_tool(make_request(params, user_id, tenant_id))
        .await?;
    assert!(response.success, "set_physiology: {:?}", response.error);
    Ok(response.result.expect("set_physiology returns a payload"))
}

async fn rejection(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant_id: &str,
    params: Value,
) -> Result<String> {
    match executor
        .execute_tool(make_request(params, user_id, tenant_id))
        .await
    {
        Err(e) => Ok(e.to_string()),
        Ok(response) => {
            assert!(
                !response.success,
                "set_physiology should have refused, got {:?}",
                response.result
            );
            Ok(response.error.unwrap_or_default())
        }
    }
}

async fn stored_profile(
    executor: &UniversalToolExecutor,
    tenant_id: &str,
    user_id: Uuid,
) -> Result<Option<UserPhysiologicalProfile>> {
    Ok(executor
        .resources
        .repos()
        .user_physiological_profile
        .get_user_physiological_profile(TenantId::parse_str(tenant_id)?, user_id)
        .await?)
}

#[tokio::test]
async fn an_estimated_critical_power_round_trips_with_its_source() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let result = set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_power_watts": 312,
            "w_prime_joules": 21500,
            "measurement_kind": "estimated",
            "measurement_source": "vekta",
            "measured_on": "2026-10-01"
        }),
    )
    .await?;

    assert_eq!(
        result["profile"]["critical_power_watts"],
        json!({"value": 312, "kind": "estimated", "origin": "vekta", "as_of": "2026-10-01"}),
        "the reply carries the kind beside the value, so the agent can frame it"
    );
    assert_eq!(result["profile"]["w_prime_joules"]["value"], json!(21500));

    let stored = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .expect("a profile exists");
    let cp = stored.critical_power_watts.expect("the row holds CP");
    assert_eq!(cp.value, 312);
    assert_eq!(cp.provenance.kind, MeasurementKind::Estimated);
    assert_eq!(cp.provenance.origin.as_deref(), Some("vekta"));
    assert_eq!(cp.provenance.as_of, CivilDate::from_ymd(2026, 10, 1).ok());
    let w_prime = stored.w_prime_joules.expect("the row holds W′");
    assert_eq!(w_prime.value, 21500);
    assert_eq!(w_prime.provenance.kind, MeasurementKind::Estimated);
    assert!(stored.critical_speed_mps.is_none());
    assert!(stored.d_prime_meters.is_none());
    Ok(())
}

#[tokio::test]
async fn a_measured_critical_speed_round_trips() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_speed_mps": 4.17,
            "d_prime_meters": 616.0,
            "measurement_kind": "Measured",
            "measurement_source": "track test 3600/2400/1200 m"
        }),
    )
    .await?;

    let stored = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .expect("a profile exists");
    let cs = stored.critical_speed_mps.expect("the row holds CS");
    assert!((cs.value - 4.17).abs() < 1e-9);
    assert_eq!(cs.provenance.kind, MeasurementKind::Measured);
    assert_eq!(
        cs.provenance.as_of, None,
        "no date was given, none is invented"
    );
    let d_prime = stored.d_prime_meters.expect("the row holds D′");
    assert!((d_prime.value - 616.0).abs() < 1e-9);
    Ok(())
}

/// The full-row upsert trap: a save that never mentions CP must keep it,
/// provenance and all.
#[tokio::test]
async fn an_ftp_save_keeps_the_stored_critical_power() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_power_watts": 290,
            "w_prime_joules": 18000,
            "critical_speed_mps": 4.5,
            "d_prime_meters": 250.0,
            "measurement_kind": "measured",
            "measurement_source": "lab",
            "measured_on": "2026-09-20"
        }),
    )
    .await?;
    set_physiology(&executor, user_id, &tenant_id, json!({"ftp_watts": 280})).await?;

    let stored = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .expect("a profile exists");
    assert_eq!(stored.ftp_watts, Some(280));
    let cp = stored
        .critical_power_watts
        .expect("CP survives a save that did not mention it");
    assert_eq!(cp.value, 290);
    assert_eq!(cp.provenance.kind, MeasurementKind::Measured);
    assert_eq!(cp.provenance.origin.as_deref(), Some("lab"));
    assert_eq!(cp.provenance.as_of, CivilDate::from_ymd(2026, 9, 20).ok());
    assert_eq!(stored.w_prime_joules.map(|v| v.value), Some(18000));
    assert!(stored.critical_speed_mps.is_some());
    assert!(stored.d_prime_meters.is_some());
    Ok(())
}

/// A new value replaces the old one together with its provenance: a lab CP
/// after a modelled one is a measurement, and the old source does not linger.
#[tokio::test]
async fn a_new_value_replaces_its_provenance_too() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_power_watts": 300,
            "measurement_kind": "estimated",
            "measurement_source": "intervals.icu",
            "measured_on": "2026-09-01"
        }),
    )
    .await?;
    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 305, "measurement_kind": "measured"}),
    )
    .await?;

    let cp = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .and_then(|p| p.critical_power_watts)
        .expect("CP is stored");
    assert_eq!(cp.value, 305);
    assert_eq!(cp.provenance.kind, MeasurementKind::Measured);
    assert_eq!(cp.provenance.origin, None);
    assert_eq!(cp.provenance.as_of, None);
    Ok(())
}

#[tokio::test]
async fn a_critical_power_without_its_kind_is_refused_and_nothing_is_written() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 300, "measurement_source": "vekta"}),
    )
    .await?;
    assert!(error.contains("measurement_kind"), "{error}");
    assert!(
        stored_profile(&executor, &tenant_id, user_id)
            .await?
            .is_none(),
        "a refused call writes no row"
    );

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_speed_mps": 4.2, "measurement_source": "intervals.icu"}),
    )
    .await?;
    assert!(error.contains("measurement_kind"), "{error}");
    Ok(())
}

/// A critical power, critical speed, W′ or D′ the athlete gives with no kind
/// is their own number, as an FTP is; a kind named is kept as given
/// (carnet#2119).
#[tokio::test]
async fn a_value_the_athlete_gives_with_no_kind_is_stated_and_a_named_kind_is_kept() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_power_watts": 250, "w_prime_joules": 20000,
            "critical_speed_mps": 4.2, "d_prime_meters": 150.0
        }),
    )
    .await?;
    let profile = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .expect("saved");
    let kinds = [
        profile.critical_power_watts.map(|v| v.provenance.kind),
        profile.w_prime_joules.map(|v| v.provenance.kind),
        profile.critical_speed_mps.map(|v| v.provenance.kind),
        profile.d_prime_meters.map(|v| v.provenance.kind),
    ];
    assert_eq!(
        kinds,
        [Some(MeasurementKind::Stated); 4],
        "bug: a value the athlete gave with no kind is not stored as their own"
    );

    for (kind, expected) in [
        ("stated", MeasurementKind::Stated),
        ("Estimated", MeasurementKind::Estimated),
        ("measured", MeasurementKind::Measured),
    ] {
        set_physiology(
            &executor,
            user_id,
            &tenant_id,
            json!({"critical_power_watts": 260, "measurement_kind": kind}),
        )
        .await?;
        let cp = stored_profile(&executor, &tenant_id, user_id)
            .await?
            .and_then(|p| p.critical_power_watts)
            .expect("CP is stored");
        assert_eq!(
            cp.provenance.kind, expected,
            "bug: kind {kind} was rewritten"
        );
    }

    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_speed_mps": 4.4, "measurement_source": "athlete-reported",
            "measured_on": "2026-12-01"
        }),
    )
    .await?;
    let cs = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .and_then(|p| p.critical_speed_mps)
        .expect("CS is stored");
    assert_eq!(
        (cs.provenance.kind, cs.provenance.origin.as_deref()),
        (MeasurementKind::Stated, Some("athlete-reported")),
        "bug: the athlete's own origin and a day, with no kind, did not read as theirs"
    );
    Ok(())
}

/// `stated` is the athlete's own number: another source cannot state it, and
/// a value from one names its kind.
#[tokio::test]
async fn a_value_another_source_produced_is_never_stated() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 300, "measurement_kind": "stated", "measurement_source": "vekta"}),
    )
    .await?;
    assert!(error.contains("athlete's own number"), "{error}");
    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 300, "measurement_source": "vekta"}),
    )
    .await?;
    assert!(error.contains("measurement_kind is required"), "{error}");
    assert!(
        stored_profile(&executor, &tenant_id, user_id)
            .await?
            .is_none(),
        "a refused call writes no row"
    );
    Ok(())
}

/// A call naming no kind does not take the test of a measured value with it.
#[tokio::test]
async fn no_kind_does_not_replace_a_measured_value() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({
            "critical_power_watts": 300, "w_prime_joules": 20000, "critical_speed_mps": 4.2,
            "d_prime_meters": 150.0, "measurement_kind": "measured", "measurement_source": "lab"
        }),
    )
    .await?;

    for field in [
        json!({"critical_power_watts": 310}),
        json!({"w_prime_joules": 21000}),
        json!({"critical_speed_mps": 4.3}),
        json!({"d_prime_meters": 160.0}),
    ] {
        let error = rejection(&executor, user_id, &tenant_id, field).await?;
        assert!(
            error.contains("measurement_kind is required, since the"),
            "bug: a measured value gave way to a call naming no kind: {error}"
        );
    }
    let profile = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .expect("saved");
    assert_eq!(
        profile
            .critical_power_watts
            .map(|v| (v.value, v.provenance.kind)),
        Some((300, MeasurementKind::Measured)),
        "bug: a refused call changed the measured critical power"
    );

    for kind in ["stated", "measured"] {
        set_physiology(
            &executor,
            user_id,
            &tenant_id,
            json!({"critical_power_watts": 310, "measurement_kind": kind}),
        )
        .await?;
    }
    // Once the athlete replaced the test by name, their number is theirs to change.
    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 310, "measurement_kind": "stated"}),
    )
    .await?;
    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 315}),
    )
    .await?;
    let cp = stored_profile(&executor, &tenant_id, user_id)
        .await?
        .and_then(|p| p.critical_power_watts)
        .expect("CP is stored");
    assert_eq!(
        (cp.value, cp.provenance.kind),
        (315, MeasurementKind::Stated),
        "bug: a stated critical power does not take a new number naming no kind"
    );
    Ok(())
}

/// A test saved as a per-sport anchor is held against the plain field that
/// mirrors it, and stays stored with its method when the call is refused.
#[tokio::test]
async fn a_plain_field_naming_no_kind_does_not_replace_a_measured_per_sport_twin() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({ "sport_anchors": [
            { "sport": "ride", "anchor": "critical_power", "value": 300, "kind": "measured",
              "method": "3-min all-out", "confidence": "high" }
        ]}),
    )
    .await?;

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 310}),
    )
    .await?;
    assert!(
        error.contains("measurement_kind is required, since the critical_power_watts"),
        "bug: a measured per-sport twin gave way to a plain field naming no kind: {error}"
    );
    // The swim has its own critical speed, which no plain field mirrors: the
    // refused call left the ride's anchor as it was.
    let saved = set_physiology(
        &executor,
        user_id,
        &tenant_id,
        json!({ "sport_anchors": [
            { "sport": "swim", "anchor": "critical_speed", "value": 1.2 }
        ]}),
    )
    .await?;
    let ride = &saved["profile"]["sport_anchors"][0];
    assert_eq!(
        (&ride["anchor"], &ride["kind"], &ride["method"]),
        (
            &json!("critical_power"),
            &json!("measured"),
            &json!("3-min all-out")
        ),
        "bug: the refused call cost the athlete their test: {saved:#}"
    );
    Ok(())
}

/// A kind with no critical-power family value would read as qualifying the
/// FTP beside it, which the profile has no column for.
#[tokio::test]
async fn a_kind_with_nothing_to_describe_is_refused() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"ftp_watts": 280, "measurement_kind": "measured"}),
    )
    .await?;
    assert!(error.contains("sets none of them"), "{error}");
    Ok(())
}

#[tokio::test]
async fn an_unknown_kind_is_refused_not_guessed() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 300, "measurement_kind": "provider"}),
    )
    .await?;
    assert!(error.contains("measured, estimated or stated"), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_future_or_malformed_date_is_refused() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;
    let in_two_days = (Timestamp::now().utc_date() + Elapsed::days(2)).to_string();

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 300, "measurement_kind": "estimated", "measured_on": in_two_days}),
    )
    .await?;
    assert!(error.contains("future"), "{error}");

    let error = rejection(
        &executor,
        user_id,
        &tenant_id,
        json!({"critical_power_watts": 300, "measurement_kind": "estimated", "measured_on": "01/10/2026"}),
    )
    .await?;
    assert!(error.contains("YYYY-MM-DD"), "{error}");
    Ok(())
}

/// The bounds the Methodology note sources (CP 30–600 W, W′ 2000–60000 J,
/// CS 1.5–7.0 m/s, D′ 30–1000 m), each pinned at its edge: the bound itself
/// is accepted and the step past it refused. W′ given in kilojoules (21.5)
/// and a CS given in km/h are the slips they catch.
#[tokio::test]
async fn out_of_range_values_are_refused() -> Result<()> {
    let executor = create_executor().await?;
    let (user_id, tenant_id) = create_test_user(&executor).await?;

    for (field, value) in [
        ("critical_power_watts", json!(29)),
        ("critical_power_watts", json!(601)),
        ("w_prime_joules", json!(1999)),
        ("w_prime_joules", json!(60001)),
        ("w_prime_joules", json!(22)),
        ("critical_speed_mps", json!(1.49)),
        ("critical_speed_mps", json!(7.01)),
        ("critical_speed_mps", json!(15.0)),
        ("d_prime_meters", json!(29.9)),
        ("d_prime_meters", json!(1000.1)),
    ] {
        let mut params = json!({"measurement_kind": "estimated"});
        params[field] = value;
        let error = rejection(&executor, user_id, &tenant_id, params).await?;
        assert!(
            error.contains(&format!("{field} must be between")),
            "{field}: {error}"
        );
    }
    assert!(
        stored_profile(&executor, &tenant_id, user_id)
            .await?
            .is_none(),
        "no refused value was written"
    );

    for bounds in [
        json!({"critical_power_watts": 30, "w_prime_joules": 2000, "critical_speed_mps": 1.5, "d_prime_meters": 30.0}),
        json!({"critical_power_watts": 600, "w_prime_joules": 60000, "critical_speed_mps": 7.0, "d_prime_meters": 1000.0}),
    ] {
        let mut params = bounds.clone();
        params["measurement_kind"] = json!("estimated");
        set_physiology(&executor, user_id, &tenant_id, params).await?;
        let stored = stored_profile(&executor, &tenant_id, user_id)
            .await?
            .expect("a value at its bound is saved");
        assert_eq!(
            stored.critical_power_watts.map(|v| u64::from(v.value)),
            bounds["critical_power_watts"].as_u64()
        );
        assert_eq!(
            stored.w_prime_joules.map(|v| u64::from(v.value)),
            bounds["w_prime_joules"].as_u64()
        );
        assert_eq!(
            stored.critical_speed_mps.map(|v| v.value),
            bounds["critical_speed_mps"].as_f64()
        );
        assert_eq!(
            stored.d_prime_meters.map(|v| v.value),
            bounds["d_prime_meters"].as_f64()
        );
    }
    Ok(())
}
