// ABOUTME: One continuation at a time on a parked sign-in, and what a poll that meets one is told
// ABOUTME: A poll during a running step is told to look again; one after the step ended the sign-in is told how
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
//! the window to look again. A step that ended the sign-in, connected or
//! turned down by the provider, is filed as such for a while: the flow is
//! forgotten either way, and the window that missed the answer would
//! otherwise be told its sign-in lapsed.

use std::time::Duration;

use axum::response::Response;
use dravr_sciotte::client::REQUEST_TIMEOUT;
use pierre_cache::{Cache, CacheKey, CacheResource};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::TenantId;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::sciotte::{refused_answer, require_remote_flow, REMOTE_FLOW_KEY_PROVIDER};
use crate::sign_in_grant::connected_response;

/// `details.reason` of the refusal a step gets while another runs on the same
/// sign-in: nothing failed, and the same step can be sent again shortly.
pub(crate) const STEP_IN_PROGRESS_REASON: &str = "sign_in_step_in_progress";

/// How much longer than the service's own request bound a running step stays
/// filed: the answer still has to be stored after the service gives it.
const RUNNING_MARGIN: Duration = Duration::from_secs(30);

/// How long a step that ended the sign-in answers a late poll. A window that
/// lost its request looks again when the athlete returns to the tab, well
/// inside this.
const ENDED_TTL: Duration = Duration::from_secs(600);

/// What is filed for one athlete's sign-in step.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum StepRecord {
    /// A step is running on the flow `flow_id` names.
    Running { flow_id: String },
    /// The last step connected `provider`, the backend it was stored under.
    Connected { provider: String },
    /// The provider turned the last step down, for `reason`.
    Refused { reason: String },
}

/// How a step ended.
pub(crate) enum StepEnd<'a> {
    /// The account connected to this backend provider.
    Connected(&'a str),
    /// The provider turned the sign-in down, for this reason.
    Refused(&'a str),
    /// The sign-in is still parked, or over with nothing for a late poll to
    /// be told beyond what the flow record says.
    Open,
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

/// Whether the step filed as running is the one on `flow_id`.
async fn runs_on(cache: &Cache, tenant_id: Uuid, user_id: Uuid, flow_id: &str) -> bool {
    matches!(
        recall(cache, tenant_id, user_id).await,
        Some(StepRecord::Running { flow_id: running }) if running == flow_id
    )
}

/// File how the step that ran on `flow_id` ended.
///
/// A step that left the sign-in open clears only its own record. The athlete may
/// have started another sign-in while this step ran, and a step of that one
/// is then what is filed: clearing it would let a look through to the
/// service while that step still runs, which ends the sign-in.
///
/// A refusal is filed only over the step's own record, for the same reason:
/// the sign-in started since is not the one the provider turned down, and a
/// look of that one is never answered with this refusal. A connection is
/// filed whatever is there, since the account is connected whichever sign-in
/// did it.
pub(crate) async fn end_step(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
    flow_id: &str,
    end: StepEnd<'_>,
) {
    let key = step_key(tenant_id, user_id);
    let filed = match end {
        StepEnd::Connected(provider) => {
            let record = StepRecord::Connected {
                provider: provider.to_owned(),
            };
            cache.set(&key, &record, ENDED_TTL).await
        }
        StepEnd::Refused(reason) => {
            if runs_on(cache, tenant_id, user_id, flow_id).await {
                let record = StepRecord::Refused {
                    reason: reason.to_owned(),
                };
                cache.set(&key, &record, ENDED_TTL).await
            } else {
                Ok(())
            }
        }
        StepEnd::Open => {
            if runs_on(cache, tenant_id, user_id, flow_id).await {
                cache.invalidate(&key).await
            } else {
                Ok(())
            }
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
    /// No flow is parked because the step before this one ended the sign-in;
    /// the answer that step gave.
    AlreadyEnded(Response),
}

/// The caller's parked flow, filed as having a step running on it.
///
/// # Errors
///
/// The lapsed-sign-in refusal of [`require_remote_flow`] when the caller has
/// no live flow and no step ended their sign-in lately; the `409` of
/// [`begin_step`] when a step already runs on the flow; the same `409` when
/// no flow is left and a step is still filed as running, about to file how
/// it ended the sign-in.
pub(crate) async fn hold_flow(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<HeldFlow, AppError> {
    let (flow_id, provider) = match require_remote_flow(cache, tenant_id, user_id).await {
        Ok(flow) => flow,
        Err(lapsed) => {
            return answer_after_the_end(cache, tenant_id, user_id)
                .await
                .unwrap_or(Err(lapsed))
                .map(HeldFlow::AlreadyEnded);
        }
    };
    begin_step(cache, tenant_id, user_id, &flow_id).await?;
    Ok(HeldFlow::Held { flow_id, provider })
}

/// The answer to a step that finds no parked flow because the step before it
/// ended the sign-in: what that step answered, without the alert and the
/// follow-up it raised. A step still filed as running has forgotten the flow
/// and not yet filed its end, so the window is told to look again. `None`
/// when nothing is filed, and the caller refuses the step as lapsed.
async fn answer_after_the_end(
    cache: &Cache,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Option<Result<Response, AppError>> {
    match recall(cache, tenant_id, user_id).await? {
        StepRecord::Connected { provider } => Some(Ok(connected_response(&provider, false))),
        StepRecord::Refused { reason } => Some(Ok(refused_answer(&reason))),
        StepRecord::Running { .. } => Some(Err(step_in_progress())),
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
        end_step(&cache, tenant, user, "flow-1", StepEnd::Open).await;

        assert!(
            begin_step(&cache, tenant, user, "flow-1").await.is_ok(),
            "bug: a step that ended still refuses the next"
        );
        end_step(&cache, tenant, user, "flow-1", StepEnd::Open).await;
        assert!(
            answer_after_the_end(&cache, tenant, user).await.is_none(),
            "bug: a step that left the sign-in open answers for its end"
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
        end_step(&cache, tenant, user, "flow-old", StepEnd::Open).await;

        let look = begin_step(&cache, tenant, user, "flow-new")
            .await
            .expect_err("bug: the old step's end released the step running on the new sign-in");
        assert_eq!(
            reason(&look).as_deref(),
            Some(STEP_IN_PROGRESS_REASON),
            "bug: the refusal does not tell the window to look again"
        );
    }

    /// The provider turned down a step of a sign-in the athlete had already
    /// started over. The refusal belongs to the abandoned sign-in: the step
    /// running on the new one stays filed, and no look is told the refusal.
    #[tokio::test]
    async fn a_refusal_of_an_abandoned_sign_in_never_answers_the_one_started_since() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-old").await.unwrap(); // Safe: nothing runs yet
        forget_step(&cache, tenant, user).await;
        end_step(
            &cache,
            tenant,
            user,
            "flow-old",
            StepEnd::Refused("denied on the phone"),
        )
        .await;
        assert!(
            answer_after_the_end(&cache, tenant, user).await.is_none(),
            "bug: a refusal of the abandoned sign-in answers a look of the new login"
        );

        begin_step(&cache, tenant, user, "flow-new").await.unwrap(); // Safe: the new login forgot the old step
        end_step(
            &cache,
            tenant,
            user,
            "flow-old",
            StepEnd::Refused("denied on the phone"),
        )
        .await;

        let look = answer_after_the_end(&cache, tenant, user)
            .await
            .expect("bug: the old refusal cleared the step running on the new sign-in")
            .expect_err("bug: the old refusal answers a look of the new sign-in");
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
        end_step(
            &cache,
            tenant,
            user,
            "flow-1",
            StepEnd::Connected("sciotte"),
        )
        .await;

        let answer = answer_after_the_end(&cache, tenant, user)
            .await
            .expect("bug: a step that connected leaves a late poll with no answer")
            .expect("bug: a step that connected refuses a late poll");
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
            answer_after_the_end(&cache, tenant, user).await.is_none(),
            "bug: a new login still answers the last one's connection"
        );
    }

    /// The phone dropped the request of a step the provider then turned
    /// down. The flow is forgotten with it, and the look that follows is told
    /// what the provider said, not that the sign-in lapsed.
    #[tokio::test]
    async fn a_poll_after_the_step_was_refused_is_told_the_refusal() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-1").await.unwrap(); // Safe: nothing runs yet
        end_step(
            &cache,
            tenant,
            user,
            "flow-1",
            StepEnd::Refused("denied on the phone"),
        )
        .await;

        let answer = answer_after_the_end(&cache, tenant, user)
            .await
            .expect("bug: a refused step leaves a late poll with no answer")
            .expect("bug: a refused step answers a late poll with an error");
        let body = to_bytes(answer.into_body(), 1024).await.unwrap(); // Safe: a small JSON body
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap(); // Safe: the handler's own JSON
        assert_eq!(
            body["status"], "failed",
            "bug: the late poll is not told the sign-in was turned down"
        );
        assert_eq!(
            body["error"], "denied on the phone",
            "bug: the late poll is told another reason than the step was"
        );

        forget_step(&cache, tenant, user).await;
        assert!(
            answer_after_the_end(&cache, tenant, user).await.is_none(),
            "bug: a new login still answers the last one's refusal"
        );
    }

    /// A step forgets the flow before it files how it ended. A look landing
    /// in between finds no flow and a step still running: it looks again.
    #[tokio::test]
    async fn a_poll_between_the_flow_forgotten_and_the_end_filed_looks_again() {
        let cache = cache().await;
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());

        begin_step(&cache, tenant, user, "flow-1").await.unwrap(); // Safe: nothing runs yet

        let look = answer_after_the_end(&cache, tenant, user)
            .await
            .expect("bug: a running step leaves a poll with no flow to be told it lapsed")
            .expect_err("bug: a running step answers a poll as if it had ended");
        assert_eq!(
            reason(&look).as_deref(),
            Some(STEP_IN_PROGRESS_REASON),
            "bug: the refusal does not tell the window to look again"
        );
    }
}
