// ABOUTME: One continuation at a time on a parked sign-in, and what a poll that meets one is told
// ABOUTME: A poll during a running step is told to look again; one after the step connected is told so
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A step that waits on the athlete's phone can run for minutes, and a phone
//! drops its request the moment the athlete leaves the tab to answer the
//! prompt. The step goes on without them: the API and the sign-in service
//! finish it, and its answer reaches nobody.
//!
//! The service takes the parked browser out of its registry while a step
//! runs, so a second step sent meanwhile is answered `no_pending_login`,
//! which this platform reads as a sign-in that lapsed and forgets. A window
//! that looks again after a dropped request would therefore end the very
//! sign-in it is waiting on (carnet#2030).
//!
//! So each continuation is filed here while it runs. A step that meets one
//! running is refused before it reaches the service, with a reason that tells
//! the window to look again. A step that ended connected is filed as such for
//! a while, because the flow is forgotten on success and the window that
//! missed the answer would otherwise be told its sign-in lapsed.

use std::time::Duration;

use axum::response::Response;
use dravr_sciotte::client::REQUEST_TIMEOUT;
use pierre_cache::{Cache, CacheKey, CacheResource};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::TenantId;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::sciotte::{require_remote_flow, REMOTE_FLOW_KEY_PROVIDER};
use crate::sign_in_grant::connected_response;

/// `details.reason` of the refusal a step gets while another runs on the same
/// sign-in: nothing failed, and the same step can be sent again shortly.
pub(crate) const STEP_IN_PROGRESS_REASON: &str = "sign_in_step_in_progress";

/// How much longer than the service's own request bound a running step stays
/// filed: the answer still has to be stored after the service gives it.
const RUNNING_MARGIN: Duration = Duration::from_secs(30);

/// How long a step that ended connected answers a late poll. A window that
/// lost its request looks again when the athlete returns to the tab, well
/// inside this.
const CONNECTED_TTL: Duration = Duration::from_secs(600);

/// What is filed for one athlete's sign-in step.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum StepRecord {
    /// A step is running on the flow `flow_id` names.
    Running { flow_id: String },
    /// The last step connected `provider`, the backend it was stored under.
    Connected { provider: String },
}

fn step_key(tenant_id: Uuid, user_id: Uuid) -> CacheKey {
    CacheKey::new(
        TenantId::from_uuid(tenant_id),
        user_id,
        REMOTE_FLOW_KEY_PROVIDER.to_owned(),
        CacheResource::SciotteLoginStep,
    )
}

async fn recall(cache: &Cache, tenant_id: Uuid, user_id: Uuid) -> Option<StepRecord> {
    match cache.get::<StepRecord>(&step_key(tenant_id, user_id)).await {
        Ok(record) => record,
        Err(e) => {
            warn!(%user_id, error = %e, "Failed to read the sign-in step record — treating it as absent");
            None
        }
    }
}

/// The refusal a step gets while another runs on the same sign-in.
fn step_in_progress() -> AppError {
    let mut refusal = AppError::new(
        ErrorCode::ResourceLocked,
        "This sign-in is still being checked. Please wait a moment.",
    );
    refusal.details = Some(Box::new(
        serde_json::json!({ "reason": STEP_IN_PROGRESS_REASON }),
    ));
    refusal
}

/// File a step as running on `flow_id`.
///
/// The read and the write are two cache calls, so two steps sent in the same
/// instant can both pass; the second then meets the service's own refusal.
///
/// # Errors
///
/// A `409` carrying [`STEP_IN_PROGRESS_REASON`] when a step already runs on
/// that flow.
async fn begin_step(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
    flow_id: &str,
) -> Result<(), AppError> {
    if let Some(StepRecord::Running { flow_id: running }) = recall(cache, tenant_id, user_id).await
    {
        if running == flow_id {
            return Err(step_in_progress());
        }
    }
    let record = StepRecord::Running {
        flow_id: flow_id.to_owned(),
    };
    if let Err(e) = cache
        .set(
            &step_key(tenant_id, user_id),
            &record,
            REQUEST_TIMEOUT + RUNNING_MARGIN,
        )
        .await
    {
        warn!(%user_id, error = %e, "Failed to file the running sign-in step");
    }
    Ok(())
}

/// File how the step that ran on `flow_id` ended: connected to `connected`,
/// or (`None`) with the sign-in still parked or over, which the flow record
/// already says.
///
/// A step that did not connect clears only its own record. The athlete may
/// have started another sign-in while this step ran, and a step of that one
/// is then what is filed: clearing it would let a look through to the
/// service while that step still runs, which ends the sign-in.
pub(crate) async fn end_step(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
    flow_id: &str,
    connected: Option<&str>,
) {
    let key = step_key(tenant_id, user_id);
    let filed = if let Some(provider) = connected {
        let record = StepRecord::Connected {
            provider: provider.to_owned(),
        };
        cache.set(&key, &record, CONNECTED_TTL).await
    } else {
        let own = matches!(
            recall(cache, tenant_id, user_id).await,
            Some(StepRecord::Running { flow_id: running }) if running == flow_id
        );
        if own {
            cache.invalidate(&key).await
        } else {
            Ok(())
        }
    };
    if let Err(e) = filed {
        warn!(%user_id, error = %e, "Failed to file the end of the sign-in step");
    }
}

/// Forget what is filed for the athlete's sign-in: a new login starts.
pub(crate) async fn forget_step(cache: &Cache, tenant_id: Uuid, user_id: Uuid) {
    if let Err(e) = cache.invalidate(&step_key(tenant_id, user_id)).await {
        warn!(%user_id, error = %e, "Failed to forget the sign-in step record");
    }
}

/// What a continuation finds when it asks for the caller's parked flow.
pub(crate) enum HeldFlow {
    /// The flow, now filed as having this step running on it.
    Held {
        /// The id the service minted for the parked browser.
        flow_id: String,
        /// The backend provider the login was started for.
        provider: String,
    },
    /// No flow is parked because the step before this one connected the
    /// account; the answer that step gave.
    AlreadyConnected(Response),
}

/// The caller's parked flow, filed as having a step running on it.
///
/// # Errors
///
/// The lapsed-sign-in refusal of [`require_remote_flow`] when the caller has
/// no live flow and no step connected them lately; the `409` of
/// [`begin_step`] when a step already runs on the flow.
pub(crate) async fn hold_flow(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<HeldFlow, AppError> {
    let (flow_id, provider) = match require_remote_flow(cache, tenant_id, user_id).await {
        Ok(flow) => flow,
        Err(lapsed) => {
            return answer_after_connecting(cache, tenant_id, user_id)
                .await
                .map(HeldFlow::AlreadyConnected)
                .ok_or(lapsed);
        }
    };
    begin_step(cache, tenant_id, user_id, &flow_id).await?;
    Ok(HeldFlow::Held { flow_id, provider })
}

/// The answer to a step that finds no parked flow because the step before it
/// connected the account: `connected`, as that step answered. `None` when no
/// step connected lately, and the caller refuses the step as lapsed.
async fn answer_after_connecting(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Option<Response> {
    match recall(cache, tenant_id, user_id).await {
        Some(StepRecord::Connected { provider }) => Some(connected_response(&provider, false)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use pierre_cache::CacheConfig;

    async fn cache() -> Cache {
        Cache::new(CacheConfig {
            enable_background_cleanup: false,
            ..CacheConfig::default()
        })
        .await
        .unwrap() // Safe: an in-memory cache always builds
    }

    fn reason(refusal: &AppError) -> Option<String> {
        refusal
            .details
            .as_ref()
            .and_then(|details| details["reason"].as_str().map(str::to_owned))
    }

    #[tokio::test]
    async fn a_step_sent_while_one_runs_on_the_flow_is_told_to_look_again() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-1").await.unwrap(); // Safe: nothing runs yet
        let second = begin_step(&cache, tenant, user, "flow-1")
            .await
            .unwrap_err();

        assert_eq!(
            second.code,
            ErrorCode::ResourceLocked,
            "bug: a step meeting one running is not refused as locked"
        );
        assert_eq!(
            reason(&second).as_deref(),
            Some(STEP_IN_PROGRESS_REASON),
            "bug: the refusal does not tell the window to look again"
        );
    }

    #[tokio::test]
    async fn a_step_that_ended_parked_lets_the_next_one_through() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-1").await.unwrap(); // Safe: nothing runs yet
        end_step(&cache, tenant, user, "flow-1", None).await;

        assert!(
            begin_step(&cache, tenant, user, "flow-1").await.is_ok(),
            "bug: a step that ended still refuses the next"
        );
        assert!(
            answer_after_connecting(&cache, tenant, user)
                .await
                .is_none(),
            "bug: a step that did not connect answers connected"
        );
    }

    /// A step left filed by a login that was started over names another flow,
    /// and never holds the new one back.
    #[tokio::test]
    async fn a_step_running_on_another_flow_refuses_nothing() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-old").await.unwrap(); // Safe: nothing runs yet

        assert!(
            begin_step(&cache, tenant, user, "flow-new").await.is_ok(),
            "bug: a step filed for another flow holds this one back"
        );
    }

    /// The athlete started another sign-in while a step of the last one still
    /// ran. That step ending must leave the running step of the new sign-in
    /// filed, or a look would reach the service beside it.
    #[tokio::test]
    async fn a_step_of_an_abandoned_sign_in_ending_leaves_the_running_one_filed() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-old").await.unwrap(); // Safe: nothing runs yet
        forget_step(&cache, tenant, user).await;
        begin_step(&cache, tenant, user, "flow-new").await.unwrap(); // Safe: the new login forgot the old step
        end_step(&cache, tenant, user, "flow-old", None).await;

        let look = begin_step(&cache, tenant, user, "flow-new")
            .await
            .expect_err("bug: the old step's end released the step running on the new sign-in");
        assert_eq!(
            reason(&look).as_deref(),
            Some(STEP_IN_PROGRESS_REASON),
            "bug: the refusal does not tell the window to look again"
        );
    }

    #[tokio::test]
    async fn a_step_running_for_one_athlete_refuses_no_other() {
        let cache = cache().await;
        let tenant = Uuid::new_v4();

        begin_step(&cache, tenant, Uuid::new_v4(), "flow-1")
            .await
            .unwrap(); // Safe: nothing runs yet

        assert!(
            begin_step(&cache, tenant, Uuid::new_v4(), "flow-1")
                .await
                .is_ok(),
            "bug: one athlete's running step refuses another athlete of the tenant"
        );
        assert!(
            begin_step(&cache, Uuid::new_v4(), Uuid::new_v4(), "flow-1")
                .await
                .is_ok(),
            "bug: one tenant's running step refuses an athlete of another tenant"
        );
    }

    #[tokio::test]
    async fn a_poll_after_the_step_connected_is_told_connected() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-1").await.unwrap(); // Safe: nothing runs yet
        end_step(&cache, tenant, user, "flow-1", Some("sciotte")).await;

        let answer = answer_after_connecting(&cache, tenant, user)
            .await
            .expect("bug: a step that connected leaves a late poll with no answer");
        let body = to_bytes(answer.into_body(), 1024).await.unwrap(); // Safe: a small JSON body
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap(); // Safe: the handler's own JSON
        assert_eq!(
            body["status"], "connected",
            "bug: the late poll is not told the account connected"
        );
        assert_eq!(
            body["provider"], "sciotte",
            "bug: the late poll names another backend than the step connected"
        );

        forget_step(&cache, tenant, user).await;
        assert!(
            answer_after_connecting(&cache, tenant, user)
                .await
                .is_none(),
            "bug: a new login still answers the last one's connection"
        );
    }
}
