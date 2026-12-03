// ABOUTME: Integration tests for endurance MCP tool handlers driven through UniversalToolExecutor
// ABOUTME: Covers the 9 endurance Phase 1-5 tools: exports, history, intervals, routes, streams, workouts
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Endurance Tool Handler Integration Tests
//!
//! Tests the 9 endurance MCP tools via the `UniversalToolExecutor`:
//! - `export_dossier`, `export_latest_snapshot` (Phase 1)
//! - `compute_training_history`, `get_training_history` (Phase 2)
//! - `export_intervals`, `export_routes`, `extract_activity_streams` (Phase 3)
//! - `list_workout_templates`, `prescribe_workout` (Phase 5)
//!
//! Coverage strategy:
//! - **DB-only tools** (`export_dossier`, `get_training_history`,
//!   `list_workout_templates`, `prescribe_workout`) get a real happy path
//!   against seeded fixtures.
//! - **`export_latest_snapshot`** reads the store, so its window clamp is
//!   asserted on stored rows.
//! - **Provider-gated tools** (`compute_training_history`, `export_intervals`,
//!   `export_routes`, `extract_activity_streams`) exercise the
//!   provider-auth-required path — the tool plumbing runs all the way to the
//!   provider read, which authenticates at the same chokepoint every provider
//!   read does, and answers the reconnect signal (`ProviderAuthRequired`) when
//!   no OAuth token is connected. This validates the tool's auth gating, tenant
//!   gating, and argument parsing without needing a mock provider.
//! - Every tool also gets a no-tenant rejection test and an input-validation
//!   test (missing required arg or out-of-range value).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use anyhow::Result;
use dravr_cageux::zones::{AerobicThresholdPace, AerobicThresholdPower, HrZones};
use dravr_tronc::dates::{Elapsed, Timestamp};
use dravr_tronc::mcp::tool::McpTool;
use pierre_core::config::profiles::FitnessLevel;
use pierre_core::constants::oauth::providers::{SENSITIVE_T3, STRAVA};
use pierre_core::constants::oauth_providers::NoticeKind;
use pierre_core::models::activity::ActivityBuilder;
use pierre_core::models::periodization::{ReadinessLevel, WorkoutPurpose};
use pierre_core::models::{
    AnchorProvenance, ConnectionType, SportType, TenantId, ThresholdProvenance, ThresholdStatedOn,
    UserPhysiologicalProfile,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_fitness_compute::latest_snapshot::MAX_WINDOW_DAYS;
use pierre_services::provider_notice;
use pierre_tool_runtime::implementations::endurance_workouts::ListWorkoutTemplatesTool;
use pierre_tool_runtime::protocol::{auth_required_provider, is_no_provider_refusal};
use pierre_tool_runtime::protocols::ProtocolError;
use pierre_tool_runtime::protocols::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

use crate::common;
use pierre_test_support::numbers::mentions_number;

// ============================================================================
// Test setup
// ============================================================================

async fn create_endurance_test_executor() -> Result<Arc<UniversalToolExecutor>> {
    common::init_server_config();
    common::init_test_http_clients();
    let resources = common::create_test_server_resources().await?;
    Ok(Arc::new(
        UniversalToolExecutor::new(resources).with_scopes(OAuthScope::self_grant()),
    ))
}

/// `executor` on Dravr's own app: the dossier carries the agent's memory
/// (T3), which never goes to an outside client (JF 2026-11-25), and
/// an executor declaring no transport serves as one.
fn own_app(executor: &UniversalToolExecutor) -> UniversalToolExecutor {
    UniversalToolExecutor::new(Arc::clone(&executor.resources))
        .with_scopes(OAuthScope::self_grant())
        .with_transport(Transport::WebApp)
}

/// Create a regular test user with their own tenant. Endurance tools only
/// require an authenticated user with a tenant — no admin role check.
async fn create_test_user(executor: &UniversalToolExecutor) -> Result<(Uuid, String)> {
    let email = format!("endurance_test_{}@example.com", Uuid::new_v4());
    let (user_id, _user) =
        common::create_test_user_with_email(executor.resources.database(), &email).await?;
    let tenants = executor.resources.repos().tenants.get_all().await?;
    let user_tenant = tenants
        .iter()
        .find(|t| t.owner_user_id == user_id)
        .ok_or_else(|| anyhow::anyhow!("user should have tenant"))?;
    // The athlete gives sensitive_t3; the dossier is still read on Dravr's
    // own surface ([`own_app`]), since no consent opens T3 to an outside
    // client (carnet#1544, carnet#1966).
    provider_notice::grant_consent(
        executor.resources.repos(),
        user_tenant.id.as_uuid(),
        user_id,
        SENSITIVE_T3,
        NoticeKind::AiConsent,
        "Intimate health records",
    )
    .await?;
    Ok((user_id, user_tenant.id.to_string()))
}

/// Same as [`create_test_user`] but with a provider connection registered.
///
/// Argument-validation tests need this now. The dispatch chokepoint refuses a
/// `REQUIRES_PROVIDER` tool before its body parses anything, so a providerless
/// fixture can only ever prove the refusal — never that a reversed date range
/// is rejected. Connecting a provider restores what these tests were written to
/// check.
async fn create_connected_test_user(executor: &UniversalToolExecutor) -> Result<(Uuid, String)> {
    let (user_id, tenant) = create_test_user(executor).await?;
    executor
        .resources
        .repos()
        .provider_connections
        .register_connection(
            user_id,
            TenantId::parse_str(&tenant)?,
            "strava",
            &ConnectionType::OAuth,
            None,
        )
        .await?;
    Ok((user_id, tenant))
}

/// A providerless call is refused **in band** rather than by abandoning the turn.
///
/// These tools declared `REQUIRES_PROVIDER` long before anything read it, so the
/// refusal used to surface from deep in the tool body as a `ProtocolError`,
/// which kills the turn. The dispatch chokepoint refuses first and returns the
/// same `UniversalResponse` the provider resolvers mint, carrying
/// `no_provider_connected` — not the re-auth signal, since there is nothing to
/// reconnect — so the model answers what it can instead of the turn simply
/// dying.
fn assert_provider_refusal(resp: &UniversalResponse, tool: &str) {
    assert!(!resp.success, "{tool}: providerless call must not succeed");
    assert!(
        is_no_provider_refusal(resp),
        "{tool}: the refusal must carry the no-provider metadata, got {:?}",
        resp.metadata
    );
    assert_eq!(
        auth_required_provider(resp),
        None,
        "{tool}: a providerless refusal is not a re-auth signal, got {:?}",
        resp.metadata
    );
}

fn make_request(
    tool: &str,
    params: Value,
    user_id: Uuid,
    tenant_id: Option<&str>,
) -> UniversalRequest {
    UniversalRequest {
        tool_name: tool.to_owned(),
        parameters: params,
        user_id: user_id.to_string(),
        protocol: "test".to_owned(),
        tenant_id: tenant_id.map(str::to_owned),
    }
}

/// Accept both `ProtocolError` variants the executor can produce when a tool
/// rejects a call: `InvalidParameters` for missing/malformed fields (mapped
/// from `AppError::InvalidInput`) and `InvalidRequest` for the tenant-gate
/// rejection. Either proves the tool refused to run.
fn assert_invalid_request(err: &ProtocolError, tool: &str) {
    match err {
        ProtocolError::InvalidParameters(_) | ProtocolError::InvalidRequest(_) => {}
        other => panic!("{tool}: expected InvalidParameters or InvalidRequest, got {other:?}"),
    }
}

/// Seed a `UserPhysiologicalProfile` for the user so `export_dossier` returns
/// a populated payload rather than a fully-null shape.
async fn seed_physiology(
    executor: &UniversalToolExecutor,
    tenant: &str,
    user_id: Uuid,
) -> Result<()> {
    seed_physiology_with_pace(executor, tenant, user_id, Some(225.0)).await
}

async fn seed_physiology_with_pace(
    executor: &UniversalToolExecutor,
    tenant: &str,
    user_id: Uuid,
    threshold_pace_sec_per_km: Option<f64>,
) -> Result<()> {
    let profile = UserPhysiologicalProfile {
        user_id,
        vo2_max: Some(52.0),
        resting_hr: Some(50),
        max_hr: Some(190),
        lactate_threshold_percentage: Some(0.85),
        threshold_hr: None,
        age: Some(34),
        weight: Some(72.0),
        fitness_level: FitnessLevel::Advanced,
        primary_sport: SportType::Run,
        training_experience_years: Some(10),
        ftp_watts: Some(280),
        threshold_pace_sec_per_km,
        hr_zones: None,
        power_zones: None,
        critical_power_watts: None,
        w_prime_joules: None,
        critical_speed_mps: None,
        d_prime_meters: None,
        threshold_provenance: ThresholdProvenance::default(),
        threshold_stated_on: ThresholdStatedOn::default(),
        vo2_max_method: None,
        vdot: None,
        anchor_provenance: AnchorProvenance::default(),
        transport_policy: TransportPolicy::AnyTransport,
        sex: None,
    };
    let tenant_id = TenantId::parse_str(tenant).expect("valid tenant id");
    executor
        .resources
        .repos()
        .user_physiological_profile
        .upsert_user_physiological_profile(tenant_id, user_id, &profile)
        .await?;
    Ok(())
}

// ============================================================================
// Tool registration sanity check
// ============================================================================

#[tokio::test]
async fn test_endurance_tools_registered() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let names: Vec<String> = executor
        .resources
        .tool_registry()
        .tool_names()
        .iter()
        .map(|n| (*n).to_owned())
        .collect();
    for expected in [
        "export_dossier",
        "export_latest_snapshot",
        "compute_training_history",
        "get_training_history",
        "export_intervals",
        "export_routes",
        "extract_activity_streams",
        "list_workout_templates",
        "prescribe_workout",
        "withdraw_prescribed_workout",
        "push_training_plan",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "tool registry missing {expected}"
        );
    }
    Ok(())
}

// ============================================================================
// export_dossier — DB-only, real happy path
// ============================================================================

#[tokio::test]
async fn test_export_dossier_happy_path_empty() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let resp = own_app(&executor)
        .execute_tool(make_request(
            "export_dossier",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    assert!(resp.success, "dossier should succeed: {:?}", resp.error);
    // Dossier shape: physiology / zones / goals / nutrition — fresh
    // user has all-null slots but the keys are still present.
    let result = resp.result.unwrap();
    assert!(result.is_object(), "dossier payload must be a JSON object");
    Ok(())
}

#[tokio::test]
async fn test_export_dossier_with_seeded_physiology() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;
    seed_physiology(&executor, &tenant, user_id).await?;

    let resp = own_app(&executor)
        .execute_tool(make_request(
            "export_dossier",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    assert!(resp.success);
    let result = resp.result.unwrap();
    // The seeded VO2 max must surface somewhere in the dossier. We don't pin
    // the exact path because the dossier composer may rename the slot — we
    // just verify the value made it through.
    let serialised = serde_json::to_string(&result)?;
    assert!(
        mentions_number(&serialised, "52"),
        "seeded vo2_max=52 must appear in dossier payload"
    );
    // LT1/LT2 threshold estimation is wired into the dossier: the seeded FTP
    // (280W) yields LT2 power = 280 and one LT1 power estimate per published
    // VT1/VT2 power ratio, each with its note, under `threshold_estimate`.
    let estimate = &result["threshold_estimate"];
    assert_eq!(
        estimate["lt2_power_watts"].as_f64(),
        Some(280.0),
        "LT2 power should equal the seeded FTP"
    );
    let expected = AerobicThresholdPower::estimates(280.0).unwrap();
    let lt1_power = estimate["lt1_power"].as_array().expect("lt1_power array");
    assert_eq!(lt1_power.len(), expected.len());
    for (wire, cageux) in lt1_power.iter().zip(&expected) {
        assert_eq!(wire["watts"].as_f64(), Some(cageux.watts));
        assert_eq!(wire["note"].as_str(), Some(cageux.note.as_str()));
        assert_eq!(wire["method"], serde_json::to_value(cageux.method)?);
    }
    assert_eq!(lt1_power[0]["method"], json!("pallares2016"));
    assert_eq!(lt1_power[1]["method"], json!("benitez_munoz2025"));
    // LT1 pace from the 225 s/km threshold pace by Esteve-Lanao et al. (2026),
    // the pooled ratio since no profile stores the athlete's sex.
    let lt1 = AerobicThresholdPace::from_threshold_pace(225.0, None).unwrap();
    let pace = &estimate["lt1_pace"];
    assert_eq!(pace["pace_sec_per_km"].as_f64(), Some(lt1.pace_sec_per_km));
    assert_eq!(
        pace["faster_bound_sec_per_km"].as_f64(),
        Some(lt1.faster_bound_sec_per_km)
    );
    assert_eq!(
        pace["slower_bound_sec_per_km"].as_f64(),
        Some(lt1.slower_bound_sec_per_km)
    );
    assert_eq!(pace["cohort"], json!("pooled"));
    assert!(
        lt1.pace_sec_per_km > 225.0,
        "LT1 is slower than threshold pace"
    );
    // Heart-rate anchors: the LTHR from the lactate threshold (Swain), LT1 at
    // 75 % of the reserve.
    let zones = HrZones::for_athlete(Some(52.0), 50, 190).unwrap();
    assert_eq!(
        estimate["lt1_hr"].as_f64(),
        Some(f64::from(zones.aerobic_threshold_bpm))
    );
    Ok(())
}

#[tokio::test]
async fn the_dossier_has_no_lt1_pace_without_a_usable_threshold_pace() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    for pace in [None, Some(700.0)] {
        let (user_id, tenant) = create_connected_test_user(&executor).await?;
        seed_physiology_with_pace(&executor, &tenant, user_id, pace).await?;
        let resp = own_app(&executor)
            .execute_tool(make_request(
                "export_dossier",
                json!({}),
                user_id,
                Some(&tenant),
            ))
            .await?;
        assert!(resp.success);
        let estimate = &resp.result.unwrap()["threshold_estimate"];
        assert!(estimate.get("lt1_pace").is_none(), "{pace:?}: {estimate}");
        // The other anchors are untouched.
        assert_eq!(estimate["lt2_power_watts"].as_f64(), Some(280.0));
    }
    Ok(())
}

#[tokio::test]
async fn test_export_dossier_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = own_app(&executor)
        .execute_tool(make_request("export_dossier", json!({}), user_id, None))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "export_dossier");
    Ok(())
}

// ============================================================================
// export_latest_snapshot — a store read
// ============================================================================

#[tokio::test]
async fn test_export_latest_snapshot_no_provider() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "export_latest_snapshot",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect("the refusal is in band; the turn must not be abandoned");
    assert_provider_refusal(&resp, "export_latest_snapshot");
    Ok(())
}

/// An out-of-range window is clamped, not rejected, and the clamp bounds the
/// store read itself.
///
/// This test once asserted the snapshot's provider read failed with the
/// reconnect signal; the snapshot now reads the store (carnet#1485, OQ14),
/// so it asserts the clamp on that read instead. A run 400 days back is past
/// the 365-day clamp, but within 365 days of the newest run, 200 days back:
/// the snapshot's own window, anchored on its newest session, would keep it,
/// so only a clamped read leaves it out. The reconnect signal moved to
/// `test_export_intervals_asks_strava_s_session_to_reconnect`.
#[tokio::test]
async fn test_export_latest_snapshot_clamps_window() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;
    let tenant_id = TenantId::parse_str(&tenant)?;
    // The seeded athlete has no timezone, so their calendar is UTC's.
    let noon = Timestamp::now()
        .utc_date()
        .and_hms(12, 0, 0)
        .ok()
        .ok_or_else(|| anyhow::anyhow!("noon is a valid time"))?
        .and_utc()
        .unwrap();
    for (id, days) in [("inside", 200), ("outside", 400)] {
        let run = ActivityBuilder::new(
            id.to_owned(),
            format!("Run {id}"),
            SportType::Run,
            noon - Elapsed::days(days),
            3_000,
            STRAVA.to_owned(),
        )
        .distance_meters(8_500.0)
        .build();
        executor
            .resources
            .repos()
            .activity_cache
            .upsert_activities(user_id, &tenant_id, STRAVA, &[run])
            .await?;
    }
    // The athlete's own app: Strava's terms keep its data off an external
    // interface.
    let own_app = UniversalToolExecutor::new(Arc::clone(&executor.resources))
        .with_scopes(OAuthScope::self_grant())
        .with_transport(Transport::WebApp);

    let resp = own_app
        .execute_tool(make_request(
            "export_latest_snapshot",
            json!({ "window": 9_999 }),
            user_id,
            Some(&tenant),
        ))
        .await
        .unwrap_or_else(|e| panic!("bug: an out-of-range window is rejected: {e:?}"));
    assert!(
        resp.success,
        "bug: an out-of-range window does not answer: {:?}",
        resp.error
    );
    let snapshot = resp.result.unwrap_or_default();
    assert_eq!(
        snapshot["window_days"],
        json!(MAX_WINDOW_DAYS),
        "bug: the window is not clamped to {MAX_WINDOW_DAYS} days: {snapshot}"
    );
    let ids: Vec<&str> = snapshot["activities"].as_array().map_or_default(|rows| {
        rows.iter()
            .filter_map(|row| row["activity_id"].as_str())
            .collect()
    });
    assert_eq!(
        ids,
        ["inside"],
        "bug: the store read is not clamped to {MAX_WINDOW_DAYS} days: {snapshot}"
    );
    Ok(())
}

#[tokio::test]
async fn test_export_latest_snapshot_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "export_latest_snapshot",
            json!({}),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "export_latest_snapshot");
    Ok(())
}

// ============================================================================
// compute_training_history
// ============================================================================

#[tokio::test]
async fn test_compute_training_history_invalid_window() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "compute_training_history",
            json!({ "from": "2026-06-01", "to": "2026-01-01" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("from > to must be rejected");
    assert_invalid_request(&err, "compute_training_history");
    Ok(())
}

#[tokio::test]
async fn test_compute_training_history_no_provider() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "compute_training_history",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect("the refusal is in band; the turn must not be abandoned");
    assert_provider_refusal(&resp, "compute_training_history");
    Ok(())
}

#[tokio::test]
async fn test_compute_training_history_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "compute_training_history",
            json!({}),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "compute_training_history");
    Ok(())
}

// ============================================================================
// get_training_history — DB-only, real happy path on empty table
// ============================================================================

#[tokio::test]
async fn test_get_training_history_empty() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "get_training_history",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    assert!(
        resp.success,
        "get_training_history should succeed on empty data: {:?}",
        resp.error
    );
    let result = resp.result.unwrap();
    assert!(result["from"].as_str().is_some());
    assert!(result["to"].as_str().is_some());
    assert_eq!(
        result["days"]
            .as_array()
            .expect("days field must be array")
            .len(),
        0
    );

    // This is the tool the endurance agent prompt says to call first, and it
    // used to answer with bare ctl/atl/tsb floats. The interpretation key ships
    // even on an empty window, because the agent reads it to know what the
    // numbers mean before it has any (registre#199).
    let method = result["interpretation"]["method"]
        .as_str()
        .expect("get_training_history must carry the method that produced its numbers");
    assert!(
        method.contains("CTL - ATL"),
        "the formula must reach the coach: {method}"
    );
    assert!(
        result["interpretation"]["tsb"]
            .as_str()
            .is_some_and(|t| t.contains("interpret via tsb_pct_of_ctl")),
        "and the instruction not to read the raw number: {}",
        result["interpretation"]
    );
    Ok(())
}

#[tokio::test]
async fn test_get_training_history_invalid_date() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "get_training_history",
            json!({ "from": "not-a-date" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("invalid date format must be rejected");
    assert_invalid_request(&err, "get_training_history");
    Ok(())
}

#[tokio::test]
async fn test_get_training_history_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "get_training_history",
            json!({}),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "get_training_history");
    Ok(())
}

// ============================================================================
// export_intervals
// ============================================================================

#[tokio::test]
async fn test_export_intervals_missing_activity_id() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "export_intervals",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("missing activity_id must be rejected");
    assert_invalid_request(&err, "export_intervals");
    Ok(())
}

#[tokio::test]
async fn test_export_intervals_no_provider() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "export_intervals",
            json!({ "activity_id": "12345" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect("the refusal is in band; the turn must not be abandoned");
    assert_provider_refusal(&resp, "export_intervals");
    Ok(())
}

/// A session the store holds no copy of is read from the elected
/// connection, and a Strava connection holding no credential answers the
/// reconnect signal for Strava's session, its mirror (carnet#1494), which
/// the chat pipeline turns into Strava's hosted sign-in.
#[tokio::test]
async fn test_export_intervals_asks_strava_s_session_to_reconnect() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "export_intervals",
            json!({ "activity_id": "12345" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("bug: a read of a connection holding no credential answers");
    match err {
        ProtocolError::ProviderAuthRequired { provider } => assert_eq!(
            provider, "sciotte",
            "bug: the refusal names a backend other than Strava's session"
        ),
        other => panic!("bug: export_intervals: expected ProviderAuthRequired, got {other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn test_export_intervals_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "export_intervals",
            json!({ "activity_id": "12345" }),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "export_intervals");
    Ok(())
}

// ============================================================================
// export_routes
// ============================================================================

#[tokio::test]
async fn test_export_routes_missing_activity_id() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "export_routes",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("missing activity_id must be rejected");
    assert_invalid_request(&err, "export_routes");
    Ok(())
}

#[tokio::test]
async fn test_export_routes_no_provider() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "export_routes",
            json!({ "activity_id": "12345" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect("the refusal is in band; the turn must not be abandoned");
    assert_provider_refusal(&resp, "export_routes");
    Ok(())
}

#[tokio::test]
async fn test_export_routes_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "export_routes",
            json!({ "activity_id": "12345" }),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "export_routes");
    Ok(())
}

// ============================================================================
// extract_activity_streams
// ============================================================================

#[tokio::test]
async fn test_extract_activity_streams_missing_activity_id() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "extract_activity_streams",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("missing activity_id must be rejected");
    assert_invalid_request(&err, "extract_activity_streams");
    Ok(())
}

#[tokio::test]
async fn test_extract_activity_streams_no_provider() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "extract_activity_streams",
            json!({ "activity_id": "12345" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect("the refusal is in band; the turn must not be abandoned");
    assert_provider_refusal(&resp, "extract_activity_streams");
    Ok(())
}

#[tokio::test]
async fn test_extract_activity_streams_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "extract_activity_streams",
            json!({ "activity_id": "12345" }),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "extract_activity_streams");
    Ok(())
}

// ============================================================================
// list_workout_templates — pure read-only, no provider, no tenant required
// ============================================================================

#[tokio::test]
async fn test_list_workout_templates_happy_path() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "list_workout_templates",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    assert!(
        resp.success,
        "list_workout_templates must succeed: {:?}",
        resp.error
    );
    let result = resp.result.unwrap();
    let count = result["count"].as_u64().expect("count field required");
    assert!(
        count >= 34,
        "expected the 34-file catalogue bank (eight of them families), got {count}"
    );
    let templates = result["templates"].as_array().expect("templates array");
    assert_eq!(templates.len() as u64, count);
    assert_eq!(result["filters"]["detail"].as_str(), Some("summary"));
    assert!(result["filters"]["purpose"].is_null());
    Ok(())
}

#[tokio::test]
async fn test_list_workout_templates_keeps_the_legacy_slugs() -> Result<()> {
    // The six slugs the prescription ledger and the calendar tests were
    // written against still resolve: a file of its own, or a family's alias
    // or preset key since the families absorbed them (carnet#1465).
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "list_workout_templates",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    let result = resp.result.unwrap();
    let rows = result["templates"].as_array().unwrap();
    let mut slugs: Vec<&str> = rows.iter().filter_map(|t| t["slug"].as_str()).collect();
    for row in rows {
        if let Some(aliases) = row["aliases"].as_object() {
            slugs.extend(aliases.keys().map(String::as_str));
        }
        if let Some(presets) = row["presets"].as_array() {
            slugs.extend(presets.iter().filter_map(|p| p["key"].as_str()));
        }
    }
    for legacy in [
        "long_run_z2",
        "threshold_4x8",
        "vo2_5x3",
        "recovery_30min",
        "tempo_progression",
        "sweet_spot_2x20",
    ] {
        assert!(
            slugs.iter().any(|s| s == &legacy),
            "legacy slug '{legacy}' missing from {slugs:?}"
        );
    }
    Ok(())
}

/// Run `list_workout_templates` with `params` and return the template rows.
async fn list_templates(
    executor: &UniversalToolExecutor,
    user_id: Uuid,
    tenant: &str,
    params: Value,
) -> Result<Vec<Value>> {
    let resp = executor
        .execute_tool(make_request(
            "list_workout_templates",
            params,
            user_id,
            Some(tenant),
        ))
        .await?;
    assert!(resp.success, "list_workout_templates: {:?}", resp.error);
    let result = resp.result.unwrap();
    let rows = result["templates"]
        .as_array()
        .expect("templates array")
        .clone();
    assert_eq!(result["count"].as_u64(), Some(rows.len() as u64));
    Ok(rows)
}

#[tokio::test]
async fn test_list_workout_templates_filters_by_purpose() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let rows = list_templates(
        &executor,
        user_id,
        &tenant,
        json!({ "purpose": "vo2max_long" }),
    )
    .await?;
    assert!(
        rows.len() >= 3,
        "expected at least 3 vo2max_long templates, got {}",
        rows.len()
    );
    for row in &rows {
        assert_eq!(
            row["purpose"].as_str(),
            Some("vo2max_long"),
            "every row carries the requested purpose: {row}"
        );
        assert!(
            row["params"]["reps"]["default"].is_u64(),
            "a summary row carries the parameter ranges: {row}"
        );
        assert!(
            row["fit"]["readiness_min"].is_string(),
            "a summary row carries the phase fit: {row}"
        );
        assert_eq!(row["is_compiled_in"].as_bool(), Some(true));
    }
    let slugs: Vec<&str> = rows.iter().filter_map(|r| r["slug"].as_str()).collect();
    assert!(slugs.contains(&"vo2max_4x8"), "{slugs:?}");
    Ok(())
}

#[tokio::test]
async fn test_list_workout_templates_filters_by_phase() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let rows = list_templates(&executor, user_id, &tenant, json!({ "phase": "taper" })).await?;
    assert!(!rows.is_empty(), "expected a non-empty value");
    for row in &rows {
        let phases: Vec<&str> = row["fit"]["phases"]
            .as_array()
            .expect("fit.phases array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            phases.is_empty() || phases.contains(&"taper"),
            "{} does not fit a taper: {phases:?}",
            row["slug"]
        );
    }
    let slugs: Vec<&str> = rows.iter().filter_map(|r| r["slug"].as_str()).collect();
    assert!(slugs.contains(&"race_pace_long"), "{slugs:?}");
    assert!(
        !slugs.contains(&"vo2max_4x8"),
        "4 x 8 fits base, build and peak only: {slugs:?}"
    );

    // The bank itself has more templates than the taper subset.
    let all = list_templates(&executor, user_id, &tenant, json!({})).await?;
    assert!(all.len() > rows.len());
    Ok(())
}

#[tokio::test]
async fn test_list_workout_templates_filters_by_sport() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let rows = list_templates(&executor, user_id, &tenant, json!({ "sport": "swim" })).await?;
    assert!(
        rows.len() >= 2,
        "expected at least 2 swim templates, got {}",
        rows.len()
    );
    for row in &rows {
        let variants: Vec<&str> = row["sport_variants"]
            .as_array()
            .expect("sport_variants array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            row["sport"].as_str() == Some("swim") || variants.contains(&"swim"),
            "{} is not written for swim: sport {} variants {variants:?}",
            row["slug"],
            row["sport"]
        );
    }
    let slugs: Vec<&str> = rows.iter().filter_map(|r| r["slug"].as_str()).collect();
    assert!(slugs.contains(&"swim_css"), "{slugs:?}");
    Ok(())
}

#[test]
fn test_list_workout_templates_speaks_every_purpose_the_kernel_has() {
    // The purpose list the description and the filter quote is the kernel's
    // vocabulary, in its order — a purpose the kernel gains reaches both.
    let names: Vec<&str> = WorkoutPurpose::ALL.iter().map(|p| p.as_str()).collect();
    let listed = names.join(", ");
    assert!(names.contains(&"uphill") && names.contains(&"downhill"));

    let definition = ListWorkoutTemplatesTool.definition();
    assert!(
        definition.description.contains(&format!("({listed})")),
        "the description lists every purpose: {}",
        definition.description
    );
    let filter = definition.input_schema["properties"]["purpose"]["description"]
        .as_str()
        .expect("the purpose filter is described");
    assert!(
        filter.contains(&listed),
        "the filter lists every purpose: {filter}"
    );
}

#[tokio::test]
async fn test_list_workout_templates_filters_the_trail_purposes() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    for (purpose, slug) in [
        ("uphill", "uphill_power_hike"),
        ("downhill", "downhill_repeats"),
    ] {
        let rows =
            list_templates(&executor, user_id, &tenant, json!({ "purpose": purpose })).await?;
        let slugs: Vec<&str> = rows.iter().filter_map(|r| r["slug"].as_str()).collect();
        assert_eq!(
            slugs,
            vec![slug],
            "the bank's one {purpose} session answers the filter"
        );
        assert_eq!(rows[0]["purpose"].as_str(), Some(purpose));
    }
    Ok(())
}

#[tokio::test]
async fn test_list_workout_templates_rejects_an_unknown_purpose() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "list_workout_templates",
            json!({ "purpose": "bogus" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("a purpose outside the vocabulary must be rejected");
    assert_invalid_request(&err, "list_workout_templates");
    let msg = format!("{err:?}");
    assert!(msg.contains("bogus"), "the refusal names the value: {msg}");
    assert!(
        msg.contains("vocabulary") && msg.contains("recovery, endurance"),
        "the refusal names the vocabulary: {msg}"
    );
    Ok(())
}

#[tokio::test]
async fn test_list_workout_templates_full_detail_carries_the_structure() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let summary = list_templates(
        &executor,
        user_id,
        &tenant,
        json!({ "purpose": "vo2max_long" }),
    )
    .await?;
    assert!(summary.iter().all(|row| row.get("structure").is_none()));

    let full = list_templates(
        &executor,
        user_id,
        &tenant,
        json!({ "purpose": "vo2max_long", "detail": "full" }),
    )
    .await?;
    assert_eq!(full.len(), summary.len());
    let four_by_eight = full
        .iter()
        .find(|row| row["slug"].as_str() == Some("vo2max_4x8"))
        .expect("vo2max_4x8 in the full listing");
    let steps = four_by_eight["structure"]
        .as_array()
        .expect("structure array");
    assert!(
        steps.iter().any(|s| s["duration_seconds"].as_u64() == Some(480) && s["repeat"].as_u64() == Some(4)),
        "the 4 x 8 min interval step is in the structure: {steps:?}"
    );
    assert!(four_by_eight["target_zones"]["power_pct_of_ftp"].is_array());
    Ok(())
}

#[tokio::test]
async fn test_list_workout_templates_idempotent() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let first = executor
        .execute_tool(make_request(
            "list_workout_templates",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    let second = executor
        .execute_tool(make_request(
            "list_workout_templates",
            json!({}),
            user_id,
            Some(&tenant),
        ))
        .await?;
    assert_eq!(first.result, second.result, "templates must be stable");
    Ok(())
}

// ============================================================================
// prescribe_workout — argument gating; the push itself is `workout_push_test`
// ============================================================================

#[tokio::test]
async fn test_prescribe_workout_requires_a_writable_calendar() -> Result<()> {
    // The fixture user is Strava-connected, which clears the dispatch
    // chokepoint but gives them no calendar to write to. Intervals.icu is the
    // only provider with a planned-workout write surface, so the tool must say
    // so rather than record a prescription that reaches no one — the exact
    // failure carnet#100 was filed for. The real push, against a stubbed
    // Intervals.icu, is covered in `workout_push_test.rs`.
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let resp = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({
                "template_slug": "long_run_z2",
                "date": "2026-06-15",
            }),
            user_id,
            Some(&tenant),
        ))
        .await;
    let rendered = match resp {
        Ok(response) => {
            assert!(
                !response.success,
                "a prescription with no writable calendar must not report success"
            );
            format!("{:?}", response.error)
        }
        Err(err) => format!("{err:?}"),
    };
    assert!(
        rendered.to_lowercase().contains("intervals"),
        "the refusal must name the account the athlete has to connect; got: {rendered}"
    );
    Ok(())
}

#[tokio::test]
async fn test_prescribe_workout_invalid_slug() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({
                "template_slug": "not_a_real_template",
                "date": "2026-06-15",
            }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("unknown template slug must be rejected");
    // A slug is resolved against the catalogue and then this athlete's own
    // saved sessions; matching neither is AppError::not_found, which the
    // executor maps to ProtocolError::InternalError. Either error variant
    // proves the tool rejected the bad slug instead of writing a phantom row.
    let msg = format!("{err:?}");
    assert!(
        msg.contains("not_a_real_template") || msg.contains("not found"),
        "expected slug-not-found error, got {msg}"
    );
    Ok(())
}

#[tokio::test]
async fn test_prescribe_workout_missing_date() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({ "template_slug": "long_run_z2" }),
            user_id,
            Some(&tenant),
        ))
        .await
        .expect_err("missing date must be rejected");
    assert_invalid_request(&err, "prescribe_workout");
    Ok(())
}

#[tokio::test]
async fn test_prescribe_workout_resolves_a_catalogue_slug_through_the_registry() -> Result<()> {
    // `vo2max_4x8` is a catalogue template with no row in this athlete's
    // saved sessions, so the only way the tool can get past slug resolution
    // to the calendar refusal is by reading the registry. The fixture has no
    // Intervals.icu, so the refusal it must reach is the calendar one — never
    // "no workout template".
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;
    let tenant_id = TenantId::parse_str(&tenant)?;

    let in_registry = executor
        .resources
        .training_catalogue()
        .workout("vo2max_4x8")
        .expect("the registry carries vo2max_4x8");
    assert_eq!(in_registry.purpose, WorkoutPurpose::Vo2maxLong);
    let own = executor
        .resources
        .repos()
        .workout_templates
        .get_user_workout_template(tenant_id, user_id, "vo2max_4x8")
        .await?;
    assert!(
        own.is_none(),
        "the athlete has no saved session under that slug"
    );

    let resp = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({ "template_slug": "vo2max_4x8", "date": "2026-06-15" }),
            user_id,
            Some(&tenant),
        ))
        .await;
    let rendered = match resp {
        Ok(response) => {
            assert!(!response.success, "no calendar, no success");
            format!("{:?}", response.error)
        }
        Err(err) => format!("{err:?}"),
    };
    assert!(
        rendered.to_lowercase().contains("intervals"),
        "resolution passed and the calendar refusal was reached; got: {rendered}"
    );
    assert!(
        !rendered.contains("no workout template"),
        "the catalogue slug must resolve: {rendered}"
    );
    Ok(())
}

#[tokio::test]
async fn test_prescribe_workout_stores_an_inline_session_with_its_purpose() -> Result<()> {
    // An inline session is stored as the athlete's own template before the
    // calendar is reached, so the row exists even though the push is refused.
    let executor = create_endurance_test_executor().await?;
    let (user_id, tenant) = create_connected_test_user(&executor).await?;
    let tenant_id = TenantId::parse_str(&tenant)?;
    let steps = json!([
        { "label": "Warm-up", "duration_seconds": 600, "target_zone": "Z1" },
        { "label": "Sweet spot", "duration_seconds": 900, "target_zone": "sweet spot", "repeat": 2 },
        { "label": "Cool-down", "duration_seconds": 600, "target_zone": "Z1" }
    ]);

    let named = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({
                "date": "2026-06-15",
                "session": {
                    "name": "Sweet spot 2 x 15",
                    "sport": "ride",
                    "intensity_distribution": "threshold",
                    "purpose": "sweet_spot",
                    "structure": steps,
                }
            }),
            user_id,
            Some(&tenant),
        ))
        .await;
    assert!(
        !matches!(&named, Ok(response) if response.success),
        "no calendar, no success"
    );
    let stored = executor
        .resources
        .repos()
        .workout_templates
        .get_user_workout_template(tenant_id, user_id, "sweet_spot_2_x_15")
        .await?
        .expect("the inline session is stored under its slug");
    assert_eq!(
        stored.purpose,
        WorkoutPurpose::SweetSpot,
        "the named purpose is stored"
    );
    assert_eq!(
        stored.fit.readiness_min,
        ReadinessLevel::P2,
        "threshold work needs p2"
    );
    assert_eq!(stored.duration_minutes, 50);
    assert_eq!(stored.structure.len(), 3);
    assert!(!stored.is_compiled_in);

    // Without a purpose the distribution decides it.
    let inline = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({
                "date": "2026-06-16",
                "session": {
                    "name": "Cruise intervals",
                    "sport": "run",
                    "intensity_distribution": "threshold",
                    "structure": steps,
                }
            }),
            user_id,
            Some(&tenant),
        ))
        .await;
    assert!(
        !matches!(&inline, Ok(response) if response.success),
        "no calendar, no success"
    );
    let defaulted = executor
        .resources
        .repos()
        .workout_templates
        .get_user_workout_template(tenant_id, user_id, "cruise_intervals")
        .await?
        .expect("the second inline session is stored");
    assert_eq!(
        defaulted.purpose,
        WorkoutPurpose::Threshold,
        "purpose follows the distribution"
    );
    assert!(
        defaulted.fit.phases.is_empty(),
        "an inline session fits any phase: {:?}",
        defaulted.fit.phases
    );
    Ok(())
}

#[tokio::test]
async fn test_prescribe_workout_rejects_no_tenant() -> Result<()> {
    let executor = create_endurance_test_executor().await?;
    let (user_id, _tenant) = create_connected_test_user(&executor).await?;

    let err = executor
        .execute_tool(make_request(
            "prescribe_workout",
            json!({
                "template_slug": "long_run_z2",
                "date": "2026-06-15",
            }),
            user_id,
            None,
        ))
        .await
        .expect_err("no-tenant call must be rejected");
    assert_invalid_request(&err, "prescribe_workout");
    Ok(())
}
