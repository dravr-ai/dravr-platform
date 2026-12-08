// ABOUTME: Drains the outbox of identities deleted accounts left at providers — Firebase users, unconfirmed Apple revocations
// ABOUTME: One settle path for every attempt and the sweep, with backoff; an identity stuck past N attempts logs at ERROR

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Firebase identity deletion, made durable (carnet#798).
//!
//! The account delete queues the account's Firebase uid in
//! `firebase_identity_deletions` inside its own transaction. Right after the
//! commit, `user_removal::remove_user` tries the deletion once and settles the
//! row through [`settle`]: confirmed (or already gone at Google) removes it, a
//! failure counts the attempt and holds the row for a backoff. The sweep here
//! retries every due row on the worker ledger, through the same [`settle`].
//!
//! A row that has failed [`ALERT_AFTER_ATTEMPTS`] times is logged once at
//! ERROR with `event = "firebase_identity.delete_stalled"`, which the platform
//! forwards to the admins' Slack channel like every ERROR; the sweep keeps
//! retrying it after that, at the capped backoff.
//!
//! The same outbox retries the Sign in with Apple revocations an account's
//! deletion could not confirm (App Store guideline 5.1.1(v)): the deletion
//! revokes before its transaction and, when Apple refuses or cannot be
//! reached, queues the sealed refresh token in it
//! ([`apple_revocations_to_queue`]). The sweep revokes again through the
//! same [`settle`] and backoff, and raises one stuck past the threshold as
//! `event = "apple_sign_in.revoke_stalled"`. The sweep runs when either
//! provider is configured, and retries only the kinds it holds a client for.

use std::sync::Arc;
use std::time::Duration;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::apple_oidc::{AppleOidcClient, AppleRevocation};
use pierre_auth::firebase_identity::{FirebaseIdentityDeleter, FirebaseIdentityRemoval};
use pierre_core::errors::AppResult;
use pierre_database::repositories::{
    FirebaseIdentityDeletionRepository, IdentityCleanupKind, QueuedAppleRevocations,
    WorkerRunRepository,
};
use tracing::{error, info, warn};

use crate::backoff::doubling_backoff;
use crate::periodic::spawn_periodic;

/// The ledger name the sweep runs under.
const WORKER_NAME: &str = "firebase identity deletion sweeper";

/// Sweep cadence: a queued identity is retried within a quarter hour of its
/// backoff running out.
const SWEEP_INTERVAL: Duration = Duration::from_mins(15);

/// Rows retried per pass; the rest wait for the next one.
const SWEEP_BATCH: i64 = 50;

/// Wait after the first failure; doubled after each further one.
const FIRST_RETRY: Duration = Duration::from_mins(15);

/// The longest wait between two attempts.
const MAX_RETRY: Duration = Duration::from_hours(24);

/// Failed attempts after which a stuck identity is raised to the admins.
pub const ALERT_AFTER_ATTEMPTS: i64 = 5;

/// When to try again after `attempts` failed attempts (`attempts >= 1`):
/// [`FIRST_RETRY`] doubled per earlier failure, capped at [`MAX_RETRY`].
#[must_use]
fn next_attempt_after(attempts: i64, now: Timestamp) -> Timestamp {
    let wait = doubling_backoff(FIRST_RETRY, MAX_RETRY, attempts.saturating_sub(1));
    Elapsed::from_std(wait)
        .ok()
        .and_then(|wait| now.checked_add(wait))
        .unwrap_or(now)
}

/// What one attempt on an outbox row came to.
enum Attempt<'a> {
    /// The provider no longer holds it: the row leaves the outbox
    Settled,
    /// The attempt failed, for this reason: counted and held for the backoff
    Failed(&'a str),
    /// Nothing was attempted (no client here): the row stays as it is
    Untried,
}

impl<'a> From<&'a FirebaseIdentityRemoval> for Attempt<'a> {
    fn from(removal: &'a FirebaseIdentityRemoval) -> Self {
        match removal {
            FirebaseIdentityRemoval::Failed { error } => Self::Failed(error),
            settled if settled.is_settled() => Self::Settled,
            _ => Self::Untried,
        }
    }
}

impl<'a> From<&'a AppleRevocation> for Attempt<'a> {
    fn from(revocation: &'a AppleRevocation) -> Self {
        match revocation {
            AppleRevocation::Revoked => Self::Settled,
            failed => Self::Failed(failed.outcome()),
        }
    }
}

/// Record what one deletion attempt of `firebase_uid` came to.
///
/// A settled identity leaves the outbox; a failure is counted (on top of
/// `prior_attempts`) and held for the backoff, and raised at ERROR the time
/// it reaches [`ALERT_AFTER_ATTEMPTS`].
///
/// # Errors
///
/// Returns the database error when the outbox row cannot be updated; the row
/// then stays due and the sweep retries it.
pub(crate) async fn settle(
    outbox: &dyn FirebaseIdentityDeletionRepository,
    firebase_project: &str,
    firebase_uid: &str,
    removal: &FirebaseIdentityRemoval,
    prior_attempts: i64,
    now: Timestamp,
) -> AppResult<()> {
    let row = OutboxRow {
        kind: IdentityCleanupKind::FirebaseIdentity,
        key: firebase_uid,
        project: firebase_project,
        prior_attempts,
    };
    settle_attempt(outbox, &row, removal.into(), now).await
}

/// One outbox row an attempt was made on.
struct OutboxRow<'a> {
    kind: IdentityCleanupKind,
    /// The Firebase uid, or Apple's account id
    key: &'a str,
    /// The Firebase project, or the Services ID
    project: &'a str,
    prior_attempts: i64,
}

/// Settle `row` after `attempt`: remove it, or count the failure and hold
/// it for the backoff, alerting once it reaches [`ALERT_AFTER_ATTEMPTS`].
async fn settle_attempt(
    outbox: &dyn FirebaseIdentityDeletionRepository,
    row: &OutboxRow<'_>,
    attempt: Attempt<'_>,
    now: Timestamp,
) -> AppResult<()> {
    let cause = match attempt {
        Attempt::Settled => {
            outbox.complete(row.key).await?;
            return Ok(());
        }
        Attempt::Untried => return Ok(()),
        Attempt::Failed(cause) => cause,
    };
    let attempts = row.prior_attempts.saturating_add(1);
    let retry_at = next_attempt_after(attempts, now);
    let recorded = outbox
        .record_failure(row.key, cause, retry_at)
        .await?
        .unwrap_or(attempts);
    log_failed_attempt(row, recorded, retry_at, cause);
    Ok(())
}

/// Log one failed attempt on `row`, now counted `recorded` times and held
/// until `retry_at`: an alert the time it reaches [`ALERT_AFTER_ATTEMPTS`],
/// a warning otherwise.
fn log_failed_attempt(row: &OutboxRow<'_>, recorded: i64, retry_at: Timestamp, cause: &str) {
    let stalled = recorded == ALERT_AFTER_ATTEMPTS;
    match row.kind {
        IdentityCleanupKind::FirebaseIdentity => {
            log_failed_firebase_deletion(row, recorded, retry_at, cause, stalled);
        }
        IdentityCleanupKind::AppleRevocation => {
            log_failed_apple_revocation(row, recorded, retry_at, cause, stalled);
        }
    }
}

/// [`log_failed_attempt`] for a Firebase identity deletion.
fn log_failed_firebase_deletion(
    row: &OutboxRow<'_>,
    recorded: i64,
    retry_at: Timestamp,
    cause: &str,
    stalled: bool,
) {
    if stalled {
        error!(
            event = "firebase_identity.delete_stalled",
            firebase_uid = %row.key,
            firebase_project = %row.project,
            attempts = recorded,
            error = %cause,
            "A deleted account's Firebase identity still cannot be deleted at Google; the sweep keeps retrying"
        );
    } else {
        warn!(
            firebase_uid = %row.key,
            firebase_project = %row.project,
            attempts = recorded,
            retry_at = %retry_at,
            error = %cause,
            "Firebase identity deletion failed; queued for retry"
        );
    }
}

/// [`log_failed_attempt`] for a Sign in with Apple revocation.
fn log_failed_apple_revocation(
    row: &OutboxRow<'_>,
    recorded: i64,
    retry_at: Timestamp,
    cause: &str,
    stalled: bool,
) {
    if stalled {
        error!(
            event = "apple_sign_in.revoke_stalled",
            services_id = %row.project,
            attempts = recorded,
            outcome = %cause,
            "A deleted account's Sign in with Apple authorization still cannot be revoked at Apple; the sweep keeps retrying"
        );
    } else {
        warn!(
            services_id = %row.project,
            attempts = recorded,
            retry_at = %retry_at,
            outcome = %cause,
            "Sign in with Apple revocation failed; queued for retry"
        );
    }
}

/// The revocations an account's deletion queues for retry.
///
/// Every outcome in `outcomes` (Apple's account id, Apple's answer) that
/// Apple did not confirm, first retried after the backoff of one failed
/// attempt. `None` when every revocation was confirmed.
#[must_use]
pub fn apple_revocations_to_queue(
    apple: &AppleOidcClient,
    outcomes: &[(String, AppleRevocation)],
    now: Timestamp,
) -> Option<QueuedAppleRevocations> {
    let subjects: Vec<(String, String)> = outcomes
        .iter()
        .filter(|(_, revocation)| *revocation != AppleRevocation::Revoked)
        .map(|(subject, revocation)| (subject.clone(), revocation.outcome().to_owned()))
        .collect();
    (!subjects.is_empty()).then(|| QueuedAppleRevocations {
        services_id: apple.services_id().to_owned(),
        subjects,
        retry_at: next_attempt_after(1, now),
    })
}

/// Retry every Firebase identity deletion due at `now`, up to one batch, and
/// settle each. Returns how many identities left the outbox.
///
/// # Errors
///
/// Returns the first database error; rows settled before it stay settled.
pub async fn sweep_firebase_identity_deletions(
    outbox: &dyn FirebaseIdentityDeletionRepository,
    deleter: &FirebaseIdentityDeleter,
    now: Timestamp,
) -> AppResult<usize> {
    let pending = outbox
        .due(now, IdentityCleanupKind::FirebaseIdentity, SWEEP_BATCH)
        .await?;
    let mut gone = 0;
    for row in &pending {
        let removal = deleter
            .delete_user(&row.firebase_project, &row.firebase_uid)
            .await;
        if removal.is_settled() {
            gone += 1;
        }
        settle(
            outbox,
            &row.firebase_project,
            &row.firebase_uid,
            &removal,
            row.attempts,
            now,
        )
        .await?;
    }
    if !pending.is_empty() {
        info!(
            due = pending.len(),
            deleted = gone,
            "Retried pending Firebase identity deletions"
        );
    }
    Ok(gone)
}

/// Retry every Sign in with Apple revocation due at `now`, up to one batch,
/// and settle each. Returns how many Apple confirmed.
///
/// # Errors
///
/// Returns the first database error; rows settled before it stay settled.
pub async fn sweep_apple_revocations(
    outbox: &dyn FirebaseIdentityDeletionRepository,
    apple: &AppleOidcClient,
    now: Timestamp,
) -> AppResult<usize> {
    let pending = outbox
        .due(now, IdentityCleanupKind::AppleRevocation, SWEEP_BATCH)
        .await?;
    let mut revoked = 0;
    for row in &pending {
        let outbox_row = OutboxRow {
            kind: IdentityCleanupKind::AppleRevocation,
            key: &row.firebase_uid,
            project: &row.firebase_project,
            prior_attempts: row.attempts,
        };
        let Some(token) = outbox.apple_revocation_token(&row.firebase_uid).await? else {
            // Nothing left to revoke with: the row cannot ever succeed.
            warn!(
                services_id = %row.firebase_project,
                "A queued Apple revocation holds no refresh token; dropped"
            );
            outbox.complete(&row.firebase_uid).await?;
            continue;
        };
        let revocation = apple.revoke(&token).await;
        if revocation == AppleRevocation::Revoked {
            revoked += 1;
        }
        settle_attempt(outbox, &outbox_row, (&revocation).into(), now).await?;
    }
    if !pending.is_empty() {
        info!(
            due = pending.len(),
            revoked, "Retried pending Sign in with Apple revocations"
        );
    }
    Ok(revoked)
}

/// Start the sweep on [`spawn_periodic`].
///
/// It retries the Firebase deletions when `deleter` is given and the Apple
/// revocations when `apple` is. A server with neither configured queues
/// nothing and does not start it.
pub fn start_firebase_identity_sweeper(
    outbox: Arc<dyn FirebaseIdentityDeletionRepository>,
    deleter: Option<Arc<FirebaseIdentityDeleter>>,
    apple: Option<Arc<AppleOidcClient>>,
    ledger: Arc<dyn WorkerRunRepository>,
) {
    if deleter.is_none() && apple.is_none() {
        info!(
            "Neither Firebase nor Sign in with Apple is configured; the identity deletion sweeper is not started"
        );
        return;
    }
    spawn_periodic(WORKER_NAME, SWEEP_INTERVAL, ledger, move || {
        let outbox = Arc::clone(&outbox);
        let deleter = deleter.clone();
        let apple = apple.clone();
        async move {
            let now = Timestamp::now();
            if let Some(deleter) = deleter {
                sweep_firebase_identity_deletions(outbox.as_ref(), &deleter, now).await?;
            }
            if let Some(apple) = apple {
                sweep_apple_revocations(outbox.as_ref(), &apple, now).await?;
            }
            Ok(())
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_from_a_quarter_hour_and_caps_at_a_day() {
        let now = Timestamp::now();
        assert_eq!(next_attempt_after(1, now) - now, Elapsed::minutes(15));
        assert_eq!(next_attempt_after(2, now) - now, Elapsed::minutes(30));
        assert_eq!(next_attempt_after(4, now) - now, Elapsed::hours(2));
        assert_eq!(next_attempt_after(8, now) - now, Elapsed::hours(24));
        assert_eq!(next_attempt_after(i64::MAX, now) - now, Elapsed::hours(24));
    }
}
