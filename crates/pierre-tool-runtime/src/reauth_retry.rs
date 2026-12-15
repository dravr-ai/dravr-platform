// ABOUTME: Throttled retry of a signed-in session flagged needs_reauth — one attempt per connection per interval
// ABOUTME: A flagged OAuth grant is the scheduled health sync's to visit; a served retry re-arms through the live-read path

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Revisiting a flag one failed read set.
//!
//! A `needs_reauth` flag is a verdict one attempt reached. For an OAuth
//! connection it is nearly always final: the provider refused the refresh
//! token, and only a reconnect mints a new one, unless what it refused was our
//! own client credentials. Nothing here retries one. The scheduled health sync
//! visits it once a day, under the same per-connection claim
//! (`pierre_services::health_sync`): the refresh that visit attempts sends the
//! reminders that are due, or re-arms the connection when it lands. A signed-in
//! session is different — its credential is a cookie jar the service holds, and
//! one refusal can be the service rather than the session: on 2026-09-25 the
//! capture sweep flagged a connection over a single `401` from a service
//! instance that had not seen the session import, and the flag then stood while
//! the session was fine, because every refresh path acts on `active`
//! connections only.
//!
//! So the capture sweep and the athlete's Home page also attempt a flagged
//! connection whose backend is a session-read mirror
//! ([`backend_resolver::is_mirror_backend`]), at most once per
//! [`FLAGGED_SESSION_RETRY_INTERVAL_HOURS`] per connection, across every caller
//! and replica ([`claim_flagged_session_retry`]). The attempt is an ordinary
//! live read through [`crate::activity_fetch::fetch_provider_head`]: a read
//! the session serves re-arms the connection there, and a refused one leaves
//! the flag standing and sends only a reminder that is due. A flag older than a
//! day is retried once a day, and past two weeks by the athlete's own page
//! alone (`pierre-database`'s retry claim). The interval is what keeps a retry
//! from hammering the service, and the sweep never logs in, so no retry can
//! prompt a 2FA tap.
//!
//! Every other on-demand read leaves a flagged session alone
//! ([`flagged_session`]): a chat turn's list read, a Home page's burst of
//! route reads. Each service call on a dead session is a headless sign-in
//! attempt that fails the same way, so those reads go to the live OAuth grant
//! behind the session when one stands there (carnet#1494), and otherwise
//! serve the cache and answer the reconnect. The Home retry claims its
//! attempt first and runs inside [`claimed_retry`], which is what lets its
//! read through.

use std::future::Future;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{connection_needs_reauth, TenantId};
use pierre_providers::backend_resolver::{is_mirror_backend, resolve_backend};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::runtime::ToolRuntime;

tokio::task_local! {
    /// Set while a caller runs the flagged-session retry it claimed.
    static CLAIMED_RETRY: ();
}

/// Run `work` as the retry of a flagged signed-in session its caller claimed
/// ([`claim_flagged_session_retry`]): within it, [`flagged_session`] lets the
/// read through.
pub async fn claimed_retry<F: Future>(work: F) -> F::Output {
    CLAIMED_RETRY.scope((), work).await
}

/// The flagged signed-in session a read of `provider` would go to, or `None`
/// when the read may go ahead.
///
/// `Some(backend)` when `provider` resolves to a mirror backend
/// ([`resolve_backend`]) whose connection in `tenant_id` is `needs_reauth`
/// (or revoked), outside a [`claimed_retry`]: the caller reads the live
/// grant behind `backend` when one stands there, and otherwise answers the
/// reconnect, naming `backend`, without calling the service. Only a reconnect
/// (which re-registers the connection as active) or a claimed retry the
/// session serves clears the flag. A connection list that cannot be read
/// reads as not flagged: the read then goes ahead and reports what it finds.
pub async fn flagged_session(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> Option<String> {
    if CLAIMED_RETRY.try_with(|()| ()).is_ok() {
        return None;
    }
    let repos = runtime.repos();
    let backend = resolve_backend(repos, user_id, Some(tenant_id), provider).await;
    if !is_mirror_backend(&backend) {
        return None;
    }
    let connections = repos
        .provider_connections
        .get_for_user(user_id, Some(tenant_id))
        .await
        .inspect_err(|e| {
            warn!(
                user_id = %user_id,
                provider = %backend,
                error = %e,
                "could not read whether the signed-in session is flagged; reading it"
            );
        })
        .ok()?;
    let flagged = connection_needs_reauth(&connections, &backend);
    if flagged {
        debug!(
            user_id = %user_id,
            provider = %backend,
            "the signed-in session is flagged; not read"
        );
    }
    flagged.then_some(backend)
}

/// Fewest hours between two attempts of one flagged signed-in session.
///
/// The flag itself counts as an attempt, so the first retry comes this long
/// after the flag. Six hours lets a service-side blip clear within the day
/// while costing each flagged connection at most four headless reads on its
/// first day; the claim itself slows to one a day after that.
pub const FLAGGED_SESSION_RETRY_INTERVAL_HOURS: i64 = 6;

/// Whether a flagged connection on `provider` is one the capture sweep and
/// Home retry: a signed-in session, never an OAuth grant.
#[must_use]
pub fn retries_flagged_session(provider: &str) -> bool {
    is_mirror_backend(provider)
}

/// Claim this interval's one retry of the flagged signed-in session
/// `(user_id, tenant_id, provider)`.
///
/// `false` — attempt nothing — for a provider that is not a session-read mirror, for
/// a connection that is not `needs_reauth`, and for one flagged or retried
/// within [`FLAGGED_SESSION_RETRY_INTERVAL_HOURS`]. A claim that cannot be
/// written reads as `false` too: an unthrottled attempt is the thing this
/// exists to prevent.
pub async fn claim_flagged_session_retry(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
) -> bool {
    if !retries_flagged_session(provider) {
        return false;
    }
    let due_before = Timestamp::now() - Elapsed::hours(FLAGGED_SESSION_RETRY_INTERVAL_HOURS);
    match runtime
        .repos()
        .provider_connections
        .claim_reauth_retry(user_id, tenant_id, provider, due_before)
        .await
    {
        Ok(claimed) => {
            debug!(
                user_id = %user_id,
                provider = %provider,
                claimed,
                "flagged signed-in session retry claim"
            );
            claimed
        }
        Err(e) => {
            warn!(
                user_id = %user_id,
                provider = %provider,
                error = %e,
                "flagged signed-in session retry claim failed; not retrying"
            );
            false
        }
    }
}
