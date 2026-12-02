// ABOUTME: The owner sync a WHOOP, Strava or Wahoo push starts, queued as a Cloud Tasks delivery that runs it in a request
// ABOUTME: One task per owner and event, named from both so a provider's retry dedupes; in-process where no queue runs

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Owner syncs started by a provider push (carnet#1920, ADR-037).
//!
//! A push is answered before the owner's data is read: WHOOP, Strava and
//! Wahoo all want a quick 200. The read that follows outlives the push's
//! request, and the API runs with CPU only while a request is in flight, so
//! work left running after the answer is throttled and dies with a reaped
//! instance. Where turns run on Cloud Tasks, each owner sync is therefore
//! queued as its own task and delivered back to
//! `POST /internal/provider-sync/{whoop,strava,wahoo}`, which runs the sync
//! inside that request.
//!
//! The task is named from the provider, the owner and the event, so a
//! provider that delivers the same event twice queues one sync: Cloud Tasks
//! answers the second create as already queued. The name is a hash, so it
//! carries no provider-side id.
//!
//! A Strava or Wahoo fetch that the owner's fetch gate defers waits out the
//! gate's window inside its delivery, well under the runner's dispatch
//! deadline: the wait is paid for as request time, where on the spawner it
//! had no CPU at all.
//!
//! A queue that refuses the enqueue leaves the sync to run on this instance
//! after the answer, on the drain-tracked spawner; where no Cloud Tasks
//! runner is configured (local runs, tests), that in-process run is the only
//! path.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use dravr_enforme::models::webhook::WebhookEvent;
use pierre_core::errors::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};
use uuid::Uuid;

use super::{sync_strava_owner, sync_whoop_owner, StravaWebhookEvent};
use crate::mcp::resources::ServerContext;
use crate::routes::internal_delivery::verified_runner;
#[cfg(feature = "provider-wahoo")]
use crate::routes::wahoo_webhook::sync_wahoo_owner;
use crate::services::cloud_tasks::TaskCreated;
use crate::services::turn_runner::CloudTasksRunner;

/// Where a queued Strava owner sync is delivered.
const STRAVA_SYNC_PATH: &str = "/internal/provider-sync/strava";

/// Where a queued WHOOP owner sync is delivered.
const WHOOP_SYNC_PATH: &str = "/internal/provider-sync/whoop";

/// Where a queued Wahoo owner sync is delivered.
#[cfg(feature = "provider-wahoo")]
const WAHOO_SYNC_PATH: &str = "/internal/provider-sync/wahoo";

/// The body of a queued Strava owner sync: the event, which names the owner
/// and opens the fetch window.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct StravaSync {
    event: StravaWebhookEvent,
}

/// The body of a queued WHOOP owner sync: the WHOOP user, the events the
/// payload named for them (`type:resource`, in payload order) and the
/// signed send time of the payload, which together name the task.
///
/// WHOOP sends `sleep.updated` for one sleep again once it is scored, so the
/// events alone would fold the scored update into the unscored one's task
/// and drop it; the send time tells them apart.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct WhoopSync {
    provider_user_id: String,
    events: Vec<String>,
    #[serde(default)]
    sent_at: String,
}

/// The body of a queued Wahoo owner sync: the Wahoo user, where the fetch
/// window opens, and the workout the summary named with the summary's
/// `updated_at`: together they name the task, so a retry of one summary
/// dedupes while a summary re-sent after an edit queues a sync of its own.
#[cfg(feature = "provider-wahoo")]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct WahooSync {
    owner_id: String,
    after: i64,
    #[serde(default)]
    workout_id: Option<i64>,
    #[serde(default)]
    revision: Option<String>,
}

/// One owner sync a push asks for.
#[derive(Debug)]
pub(crate) enum OwnerSync {
    /// Fetch the recent activities of the athlete a Strava event named.
    Strava(StravaSync),
    /// Run the health sync of the WHOOP user a payload named.
    Whoop(WhoopSync),
    /// Fetch the recent workouts of the athlete a Wahoo summary named.
    #[cfg(feature = "provider-wahoo")]
    Wahoo(WahooSync),
}

impl OwnerSync {
    /// The sync a Strava activity write asks for.
    pub(crate) const fn strava(event: StravaWebhookEvent) -> Self {
        Self::Strava(StravaSync { event })
    }

    /// The sync of each distinct WHOOP user a payload signed at `sent_at`
    /// names, first occurrence first: several events for one user run one
    /// sync.
    pub(crate) fn whoop(events: &[WebhookEvent], sent_at: &str) -> Vec<Self> {
        let mut syncs: Vec<WhoopSync> = Vec::with_capacity(events.len());
        for event in events {
            let named = format!("{}:{}", event.event_type, event.resource_id);
            if let Some(sync) = syncs
                .iter_mut()
                .find(|sync| sync.provider_user_id == event.user_id)
            {
                sync.events.push(named);
            } else {
                syncs.push(WhoopSync {
                    provider_user_id: event.user_id.clone(),
                    events: vec![named],
                    sent_at: sent_at.to_owned(),
                });
            }
        }
        syncs.into_iter().map(Self::Whoop).collect()
    }

    /// The sync a Wahoo workout summary asks for.
    #[cfg(feature = "provider-wahoo")]
    pub(crate) const fn wahoo(
        owner_id: String,
        after: i64,
        workout_id: Option<i64>,
        revision: Option<String>,
    ) -> Self {
        Self::Wahoo(WahooSync {
            owner_id,
            after,
            workout_id,
            revision,
        })
    }

    /// The provider, for the task name and the log lines.
    const fn provider(&self) -> &'static str {
        match self {
            Self::Strava(_) => "strava",
            Self::Whoop(_) => "whoop",
            #[cfg(feature = "provider-wahoo")]
            Self::Wahoo(_) => "wahoo",
        }
    }

    /// The `/internal/*` route the queued sync is delivered to.
    const fn path(&self) -> &'static str {
        match self {
            Self::Strava(_) => STRAVA_SYNC_PATH,
            Self::Whoop(_) => WHOOP_SYNC_PATH,
            #[cfg(feature = "provider-wahoo")]
            Self::Wahoo(_) => WAHOO_SYNC_PATH,
        }
    }

    /// What makes this sync the one a given event asks for: the provider,
    /// the owner and the event, so a resent event reads the same.
    fn identity(&self) -> String {
        match self {
            Self::Strava(sync) => format!("strava/{}", sync.event.identity()),
            Self::Whoop(sync) => format!(
                "whoop/{}/{}/{}",
                sync.provider_user_id,
                sync.sent_at,
                sync.events.join(",")
            ),
            #[cfg(feature = "provider-wahoo")]
            Self::Wahoo(sync) => sync.workout_id.map_or_else(
                || format!("wahoo/{}/after-{}", sync.owner_id, sync.after),
                |workout| {
                    format!(
                        "wahoo/{}/workout-{workout}/{}",
                        sync.owner_id,
                        sync.revision.as_deref().unwrap_or_default()
                    )
                },
            ),
        }
    }

    /// The Cloud Tasks id the sync is queued under: a name-based UUID of
    /// [`Self::identity`], which leads with hashed characters as Google
    /// recommends for create latency and keeps provider-side ids out of the
    /// name, then the provider. Letters, digits and `-` only.
    fn task_id(&self) -> String {
        let hashed = Uuid::new_v5(&Uuid::NAMESPACE_OID, self.identity().as_bytes());
        format!("{}-{}-owner-sync", hashed.simple(), self.provider())
    }

    /// The task body the delivery route reads back.
    fn body(&self) -> AppResult<Value> {
        let encoded = match self {
            Self::Strava(sync) => serde_json::to_value(sync),
            Self::Whoop(sync) => serde_json::to_value(sync),
            #[cfg(feature = "provider-wahoo")]
            Self::Wahoo(sync) => serde_json::to_value(sync),
        };
        encoded.map_err(|e| {
            AppError::internal(format!(
                "a {} owner sync did not serialize: {e}",
                self.provider()
            ))
        })
    }
}

/// Start the owner sync a push asks for, once the push is verified.
///
/// Where turns run on Cloud Tasks, the sync is queued and this returns once
/// the queue accepted it; the delivery runs it. A queue that refuses it, or
/// no queue at all, leaves it to run on this instance after the answer, on
/// the drain-tracked spawner, so a SIGTERM waits for it.
pub(crate) async fn start(resources: &Arc<ServerContext>, sync: OwnerSync) {
    if let Some(runner) = resources.common.turn_runner.cloud_tasks() {
        match enqueue(runner, &sync).await {
            Ok(()) => return,
            Err(e) => warn!(
                provider = sync.provider(),
                error = %e,
                "Cloud Tasks refused the owner sync; it runs on this instance after the answer"
            ),
        }
    }
    let spawned = Arc::clone(resources);
    resources.common.turns.clone().spawn(Box::pin(async move {
        run(&spawned, &sync).await;
    }));
}

/// Queue `sync` as the task its event names.
async fn enqueue(runner: &CloudTasksRunner, sync: &OwnerSync) -> AppResult<()> {
    let task_id = sync.task_id();
    let created = runner
        .enqueue_internal(&task_id, sync.path(), sync.body()?, None)
        .await?;
    match created {
        TaskCreated::Created => {
            info!(provider = sync.provider(), task = %task_id, "owner sync queued on Cloud Tasks");
        }
        TaskCreated::AlreadyQueued => info!(
            provider = sync.provider(),
            task = %task_id,
            "owner sync already queued for this event; the resent event adds nothing"
        ),
    }
    Ok(())
}

/// Run `sync` to its end, inside the current request or on the spawner.
async fn run(resources: &Arc<ServerContext>, sync: &OwnerSync) {
    match sync {
        OwnerSync::Strava(sync) => sync_strava_owner(resources, &sync.event).await,
        OwnerSync::Whoop(sync) => {
            let Some(orchestrator) = resources.fitness.sync_orchestrator.clone() else {
                warn!("WHOOP owner sync not run: the sync orchestrator is not configured");
                return;
            };
            sync_whoop_owner(resources, &orchestrator, &sync.provider_user_id).await;
        }
        #[cfg(feature = "provider-wahoo")]
        OwnerSync::Wahoo(sync) => sync_wahoo_owner(resources, &sync.owner_id, sync.after).await,
    }
}

/// The delivery routes, where Cloud Tasks delivers; none elsewhere, where a
/// sync runs on the instance whose push started it.
pub(crate) fn routes(resources: &Arc<ServerContext>) -> Router<Arc<ServerContext>> {
    if resources.common.turn_runner.cloud_tasks().is_none() {
        return Router::new();
    }
    // The paths spelled out: the route scan reads only literal paths.
    let router = Router::new()
        .route("/internal/provider-sync/strava", post(deliver_strava))
        .route("/internal/provider-sync/whoop", post(deliver_whoop));
    #[cfg(feature = "provider-wahoo")]
    let router = router.route("/internal/provider-sync/wahoo", post(deliver_wahoo));
    router.with_state(Arc::clone(resources))
}

/// `POST /internal/provider-sync/strava`: run the queued Strava owner sync.
///
/// # Errors
///
/// See [`delivered`].
async fn deliver_strava(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(sync): Json<StravaSync>,
) -> AppResult<(StatusCode, Json<Value>)> {
    delivered(
        &resources,
        &headers,
        OwnerSync::Strava(sync),
        "Strava owner sync",
    )
    .await
}

/// `POST /internal/provider-sync/whoop`: run the queued WHOOP owner sync.
///
/// # Errors
///
/// See [`delivered`].
async fn deliver_whoop(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(sync): Json<WhoopSync>,
) -> AppResult<(StatusCode, Json<Value>)> {
    delivered(
        &resources,
        &headers,
        OwnerSync::Whoop(sync),
        "WHOOP owner sync",
    )
    .await
}

/// `POST /internal/provider-sync/wahoo`: run the queued Wahoo owner sync.
///
/// # Errors
///
/// See [`delivered`].
#[cfg(feature = "provider-wahoo")]
async fn deliver_wahoo(
    State(resources): State<Arc<ServerContext>>,
    headers: HeaderMap,
    Json(sync): Json<WahooSync>,
) -> AppResult<(StatusCode, Json<Value>)> {
    delivered(
        &resources,
        &headers,
        OwnerSync::Wahoo(sync),
        "Wahoo owner sync",
    )
    .await
}

/// Verify a delivery and run its sync inside the request.
///
/// Answers `200` `done` whatever the sync found: an owner nobody holds, a
/// provider read that failed (the sync-failure notice tells the athlete) or
/// a fetch folded into the owner's pending one are all settled, and a retry
/// would only spend the provider's quota again. Never `429` or `503`: Cloud
/// Tasks throttles the whole queue on those.
///
/// # Errors
///
/// 401 for a missing or refused token; an internal error when Google's
/// signing keys could not be fetched, which Cloud Tasks retries.
async fn delivered(
    resources: &Arc<ServerContext>,
    headers: &HeaderMap,
    sync: OwnerSync,
    what: &'static str,
) -> AppResult<(StatusCode, Json<Value>)> {
    verified_runner(resources, headers, what).await?;
    run(resources, &sync).await;
    Ok((StatusCode::OK, Json(json!({ "status": "done" }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strava_event(object_id: u64, event_time: u64) -> StravaWebhookEvent {
        serde_json::from_value(json!({
            "object_type": "activity",
            "object_id": object_id,
            "aspect_type": "create",
            "owner_id": 456,
            "subscription_id": 789,
            "event_time": event_time,
        }))
        .unwrap_or_else(|e| panic!("fixture: {e}"))
    }

    fn whoop_event(user: &str, kind: &str, resource: &str) -> WebhookEvent {
        WebhookEvent::new("whoop", kind, user, resource)
    }

    fn is_task_id(id: &str) -> bool {
        !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }

    #[test]
    fn a_resent_strava_event_names_the_same_task() {
        let first = OwnerSync::strava(strava_event(123, 1_700_000_000)).task_id();
        let resent = OwnerSync::strava(strava_event(123, 1_700_000_000)).task_id();
        assert_eq!(first, resent, "bug: a resent event queues a second sync");
        assert!(is_task_id(&first), "bug: {first} is not a Cloud Tasks id");
        // The name is a hashed UUID and a fixed suffix, so no provider id can
        // sit in it; checking the shape avoids a hex digest matching by chance.
        let (hashed, suffix) = first.split_at(32.min(first.len()));
        assert!(
            Uuid::parse_str(hashed).is_ok() && suffix == "-strava-owner-sync",
            "bug: the task name is not a hashed UUID plus its suffix: {first}"
        );
        assert_ne!(
            first,
            OwnerSync::strava(strava_event(124, 1_700_000_000)).task_id(),
            "bug: another activity's event folds into this one's task"
        );
        assert_ne!(
            first,
            OwnerSync::strava(strava_event(123, 1_700_000_060)).task_id(),
            "bug: a later update of the same activity is dropped as a duplicate"
        );
    }

    #[test]
    fn a_whoop_payload_runs_one_sync_per_user_named_by_its_events() {
        let payload = [
            whoop_event("10", "sleep.updated", "s-1"),
            whoop_event("20", "recovery.updated", "r-1"),
            whoop_event("10", "workout.updated", "w-1"),
        ];
        let syncs = OwnerSync::whoop(&payload, "1700000000000");
        let users: Vec<&str> = syncs
            .iter()
            .filter_map(|sync| match sync {
                OwnerSync::Whoop(whoop) => Some(whoop.provider_user_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["10", "20"], "bug: one sync per user, first first");
        let OwnerSync::Whoop(first) = &syncs[0] else {
            panic!("bug: a WHOOP payload made another provider's sync");
        };
        assert_eq!(
            first.events,
            ["sleep.updated:s-1", "workout.updated:w-1"],
            "bug: the user's sync does not name every event of theirs"
        );

        let resent = OwnerSync::whoop(&payload, "1700000000000");
        assert_eq!(
            syncs[0].task_id(),
            resent[0].task_id(),
            "bug: a resent WHOOP payload queues a second sync"
        );
        let rescored = OwnerSync::whoop(&payload, "1700000600000");
        assert_ne!(
            syncs[0].task_id(),
            rescored[0].task_id(),
            "bug: a later update of the same records is dropped as a duplicate"
        );
        assert_ne!(
            syncs[0].task_id(),
            syncs[1].task_id(),
            "bug: two users share one task"
        );
        assert!(is_task_id(&syncs[1].task_id()), "bug: not a Cloud Tasks id");
    }

    #[test]
    fn a_queued_sync_reads_back_from_its_body() {
        let sync = OwnerSync::strava(strava_event(123, 1_700_000_000));
        let body = sync.body().unwrap_or_else(|e| panic!("body: {e}"));
        let read: StravaSync =
            serde_json::from_value(body).unwrap_or_else(|e| panic!("read back: {e}"));
        assert_eq!(
            OwnerSync::Strava(read).task_id(),
            sync.task_id(),
            "bug: the delivery reads back another event than the one queued"
        );
        assert_eq!(sync.path(), STRAVA_SYNC_PATH, "bug: delivered elsewhere");
    }

    #[cfg(feature = "provider-wahoo")]
    #[test]
    fn a_wahoo_summary_is_named_by_its_workout_else_its_window() {
        let summary = OwnerSync::wahoo("60462".to_owned(), 1_000, Some(56_519), None);
        assert_eq!(
            summary.task_id(),
            OwnerSync::wahoo("60462".to_owned(), 2_000, Some(56_519), None).task_id(),
            "bug: a resent summary of one workout queues a second sync"
        );
        assert_ne!(
            summary.task_id(),
            OwnerSync::wahoo("60462".to_owned(), 1_000, Some(56_520), None).task_id(),
            "bug: another workout folds into this one's task"
        );
        let edited = |at: &str| {
            OwnerSync::wahoo("60462".to_owned(), 1_000, Some(56_519), Some(at.to_owned())).task_id()
        };
        assert_eq!(
            edited("2026-12-01T10:00:00Z"),
            edited("2026-12-01T10:00:00Z"),
            "bug: a retry of one summary queues a second sync"
        );
        assert_ne!(
            edited("2026-12-01T10:00:00Z"),
            edited("2026-12-01T10:05:00Z"),
            "bug: a summary re-sent after an edit is dropped as a retry"
        );
        assert_ne!(
            OwnerSync::wahoo("60462".to_owned(), 1_000, None, None).task_id(),
            OwnerSync::wahoo("60462".to_owned(), 2_000, None, None).task_id(),
            "bug: summaries naming no workout fold across windows"
        );
        assert!(is_task_id(&summary.task_id()), "bug: not a Cloud Tasks id");
    }
}
