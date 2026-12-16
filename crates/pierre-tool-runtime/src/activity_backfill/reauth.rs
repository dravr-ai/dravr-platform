// ABOUTME: What a background activity job does when it finds its provider session dead
// ABOUTME: Flag the connection, tell the athlete once, answer the conversation that asked
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{ReauthMark, TenantId};
use pierre_database::repositories::JobLease;
use tracing::{info, warn};
use uuid::Uuid;

use super::{now_ms, ActivityBackfillJob};
use crate::protocol::reauth_notice::{flag_needs_reauth, ReauthNotice};
use crate::runtime::ToolRuntime;

/// Reason recorded on a connection a backfill flags: the word the capture
/// sweep writes for the same condition, so `last_error` reads one way.
pub(super) const SESSION_EXPIRED: &str = "session_expired";

/// React to a backfill that found `job`'s provider session dead: flag the
/// connection, tell the athlete once, and answer the conversation that asked.
/// Returns whether a reconnect is what `job` waits for
/// ([`backfill_session_expired`]).
pub(super) async fn notify_backfill_reauth(
    job: &ActivityBackfillJob,
    attempt_started_at: Timestamp,
) -> bool {
    backfill_session_expired(
        &job.resources,
        job.user_id,
        job.tenant_id,
        &job.provider_name,
        job.pierre_conversation_id.as_deref(),
        attempt_started_at,
    )
    .await
}

/// End the history walk `job` holds under `lease` once its source refused the
/// athlete's credential, and react to it ([`notify_backfill_reauth`]).
///
/// The walked source is the athlete's own connection: flagged and told as
/// every background read does (carnet#1494). With none to flag, no reconnect
/// says when to ask again, so the end is stamped as a failure's and waits out
/// its back-off. `Ok(false)` when the row is no longer this step's.
///
/// # Errors
///
/// Returns the ledger's error when the end cannot be written.
pub(super) async fn end_refused_walk(
    job: &ActivityBackfillJob,
    lease: &JobLease,
    attempt_started_at: Timestamp,
) -> AppResult<bool> {
    let ledger = &job.resources.repos().activity_backfill_jobs;
    if notify_backfill_reauth(job, attempt_started_at).await {
        ledger.end_backfill_job_incomplete(lease).await
    } else {
        ledger.fail_history_walk(lease, now_ms()).await
    }
}

/// What a backfill that began at `attempt_started_at` does when it finds the
/// `provider` session of `(user_id, tenant_id)` dead.
///
/// 1. Flag the connection and send the once-per-transition reconnect notice,
///    through [`flag_needs_reauth`] like every other flagging path. A
///    connection the athlete reconnected after the backfill began is left
///    active and sent nothing: its session is the new one, and "your session
///    expired" over it would contradict the connection the app shows.
/// 2. Answer the conversation that asked, when there is one and messaging is
///    wired ([`crate::runtime::BackfillNotifier::push_provider_reauth`]),
///    unless the notice just reached the athlete's chats — they would read the
///    same link twice. That answer is not deduped: an athlete who asks again
///    while still disconnected gets the link again, so a first link that was
///    broken or never clicked does not silence them.
///
/// Returns whether the connection says what comes next: it stands flagged
/// until the athlete reconnects, or they reconnected since. `false` when no
/// connection row stands for the credential, or it could not be flagged:
/// nothing but time then holds the next attempt back.
///
/// `pub` so the integration suite can drive it without a session reader.
pub async fn backfill_session_expired(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    pierre_conversation_id: Option<&str>,
    attempt_started_at: Timestamp,
) -> bool {
    let (flagged, notice) = match flag_needs_reauth(
        runtime,
        user_id,
        tenant_id,
        provider,
        SESSION_EXPIRED,
        attempt_started_at,
    )
    .await
    {
        Ok((ReauthMark::ReconnectedSince, _)) => {
            info!(
                provider = %provider,
                "Activity backfill: reconnected since the backfill began; nothing to send"
            );
            return true;
        }
        Ok((mark, notice)) => (mark != ReauthMark::NoConnection, notice),
        Err(e) => {
            warn!(error = %e, provider = %provider, "Activity backfill: could not flag the expired session");
            (false, ReauthNotice::default())
        }
    };
    if notice.chat_channels > 0 {
        return flagged;
    }
    let (Some(conversation_id), Some(notifier)) =
        (pierre_conversation_id, runtime.backfill_notifier())
    else {
        return flagged;
    };
    notifier
        .push_provider_reauth(user_id, tenant_id, conversation_id, provider)
        .await;
    flagged
}
