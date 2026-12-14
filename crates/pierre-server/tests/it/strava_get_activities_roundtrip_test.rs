// ABOUTME: End-to-end test that get_activities fetches, parses, and maps seeded Strava data correctly
// ABOUTME: Stands up a Strava-shaped mock server and drives the real StravaProvider's activity path
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Strava `get_activities` seeded-data round-trip suite.
//
// The MCP comprehensive client test proves the activities tool *dispatches*; it
// does not prove the provider parses and maps a real payload correctly. This
// points the real `StravaProvider` at a local mock returning two seeded
// activities and asserts the canonical `Activity` values survive the round-trip
// — distance, name, and, critically, the granular sport type. Strava's
// deprecated `type` field flattens every bike to `Ride`; the provider must read
// the granular `sport_type` ("MountainBikeRide") and resolve it to a distinct
// mountain-bike classification, not the flattened ride.
#![cfg(feature = "provider-strava")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use axum::{routing::get, Json, Router};
use dravr_tronc::dates::Elapsed;
use dravr_tronc::dates::Timestamp;
use pierre_providers::core::{CredentialKind, FitnessProvider, OAuth2Credentials, ProviderConfig};
use pierre_providers::strava_provider::StravaProvider;
use secrecy::SecretString;
use serde_json::{json, Value};
use tokio::net::TcpListener;

fn ensure_http_clients_initialized() {
    // Server config first (required for provider defaults)
    common::init_server_config();
    common::init_test_http_clients();
}

/// Two seeded Strava activities. The mountain-bike ride carries the deprecated
/// `type: "Ride"` alongside the granular `sport_type: "MountainBikeRide"` so a
/// provider that reads the wrong field is detectable: it would classify the VTT
/// ride as a plain `ride`.
fn activities_payload() -> Value {
    json!([
        {
            "id": 1001,
            "name": "VTT Singletrack",
            "type": "Ride",
            "sport_type": "MountainBikeRide",
            "start_date": "2026-05-20T08:00:00Z",
            "distance": 25_000.0,
            "elapsed_time": 5_400,
            "total_elevation_gain": 800.0
        },
        {
            "id": 1002,
            "name": "Morning Run",
            "type": "Run",
            "sport_type": "Run",
            "start_date": "2026-05-15T06:30:00Z",
            "distance": 10_000.0,
            "elapsed_time": 3_000,
            "total_elevation_gain": 50.0
        }
    ])
}

/// Two seeded rides that differ only in whether Strava reported power. The
/// road ride carries `weighted_average_watts` (Strava's own name for
/// Normalized Power) alongside a lower `average_watts`, so a provider that
/// drops the field is detectable: NP would come back absent, or equal to the
/// average. The second ride has watts Strava estimated rather than measured,
/// so it carries no `weighted_average_watts` at all — the provider must leave
/// NP unset there rather than substituting the average.
///
/// The JSON types mirror a live `/athlete/activities` response: Strava sends
/// `average_watts` as a float and `weighted_average_watts` as an integer, and
/// omits the weighted field entirely when `device_watts` is false.
fn power_activities_payload() -> Value {
    json!([
        {
            "id": 2001,
            "name": "BGBR",
            "type": "Ride",
            "sport_type": "Ride",
            "start_date": "2026-08-08T12:00:00Z",
            "distance": 130_500.0,
            "elapsed_time": 18_000,
            "total_elevation_gain": 1_706.0,
            "average_watts": 259.3,
            "weighted_average_watts": 271,
            "max_watts": 842,
            "device_watts": true
        },
        {
            "id": 2002,
            "name": "Estimated-power spin",
            "type": "Ride",
            "sport_type": "Ride",
            "start_date": "2026-08-09T12:00:00Z",
            "distance": 30_000.0,
            "elapsed_time": 3_600,
            "total_elevation_gain": 120.0,
            "average_watts": 180.4,
            "device_watts": false
        }
    ])
}

/// Stand up a mock Strava `/athlete/activities` returning `payload` and hand
/// back a real `StravaProvider` pointed at it with usable credentials.
async fn provider_serving(payload: Value) -> StravaProvider {
    let app = Router::new().route(
        "/athlete/activities",
        get(move || {
            let payload = payload.clone();
            async move { Json(payload) }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    let config = ProviderConfig {
        name: "strava".to_owned(),
        auth_url: "https://www.strava.com/oauth/authorize".to_owned(),
        token_url: "https://www.strava.com/oauth/token".to_owned(),
        api_base_url: format!("http://{addr}"),
        revoke_url: None,
        default_scopes: vec!["read".to_owned()],
    };
    let provider = StravaProvider::with_config(config);

    // A token >= 40 chars and not prefixed "at_" passes validate_access_token;
    // a far-future expiry skips the refresh path so no token endpoint is needed.
    provider
        .set_credentials(OAuth2Credentials {
            client_id: "test_client".to_owned(),
            client_secret: SecretString::from("test_secret"),
            access_token: Some(SecretString::from(
                "test_access_token_0123456789abcdef0123456789",
            )),
            refresh_token: Some(SecretString::from("test_refresh_token")),
            expires_at: Some(Timestamp::now() + Elapsed::days(30)),
            scopes: vec!["read".to_owned()],
            kind: CredentialKind::OAuthBearer,
            request_budget: None,
        })
        .await
        .expect("set_credentials");

    provider
}

#[tokio::test]
async fn get_activities_round_trips_seeded_data_with_granular_sport_type() {
    ensure_http_clients_initialized();

    // get_activities for a within-page limit hits a single `/athlete/activities`
    // fetch; the mock ignores the per_page/before query string and returns the
    // fixed seed. No `/athlete` lookup is needed on the activities path.
    let provider = provider_serving(activities_payload()).await;

    let activities = provider
        .get_activities(Some(10), None)
        .await
        .expect("get_activities succeeds");

    assert_eq!(activities.len(), 2, "both seeded activities round-trip");

    let mtb = activities
        .iter()
        .find(|a| a.id() == "1001")
        .expect("mountain-bike activity present");
    let run = activities
        .iter()
        .find(|a| a.id() == "1002")
        .expect("run activity present");

    // Granular sport type is the whole point: the raw label is preserved on
    // `sport_type_detail`, and the resolved `SportType` serializes snake_case so
    // MountainBike -> "mountain_bike". A provider reading the deprecated `type`
    // ("Ride") would instead yield "ride" — this asserts the granular path.
    assert_eq!(
        mtb.sport_type_detail(),
        Some("MountainBikeRide"),
        "raw granular label is preserved for the coach"
    );
    let mtb_json = serde_json::to_value(mtb).expect("serialize mtb activity");
    assert_eq!(
        mtb_json["sport_type"],
        json!("mountain_bike"),
        "VTT must classify as mountain_bike, not the flattened ride"
    );
    assert_eq!(
        mtb_json["distance_meters"].as_f64(),
        Some(25_000.0),
        "MTB distance survives the round-trip"
    );
    assert_eq!(mtb.name(), "VTT Singletrack");

    let run_json = serde_json::to_value(run).expect("serialize run activity");
    assert_eq!(
        run_json["sport_type"],
        json!("run"),
        "run classifies as run"
    );
    assert_eq!(
        run_json["distance_meters"].as_f64(),
        Some(10_000.0),
        "run distance survives the round-trip"
    );
    assert_eq!(run.name(), "Morning Run");
}

/// Strava reports Normalized Power under the name "weighted average power".
/// The provider must map it onto the canonical `Activity::normalized_power`,
/// and the agent-facing `ActivitySummary` must carry it — an athlete asking
/// "what was my NP?" reads that JSON, and a summary without the field forces
/// the agent to answer with the average or to claim NP is unavailable.
#[cfg(feature = "tools-data")]
#[tokio::test]
async fn strava_weighted_average_power_reaches_the_agent_as_normalized_power() {
    use pierre_tool_runtime::implementations::activity_summary::ActivitySummary;

    ensure_http_clients_initialized();

    let provider = provider_serving(power_activities_payload()).await;

    let activities = provider
        .get_activities(Some(10), None)
        .await
        .expect("get_activities succeeds");

    assert_eq!(activities.len(), 2, "both seeded rides round-trip");

    let metered = activities
        .iter()
        .find(|a| a.id() == "2001")
        .expect("power-meter ride present");
    let estimated = activities
        .iter()
        .find(|a| a.id() == "2002")
        .expect("estimated-power ride present");

    // The canonical model carries NP distinctly from the average, so the two
    // are not interchangeable downstream (IF, EF and VI all divide by NP).
    assert_eq!(
        metered.normalized_power(),
        Some(271),
        "weighted_average_watts maps onto normalized_power"
    );
    assert_eq!(
        metered.average_power(),
        Some(259),
        "average power stays distinct from NP"
    );
    assert_eq!(
        estimated.normalized_power(),
        None,
        "a ride Strava reported no weighted average for gets no fabricated NP"
    );
    // carnet#2092: `device_watts: false` marks Strava's own estimate, and the
    // canonical model cannot mark a figure as estimated, so it is not mapped.
    assert_eq!(
        estimated.average_power(),
        None,
        "bug: Strava's estimated watts read as measured"
    );

    // The agent reads ActivitySummary, not Activity: assert the field survives
    // that boundary too, and that it is omitted rather than nulled when absent.
    let metered_summary =
        serde_json::to_value(ActivitySummary::from(metered)).expect("serialize metered summary");
    assert_eq!(
        metered_summary["normalized_power"].as_u64(),
        Some(271),
        "NP is visible to the coach in the activity summary"
    );
    assert_eq!(
        metered_summary["average_power"].as_u64(),
        Some(259),
        "average power remains visible alongside NP"
    );

    let estimated_summary = serde_json::to_value(ActivitySummary::from(estimated))
        .expect("serialize estimated summary");
    assert!(
        estimated_summary.get("normalized_power").is_none(),
        "summaries for rides without NP omit the key instead of emitting null"
    );
}

/// The prose line is the copy of a row every read of the window carries — the
/// tool loop's projection, the pre-loaded window and the athlete's reply — so a
/// metered ride's power has to be on it, and an estimated ride's must not be
/// (carnet#2092).
#[cfg(feature = "tools-data")]
#[tokio::test]
async fn strava_power_reaches_the_activity_line_only_when_measured() {
    use pierre_tool_runtime::implementations::activity_list_render::format_activities_as_list;
    use std::collections::HashMap;

    ensure_http_clients_initialized();

    let provider = provider_serving(power_activities_payload()).await;
    let activities = provider
        .get_activities(Some(10), None)
        .await
        .expect("get_activities succeeds");

    let rendered = format_activities_as_list(
        &activities,
        &HashMap::<String, f32>::new(),
        None,
        "fr",
        Some("America/Toronto"),
        Timestamp::parse_from_rfc3339("2026-08-10T12:00:00Z").unwrap(),
    );
    let line = |name: &str| {
        rendered
            .lines()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("bug: no line for {name}: {rendered}"))
            .to_owned()
    };
    let metered = line("BGBR");
    assert!(
        metered.contains(" - 259 W avg, NP 271 W"),
        "bug: the metered ride's power is not on its line: {metered}"
    );
    let estimated = line("Estimated-power spin");
    // The power markers, never a bare " W": a weekday on the line ("Wednesday")
    // holds one.
    assert!(
        !estimated.contains(" W avg") && !estimated.contains("NP "),
        "bug: Strava's estimated watts reach the line as measured: {estimated}"
    );
}
