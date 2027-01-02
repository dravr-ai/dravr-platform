// ABOUTME: Asks Strava whether a grant or an activity its push events said is gone really is, and erases only on its word
// ABOUTME: A few checks per pass of the resume sweep, fewer per athlete; an answer that settles nothing is asked for again later

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The checks behind Strava's push events.
//!
//! An event that says something is gone is recorded
//! ([`pierre_services::strava_claims`]) and settled here, by the resume
//! sweep, from what Strava answers with the athlete's own grant:
//!
//! - **a withdrawn grant** is one whose refresh token Strava refuses. The
//!   refresh that asks is the one every read shares, so a grant that stands
//!   is only renewed. The refused token row is what is disconnected: a grant
//!   made since the refusal is another row and stays.
//! - **a deleted activity** is one Strava answers not found for. A grant that
//!   reads every activity of the athlete's speaks for every copy, for good.
//!   To any other the activity may only have been made private: the grant's own
//!   copy goes, and comes back if Strava shows the activity again.
//!
//! Anything else (a rate limit, a failure on either side, a refusal of
//! Dravr's own client) settles nothing: the claim is asked again later, at a
//! widening interval, and is never given up, since what the athlete withdrew
//! must go. What Strava says still stands is kept and the claim is dropped.
//!
//! One pass asks at most [`CHECKS_PER_PASS`] times, whatever was received,
//! and at most [`CHECKS_PER_ATHLETE`] times of a kind for one athlete. The
//! sweep runs once a minute across every instance.

use std::sync::Arc;
use std::time::Duration;

use pierre_core::constants::oauth_providers::STRAVA;
use pierre_core::errors::{AppResult, ErrorCode};
use pierre_core::models::Activity;
use pierre_database::repositories::ActivityWriteIntent;
use pierre_providers::backend_resolver::{activity_origin, backend_pair_for};
use pierre_services::backoff::doubling_backoff;
use pierre_services::oauth_flow::{OAuthService, WithdrawnGrant};
use pierre_services::owed_deletion;
use pierre_services::strava_claims::{ACTIVITY_DELETION, GRANT_WITHDRAWAL};
use tracing::{error, info, warn};

use crate::protocol::auth::{AuthService, GrantStanding};
use crate::protocol::grant_withdrawal::GrantWithdrawal;
use crate::runtime::ToolRuntime;

/// The most claims one pass checks: a small part of what Strava allows the
/// app in a quarter of an hour, which the athletes' own reads share.
const CHECKS_PER_PASS: i64 = 4;

/// The most claims of one kind one pass checks for one athlete.
const CHECKS_PER_ATHLETE: i64 = 2;

/// How long a claim waits after a check that settled nothing, doubled per
/// check up to [`LONGEST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_mins(1);

/// The longest a claim waits between two checks.
const LONGEST_WAIT: Duration = Duration::from_hours(1);

/// The check from which a claim that still settles nothing is reported.
const REPORTED_CHECK: i64 = 12;

/// The permission under which Strava serves every activity of the athlete's.
const READS_EVERY_ACTIVITY: &str = "activity:read_all";

/// What one check of a claim established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The claim is settled: what is gone is erased, or it still stands.
    Settled,
    /// Nothing was established, or the erasure did not finish.
    AskAgain,
}

/// Check the claims due at `now_ms`, a few per pass.
///
/// A claim is put off before its check runs, so one whose check was cut
/// short is asked again and never lost.
pub(crate) async fn settle_strava_claims(resources: &Arc<dyn ToolRuntime>, now_ms: i64) {
    let intents = &resources.repos().activity_write_intents;
    let due = match intents
        .due_provider_claims(now_ms, CHECKS_PER_ATHLETE, CHECKS_PER_PASS)
        .await
    {
        Ok(due) => due,
        Err(e) => {
            warn!(error = %e, "Strava claims: the claims due could not be read");
            return;
        }
    };
    for claim in due {
        settle_claim(resources, &claim, now_ms).await;
    }
}

/// Put `claim` off to its next check, then check it now.
async fn settle_claim(resources: &Arc<dyn ToolRuntime>, claim: &ActivityWriteIntent, now_ms: i64) {
    let wait = doubling_backoff(FIRST_WAIT, LONGEST_WAIT, claim.attempts);
    let next_ms = now_ms.saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX));
    if let Err(e) = resources
        .repos()
        .activity_write_intents
        .postpone_write_intent(claim.tenant_id, &claim.id, next_ms)
        .await
    {
        warn!(user_id = %claim.user_id, kind = %claim.kind, error = %e, "Strava claims: a claim could not be put off, so it is not checked yet");
        return;
    }
    let verdict = check(resources, claim).await;
    conclude(resources, claim, verdict).await;
}

/// Drop a settled claim, and report one that has gone unanswered for long.
async fn conclude(resources: &Arc<dyn ToolRuntime>, claim: &ActivityWriteIntent, verdict: Verdict) {
    match verdict {
        Verdict::Settled => {
            if let Err(e) = resources
                .repos()
                .activity_write_intents
                .clear_write_intent(claim.tenant_id, &claim.id)
                .await
            {
                warn!(user_id = %claim.user_id, kind = %claim.kind, error = %e, "Strava claims: a settled claim could not be cleared; it is checked again");
            }
        }
        Verdict::AskAgain if claim.attempts.saturating_add(1) == REPORTED_CHECK => {
            error!(user_id = %claim.user_id, kind = %claim.kind, checks = REPORTED_CHECK, "Strava claims: Strava still has not said whether what its event named is gone; the athlete's data stays until it does");
        }
        Verdict::AskAgain => {}
    }
}

/// Ask Strava about one claim and act on its answer.
async fn check(resources: &Arc<dyn ToolRuntime>, claim: &ActivityWriteIntent) -> Verdict {
    match (claim.kind.as_str(), claim.page_ids.first()) {
        (GRANT_WITHDRAWAL, _) => check_withdrawal(resources, claim).await,
        (ACTIVITY_DELETION, Some(activity_id)) => {
            check_deletion(resources, claim, activity_id).await
        }
        (kind, _) => {
            warn!(user_id = %claim.user_id, kind, "Strava claims: a claim names nothing to check; it is dropped");
            Verdict::Settled
        }
    }
}

/// Withdraw the athlete's Strava grant if Strava refuses it.
///
/// Strava's API agreement makes the athlete's withdrawal of consent a
/// deletion obligation: the grant's token, its connection and every row it
/// contributed go, with the purge's attestation row. Their sign-in session,
/// if they hold one, keeps serving them; an athlete the grant served alone is
/// told to sign in again ([`GrantWithdrawal`]). With no token stored, a
/// disconnect that deleted it and stopped is finished; with nothing of it
/// left there is nothing to do.
async fn check_withdrawal(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
) -> Verdict {
    let (user_id, tenant_id) = (claim.user_id, claim.tenant_id);
    let standing = AuthService::new(Arc::clone(resources))
        .grant_standing(user_id, tenant_id, STRAVA)
        .await;
    let withdrawn = match standing {
        GrantStanding::Live => {
            info!(user_id = %user_id, "Strava claims: Strava renewed the grant an event said was withdrawn; the athlete stays connected");
            return Verdict::Settled;
        }
        GrantStanding::Unknown => return Verdict::AskAgain,
        GrantStanding::Dead(grant) => grant,
        GrantStanding::NoToken => WithdrawnGrant::Cleared,
    };
    let withdrawal = GrantWithdrawal::new(
        OAuthService::new(resources.data(), Arc::clone(resources.config())),
        Arc::clone(resources),
    );
    match withdrawal
        .withdraw(user_id, STRAVA, tenant_id, &withdrawn)
        .await
    {
        Ok(_) => {
            info!(user_id = %user_id, tenant_id = %tenant_id, "Strava claims: a withdrawn grant is settled");
            Verdict::Settled
        }
        Err(e) => {
            error!(user_id = %user_id, tenant_id = %tenant_id, error = %e, "Strava claims: the disconnect of a withdrawn grant failed; the athlete's Strava data remains until it is run again");
            Verdict::AskAgain
        }
    }
}

/// Erase the athlete's Strava activity `activity_id` if Strava no longer
/// holds it.
async fn check_deletion(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
    activity_id: &str,
) -> Verdict {
    let reach = match erasure_reach(resources, claim).await {
        Ok(reach) => reach,
        Err(verdict) => return verdict,
    };
    match ask_for_activity(resources, claim, activity_id).await {
        Ok(()) => let_go(resources, claim, activity_id, reach).await,
        Err(verdict) => verdict,
    }
}

/// Which copies a missing activity lets go of, from the permissions recorded
/// with the athlete's grant.
///
/// Strava answers the same for an activity that is gone and for one the grant
/// may not see, and sends a grant without [`READS_EVERY_ACTIVITY`] the same
/// delete event when the athlete makes an activity private. Only a grant known
/// to read them all speaks for the activity itself. The verdict to stop at
/// when there is no grant to ask with.
async fn erasure_reach(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
) -> Result<ErasureReach, Verdict> {
    let user_id = claim.user_id;
    let scope = match resources
        .repos()
        .oauth_tokens
        .get_token(user_id, claim.tenant_id, STRAVA)
        .await
    {
        Ok(Some(token)) => token.scope,
        Ok(None) => {
            info!(user_id = %user_id, "Strava claims: the athlete holds no Strava grant any more; nothing to check a deletion with");
            return Err(Verdict::Settled);
        }
        Err(e) => {
            warn!(user_id = %user_id, error = %e, "Strava claims: the athlete's grant could not be read; the deletion is checked later");
            return Err(Verdict::AskAgain);
        }
    };
    Ok(if reads_every_activity(scope.as_deref()) {
        ErasureReach::EveryCopy
    } else {
        ErasureReach::GrantCopy
    })
}

/// `Ok` when Strava answers that it holds no activity `activity_id`, else the
/// verdict its answer leaves.
///
/// Asked with the grant itself, never the session an athlete's reads may be
/// served from: only Strava's own API answers for the activity.
async fn ask_for_activity(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
    activity_id: &str,
) -> Result<(), Verdict> {
    let user_id = claim.user_id;
    let tenant = claim.tenant_id.to_string();
    let provider = match AuthService::new(Arc::clone(resources))
        .create_exact_provider(STRAVA, user_id, Some(&tenant))
        .await
    {
        Ok(provider) => provider,
        Err(refused) => {
            warn!(user_id = %user_id, error = ?refused.error, "Strava claims: the grant cannot be read with; the deletion is checked later");
            return Err(Verdict::AskAgain);
        }
    };
    read_answer(claim, activity_id, provider.get_activity(activity_id).await)
}

/// `Ok` when `answer` says Strava holds no such activity, else the verdict it
/// leaves.
fn read_answer(
    claim: &ActivityWriteIntent,
    activity_id: &str,
    answer: AppResult<Activity>,
) -> Result<(), Verdict> {
    let user_id = claim.user_id;
    match answer {
        Ok(_) => {
            info!(user_id = %user_id, activity_id = %activity_id, "Strava claims: Strava still serves the activity an event said was deleted; it stays");
            Err(Verdict::Settled)
        }
        Err(e) if e.code == ErrorCode::ResourceNotFound => Ok(()),
        Err(e) => {
            warn!(user_id = %user_id, activity_id = %activity_id, error = %e, "Strava claims: Strava did not say whether the activity was deleted; it is asked again");
            Err(Verdict::AskAgain)
        }
    }
}

/// Whether a grant of `scope` reads every activity of the athlete's, private
/// ones included. One whose permissions were never recorded is not known to.
///
/// The athlete may untick a permission on Strava's own page, so what Dravr
/// asked for does not say what it was granted.
fn reads_every_activity(scope: Option<&str>) -> bool {
    scope.is_some_and(|scope| {
        scope
            .split([',', ' '])
            .any(|granted| granted == READS_EVERY_ACTIVITY)
    })
}

/// Which copies of an activity an answer of Strava's lets go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErasureReach {
    /// The one the grant itself read, for as long as it may not see it.
    GrantCopy,
    /// The session's as well, for good.
    EveryCopy,
}

/// Let go of an activity Strava answered not found for, as far as `reach`
/// goes.
///
/// Within [`ErasureReach::EveryCopy`] the activity is gone, and is erased
/// under every key Strava's activities are read under
/// ([`LiveActivityStore::erase`]): the store forgets its record, remembers the
/// deletion so no later read of Strava brings it back, and stops serving its
/// cached row, its samples and its gear attribution. Kept, the row would stay
/// on Home and in the agent's answers, and every later refresh of its window
/// that Strava answers empty would be reported as a failed sync. The session's
/// copy goes only when it is Strava's activity under the same id; left, it
/// would keep the personal best the run set.
///
/// Within [`ErasureReach::GrantCopy`] it may only have been made private. The
/// grant's copy goes with what is kept beside it, gear attribution and
/// conversation link included: Dravr holds nothing of a private activity
/// through a grant that may not read it. A later read that shows the activity
/// again keeps it again, without those ([`LiveActivityStore::discard`]). The
/// session is the athlete's own sign-in, which still sees it, so its copy
/// stays.
///
/// A key's cached row and what is kept beside it go in one transaction, then
/// the store's record; the next check finishes a removal that failed.
///
/// [`LiveActivityStore::erase`]: pierre_services::live_activities::LiveActivityStore::erase
/// [`LiveActivityStore::discard`]: pierre_services::live_activities::LiveActivityStore::discard
async fn let_go(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
    activity_id: &str,
    reach: ErasureReach,
) -> Verdict {
    if reach == ErasureReach::GrantCopy {
        let dropped = resources
            .live_activities()
            .discard(claim.user_id, claim.tenant_id, STRAVA, activity_id)
            .await;
        return copy_verdict(claim, STRAVA, activity_id, dropped);
    }
    let mut verdict = Verdict::Settled;
    for key in backend_pair_for(STRAVA) {
        if key != STRAVA {
            match holds_strava_copy(resources, claim, &key, activity_id).await {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    if !owe_unreadable_copy(resources, claim, &key, activity_id).await {
                        verdict = Verdict::AskAgain;
                    }
                    continue;
                }
            }
        }
        let erased = resources
            .live_activities()
            .erase(claim.user_id, claim.tenant_id, &key, activity_id)
            .await;
        if copy_verdict(claim, &key, activity_id, erased) == Verdict::AskAgain {
            verdict = Verdict::AskAgain;
        }
    }
    verdict
}

/// What letting go of the copy under `key` left: a failure is tried again.
fn copy_verdict(
    claim: &ActivityWriteIntent,
    key: &str,
    activity_id: &str,
    gone: AppResult<bool>,
) -> Verdict {
    match gone {
        Ok(held) => {
            info!(user_id = %claim.user_id, activity_id = %activity_id, source = %key, held, "Strava claims: a copy of an activity Strava no longer shows is gone");
            Verdict::Settled
        }
        Err(e) => {
            warn!(user_id = %claim.user_id, activity_id = %activity_id, source = %key, error = %e, "Strava claims: a copy of an activity Strava no longer shows could not be removed; it is tried again");
            Verdict::AskAgain
        }
    }
}

/// Whether the mirror key `key` holds a cached copy of Strava's activity
/// `activity_id`: the session's read of it, under the same id. The bare mirror
/// key can carry another service's rows, whose ids name nothing of Strava's, so
/// a row read from elsewhere is left.
/// `None` when the row cannot be read.
async fn holds_strava_copy(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
    key: &str,
    activity_id: &str,
) -> Option<bool> {
    match resources
        .repos()
        .activity_cache
        .get_cached_activity(claim.user_id, &claim.tenant_id, key, activity_id)
        .await
    {
        Ok(cached) => Some(cached.is_some_and(|activity| {
            activity_origin(activity.provider(), activity.source()) == STRAVA
        })),
        Err(e) => {
            warn!(user_id = %claim.user_id, activity_id = %activity_id, source = %key, error = %e, "Strava claims: the session's copy of a deleted activity could not be read");
            None
        }
    }
}

/// Owe the erase of the mirror key `key`'s copy of a deleted activity, which
/// could not be read: the resume sweep reads the copy again and erases it
/// once it reads as Strava's (carnet#2034). Returns whether it is owed.
async fn owe_unreadable_copy(
    resources: &Arc<dyn ToolRuntime>,
    claim: &ActivityWriteIntent,
    key: &str,
    activity_id: &str,
) -> bool {
    owed_deletion::record(
        resources.repos(),
        owed_deletion::ERASE_STRAVA_COPY,
        claim.tenant_id,
        claim.user_id,
        key,
        activity_id,
    )
    .await
    .inspect_err(|e| {
        warn!(user_id = %claim.user_id, activity_id = %activity_id, source = %key, error = %e, "Strava claims: an unreadable session copy's erase could not be owed; the deletion is checked again");
    })
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the recorded permission speaks for every activity.
    #[test]
    fn a_grant_reads_every_activity_only_when_recorded_so() {
        for (scope, reads) in [
            (None, false),
            (Some(""), false),
            (Some(" "), false),
            (Some("activity:read_all"), true),
            (Some("read,activity:read_all"), true),
            (Some("read activity:read_all"), true),
            (Some("read"), false),
            (Some("read,activity:read"), false),
            (Some("activity:read_all_but"), false),
        ] {
            assert_eq!(
                reads_every_activity(scope),
                reads,
                "bug: {scope:?} was misread"
            );
        }
    }
}
