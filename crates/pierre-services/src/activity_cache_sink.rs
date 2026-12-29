// ABOUTME: The activity store's projection into cached_activities: the cache's one writer, and its live-source sink
// ABOUTME: A live read's rows land at their sync stamp; a retraction releases gear, drops rows and samples, erases or expires

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Serving what the activity store keeps
//!
//! dravr-barrage keeps every provider's activities; the platform serves them
//! from `cached_activities`, which every reader reads. This module is the one
//! place that table is written
//! ([`project_cached_activities`](crate::activity_cache_sink::project_cached_activities)),
//! and the sink that projects a live source's records there
//! ([`LiveCacheSink`](crate::activity_cache_sink::LiveCacheSink)): the activity
//! cache only, each read's rows at the sync stamp the read gave them.
//!
//! The retraction of named records
//! ([`retract_activities`](crate::activity_cache_sink::retract_activities)) is
//! shared by every source: each one's gear attribution is released, its cached
//! row and samples deleted, and an expiry settled: routes, sync state,
//! attestation. A deletion releases the gear the same way, then takes the
//! cached row and every row kept beside the record in one transaction
//! ([`erase_activities`](crate::activity_cache_sink::erase_activities)). A record that
//! replaces one stored under another id takes what was kept beside it first
//! ([`move_replaced_rows`](crate::activity_cache_sink::move_replaced_rows)). An imported archive's
//! projection — samples, best efforts and gear beside the rows — needs the
//! server, and lives there
//! (`pierre_mcp_server::services::archive_import::sink`); it writes its rows
//! and retracts its records through this module.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_barrage::cageux::models::TimeSeriesData;
use dravr_barrage::{
    ActivityId, ActivityRecord, BarrageError, LiveSource, ProjectionSink, RetractReason, Scope,
    SourceKey, WellnessRecords,
};
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppError;
use pierre_core::models::{Activity, TenantId};
use pierre_database::repositories::ReplacedActivity;
use pierre_database::RepositoryRegistry;
use pierre_providers::backend_resolver::activity_origin;
use pierre_providers::precedence::same_service_keys;
use tracing::{info, warn};
use uuid::Uuid;

use crate::gear_release::release_activity_gear;

/// The platform's ids for `scope`.
#[must_use]
pub fn scope_ids(scope: &Scope) -> (TenantId, Uuid) {
    (TenantId::from_uuid(scope.tenant_id.0), scope.user_id.0)
}

/// A platform error as the projection error barrage retries the step on.
#[must_use]
pub fn projection_error(error: &AppError) -> BarrageError {
    BarrageError::Projection(error.to_string())
}

/// Write `activities` of `source` into the activity cache, each row stamped
/// `synced_at`: the one write of `cached_activities` the activity store's
/// projections make, live or archive.
///
/// # Errors
///
/// A projection error when the cache write fails.
pub async fn project_cached_activities(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    source: SourceKey,
    activities: &[Activity],
    synced_at: Timestamp,
) -> Result<(), BarrageError> {
    repos
        .activity_cache
        .upsert_activities_synced_at(user_id, &tenant_id, source.as_str(), activities, synced_at)
        .await
        .map_err(|e| projection_error(&e))?;
    Ok(())
}

/// Re-file what the platform keeps beside a replaced activity under the id
/// that replaces it.
///
/// For each of `rows` that replaces a record stored under another id (its
/// `provenance.legacy_id`): samples, route read, conversation link, best
/// efforts, route summary, and the cached row's place and stored detail
/// (`ProviderDataRepository::move_replaced_activities`).
///
/// Run by every projection right after the rows are cached, so the
/// replacing row stands to carry onto, and before the activity store
/// retracts the replaced record ([`retract_activities`]), which deletes its
/// cached row and samples and hands its gear to the replacing copy. The
/// replaced id stays on the record as its alias, so later projections of it
/// run this again and find nothing left to move.
///
/// # Errors
///
/// A projection error when the move fails; nothing is moved then, and the
/// retried step moves it.
pub async fn move_replaced_rows(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    source: SourceKey,
    rows: &[ActivityRecord],
) -> Result<(), BarrageError> {
    let replaced: Vec<ReplacedActivity<'_>> = rows
        .iter()
        .filter_map(|row| {
            let legacy = row.provenance.legacy_id.as_ref()?;
            if *legacy == row.activity_id {
                return None;
            }
            Some(ReplacedActivity {
                replaced_id: legacy.as_str(),
                replacing_id: row.activity_id.as_str(),
            })
        })
        .collect();
    if replaced.is_empty() {
        return Ok(());
    }
    let key = source.as_str();
    let moved = repos
        .provider_data
        .move_replaced_activities(user_id, &tenant_id, key, &replaced)
        .await
        .map_err(|e| projection_error(&e))?;
    if moved > 0 {
        info!(%user_id, source = key, activities = replaced.len(), moved, "replaced activities' rows re-filed");
    }
    Ok(())
}

/// Stop serving the records `activity_ids` of `source`: gear released, rows
/// and samples deleted.
///
/// When retention expired them, their routes go too, the provider's activity
/// sync state is reset and the purge attested. What else is kept beside a
/// record stays: a deletion of it, the athlete's or the provider's, goes
/// through [`erase_activities`] instead, while a record retired because another
/// replaced it had it moved by the replacing record's projection
/// ([`move_replaced_rows`]), and a record taken back or evicted for a read
/// to bring again keeps it for that read.
///
/// An athlete retries the deletion of an archive or of a file they uploaded
/// when it failed, so its gear release stops it (`athlete_retries`). A
/// provider's deletion arrives once, from a webhook: its row goes even when
/// the release fails, since a row kept past its deletion costs every refresh
/// of its window, where a kept attribution costs only the pair's total.
///
/// # Errors
///
/// A projection error when a row or its samples cannot be deleted, the
/// expiry cannot be attested, or an archive record's gear cannot be released.
pub async fn retract_activities(
    repos: &RepositoryRegistry,
    scope: &Scope,
    source: SourceKey,
    activity_ids: &[ActivityId],
    reason: RetractReason,
) -> Result<(), BarrageError> {
    let (tenant_id, user_id) = scope_ids(scope);
    let key = source.as_str();
    for id in activity_ids {
        let released = release_activity_gear(repos, user_id, &tenant_id, key, id.as_str()).await;
        match released {
            Ok(()) => {}
            Err(e) if athlete_retries(source) => return Err(projection_error(&e)),
            Err(e) => {
                warn!(%user_id, source = key, activity_id = id.as_str(), error = %e, "gear attribution not released; the activity goes anyway");
            }
        }
        repos
            .activity_cache
            .delete_cached_activity(user_id, &tenant_id, key, id.as_str())
            .await
            .map_err(|e| projection_error(&e))?;
        repos
            .activity_streams
            .delete_activity_streams(&tenant_id, user_id, key, id.as_str())
            .await
            .map_err(|e| projection_error(&e))?;
    }
    // Retention expired these: their routes go, the sync state that called
    // their window fresh and backfilled is reset so the next read fetches it
    // again, and the attestation says so, as the provider cache sweep's did.
    if reason == RetractReason::Expired {
        let ids: Vec<&str> = activity_ids.iter().map(ActivityId::as_str).collect();
        repos
            .provider_data
            .expire_provider_activities(user_id, &tenant_id, key, &ids)
            .await
            .map_err(|e| projection_error(&e))?;
    }
    Ok(())
}

/// Stop serving `source`'s `activity_ids` and delete what is kept beside each.
///
/// The ids were deleted by the athlete or by the provider. Each one's gear
/// attribution is released as [`retract_activities`] releases it; then, in
/// one transaction per activity
/// (`ProviderDataRepository::erase_provider_activities`), go its cached row,
/// samples, route read, pushed file, conversation link (never the
/// conversation, which is the athlete's), route summary, and the best-effort
/// scan and personal bests its run set, which stop being served and are
/// measured again from the athlete's other runs.
///
/// The row and its kept rows go together or not at all: a failed erasure
/// leaves the activity served with its best and every kept row (its gear,
/// released first, stays released), and the repeated deletion finds the row
/// and erases it all; never a row gone with its best still served and
/// nothing left to name it. Never run by a retraction that a later read
/// undoes — a write taken back, a window evicted on an empty answer — whose
/// activity comes back under the same id and finds its rows.
/// An activity its grant may no longer see is no such retraction: it is
/// erased, and starts afresh if it is shown again.
///
/// A run's personal bests and scan go under any key of the run's service
/// (`precedence::same_service_keys` of its origin), once no other key's
/// cached copy of the run stands: the grant's copy, its mirror's and the
/// imported export's share the id but not always the key. Another service's
/// best is never reached, though a run of it may carry the same id string.
///
/// A cached row that cannot be read (it no longer decodes) does not stop its
/// erasure: its bests are then named by its key's own service, as a row
/// already gone names them, and a provider's deletion releases what gear it
/// can and erases the row all the same.
///
/// # Errors
///
/// A projection error when an athlete-retried gear release fails (a row that
/// cannot be read fails it too) or the erasure fails; the activity the error
/// names, and every one after it, is still served then, with its kept rows.
pub async fn erase_activities(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    source: SourceKey,
    activity_ids: &[ActivityId],
) -> Result<(), BarrageError> {
    let key = source.as_str();
    for id in activity_ids {
        let best_keys = erased_run_best_keys(repos, tenant_id, user_id, key, id).await;
        let released = release_activity_gear(repos, user_id, &tenant_id, key, id.as_str()).await;
        match released {
            Ok(()) => {}
            Err(e) if athlete_retries(source) => return Err(projection_error(&e)),
            Err(e) => {
                warn!(%user_id, source = key, activity_id = id.as_str(), error = %e, "gear attribution not released; the activity goes anyway");
            }
        }
        let named_by: Vec<&str> = best_keys.iter().map(String::as_str).collect();
        let removed = repos
            .provider_data
            .erase_provider_activities(user_id, &tenant_id, key, &[id.as_str()], &named_by)
            .await
            .map_err(|e| projection_error(&e))?;
        info!(%user_id, source = key, activity_id = id.as_str(), removed = removed.total(), "erased activity and its kept rows deleted");
    }
    Ok(())
}

/// The keys an erased run's personal bests and scans are named under: its
/// service's keys ([`same_service_keys`]), the service read from the run's
/// cached row while it stands.
///
/// A row that cannot be read (it no longer decodes) is erased all the same:
/// a deletion never needs the row it deletes to decode. A mirror's row names
/// the service it signed in to; a row already gone, or unreadable, names its
/// key's own.
async fn erased_run_best_keys(
    repos: &RepositoryRegistry,
    tenant_id: TenantId,
    user_id: Uuid,
    key: &str,
    id: &ActivityId,
) -> Vec<String> {
    let cached = match repos
        .activity_cache
        .get_cached_activity(user_id, &tenant_id, key, id.as_str())
        .await
    {
        Ok(cached) => cached,
        Err(e) => {
            warn!(%user_id, source = key, activity_id = id.as_str(), error = %e, "erased activity's cached row unreadable; its bests are named by its key's own service");
            None
        }
    };
    let origin = cached.as_ref().map_or_else(
        || activity_origin(key, None),
        |activity| activity_origin(activity.provider(), activity.source()),
    );
    same_service_keys(origin)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Whether a deletion of `source`'s records is the athlete's own, which they
/// retry when it fails: an imported archive's, or a file they uploaded.
///
/// A phone's health store is not one: a workout deleted there is erased
/// (`LiveActivityStore::erase`, the provider deleted it), never discarded for
/// the athlete to bring in again, and a whole store's data goes through the
/// provider purge.
fn athlete_retries(source: SourceKey) -> bool {
    source.is_archive() || source == SourceKey::Live(LiveSource::Upload)
}

/// The refusal a live sink answers an archive's chunk with.
fn archive_refused() -> BarrageError {
    BarrageError::Projection("an archive projects through the server's sink".to_owned())
}

/// Projects a live source's records into the activity cache.
///
/// It holds the repositories alone: every live read, push and upload is kept
/// through it, and the retention sweep retracts expired records through it.
pub struct LiveCacheSink {
    repos: Arc<RepositoryRegistry>,
}

impl fmt::Debug for LiveCacheSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveCacheSink").finish_non_exhaustive()
    }
}

impl LiveCacheSink {
    /// A live sink over `repos`' activity cache.
    #[must_use]
    pub const fn new(repos: Arc<RepositoryRegistry>) -> Self {
        Self { repos }
    }
}

#[async_trait]
impl ProjectionSink for LiveCacheSink {
    /// The activity cache only, each read's rows at the sync stamp the read
    /// gave them (`provenance.ingested_at`).
    async fn project(
        &self,
        scope: &Scope,
        source: SourceKey,
        rows: &[ActivityRecord],
        _series: &[Option<TimeSeriesData>],
    ) -> Result<(), BarrageError> {
        if rows.is_empty() {
            return Ok(());
        }
        if source.is_archive() {
            return Err(archive_refused());
        }
        let (tenant_id, user_id) = scope_ids(scope);
        let synced_at = rows
            .iter()
            .map(|row| row.provenance.ingested_at)
            .max()
            .unwrap_or_else(Timestamp::now);
        let activities: Vec<Activity> = rows.iter().map(|row| row.activity.clone()).collect();
        project_cached_activities(
            &self.repos,
            tenant_id,
            user_id,
            source,
            &activities,
            synced_at,
        )
        .await?;
        move_replaced_rows(&self.repos, tenant_id, user_id, source, rows).await
    }

    /// A live read carries no wellness: only an archive's does.
    async fn project_wellness(
        &self,
        _scope: &Scope,
        _source: SourceKey,
        wellness: &WellnessRecords,
    ) -> Result<(), BarrageError> {
        if wellness.is_empty() {
            return Ok(());
        }
        Err(archive_refused())
    }

    async fn retract(
        &self,
        scope: &Scope,
        source: SourceKey,
        ids_to_retract: Option<&[ActivityId]>,
        reason: RetractReason,
    ) -> Result<(), BarrageError> {
        match ids_to_retract {
            Some(activity_ids) => {
                retract_activities(&self.repos, scope, source, activity_ids, reason).await
            }
            // A live source is deleted by a provider purge
            // (`crate::provider_purge`), which deletes and attests every row
            // the provider contributed, for the reason it knows, before the
            // store deletes its records. The projection stops serving the
            // source's activities, whatever that purge left; it attests
            // nothing, so the purge's row is the only one.
            None if !source.is_archive() => {
                let (tenant_id, user_id) = scope_ids(scope);
                let key = source.as_str();
                let removed = self
                    .repos
                    .activity_cache
                    .delete_provider_activities(user_id, &tenant_id, key)
                    .await
                    .map_err(|e| projection_error(&e))?;
                info!(%user_id, source = key, removed, "live source retracted");
                Ok(())
            }
            None => Err(archive_refused()),
        }
    }
}
