// ABOUTME: An uploaded .fit of a completed workout becomes one cached activity per session, filed under 'upload'
// ABOUTME: Decoded once, checked against the copies the athlete already holds, file and samples kept; nothing is made up

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Activity file uploads (carnet#818).
//!
//! An athlete uploads the `.fit` file of a completed workout. Each session in
//! it becomes an activity read like a provider's: it is served from the
//! activity cache under the [`UPLOAD`] key, so Home's recent list, the week
//! strip and calendar, the weekly volume and the agent's activity reads all
//! see it, through the activity store every provider's activities are kept
//! in (`pierre_services::live_activities`). Each kept session's per-sample series is decoded once, here, and
//! written to the one per-activity sample store (`activity_streams`,
//! `origin = 'upload'`, the file's keyed blob name as `source_ref`, carnet#1219), which
//! the series and route reads answer from
//! (`pierre_providers::upload_provider`). The file is kept in the originals
//! store (`pierre_providers::originals`: the deployment's blob store, with a
//! row in `uploaded_activity_files` naming it) as the source both were
//! decoded from, and an upload is refused where no blob store is placed: an
//! activity uploaded before the store held uploads is read from it until the
//! backfill ([`crate::services::upload_streams_backfill`]) writes its row.
//!
//! Each session's id is the file's keyed base and the session's index
//! (`upload-k<hex16>-<n>`, carnet#1701). A session the athlete already holds
//! is not written twice: the same file uploaded again names the same
//! activity ids, or the digest ids it had when uploaded before keyed ids
//! (`<sha>-<n>`), which are looked up too; and a workout a provider has
//! already synced is found by the session merger the Home list and the
//! agent's reads merge copies with. A file all of whose sessions are already
//! held is refused as a conflict; the error names the copy that holds the
//! first for the server's log, and the client reads the conflict's code.
//! A workout uploaded first and synced by a provider later is two cached
//! copies, which every reader merges into one session.
//!
//! The athlete can delete an uploaded activity, as Strava and intervals.icu
//! let them ([`delete_uploaded_activity`]): its cached row, its stored copy
//! and its samples go,
//! its shoe attribution goes or moves to another copy of the workout, and the
//! file goes with the last of its sessions. An upload or a deletion is a moment the
//! stored activities change, so either one drops the agent's cached lists and
//! recomputes the training-load rollup the way a provider capture does.

use std::iter;
use std::sync::Arc;

use bytes::Bytes;
use dravr_barrage::parse::fit::FitActivityFile;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_cache::CacheKey;
use pierre_core::constants::oauth_providers::UPLOAD;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Activity, TenantId};
use pierre_database::repositories::CachedRowsQuery;
use pierre_providers::backend_resolver::user_facing_name;
use pierre_providers::deduplication::{merge_duplicates, DedupConfig};
use pierre_providers::fit_decode::decode_bounded;
use pierre_providers::upload_provider::{
    file_sha256, parse_upload_activity_id, store_upload_series, upload_activity_id,
    upload_session_series, UploadedFileIds,
};
use pierre_services::live_activities::WriteOrigin;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::training_history_compute::rewarm_default_window;
use tracing::{info, warn};
use uuid::Uuid;

/// The largest file accepted: an eight-hour ride recorded every second is a
/// few megabytes, so anything past this is not one workout's file.
pub const MAX_UPLOAD_BYTES: usize = 16 * 1024 * 1024;

/// How far either side of a session the duplicate check reads the cache: the
/// merger pairs copies whose starts lie within an hour or so, and a day
/// either side holds every copy of a workout.
const DUPLICATE_WINDOW_HOURS: i64 = 24;

/// Most cached rows the duplicate check reads around one session.
const DUPLICATE_ROW_LIMIT: i64 = 200;

/// A copy of a workout the athlete already holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldCopy {
    /// The provider the athlete knows the copy from, by its user-facing slug.
    pub provider: String,
    /// That provider's id for it.
    pub id: String,
}

/// What an upload stored.
#[derive(Debug, Clone)]
pub struct UploadOutcome {
    /// The activities the file's new sessions became, in file order.
    pub stored: Vec<Activity>,
    /// The copies already held of the file's other sessions.
    pub already_held: Vec<HeldCopy>,
}

/// Decode `bytes` as a completed workout's `.fit` file and keep every session
/// the athlete does not already hold.
///
/// The file is decoded, hashed and its sessions' series read once, together,
/// on the blocking pool: all three are CPU-bound, and a 16 MiB upload would
/// otherwise hold a runtime worker, and every request scheduled on it, for
/// the length of the decode. The series of every session kept is written to
/// the sample store before its activity is cached, so a cached upload is
/// never read without its samples stored, save one uploaded before the
/// store held uploads.
///
/// # Errors
///
/// - [`AppError::invalid_input`] when the upload is empty or larger than
///   [`MAX_UPLOAD_BYTES`], is not a FIT file, is a FIT file of another kind
///   (a course, a workout), declares more fields than one workout records,
///   or holds no completed session;
/// - [`AppError::already_exists`] when every session in it is already held;
/// - a database error when a read or a write fails.
pub async fn upload_activity_file(
    runtime: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
    bytes: Bytes,
) -> AppResult<UploadOutcome> {
    if bytes.is_empty() {
        return Err(AppError::invalid_input("the upload holds no file"));
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(AppError::invalid_input(format!(
            "the file is larger than {} MiB",
            MAX_UPLOAD_BYTES / (1024 * 1024)
        )));
    }
    let decoding = bytes.clone(); // Safe: a refcount bump, not a copy of the file
    let originals = Arc::clone(runtime.originals());
    // Each session is named by the file's keyed base, never by its digest
    // (carnet#1701): the base is a MAC of the athlete and the digest.
    let (sessions, series, sha, base) = decode_bounded(move || {
        FitActivityFile::parse(&decoding).map(|file| {
            let sha = file_sha256(&decoding);
            let base = originals.upload_record_base(&tenant_id, user_id, &sha)?;
            let sessions = file_sessions(&file, |index| upload_activity_id(&base, index));
            let series = upload_session_series(&file, 0..file.session_count());
            Ok::<_, AppError>((sessions, series, sha, base))
        })
    })
    .await?
    .map_err(|e| AppError::invalid_input(format!("the file is not a completed activity: {e}")))??;

    let mut stored = Vec::with_capacity(sessions.len());
    let mut already_held = Vec::new();
    for session in sessions {
        match held_copy(runtime, tenant_id, user_id, &sha, &session).await? {
            Some(copy) => already_held.push(copy),
            None => stored.push(session),
        }
    }
    if stored.is_empty() {
        let first = already_held.first().map_or_else(String::new, |copy| {
            format!(" ({} activity {})", copy.provider, copy.id)
        });
        return Err(AppError::already_exists(format!(
            "the workout this file records{first}"
        )));
    }

    let kept: Vec<String> = stored
        .iter()
        .map(|session| session.id().to_owned())
        .collect();
    let kept_series: Vec<_> = series
        .into_iter()
        .filter(|(index, _)| kept.contains(&upload_activity_id(&base, *index)))
        .collect();
    let keyed_name = runtime
        .originals()
        .keyed_name(&tenant_id, user_id, &sha)?
        .to_string();
    let repos = runtime.repos();
    let synced_at = Timestamp::now();
    runtime
        .originals()
        .put_upload(&tenant_id, user_id, &sha, bytes.clone())
        .await?;
    store_upload_series(
        repos.activity_streams.as_ref(),
        &tenant_id,
        user_id,
        UploadedFileIds {
            id_base: &base,
            source_ref: &keyed_name,
        },
        &kept_series,
        synced_at,
    )
    .await?;
    runtime
        .live_activities()
        .ingest(
            user_id,
            tenant_id,
            UPLOAD,
            &stored,
            synced_at,
            WriteOrigin::Import,
        )
        .await?;
    after_stored_activities_changed(runtime, tenant_id, user_id).await;
    info!(
        %user_id,
        tenant_id = %tenant_id,
        sessions = stored.len(),
        already_held = already_held.len(),
        bytes = bytes.len(),
        "activity file uploaded"
    );
    Ok(UploadOutcome {
        stored,
        already_held,
    })
}

/// Delete one of the athlete's uploaded activities, and the file it came from
/// once none of that file's activities is left.
///
/// It goes through the activity store ([`LiveActivityStore::discard`](pierre_services::live_activities::LiveActivityStore::discard)),
/// which drops its record without refusing the file later, since the athlete
/// may upload it again (carnet#1482). The store's retraction lets the pair of
/// shoes it was attributed to go first, or hands it to another copy of the
/// same workout, and a release that fails stops the delete before the row
/// and its samples go, so the athlete's retry finds both in place.
///
/// Scoped to the athlete and the tenant: an id they did not upload here —
/// another athlete's, or a provider's activity — is not found.
///
/// # Errors
///
/// - [`AppError::not_found`] when the athlete holds no uploaded activity with
///   that id in this tenant (a retry of a delete that removed the activity
///   but failed to delete its file finishes that delete instead);
/// - a database error when a read or a delete fails.
pub async fn delete_uploaded_activity(
    runtime: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
    activity_id: &str,
) -> AppResult<()> {
    let not_found = || AppError::not_found(format!("uploaded activity {activity_id}"));
    let parsed = parse_upload_activity_id(activity_id).ok_or_else(not_found)?;
    // A keyed id names its file through the file's row; one whose row is
    // gone names no file left to delete.
    let file = runtime
        .originals()
        .file_of_activity(&tenant_id, user_id, parsed)
        .await?;
    // A row the cache served before the store kept uploads is not the
    // store's, and is deleted all the same: it counts as removed too.
    let cached = runtime
        .repos()
        .activity_cache
        .get_cached_activity(user_id, &tenant_id, UPLOAD, activity_id)
        .await?
        .is_some();
    let held = runtime
        .live_activities()
        .discard(user_id, tenant_id, UPLOAD, activity_id)
        .await?;
    if !(cached || held) {
        // A delete that failed part-way removed the activity and left its
        // file: the retry finishes deleting the file, then answers done.
        if let Some(sha) = &file {
            if finish_file_delete(runtime, &tenant_id, user_id, sha).await? {
                info!(%user_id, tenant_id = %tenant_id, activity_id, "uploaded file left by an interrupted delete was deleted");
                return Ok(());
            }
        }
        return Err(not_found());
    }
    let file_deleted = match &file {
        Some(sha) => finish_file_delete(runtime, &tenant_id, user_id, sha).await?,
        None => false,
    };
    after_stored_activities_changed(runtime, tenant_id, user_id).await;
    info!(
        %user_id,
        tenant_id = %tenant_id,
        activity_id,
        file_deleted,
        "uploaded activity deleted"
    );
    Ok(())
}

/// Delete the file `sha` once no activity it became is cached any more;
/// whether it was deleted.
async fn finish_file_delete(
    runtime: &Arc<dyn ToolRuntime>,
    tenant_id: &TenantId,
    user_id: Uuid,
    sha: &str,
) -> AppResult<bool> {
    if runtime
        .repos()
        .uploaded_activity_files
        .file_backs_cached_activity(tenant_id, user_id, sha)
        .await?
    {
        return Ok(false);
    }
    runtime
        .originals()
        .delete_upload(tenant_id, user_id, sha)
        .await
}

/// The activities of `file`'s sessions, each with the moving time its device
/// wrote (`total_moving_time`), which the file's own activities leave out.
fn file_sessions(file: &FitActivityFile, id_of: impl Fn(usize) -> String) -> Vec<Activity> {
    file.session_builders(id_of, "", UPLOAD)
        .into_iter()
        .enumerate()
        .map(|(index, session)| {
            session
                .moving_time_seconds_opt(file.session_moving_seconds(index))
                .build()
        })
        .collect()
}

/// The copy of `session` the athlete already holds in this tenant, if any:
/// the same session from an earlier upload of the same file `sha` (under its
/// keyed id, or under the digest id a file uploaded before keyed ids gave
/// it), or a copy of the same workout the session merger pairs it with.
async fn held_copy(
    runtime: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
    sha: &str,
    session: &Activity,
) -> AppResult<Option<HeldCopy>> {
    let cache = &runtime.repos().activity_cache;
    let digest_id =
        parse_upload_activity_id(session.id()).map(|id| upload_activity_id(sha, id.index()));
    let ids = iter::once(session.id()).chain(digest_id.as_deref());
    for id in ids {
        if cache
            .get_cached_activity(user_id, &tenant_id, UPLOAD, id)
            .await?
            .is_some()
        {
            return Ok(Some(HeldCopy {
                provider: UPLOAD.to_owned(),
                id: id.to_owned(),
            }));
        }
    }
    let window = Elapsed::hours(DUPLICATE_WINDOW_HOURS);
    let end = session.start_date()
        + Elapsed::seconds(i64::try_from(session.duration_seconds()).unwrap_or(i64::MAX));
    let rows = cache
        .get_cached_activity_rows(
            user_id,
            &tenant_id,
            &CachedRowsQuery::window(
                session.start_date() - window,
                end + window,
                DUPLICATE_ROW_LIMIT,
            ),
        )
        .await?;
    Ok(paired_copy(
        session,
        rows.into_iter().map(|row| (row.provider, row.activity)),
    ))
}

/// The held copy the session merger pairs `session` with, if any.
fn paired_copy(
    session: &Activity,
    held: impl Iterator<Item = (String, Activity)>,
) -> Option<HeldCopy> {
    let held: Vec<(String, Activity)> = held.collect();
    let mut recordings = vec![session.clone()];
    recordings.extend(held.iter().map(|(_, activity)| activity.clone()));
    let (_, report) = merge_duplicates(recordings, &DedupConfig::from_env());
    let group = report
        .groups
        .iter()
        .find(|group| group.fragment_ids.iter().any(|id| id == session.id()))?;
    group
        .fragment_ids
        .iter()
        .filter(|id| *id != session.id())
        .find_map(|id| held.iter().find(|(_, activity)| activity.id() == id))
        .map(|(provider, activity)| HeldCopy {
            provider: user_facing_name(provider).to_owned(),
            id: activity.id().to_owned(),
        })
}

/// What an upload or a deletion changes beyond the stored rows: the agent's
/// cached lists are dropped and the training-load rollup is recomputed, both
/// best effort — the rows are already written, and a rollup that fails to
/// warm is recomputed on the next capture or ask.
pub(crate) async fn after_stored_activities_changed(
    runtime: &Arc<dyn ToolRuntime>,
    tenant_id: TenantId,
    user_id: Uuid,
) {
    forget_cached_lists(runtime, tenant_id, user_id).await;
    if let Err(e) = rewarm_default_window(runtime, tenant_id, user_id).await {
        warn!(%user_id, error = %e, "training-load rollup not recomputed after an upload change");
    }
}

/// Drop the agent's cached activity lists for the athlete, so the next
/// question about their training sees the new workout rather than a list
/// cached before it. Best effort: a list that stays cached ages out with its
/// TTL.
async fn forget_cached_lists(runtime: &Arc<dyn ToolRuntime>, tenant_id: TenantId, user_id: Uuid) {
    let pattern = CacheKey::user_pattern(tenant_id, user_id, "*");
    if let Err(e) = runtime.cache().invalidate_pattern(&pattern).await {
        warn!(%user_id, error = %e, "cached activity lists not dropped after an upload change");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::models::{ActivityBuilder, SportType};
    use pierre_test_support::fit::FitWorkout;

    #[test]
    fn an_uploaded_ride_carries_the_moving_time_its_device_wrote() {
        let start = Timestamp::parse_from_rfc3339("2026-10-01T07:00:00Z").unwrap();
        let stored = |workout: FitWorkout| {
            let file = FitActivityFile::parse(&workout.encode()).unwrap();
            file_sessions(&file, |index| format!("file-{index}"))
        };
        let ride = FitWorkout::ride(start, 600);
        let sessions = stored(ride.with_moving_time(480));
        assert_eq!(sessions.len(), 1, "one session in the file");
        assert_eq!(sessions[0].id(), "file-0", "bug: the session's id");
        assert_eq!(
            (
                sessions[0].duration_seconds(),
                sessions[0].moving_time_seconds()
            ),
            (600, Some(480)),
            "bug: the file's moving time dropped"
        );
        assert_eq!(
            stored(ride)[0].moving_time_seconds(),
            None,
            "bug: a moving time no device wrote"
        );
    }

    fn ride(id: &str, provider: &str, minutes_later: i64, distance: f64) -> Activity {
        let start = Timestamp::parse_from_rfc3339("2026-10-01T07:00:00Z")
            .ok()
            .unwrap_or_else(|| panic!("a valid instant"))
            + Elapsed::minutes(minutes_later);
        ActivityBuilder::new(id, "Ride", SportType::Ride, start, 3_600, provider)
            .distance_meters(distance)
            .build()
    }

    #[test]
    fn a_provider_copy_of_the_same_workout_is_the_held_copy() {
        let upload = ride("file-0", UPLOAD, 0, 30_000.0);
        let strava = ride("123", "strava", 1, 30_100.0);
        let copy = paired_copy(&upload, [("strava".to_owned(), strava)].into_iter());
        assert_eq!(
            copy,
            Some(HeldCopy {
                provider: "strava".to_owned(),
                id: "123".to_owned(),
            })
        );
    }

    #[test]
    fn another_workout_the_same_day_is_not_a_copy() {
        let upload = ride("file-0", UPLOAD, 0, 30_000.0);
        let evening = ride("456", "strava", 600, 12_000.0);
        assert_eq!(
            paired_copy(&upload, [("strava".to_owned(), evening)].into_iter()),
            None
        );
    }

    #[test]
    fn a_mirror_backend_copy_is_named_by_the_provider_it_mirrors() {
        let upload = ride("file-0", UPLOAD, 0, 30_000.0);
        let garmin = ride("g-9", "sciotte_garmin", 0, 30_000.0);
        let copy = paired_copy(&upload, [("sciotte_garmin".to_owned(), garmin)].into_iter());
        assert_eq!(copy.map(|copy| copy.provider), Some("garmin".to_owned()));
    }
}
