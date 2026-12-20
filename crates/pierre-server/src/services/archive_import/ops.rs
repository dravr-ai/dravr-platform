// ABOUTME: The athlete's import operations: check a link, start, follow, cancel, read the report, delete the history
// ABOUTME: And run_step, the one step a Cloud Tasks delivery or the in-process runner executes, naming the next

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Import operations
//!
//! Every operation acts in the athlete's [`Scope`] (their tenant and account)
//! and on one of the [`OFFERED_SOURCES`] (`strava_archive`, `garmin_archive`,
//! `apple_health_archive`, `coros_archive`, `whoop_archive`). One import per source runs at a time: a second start
//! answers a conflict while the first is not final (barrage's partial unique
//! index).
//!
//! An athlete who has asked the service for their export but not yet received
//! the link has an import *waiting for its link* (`awaiting_link`), which
//! expires after [`AWAITING_LINK_DAYS`]. Pasting the link cancels that
//! placeholder and starts the import with the link, in one request.
//!
//! A source whose export is a file the athlete holds takes an upload instead
//! of a link ([`super::upload`]).

use std::sync::Arc;

use dravr_barrage::store::{BarrageStores, ImportIssue, ImportJob, NewImportJob, PageReq};
use dravr_barrage::{
    ActivityId, ActivityRecord, BarrageError, FailureCode, ImportId, Importer, JobStatus, Scope,
    SourceKey, StepOutcome,
};
use dravr_tronc::dates::{Elapsed, Timestamp};
use futures_util::stream;
use pierre_core::constants::oauth_providers::UPLOAD;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{ActivityGearKey, TenantId};
use pierre_database::repositories::{CachedActivityRow, CachedRowsQuery};
use pierre_providers::fit_decode::ImportDecodeGate;
use pierre_services::gear_release::{
    row_key, workout_twins, WORKOUT_ROW_LIMIT, WORKOUT_WINDOW_HOURS,
};
use pierre_services::live_activities::LiveActivityStore;
use serde::Serialize;
use tracing::{info, warn};
use uuid::Uuid;

use super::fetch::LinkRefusal;
use super::link::{link_digest, open, seal};
use super::runner::StepTask;
use super::sink::CachedActivitiesSink;
use super::upload::takes_upload;
use super::ImportWiring;
use crate::mcp::resources::ServerContext;

/// How long an import waits for its link before the expiry sweep cancels it.
pub const AWAITING_LINK_DAYS: i64 = 14;

/// The sources an athlete may import today, in the order their screens list
/// them.
///
/// The Strava export, the Garmin Connect export (carnet#1337), then the Apple
/// Health, COROS and WHOOP exports the athlete uploads.
// LIMITATION(registre#1268): barrage's Garmin export readers for HRV status,
// blood pressure, sleep SpO2, activity power, multisport legs and multi-part
// exports are unchecked against a real export. The one real export imported
// (carnet#1231) held none of those, so a Garmin import may leave them absent.
pub const OFFERED_SOURCES: &[SourceKey] = &[
    SourceKey::StravaArchive,
    SourceKey::GarminArchive,
    SourceKey::AppleHealthArchive,
    SourceKey::CorosArchive,
    SourceKey::WhoopArchive,
];

/// One import as the athlete's screens read it. The link is never part of it.
#[derive(Debug, Clone, Serialize)]
pub struct ImportView {
    /// Its id.
    pub id: Uuid,
    /// The source it imports (`strava_archive`, `garmin_archive`, `apple_health_archive`,
    /// `coros_archive`, `whoop_archive`).
    pub source: &'static str,
    /// Where it is: `awaiting_link`, `queued`, `downloading`, `importing`,
    /// `completed`, `failed` or `cancelled`.
    pub status: &'static str,
    /// Rows in the export's activity list, once downloaded.
    pub total_rows: Option<u64>,
    /// Rows read so far.
    pub processed_rows: u64,
    /// Activities stored or changed.
    pub imported: u64,
    /// Rows already held unchanged, or skipped by rule.
    pub skipped: u64,
    /// Rows that could not be imported; the report lists them.
    pub failed: u64,
    /// Why it failed, as a stable code.
    pub error_code: Option<&'static str>,
    /// The earliest activity start imported.
    pub earliest_start: Option<Timestamp>,
    /// The latest activity start imported.
    pub latest_start: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When it reached a final state.
    pub finished_at: Option<Timestamp>,
    /// When a job waiting for its link is cancelled.
    pub expires_at: Option<Timestamp>,
    /// Whether the athlete still holds activities imported from the source:
    /// `false` once they deleted the history a completed import brought in.
    pub history_held: bool,
}

impl ImportView {
    /// The view of `job`, given whether the athlete still holds its source's history.
    pub(super) fn of(job: &ImportJob, history_held: bool) -> Self {
        Self {
            id: job.id.0,
            source: job.source.as_str(),
            status: job.status.as_str(),
            total_rows: job.total_rows,
            processed_rows: job.processed_rows,
            imported: job.imported,
            skipped: job.skipped,
            failed: job.failed,
            error_code: job.error_code.map(FailureCode::as_str),
            earliest_start: job.earliest_start,
            latest_start: job.latest_start,
            created_at: job.created_at,
            updated_at: job.updated_at,
            finished_at: job.finished_at,
            expires_at: job.expires_at,
            history_held,
        }
    }
}

/// What checking a pasted link found, before any import is started.
#[derive(Debug, Clone, Serialize)]
pub struct LinkCheckView {
    /// Whether an import can start from it.
    pub accepted: bool,
    /// Why not, as a stable code (`link_invalid`, `link_host_not_allowed`,
    /// `link_expired`, `link_unreachable`).
    pub refusal: Option<&'static str>,
    /// The export's size, when the service says.
    pub size_bytes: Option<u64>,
}

/// One row of an import's report.
#[derive(Debug, Clone, Serialize)]
pub struct IssueView {
    /// Its line in the export's activity list.
    pub row: u64,
    /// The activity id the row gives.
    pub activity_id: Option<String>,
    /// Why it was not imported.
    pub outcome: &'static str,
    /// What was found.
    pub detail: Option<String>,
}

impl From<&ImportIssue> for IssueView {
    fn from(issue: &ImportIssue) -> Self {
        Self {
            row: issue.csv_row,
            activity_id: issue.activity_id.clone(),
            outcome: issue.outcome.as_str(),
            detail: issue.detail.clone(),
        }
    }
}

/// A page of an import's report.
#[derive(Debug, Clone, Serialize)]
pub struct ReportPage {
    /// The rows not imported.
    pub issues: Vec<IssueView>,
    /// Where the next page starts; `None` on the last.
    pub next_offset: Option<u64>,
}

/// The athlete's scope: their tenant and account.
#[must_use]
pub fn scope_of(tenant_id: TenantId, user_id: Uuid) -> Scope {
    Scope::new(tenant_id.as_uuid(), user_id)
}

/// The offered source `key` names.
///
/// # Errors
///
/// [`AppError::not_found`] for any key that is not an offered source.
pub fn offered_source(key: &str) -> AppResult<SourceKey> {
    SourceKey::parse(key)
        .ok()
        .filter(|source| OFFERED_SOURCES.contains(source))
        .ok_or_else(|| AppError::not_found(format!("import source {key}")))
}

/// The wiring imports run on here.
pub(super) fn wiring(resources: &ServerContext) -> AppResult<&Arc<ImportWiring>> {
    resources.common.archive_imports.wiring()
}

/// An importer over the wiring's stores, projecting into `resources`, each
/// recording it decodes admitted by the process's FIT decode permits.
///
/// Armed for the T2–T3 records an export holds (glucose, cycle tracking,
/// clinical records), whoever imports: every import keeps them for the
/// athlete, and the tier consent decides only who else reads them (JF
/// 2026-11-20, "Store, gate reads"; carnet#1544).
pub(super) fn importer(resources: &Arc<ServerContext>, wiring: &ImportWiring) -> Importer {
    importer_over(resources, wiring.stores.clone())
}

/// An importer over `stores`, projecting into `resources` as [`importer`] does.
///
/// It is built whether or not imports run here: the `record_log` worker's
/// re-key of pre-v0.28 Apple ids (`apple-<hex16>`) moves records an import
/// stored and projects them the same way (carnet#1550), needing no export
/// fetcher.
#[must_use]
pub fn importer_over(resources: &Arc<ServerContext>, stores: BarrageStores) -> Importer {
    Importer::new(
        stores,
        Arc::new(CachedActivitiesSink::new(Arc::clone(resources))),
    )
    .with_decode_gate(Arc::new(ImportDecodeGate))
    .with_sensitive_reads()
}

/// Barrage's error as the platform's.
pub(super) fn barrage(error: BarrageError) -> AppError {
    match error {
        BarrageError::ImportInProgress(source) => {
            AppError::already_exists(format!("an import of {source} in progress"))
        }
        BarrageError::Invalid { what, why } => AppError::invalid_input(format!("{what}: {why}")),
        other => AppError::internal(format!("import store: {other}")),
    }
}

/// Check that an import can start from `link`, reading none of the export.
///
/// # Errors
///
/// When imports are not available here.
pub async fn check_link(resources: &ServerContext, link: &str) -> AppResult<LinkCheckView> {
    let wiring = wiring(resources)?;
    Ok(match wiring.fetcher.check(link.trim()).await {
        Ok(check) => LinkCheckView {
            accepted: true,
            refusal: None,
            size_bytes: check.size_bytes,
        },
        Err(refusal) => LinkCheckView {
            accepted: false,
            refusal: Some(refusal.code()),
            size_bytes: None,
        },
    })
}

/// Start an import of `source` for `scope`: one waiting for its link when
/// `link` is `None`, else one that downloads it now, replacing a placeholder
/// that was waiting for it.
///
/// # Errors
///
/// - [`AppError::already_exists`] while another import of the source runs;
/// - [`AppError::invalid_input`] naming the refusal's code when the link is
///   refused, or for a source that takes an upload ([`super::upload`]);
/// - a store or queue error.
pub async fn start(
    resources: &Arc<ServerContext>,
    scope: &Scope,
    source: SourceKey,
    link: Option<&str>,
) -> AppResult<ImportView> {
    if takes_upload(source) {
        return Err(takes_no_link(source));
    }
    let wiring = wiring(resources)?;
    let importer = importer(resources, wiring);
    let Some(link) = link.map(str::trim).filter(|link| !link.is_empty()) else {
        let job = importer
            .create(
                scope,
                NewImportJob {
                    source,
                    status: JobStatus::AwaitingLink,
                    url_sha256: None,
                    url_ciphertext: None,
                    spool: None,
                    expires_at: Some(Timestamp::now() + Elapsed::days(AWAITING_LINK_DAYS)),
                },
            )
            .await
            .map_err(barrage)?;
        return Ok(ImportView::of(&job, false));
    };
    if let Err(refusal) = wiring.fetcher.check(link).await {
        return Err(refused(refusal));
    }
    let running = wiring
        .stores
        .jobs
        .current_all(scope)
        .await
        .map_err(barrage)?;
    for job in running {
        if job.source == source && job.status == JobStatus::AwaitingLink {
            importer.cancel(scope, job.id).await.map_err(barrage)?;
        }
    }
    let ciphertext = seal(
        resources.common.repos.security.as_ref(),
        scope,
        source,
        link,
    )?;
    let job = importer
        .create(
            scope,
            NewImportJob {
                source,
                status: JobStatus::Queued,
                url_sha256: Some(link_digest(link)),
                url_ciphertext: Some(ciphertext),
                spool: None,
                expires_at: None,
            },
        )
        .await
        .map_err(barrage)?;
    let task = StepTask {
        import_id: job.id.0,
        tenant_id: scope.tenant_id.0,
        user_id: scope.user_id.0,
        expect_cursor: None,
    };
    wiring.runner.schedule(resources, task).await?;
    info!(import = %job.id, source = %source, link_sha256 = %link_digest(link).to_hex(), "archive import started");
    Ok(ImportView::of(&job, false))
}

/// The refusal of a link for a source that takes an upload.
#[must_use]
pub fn takes_no_link(source: SourceKey) -> AppError {
    AppError::invalid_input(format!("{source} takes an uploaded file, not a link"))
}

/// A link refusal as the error a start answers with: its code leads the
/// message, for the client to read.
fn refused(refusal: LinkRefusal) -> AppError {
    AppError::invalid_input(format!("{}: the export link was refused", refusal.code()))
}

/// The import of each offered source the athlete has: the one running, else
/// the latest.
///
/// # Errors
///
/// When imports are not available here, or a store fails.
pub async fn latest_per_source(
    resources: &ServerContext,
    scope: &Scope,
) -> AppResult<Vec<ImportView>> {
    let wiring = wiring(resources)?;
    let page = wiring
        .stores
        .jobs
        .list(scope, PageReq::first(50))
        .await
        .map_err(barrage)?;
    let held = resources
        .common
        .repos
        .activity_cache
        .held_user_provided(scope.user_id.0, &TenantId::from_uuid(scope.tenant_id.0))
        .await?;
    let mut latest = Vec::new();
    for source in OFFERED_SOURCES {
        let jobs = page.items.iter().filter(|job| job.source == *source);
        let current = jobs.clone().find(|job| !job.status.is_final());
        if let Some(job) = current.or_else(|| page.items.iter().find(|job| job.source == *source)) {
            let history_held = held.iter().any(|key| key == source.as_str());
            latest.push(ImportView::of(job, history_held));
        }
    }
    Ok(latest)
}

/// The import of `source` the athlete has: the one running, else the latest.
///
/// # Errors
///
/// As [`latest_per_source`].
pub async fn latest(
    resources: &ServerContext,
    scope: &Scope,
    source: SourceKey,
) -> AppResult<Option<ImportView>> {
    Ok(latest_per_source(resources, scope)
        .await?
        .into_iter()
        .find(|view| view.source == source.as_str()))
}

/// The job `id` of `source` in `scope`.
pub(super) async fn job_of(
    wiring: &ImportWiring,
    scope: &Scope,
    source: SourceKey,
    id: Uuid,
) -> AppResult<ImportJob> {
    wiring
        .stores
        .jobs
        .get(scope, ImportId(id))
        .await
        .map_err(barrage)?
        .filter(|job| job.source == source)
        .ok_or_else(|| AppError::not_found(format!("import {id}")))
}

/// A page of the rows import `id` did not import.
///
/// # Errors
///
/// [`AppError::not_found`] for an import that is not the athlete's.
pub async fn report(
    resources: &ServerContext,
    scope: &Scope,
    source: SourceKey,
    id: Uuid,
    page: PageReq,
) -> AppResult<ReportPage> {
    let wiring = wiring(resources)?;
    job_of(wiring, scope, source, id).await?;
    let issues = wiring
        .stores
        .jobs
        .issues(scope, ImportId(id), page)
        .await
        .map_err(barrage)?;
    Ok(ReportPage {
        issues: issues.items.iter().map(IssueView::from).collect(),
        next_offset: issues.next_offset,
    })
}

/// Cancel import `id`; whether it was still running.
///
/// # Errors
///
/// [`AppError::not_found`] for an import that is not the athlete's.
pub async fn cancel(
    resources: &Arc<ServerContext>,
    scope: &Scope,
    source: SourceKey,
    id: Uuid,
) -> AppResult<bool> {
    let wiring = wiring(resources)?;
    job_of(wiring, scope, source, id).await?;
    importer(resources, wiring)
        .cancel(scope, ImportId(id))
        .await
        .map_err(barrage)
}

/// Delete everything the athlete imported from `source`; how many originals went.
///
/// A running import is cancelled first, so no later step writes again, then
/// the projection, the records and the kept originals go.
///
/// # Errors
///
/// When imports are not available here, or a store fails.
pub async fn delete_history(
    resources: &Arc<ServerContext>,
    scope: &Scope,
    source: SourceKey,
) -> AppResult<u64> {
    let wiring = wiring(resources)?;
    let importer = importer(resources, wiring);
    let running = wiring
        .stores
        .jobs
        .current_all(scope)
        .await
        .map_err(barrage)?;
    for job in running {
        if job.source == source {
            importer.cancel(scope, job.id).await.map_err(barrage)?;
        }
    }
    let originals = importer
        .delete_source(scope, source)
        .await
        .map_err(barrage)?;
    info!(user_id = %scope.user_id, source = %source, originals, "imported history deleted");
    Ok(originals)
}

/// Delete one imported activity, its samples and, when no other activity
/// keeps it, its original. Whether one was deleted.
///
/// The athlete deleted the workout, not one source's copy of it: every live
/// provider's copy of the same session (the Strava API's read of the ride the
/// export also holds) is erased through the activity store first
/// ([`LiveActivityStore::erase`]), so no later sync serves it again. Copies
/// are paired as the gear ledger pairs them
/// ([`workout_twins`](pierre_services::gear_release::workout_twins)). Another
/// archive's copy is not a live source's and stays; it goes with its own
/// delete.
///
/// The twins go before the imported copy, which is the one their pairing is
/// found from: a failure part-way leaves it in place for the retry.
///
/// # Errors
///
/// When imports are not available here, the id is not one, or a store fails.
pub async fn delete_activity(
    resources: &Arc<ServerContext>,
    scope: &Scope,
    source: SourceKey,
    activity_id: &str,
) -> AppResult<bool> {
    let wiring = wiring(resources)?;
    let id = ActivityId::parse(activity_id).map_err(barrage)?;
    let Some(record) = wiring
        .stores
        .records
        .get(scope, source, &id)
        .await
        .map_err(barrage)?
    else {
        return Ok(false);
    };
    let tenant_id = TenantId::from_uuid(scope.tenant_id.0);
    let user_id = scope.user_id.0;
    let live = resources.common.live_activities.as_ref();
    for twin in live_twins(resources, live, &tenant_id, user_id, source, &record).await? {
        live.erase(user_id, tenant_id, &twin.provider, &twin.activity_id)
            .await?;
    }
    importer(resources, wiring)
        .delete_one(scope, source, &id)
        .await
        .map_err(barrage)
}

/// The live providers' cached copies of `record`'s workout: the rows around
/// its start, the imported copy among them, paired into workouts.
async fn live_twins(
    resources: &ServerContext,
    live: &dyn LiveActivityStore,
    tenant_id: &TenantId,
    user_id: Uuid,
    source: SourceKey,
    record: &ActivityRecord,
) -> AppResult<Vec<ActivityGearKey>> {
    let start = record.activity.start_date();
    let window = Elapsed::hours(WORKOUT_WINDOW_HOURS);
    let mut rows = resources
        .common
        .repos
        .activity_cache
        .get_cached_activity_rows(
            user_id,
            tenant_id,
            &CachedRowsQuery::window(start - window, start + window, WORKOUT_ROW_LIMIT),
        )
        .await?;
    let imported = ActivityGearKey {
        provider: source.as_str().to_owned(),
        activity_id: record.activity.id().to_owned(),
    };
    // The record is the copy being deleted: paired from it even when its
    // projection is not cached.
    if !rows.iter().any(|row| row_key(row) == imported) {
        rows.push(CachedActivityRow {
            provider: imported.provider.clone(),
            activity: record.activity.clone(),
            route: None,
            detail_read: false,
            figures_owed: false,
            segment_read: false,
            stored_at: None,
            place: None,
        });
    }
    // A cached id the store cannot name is left as the window's discard
    // leaves one: logged, so the imported copy can still be deleted. An
    // uploaded copy is the athlete's own file, deleted only through the
    // upload's delete, which removes the file with it: erasing it here would
    // strand the file and refuse the same upload later.
    Ok(workout_twins(&rows, &imported)
        .into_iter()
        .filter(|twin| twin.provider != UPLOAD && live.keeps(&twin.provider))
        .filter(|twin| match ActivityId::try_from(twin.activity_id.clone()) {
            Ok(_) => true,
            Err(e) => {
                warn!(%user_id, provider = %twin.provider, activity_id = %twin.activity_id, error = %e, "twin of a deleted import the store cannot name; left in the cache");
                false
            }
        })
        .collect())
}

/// Run one step of an import, and name the step that follows it.
///
/// The first step reads the export: for a link, it decrypts the link and
/// streams the export through the guarded fetcher into barrage's spool; for
/// an upload, it adopts the object the athlete wrote. Either readies the first
/// chunk, and a chunk
/// step imports up to `dravr_barrage::import::CHUNK_ROWS` rows. A step that finds the import
/// elsewhere than it expected (a duplicate delivery, a retry after the
/// commit) commits nothing and names the step the import is actually at, so
/// a lost enqueue is repaired by any later delivery; a final import names
/// none.
///
/// # Errors
///
/// A store, projection or queue failure: the step is retried, and every
/// write before its commit is idempotent.
pub async fn run_step(
    resources: &Arc<ServerContext>,
    task: &StepTask,
) -> AppResult<Option<StepTask>> {
    let wiring = wiring(resources)?;
    let scope = Scope::new(task.tenant_id, task.user_id);
    let id = ImportId(task.import_id);
    let importer = importer(resources, wiring);
    let outcome = match task.expect_cursor {
        None => download(resources, wiring, &importer, &scope, id).await?,
        Some(cursor) => importer.step(&scope, id, cursor).await.map_err(barrage)?,
    };
    let next = match outcome {
        StepOutcome::Next { expect_cursor } => Some(expect_cursor),
        StepOutcome::Finished(status) => {
            info!(import = %id, status = status.as_str(), "archive import finished");
            None
        }
        StepOutcome::Stale => resume_cursor(wiring, &scope, id).await?,
    };
    Ok(next.map(|cursor| StepTask {
        expect_cursor: Some(cursor),
        ..*task
    }))
}

/// The first step of import `id`: adopting its upload, or downloading its link.
async fn download(
    resources: &ServerContext,
    wiring: &ImportWiring,
    importer: &Importer,
    scope: &Scope,
    id: ImportId,
) -> AppResult<StepOutcome> {
    use futures_util::StreamExt;

    let Some(job) = wiring.stores.jobs.get(scope, id).await.map_err(barrage)? else {
        return Ok(StepOutcome::Stale);
    };
    if job.status == JobStatus::AwaitingLink && job.spool.is_some() {
        return importer.adopt_upload(scope, id).await.map_err(barrage);
    }
    if job.status != JobStatus::Queued {
        return Ok(StepOutcome::Stale);
    }
    let link = match (&job.url_sha256, &job.url_ciphertext) {
        (Some(digest), Some(ciphertext)) => open(
            resources.common.repos.security.as_ref(),
            scope,
            job.source,
            digest,
            ciphertext,
        ),
        _ => Err(AppError::internal("the import holds no link")),
    };
    let body = match link {
        Ok(link) => wiring.fetcher.download(&link).await,
        Err(e) => {
            warn!(import = %id, error = %e, "the import's link could not be read; the import fails");
            stream::once(async {
                Err(BarrageError::archive(
                    FailureCode::DownloadFailed,
                    "the export link could not be read",
                ))
            })
            .boxed()
        }
    };
    importer.download(scope, id, body).await.map_err(barrage)
}

/// The cursor import `id` is at when it is importing: the step a stale
/// delivery hands on, so an enqueue lost after a commit is repaired.
async fn resume_cursor(
    wiring: &ImportWiring,
    scope: &Scope,
    id: ImportId,
) -> AppResult<Option<u64>> {
    let job = wiring.stores.jobs.get(scope, id).await.map_err(barrage)?;
    Ok(job
        .filter(|job| job.status == JobStatus::Importing)
        .map(|job| job.cursor_row))
}
