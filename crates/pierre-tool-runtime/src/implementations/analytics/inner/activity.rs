// ABOUTME: Handler for get_activity_intelligence tool with AI-powered analysis
// ABOUTME: Fetches activity data from provider and generates deterministic insights from its metrics
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use super::activity_insights::{
    ftp_unavailable_reason, generate_activity_insights, piece_insights,
};
use super::activity_session::StoredRows;
use crate::activity_fetch::StaleReason;
use crate::implementations::analytics::output::{
    ActivityIntelligence, ActivityIntelligenceResult, ActivityPerformanceMetrics,
    AutoSelectedActivity,
};
use crate::implementations::last_known::{self, LiveRead};
use crate::implementations::provider_context_reads::{
    read_activity_context, source_label, ContextLimits, CONTEXT_READ_BUDGET,
};
use crate::implementations::stored_copy::{
    activities_or_stored, attach_caveat, caveat, with_caveat, Reader, Served,
};
use crate::implementations::stored_physiology::stored_profile;
use crate::protocol::format::{apply_format_typed, extract_output_format};
use crate::protocol::provider_helpers::{by_id_reader, resolve_provider_for_request};
use crate::protocol::{
    auth_required_provider, UniversalRequest, UniversalResponse, UniversalToolExecutor,
};
use crate::protocols::ProtocolError;
use dravr_cageux::config::intelligence::AlgorithmConfig;
use dravr_cageux::zones::HrZones;
use pierre_config::constants::units::METERS_PER_KM;
use pierre_core::errors::{AppResult, ErrorCode};
use pierre_core::models::zones::{athlete_hr_zones, HrZonesUnavailable};
use pierre_core::models::{Activity, TenantId};
use pierre_core::untrusted::{display_line, ACTIVITY_NAME_MAX_CHARS};
use pierre_core::uuid_utils::parse_user_id_for_protocol;
use pierre_fitness_compute::read_power;
use pierre_formatters::OutputFormat;
use pierre_providers::core::FitnessProvider;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_providers::{ai_scope, backend_resolver};
use serde_json::{json, Value};
use uuid::Uuid;

use dravr_tronc::dates::Timestamp;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// What this tool reads a session against: the athlete's heart-rate zones
/// (or why there are none) and the FTP saved on their profile, with the
/// server's algorithms, which choose the power a ride is scored on.
#[derive(Debug, Clone)]
struct Grading {
    /// The athlete's heart-rate zones, or why there are none.
    hr_zones: Result<HrZones, HrZonesUnavailable>,
    /// The FTP saved on the athlete's profile, when one is.
    ftp_watts: Option<u32>,
    /// The server's configured algorithms (TSS: normalized or average power).
    algorithms: AlgorithmConfig,
}

/// How many of the connection's recent workouts a missed activity id lists.
const MISSED_ID_RECENT_LIMIT: usize = 5;

/// Build intelligence response metadata
///
/// Creates metadata map with activity ID, user ID, tenant ID, and analysis type
/// for tracking and audit purposes.
///
/// # Arguments
/// * `activity_id` - Activity identifier
/// * `user_uuid` - User UUID
/// * `tenant_id` - Optional tenant identifier
///
/// # Returns
/// `HashMap` with metadata key-value pairs
fn build_intelligence_metadata(
    activity_id: &str,
    user_uuid: Uuid,
    tenant_id: Option<String>,
) -> HashMap<String, Value> {
    let mut metadata = HashMap::new();
    metadata.insert(
        "activity_id".to_owned(),
        Value::String(activity_id.to_owned()),
    );
    metadata.insert("user_id".to_owned(), Value::String(user_uuid.to_string()));
    metadata.insert(
        "tenant_id".to_owned(),
        tenant_id.map_or(Value::Null, Value::String),
    );
    metadata.insert(
        "analysis_type".to_owned(),
        Value::String("intelligence".to_owned()),
    );
    metadata
}

/// Create the intelligence analysis for an activity from its own metrics.
fn create_intelligence_response(
    activity: &Activity,
    activity_id: &str,
    user_uuid: Uuid,
    tenant_id: Option<String>,
    grading: &Grading,
) -> (ActivityIntelligenceResult, HashMap<String, Value>) {
    let power = read_power(activity, grading.ftp_watts, &grading.algorithms);
    let (mut insights, recommendations) =
        generate_activity_insights(activity, &power, grading.hr_zones.as_ref().ok());
    insights.extend(piece_insights(
        activity,
        power.training_stress_score,
        grading.ftp_watts,
        &grading.algorithms,
    ));
    // The reason is carried only when there was a heart rate to grade.
    let hr_zones_unavailable = activity
        .average_heart_rate()
        .and_then(|_| grading.hr_zones.as_ref().err())
        .map(HrZonesUnavailable::reason);
    // Likewise only when there was power to read against an FTP.
    let ftp_unavailable = ftp_unavailable_reason(activity, &power, grading.ftp_watts);

    let summary = format!(
        "{:?} activity completed. {} insights generated.",
        activity.sport_type(),
        insights.len()
    );

    let duration_minutes = f64::from(
        u32::try_from(activity.duration_seconds().min(u64::from(u32::MAX))).unwrap_or(u32::MAX),
    ) / 60.0;

    let intelligence = ActivityIntelligence {
        summary,
        insights,
        recommendations: recommendations.into_iter().map(ToOwned::to_owned).collect(),
        source: "deterministic".to_owned(),
        hr_zones_unavailable,
        ftp_unavailable,
    };

    let analysis = ActivityIntelligenceResult {
        activity_id: activity_id.to_owned(),
        activity_type: format!("{:?}", activity.sport_type()),
        timestamp: Timestamp::now().to_rfc3339(),
        intelligence,
        performance_metrics: ActivityPerformanceMetrics {
            distance_km: activity.distance_meters().map(|d| d / METERS_PER_KM),
            duration_minutes: Some(duration_minutes),
            elevation_meters: activity.elevation_gain(),
            average_heart_rate: activity.average_heart_rate(),
            max_heart_rate: activity.max_heart_rate(),
            calories: activity.calories(),
            average_power: power.average_power,
            normalized_power: power.normalized_power,
            ftp_watts: power.ftp_watts,
            intensity_factor: power.intensity_factor,
            training_stress_score: power.training_stress_score,
        },
        auto_selected: None,
        provider_context: None,
    };

    (
        analysis,
        build_intelligence_metadata(activity_id, user_uuid, tenant_id),
    )
}

/// The activity an analysis is asked for, whose it is, and the provider it is
/// read from as the athlete knows it.
#[derive(Clone, Copy)]
struct Asked<'req> {
    /// The provider's id for the activity.
    activity_id: &'req str,
    /// The athlete, for the response metadata.
    user_uuid: Uuid,
    /// The request's tenant, for the response metadata.
    tenant_id: Option<&'req str>,
    /// The provider's name for the athlete (`Strava`), labelling its figures.
    source: &'req str,
    /// How the provider's own figures are read beside the activity; `None`
    /// when they are not read at all (the provider's terms keep them from
    /// this caller).
    context: Option<ContextLimits<'req>>,
    /// The athlete's stored rows, which hold the other pieces of a session
    /// the activity is one piece of; `None` for a request naming no tenant.
    stored: Option<StoredRows<'req>>,
}

/// Fetch activity and create intelligence response
///
/// Retrieves activity data from provider and generates intelligence analysis.
/// Returns error response if activity fetch fails.
///
/// # Arguments
/// * `provider` - Configured activity provider
/// * `reader` - The reader of the copy standing for the activity's workout,
///   when it is not `provider` (an export or upload the athlete brought in)
/// * `asked` - The activity to fetch, whose it is, and how its context is read
/// * `recent` - The connection's recent workouts, awaited only when the id
///   misses; a stored copy standing in for them carries its caveat
///
/// # Returns
/// `UniversalResponse` with intelligence or error
async fn fetch_and_analyze_activity(
    provider: &dyn FitnessProvider,
    reader: Option<Box<dyn FitnessProvider>>,
    asked: Asked<'_>,
    grading: &Grading,
    output_format: OutputFormat,
    recent: impl Future<Output = AppResult<Served<Vec<Activity>>>> + Send,
) -> Result<UniversalResponse, ProtocolError> {
    let Asked {
        activity_id,
        user_uuid,
        tenant_id,
        source,
        context,
        stored,
    } = asked;
    let tenant_id = tenant_id.map(str::to_owned);
    let target = reader.as_deref().unwrap_or(provider);
    // The provider's own zones and best efforts are read beside the activity,
    // from the provider that owns the id: never from the copy an upload
    // stands in with, whose id is not the provider's.
    let context_read = async {
        let limits = context.filter(|_| reader.is_none())?;
        read_activity_context(provider, source, activity_id, limits).await
    };
    let (fetched, provider_context) = tokio::join!(target.get_activity(activity_id), context_read);
    match fetched {
        Ok(activity) => {
            let activity = match stored {
                Some(stored) => {
                    // Only the provider's own read is its row's detail: a
                    // copy an upload stands in with is not.
                    if reader.is_none() {
                        stored.keep_read(provider.name(), &activity).await;
                    }
                    stored.whole_session(activity).await
                }
                None => activity,
            };
            let (mut analysis, metadata) =
                create_intelligence_response(&activity, activity_id, user_uuid, tenant_id, grading);
            analysis.provider_context = provider_context;
            apply_format_typed(
                UniversalResponse {
                    success: true,
                    result: None,
                    error: None,
                    metadata: Some(metadata),
                },
                analysis,
                output_format,
            )
        }
        Err(e) => {
            // Handle NotFound by auto-fetching recent activities
            if e.code == ErrorCode::ResourceNotFound {
                // Activity not found - fetch recent activities to show valid IDs
                // The connection's recent workouts, each recording of one
                // merged into its session as the activity list shows it.
                let recent = recent.await.map(|served| {
                    served.map(|rows| merge_duplicates(rows, &DedupConfig::from_env()).0)
                });
                match recent {
                    Ok(Served {
                        value: activities,
                        caveat,
                    }) if !activities.is_empty() => {
                        let activity_list: Vec<String> = activities
                            .iter()
                            .map(|a| {
                                format!(
                                    "- {} (ID: {}): {} - {:?}",
                                    a.start_date().utc_date(),
                                    a.id(),
                                    display_line(a.name(), ACTIVITY_NAME_MAX_CHARS),
                                    a.sport_type()
                                )
                            })
                            .collect();

                        let most_recent = &activities[0];

                        // Analyze the most recent activity automatically
                        let (mut analysis, metadata) = create_intelligence_response(
                            most_recent,
                            most_recent.id(),
                            user_uuid,
                            tenant_id,
                            grading,
                        );

                        // Say so on the payload rather than beside it: a client
                        // that reports "your activity" about a substitute is
                        // the failure this field exists to prevent.
                        analysis.auto_selected = Some(AutoSelectedActivity {
                            reason: format!("Activity '{activity_id}' not found"),
                            selected_activity: most_recent.id().to_owned(),
                            selected_activity_name: display_line(
                                most_recent.name(),
                                ACTIVITY_NAME_MAX_CHARS,
                            ),
                            selected_activity_date: most_recent.start_date().utc_date().to_string(),
                            available_activities: activity_list,
                        });

                        let formatted = apply_format_typed(
                            UniversalResponse {
                                success: true,
                                result: None,
                                error: None,
                                metadata: Some(metadata),
                            },
                            analysis,
                            output_format,
                        );
                        return with_caveat(formatted, caveat);
                    }
                    Ok(_) => {
                        return Ok(UniversalResponse {
                            success: false,
                            result: None,
                            error: Some(format!("Activity '{activity_id}' not found and no activities available in your account.")),
                            metadata: None,
                        });
                    }
                    Err(fetch_err) => {
                        return Ok(last_known::provider_failure(
                            &format!(
                                "Activity '{activity_id}' not found. Failed to fetch available activities"
                            ),
                            &fetch_err,
                        ));
                    }
                }
            }

            // Other errors: a refused credential stays typed.
            Ok(last_known::provider_failure(
                &format!("Failed to fetch activity {activity_id}"),
                &e,
            ))
        }
    }
}

/// Handle `get_activity_intelligence` tool - get AI analysis for activity (async)
///
/// # Errors
/// Returns `ProtocolError` if `activity_id` parameter is missing or validation fails
pub(crate) fn handle_get_activity_intelligence(
    executor: &UniversalToolExecutor,
    request: UniversalRequest,
) -> Pin<Box<dyn Future<Output = Result<UniversalResponse, ProtocolError>> + Send + '_>> {
    Box::pin(async move {
        use parse_user_id_for_protocol;

        let activity_id = request
            .parameters
            .get("activity_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ProtocolError::InvalidRequest("Missing required parameter: activity_id".to_owned())
            })?;

        let user_uuid = parse_user_id_for_protocol(&request.user_id)?;
        let provider_name = match resolve_provider_for_request(
            &request.parameters,
            executor,
            user_uuid,
            request.tenant_id.as_deref(),
        )
        .await
        {
            Ok(p) => p,
            Err(response) => return Ok(*response),
        };

        // Extract output format parameter: "json" (default) or "toon"
        let output_format = extract_output_format(&request);

        // The athlete's saved physiology, as an AI-facing reader may see it
        // (carnet#769): their heart-rate zones and FTP grade the session.
        let profile = stored_profile(&executor.resources, request.tenant_id.as_deref(), user_uuid)
            .await
            .map_err(|e| {
                ProtocolError::InternalError(format!(
                    "get_activity_intelligence: reading the athlete's physiology failed: {e}"
                ))
            })?;
        let grading = Grading {
            hr_zones: athlete_hr_zones(profile.as_ref()),
            ftp_watts: profile.as_ref().and_then(|p| p.ftp_watts),
            algorithms: executor.cageux_config().algorithms.clone(),
        };

        match executor
            .auth_service
            .create_authenticated_provider(&provider_name, user_uuid, request.tenant_id.as_deref())
            .await
        {
            Ok(provider) => {
                // The copy standing for the workout answers, live and cached.
                let (reader_name, reader) = match by_id_reader(
                    &executor.resources,
                    user_uuid,
                    &provider_name,
                    request.tenant_id.as_deref(),
                    activity_id,
                )
                .await
                {
                    Ok(Some((name, reader))) => (name, Some(reader)),
                    Ok(None) => (provider_name.clone(), None),
                    Err(e) => {
                        return Ok(last_known::provider_failure(
                            &format!("Failed to fetch activity {activity_id}"),
                            &e,
                        ))
                    }
                };
                // The live read gets the refresh budget; late or failed, the
                // activity's cached row answers, with a caveat.
                let read = {
                    let (id, tenant) = (activity_id.to_owned(), request.tenant_id.clone());
                    let runtime = Arc::clone(&executor.resources);
                    let grading = grading.clone();
                    let registry = executor.resources.provider_registry();
                    let source = source_label(registry, &provider_name);
                    let context_budget =
                        registry.session_context_budget(provider.name(), user_uuid);
                    // A caller the provider's terms refuse is never asked
                    // for: its refused reads would spend the athlete's
                    // context-read windows for nothing.
                    let served =
                        ai_scope::first_party_only_read(registry.as_ref(), provider.name(), None)
                            .is_ok();
                    async move {
                        // A missed id lists the recent workouts; a read the
                        // session-read cap refused lists the stored ones
                        // (carnet#1661).
                        let store = Reader::new(&runtime, user_uuid, tenant.as_deref());
                        let recent =
                            activities_or_stored(store, provider.as_ref(), MISSED_ID_RECENT_LIMIT);
                        // Boxed: the read carries the activity and the rows around it.
                        Box::pin(fetch_and_analyze_activity(
                            provider.as_ref(),
                            reader,
                            Asked {
                                activity_id: &id,
                                user_uuid,
                                tenant_id: tenant.as_deref(),
                                source: &source,
                                context: served.then_some(ContextLimits {
                                    time: CONTEXT_READ_BUDGET,
                                    budget: context_budget.as_ref(),
                                }),
                                stored: StoredRows::of(&runtime, user_uuid, tenant.as_deref()),
                            },
                            &grading,
                            output_format,
                            recent,
                        ))
                        .await
                        .unwrap_or_else(|e| last_known::failed_read(&e))
                    }
                };
                match last_known::read_within_budget(&executor.resources.config().timeouts, read)
                    .await
                {
                    LiveRead::Answered(response) => Ok(response),
                    LiveRead::AuthRequired(provider) => {
                        Err(ProtocolError::ProviderAuthRequired { provider })
                    }
                    LiveRead::Missed(reason, failed) => {
                        let cached = CachedRead {
                            provider: &reader_name,
                            activity_id,
                            user_uuid,
                            tenant_id: request.tenant_id,
                            grading: &grading,
                            output_format,
                        };
                        Ok(cached.serve(executor, reason).await?.unwrap_or(failed))
                    }
                }
            }
            Err(response) => {
                // A lapsed or missing token must surface as the TYPED auth
                // error so the tool loop hands back the localized reconnect
                // link this turn — an in-band error payload strands the
                // athlete with a generic failure the model can only
                // apologise about (same rule as get_activities; live
                // incident 2026-08-11). Metadata is dropped at the
                // ToolResponse boundary, so the typed re-raise here is the
                // only way the signal survives the bridge.
                auth_required_provider(&response).map_or_else(
                    || Ok(*response),
                    |provider| Err(ProtocolError::ProviderAuthRequired { provider }),
                )
            }
        }
    })
}

/// The activity a missed live read asked for, to be served from its cached row.
struct CachedRead<'a> {
    provider: &'a str,
    activity_id: &'a str,
    user_uuid: Uuid,
    tenant_id: Option<String>,
    grading: &'a Grading,
    output_format: OutputFormat,
}

impl CachedRead<'_> {
    /// The intelligence for the activity's cached row under a
    /// `provider_unavailable` caveat, or `None` when no row is cached or the
    /// request names no tenant to read it under.
    async fn serve(
        self,
        executor: &UniversalToolExecutor,
        reason: StaleReason,
    ) -> Result<Option<UniversalResponse>, ProtocolError> {
        let Some(tenant) = self
            .tenant_id
            .as_deref()
            .and_then(|t| Uuid::parse_str(t).ok())
            .map(TenantId::from_uuid)
        else {
            return Ok(None);
        };
        let repos = executor.resources.repos();
        let backend =
            backend_resolver::resolve_backend(repos, self.user_uuid, Some(tenant), self.provider)
                .await;
        let cache = &repos.activity_cache;
        let Ok(Some(activity)) = cache
            .get_cached_activity(self.user_uuid, &tenant, &backend, self.activity_id)
            .await
        else {
            return Ok(None);
        };
        // The copy reaches the model like a live read, so the provider's AI
        // terms hold on it too: a row they keep from AI is served as no copy.
        let Some(activity) = ai_scope::filter_activities(
            executor.resources.provider_registry().as_ref(),
            vec![activity],
        )
        .into_iter()
        .next() else {
            return Ok(None);
        };
        let synced_at = cache
            .latest_activity_sync(self.user_uuid, &tenant, &backend)
            .await
            .ok()
            .flatten();
        let stored = StoredRows::of(
            &executor.resources,
            self.user_uuid,
            self.tenant_id.as_deref(),
        );
        let activity = match stored {
            Some(stored) => stored.whole_session(activity).await,
            None => activity,
        };
        let (analysis, metadata) = create_intelligence_response(
            &activity,
            self.activity_id,
            self.user_uuid,
            self.tenant_id,
            self.grading,
        );
        let mut served = apply_format_typed(
            UniversalResponse {
                success: true,
                result: None,
                error: None,
                metadata: Some(metadata),
            },
            analysis,
            self.output_format,
        )?;
        attach_caveat(&mut served, caveat(&backend, "activity", reason, synced_at));
        Ok(Some(served))
    }
}

/// Create metadata for activity analysis responses
fn create_activity_metadata(
    activity_id: &str,
    user_uuid: Uuid,
    tenant_id: Option<&String>,
) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    map.insert(
        "activity_id".to_owned(),
        Value::String(activity_id.to_owned()),
    );
    map.insert("user_id".to_owned(), Value::String(user_uuid.to_string()));
    map.insert(
        "tenant_id".to_owned(),
        tenant_id.map_or(Value::Null, |id| {
            Value::String(id.clone()) // Safe: String ownership for JSON value
        }),
    );
    map
}

/// Process activity analysis when activity is found
///
/// Dispatches into the `get_activity_intelligence` tool through the shared
/// registry (`UniversalToolExecutor::execute_tool`) rather than calling the
/// analytics handler function directly, so `analyze_activity` reaches the
/// handler through whatever `McpTool` impl is registered for it.
pub(crate) async fn process_activity_analysis(
    executor: &UniversalToolExecutor,
    mut request: UniversalRequest,
    activity_id: &str,
    user_uuid: Uuid,
) -> Result<UniversalResponse, ProtocolError> {
    "get_activity_intelligence".clone_into(&mut request.tool_name);
    let analysis_response = executor.execute_tool(request).await?;
    let metadata = Some(create_activity_metadata(
        activity_id,
        user_uuid,
        analysis_response
            .metadata
            .as_ref()
            .and_then(|m| m.get("tenant_id").and_then(Value::as_str).map(String::from))
            .as_ref(),
    ));

    // Propagate the inner verdict — hardcoding `success: true` here reported
    // every downstream failure as a successful call with an error payload.
    Ok(UniversalResponse {
        success: analysis_response.success,
        result: analysis_response.result.or_else(|| Some(json!({}))),
        error: analysis_response.error,
        metadata,
    })
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use async_trait::async_trait;
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::errors::{AppError, AppResult};
    use pierre_core::models::{ActivityBuilder, Athlete, SportType};
    use pierre_fitness_compute::PowerReading;
    use pierre_providers::core::{ActivityQueryParams, OAuth2Credentials, ProviderConfig};
    use pierre_providers::pagination::{CursorPage, PaginationParams};
    use pierre_providers::CoreFitnessProvider;

    use super::super::activity_insights::{FTP_IS_THE_BIKES, FTP_UNAVAILABLE};
    use super::*;

    fn run_at(avg_hr: u32) -> Activity {
        ActivityBuilder::new(
            "run-1",
            "Run",
            SportType::Run,
            Timestamp::now(),
            3600,
            "test",
        )
        .average_heart_rate(avg_hr)
        .build()
    }

    /// An hour's ride at 210 W average and `normalized` W normalized power,
    /// with a heart rate of `avg_hr`.
    fn ride(normalized: u32, avg_hr: u32) -> Activity {
        ActivityBuilder::new(
            "ride-1",
            "Ride",
            SportType::Ride,
            Timestamp::now(),
            3600,
            "test",
        )
        .average_power(210)
        .normalized_power(normalized)
        .average_heart_rate(avg_hr)
        .build()
    }

    /// The athlete's zones and saved FTP, on the default algorithms.
    fn grading(hr_zones: Result<HrZones, HrZonesUnavailable>, ftp_watts: Option<u32>) -> Grading {
        Grading {
            hr_zones,
            ftp_watts,
            algorithms: AlgorithmConfig::default(),
        }
    }

    /// No heart-rate zones: the profile is missing both heart rates.
    fn no_zones() -> Result<HrZones, HrZonesUnavailable> {
        Err(HrZonesUnavailable::MissingHeartRates {
            resting_hr: true,
            max_hr: true,
        })
    }

    fn analyse(activity: &Activity, grading: &Grading) -> ActivityIntelligenceResult {
        create_intelligence_response(activity, activity.id(), Uuid::new_v4(), None, grading).0
    }

    const HIGH_INTENSITY: &str = "High-intensity effort detected - monitor recovery";

    #[test]
    fn a_heart_rate_is_graded_on_the_athletes_zones() -> Result<(), Box<dyn Error>> {
        // Resting 50, maximum 190: 165 bpm is zone 4, 140 bpm zone 2.
        let zones = HrZones::for_athlete(None, 50, 190)?;
        let no_power = PowerReading::default();
        let (_, hard) = generate_activity_insights(&run_at(165), &no_power, Some(&zones));
        assert!(hard.contains(&HIGH_INTENSITY), "{hard:?}");
        let (_, easy) = generate_activity_insights(&run_at(140), &no_power, Some(&zones));
        assert!(!easy.contains(&HIGH_INTENSITY), "{easy:?}");

        // The same 165 bpm on an athlete with a higher ceiling (resting 40,
        // maximum 205) is only zone 3: no fixed bpm decides it.
        let fitter = HrZones::for_athlete(None, 40, 205)?;
        let (_, moderate) = generate_activity_insights(&run_at(165), &no_power, Some(&fitter));
        assert!(!moderate.contains(&HIGH_INTENSITY), "{moderate:?}");
        Ok(())
    }

    #[test]
    fn without_zones_the_heart_rate_is_reported_and_the_reason_given() {
        let (insights, recommendations) =
            generate_activity_insights(&run_at(185), &PowerReading::default(), None);
        assert!(insights
            .iter()
            .any(|line| line == "Average heart rate: 185 bpm"));
        assert!(!recommendations.contains(&HIGH_INTENSITY));

        let missing = HrZonesUnavailable::MissingHeartRates {
            resting_hr: true,
            max_hr: false,
        };
        let analysis = analyse(&run_at(185), &grading(Err(missing.clone()), None));
        assert_eq!(
            analysis.intelligence.hr_zones_unavailable,
            Some(missing.reason())
        );
    }

    #[test]
    fn a_ride_with_power_and_a_saved_ftp_carries_np_intensity_factor_and_tss() {
        let analysis = analyse(&ride(231, 150), &grading(no_zones(), Some(250)));
        let metrics = &analysis.performance_metrics;
        assert_eq!(metrics.average_power, Some(210), "bug: average power lost");
        assert_eq!(
            metrics.normalized_power,
            Some(231.0),
            "bug: the provider's normalized power was lost"
        );
        assert_eq!(metrics.ftp_watts, Some(250), "bug: the saved FTP not named");
        // 231 W over an FTP of 250 W.
        let factor = metrics.intensity_factor.expect("an intensity factor");
        assert!((factor - 0.924).abs() < 1e-9, "bug: IF is {factor}");
        // One hour at IF 0.924: 85.4 points, which cageux rounds to 85.
        assert_eq!(metrics.training_stress_score, Some(85.0), "bug: TSS");
        assert_eq!(
            analysis.intelligence.ftp_unavailable, None,
            "bug: the FTP was read and still named missing"
        );
        let insights = &analysis.intelligence.insights;
        for line in [
            "Average power: 210 W",
            "Normalized power: 231 W",
            "Intensity factor: 0.92 against the saved FTP of 250 W",
            "Training stress score: 85 against the saved FTP of 250 W",
        ] {
            assert!(
                insights.iter().any(|insight| insight == line),
                "bug: no {line:?} in {insights:?}"
            );
        }
    }

    #[test]
    fn power_without_a_saved_ftp_is_reported_and_the_missing_ftp_named() {
        let analysis = analyse(&ride(231, 150), &grading(no_zones(), None));
        let metrics = &analysis.performance_metrics;
        assert_eq!(
            metrics.average_power,
            Some(210),
            "bug: average power lost without an FTP"
        );
        assert_eq!(
            metrics.normalized_power,
            Some(231.0),
            "bug: normalized power lost without an FTP"
        );
        assert_eq!(metrics.ftp_watts, None, "bug: an FTP no one saved");
        assert_eq!(
            metrics.intensity_factor, None,
            "bug: an intensity factor against no saved FTP"
        );
        assert_eq!(
            metrics.training_stress_score, None,
            "bug: a TSS against no saved FTP"
        );
        assert_eq!(
            analysis.intelligence.ftp_unavailable.as_deref(),
            Some(FTP_UNAVAILABLE),
            "the reply must say the FTP is not saved rather than assume one"
        );
    }

    #[test]
    fn a_session_without_power_carries_no_power_figures_and_no_ftp_reason() {
        let analysis = analyse(&run_at(150), &grading(no_zones(), Some(250)));
        let metrics = &analysis.performance_metrics;
        assert_eq!(
            (
                metrics.average_power,
                metrics.normalized_power,
                metrics.ftp_watts,
                metrics.intensity_factor,
                metrics.training_stress_score,
            ),
            (None, None, None, None, None),
            "bug: power figures on a session with no power"
        );
        assert_eq!(
            analysis.intelligence.ftp_unavailable, None,
            "bug: an FTP reason on a session with no power to read"
        );
        let value = serde_json::to_value(&analysis.performance_metrics).expect("serializes");
        assert!(
            value.get("normalized_power").is_none() && value.get("ftp_watts").is_none(),
            "bug: absent power figures serialized: {value}"
        );

        // A device reporting 0 W carried no power meter.
        let zero = ActivityBuilder::new("r", "Ride", SportType::Ride, Timestamp::now(), 3600, "t")
            .average_power(0)
            .build();
        let analysis = analyse(&zero, &grading(no_zones(), Some(250)));
        assert_eq!(analysis.performance_metrics.average_power, None, "bug: 0 W");
        assert_eq!(
            analysis.intelligence.ftp_unavailable, None,
            "bug: an FTP reason on a 0 W session"
        );
    }

    #[test]
    fn the_intensity_factor_grades_the_effort_over_the_heart_rate() -> Result<(), Box<dyn Error>> {
        // Resting 50, maximum 190: 165 bpm is zone 4, 120 bpm zone 1.
        let zones = HrZones::for_athlete(None, 50, 190)?;

        // NP 180 W on an FTP of 250 W is IF 0.72, endurance riding: not hard,
        // whatever the heart rate says.
        let easy = analyse(&ride(180, 165), &grading(Ok(zones.clone()), Some(250)));
        assert!(
            !easy
                .intelligence
                .recommendations
                .iter()
                .any(|r| r == HIGH_INTENSITY),
            "bug: an IF 0.72 ride graded hard on its heart rate: {:?}",
            easy.intelligence.recommendations
        );

        // NP 225 W is IF 0.90, past cageux's hard line of 0.85: hard on a low
        // heart rate.
        let hard = analyse(&ride(225, 120), &grading(Ok(zones.clone()), Some(250)));
        assert!(
            hard.intelligence
                .recommendations
                .iter()
                .any(|r| r == HIGH_INTENSITY),
            "bug: an IF 0.90 ride not graded hard: {:?}",
            hard.intelligence.recommendations
        );

        // Without a saved FTP the heart rate grades it.
        let by_heart_rate = analyse(&ride(180, 165), &grading(Ok(zones), None));
        assert!(
            by_heart_rate
                .intelligence
                .recommendations
                .iter()
                .any(|r| r == HIGH_INTENSITY),
            "bug: zone 4 not graded hard without an FTP: {:?}",
            by_heart_rate.intelligence.recommendations
        );
        Ok(())
    }

    /// An hour's ride at `normalized` W that its provider scored against its
    /// own FTP of 330 W: an intensity factor of `factor` and a TSS of 49.
    fn provider_scored_ride(normalized: u32, factor: f32) -> Activity {
        ActivityBuilder::new("g", "Ride", SportType::Ride, Timestamp::now(), 3600, "g")
            .normalized_power(normalized)
            .ftp(330)
            .intensity_factor(factor)
            .training_stress_score(49.0)
            .build()
    }

    #[test]
    fn the_insights_name_what_the_intensity_factor_and_tss_read_against() {
        let ride = provider_scored_ride(231, 0.70);
        let saved = analyse(&ride, &grading(no_zones(), Some(250))).intelligence;
        let provider = analyse(&ride, &grading(no_zones(), None)).intelligence;
        for (intelligence, lines) in [
            (
                &saved,
                [
                    "Intensity factor: 0.92 against the saved FTP of 250 W",
                    "Training stress score: 85 against the saved FTP of 250 W",
                ],
            ),
            (
                &provider,
                [
                    "Intensity factor: 0.70, as the provider recorded it",
                    "Training stress score: 49, as the provider recorded it",
                ],
            ),
        ] {
            for line in lines {
                assert!(
                    intelligence.insights.iter().any(|insight| insight == line),
                    "bug: no {line:?} in {:?}",
                    intelligence.insights
                );
            }
        }
        assert_eq!(
            provider.ftp_unavailable.as_deref(),
            Some(FTP_UNAVAILABLE),
            "bug: the reply must say the FTP is not saved rather than assume one"
        );

        // The IF against the saved FTP grades the effort: 0.92 is hard. A
        // provider's, read against its own FTP, never does, even at 0.91.
        assert!(
            saved.recommendations.iter().any(|r| r == HIGH_INTENSITY),
            "bug: IF 0.92 against the saved FTP not graded hard: {:?}",
            saved.recommendations
        );
        let hard_by_provider = provider_scored_ride(300, 0.91);
        let provider = analyse(&hard_by_provider, &grading(no_zones(), None)).intelligence;
        assert!(
            !provider.recommendations.iter().any(|r| r == HIGH_INTENSITY),
            "bug: graded on the provider's IF: {:?}",
            provider.recommendations
        );
    }

    #[test]
    fn a_run_its_provider_scored_is_never_read_against_the_saved_cycling_ftp() {
        // 231 W over the bike's 250 W would be IF 0.92, a hard effort.
        let run = ActivityBuilder::new("g", "Run", SportType::Run, Timestamp::now(), 3600, "g")
            .normalized_power(231)
            .intensity_factor(0.70)
            .training_stress_score(49.0)
            .build();
        let analysis = analyse(&run, &grading(no_zones(), Some(250)));
        let intelligence = &analysis.intelligence;
        for line in [
            "Intensity factor: 0.70, as the provider recorded it",
            "Training stress score: 49, as the provider recorded it",
        ] {
            assert!(
                intelligence.insights.iter().any(|insight| insight == line),
                "bug: no {line:?} in {:?}",
                intelligence.insights
            );
        }
        assert!(
            !intelligence
                .recommendations
                .iter()
                .any(|r| r == HIGH_INTENSITY),
            "bug: a run graded hard on the bike's FTP"
        );
        assert_eq!(
            intelligence.ftp_unavailable.as_deref(),
            Some(FTP_IS_THE_BIKES),
            "bug: the reply must say the saved FTP is not the run's, not that none is saved"
        );
    }

    #[test]
    fn a_ride_in_pieces_says_what_its_tss_sums() {
        let start = Timestamp::now() - Elapsed::hours(5);
        let piece = |id: &str, minute: i64, minutes: u64, watts: u32| {
            let at = start + Elapsed::minutes(minute);
            ActivityBuilder::new(id, "Ride", SportType::Ride, at, minutes * 60, "g")
                .normalized_power(watts)
                .build()
        };
        let mut ride = piece("hard", 0, 65, 280);
        ride.extend_with_piece(&piece("easy", 66, 60, 150));
        let analysis = analyse(&ride, &grading(no_zones(), Some(250)));
        let insights = &analysis.intelligence.insights;
        for line in [
            "Intensity factor: 0.91 against the saved FTP of 250 W",
            "Training stress score: 172 against the saved FTP of 250 W",
            "Recorded in 2 pieces, each scored on its own and summed",
            "Piece 1: 65 min, normalized power 280 W, training stress score 136",
            "Piece 2: 60 min, normalized power 150 W, training stress score 36",
        ] {
            assert!(
                insights.iter().any(|insight| insight == line),
                "bug: no {line:?} in {insights:?}"
            );
        }
        assert_eq!(
            analysis.performance_metrics.normalized_power, None,
            "bug: one piece's power passed for the ride's"
        );

        // A recording of the whole ride gave it a TSS no piece recorded: the
        // pieces are named, and the number is not called their sum.
        let whole = ActivityBuilder::new("w", "Ride", SportType::Ride, start, 126 * 60, "w")
            .training_stress_score(150.0)
            .build();
        ride.fill_missing_from(&whole);
        let unsaved = analyse(&ride, &grading(no_zones(), None)).intelligence;
        for line in [
            "Training stress score: 150, over the whole session",
            "Recorded in 2 pieces",
        ] {
            assert!(
                unsaved.insights.iter().any(|insight| insight == line),
                "bug: no {line:?} in {:?}",
                unsaved.insights
            );
        }
    }

    /// A connection whose by-id read always misses, listing a Garmin
    /// auto-split: a 2-minute warm-up piece and the 58-minute session it
    /// belongs to, back to back, warm-up first (newest first).
    struct AutoSplitOnly {
        config: ProviderConfig,
    }

    #[async_trait]
    impl CoreFitnessProvider for AutoSplitOnly {
        fn name(&self) -> &'static str {
            "garmin"
        }

        fn config(&self) -> &ProviderConfig {
            &self.config
        }

        async fn set_credentials(&self, _: OAuth2Credentials) -> AppResult<()> {
            Ok(())
        }

        async fn is_authenticated(&self) -> bool {
            true
        }

        async fn refresh_token_if_needed(&self) -> AppResult<()> {
            Ok(())
        }

        async fn get_athlete(&self) -> AppResult<Athlete> {
            Err(AppError::internal("not read by this test"))
        }

        async fn get_activities_with_params(
            &self,
            _: &ActivityQueryParams,
        ) -> AppResult<Vec<Activity>> {
            let start = Timestamp::now() - Elapsed::hours(3);
            let main = ActivityBuilder::new(
                "main",
                "Morning Run",
                SportType::Run,
                start,
                3_480,
                "garmin",
            )
            .distance_meters(11_000.0)
            .build();
            let warm_up = ActivityBuilder::new(
                "warm-up",
                "Morning Run",
                SportType::Run,
                start + Elapsed::seconds(3_482),
                120,
                "garmin",
            )
            .distance_meters(300.0)
            .build();
            Ok(vec![warm_up, main])
        }

        async fn get_activities_cursor(
            &self,
            _: &PaginationParams,
        ) -> AppResult<CursorPage<Activity>> {
            Err(AppError::internal("not read by this test"))
        }

        async fn get_activity(&self, id: &str) -> AppResult<Activity> {
            Err(AppError::not_found(format!("activity {id}")))
        }
    }

    /// When the asked id misses, the recent workouts offered instead are the
    /// merged sessions the activity list shows, and the one analysed is a
    /// whole session, never a piece of one.
    #[tokio::test]
    async fn a_missed_id_offers_whole_sessions_not_their_pieces() {
        let provider = AutoSplitOnly {
            config: ProviderConfig {
                name: "garmin".to_owned(),
                auth_url: String::new(),
                token_url: String::new(),
                api_base_url: String::new(),
                revoke_url: None,
                default_scopes: Vec::new(),
            },
        };
        let recent = async {
            provider
                .get_activities(Some(MISSED_ID_RECENT_LIMIT), None)
                .await
                .map(Served::live)
        };
        let response = fetch_and_analyze_activity(
            &provider,
            None,
            Asked {
                activity_id: "unknown",
                user_uuid: Uuid::new_v4(),
                tenant_id: None,
                source: "Garmin",
                context: None,
                stored: None,
            },
            &grading(no_zones(), None),
            OutputFormat::Json,
            recent,
        )
        .await
        .unwrap();
        let result = response.result.expect("the substitute is analysed");
        let auto = &result["auto_selected"];
        assert_eq!(auto["selected_activity"], "main", "{result}");
        assert_eq!(
            auto["available_activities"].as_array().map(Vec::len),
            Some(1),
            "{result}"
        );
    }
}
