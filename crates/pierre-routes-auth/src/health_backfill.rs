// ABOUTME: The health backfill a provider connect starts, and how its landing or failure is reported
// ABOUTME: Shared by the OAuth callback, the pasted-key connect and the provider sign-in
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use dravr_enforme::{EnformeError, SyncOrchestrator};
use pierre_database::RepositoryRegistry;
use pierre_providers::backend_resolver;
use pierre_providers::connect_prefetch::{ConnectPrefetches, PrefetchKey, PrefetchTicket};
use pierre_providers::request_budget::in_background;
use pierre_services::health_sync::{sync_error_is_push_stand_down, wellness_pull_stands_down};
use pierre_services::provider_refresh::token_tenant;
use pierre_services::sync_failure_notice::{sync_pass_landed, SyncFailureNotices};
use tracing::{error, info};
use uuid::Uuid;

use crate::connect_follow_up::ConnectFollowUpRunner;
use crate::first_sync::{backfill_verdict, BackfillVerdict, FirstSyncSlot};

/// Run the health data backfill a provider connect owes, inside the caller's
/// request or task, and report its outcome.
///
/// Runs the sync orchestrator's incremental sync, whose reach is the
/// provider's own recent window, so the user gets recent data immediately
/// after connecting a wearable provider, whether through OAuth, a pasted API
/// key (intervals.icu) or a provider sign-in (Garmin, COROS). `provider` is the
/// name the sync knows it under; a provider the sync does not manage
/// (Strava's activities, read on demand) has nothing to backfill, and
/// nothing runs. A backfill that fails tells the athlete once, through the
/// sync-failure notices; one that lands re-arms them. One that ended without
/// an error but could not sync a data type did not land ([`sync_pass_landed`]):
/// it is told as a failure, and neither re-arms nor reports a landing
/// (carnet#2112).
///
/// A sign-in connect queues its follow-up only once the activity pre-fetch it
/// started on the same session has finished, so the backfill never reads the
/// session beside it: each read is a browser on the session-read service, and
/// a connect that fires both at once sheds its own reads (carnet#736). For
/// as long as it reads a session, the backfill holds the connection's key in
/// the same per-connection registry the pre-fetch held
/// ([`ConnectPrefetches::begin_after`]), so a list read that arrives after the
/// pre-fetch has finished waits for the backfill and reads after it, never
/// beside it (carnet#1920).
///
/// A backfill that lands records is reported to the [`crate::FirstSyncHook`]
/// as the athlete's data landing (carnet#831); whether it is their first is
/// the hook's to decide. It returns once that report did, so the connection's
/// history walk, which must not read the session before it, follows it
/// ([`ConnectFollowUpRunner::run`]).
pub(crate) async fn run_health_backfill(
    runner: &ConnectFollowUpRunner,
    user_id: Uuid,
    provider: &str,
) {
    if !runner.health_sync_backfills(provider) {
        tracing::debug!(
            provider,
            "No health sync for this provider; nothing to backfill"
        );
        return;
    }
    let Some(orchestrator) = runner.sync_orchestrator() else {
        return;
    };
    let backfill = HealthBackfill {
        orchestrator: Arc::clone(orchestrator),
        repos: Arc::clone(runner.repos()),
        notices: runner.notices().clone(),
        first_sync: Arc::clone(runner.first_sync()),
        user_id: user_id.to_string(),
        provider: provider.to_owned(),
    };
    // Nobody waits on the backfill but its own follow-up: its session reads
    // count as background (carnet#1661).
    in_background(backfill.run()).await;
}

/// One connect's health backfill of `provider` for `user_id`, and its report.
struct HealthBackfill {
    /// The orchestrator the backfill syncs on, shared with the server's
    /// other syncs.
    orchestrator: Arc<SyncOrchestrator>,
    /// The registry the stand-down checks and the token tenant are read from,
    /// shared with the server.
    repos: Arc<RepositoryRegistry>,
    /// The sync-failure notice a failed backfill tells, and a landed one re-arms.
    notices: SyncFailureNotices,
    /// Told when the backfill lands the athlete's data.
    first_sync: FirstSyncSlot,
    /// The athlete.
    user_id: String,
    /// The provider, under the name the sync knows it by.
    provider: String,
}

impl HealthBackfill {
    /// Run the sync unless the provider's wellness reaches the athlete by
    /// push, and report its outcome.
    async fn run(self) {
        // Wellness the provider pushes has nothing to pull (carnet#1257).
        if wellness_pull_stands_down(&self.repos, &self.user_id, &self.provider).await {
            return;
        }
        let session = self.hold_session().await;
        info!(
            user_id = %self.user_id,
            provider = %self.provider,
            "Triggering initial health data backfill after OAuth connection"
        );
        let outcome = self
            .orchestrator
            .sync_user(&self.user_id, &self.provider)
            .await;
        // The session is free before the report: the history walk it starts
        // reads the session next.
        drop(session);
        if let Some(unlanded) = outcome
            .as_ref()
            .ok()
            .filter(|result| !sync_pass_landed(result))
        {
            error!(
                user_id = %self.user_id,
                provider = %self.provider,
                records_created = unlanded.records_created,
                data_types_failed = unlanded.records_errored,
                "Initial health data backfill did not land: a data type failed"
            );
            self.settle(BackfillVerdict::Failed).await;
            return;
        }
        self.report(outcome.as_ref().map(|landed| {
            landed
                .records_created
                .saturating_add(landed.records_updated)
        }))
        .await;
    }

    /// Hold the connection's key in the connect registry while the backfill
    /// reads its session, once any read holding it has finished; `None` when
    /// the sync reads an API rather than a session (an API serves reads side
    /// by side), the connection has no token row, or the holder is wedged.
    async fn hold_session(&self) -> Option<PrefetchTicket> {
        let backend = backend_resolver::sync_backend(&self.provider);
        if !backend_resolver::is_mirror_backend(&backend) {
            return None;
        }
        let user_id = Uuid::parse_str(&self.user_id).ok()?;
        let tenant = token_tenant(&self.repos.auth_repos(), user_id, &backend).await?;
        ConnectPrefetches::global()
            .begin_after(PrefetchKey::new(tenant, user_id, backend))
            .await
    }

    /// Report a finished backfill, `Ok` with the records it landed: a failure
    /// is logged and told (or not, as [`backfill_verdict`] says), a landing
    /// re-arms the notice and reaches the [`crate::FirstSyncHook`], and a push
    /// grant stored while it ran tells nothing ([`FailedBackfill::StoodDown`]).
    async fn report(&self, outcome: Result<u32, &EnformeError>) {
        let (user_id, provider) = (&self.user_id, &self.provider);
        let verdict = match outcome {
            Ok(landed) => backfill_verdict(Ok(landed)),
            Err(e) => match settle_failed_backfill(&self.repos, user_id, provider, e).await {
                FailedBackfill::StoodDown => return,
                FailedBackfill::Failed(verdict) => {
                    // `backend` is the connection the sync read: the Garmin
                    // grant's backfill reads the username-and-password session.
                    error!(
                        error = %e,
                        user_id = %user_id,
                        provider = %provider,
                        backend = %backend_resolver::sync_backend(provider),
                        "Initial health data backfill failed"
                    );
                    verdict
                }
            },
        };
        self.settle(verdict).await;
    }

    /// Act on a backfill's `verdict`: a told failure notifies once, a landing
    /// re-arms the notice and reaches the [`crate::FirstSyncHook`].
    async fn settle(&self, verdict: BackfillVerdict) {
        let (user_id, provider) = (&self.user_id, &self.provider);
        // A failure the athlete is not told about (a dead credential, the
        // shared quota) neither notifies nor re-arms.
        if verdict == BackfillVerdict::FailedUntold {
            return;
        }
        let Ok(user_uuid) = Uuid::parse_str(user_id) else {
            return;
        };
        let backend = backend_resolver::sync_backend(provider);
        let Some(tenant) = token_tenant(&self.repos.auth_repos(), user_uuid, &backend).await else {
            return;
        };
        if verdict == BackfillVerdict::Failed {
            self.notices.sync_failed(user_uuid, tenant, &backend).await;
            return;
        }
        self.notices.sync_landed(user_uuid, tenant, &backend).await;
        if verdict == BackfillVerdict::Landed {
            if let Some(hook) = self.first_sync.get() {
                hook.data_landed(user_uuid, tenant, provider).await;
            }
        }
    }
}

/// How a connect backfill that ended on an error is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailedBackfill {
    /// A push grant stored while it ran took the wellness over
    /// ([`sync_error_is_push_stand_down`]): the pre-sync stand-down reached
    /// late, so it is neither logged as an error nor told, and nothing
    /// re-arms (carnet#1590).
    StoodDown,
    /// It failed: logged as an error, and told or not as the verdict says.
    Failed(BackfillVerdict),
}

/// Settle a connect backfill of `provider` for `user_id` that ended on
/// `error`.
///
/// The session sign-in's backfill reads Garmin wellness from the session; the
/// Garmin OAuth callback that follows it can store the push grant while
/// that backfill runs, and the backfill's next cursor read then ends on the
/// push-fed error. Only that error, with the push confirmed to serve the
/// athlete now, stands down: any other failure, a store failure that
/// coincides with a grant included, is a failure.
async fn settle_failed_backfill(
    repos: &RepositoryRegistry,
    user_id: &str,
    provider: &str,
    error: &EnformeError,
) -> FailedBackfill {
    if sync_error_is_push_stand_down(repos, user_id, provider, error).await {
        return FailedBackfill::StoodDown;
    }
    FailedBackfill::Failed(backfill_verdict(Err(error)))
}

#[cfg(test)]
mod tests {
    use dravr_enforme::traits::cursor_store::SyncCursorStore;
    use pierre_services::health_sync::{PierreSyncStorage, WellnessOrigins};
    use pierre_test_support::db::create_test_db;
    use pierre_test_support::garmin::{
        connect_garmin_session, create_athlete, create_push_fed_athlete, SESSION_BACKEND,
    };

    use super::*;

    /// The push-fed error a pull of `user`'s Garmin wellness ends on while the
    /// grant serves it.
    async fn push_fed_error(repos: &Arc<RepositoryRegistry>, user: Uuid) -> EnformeError {
        PierreSyncStorage::new(repos)
            .get_cursor(&user.to_string(), "garmin", "sleep")
            .await
            .expect_err("test setup: the grant serves the wellness, so the pull must not read")
    }

    /// carnet#1590: the session sign-in's backfill runs on the session and the
    /// Garmin grant lands mid-sync, so the sync ends on the push-fed error.
    /// Its report tells the athlete nothing, while a store error, with the
    /// same grant live, still claims their sync-failure notice.
    ///
    /// The test enters at `report`, after `run`'s pre-sync stand-down: that
    /// check stops a backfill of an athlete the grant already serves, so the
    /// grant landing mid-sync is reproduced by the error the sync's next
    /// cursor read ends on.
    #[tokio::test]
    async fn a_push_grant_landing_mid_backfill_is_not_told_and_a_store_error_is() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let storage = Arc::new(PierreSyncStorage::new(&repos));
        let notices = SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None);
        let store_down = EnformeError::store("Failed to look up user tokens: pool timed out");
        for told in [false, true] {
            let (user, tenant) = create_push_fed_athlete(&repos).await.unwrap();
            let overtaken = push_fed_error(&repos, user).await;
            let backfill = HealthBackfill {
                orchestrator: storage
                    .build_orchestrator(None, WellnessOrigins::default(), None)
                    .unwrap(),
                repos: Arc::clone(&repos),
                notices: notices.clone(),
                first_sync: FirstSyncSlot::default(),
                user_id: user.to_string(),
                provider: "garmin".to_owned(),
            };
            backfill
                .report(Err(if told { &store_down } else { &overtaken }))
                .await;
            let unclaimed = repos
                .provider_connections
                .claim_sync_failure_notification(user, tenant, SESSION_BACKEND)
                .await
                .unwrap();
            assert_eq!(
                unclaimed, !told,
                "bug: a grant landing mid-backfill is never told, a store failure always is"
            );
        }
    }

    /// carnet#2112: a backfill that ended without an error but could not sync
    /// a data type did not land. It settles as a told failure: the athlete's
    /// sync-failure notice is claimed, so the next told failure stays quiet,
    /// and nothing re-arms it as a landing would.
    #[tokio::test]
    async fn an_unlanded_backfill_is_told_as_a_failure() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (athlete, tenant) = create_athlete(&repos).await.unwrap();
        connect_garmin_session(&repos, athlete, tenant)
            .await
            .unwrap();
        let backfill = HealthBackfill {
            orchestrator: Arc::new(PierreSyncStorage::new(&repos))
                .build_orchestrator(None, WellnessOrigins::default(), None)
                .unwrap(),
            repos: Arc::clone(&repos),
            notices: SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None),
            first_sync: FirstSyncSlot::default(),
            user_id: athlete.to_string(),
            provider: "garmin".to_owned(),
        };

        backfill.settle(BackfillVerdict::Failed).await;

        let unclaimed = repos
            .provider_connections
            .claim_sync_failure_notification(athlete, tenant, SESSION_BACKEND)
            .await
            .unwrap();
        assert!(
            !unclaimed,
            "bug: a backfill that did not land must tell the athlete, claiming the notice"
        );
    }

    /// The push-fed error stands down only when the push does serve the
    /// athlete now: without a grant it is a failure, logged but untold, since
    /// nothing the athlete can do would change it.
    #[tokio::test]
    async fn the_push_fed_error_without_a_grant_is_a_failure() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (pushed, _) = create_push_fed_athlete(&repos).await.unwrap();
        let push_fed = push_fed_error(&repos, pushed).await;

        let (session_only, tenant) = create_athlete(&repos).await.unwrap();
        connect_garmin_session(&repos, session_only, tenant)
            .await
            .unwrap();
        assert_eq!(
            settle_failed_backfill(&repos, &session_only.to_string(), "garmin", &push_fed).await,
            FailedBackfill::Failed(BackfillVerdict::FailedUntold),
            "bug: no grant serves this athlete, so the error is a failure, and an untold one"
        );
    }

    /// carnet#1920: a session backfill holds the connection's key in the
    /// connect registry, so a list read of that session finds a read in
    /// flight and waits for it; the key is free once the backfill lets go.
    #[tokio::test]
    async fn a_session_backfill_holds_the_connection_a_list_read_waits_on() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (athlete, tenant) = create_athlete(&repos).await.unwrap();
        connect_garmin_session(&repos, athlete, tenant)
            .await
            .unwrap();
        let backfill = HealthBackfill {
            orchestrator: Arc::new(PierreSyncStorage::new(&repos))
                .build_orchestrator(None, WellnessOrigins::default(), None)
                .unwrap(),
            repos: Arc::clone(&repos),
            notices: SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None),
            first_sync: FirstSyncSlot::default(),
            user_id: athlete.to_string(),
            provider: "garmin".to_owned(),
        };
        let key = PrefetchKey::new(tenant, athlete, SESSION_BACKEND);

        let held = backfill
            .hold_session()
            .await
            .expect("bug: the session backfill read without holding its connection");
        assert!(
            ConnectPrefetches::global().in_flight(&key).is_some(),
            "bug: a list read of the session finds nothing to wait on during the backfill"
        );
        drop(held);
        assert!(
            ConnectPrefetches::global().in_flight(&key).is_none(),
            "bug: the backfill pinned the connection after it finished"
        );
    }

    /// An API's backfill holds nothing: an API serves reads side by side, and
    /// a list read must not wait on it.
    #[tokio::test]
    async fn an_api_backfill_holds_no_connection() {
        let db = create_test_db().await.unwrap();
        let repos = Arc::clone(db.repositories());
        let (athlete, _) = create_athlete(&repos).await.unwrap();
        let backfill = HealthBackfill {
            orchestrator: Arc::new(PierreSyncStorage::new(&repos))
                .build_orchestrator(None, WellnessOrigins::default(), None)
                .unwrap(),
            repos: Arc::clone(&repos),
            notices: SyncFailureNotices::new(Arc::clone(&repos.provider_connections), None),
            first_sync: FirstSyncSlot::default(),
            user_id: athlete.to_string(),
            provider: "whoop".to_owned(),
        };
        assert!(
            backfill.hold_session().await.is_none(),
            "bug: an API backfill made list reads wait on it"
        );
    }
}
