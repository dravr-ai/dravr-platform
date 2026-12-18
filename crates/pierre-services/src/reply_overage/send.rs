// ABOUTME: Reports one sold extra reply to the billing provider: claimed under a lease, sent outside any lock, settled fenced
// ABOUTME: A failure is tried again with a doubling wait inside the provider's duplicate window, then given up at ERROR (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The life of one report.
//!
//! 1. **Claim.** One conditional write raises the row's attempts and holds it
//!    for [`REPORT_LEASE`], and refuses a row first attempted more than
//!    [`DUPLICATE_WINDOW`] ago: past it, the provider may no longer recognise
//!    the turn's identifier, so a resend could bill it twice.
//! 2. **Send.** The meter event carries the turn as its identifier and the
//!    reply's delivery as its time, outside any transaction or lock.
//! 3. **Settle.** Fenced on the claim's attempt: a sender whose lease lapsed
//!    and was taken over settles nothing. The row is stamped sent at our own
//!    clock, not the event's time the provider echoes back: a retry hours
//!    after delivery must still hold a pending close for the settle wait.
//!
//! A failed send is tried again after a doubling wait, from
//! [`FIRST_RETRY`] up to [`MAX_RETRY`], and given up when the next try would
//! fall past the duplicate window: the reply is then not billed, which errs
//! in the payer's favour.

use std::time::Duration;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::AppResult;
use pierre_database::repositories::{ClaimedExtra, ExtrasCarrier, ExtrasState, FailedOutcome};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use super::{on_an_ended_seat, OverageInputs};
use crate::backoff::doubling_backoff;

/// How long a claim holds its row: one meter event's round trip, with room.
pub const REPORT_LEASE: Elapsed = Elapsed::minutes(2);

/// How long after its first attempt a row may still be reported. The
/// provider recognises a repeated identifier for 24 hours; four are kept in
/// hand for clocks and queues.
pub const DUPLICATE_WINDOW: Elapsed = Elapsed::hours(20);

/// The wait after a first failed report.
const FIRST_RETRY: Duration = Duration::from_mins(1);

/// The longest wait between two reports of one row.
const MAX_RETRY: Duration = Duration::from_hours(4);

/// What one report of a turn's extra reply did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// The provider received it.
    Sent,
    /// Nothing is left to send: it was sent, voided, given up or dropped, or
    /// the turn sold none.
    Gone,
    /// It waits: its time has not come, or another sender holds it.
    NotDue,
    /// The report failed; it is tried again at `at`, as attempt
    /// `attempts + 1`.
    Retry {
        /// When it is due again.
        at: Timestamp,
        /// The attempt that failed.
        attempts: i32,
    },
}

impl SendOutcome {
    /// Stable label for a delivery's answer and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Gone => "gone",
            Self::NotDue => "not_due",
            Self::Retry { .. } => "retry",
        }
    }
}

/// Report turn `turn_id`'s extra reply to the billing provider, when it is
/// due at `now`.
///
/// # Errors
///
/// Returns the ledger's error when the claim or a settle cannot be written:
/// the row's lease then lapses and a later pass sends it under the same
/// identifier.
pub async fn send(
    inputs: &OverageInputs<'_>,
    turn_id: Uuid,
    now: Timestamp,
) -> AppResult<SendOutcome> {
    let ledger = inputs.repos.reply_ledger.as_ref();
    let claimed = ledger
        .claim_extra_reply(turn_id, now, now + REPORT_LEASE, now - DUPLICATE_WINDOW)
        .await?;
    let Some(claim) = claimed else {
        return Ok(unclaimed(ledger.extra_reply_due_at(turn_id).await?, now));
    };
    let Some(customer) = billing_customer(inputs, &claim).await? else {
        return unbillable(inputs, &claim).await;
    };
    match inputs
        .provider
        .report_extra_reply(&customer, turn_id, claim.delivered_at)
        .await
    {
        // The settle stores our clock as the time it was sent, so the close
        // waits from when the provider got the last event.
        Ok(()) => sent(inputs, &claim, now).await,
        Err(e) => failed(inputs, &claim, &e.to_string(), now).await,
    }
}

/// What a row the claim refused stands at: due later, or held by a sender
/// whose lease has not lapsed, waits; anything else has nothing to send. A
/// row due now that the claim refused is past its duplicate window, and the
/// sweep gives it up.
fn unclaimed(due_at: Option<Timestamp>, now: Timestamp) -> SendOutcome {
    match due_at {
        Some(due) if due > now => SendOutcome::NotDue,
        Some(_) | None => SendOutcome::Gone,
    }
}

/// Stop reporting `claim`'s payer's extra replies: nothing at the provider
/// bills them any more, so none of them is billed.
async fn unbillable(inputs: &OverageInputs<'_>, claim: &ClaimedExtra) -> AppResult<SendOutcome> {
    let dropped = inputs
        .repos
        .reply_ledger
        .drop_unbillable(
            claim.payer,
            "nothing at the billing provider bills the payer's extra replies",
        )
        .await?;
    error!(
        turn_id = %claim.turn_id,
        payer = %claim.payer,
        dropped = dropped.len(),
        "extra replies sold with nothing left to bill them on; they are not billed"
    );
    Ok(SendOutcome::Gone)
}

/// Settle a report the provider received, as sent at `now`.
///
/// `now` is our clock, the same one the claim was taken at, so a close waits
/// its settle time after the report that reached the provider last, however
/// long after its delivery that report was retried.
async fn sent(
    inputs: &OverageInputs<'_>,
    claim: &ClaimedExtra,
    now: Timestamp,
) -> AppResult<SendOutcome> {
    let settled = inputs
        .repos
        .reply_ledger
        .extra_reply_sent(claim.turn_id, claim.attempts, now)
        .await?;
    if settled {
        info!(turn_id = %claim.turn_id, attempts = claim.attempts, "extra reply reported");
    } else {
        debug!(
            turn_id = %claim.turn_id,
            attempts = claim.attempts,
            "extra reply reported by a sender whose lease another one took over"
        );
    }
    Ok(SendOutcome::Sent)
}

/// The customer `claim`'s payer is billed as: the one their settings row
/// names at this provider, while the row is not off and what it bills on is
/// not a coach seat that ended. `None` when nothing bills their extra
/// replies any more.
async fn billing_customer(
    inputs: &OverageInputs<'_>,
    claim: &ClaimedExtra,
) -> AppResult<Option<String>> {
    let repos = inputs.repos;
    let Some(row) = repos.reply_overage_settings.get(claim.payer).await? else {
        return Ok(None);
    };
    let billed_here =
        row.state != ExtrasState::Off && row.provider.as_deref() == Some(inputs.provider.name());
    if !billed_here {
        return Ok(None);
    }
    if row.carrier == Some(ExtrasCarrier::Seat) {
        let plan = repos
            .subscriptions
            .get_subscription_by_user(claim.payer)
            .await?;
        if on_an_ended_seat(&row, plan.as_ref()) {
            return Ok(None);
        }
    }
    Ok(row.provider_customer_id)
}

/// Settle a failed report: tried again after a doubling wait, or given up
/// when that falls past the duplicate window.
async fn failed(
    inputs: &OverageInputs<'_>,
    claim: &ClaimedExtra,
    reason: &str,
    now: Timestamp,
) -> AppResult<SendOutcome> {
    let retry_at = now + retry_wait(claim.attempts);
    let give_up_at = claim.first_attempt_at + DUPLICATE_WINDOW;
    let settled = inputs
        .repos
        .reply_ledger
        .extra_reply_failed(claim.turn_id, claim.attempts, reason, retry_at, give_up_at)
        .await?;
    Ok(match settled {
        FailedOutcome::Retry(at) => {
            warn!(
                turn_id = %claim.turn_id,
                attempts = claim.attempts,
                error = %reason,
                retry_at = %at,
                "reporting an extra reply failed; tried again"
            );
            SendOutcome::Retry {
                at,
                attempts: claim.attempts,
            }
        }
        FailedOutcome::GivenUp => {
            error!(
                turn_id = %claim.turn_id,
                payer = %claim.payer,
                attempts = claim.attempts,
                error = %reason,
                "an extra reply could not be reported inside its duplicate window; it is not billed"
            );
            SendOutcome::Gone
        }
        FailedOutcome::NotOwner => {
            debug!(
                turn_id = %claim.turn_id,
                attempts = claim.attempts,
                "a failed report settled nothing: another sender owns the row"
            );
            SendOutcome::Gone
        }
    })
}

/// The wait before the attempt after `attempts`, from [`FIRST_RETRY`],
/// doubling up to [`MAX_RETRY`].
fn retry_wait(attempts: i32) -> Elapsed {
    let wait = doubling_backoff(FIRST_RETRY, MAX_RETRY, i64::from(attempts) - 1);
    Elapsed::from_std(wait).unwrap_or(Elapsed::hours(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2027-01-20T12:00:00Z"
            .parse()
            .expect("bug in the test: a timestamp that does not parse")
    }

    #[test]
    fn a_report_waits_longer_after_each_failure_up_to_four_hours() {
        assert_eq!(
            retry_wait(1),
            Elapsed::minutes(1),
            "bug: the first failure is not tried again a minute later"
        );
        assert_eq!(
            retry_wait(3),
            Elapsed::minutes(4),
            "bug: the wait does not double with each failure"
        );
        assert_eq!(
            retry_wait(30),
            Elapsed::hours(4),
            "bug: the wait grows past four hours"
        );
    }

    #[test]
    fn a_refused_claim_waits_only_while_its_row_is_due_later() {
        assert_eq!(
            unclaimed(Some(now() + Elapsed::minutes(1)), now()),
            SendOutcome::NotDue,
            "bug: a row another sender holds is taken as gone, and its task closes"
        );
        assert_eq!(
            unclaimed(Some(now()), now()),
            SendOutcome::Gone,
            "bug: a row past its duplicate window is retried forever"
        );
        assert_eq!(
            unclaimed(None, now()),
            SendOutcome::Gone,
            "bug: a row already sent is retried"
        );
    }

    #[test]
    fn the_duplicate_window_ends_before_the_providers_does() {
        assert!(
            DUPLICATE_WINDOW + REPORT_LEASE < Elapsed::hours(24),
            "bug: a resend can land after the provider forgot the identifier"
        );
    }
}
