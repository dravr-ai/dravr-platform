// ABOUTME: The scheduled health-sync cycle: every connected athlete, every provider, on a jittered poll
// ABOUTME: Session-backed providers wait six hours, API providers one; coach-linked wellness syncs every three hours
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The scheduled sync loop the server runs in place of enforme's own
//! scheduler.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dravr_enforme::error::{EnformeError, EnformeResult};
use dravr_enforme::models::connection::ConnectedUser;
use dravr_enforme::SyncOrchestrator;
use dravr_equilibre_sync::SyncResult;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{DelegatedConnection, TenantId};
use pierre_database::repositories::WorkerRunRepository;
use pierre_database::{AuthRepos, RepositoryRegistry};
use pierre_logging::record_identity;
use pierre_providers::backend_resolver::{is_mirror_backend, sync_backend};
use pierre_providers::registry::global_registry;
use pierre_providers::request_budget::in_background;
use tokio::task::AbortHandle;
use tokio::time::timeout;
use tracing::field::Empty;
use tracing::{debug, info, instrument, warn};
use uuid::Uuid;

use super::SYNC_FAILURES;
use crate::coach_platform::coach_platforms;
use crate::health_sync::{delegated_sync_scope, sync_error_is_push_stand_down, PierreSyncStorage};
use crate::sync_failure_notice::{
    health_sync_failure_is_told, sync_pass_landed, SyncFailureNotices,
};

/// Budget holds of the scheduled pass, and what a pass amounted to
mod budget_hold;
use budget_hold::{may_be_held, pass_outcome, BudgetWatch, HeldPasses, PassOutcome};
/// Acting on what a pass amounted to: stamp a landed one, count the rest
mod settle;
use settle::Pass;

/// Start the scheduled sync loop.
///
/// Replaces enforme's built-in scheduler with a Pierre-aware version that:
/// - Iterates the connected users of every provider on a jittered interval,
///   less those flagged for a reconnect and not due their visit of the day,
///   and less those synced within their provider's least interval
///   ([`sync_not_due`])
/// - Calls `SyncOrchestrator::sync_user` for the actual sync
/// - Updates `user_oauth_tokens.last_sync` only after a sync that landed
///   every data type
/// - Tells the athlete once when a provider's sync fails, and re-arms that
///   notice when one lands ([`SyncFailureNotices`])
/// - Tracks sync metrics (success/failure counts, latency)
/// - Leaves each request to the signing app's budget, which the credentials
///   carry, and skips an athlete whose budget's background share is spent,
///   paging a hold of an hour once (`budget_hold`, carnet#2112)
/// - Then syncs the wellness of members read through a coach's link
///   ([`sync_delegated_members`]) from `storage`, the store the orchestrator
///   writes through: shared with the orchestrator and the server's context,
///   and moved into the loop's task
///
/// Returns an `AbortHandle` to cancel the background task on shutdown.
pub fn start_scheduled_sync(
    orchestrator: Arc<SyncOrchestrator>,
    storage: Arc<PierreSyncStorage>,
    notices: SyncFailureNotices,
) -> AbortHandle {
    use dravr_enforme::orchestrator::scheduler::with_jitter;
    use tokio::time::sleep;

    let poll_interval = Duration::from_secs(orchestrator.config().poll_interval_secs);

    let handle = tokio::spawn(async move {
        info!(
            interval_secs = poll_interval.as_secs(),
            "Pierre scheduled sync started"
        );

        loop {
            let sleep_duration = with_jitter(poll_interval);
            sleep(sleep_duration).await;

            run_scheduled_sync_cycle(&orchestrator, &storage, &notices, SCHEDULED_SYNC_DEADLINE)
                .await;
        }
    });

    let abort_handle = handle.abort_handle();
    info!("Scheduled sync task registered");
    abort_handle
}

/// Longest one athlete's scheduled sync of one provider may run.
///
/// The cycle syncs athletes one after another, so a sync that never returns —
/// a vendor that accepts the connection and never answers — would stop
/// background sync for every later athlete and provider until the process
/// restarted (carnet#995). dravr-enforme bounds each request (30 s); a sync
/// is a handful of paged requests per data type, so ten minutes is far past
/// any sync that is still making progress. A member's sync through their
/// coach's link runs in the same cycle and is held to the same bound.
const SCHEDULED_SYNC_DEADLINE: Duration = Duration::from_mins(10);

/// Execute one full sync cycle across all providers and users: every
/// athlete's own connections, then the wellness read through coach links,
/// each sync of one provider given at most `deadline`.
async fn run_scheduled_sync_cycle(
    orchestrator: &Arc<SyncOrchestrator>,
    storage: &PierreSyncStorage,
    notices: &SyncFailureNotices,
    deadline: Duration,
) {
    for provider_name in orchestrator.provider_names() {
        let users = match orchestrator
            .deps()
            .connections
            .list_connected_users(provider_name)
            .await
        {
            Ok(users) => users,
            Err(e) => {
                warn!(
                    provider = provider_name,
                    error = %e,
                    "Failed to list connected users for scheduled sync"
                );
                SYNC_FAILURES.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };

        sync_provider_users(
            orchestrator,
            storage,
            notices,
            &users,
            provider_name,
            deadline,
        )
        .await;
    }

    let now_ms = Timestamp::now().epoch_millis();
    for provider in delegated_wellness_providers(orchestrator) {
        sync_delegated_members(storage, orchestrator, provider, now_ms, deadline).await;
    }
}

/// The providers the orchestrator syncs whose coaching platform's coach
/// credential reads a linked member's wellness (Intervals.icu): the ones the
/// delegated pass runs for.
fn delegated_wellness_providers(orchestrator: &SyncOrchestrator) -> Vec<&'static str> {
    let synced = orchestrator.provider_names();
    coach_platforms(&global_registry())
        .iter()
        .filter(|platform| platform.reads_member_wellness())
        .map(|platform| platform.user_facing())
        .filter(|provider| synced.contains(provider))
        .collect()
}

/// How long one link's wellness waits between two syncs through its coach's
/// key, whichever instance ran the last.
///
/// One sync spends three requests of the coach's key, which every athlete the
/// coach reads shares, and wellness changes about once a day: eight syncs a
/// day keep a morning's night current by mid-morning for 24 requests a member,
/// where the 15-minute poll would spend 288 a member on each instance.
const DELEGATED_WELLNESS_PERIOD: Duration = Duration::from_hours(3);

/// How long one instance holds a link's sync before another may take it over.
const DELEGATED_WELLNESS_LEASE: Duration = Duration::from_mins(15);

/// Sync the `provider` wellness of every member read through a coach's
/// confirmed link that is due at `now_ms` (Unix milliseconds), once across
/// the server's instances.
///
/// Each link whose member granted it `wellness_read` and that Dravr's own
/// rows do not exclude (`PierreSyncStorage::delegated_wellness_links`) is
/// claimed in the worker ledger as `delegated wellness {link_id}`: due three
/// hours after its last landed sync (`DELEGATED_WELLNESS_PERIOD`), and held
/// for fifteen minutes while it runs. A link that is not due, or that another
/// instance holds, spends nothing. The sync runs inside the delegated sync
/// scope (`crate::health_sync::delegated_sync_scope`), the only place its
/// credentials are handed out, and inside the background share of the coach
/// key's budget ([`in_background`]); the credentials decide the rest
/// (`crate::delegated_wellness`). A sync that landed finishes the claim; one
/// that failed, or found no credentials, holds the link a full period, so a
/// member the platform refuses is not asked for again on every poll. No
/// `last_sync` is stamped and no failure notice is sent: the member holds no
/// connection of their own to report on.
///
/// Each link's sync gets at most `deadline`, as an athlete's own does in the
/// cycle: one still running then is dropped and the link held a full period,
/// so a read that never answers cannot stop the pass or the cycle after it
/// (carnet#995).
///
/// Public so an integration test can drive one pass at a chosen time:
/// pierre-services builds without enforme's Intervals.icu provider, so the
/// pass cannot be exercised by an inline test.
pub async fn sync_delegated_members(
    storage: &PierreSyncStorage,
    orchestrator: &SyncOrchestrator,
    provider: &str,
    now_ms: i64,
    deadline: Duration,
) {
    let links = match storage.delegated_wellness_links(provider).await {
        Ok(links) => links,
        Err(e) => {
            warn!(provider, error = %e, "Failed to list the links for delegated wellness");
            return;
        }
    };
    for link in &links {
        sync_delegated_member(storage, orchestrator, provider, link, now_ms, deadline).await;
    }
}

/// One link's turn in the delegated pass: claimed when due, synced within
/// `deadline`, then finished when the sync landed or held a full period when
/// it did not.
///
/// Runs in its own span naming the member whose wellness lands and the
/// tenant they confirmed in: a background pass has no request span above it.
#[instrument(
    skip_all,
    name = "delegated_wellness_sync",
    fields(
        user_id = %link.member_user_id,
        tenant_id = link.member_tenant_id.map(display),
        provider = provider,
        link_id = %link.id,
        group_id = %link.group_id,
    )
)]
async fn sync_delegated_member(
    storage: &PierreSyncStorage,
    orchestrator: &SyncOrchestrator,
    provider: &str,
    link: &DelegatedConnection,
    now_ms: i64,
    deadline: Duration,
) {
    let ledger = storage.worker_runs();
    let name = format!("delegated wellness {}", link.id);
    let Some(lease) = claim_delegated_sync(ledger, link, &name, now_ms).await else {
        return;
    };
    let member = link.member_user_id;
    let member_id = member.to_string();
    let sync = delegated_sync_scope(
        member,
        in_background(orchestrator.sync_user(&member_id, provider)),
    );
    let landed = timeout(deadline, sync).await.map_or_else(
        |_| {
            warn!(
                link_id = %link.id,
                group_id = %link.group_id,
                deadline_secs = deadline.as_secs(),
                "Delegated wellness sync did not finish by its deadline; the link is held a full period"
            );
            false
        },
        |synced| delegated_sync_landed(link, &synced),
    );
    let recorded = if landed {
        ledger.finish_worker_run(&name, now_ms, Some(&lease)).await
    } else {
        ledger
            .defer_worker_run(
                &name,
                now_ms + millis(DELEGATED_WELLNESS_PERIOD),
                Some(&lease),
            )
            .await
    };
    if let Err(e) = recorded {
        warn!(link_id = %link.id, error = %e, "Could not record a delegated wellness sync");
    }
}

/// Whether `link`'s delegated sync landed, logging what it did.
fn delegated_sync_landed(link: &DelegatedConnection, synced: &EnformeResult<SyncResult>) -> bool {
    match synced {
        Ok(result) if !sync_pass_landed(result) => {
            // The platform refused or failed a wellness read the credentials
            // were handed for: a coach key it no longer honours ends up here,
            // and is reported by this line alone (`crate::delegated_wellness`).
            warn!(
                link_id = %link.id,
                group_id = %link.group_id,
                data_types_failed = result.records_errored,
                "Delegated wellness sync failed; the link is held a full period"
            );
            false
        }
        Ok(result) => {
            info!(
                link_id = %link.id,
                group_id = %link.group_id,
                records_created = result.records_created,
                "Delegated wellness pass synced a link"
            );
            true
        }
        // No credentials, whose reason the decision logged, or a store that
        // could not be read before any wellness read.
        Err(e) => {
            info!(
                link_id = %link.id,
                group_id = %link.group_id,
                error = %e,
                "Delegated wellness pass synced nothing for a link; it is held a full period"
            );
            false
        }
    }
}

/// Take `link`'s sync, ledgered as `name`, when it is due at `now_ms` and no
/// instance holds it, returning the claim's token; a ledger that cannot be
/// read takes nothing (logged).
async fn claim_delegated_sync(
    ledger: &dyn WorkerRunRepository,
    link: &DelegatedConnection,
    name: &str,
    now_ms: i64,
) -> Option<String> {
    ledger
        .claim_worker_run(
            name,
            millis(DELEGATED_WELLNESS_PERIOD),
            now_ms,
            millis(DELEGATED_WELLNESS_LEASE),
        )
        .await
        .unwrap_or_else(|e| {
            warn!(link_id = %link.id, error = %e, "Could not claim a delegated wellness sync");
            None
        })
}

/// `duration` in whole milliseconds, as the worker ledger counts time.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Sync all active users for a single provider.
///
/// Each request a sync makes is admitted against the request budget of the
/// user's token (the credentials carry its gate), so a spent window refuses
/// only the users counted in it. An athlete whose budget's background share
/// is spent is skipped whole, and each hold is reported once the cycle ends
/// (`budget_hold`, carnet#2112).
async fn sync_provider_users(
    orchestrator: &Arc<SyncOrchestrator>,
    storage: &PierreSyncStorage,
    notices: &SyncFailureNotices,
    users: &[ConnectedUser],
    provider_name: &str,
    deadline: Duration,
) {
    let registry = storage.registry();
    let repos = registry.auth_repos();
    let backend = sync_backend(provider_name);
    let mut held = HeldPasses::default();
    for user in users {
        if !user.is_active || sync_not_due(&repos, user, provider_name).await {
            continue;
        }
        let budget = storage
            .request_budget_of(&user.user_id, provider_name)
            .await;
        held.visited(budget.as_ref());
        if held.check(budget.as_ref(), &backend).await {
            debug!(user_id = user.user_id, provider = provider_name, "Scheduled sync skipped: the background share of the athlete's request budget is spent");
            continue;
        }

        sync_single_user_within(
            orchestrator,
            registry,
            notices,
            user,
            provider_name,
            deadline,
            BudgetWatch::new(budget.as_ref(), &mut held),
        )
        .await;
    }
    held.report(provider_name).await;
}

/// Sync a single user for a given provider within `deadline`. A sync still
/// running then is dropped and counted as a failure, and the cycle moves on
/// to the next athlete.
///
/// The athlete's sync is one span carrying who it is for: the cycle runs in
/// the background, under no request span. The tenant is the token row's,
/// recorded once [`sync_single_user`] has read it.
#[instrument(
    skip_all,
    name = "scheduled_sync",
    fields(user_id = %user.user_id, tenant_id = Empty, provider = provider_name)
)]
async fn sync_single_user_within(
    orchestrator: &Arc<SyncOrchestrator>,
    registry: &Arc<RepositoryRegistry>,
    notices: &SyncFailureNotices,
    user: &ConnectedUser,
    provider_name: &str,
    deadline: Duration,
    watch: BudgetWatch<'_>,
) {
    let sync = sync_single_user(orchestrator, registry, notices, user, provider_name, watch);
    if timeout(deadline, sync).await.is_err() {
        SYNC_FAILURES.fetch_add(1, Ordering::Relaxed);
        warn!(
            user_id = user.user_id,
            provider = provider_name,
            deadline_secs = deadline.as_secs(),
            "Scheduled sync did not finish by its deadline; moving on to the next athlete"
        );
    }
}

/// Sync a single user for a given provider, recording metrics.
///
/// The tenant of the token row the sync reads is resolved first and recorded
/// on the enclosing span, so every line the sync logs names it; the same
/// tenant is the one a landed sync stamps and a failed one reports on.
///
/// Only a pass that synced every data type is stamped and re-arms the notice
/// ([`pass_outcome`], carnet#2112); one `watch` then reads as held counts for
/// the cycle's page. A failed session-read pass is still stamped, which paces
/// its next visit ([`sync_not_due`]).
///
/// Nobody waits on a scheduled sync, so it runs [`in_background`]: each of its
/// provider requests is admitted only inside the background share of the
/// app's windows, leaving the rest to the reads an athlete is waiting on. On
/// 2026-11-10 the Intervals.icu pass ran at full share and, once a runaway
/// backfill had spent the app's day, logged every athlete's sync as a spent
/// foreground budget (carnet#1491).
async fn sync_single_user(
    orchestrator: &Arc<SyncOrchestrator>,
    registry: &RepositoryRegistry,
    notices: &SyncFailureNotices,
    user: &ConnectedUser,
    provider_name: &str,
    watch: BudgetWatch<'_>,
) {
    let repos = &registry.auth_repos();
    let backend = sync_backend(provider_name);
    let user_uuid = user.user_id.parse::<Uuid>().ok();
    let tenant = sync_tenant(repos, user_uuid, &backend).await;
    record_identity(&user.user_id, tenant);

    let start = Instant::now();
    let synced = in_background(orchestrator.sync_user(&user.user_id, provider_name)).await;
    let budget_held = may_be_held(&synced) && watch.reads_held(&backend).await;
    let pass = Pass {
        repos,
        notices,
        user,
        provider_name,
        backend: &backend,
        user_uuid,
        tenant,
    };
    let records_errored = synced.as_ref().map_or(0, |result| result.records_errored);
    match pass_outcome(&synced, budget_held) {
        PassOutcome::Landed => {
            let records_created = synced.as_ref().map_or(0, |result| result.records_created);
            pass.landed(records_created, start.elapsed()).await;
        }
        PassOutcome::Held => pass.held(budget_held, records_errored),
        PassOutcome::Failed => pass.failed(records_errored).await,
        PassOutcome::Errored => {
            if let Err(e) = &synced {
                report_errored_sync(registry, notices, user, provider_name, e, tenant).await;
            }
        }
    }
}

/// Count, log and report a pass that ended on `e`, unless a push grant
/// stored while it ran is why: the roster's stand-down then reached late
/// (logged there), so nothing failed and nobody is told (carnet#1590).
async fn report_errored_sync(
    registry: &RepositoryRegistry,
    notices: &SyncFailureNotices,
    user: &ConnectedUser,
    provider_name: &str,
    e: &EnformeError,
    tenant: Option<TenantId>,
) {
    if sync_error_is_push_stand_down(registry, &user.user_id, provider_name, e).await {
        return;
    }
    let backend = sync_backend(provider_name);
    SYNC_FAILURES.fetch_add(1, Ordering::Relaxed);
    warn!(
        user_id = user.user_id,
        provider = provider_name,
        backend = %backend,
        error = %e,
        "Scheduled sync failed"
    );
    let user_uuid = user.user_id.parse::<Uuid>().ok();
    report_failed_sync(notices, e, user_uuid, tenant, &backend).await;
}

/// The tenant of the athlete's `backend` token row, read once per sync;
/// `None` for a user id that is not a UUID or an athlete with no such row.
async fn sync_tenant(
    repos: &AuthRepos,
    user_uuid: Option<Uuid>,
    backend: &str,
) -> Option<TenantId> {
    token_tenant(repos, user_uuid?, backend).await
}

/// Tell the athlete, once, that the scheduled sync of `backend` failed on
/// `error` — when it is a failure they are told of
/// ([`health_sync_failure_is_told`]) and the sync knew whose token row it read.
async fn report_failed_sync(
    notices: &SyncFailureNotices,
    error: &EnformeError,
    user_uuid: Option<Uuid>,
    tenant: Option<TenantId>,
    backend: &str,
) {
    if let (true, Some(user_uuid), Some(tenant)) =
        (health_sync_failure_is_told(error), user_uuid, tenant)
    {
        notices.sync_failed(user_uuid, tenant, backend).await;
    }
}

/// Stamp `last_sync` on the `backend` token row of `tenant` a landed sync
/// read and re-arm its sync-failure notice.
async fn record_landed_sync(
    repos: &AuthRepos,
    notices: &SyncFailureNotices,
    user_uuid: Uuid,
    tenant: TenantId,
    backend: &str,
) {
    stamp_last_sync(repos, user_uuid, tenant, backend).await;
    notices.sync_landed(user_uuid, tenant, backend).await;
}

/// Stamp `last_sync` on the `backend` token row of `tenant` now.
async fn stamp_last_sync(repos: &AuthRepos, user_uuid: Uuid, tenant: TenantId, backend: &str) {
    if let Err(e) = repos
        .oauth_tokens
        .update_provider_last_sync(user_uuid, tenant, backend, Timestamp::now())
        .await
    {
        warn!(%user_uuid, provider = %backend, error = %e, "could not stamp last_sync after a sync");
    }
}

/// The tenant of the athlete's `backend` token row — the row a sync of it
/// reads, whose `last_sync` it stamps and whose connection it reports on.
pub async fn token_tenant(repos: &AuthRepos, user_uuid: Uuid, backend: &str) -> Option<TenantId> {
    let tokens = repos.oauth_tokens.get_tokens(user_uuid, None).await.ok()?;
    tokens
        .iter()
        .find(|t| t.provider == backend)
        .and_then(|t| TenantId::parse_str(&t.tenant_id).ok())
}

/// Least time between two scheduled syncs of a session-read provider for one
/// athlete.
///
/// A session-read sync loads one browser page per day it reads, on the
/// dedicated session-read service. What it reads — the night's sleep, resting heart
/// rate, overnight HRV, body metrics — changes once a day, so a visit on
/// every 15-minute cycle would load several hundred pages per
/// athlete per day across the server's instances for nothing new, and would
/// show the provider an automated login every few minutes. Four reads a day
/// keep a morning's night current by midday; connecting, and an athlete's own
/// refresh request, sync at once.
const SESSION_SYNC_MIN_INTERVAL: Duration = Duration::from_hours(6);

/// Least time between two scheduled syncs of an API provider for one athlete.
///
/// Every instance runs the cycle every 15 minutes, so an unpaced athlete was
/// synced on each instance's cycle: 83 Intervals.icu passes an athlete on
/// 2026-12-15, whose wellness changes about once a day. Those passes spent
/// the background share of the app's daily pool by 22:43 UTC and held every
/// athlete's sync until the reset (carnet#2139); WHOOP ran 69 passes for one
/// athlete the same day. An hourly pass keeps a morning's recovery current
/// within the hour at a quarter of that, and a chat turn on data older than
/// the on-chat age still refreshes it at once.
const API_SYNC_MIN_INTERVAL: Duration = Duration::from_hours(1);

/// Least time between two scheduled syncs of `backend` for one athlete:
/// [`SESSION_SYNC_MIN_INTERVAL`] for a session-read backend,
/// [`API_SYNC_MIN_INTERVAL`] for an API one.
fn min_sync_interval(backend: &str) -> Duration {
    if is_mirror_backend(backend) {
        SESSION_SYNC_MIN_INTERVAL
    } else {
        API_SYNC_MIN_INTERVAL
    }
}

/// Whether the scheduled cycle should skip `provider_name` for this athlete.
///
/// True when the token row its sync reads was synced less than its
/// [`min_sync_interval`] ago. The stamp is shared by every server instance,
/// so the instances' cycles do not each sync the athlete. An API pass that
/// held or failed is not stamped, so it is tried again on the next cycle.
pub async fn sync_not_due(repos: &AuthRepos, user: &ConnectedUser, provider_name: &str) -> bool {
    let backend = sync_backend(provider_name);
    let Ok(user_uuid) = user.user_id.parse::<Uuid>() else {
        return false;
    };
    let Some(tenant) = token_tenant(repos, user_uuid, &backend).await else {
        return false;
    };
    let Ok(Some(last_sync)) = repos
        .oauth_tokens
        .get_provider_last_sync(user_uuid, tenant, &backend)
        .await
    else {
        return false;
    };
    Timestamp::now()
        .signed_duration_since(last_sync)
        .to_std()
        .is_ok_and(|age| age < min_sync_interval(&backend))
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Elapsed;
    use secrecy::SecretString;
    use std::collections::HashMap;
    use std::future::pending;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use dravr_enforme::error::EnformeResult;
    use dravr_enforme::models::connection::ProviderCredentials;
    use dravr_enforme::models::cursor::{SyncBatch, SyncCursor};
    use dravr_enforme::models::webhook::{WebhookConfig, WebhookEvent};
    use dravr_enforme::traits::credential_store::CredentialStore;
    use dravr_enforme::traits::sync_provider::{DataType, SyncProvider};
    use dravr_enforme::{SyncConfig, SyncDeps, SyncOrchestrator};
    use dravr_equilibre_sync::ContinuousMetricBatch;
    use http::HeaderMap;
    use pierre_core::constants::rate_limits;
    use pierre_core::models::{
        StoredHealthMetrics, StoredRecoveryMetrics, StoredSleepSession, Tenant, UserOAuthToken,
    };
    use pierre_database::RepositoryRegistry;
    use pierre_logging::span_fields::{SpanFieldStorage, SpanFields};
    use pierre_providers::request_budget::{
        budget_counter_key, budget_period, ProviderRateLimiter, RequestBudget,
        BACKGROUND_SHARE_PERCENT, ONE_DAY, PLATFORM_SCOPE,
    };
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::garmin::{create_push_fed_athlete, SESSION_BACKEND};
    use pierre_test_support::log_capture;
    use pierre_test_support::server::create_test_user;
    use serde_json::{Map, Value as Json};
    use std::sync::PoisonError;
    use tracing::instrument::WithSubscriber;
    use tracing::{Event, Subscriber};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
    use tracing_subscriber::registry;
    use tracing_subscriber::registry::LookupSpan;

    use super::*;
    use crate::health_sync::{PierreSyncStorage, WellnessOrigins};

    /// A WHOOP stand-in whose sleep read never answers for one athlete — a
    /// vendor that accepts the connection and never replies — and answers
    /// every other athlete with nothing new. It records whose sleep it read,
    /// in a list the test keeps a handle to (`Arc`) while the orchestrator
    /// owns the provider.
    #[derive(Default)]
    struct StallsFor {
        stalled: String,
        read: Arc<Mutex<Vec<String>>>,
    }

    fn empty<T>(creds: &ProviderCredentials, data: &str) -> SyncBatch<T> {
        SyncBatch::empty(SyncCursor::new(creds.user_id.clone(), "whoop", data))
    }

    #[async_trait]
    impl SyncProvider for StallsFor {
        fn name(&self) -> &'static str {
            "whoop"
        }

        fn supported_data_types(&self) -> &[DataType] {
            &[DataType::Sleep]
        }

        async fn fetch_sleep(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredSleepSession>> {
            self.read.lock().unwrap().push(creds.user_id.clone());
            if creds.user_id == self.stalled {
                pending::<()>().await;
            }
            Ok(empty(creds, "sleep"))
        }

        async fn fetch_recovery(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredRecoveryMetrics>> {
            Ok(empty(creds, "recovery"))
        }

        async fn fetch_health(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredHealthMetrics>> {
            Ok(empty(creds, "health"))
        }

        async fn fetch_continuous(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<ContinuousMetricBatch>> {
            Ok(empty(creds, "continuous"))
        }

        async fn on_connected(
            &self,
            _creds: &ProviderCredentials,
            _webhook_url: &str,
        ) -> EnformeResult<()> {
            Ok(())
        }

        async fn on_disconnected(&self, _creds: &ProviderCredentials) -> EnformeResult<()> {
            Ok(())
        }

        fn webhook_config(&self) -> Option<WebhookConfig> {
            None
        }

        async fn validate_webhook(&self, _headers: &HeaderMap, _body: &[u8]) -> EnformeResult<()> {
            Ok(())
        }

        async fn parse_webhook(&self, _body: &[u8]) -> EnformeResult<Vec<WebhookEvent>> {
            Ok(Vec::new())
        }
    }

    /// An orchestrator syncing WHOOP through `provider`, over `repos`.
    pub(super) fn whoop_orchestrator(
        repos: &Arc<RepositoryRegistry>,
        provider: impl SyncProvider + 'static,
    ) -> Arc<SyncOrchestrator> {
        let storage = Arc::new(PierreSyncStorage::new(repos));
        let deps = Arc::new(SyncDeps {
            sleep: storage.clone(),
            recovery: storage.clone(),
            health: storage.clone(),
            daily_activity: storage.clone(),
            time_series: storage.clone(),
            data_sources: storage.clone(),
            cursors: storage.clone(),
            credentials: storage.clone(),
            connections: storage,
        });
        let provider: Box<dyn SyncProvider> = Box::new(provider);
        let providers = HashMap::from([("whoop".to_owned(), provider)]);
        Arc::new(SyncOrchestrator::new(
            deps,
            providers,
            SyncConfig::from_env(),
        ))
    }

    /// A WHOOP stand-in that asks `budget` to admit each sleep read, as a
    /// real provider's HTTP client does before it sends, and records whether
    /// it was admitted.
    pub(super) struct AdmitsEachRead {
        pub(super) budget: RequestBudget,
        pub(super) admitted: Arc<Mutex<Vec<bool>>>,
    }

    #[async_trait]
    impl SyncProvider for AdmitsEachRead {
        fn name(&self) -> &'static str {
            "whoop"
        }

        fn supported_data_types(&self) -> &[DataType] {
            &[DataType::Sleep]
        }

        async fn fetch_sleep(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredSleepSession>> {
            let admitted = self.budget.admit("whoop").await.is_ok();
            self.admitted.lock().unwrap().push(admitted);
            Ok(empty(creds, "sleep"))
        }

        async fn fetch_recovery(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredRecoveryMetrics>> {
            Ok(empty(creds, "recovery"))
        }

        async fn fetch_health(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<StoredHealthMetrics>> {
            Ok(empty(creds, "health"))
        }

        async fn fetch_continuous(
            &self,
            creds: &ProviderCredentials,
            _cursor: Option<&SyncCursor>,
        ) -> EnformeResult<SyncBatch<ContinuousMetricBatch>> {
            Ok(empty(creds, "continuous"))
        }

        async fn on_connected(
            &self,
            _creds: &ProviderCredentials,
            _webhook_url: &str,
        ) -> EnformeResult<()> {
            Ok(())
        }

        async fn on_disconnected(&self, _creds: &ProviderCredentials) -> EnformeResult<()> {
            Ok(())
        }

        fn webhook_config(&self) -> Option<WebhookConfig> {
            None
        }

        async fn validate_webhook(&self, _headers: &HeaderMap, _body: &[u8]) -> EnformeResult<()> {
            Ok(())
        }

        async fn parse_webhook(&self, _body: &[u8]) -> EnformeResult<Vec<WebhookEvent>> {
            Ok(Vec::new())
        }
    }

    /// Seed an athlete with a WHOOP token in their own tenant.
    pub(super) async fn whoop_athlete(repos: &Arc<RepositoryRegistry>) -> (Uuid, TenantId) {
        let user = create_test_user(&format!("{}@example.com", Uuid::new_v4()), None);
        repos.users.create(&user).await.unwrap();
        let tenant_id = TenantId::generate();
        let now = Timestamp::now();
        repos
            .tenants
            .create(&Tenant {
                id: tenant_id,
                name: format!("Tenant {tenant_id}"),
                slug: format!("tenant-{tenant_id}"),
                domain: None,
                plan: "starter".to_owned(),
                owner_user_id: user.id,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        repos
            .oauth_tokens
            .upsert_token(&UserOAuthToken {
                id: Uuid::new_v4().to_string(),
                user_id: user.id,
                tenant_id: tenant_id.to_string(),
                provider: "whoop".to_owned(),
                access_token: SecretString::from("whoop_access_token"),
                refresh_token: Some(SecretString::from("whoop_refresh")),
                token_type: "Bearer".to_owned(),
                expires_at: Some(now + Elapsed::hours(1)),
                scope: Some("read:sleep".to_owned()),
                provider_user_id: None,
                oauth_app_client_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        (user.id, tenant_id)
    }

    // carnet#995: one athlete's sync that never returns used to stop the
    // cycle, and with it background sync for every later athlete.
    #[tokio::test]
    async fn a_stalled_sync_is_dropped_at_its_deadline_and_the_next_athlete_syncs() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (stalled, _) = whoop_athlete(&repos).await;
        let (next, next_tenant) = whoop_athlete(&repos).await;

        let read = Arc::new(Mutex::new(Vec::new()));
        let orchestrator = whoop_orchestrator(
            &repos,
            StallsFor {
                stalled: stalled.to_string(),
                read: Arc::clone(&read),
            },
        );

        let auth_repos = repos.auth_repos();
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let athletes: Vec<ConnectedUser> = [stalled, next]
            .iter()
            .map(|id| ConnectedUser {
                user_id: id.to_string(),
                provider: "whoop".to_owned(),
                connected_at: Timestamp::now(),
                is_active: true,
            })
            .collect();

        // Without a deadline this never returns; the outer bound turns that
        // hang into a failure.
        timeout(
            Duration::from_secs(30),
            sync_provider_users(
                &orchestrator,
                &PierreSyncStorage::new(&repos),
                &notices,
                &athletes,
                "whoop",
                Duration::from_millis(300),
            ),
        )
        .await
        .expect("the cycle moves past the stalled athlete");

        assert_eq!(
            *read.lock().unwrap(),
            vec![stalled.to_string(), next.to_string()],
            "the stalled athlete was read first, then the next one"
        );
        let landed = auth_repos
            .oauth_tokens
            .get_provider_last_sync(next, next_tenant, "whoop")
            .await
            .unwrap();
        assert!(landed.is_some(), "the next athlete's sync landed");
    }

    /// Captures, for every event, the merged fields of its ancestor spans —
    /// what the Cloud Logging formatter stamps onto a log line.
    #[derive(Clone, Default)]
    struct SpanCapture(Arc<Mutex<Vec<Map<String, Json>>>>);

    impl<S> Layer<S> for SpanCapture
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
            let mut merged = Map::new();
            if let Some(scope) = ctx.event_scope(event) {
                for span in scope.from_root() {
                    if let Some(fields) = span.extensions().get::<SpanFields>() {
                        merged.extend(fields.0.clone());
                    }
                }
            }
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(merged);
        }
    }

    // A background sync has no request span above it, so the athlete's own
    // span is the only thing that makes its lines filterable per tenant.
    #[tokio::test]
    async fn every_line_of_an_athletes_scheduled_sync_names_their_tenant() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (athlete, tenant) = whoop_athlete(&repos).await;

        let orchestrator = whoop_orchestrator(
            &repos,
            StallsFor {
                stalled: String::new(),
                read: Arc::new(Mutex::new(Vec::new())),
            },
        );
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let user = ConnectedUser {
            user_id: athlete.to_string(),
            provider: "whoop".to_owned(),
            connected_at: Timestamp::now(),
            is_active: true,
        };

        // The scope follows the future, so `install` cannot hold it; prime
        // the inert pair it would have registered.
        log_capture::prime();
        let capture = SpanCapture::default();
        let subscriber = registry().with(SpanFieldStorage).with(capture.clone());
        sync_single_user_within(
            &orchestrator,
            &repos,
            &notices,
            &user,
            "whoop",
            Duration::from_secs(30),
            BudgetWatch::new(None, &mut HeldPasses::default()),
        )
        .with_subscriber(subscriber)
        .await;

        let lines = capture
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(!lines.is_empty(), "the sync logged under its span");
        for line in &lines {
            assert_eq!(
                line.get("user_id"),
                Some(&Json::from(athlete.to_string())),
                "bug: a sync line must name the athlete: {line:?}"
            );
            assert_eq!(
                line.get("tenant_id"),
                Some(&Json::from(tenant.to_string())),
                "bug: a sync line must name the token row's tenant: {line:?}"
            );
            assert_eq!(
                line.get("provider"),
                Some(&Json::from("whoop")),
                "bug: a sync line must name the provider: {line:?}"
            );
        }
    }

    // carnet#1491: the scheduled sync ran at the full share of the app's
    // windows, so once the day was past its background share it kept taking
    // the requests held for the reads athletes wait on.
    #[tokio::test]
    async fn a_scheduled_sync_takes_only_the_background_share_of_the_app() {
        const APP: &str = "whoop-test-app";
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (athlete, _) = whoop_athlete(&repos).await;
        let limiter = Arc::new(ProviderRateLimiter::new(
            Arc::clone(&repos.usage_counters),
            Arc::clone(&repos.provider_connections),
        ));
        let budget = RequestBudget::new(Arc::clone(&limiter), APP.to_owned(), None);
        let background_share =
            rate_limits::WHOOP_DEFAULT_DAILY_RATE_LIMIT * BACKGROUND_SHARE_PERCENT / 100;
        repos
            .usage_counters
            .increment_counter(
                PLATFORM_SCOPE,
                PLATFORM_SCOPE,
                &budget_counter_key("whoop", APP),
                &budget_period(Timestamp::now(), ONE_DAY),
                i64::from(background_share),
            )
            .await
            .unwrap();

        let admitted = Arc::new(Mutex::new(Vec::new()));
        let orchestrator = whoop_orchestrator(
            &repos,
            AdmitsEachRead {
                budget: budget.clone(),
                admitted: Arc::clone(&admitted),
            },
        );
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let user = ConnectedUser {
            user_id: athlete.to_string(),
            provider: "whoop".to_owned(),
            connected_at: Timestamp::now(),
            is_active: true,
        };
        sync_single_user_within(
            &orchestrator,
            &repos,
            &notices,
            &user,
            "whoop",
            Duration::from_secs(30),
            BudgetWatch::new(None, &mut HeldPasses::default()),
        )
        .await;

        assert_eq!(
            *admitted.lock().unwrap(),
            vec![false],
            "bug: the scheduled sync's read was admitted past the background share"
        );
        budget
            .admit("whoop")
            .await
            .expect("a read an athlete waits on keeps the rest of the day");
    }

    /// carnet#1590: a Garmin grant stored after the roster listed the athlete
    /// ends their scheduled sync on the push-fed error, which tells them
    /// nothing; a sync failing otherwise ("provider not registered") is told.
    #[tokio::test]
    async fn a_push_grant_stored_after_the_roster_tells_the_athlete_nothing() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let storage = Arc::new(PierreSyncStorage::new(&repos));
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let unregistered = whoop_orchestrator(&repos, StallsFor::default());
        let registered = storage.build_orchestrator(None, WellnessOrigins::default(), None);
        for (orchestrator, told) in [(registered.unwrap(), false), (unregistered, true)] {
            let (athlete, tenant) = create_push_fed_athlete(&repos).await.unwrap();
            let user = ConnectedUser {
                user_id: athlete.to_string(),
                provider: "garmin".to_owned(),
                connected_at: Timestamp::now(),
                is_active: true,
            };
            // Never landing, so a quiet sync cannot pass by re-arming.
            let ended = storage.get_credentials(&user.user_id, "garmin").await;
            assert!(
                ended.is_err(),
                "test setup: the sync ends on the stand-down"
            );
            sync_single_user_within(
                &orchestrator,
                &repos,
                &notices,
                &user,
                "garmin",
                Duration::from_secs(30),
                BudgetWatch::new(None, &mut HeldPasses::default()),
            )
            .await;
            let unclaimed = repos
                .provider_connections
                .claim_sync_failure_notification(athlete, tenant, SESSION_BACKEND)
                .await
                .unwrap();
            assert_eq!(unclaimed, !told, "bug: a stand-down is never told");
        }
    }
}
