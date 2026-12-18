// ABOUTME: The webhook's half of extra replies: stop sales in the event's lock hold, store an extras subscription's status
// ABOUTME: Adopts an open whose answer was lost, expects the end of one closed here, and never writes the plan's row (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What a billing webhook does to a payer's extra replies.
//!
//! A plan event stops sales in the same billing lock hold that moves the
//! plan ([`stop_sales_locked`]); the provider half is left to
//! [`super::converge()`]. An event of the extras subscription itself is stored
//! on the settings row only ([`apply_extras_status`]), and a failed payment
//! of it holds sales ([`extras_payment_failed`]).

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::AppResult;
use pierre_core::models::SubscriptionStatus;
use pierre_database::repositories::{ExtrasCarrier, ExtrasSettings, ExtrasState};
use tracing::{error, info};
use uuid::Uuid;

use super::notice::{self, EndedBy, Payer};
use super::send::REPORT_LEASE;
use super::{read_facts, turn_off, ExtrasRepos, Wanted};

/// How far our clock may run ahead of the billing provider's.
///
/// The end of our own close is dated by the provider's clock, the ask by
/// ours: an end dated up to this long before the ask still counts as ours.
/// An end the provider made before we asked is dated well before it, since
/// a close is asked only once sales have stopped for minutes.
const CLOSE_CLOCK_SKEW: Elapsed = Elapsed::seconds(60);

/// Stop selling `user_id`'s extra replies when their plan, account or choice
/// no longer calls for what the row sells.
///
/// The database half of a change, made in the same billing lock hold as the
/// event that changed things. The provider half is left to
/// [`super::converge()`].
///
/// A coach seat whose plan turned past due keeps selling at the write's
/// discretion (it sells none while past due), and what it sold is made due
/// now. The caller holds the payer's billing lock.
///
/// # Errors
///
/// Returns the repository error of any read or write.
pub async fn stop_sales_locked(
    repos: &ExtrasRepos<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<()> {
    let Some(row) = repos.settings.get(user_id).await? else {
        return Ok(());
    };
    if row.state != ExtrasState::Live {
        return Ok(());
    }
    let facts = read_facts(repos, user_id, now).await?;
    let wanted = super::wanted(&facts, &row);
    if wanted.sold_as(&row) {
        return Ok(());
    }
    if wanted == Wanted::AsTheyAre {
        if row.carrier == Some(ExtrasCarrier::Seat) {
            let moved = repos
                .settings
                .flush_extra_replies(user_id, now, now + REPORT_LEASE)
                .await?;
            info!(
                user_id = %user_id,
                moved,
                "a coach seat is past due; the extra replies it sold are reported now"
            );
        }
        return Ok(());
    }
    repos
        .settings
        .begin_closing(user_id, now, now + REPORT_LEASE)
        .await?;
    info!(
        user_id = %user_id,
        wanted = ?wanted,
        "extra replies stop selling; they close once every one sold is reported"
    );
    Ok(())
}

/// A change of a subscription that bills only extra replies, as a webhook
/// delivers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtrasEvent<'a> {
    /// The extras subscription.
    pub provider_subscription_id: &'a str,
    /// The customer it bills.
    pub provider_customer_id: &'a str,
    /// The payer its metadata names.
    pub user_id: Uuid,
    /// Its status, as the provider spells it.
    pub status: &'a str,
    /// The lookup key of the price it bills, when the catalogue knows it.
    pub price_key: Option<&'a str>,
    /// Start of its current period.
    pub current_period_start: Option<Timestamp>,
    /// End of its current period.
    pub current_period_end: Option<Timestamp>,
}

/// What [`apply_extras_status`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtrasApplied {
    /// The row's subscription changed status or period; stored.
    Stored,
    /// An open whose answer was lost: the row now names the subscription.
    Adopted,
    /// The end of a subscription closed here, or that the row asked the
    /// provider to end: expected, and the opt-in stays.
    Expected,
    /// The row's subscription was ended at the provider, not here: the row
    /// is off, the opt-in cleared, and what it had not reported is dropped.
    Ended,
    /// An event older than the one the row last applied. Never the end of
    /// the row's subscription, which is final whatever its date.
    Superseded,
    /// A subscription no row names: the reconcile looks for it.
    Unclaimed,
}

/// Apply `event`, provider-dated `occurred_at`, to the payer's settings.
/// Never writes the plan's row, the account's tier or the tenant's plan.
///
/// Takes the payer's billing lock; the caller must not hold it.
///
/// # Errors
///
/// Returns the repository error of any read or write.
pub async fn apply_extras_status(
    repos: &ExtrasRepos<'_>,
    provider: &str,
    event: &ExtrasEvent<'_>,
    occurred_at: Timestamp,
) -> AppResult<ExtrasApplied> {
    let _guard = repos.subscriptions.lock_billing(event.user_id).await?;
    let now = Timestamp::now();
    let Some(mut row) = repos.settings.get(event.user_id).await? else {
        return Ok(unclaimed(provider, event));
    };
    let id = event.provider_subscription_id;
    if row.closed_subscription_id.as_deref() == Some(id) {
        return Ok(ExtrasApplied::Expected);
    }
    let ended = event
        .status
        .parse::<SubscriptionStatus>()
        .is_ok_and(SubscriptionStatus::is_over);
    if row.carrier == Some(ExtrasCarrier::Extras)
        && row.provider_subscription_id.as_deref() == Some(id)
    {
        // An end is final whatever its date: `last_event_at` may be our own
        // clock (the reconcile's refresh), and an end taken as superseded
        // would leave the row selling on a subscription nothing invoices.
        if !ended && row.last_event_at.is_some_and(|at| at > occurred_at) {
            return Ok(ExtrasApplied::Superseded);
        }
        if ended
            && row.state == ExtrasState::Closing
            && asked_to_close(row.close_requested_at, occurred_at)
        {
            return closed_here(repos, row, event, occurred_at, now).await;
        }
        if ended {
            return end_at_provider(repos, row, event, occurred_at, now).await;
        }
        row.subscription_status = Some(event.status.to_owned());
        row.period_start = event.current_period_start.or(row.period_start);
        row.period_end = event.current_period_end.or(row.period_end);
        row.last_event_at = Some(occurred_at);
        row.updated_at = now;
        repos.settings.save(&row).await?;
        return Ok(ExtrasApplied::Stored);
    }
    let adoptable = row.state == ExtrasState::Opening
        && row.carrier == Some(ExtrasCarrier::Extras)
        && row.provider_subscription_id.is_none()
        && !ended
        && row.provider.as_deref() == Some(provider)
        && row.provider_customer_id.as_deref() == Some(event.provider_customer_id)
        && event.price_key.is_some()
        && row.price_key.as_deref() == event.price_key;
    if !adoptable {
        return Ok(unclaimed(provider, event));
    }
    let facts = read_facts(repos, event.user_id, now).await?;
    let wanted = super::wanted(&facts, &row);
    row.provider_subscription_id = Some(id.to_owned());
    row.subscription_status = Some(event.status.to_owned());
    row.period_start = event.current_period_start;
    row.period_end = event.current_period_end;
    row.decision_id = None;
    row.last_error = None;
    row.last_event_at = Some(occurred_at);
    row.updated_at = now;
    if wanted.sold_as(&row) || wanted == Wanted::AsTheyAre {
        row.state = ExtrasState::Live;
    } else {
        row.state = ExtrasState::Closing;
        row.closing_since = Some(now);
    }
    repos.settings.save(&row).await?;
    info!(
        billing_provider = provider,
        user_id = %event.user_id,
        provider_subscription_id = id,
        state = %row.state,
        "an extras subscription whose opening answer was lost is adopted"
    );
    if row.state == ExtrasState::Live {
        notice::opened(
            &Payer::of_plan(event.user_id, facts.plan.as_ref()),
            &row,
            true,
        );
    }
    Ok(ExtrasApplied::Adopted)
}

/// Log an extras event for a subscription no row names.
fn unclaimed(provider: &str, event: &ExtrasEvent<'_>) -> ExtrasApplied {
    info!(
        billing_provider = provider,
        user_id = %event.user_id,
        provider_subscription_id = event.provider_subscription_id,
        status = event.status,
        "an extras subscription no row names changed; the reconcile checks it"
    );
    ExtrasApplied::Unclaimed
}

/// Whether an end the provider dates `ended_at` came after a row asked it,
/// at `close_requested_at`, to end the subscription: our own close.
///
/// The provider dates an end to the whole second and by its own clock, so
/// the ask is compared on the second it was made in, less
/// [`CLOSE_CLOCK_SKEW`].
pub(super) fn asked_to_close(close_requested_at: Option<Timestamp>, ended_at: Timestamp) -> bool {
    close_requested_at.is_some_and(|asked| ended_at >= asked.trunc_subsecs(0) - CLOSE_CLOCK_SKEW)
}

/// The row's extras subscription ended after the row asked for it, as
/// [`asked_to_close`] reads the two clocks.
///
/// That is our own close, whose answer was lost or is not stored yet: the
/// row turns off with the subscription as the one closed here, and the
/// opt-in stays, so what is wanted opens again. Nothing should be waiting
/// (a close waits for every report); anything that is can no longer be
/// billed and is dropped at ERROR.
async fn closed_here(
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    event: &ExtrasEvent<'_>,
    occurred_at: Timestamp,
    now: Timestamp,
) -> AppResult<ExtrasApplied> {
    let carrier = row.carrier;
    turn_off(&mut row, now);
    row.closed_subscription_id = Some(event.provider_subscription_id.to_owned());
    row.last_event_at = Some(occurred_at);
    row.last_error = None;
    repos.settings.save(&row).await?;
    let dropped = repos
        .reply_ledger
        .drop_unbillable(
            event.user_id,
            "the extras subscription closed before they were reported",
        )
        .await?;
    if dropped.is_empty() {
        info!(
            user_id = %event.user_id,
            provider_subscription_id = event.provider_subscription_id,
            "the extras subscription being closed has ended; the row is off"
        );
    } else {
        error!(
            user_id = %event.user_id,
            provider_subscription_id = event.provider_subscription_id,
            dropped = dropped.len(),
            "the extras subscription being closed ended with extra replies not reported; they \
             are not billed"
        );
    }
    notice::closed(
        &Payer::read(repos.subscriptions, event.user_id).await,
        carrier,
        EndedBy::Dravr,
        Some(dropped.len()),
    );
    Ok(ExtrasApplied::Expected)
}

/// The row's extras subscription was ended at the provider, by its dunning
/// or by an admin, not by a close of ours.
///
/// Even while closing, an end dated more than [`CLOSE_CLOCK_SKEW`] before the
/// row asked is not ours. Nothing sells, the opt-in is cleared so nothing
/// reopens by itself, and what was not reported is dropped, since nothing
/// bills it any more.
async fn end_at_provider(
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    event: &ExtrasEvent<'_>,
    occurred_at: Timestamp,
    now: Timestamp,
) -> AppResult<ExtrasApplied> {
    row.last_event_at = Some(occurred_at);
    let dropped = store_provider_end(repos, &mut row, Some(event.status), now).await?;
    error!(
        user_id = %event.user_id,
        provider_subscription_id = event.provider_subscription_id,
        dropped,
        "an extras subscription was ended at the billing provider, not by Dravr; the opt-in \
         is cleared and the extra replies not reported yet are not billed"
    );
    Ok(ExtrasApplied::Ended)
}

/// Store `row` off for an extras subscription the provider ended, `status`
/// as it last said, with the opt-in cleared, and drop what it had not
/// reported. Announced as `extra_replies.closed` by the provider.
///
/// Returns how many were dropped. The caller logs it.
pub(super) async fn store_provider_end(
    repos: &ExtrasRepos<'_>,
    row: &mut ExtrasSettings,
    status: Option<&str>,
    now: Timestamp,
) -> AppResult<usize> {
    let carrier = row.carrier;
    turn_off(row, now);
    row.enabled = false;
    row.subscription_status = status.map(str::to_owned);
    row.last_error = Some("the extras subscription was ended at the billing provider".to_owned());
    repos.settings.save(row).await?;
    let dropped = repos
        .reply_ledger
        .drop_unbillable(row.user_id, "the extras subscription ended at the provider")
        .await?;
    notice::closed(
        &Payer::read(repos.subscriptions, row.user_id).await,
        carrier,
        EndedBy::Provider,
        Some(dropped.len()),
    );
    Ok(dropped.len())
}

/// Record that the extra replies of a subscription no plan row holds were
/// not paid.
///
/// The extras subscription turns past due, and the reply's write sells none
/// while it is. The plan's row is never touched. `None` when no row bills
/// extra replies on it.
///
/// Takes the payer's billing lock; the caller must not hold it.
///
/// # Errors
///
/// Returns the repository error of any read or write.
pub async fn extras_payment_failed(
    repos: &ExtrasRepos<'_>,
    provider: &str,
    provider_subscription_id: &str,
    occurred_at: Timestamp,
) -> AppResult<Option<ExtrasApplied>> {
    let Some(seen) = repos
        .settings
        .find_by_subscription(provider, provider_subscription_id)
        .await?
    else {
        return Ok(None);
    };
    let _guard = repos.subscriptions.lock_billing(seen.user_id).await?;
    let Some(mut row) = repos
        .settings
        .find_by_subscription(provider, provider_subscription_id)
        .await?
        .filter(|row| row.carrier == Some(ExtrasCarrier::Extras))
    else {
        return Ok(None);
    };
    if row.last_event_at.is_some_and(|at| at > occurred_at) {
        return Ok(Some(ExtrasApplied::Superseded));
    }
    row.subscription_status = Some(SubscriptionStatus::PastDue.as_str().to_owned());
    row.last_event_at = Some(occurred_at);
    row.updated_at = Timestamp::now();
    repos.settings.save(&row).await?;
    info!(
        billing_provider = provider,
        user_id = %row.user_id,
        provider_subscription_id,
        "an extra replies invoice was not paid; none sell until it is"
    );
    Ok(Some(ExtrasApplied::Stored))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_dated_within_the_clock_skew_before_our_ask_is_our_own_close() {
        let asked = Timestamp::now();
        assert!(
            asked_to_close(Some(asked), asked.trunc_subsecs(0) - Elapsed::seconds(30)),
            "bug: an end the provider's slower clock dates 30 s before our ask clears the opt-in"
        );
        assert!(
            !asked_to_close(Some(asked), asked - Elapsed::minutes(5)),
            "bug: an end 5 minutes before our ask, the provider's own, reads as our close"
        );
        assert!(
            !asked_to_close(None, asked),
            "bug: an end reads as our close though nothing asked for one"
        );
    }
}
