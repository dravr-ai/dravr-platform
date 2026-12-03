// ABOUTME: Data access tools implementing the McpTool trait directly.
// ABOUTME: Inlines handler bodies for stored health-data queries; bridges fitness_api handlers.
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Data Access Tools
//!
//! This module contains tools for accessing fitness data:
//! - `GetActivitiesTool` - Retrieve user activities with filtering and pagination
//! - `GetAthleteTool` - Get athlete profile information
//! - `GetStatsTool` - Get aggregated activity statistics
//! - `GetPlannedWorkoutsTool` - Read the workouts a provider's calendar plans
//! - `GetSleepSessionsTool` - Query stored sleep sessions
//! - `GetRecoveryMetricsTool` - Query stored recovery and readiness metrics
//! - `GetHealthSnapshotsTool` - Query stored health snapshots (body composition, vitals)
//! - `ListDataSourcesTool` - List connected data sources (devices and providers)
//! - `GetHeartRateSeriesTool` - Query stored intraday heart rate and HRV series
//! - `GetSegmentHistoryTool` - Every effort the athlete made on one segment
//! - `QueryActivitiesTool` - Counts, sums and breakdowns of the athlete's workouts
//!
//! Stored-data tools (sleep sessions, recovery metrics, health snapshots, data
//! sources) execute their query bodies inline, as do the store's counts
//! (`get_stats`, `query_activities`). Provider-API tools (activities,
//! athlete) bridge into the shared `fitness_api` handlers because those
//! handlers are also called directly from the chat pipeline prefetch stage.

use crate::read_subject::DataClass;
use crate::tool_data::ToolData;
use dravr_barrage::Stream;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::coverage::{Completeness, IncompleteReason};
use pierre_core::models::{Activity, RefreshConfig, TenantId};
use serde_json::{json, Value};
use tracing::{debug, field, info, Span};

use pierre_cache::{CacheKey, CacheResource};
use uuid::Uuid;

use crate::activity_backfill::{
    backfill_inline_and_serve, is_historical_backfill_window, provider_tenant_id_str,
    spawn_activity_backfill, ActivityBackfillJob, InlineHistoricalServe,
};
use crate::activity_detail_store::{listed_key, store_detail, stored_served_rows};
use crate::activity_fetch::budgeted_read::{
    read_live_window_within_budget, BudgetedRead, OwnedLiveRead,
};
use crate::activity_fetch::sync_verdict::{HeadRead, HeadVerdict, LiveRead};
use crate::activity_fetch::uploads::{resolve_with_own_copies, user_provided_rows};
use crate::activity_fetch::{
    maybe_merge_other_connections, read_live_window, serve_covered_history, serve_stale_activities,
    sort_activities, touch_connection_used, StaleReason,
};
use crate::activity_query::ServedList;
use crate::capabilities::PROVIDER_READ;
use crate::context::ToolExecutionContext;
use crate::conversions::{ok_typed, tool_result_to_response};
use crate::implementations::activities_definition::get_activities_definition;
use crate::implementations::activities_output::{BackfillPlaceholder, GetActivitiesResult};
use crate::implementations::activity_detail_promotion::{
    effective_mode, promote_to_detail, DetailPlan,
};
use crate::implementations::activity_query::QueryActivitiesTool;
use crate::implementations::athlete_stats::{GetAthleteTool, GetStatsTool};
use crate::implementations::continuous_series::GetHeartRateSeriesTool;
use crate::implementations::data_helpers::{
    attach_caveats, backfill_placeholder_message, historical_backfill_fetch_limit,
    historical_window_read_limit, log_failed_live_read, pagination_has_more, read_paused_note,
    response_cache_eligible, serve_in_place, serve_refused_read, window_fetch_limit, AskedWindow,
    PrimaryStandIn, WindowCount, HISTORICAL_COVERAGE_BOUND_SECS,
};
use crate::implementations::fitness_support::{
    activity_matches_sport, build_activities_success_response, cache_activities_result,
    filter_activities_by_sport_type, try_get_cached_activities, ActivitiesResponseParams,
    AnalysisType, CachedActivitiesParams, CachedDetail, PaginationInfo,
};
use crate::implementations::handler_bridge;
use crate::implementations::health_records::GetHealthRecordsTool;
use crate::implementations::planned_workouts::GetPlannedWorkoutsTool;
use crate::implementations::segments::GetSegmentHistoryTool;
use crate::implementations::stored_data::{
    GetHealthSnapshotsTool, GetRecoveryMetricsTool, GetSleepSessionsTool, ListDataSourcesTool,
};
use crate::protocol::{auth_required_provider, UniversalExecutor};
use crate::runtime::ToolRuntime;
use crate::security::RuntimeTool;
use dravr_cageux::physiological_constants::api_limits::{
    safe_limit_json_detailed, safe_limit_json_summary, safe_limit_toon_detailed,
    safe_limit_toon_summary, DEFAULT_ACTIVITY_LIMIT_U32, MAX_ACTIVITY_LIMIT,
};
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::config::fitness::{EXPENSIVE_DETAIL_PROMOTION_BUDGET, EXPLICIT_DETAIL_CAP};
use pierre_core::constants::oauth_providers;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::connection_needs_reauth;
use pierre_database::repositories::BackfillJobKind;
use pierre_fitness_compute::weather_cache_adapter::WeatherCacheRepoAdapter;
use pierre_formatters::OutputFormat;
use pierre_providers::ai_scope;
use pierre_providers::backend_resolver;
use pierre_providers::core::ActivityQueryParams;
use pierre_providers::deduplication::FragmentReport;
use pierre_providers::spi::ProviderCapabilities;
use pierre_services::locale::user_locale as stored_locale;
use pierre_services::weather_backfill::WeatherBackfill;
use pierre_tools_core::ToolResult;

/// Tool for retrieving user activities from fitness providers.
///
/// Supports filtering by sport type, date ranges, pagination, and
/// different output modes (summary/detailed) and formats (json/toon).
#[derive(Debug)]
pub struct GetActivitiesTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetActivitiesTool {
    fn definition(&self) -> Tool {
        get_activities_definition()
    }

    fn capabilities(&self) -> ToolCapabilities {
        PROVIDER_READ
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        let result: AppResult<ToolResult> = async move {
            // Provider arg is optional — when omitted, fall back to the user's
            // configured default. Use the resolved name for both span and log
            // rather than the raw arg string.
            let provider_name = match resolve_with_own_copies(&args, &context).await {
                Ok(p) => p,
                Err(result) => return Ok(result),
            };

            // Canonicalize to the backend that actually serves this user so an LLM
            // echoing "garmin" as an explicit arg and the stored connection
            // "sciotte_garmin" collapse to ONE provider key. They name the same
            // provider, but keying the durable cache, the backfill-coverage gate,
            // and the completion push on the raw name split them into parallel keys
            // that never saw each other — every historical re-ask re-backfilled and
            // never served or pushed. Strava was immune only because its name
            // equals its backend; this gives every mirror provider the same
            // single-key pipeline. `display_provider` recovers the user-facing name
            // ("garmin") for any copy the user or LLM sees.
            let provider_name = backend_resolver::resolve_backend(
                context.resources.repos(),
                context.user_id,
                context.tenant_id.map(TenantId::from_uuid),
                &provider_name,
            )
            .await;
            let display_provider = backend_resolver::user_facing_name(&provider_name).to_owned();

            let span = Span::current();
            span.record("provider", field::display(&provider_name));
            if let Some(tenant_id) = context.tenant_id {
                span.record("tenant_id", field::display(&tenant_id));
            }

            // notify: chat-triggered fetch of activities from a fitness provider.
            // The LLM invoking this tool counts as user_initiated — the user
            // asked the question that prompted the tool call.
            info!(
                target: "notify",
                event = "provider.fetch_started",
                provider = %provider_name,
                trigger = "user_initiated",
                "fetching activities from provider"
            );

            // Mode/format determine the safe default limit. Detail does not
            // hang on the mode: the last fourteen days are always detailed,
            // and `mode=detailed` details the older rows too, up to its cap.
            let mode = args
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("summary");

            let analysis_type = args
                .get("analysis_type")
                .and_then(Value::as_str)
                .map_or_else(AnalysisType::default, |s| match s {
                    "weekly_summary" => AnalysisType::WeeklySummary,
                    "trend_analysis" => AnalysisType::TrendAnalysis,
                    "race_preparation" => AnalysisType::RacePreparation,
                    "recovery_assessment" => AnalysisType::RecoveryAssessment,
                    _ => AnalysisType::GeneralOverview,
                });

            let output_format = args
                .get("format")
                .and_then(Value::as_str)
                .map_or(OutputFormat::Json, OutputFormat::from_str_param);

            // Format-aware safe defaults — prevent LLM context overflow when
            // `limit` is not specified. Tunable via SAFE_LIMIT_* env vars.
            let format_aware_default = match (output_format, mode) {
                (OutputFormat::Toon, "summary") => safe_limit_toon_summary(),
                (OutputFormat::Toon, _) => safe_limit_toon_detailed(),
                (OutputFormat::Json, "summary") => safe_limit_json_summary(),
                (OutputFormat::Json, _) => safe_limit_json_detailed(),
            };

            let user_limit = args.get("limit").and_then(Value::as_u64);
            let limit = user_limit
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(format_aware_default)
                .clamp(1, MAX_ACTIVITY_LIMIT);

            // Optional offset — MCP clients may send numbers as floats
            // (e.g. 100.0 instead of 100), accept both.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let offset = args.get("offset").and_then(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .or_else(|| v.as_f64().map(|f| f as usize))
            });

            // Optional before/after timestamps for time-based filtering. We do
            // NOT apply a default `after` — Strava silently flips ordering to
            // oldest-first when only `after` is set; pairing with `before=now`
            // upstream keeps the default newest-first behaviour.
            let before = args.get("before").and_then(Value::as_i64);
            let after = args.get("after").and_then(Value::as_i64);

            let sport_type_filter = args
                .get("sport_type")
                .and_then(Value::as_str)
                .map(str::to_owned);

            // Optional ordering of the returned list, applied BEFORE the display
            // limit so the truncated set reflects the user's "longest/oldest/…"
            // ask. Defaults to newest-first (`date_desc`), the historical
            // behaviour. The same order flows into both the structured array and
            // the rendered `activity_list` prose (see `sort_activities`).
            let sort_by = args
                .get("sort_by")
                .and_then(Value::as_str)
                .map_or_else(|| "date_desc".to_owned(), str::to_owned);

            // A window bounded on both ends is read whole; `limit` only bounds
            // what is shown (see `window_fetch_limit`).
            let fetch_limit = window_fetch_limit(limit, after, before, offset);
            let query_params = ActivityQueryParams {
                limit: Some(fetch_limit),
                offset,
                before,
                after,
            };

            // Tenant ID strings for cache keys and downstream metadata.
            let tenant_uuid = context.tenant_id.unwrap_or_else(Uuid::nil);
            let tenant_id = TenantId::from_uuid(tenant_uuid);
            let tenant_id_str = provider_tenant_id_str(tenant_id);

            // ── Activity read model: three layers, two read paths — NOT three
            //    caches of the same data. (A tempting misread is "the response cache
            //    is redundant over the durable store, delete it" — it is load-bearing;
            //    see why below.) ────────────────────────────────────────────────────
            //
            //  1. CacheKey response cache — `context.resources.cache()`, the
            //     pierre-cache `Cache`: in-memory OR Redis per `REDIS_URL`. dev/prod
            //     run Redis, so it is SHARED across replicas and survives a redeploy —
            //     a TTL'd entry serves a freshly-rolled revision (TTL governs it, not
            //     the revision). Stores the raw `Vec<Activity>` keyed by (tenant, user,
            //     provider, page, before, after, sport_type) and re-runs
            //     `build_activities_success_response` per hit, so weather/mode/format
            //     stay fresh (no "stale formatted response" — only normal TTL age).
            //     Read on the RECENT path just below; on a MISS the recent path does a
            //     LIVE provider fetch — for a session-read mirror a full ~tens-of-seconds Chrome
            //     session read. This is the ONLY read-cache between a recent coaching
            //     turn and that read; a miss is a near-free `get -> None`, a hit saves
            //     the read (asymmetric payoff — low hit-rate does not mean low value).
            //
            //  2. Durable `activity_cache` (SQL rows) — the persistent store. Read
            //     ONLY in the historical branch (`read_cached_window`), written-through
            //     on the recent path. It does NOT backstop the recent read path, so it
            //     is not interchangeable with layer 1.
            //
            //  3. `activity_backfill_coverage` (SQL) — completeness signal ("is this
            //     deep window whole, or just its recent slice?"), read in the
            //     historical branch. The only defensible consolidation here is folding
            //     this into `activity_cache` as a per-window marker (2 tables -> 1) —
            //     not removing layer 1.
            //
            //  Recent window      -> layer 1 -> (miss) live provider fetch.
            //  Historical `after` -> the gate below: layers 2 + 3, coverage-aware.
            //
            // Cache key includes time filters to prevent stale-window hits.
            // Safe: limit is bounded by MAX_ACTIVITY_LIMIT which fits in u32.
            let per_page = u32::try_from(limit).unwrap_or(DEFAULT_ACTIVITY_LIMIT_U32);
            let offset_val = offset.unwrap_or(0);
            #[allow(clippy::cast_possible_truncation)]
            let page = if offset_val > 0 {
                (offset_val / limit + 1) as u32
            } else {
                1
            };
            let cache_key = CacheKey::new(
                tenant_id,
                context.user_id,
                provider_name.clone(),
                CacheResource::ActivityList {
                    page,
                    per_page,
                    before,
                    after,
                    sport_type: sport_type_filter.clone(),
                },
            );

            let create_pagination =
                |returned_count: usize, window_total: usize, provider_filled_page: bool| {
                    PaginationInfo {
                        offset: offset.unwrap_or(0),
                        limit,
                        returned_count,
                        has_more: pagination_has_more(
                            returned_count,
                            window_total,
                            provider_filled_page,
                        ),
                    }
                };

            // Every activity of the last fourteen days reaches the model with
            // its detail (D1, 2026-11-10), and `mode=detailed` adds the older
            // rows up to its cap. A detail read once is stored and served from
            // the cache from then on, so a turn pays a provider read only for
            // an activity no earlier turn read.
            //
            // Reads are bounded by what a round-trip costs on THIS provider.
            // On an HTTP API a detail fetch is milliseconds; on a
            // headless-browser provider it is a full page navigation. A live
            // 2026-08-12 Telegram turn returned its list in 37s and then spent
            // 3m41s reading 30 detail pages one at a time — 4m37s for an
            // answer the list already supported. The list is newest-first, so
            // a rationed budget spends itself on the activities an agent
            // reasons about ("hier", "ma dernière sortie"); what it leaves is
            // read on a later turn.
            let detail_is_cheap = context
                .resources
                .provider_registry()
                .get_descriptor(&provider_name)
                .is_some_and(|d| {
                    d.capabilities()
                        .contains(ProviderCapabilities::CHEAP_ACTIVITY_DETAIL)
                });
            let detail_read_budget = if detail_is_cheap {
                EXPLICIT_DETAIL_CAP
            } else {
                EXPENSIVE_DETAIL_PROMOTION_BUDGET
            };
            let detail_window_start = DetailPlan::window_start(Timestamp::now());
            let explicit_detail_cap = (mode == "detailed").then_some(detail_read_budget);

            // The temperature backfill, built once per request — both cache
            // and live response paths reuse it. None when the deployment's
            // weather configuration turns it off or selects no working vendor.
            let weather_backfill = WeatherBackfill::for_deployment(
                context.resources.weather(),
                Arc::new(WeatherCacheRepoAdapter::new(
                    context.resources.repos().weather_cache.clone(),
                )),
            );

            let cache = context.resources.cache();

            // Resolve the user's IANA timezone once so activity start times can be
            // rendered in local time for display (start_date stays UTC for stable
            // windowing/sorting). Best effort: any lookup failure or unset timezone
            // falls back to UTC only. Used by both the cached and fresh paths.
            let user_global = context
                .resources
                .repos()
                .users
                .get_global(context.user_id)
                .await
                .ok()
                .flatten();
            let user_timezone = user_global.as_ref().and_then(|u| u.timezone.clone());
            // The list is athlete-visible beside the reply: the turn's language,
            // else the stored locale (`render_locale`'s rule, on the row read here).
            let user_locale = context
                .turn_locale
                .clone()
                .unwrap_or_else(|| stored_locale(user_global.as_ref()));

            // A deep historical `after` must reach the coverage-aware gate below,
            // never a cached response. The gate reads the durable window + backfill
            // coverage and re-reads a stale/partial slice; a CacheKey response
            // (shared across replicas, TTL'd) would short-circuit that and keep
            // serving the old slice even after the coverage was purged (the "2022
            // stuck at Jul–Dec after the coverage purge" bug). The gate still serves
            // covered windows from the durable cache, so this costs no extra read.
            let is_historical = after.is_some_and(is_historical_backfill_window);

            // An external call neither reads nor writes the response cache
            // (carnet#724). A cached list is merged across providers and keeps
            // no record of which fields came from which recording, so replaying
            // a first-party call's list could carry a first-party-only
            // provider's values on a permitted row; and a list stored by an
            // external call would under-serve the athlete's own surfaces.
            let served_externally = ai_scope::exposure().is_some_and(|gate| gate.external);

            // An explicit `provider` argument pins the ask to ONE source — the
            // same rule `maybe_merge_other_connections` follows. A pinned
            // provider that cannot authenticate stays the whole answer:
            // substituting another connection would answer a question the
            // athlete did not ask.
            let provider_pinned = args
                .get("provider")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());

            // Cache hit short-circuits the auth+fetch round-trip. The cached
            // list is the summaries; the hit details the recent window from
            // the stored details, without a provider read. Skipped for an
            // explicit `mode=detailed` (it reads older rows' detail from the
            // provider) and for a historical window (it must route through the
            // gate, not a stale cached response).
            if !served_externally
                && response_cache_eligible(
                    explicit_detail_cap.is_some(),
                    is_historical,
                    sort_by != "date_desc",
                )
            {
                if let Some(mut cached_response) =
                    try_get_cached_activities(CachedActivitiesParams {
                        cache,
                        runtime: &context.resources,
                        policies: context.resources.provider_registry().as_ref(),
                        cache_key: &cache_key,
                        user_uuid: context.user_id,
                        tenant_id: tenant_id_str.clone(),
                        provider_name: &provider_name,
                        mode,
                        output_format,
                        limit,
                        fetch_limit,
                        offset: offset.unwrap_or(0),
                        analysis_type,
                        weather_backfill: weather_backfill.clone(),
                        user_timezone: user_timezone.clone(),
                        locale: user_locale.clone(),
                        asked: AskedWindow { after, before },
                        pinned: provider_pinned.then_some(provider_name.as_str()),
                        sport_type: sport_type_filter.as_deref(),
                        detail: CachedDetail {
                            repos: context.resources.repos(),
                            tenant_id,
                            window_start: detail_window_start,
                            serving: &provider_name,
                            provider_names: &[provider_name.as_str(), display_provider.as_str()],
                        },
                    })
                    .await
                {
                    // Rows cached before the connection died say so too.
                    let payload = cached_response.result.as_mut();
                    attach_caveats(&context, payload, &provider_name, None).await;
                    return handler_bridge::map_universal_response(
                        "get_activities",
                        Ok(cached_response),
                    );
                }
            }

            // Cache miss path. A deep historical window the store holds to its
            // depth is served from it on every backend (`covered_history`
            // below). One it does not must NOT be read inline — paging a
            // provider's reverse-chronological feed back across years stalls the
            // turn and trips the session-read navigation timeout — so an uncovered
            // deep window on a session-read mirror (`sciotte` / `sciotte_garmin`)
            // goes to a bounded background backfill and the caller is told to ask
            // again shortly, while a fast OAuth API provider (Strava, WHOOP, …)
            // fetches it inline. `provider_name` is already canonicalized to the
            // backend above, so route on it directly. A deep window is history,
            // so it keeps the history walk's order even while a live grant stands
            // behind the session: the session first, the grant only where the
            // session cannot serve (`history_source_order`, carnet#1482).
            let route_to_backfill =
                is_historical && backend_resolver::is_mirror_backend(&provider_name);
            // Set when the elected provider could not answer and a sibling
            // connection did in its place: the served window is real, and why the
            // provider is missing from it rides along as a caveat — a reconnect
            // prompt when it is auth-dead, a "could not be reached" note when its
            // grant stands. Keyed by the BACKEND rather than the display name
            // because the chat pipeline mints the reconnect URL from it, and the
            // two mint routes are chosen by backend. `served_by` then names the
            // connections the rows actually came from.
            let mut stood_in: Option<PrimaryStandIn> = None;
            // The merge `serve_without_primary` already ran when it stood in, so
            // the fold below does not merge the same window twice.
            let mut stand_in_merge: Option<FragmentReport> = None;
            let mut served_by: Vec<String> = Vec::new();
            // The store answered a deep window the history walk is still filling.
            let mut walk_running = false;
            // A deep window is read against the store first, whichever backend
            // the ask resolved to: it is served from there once a walk or a
            // backfill under any of the provider's history keys reached its
            // `after` (`serve_covered_history`, carnet#1482). Is the requested
            // window actually cached, or only recent rows that fall inside it?
            // The durable window is read ONCE and both the coverage decision and
            // the served list derive from that single result: two reads could
            // diverge between awaits and serve one query differently. When the caller leaves `before` open the read is bounded
            // to a year above `after` so recent rows can't mask missing
            // historical depth. Cached rows alone aren't enough: a prior
            // limit-capped backfill leaves only the recent slice of a deep window
            // (the "2022 starts in July" bug), so the window is covered only when
            // a recorded walk or backfill reached at least as deep as `after`, or
            // exhausted the provider feed. The read limit is the durable
            // retention cap, NOT the user's display limit, so the served set is
            // the complete window; the display limit caps only the returned
            // length afterwards, AFTER the sport filter (below), so other sports
            // never displace the older runs of "my 2022 runs".
            let coverage_params = ActivityQueryParams {
                after,
                before: before
                    .or_else(|| after.map(|a| a.saturating_add(HISTORICAL_COVERAGE_BOUND_SECS))),
                limit: Some(historical_window_read_limit()),
                offset,
            };
            let covered_history =
                if is_historical && !oauth_providers::is_user_provided(&provider_name) {
                    serve_covered_history(
                        &context.resources,
                        &provider_name,
                        context.user_id,
                        tenant_id,
                        &coverage_params,
                        before,
                    )
                    .await
                } else {
                    None
                };
            // What the athlete brought in is read locally: no sync, no write-through.
            let (activities, provider) = if oauth_providers::is_user_provided(&provider_name) {
                let pinned_key = provider_pinned.then_some(provider_name.as_str());
                (
                    user_provided_rows(&context, pinned_key, &query_params).await,
                    None,
                )
            } else if let Some(served) = covered_history {
                walk_running = served.walk_running;
                stood_in = served
                    .behind
                    .map(|why| PrimaryStandIn::Stale(provider_name.clone(), why));
                // An API backend details the rows it served from the store as its
                // live read of the window does (the recent days, or what
                // `mode=detailed` asks); a grant that cannot authenticate leaves
                // them summaries. A mirror's covered window is never detailed by
                // a session read.
                let provider = if backend_resolver::is_mirror_backend(&provider_name) {
                    None
                } else {
                    UniversalExecutor::new(context.resources.clone())
                        .auth_service
                        .create_authenticated_provider(
                            &provider_name,
                            context.user_id,
                            tenant_id_str.as_deref(),
                        )
                        .await
                        .ok()
                };
                (served.activities, provider)
            } else if route_to_backfill {
                // Synchronous reconnect (priority): if this provider's
                // connection is flagged needs_reauth/revoked, a background
                // backfill would just fail on the dead session and the user
                // would loop forever on "fetching, ask again shortly". A DB
                // read error here falls through to the normal backfill path.
                let connections = context
                    .resources
                    .repos()
                    .provider_connections
                    .get_for_user(context.user_id, Some(tenant_id))
                    .await
                    .unwrap_or_default();
                if connection_needs_reauth(&connections, &provider_name) {
                    // Serve what the athlete still has: a sibling connection
                    // holding a live token answers the window, and the dead
                    // provider becomes a caveat on that answer instead of
                    // replacing it. Only when nothing else can serve does the
                    // turn become the reconnect message — `tool_result_to_response`
                    // turns this `Err` into the `auth_required_provider` metadata
                    // the tool loop scans for, and `auth_recovery` hands back the
                    // short reconnect link this turn. The link is re-sent on EVERY
                    // such ask until a real reconnect clears the flag via `mark_active`.
                    let fallback = serve_in_place(
                        &context,
                        &provider_name,
                        provider_pinned,
                        is_historical,
                        &query_params,
                    )
                    .await;
                    let Some(fallback) = fallback else {
                        return Err(AppError::provider_auth_required(provider_name.clone()));
                    };
                    let dead = PrimaryStandIn::Dead(provider_name.clone());
                    stood_in = Some(PrimaryStandIn::of_fallback(&fallback, &provider_name, dead));
                    served_by = fallback.served_by;
                    stand_in_merge = Some(fallback.merge_report);
                    (fallback.activities, None)
                } else if ctx.supports_tasks() {
                    // A client that declared the tasks extension: the
                    // dispatcher has already moved this execution off the
                    // request path behind a durable task handle, so the
                    // backfill runs to completion right here and the handle
                    // resolves to the real window. The "ask me again"
                    // placeholder below serves only envelopes with no way
                    // to express deferred work.
                    let mut backfill_params = query_params.clone();
                    backfill_params.limit = Some(historical_backfill_fetch_limit());
                    let job = ActivityBackfillJob {
                        resources: context.resources.clone(),
                        user_id: context.user_id,
                        tenant_id,
                        tenant_id_str: tenant_id_str.clone(),
                        provider_name: provider_name.clone(),
                        query_params: backfill_params,
                        pierre_conversation_id: context.conversation_id.clone(),
                        kind: BackfillJobKind::Backfill,
                        turn_id: None,
                        asked_message_id: None,
                        walk_sport: None,
                    };
                    match backfill_inline_and_serve(job, &coverage_params, before).await {
                        InlineHistoricalServe::AuthRequired => {
                            return Err(AppError::provider_auth_required(provider_name.clone()));
                        }
                        InlineHistoricalServe::Failed => {
                            return Ok(ToolResult::error(json!({
                                "error": format!(
                                    "Fetching older {display_provider} history failed; \
                                     try again shortly."
                                ),
                            })));
                        }
                        InlineHistoricalServe::Paused(until_ms) => {
                            return Ok(ToolResult::error(json!({
                                "error": read_paused_note(&display_provider, until_ms),
                            })));
                        }
                        InlineHistoricalServe::Served(served) => (served, None),
                    }
                } else {
                    // Cold cache OR a shallow (limit-capped / never-backfilled)
                    // window: page the WHOLE window in the background. The fetch
                    // limit is decoupled from the user's display limit so the
                    // session's date-bounded read pages until `oldest <= after`
                    // (or the feed end) instead of stopping at the recent tail
                    // once `in_window_count >= limit`. A partial cache self-heals:
                    // the completion push then re-answers with the full window.
                    let mut backfill_params = query_params.clone();
                    backfill_params.limit = Some(historical_backfill_fetch_limit());
                    let started = spawn_activity_backfill(ActivityBackfillJob {
                        resources: context.resources.clone(),
                        user_id: context.user_id,
                        tenant_id,
                        tenant_id_str: tenant_id_str.clone(),
                        provider_name: provider_name.clone(),
                        query_params: backfill_params,
                        pierre_conversation_id: context.conversation_id.clone(),
                        kind: BackfillJobKind::Backfill,
                        turn_id: None,
                        asked_message_id: None,
                        walk_sport: None,
                    })
                    .await;
                    // `started == false` means a backfill for this window is
                    // ALREADY in flight — the athlete has asked before. Saying
                    // "I'm pulling it now, ask again shortly" a second time
                    // reads as no progress, and it is what the live corpus
                    // caught: group_chart_ask turn 1 got that line back while
                    // the run's own log shows the backfill had already written
                    // the history. Telling the model which case it is lets it
                    // say something true either way.
                    // Whether anything will carry the finished window back
                    // on its own. A chat turn (conversation id present) with
                    // a notifier wired gets it delivered into the same
                    // conversation — on a messaging channel through that
                    // channel's adapter, in the web and mobile apps as a
                    // persisted turn. A direct MCP or A2A caller has neither,
                    // so for that one caller re-asking really is the only
                    // path and the copy must keep saying so.
                    let followed_up = context.conversation_id.is_some()
                        && context.resources.backfill_notifier().is_some();
                    let message =
                        backfill_placeholder_message(&display_provider, started, followed_up);
                    return ok_typed(
                        "get_activities",
                        GetActivitiesResult::Backfilling(BackfillPlaceholder {
                            status: "backfilling".to_owned(),
                            provider: display_provider.clone(),
                            backfill_started: started,
                            message,
                        }),
                    );
                }
            } else {
                // Recent window, or a deep window on a fast OAuth API provider —
                // authenticate and fetch from the provider inline. The answer is
                // judged like every other live list read: a read that failed, or
                // an empty answer over rows the cache holds for this window (a
                // session read whose page died answers exactly that as a success), is
                // recorded as a failed sync and answered from the provider's own
                // cached window with a caveat, never as "no activities".
                let executor = UniversalExecutor::new(context.resources.clone());
                let attempt_started_at = Timestamp::now();
                let authenticated = executor
                    .auth_service
                    .create_authenticated_provider(
                        &provider_name,
                        context.user_id,
                        tenant_id_str.as_deref(),
                    )
                    .await;

                match authenticated {
                    Ok(provider) => 'live: {
                        // Judged, recorded and written through on the provider's
                        // full answer inside `read_live_window`; what comes back
                        // is already as a model may see it (carnet#723). Past the
                        // refresh budget the cached window answers, labelled stale.
                        let (read, provider) = if context.tenant_id.is_some() {
                            let owned = OwnedLiveRead {
                                provider_slug: provider_name.clone(),
                                user_id: context.user_id,
                                tenant_id,
                                params: query_params.clone(),
                                attempt_started_at,
                                conversation_id: context.conversation_id.clone(),
                                ask: context.turn_ask.clone(),
                            };
                            let budget = RefreshConfig::default().wait_for_refresh_timeout();
                            match read_live_window_within_budget(
                                &context.resources,
                                provider,
                                owned,
                                budget,
                            )
                            .await
                            {
                                BudgetedRead::Answered { read, provider } => (read, provider),
                                BudgetedRead::Cached(rows) => {
                                    stood_in = Some(PrimaryStandIn::Stale(
                                        provider_name.clone(),
                                        StaleReason::Timeout,
                                    ));
                                    break 'live (rows, None);
                                }
                                // Nothing reads it for this turn, and nothing follows it up.
                                BudgetedRead::Unread(rows) => {
                                    stood_in = Some(PrimaryStandIn::Stale(
                                        provider_name.clone(),
                                        StaleReason::Error,
                                    ));
                                    break 'live (rows, None);
                                }
                                // A read already running landed over this window.
                                BudgetedRead::Landed {
                                    activities,
                                    served_by_grant,
                                } => {
                                    if served_by_grant.is_some() {
                                        stood_in = Some(PrimaryStandIn::ServedByGrant(
                                            provider_name.clone(),
                                        ));
                                    }
                                    break 'live (activities, None);
                                }
                            }
                        } else {
                            let live = LiveRead {
                                provider_slug: &provider_name,
                                user_id: context.user_id,
                                tenant_id: tenant_id_str.as_deref(),
                                params: &query_params,
                                attempt_started_at,
                            };
                            let read =
                                read_live_window(&context.resources, provider.as_ref(), live, None)
                                    .await;
                            (read, Some(provider))
                        };
                        let live = match read {
                            Ok(HeadRead {
                                verdict: HeadVerdict::EmptyOverCached { cached },
                                ..
                            }) => Err((
                                format!(
                                    "{display_provider} answered with no activities for a window \
                                 the platform holds {cached} of its activities in"
                                ),
                                StaleReason::Error,
                            )),
                            // Its grant answered in the session's place (carnet#1494).
                            Ok(head) => {
                                if head.served_by_grant.is_some() {
                                    stood_in =
                                        Some(PrimaryStandIn::ServedByGrant(provider_name.clone()));
                                }
                                Ok(head.activities)
                            }
                            // The model reads the provider's name; the log keeps the whole error.
                            Err(e) => {
                                log_failed_live_read(&provider_name, &e);
                                if e.provider_auth_required_provider().is_some() {
                                    let pinned = provider_pinned;
                                    let refused = (&*provider_name, pinned, attempt_started_at);
                                    let serve =
                                        serve_refused_read(&context, refused, &query_params, &e)
                                            .await?;
                                    stood_in = Some(serve.stand_in);
                                    (served_by, stand_in_merge) = serve.beside;
                                    break 'live (serve.activities, None);
                                }
                                Err((e.tool_message(), StaleReason::of_failure(&e)))
                            }
                        };
                        match live {
                            Ok(activities) => (activities, provider),
                            Err((reason, why)) => {
                                let cached_rows = if context.tenant_id.is_some() {
                                    serve_stale_activities(
                                        &context.resources,
                                        &provider_name,
                                        context.user_id,
                                        tenant_id,
                                        &query_params,
                                    )
                                    .await
                                } else {
                                    None
                                };
                                let Some(cached_rows) = cached_rows else {
                                    return Ok(ToolResult::error(json!({
                                        "error": format!("Failed to fetch activities: {reason}"),
                                    })));
                                };
                                // The rows are the provider's own, as last synced:
                                // nothing to write back, no serve to record, no
                                // response to cache, and the caveat says the newest
                                // sessions may be missing.
                                stood_in = Some(PrimaryStandIn::Stale(provider_name.clone(), why));
                                (cached_rows, None)
                            }
                        }
                    }
                    Err(response) => {
                        // The elected connection is one of several: an athlete whose
                        // watch token expired, or whose Strava refresh is rate
                        // limited, still has years of GPS history behind a healthy
                        // connection. Answer from the connections that still work
                        // and carry why this one is missing as a caveat; only a
                        // total blackout becomes the failure alone.
                        let dead = auth_required_provider(&response);
                        let fallback = serve_in_place(
                            &context,
                            &provider_name,
                            provider_pinned,
                            is_historical,
                            &query_params,
                        )
                        .await;
                        let Some(fallback) = fallback else {
                            // An auth-shaped creation failure surfaces as the typed
                            // provider_auth_required error, which the executor
                            // re-raises: a plain error payload strands the athlete
                            // with no reconnect link (live incident 2026-08-11).
                            if let Some(dead) = dead {
                                return Err(AppError::provider_auth_required(dead));
                            }
                            let fallback_error = response.error.clone().unwrap_or_else(|| {
                                "get_activities authentication failed".to_owned()
                            });
                            return Ok(ToolResult::error(
                                response
                                    .result
                                    .unwrap_or_else(|| json!({ "error": fallback_error })),
                            ));
                        };
                        let missing = dead.map_or_else(
                            || PrimaryStandIn::Unreachable(provider_name.clone()),
                            PrimaryStandIn::Dead,
                        );
                        stood_in = Some(PrimaryStandIn::of_fallback(
                            &fallback,
                            &provider_name,
                            missing,
                        ));
                        served_by = fallback.served_by;
                        stand_in_merge = Some(fallback.merge_report);
                        (fallback.activities, None)
                    }
                }
            };

            // Only rows a PROVIDER produced are written through, and only by the
            // live read itself (`read_live_window`): never rows this table
            // produced, never a sibling's rows filed under a missing primary,
            // and never a capture whose head the provider did not see
            // (carnet#149, carnet#151).

            // Record the serve against the connection that produced it, so the
            // activity-source election picks the backend the athlete trains on. A
            // sibling's answer is not its serve; its own cache's is (carnet#1278).
            if stood_in
                .as_ref()
                .is_none_or(PrimaryStandIn::served_by_the_provider)
                && context.tenant_id.is_some()
            {
                touch_connection_used(
                    &context.resources,
                    context.user_id,
                    tenant_id,
                    &provider_name,
                )
                .await;
            }

            // Fold in the athlete's other connections (skipped for an explicit
            // provider arg or the coverage-gated historical branch) and merge
            // every recording of one workout into one session — see
            // `maybe_merge_other_connections` for the 2026-08-22 incident this
            // exists for. Already done when a missing primary sent the window
            // through `serve_without_primary`, which merges the same set.
            let (activities, merge_report) = if let Some(report) = stand_in_merge {
                (activities, report)
            } else {
                maybe_merge_other_connections(
                    &context,
                    &args,
                    is_historical,
                    &provider_name,
                    &query_params,
                    activities,
                )
                .await
            };

            let provider_filled_page = activities.len() >= fetch_limit;
            // Apply sport_type filter server-side before any further work.
            let mut filtered_activities =
                filter_activities_by_sport_type(activities, sport_type_filter.as_deref());

            // Order by the requested key (default newest-first) BEFORE the
            // display limit, so a "longest to shortest" ask keeps the longest
            // activities instead of the most recent. The same order is honored
            // by the rendered activity_list prose downstream.
            sort_activities(&mut filtered_activities, &sort_by);

            // Apply the user's display limit AFTER the sport filter. The gate above
            // serves the COMPLETE window; truncating before this filter let other
            // -sport activities consume the limit budget and push older matching
            // activities out (e.g. a year of runs collapsing to the recent 46).
            // The live-fetch path returns at most `fetch_limit`, which exceeds
            // `limit` only for a window bounded on both ends. Logged so the
            // served size is observable.
            info!(
                provider = %provider_name,
                filtered_len = filtered_activities.len(),
                limit,
                "get_activities served list (post sport-filter, pre display-limit)"
            );
            // Count the served window BEFORE the display-limit truncation, so
            // the response frames coverage honestly ("552 in this window,
            // showing 200") rather than letting the LLM anchor on the oldest
            // activity in the truncated slice. The count is the store's, over
            // the window, sources and sport this list served, so it is the
            // count `query_activities` gives (carnet#1485, OQ6); the live read
            // above was written through before it.
            let fetched = filtered_activities.len();
            let keep = |activity: &Activity| {
                sport_type_filter
                    .as_deref()
                    .is_none_or(|sport| activity_matches_sport(activity, sport))
            };
            let window = WindowCount::of_served(
                &context.resources,
                context.user_id,
                tenant_id,
                ServedList {
                    served: &filtered_activities,
                    after: after.and_then(|at| Timestamp::from_epoch_seconds(at).ok()),
                    before: before.and_then(|at| Timestamp::from_epoch_seconds(at).ok()),
                    pinned: provider_pinned.then_some(provider_name.as_str()),
                    keep: &keep,
                },
            )
            .await;

            // Write-through under the SAME eligibility as the read above: the
            // summaries are stored, never the details; an explicit
            // `mode=detailed` is skipped like its read, and the historical
            // window (its serve never reads this cache, so a write here is dead —
            // it would only accrete never-read historical entries). A window a
            // sibling served for a missing primary is skipped too: the key is the
            // missing provider's, and a later hit would replay the answer without
            // the caveat that makes it honest. The WHOLE window is stored, before
            // the display limit, so a hit frames the same count, span and totals
            // a live read does (carnet#874).
            if stood_in.is_none()
                && !served_externally
                && response_cache_eligible(
                    explicit_detail_cap.is_some(),
                    is_historical,
                    sort_by != "date_desc",
                )
            {
                cache_activities_result(cache, &cache_key, &filtered_activities, per_page).await;
            }
            filtered_activities.truncate(limit);

            // Detail the last fourteen days (and, for `mode=detailed`, the
            // newest rows up to its cap): stored details first, then provider
            // reads within the budget, each stored for the next turn. The
            // `_detailed` read parses the richer detail-endpoint shape on
            // providers that have one (Strava); providers without one inherit
            // the default that forwards to `get_activity`.
            let provider_names = [provider_name.as_str(), display_provider.as_str()];
            let detail_plan = DetailPlan {
                window_start: detail_window_start,
                explicit_cap: explicit_detail_cap,
                read_budget: detail_read_budget,
                provider_names: &provider_names,
                terms: Some(context.resources.provider_registry().as_ref()),
            };
            // One read of the served rows, on every served list: their stored
            // details and their places (carnet#1484).
            let mut served_rows = stored_served_rows(
                context.resources.repos(),
                context.resources.provider_registry().as_ref(),
                tenant_id,
                context.user_id,
                &provider_name,
                &filtered_activities,
            )
            .await;
            let mut detailed_ids = HashSet::new();
            if let (false, Some(provider)) = (filtered_activities.is_empty(), provider.as_ref()) {
                let promoted = promote_to_detail(
                    Some(provider.as_ref()),
                    &filtered_activities,
                    &detail_plan,
                    &served_rows.details,
                )
                .await;
                // Each detail goes beside the row its summary was listed
                // under: a ride the grant listed is a grant row in the
                // session's window (carnet#1494).
                for (listed_by, fresh) in &promoted.fresh {
                    store_detail(
                        context.resources.repos(),
                        context.resources.live_activities().as_ref(),
                        tenant_id,
                        context.user_id,
                        listed_key(&provider_name, listed_by),
                        fresh,
                    )
                    .await;
                }
                served_rows.follow_details(&filtered_activities, &promoted.activities);
                detailed_ids = promoted.detailed_ids;
                filtered_activities = promoted.activities;
                debug!(
                    detailed = detailed_ids.len(),
                    fresh_reads = promoted.fresh.len(),
                    "get_activities detailed the recent window"
                );
            }
            let effective_mode = effective_mode(mode, &filtered_activities, &detailed_ids);

            let pagination =
                create_pagination(filtered_activities.len(), fetched, provider_filled_page);

            // Weather backfill — first call per (lat, lng, hour) bucket hits the
            // vendor API, all subsequent calls hit weather_cache.
            let backfill_temps = if let Some(backfill) = weather_backfill {
                backfill.fill(&filtered_activities).await
            } else {
                HashMap::new()
            };

            // Name the connections the rows came from. Normally that is the
            // elected provider; when it is auth-dead and its siblings answered,
            // it is those siblings — attributing their sessions to the provider
            // that could not answer is what would let the agent describe a
            // Strava ride as a WHOOP record.
            let source_label = if served_by.is_empty() {
                display_provider.clone()
            } else {
                served_by.join(", ")
            };

            let mut response = build_activities_success_response(ActivitiesResponseParams {
                activities: &filtered_activities,
                user_uuid: context.user_id,
                tenant_id: tenant_id_str,
                // User-facing copy: the connections that actually produced the
                // rows, already named the way an athlete names them ("garmin",
                // never the internal "sciotte_garmin" the cache keys on).
                provider_name: &source_label,
                mode: effective_mode,
                detailed_ids: &detailed_ids,
                output_format,
                pagination: Some(&pagination),
                analysis_type,
                backfill_temps: &backfill_temps,
                places: &served_rows.places,
                user_timezone,
                locale: user_locale,
                window,
                asked: AskedWindow { after, before },
                completeness: if walk_running {
                    Completeness::Incomplete(IncompleteReason::HistoryWalkRunning)
                } else {
                    stood_in
                        .as_ref()
                        .and_then(PrimaryStandIn::completeness)
                        .unwrap_or(if provider_filled_page {
                            Completeness::Incomplete(IncompleteReason::ReadCapped)
                        } else {
                            Completeness::Complete
                        })
                },
                merge_report: Some(&merge_report),
            });

            // Why the elected provider is missing ACCOMPANIES the answer instead of
            // replacing it. It rides in the result payload the model reads, never in
            // the metadata the tool loop scans for `auth_required_provider` — that
            // key aborts the turn into the deterministic reconnect reply, which is
            // exactly the blanking this path exists to avoid.
            attach_caveats(&context, response.result.as_mut(), &provider_name, stood_in).await;
            // Declared, so the shape above is the shape the schema names.
            debug_assert!(
                response.result.as_ref().is_some_and(Value::is_object),
                "get_activities answers with an object or not at all"
            );

            handler_bridge::map_universal_response("get_activities", Ok(response))
        }
        .await;
        tool_result_to_response(result)
    }
}

// ============================================================================
// Module exports
// ============================================================================

/// Create all data access tools for registration
#[must_use]
pub fn create_data_tools() -> Vec<Box<dyn RuntimeTool>> {
    vec![
        Box::new(GetActivitiesTool),
        Box::new(GetAthleteTool),
        Box::new(GetStatsTool),
        Box::new(GetPlannedWorkoutsTool),
        Box::new(GetSleepSessionsTool),
        Box::new(GetRecoveryMetricsTool),
        Box::new(GetHealthSnapshotsTool),
        Box::new(GetHealthRecordsTool),
        Box::new(ListDataSourcesTool),
        Box::new(GetHeartRateSeriesTool),
        Box::new(GetSegmentHistoryTool),
        Box::new(QueryActivitiesTool),
    ]
}

// Guardian security classifications (see `crate::security`). Co-located here so
// each impl sits under this module's existing feature gate; the compiler forces
// every registered tool to classify (the registry stores `Arc<dyn RuntimeTool>`).
// The sessions themselves: their names are the athlete's or their
// provider's text, and their start coordinates and city place them. The
// place is incidental: a grant without routes reads the sessions without
// it.
crate::declare_security!(
    GetActivitiesTool => empty,
    reads: ToolData::of(DataClass::Training, &[Stream::Workout, Stream::WorkoutRoute])
        .with_athlete_text()
        .with_incidental_route(),
);
