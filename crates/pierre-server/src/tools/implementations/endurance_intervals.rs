// ABOUTME: Endurance Phase 3 MCP tools — export_intervals + export_routes + extract_activity_streams
// ABOUTME: Mirrors the per-activity intervals.json + routes.json + raw stream extraction endpoints
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_barrage::Stream;
use pierre_providers::ai_scope;
use pierre_providers::core::stream_sample_count;
use pierre_tool_runtime::annotations::{annotations, Effect, Reach};
use pierre_tool_runtime::read_subject::DataClass;
use pierre_tool_runtime::tool_data::ToolData;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_arpenteur::terrain::{
    build_route_summary_from_streams, route_summary_from_cache, stream_route_identity, RouteSummary,
};
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_core::models::{Activity, TenantId};
use pierre_fitness_compute::intervals::build_intervals;
use serde::Serialize;
use serde_json::Value;

use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::models::TimeSeriesData;
use pierre_core::transport::Transport;
use pierre_fitness_compute::intervals::IntervalsExport;
use pierre_mcp_schema::{JsonSchema, PropertySchema};
use pierre_tool_runtime::context::{scoped_read_subject, ToolExecutionContext};
use pierre_tool_runtime::conversions::{
    answers_with, ok_typed, tool_definition, tool_result_to_response,
};
use pierre_tool_runtime::protocol::provider_helpers::{
    elected_source, fetch_activity_from_provider,
};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::security::RuntimeTool;
use pierre_tools_core::ToolResult;

/// What `extract_activity_streams` answers with.
///
/// The provider's raw series, unaggregated. `sample_count` is on the wire
/// beside them because the series can be long and a caller deciding whether
/// to ask for it at all should not have to receive it first to find out.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ActivityStreamsResult {
    /// The activity these came from.
    pub activity_id: String,
    /// How many samples each series carries.
    pub sample_count: usize,
    /// Heart rate, power, cadence, speed and altitude as recorded, the provider's
    /// own `grade_smooth` and `moving` where it computed them, and the GPS
    /// track inside the Dravr app only; a missed sample is a gap (`null`),
    /// never a value.
    pub streams: TimeSeriesData,
}

fn require_tenant(context: &ToolExecutionContext) -> AppResult<TenantId> {
    context.tenant_id.map(TenantId::from_uuid).ok_or_else(|| {
        AppError::new(
            ErrorCode::AuthInvalid,
            "Endurance intervals/routes tools require an active tenant context",
        )
    })
}

fn activity_id_arg(args: &Value) -> AppResult<String> {
    args.get("activity_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| AppError::invalid_input("activity_id is required"))
}

/// Fetch ONE activity by id through the shared single-activity helper.
///
/// A single `get_activity_with_streams` round trip replaces the previous
/// 200-activity list scan: 200× cheaper, reaches activities older than the
/// recent window, and on providers with a real detail endpoint (Strava,
/// Garmin) it carries laps/splits the list rows never had.
async fn fetch_activity(
    resources: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: uuid::Uuid,
    activity_id: &str,
) -> AppResult<Activity> {
    let provider_name = elected_source(resources, user_id, Some(tenant_id))
        .await?
        .ok_or_else(AppError::no_provider_connected)?;
    let tenant_str = tenant_id.to_string();
    fetch_activity_from_provider(
        resources,
        user_id,
        &provider_name,
        Some(tenant_str.as_str()),
        activity_id,
    )
    .await
}

fn activity_id_schema() -> JsonSchema {
    let mut properties = HashMap::new();
    properties.insert(
        "activity_id".to_owned(),
        PropertySchema {
            property_type: "string".to_owned(),
            description: Some("Provider activity id, as a string (e.g. a Strava id).".to_owned()),
            ..Default::default()
        },
    );
    JsonSchema {
        schema_type: "object".to_owned(),
        properties: Some(properties.into_iter().collect()),
        required: Some(vec!["activity_id".to_owned()]),
        ..Default::default()
    }
}

/// `export_intervals` — Endurance per-lap interval shape for an activity.
#[derive(Debug)]
pub struct ExportIntervalsTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ExportIntervalsTool {
    fn definition(&self) -> Tool {
        let schema = activity_id_schema();
        answers_with::<IntervalsExport>(tool_definition(
            "export_intervals",
            "Export the Endurance 'intervals.json' shape for one activity, e.g. a \
             tempo/threshold/VO2max workout — one row per lap with avg HR, normalized power, \
             intensity factor and decoupling. An activity without laps returns one interval \
             covering the whole session.",
            schema,
            annotations(
                "Export activity intervals",
                Effect::ReadOnly,
                Reach::Internal,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::REQUIRES_PROVIDER
            | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let tenant_id = require_tenant(&context)?;
            let user_id = context.user_id;
            let activity_id = activity_id_arg(&args)?;
            let activity =
                fetch_activity(&context.resources, tenant_id, user_id, &activity_id).await?;
            let physiology = context
                .resources
                .repos()
                .user_physiological_profile
                .get_user_physiological_profile(tenant_id, user_id)
                .await?
                // A profile written from first-party-only data is withheld from an
                // external caller (carnet#769).
                .filter(ai_scope::admit_profile);
            let ftp_watts = physiology.as_ref().and_then(|p| p.ftp_watts);
            let intervals = build_intervals(
                &activity,
                ftp_watts,
                &context.resources.cageux_config().algorithms,
            );
            let payload = serde_json::to_value(&intervals)
                .map_err(|e| AppError::internal(format!("serialize intervals: {e}")))?;
            Ok(ToolResult::ok(payload))
        }
        .await;
        tool_result_to_response(result)
    }
}

/// `export_routes` — GPX terrain + climbs for an activity.
#[derive(Debug)]
pub struct ExportRoutesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ExportRoutesTool {
    fn definition(&self) -> Tool {
        let schema = activity_id_schema();
        answers_with::<RouteSummary>(tool_definition(
            "export_routes",
            "Export the Endurance 'routes.json' shape for one activity — GPX-derived terrain \
             mix (flat/rolling/climb/steep), elevation gain/loss and climb segments with a \
             climb category. Requires lat/lon and altitude in the activity stream.",
            schema,
            annotations("Export routes", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::REQUIRES_PROVIDER
            | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let tenant_id = require_tenant(&context)?;
            let user_id = context.user_id;
            let activity_id = activity_id_arg(&args)?;
            let activity =
                fetch_activity(&context.resources, tenant_id, user_id, &activity_id).await?;
            // Streams arrive via get_activity_with_streams from Strava,
            // Intervals.icu, Wahoo, uploaded files, the Garmin API (the samples
            // its activity details or FIT file pushed, stored in
            // activity_streams; an activity whose details have not arrived has
            // none yet) and signed-in sessions (except TrainingPeaks). WHOOP serves no
            // per-sample data upstream, so this branch always fires there.
            // LIMITATION(registre#859): Terra samples are parsed then dropped.
            // LIMITATION(registre#509): COROS has no sample source wired.
            let stream = activity.time_series_data().ok_or_else(|| {
                AppError::not_found("activity has no GPS stream — terrain unavailable")
            })?;
            let coords = stream
                .gps_coordinates
                .as_ref()
                .ok_or_else(|| AppError::not_found("activity stream has no gps_coordinates"))?;
            let altitudes = stream
                .altitude
                .as_ref()
                .ok_or_else(|| AppError::not_found("activity stream has no altitude"))?;
            // Warm-cache path: the stream's cache identity (hash + point
            // count) is computable without the terrain/climb analysis, so a
            // matching `route_summaries` row serves the stored summary and
            // skips the analysis and the write.
            let (gpx_hash, point_count) =
                stream_route_identity(coords, altitudes).ok_or_else(|| {
                    AppError::not_found(
                        "activity stream has fewer than 2 paired GPS+altitude points",
                    )
                })?;
            if let Some((terrain_json, climbs_json)) = context
                .resources
                .repos()
                .route_summaries
                .get_route_summary(tenant_id, user_id, &activity_id, &gpx_hash)
                .await?
            {
                // A stored row that no longer deserializes (the summary shape
                // has evolved since it was written) is a cache miss: recompute
                // below and the upsert overwrites the stale row.
                if let Some(summary) =
                    route_summary_from_cache(&gpx_hash, point_count, &terrain_json, &climbs_json)
                {
                    let payload = serde_json::to_value(&summary)
                        .map_err(|e| AppError::internal(format!("serialize route summary: {e}")))?;
                    return Ok(ToolResult::ok(payload));
                }
                tracing::warn!(
                    %activity_id,
                    "cached route summary no longer deserializes; recomputing"
                );
            }
            let summary = build_route_summary_from_streams(coords, altitudes).ok_or_else(|| {
                AppError::invalid_input(
                    "activity stream produced a route summary with non-finite metrics",
                )
            })?;
            // A coach's read of a coached athlete writes nothing on the
            // athlete's account: the summary is answered, never stored for
            // them (carnet#1387).
            if scoped_read_subject().is_none() {
                let terrain_json = serde_json::to_string(&summary.terrain)
                    .map_err(|e| AppError::internal(format!("serialize terrain: {e}")))?;
                let climbs_json = serde_json::to_string(&summary.climbs)
                    .map_err(|e| AppError::internal(format!("serialize climbs: {e}")))?;
                context
                    .resources
                    .repos()
                    .route_summaries
                    .upsert_route_summary(
                        tenant_id,
                        user_id,
                        &activity_id,
                        &summary.gpx_hash,
                        &terrain_json,
                        &climbs_json,
                    )
                    .await?;
            }
            let payload = serde_json::to_value(&summary)
                .map_err(|e| AppError::internal(format!("serialize route summary: {e}")))?;
            Ok(ToolResult::ok(payload))
        }
        .await;
        tool_result_to_response(result)
    }
}

/// `extract_activity_streams` — surface raw HR / power / cadence / altitude
/// per-second arrays for downstream analysis, and the GPS track to Dravr's own
/// surfaces only.
#[derive(Debug)]
pub struct ExtractActivityStreamsTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for ExtractActivityStreamsTool {
    fn definition(&self) -> Tool {
        let schema = activity_id_schema();
        answers_with::<ActivityStreamsResult>(tool_definition(
            "extract_activity_streams",
            "Return one activity's raw per-second streams — heart_rate (bpm), power (watts), \
             cadence (rpm/spm), speed (m/s) and altitude (m), plus, when the Strava source \
             serves them, grade_smooth (road grade %, + uphill) and moving (true while in \
             motion). gps_coordinates (lat/lon pairs) is returned only inside the Dravr app, \
             not over MCP or A2A. A stream the provider didn't record is omitted; a sample the \
             sensor missed is null, not a reading of 0. export_intervals and export_routes \
             give the same activity's interval and terrain summaries.",
            schema,
            annotations(
                "Extract activity streams",
                Effect::ReadOnly,
                Reach::Internal,
            ),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::REQUIRES_PROVIDER
            | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            let tenant_id = require_tenant(&context)?;
            let user_id = context.user_id;
            let activity_id = activity_id_arg(&args)?;
            let activity =
                fetch_activity(&context.resources, tenant_id, user_id, &activity_id).await?;
            // Streams arrive via get_activity_with_streams from Strava,
            // Intervals.icu, Wahoo, uploaded files, the Garmin API (the samples
            // its activity details or FIT file pushed, stored in
            // activity_streams; an activity whose details have not arrived has
            // none yet) and signed-in sessions (except TrainingPeaks). WHOOP serves no
            // per-sample data upstream, so this branch always fires there.
            // LIMITATION(registre#859): Terra samples are parsed then dropped.
            // LIMITATION(registre#509): COROS has no sample source wired.
            let stream = activity
                .time_series_data()
                .ok_or_else(|| AppError::not_found("activity has no time-series data"))?;
            let mut streams = stream.clone();
            // The GPS channel is every recorded point, door to door. In the
            // app it becomes the route map the athlete sees; it never leaves
            // Dravr as the provider recorded it. A call that declared no
            // transport is external, like any other.
            if !ai_scope::declared_transport().is_some_and(Transport::is_first_party) {
                streams.gps_coordinates = None;
            }
            ok_typed(
                "extract_activity_streams",
                ActivityStreamsResult {
                    activity_id: activity_id.clone(),
                    sample_count: stream_sample_count(stream),
                    streams,
                },
            )
        }
        .await;
        tool_result_to_response(result)
    }
}

/// Build the Endurance intervals/routes tool list for registry registration.
#[must_use]
pub fn create_endurance_intervals_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(ExportIntervalsTool),
        Box::new(ExportRoutesTool),
        Box::new(ExtractActivityStreamsTool),
    ]
}

// Guardian security classifications (see `pierre_tool_runtime::security`). These
// tools export the activity intervals/routes of the athlete the call reads — the
// caller, or a coached athlete for a coach's read — internal, no egress.
pierre_tool_runtime::declare_security!(
    ExportIntervalsTool => empty; export,
    reads: ToolData::of(DataClass::Training, &[Stream::Workout, Stream::WorkoutRaw])
        .with_beyond_activities(),
);
pierre_tool_runtime::declare_security!(
    ExportRoutesTool => empty; export,
    reads: ToolData::of(DataClass::Training, &[Stream::WorkoutRoute]),
);
pierre_tool_runtime::declare_security!(
    ExtractActivityStreamsTool => empty,
    reads: ToolData::of(DataClass::Training, &[Stream::Workout, Stream::WorkoutRaw]),
);
