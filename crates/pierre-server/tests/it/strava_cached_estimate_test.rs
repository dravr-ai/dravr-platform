// ABOUTME: Pins that a Strava ride cached with Strava's estimated watts reaches neither the activity line nor training load
// ABOUTME: Rows cached before carnet#2092 keep the estimate; every read withholds it, so it is never quoted or scored

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! Since carnet#2092 the Strava mapper leaves out the watts Strava estimated
//! for a ride recorded without a power meter, but a row cached before then
//! keeps them, and the cache stores no `device_watts` to tell them apart. Its
//! stored copy shows it: an average power with neither NP nor max power,
//! which Strava sends for power meter rides alone. The cache's reads withhold
//! it (carnet#2105), so the coach never quotes it on the ride's line and
//! training load never scores the ride on it, while a metered ride keeps both.

use anyhow::Result;
use dravr_cageux::training_load::TrainingLoadCalculator;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{Activity, ActivityBuilder, ConnectionType, SportType, TenantId};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

use crate::common;

const STRAVA: &str = "strava";

async fn executor() -> Result<Arc<UniversalToolExecutor>> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    // The athlete's own app: the rides are Strava's, which no external
    // transport serves (carnet#765).
    Ok(Arc::new(
        UniversalToolExecutor::new(resources)
            .with_scopes(OAuthScope::self_grant())
            .with_transport(Transport::WebApp),
    ))
}

async fn user_with_tenant(executor: &UniversalToolExecutor) -> Result<(Uuid, TenantId)> {
    let email = format!("strava_estimate_{}@example.com", Uuid::new_v4());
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
        .ok_or_else(|| anyhow::anyhow!("user should have tenant"))?
        .id;
    Ok((user_id, TenantId::parse_str(&tenant.to_string())?))
}

fn request(tool: &str, user_id: Uuid, tenant: &TenantId) -> UniversalRequest {
    UniversalRequest {
        tool_name: tool.to_owned(),
        parameters: json!({}),
        user_id: user_id.to_string(),
        protocol: "test".to_owned(),
        tenant_id: Some(tenant.to_string()),
    }
}

/// An hour's ride on Strava `days_ago`, with `(average, max, NP)` watts.
fn ride(
    id: &str,
    name: &str,
    days_ago: i64,
    (average, max, np): (Option<u32>, Option<u32>, Option<u32>),
) -> Activity {
    ActivityBuilder::new(
        id.to_owned(),
        name.to_owned(),
        SportType::Ride,
        Timestamp::now() - Elapsed::days(days_ago),
        3_600,
        STRAVA.to_owned(),
    )
    .distance_meters(30_000.0)
    .average_power_opt(average)
    .max_power_opt(max)
    .normalized_power_opt(np)
    .build()
}

/// A ride Strava estimated, as the mapper cached it before carnet#2092: its
/// average power alone.
fn estimated_ride() -> Activity {
    ride(
        "estimated-ride",
        "Sortie estimee",
        2,
        (Some(180), None, None),
    )
}

/// [`estimated_ride`] as a read serves it: no watts.
fn estimated_ride_as_read() -> Activity {
    ride("estimated-ride", "Sortie estimee", 2, (None, None, None))
}

/// A power meter's ride: average, max and NP.
fn metered_ride() -> Activity {
    ride(
        "metered-ride",
        "Tempo",
        4,
        (Some(201), Some(612), Some(226)),
    )
}

/// Cache `rides` under the athlete's Strava connection.
async fn cache(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant: TenantId,
    rides: &[Activity],
) -> Result<()> {
    let repos = executor.resources.repos();
    repos
        .provider_connections
        .register_connection(user_id, tenant, STRAVA, &ConnectionType::OAuth, None)
        .await?;
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant, STRAVA, rides)
        .await?;
    Ok(())
}

/// `get_activities` serves the cached window: a Garmin connection with no
/// session is elected primary, so the tool cannot authenticate it and serves
/// the window from the Strava cache. The estimated ride's line carries no
/// watts; the metered ride's carries its own.
#[tokio::test]
async fn a_cached_strava_estimate_never_reaches_the_activity_line() -> Result<()> {
    let executor = executor().await?;
    let (user_id, tenant) = user_with_tenant(&executor).await?;
    cache(
        &executor,
        user_id,
        tenant,
        &[estimated_ride(), metered_ride()],
    )
    .await?;
    executor
        .resources
        .repos()
        .provider_connections
        .register_connection(user_id, tenant, "garmin", &ConnectionType::OAuth, None)
        .await?;

    let response = executor
        .execute_tool(UniversalRequest {
            parameters: json!({ "limit": 10, "mode": "summary" }),
            ..request("get_activities", user_id, &tenant)
        })
        .await?;
    assert!(response.success, "get_activities: {:?}", response.error);
    let payload = response.result.expect("a served window");
    let list = payload["activity_list"]
        .as_str()
        .unwrap_or_else(|| panic!("the window carries its prose: {payload}"));
    let line = |name: &str| {
        list.lines()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("bug: {name} has no line: {list}"))
    };
    // The figures the line prints watts as; a bare " W" would also match an
    // English weekday ("Wednesday") on the line's date.
    let estimated = line("] Sortie estimee");
    assert!(
        !estimated.contains(" W avg") && !estimated.contains("NP "),
        "bug: Strava's cached estimate reaches the coach as measured power: {estimated}"
    );
    let metered = line("] Tempo");
    assert!(
        metered.contains(" - 201 W avg, NP 226 W"),
        "bug: the metered ride lost its power on the line: {metered}"
    );
    Ok(())
}

/// The recovery score's training load is served from the Strava cache (the
/// connection has no credential, so the live read fails). With an FTP saved,
/// a ride's average power would score it; the estimated ride scores as the
/// ride without watts it is, never on the estimate.
#[tokio::test]
async fn a_cached_strava_estimate_never_scores_training_load() -> Result<()> {
    let executor = executor().await?;
    let (user_id, tenant) = user_with_tenant(&executor).await?;
    cache(&executor, user_id, tenant, &[estimated_ride()]).await?;

    let saved = executor
        .execute_tool(UniversalRequest {
            parameters: json!({"ftp_watts": 250}),
            ..request("set_physiology", user_id, &tenant)
        })
        .await?;
    assert!(saved.success, "set_physiology: {:?}", saved.error);

    let ctl_of = |response: UniversalResponse| -> f64 {
        assert!(response.success, "{:?}", response.error);
        response.result.unwrap()["training_load"]["ctl"]
            .as_f64()
            .expect("the recovery score carries the CTL behind it")
    };
    let served = ctl_of(
        executor
            .execute_tool(request("calculate_recovery_score", user_id, &tenant))
            .await?,
    );

    let calculator = TrainingLoadCalculator::from_config(
        executor.cageux_config().algorithms.clone(),
        Timestamp::now().utc_date(),
    );
    let ctl = |ride: Activity| -> Result<f64> {
        Ok(calculator
            .calculate_training_load(&[ride], Some(250.0), None, None, None, None)?
            .ctl)
    };
    let without_watts = ctl(estimated_ride_as_read())?;
    let on_the_estimate = ctl(estimated_ride())?;
    assert!(
        (on_the_estimate - without_watts).abs() > 1e-6,
        "the fixture must score differently on the estimate ({on_the_estimate} both ways)"
    );
    assert!(
        (served - without_watts).abs() < 1e-9,
        "bug: training load scores Strava's cached estimate: tool {served}, \
         without the watts {without_watts}, on the estimate {on_the_estimate}"
    );
    Ok(())
}
