// ABOUTME: Barrage's ProjectionSink in the platform: imported records into cached_activities, wellness into the wellness store
// ABOUTME: Samples first (origin='archive', the original's blob name as source_ref), then the rows, bests and list refresh

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Serving what an import stored
//!
//! dravr-barrage keeps the imported records and their originals; the platform
//! serves them the way it serves every provider's activities, so every tool
//! reads an imported history unchanged. Each chunk barrage commits is
//! projected here, idempotently (a retried chunk projects the same rows
//! again):
//!
//! 1. each record's decoded samples into the one per-activity sample store,
//!    `activity_streams`, with `origin = 'archive'`, the source key as the
//!    provider and the original's blob name as `source_ref` (its keyed name,
//!    or its content digest while it keeps its content name), at the format
//!    version barrage decoded them to — before the row they belong to, so a
//!    cached archive activity is never read without its samples;
//! 2. the records' activities into the activity cache under the source key
//!    (`strava_archive`, `whoop_archive`, ...), which no provider sync prunes,
//!    and, for a record that replaces one stored under another id, what was
//!    kept beside the replaced one re-filed under it
//!    ([`move_replaced_rows`]);
//! 3. the best efforts each run with samples sets, recorded without an
//!    announcement (an import is history, not news);
//! 4. the gear the export named for each run, walk or hike, attributed in the
//!    athlete's gear ledger unless the workout already holds a pair
//!    ([`attribute_imported_gear`]);
//! 5. once per chunk, the agent's cached lists dropped and the training-load
//!    rollup recomputed.
//!
//! The wellness an export holds (the Garmin, Apple Health and WHOOP
//! archives' nights and days) is written through the one wellness
//! projection, [`wellness_projection::project`], under the
//! source key and a data source named for it, as rows every merged read
//! sees: a night whole, each day record as a partial summary, since each
//! file of the export carries only some of a day's readings and none
//! retracts another's. Readings measured as SDNN go to their own series.
//! The T2–T3 records an export holds (glucose, cycle tracking, clinical
//! records) are stored too, whatever the athlete allowed
//! (`pierre_services::health_records::store_sensitive`): the tier consent
//! gates who else reads them.
//! Retracting a source deletes every row the key
//! contributed, its samples and wellness included.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_barrage::cageux::models::TimeSeriesData;
use dravr_barrage::{
    ActivityId, ActivityRecord, BarrageError, ProjectionSink, RetractReason, Scope, SourceKey,
    WellnessRecords,
};
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{Activity, DataSource, DeviceType, TenantId};
use pierre_database::repositories::{ActivityStreamsWrite, PurgeReason, StreamOrigin};
use pierre_database::RepositoryRegistry;
use pierre_services::activity_cache_sink::{
    erase_activities, move_replaced_rows, project_cached_activities, projection_error,
    retract_activities, scope_ids, LiveCacheSink,
};
use pierre_services::wellness_projection::{self, WellnessFiling, WellnessModes};
use pierre_services::wellness_store::WellnessWriteMode;
use pierre_tool_runtime::runtime::ToolRuntime;
use tracing::info;
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::activity_upload::after_stored_activities_changed;
use crate::services::gear_ledger::{attribute_imported_gear, ImportedGear};

/// The `source` a data source carries for series an archive import wrote.
const ARCHIVE_SOURCE_MARKER: &str = "archive";

/// Projects barrage's chunks into the platform's stores.
///
/// A live source's records project into the activity cache alone, through
/// the live ingest's own sink ([`LiveCacheSink`]), which this one hands them
/// to. An archive's project its samples, best efforts and gear too, and need
/// the server.
pub struct CachedActivitiesSink {
    repos: Arc<RepositoryRegistry>,
    resources: Arc<ServerContext>,
    live: LiveCacheSink,
}

impl fmt::Debug for CachedActivitiesSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedActivitiesSink")
            .finish_non_exhaustive()
    }
}

impl CachedActivitiesSink {
    /// A sink over `resources`' stores, for every source.
    #[must_use]
    pub fn new(resources: Arc<ServerContext>) -> Self {
        let repos = Arc::clone(&resources.common.repos);
        Self {
            live: LiveCacheSink::new(Arc::clone(&repos)),
            repos,
            resources,
        }
    }

    /// Tell the stored-activity readers what changed.
    async fn activities_changed(&self, tenant_id: TenantId, user_id: Uuid) {
        let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&self.resources);
        after_stored_activities_changed(&runtime, tenant_id, user_id).await;
    }
}

#[async_trait]
impl ProjectionSink for CachedActivitiesSink {
    async fn project(
        &self,
        scope: &Scope,
        source: SourceKey,
        rows: &[ActivityRecord],
        series: &[Option<TimeSeriesData>],
    ) -> Result<(), BarrageError> {
        if rows.is_empty() {
            return Ok(());
        }
        if !source.is_archive() {
            return self.live.project(scope, source, rows, series).await;
        }
        let (tenant_id, user_id) = scope_ids(scope);
        let repos = &self.repos;
        let synced_at = Timestamp::now();
        for (row, samples) in rows.iter().zip(series) {
            let Some(samples) = samples else {
                continue;
            };
            // The name the original is kept under, never its digest in
            // clear: a keyed name says nothing of the bytes (carnet#1542).
            let source_ref = row
                .provenance
                .original
                .map(|original| original.id.to_string());
            repos
                .activity_streams
                .upsert_activity_streams(&ActivityStreamsWrite {
                    tenant_id: &tenant_id,
                    user_id,
                    provider: source.as_str(),
                    activity_id: row.activity_id.as_str(),
                    origin: StreamOrigin::Archive,
                    source_ref: source_ref.as_deref(),
                    streams: samples,
                    synced_at,
                })
                .await
                .map_err(|e| projection_error(&e))?;
        }
        let activities: Vec<Activity> = rows.iter().map(|row| row.activity.clone()).collect();
        project_cached_activities(repos, tenant_id, user_id, source, &activities, synced_at)
            .await?;
        // A record that replaces one stored under another id (a re-import, the
        // Apple re-key) takes what was kept beside it before the store
        // retracts the replaced one.
        move_replaced_rows(repos, tenant_id, user_id, source, rows).await?;
        // Best efforts are measured where the health sync is built in, as
        // the seed of a connected athlete's are.
        #[cfg(feature = "health-sync")]
        self.record_bests(tenant_id, user_id, &activities, series)
            .await?;
        let gear: Vec<ImportedGear<'_>> = rows
            .iter()
            .filter_map(|row| {
                row.provenance
                    .source_gear
                    .as_deref()
                    .map(|gear_name| ImportedGear {
                        activity: &row.activity,
                        gear_name,
                    })
            })
            .collect();
        attribute_imported_gear(repos, user_id, &tenant_id, source.as_str(), &gear)
            .await
            .map_err(|e| projection_error(&e))?;
        self.activities_changed(tenant_id, user_id).await;
        Ok(())
    }

    async fn project_wellness(
        &self,
        scope: &Scope,
        source: SourceKey,
        wellness: &WellnessRecords,
    ) -> Result<(), BarrageError> {
        if wellness.is_empty() {
            return Ok(());
        }
        let (tenant_id, user_id) = scope_ids(scope);
        let key = source.as_str();
        let filing = WellnessFiling {
            tenant_id,
            user_id,
            provider: key,
            data_source: DataSource {
                id: Uuid::new_v4().to_string(),
                user_id: user_id.to_string(),
                provider: key.to_owned(),
                device_model: None,
                software_version: None,
                source: Some(ARCHIVE_SOURCE_MARKER.to_owned()),
                device_type: DeviceType::Unknown,
                original_source_name: None,
            },
            // Each file of an export carries only some of a day's readings,
            // and none retracts another's.
            modes: WellnessModes {
                recovery: WellnessWriteMode::PartialSummary,
                body: WellnessWriteMode::PartialSummary,
                daily_activity: WellnessWriteMode::PartialSummary,
            },
            label: "archive import",
        };
        let counts = wellness_projection::project(&self.repos, filing, wellness, Timestamp::now())
            .await
            .map_err(|e| projection_error(&e))?;
        let sensitive = counts.sensitive;
        info!(
            %user_id,
            source = key,
            sleep = wellness.sleep.len(),
            recovery = wellness.recovery.len(),
            body = wellness.body.len(),
            daily_activity = wellness.daily_activity.len(),
            hrv_sdnn = wellness.hrv_sdnn.len(),
            glucose = sensitive.glucose,
            glucose_dropped = sensitive.glucose_dropped,
            self_reports = sensitive.self_reports,
            clinical = sensitive.clinical,
            "imported wellness stored"
        );
        Ok(())
    }

    async fn retract(
        &self,
        scope: &Scope,
        source: SourceKey,
        ids_to_retract: Option<&[ActivityId]>,
        reason: RetractReason,
    ) -> Result<(), BarrageError> {
        let (tenant_id, user_id) = scope_ids(scope);
        let repos = &self.repos;
        let key = source.as_str();
        match ids_to_retract {
            // A live source's records stop being served as the live sink
            // stops serving them.
            None if !source.is_archive() => {
                self.live.retract(scope, source, None, reason).await?;
            }
            None => {
                let purge = repos
                    .provider_data
                    .purge_user_provider_data(
                        user_id,
                        &tenant_id,
                        key,
                        PurgeReason::AthleteDeletedImport,
                    )
                    .await
                    .map_err(|e| projection_error(&e))?;
                // A provider purge spares samples it did not push; an imported
                // source's go with the source.
                let samples = repos
                    .activity_streams
                    .delete_provider_activity_streams(&tenant_id, user_id, key)
                    .await
                    .map_err(|e| projection_error(&e))?;
                info!(%user_id, source = key, removed = purge.total(), samples, "imported history retracted");
            }
            // The athlete deleted them: each one's cached row and what is
            // kept beside it go in one transaction, after its gear, so a
            // failure leaves the activity whole for the retried step.
            Some(activity_ids) if reason == RetractReason::Erased => {
                erase_activities(repos, tenant_id, user_id, source, activity_ids).await?;
            }
            // A gear release that fails stops the retraction before anything
            // goes, so the retried step finds each whole.
            Some(activity_ids) => {
                retract_activities(repos, scope, source, activity_ids, reason).await?;
            }
        }
        self.activities_changed(tenant_id, user_id).await;
        Ok(())
    }
}

impl CachedActivitiesSink {
    /// The best efforts the chunk's runs set, measured on their samples and
    /// recorded without an announcement.
    #[cfg(feature = "health-sync")]
    async fn record_bests(
        &self,
        tenant_id: TenantId,
        user_id: Uuid,
        activities: &[Activity],
        series: &[Option<TimeSeriesData>],
    ) -> Result<(), BarrageError> {
        use pierre_services::personal_bests::is_measured_sport;

        let bests = self.resources.personal_bests();
        for (activity, samples) in activities.iter().zip(series) {
            let Some(samples) = samples else {
                continue;
            };
            if !is_measured_sport(activity.sport_type()) {
                continue;
            }
            bests
                .record_run(user_id, tenant_id, activity, Some(samples), false)
                .await
                .map_err(|e| projection_error(&e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use dravr_barrage::parse::SERIES_FORMAT_VERSION;
    use pierre_database::repositories::STREAMS_FORMAT_VERSION;

    /// Both numbers are stored: barrage decodes a series at its version and
    /// the sample store records that version with it, so the two must agree
    /// or a projected row would be read under the wrong gap rules.
    #[test]
    fn the_sample_store_records_the_format_barrage_decodes_to() {
        assert_eq!(
            STREAMS_FORMAT_VERSION, SERIES_FORMAT_VERSION,
            "a stored format version both sides persist"
        );
    }
}
