// ABOUTME: The passes over every payer's extra replies: the sweep that reports due rows and settles moving ones, and the daily reconcile
// ABOUTME: The reconcile closes orphaned extras subscriptions and compares what was reported with what the provider counted (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Two passes, each over many payers; a payer that fails is logged and the
//! pass goes on.
//!
//! - [`sweep`], every few minutes: give up the rows whose duplicate window
//!   closed, report the rows that are due (a lost task, a crash after the
//!   reply's commit, a retry), and move every opening or closing row one
//!   step, and every live row that no longer sells as its account calls for.
//! - [`reconcile`], daily: move every payer's row one step; close any extras
//!   subscription the provider holds that no row names (an open whose answer
//!   was lost); log at ERROR the extra replies a coach seat ended by the
//!   provider may not have billed; and compare, per customer, the extra
//!   replies reported for a past day with what the provider counted. It
//!   never reports anything itself.
//!
//! A live row whose plan no longer wants it as it sells (an admin override
//! or a cohort grant, which no webhook announces) sells nothing meanwhile:
//! admission and the reply's write both read the account's tier and grants.
//! The next sweep lists it, and moves it to closing.

use std::collections::HashMap;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::billing::{usage_minute, ExtrasRefusal, ExtrasSubscription};
use pierre_core::errors::AppResult;
use pierre_core::models::{Subscription, SubscriptionStatus, UserTier};
use pierre_database::repositories::{ExtrasCarrier, ExtrasSettings, ExtrasState};
use tracing::{error, info, warn};
use uuid::Uuid;

use super::converge::{self, converge_locked};
use super::send::{self, SendOutcome, DUPLICATE_WINDOW};
use super::webhook::store_provider_end;
use super::{sold_as, ExtrasRepos, OverageInputs};

/// How long a live row stands unchanged before the reconcile ends it for a
/// subscription the provider no longer lists.
const UNLISTED_SETTLE: Elapsed = Elapsed::minutes(30);

/// Rows one sweep reports, and payers it moves.
const SWEEP_BATCH: i64 = 50;

/// How far back the day the reconcile compares ends: every reply delivered
/// before it was reported or given up by now.
const COMPARED_DAY_ENDS: Elapsed = Elapsed::days(1);

/// What one sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtrasSweep {
    /// Rows given up: their duplicate window closed before they were sent.
    pub given_up: usize,
    /// Rows the provider received.
    pub sent: usize,
    /// Rows whose report failed and is tried again.
    pub retried: usize,
    /// Opening or closing payers moved one step.
    pub converged: usize,
    /// Rows or payers that failed and are left for the next pass.
    pub failed: usize,
}

/// One sweep at `now`.
///
/// # Errors
///
/// Returns the repository error when the rows or the payers cannot be
/// listed; one that fails on its own is logged and the sweep goes on.
pub async fn sweep(inputs: &OverageInputs<'_>, now: Timestamp) -> AppResult<ExtrasSweep> {
    let mut swept = ExtrasSweep {
        given_up: give_up_expired(inputs, now).await?,
        ..ExtrasSweep::default()
    };
    report_due(inputs, now, &mut swept).await?;
    converge_unsettled(inputs, now, &mut swept).await?;
    Ok(swept)
}

/// Give up every waiting extra reply whose duplicate window closed by `now`,
/// logged at ERROR, and return how many.
async fn give_up_expired(inputs: &OverageInputs<'_>, now: Timestamp) -> AppResult<usize> {
    let given_up = inputs
        .repos
        .reply_ledger
        .give_up_extra_replies(now - DUPLICATE_WINDOW)
        .await?;
    if !given_up.is_empty() {
        error!(
            given_up = given_up.len(),
            turns = ?given_up,
            "extra replies not reported inside their duplicate window; they are not billed"
        );
    }
    Ok(given_up.len())
}

/// Report the extra replies due by `now`, at most [`SWEEP_BATCH`], counting
/// on `swept` what each did.
///
/// One that fails is logged and the sweep goes on.
async fn report_due(
    inputs: &OverageInputs<'_>,
    now: Timestamp,
    swept: &mut ExtrasSweep,
) -> AppResult<()> {
    let due = inputs
        .repos
        .reply_ledger
        .due_extra_replies(now, SWEEP_BATCH)
        .await?;
    for turn_id in due {
        match send::send(inputs, turn_id, now).await {
            Ok(SendOutcome::Sent) => swept.sent += 1,
            Ok(SendOutcome::Retry { .. }) => swept.retried += 1,
            Ok(SendOutcome::Gone | SendOutcome::NotDue) => {}
            Err(e) => {
                warn!(turn_id = %turn_id, error = %e, "the sweep could not report an extra reply");
                swept.failed += 1;
            }
        }
    }
    Ok(())
}

/// Move every payer whose extra replies are opening, closing, or no longer
/// selling as their account calls for, one step, at most [`SWEEP_BATCH`].
///
/// One that fails is logged and the sweep goes on.
async fn converge_unsettled(
    inputs: &OverageInputs<'_>,
    now: Timestamp,
    swept: &mut ExtrasSweep,
) -> AppResult<()> {
    let unsettled = inputs
        .repos
        .reply_overage_settings
        .list_unsettled(SWEEP_BATCH, &sold_as(), now)
        .await?;
    for payer in unsettled {
        match converge::converge(inputs, payer, now).await {
            Ok(_) => swept.converged += 1,
            Err(e) => {
                warn!(user_id = %payer, error = %e, "the sweep could not move a payer's extra replies");
                swept.failed += 1;
            }
        }
    }
    Ok(())
}

/// What one reconcile found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Payers looked at.
    pub payers: usize,
    /// Extras subscriptions the provider held that no row named, closed.
    pub orphans_closed: usize,
    /// Customers whose reported and counted extra replies differ.
    pub mismatches: usize,
    /// Extra replies sold on coach seats the provider ended mid-period,
    /// which may not be invoiced.
    pub unbilled_seat_replies: i64,
    /// Payers that failed and are left for the next pass.
    pub failed: usize,
}

/// What reconciling one payer found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PayerReconciled {
    orphans_closed: usize,
    mismatch: bool,
    unbilled_seat_replies: i64,
}

/// One reconcile at `now`, over every payer of the provider.
///
/// # Errors
///
/// Returns the repository error when the payers or the reported counts
/// cannot be read; a payer that fails on its own is logged and the pass goes
/// on.
pub async fn reconcile(inputs: &OverageInputs<'_>, now: Timestamp) -> AppResult<ReconcileReport> {
    let payers = inputs
        .repos
        .reply_overage_settings
        .list_to_reconcile(inputs.provider.name())
        .await?;
    let day = compared_day(now);
    let reported: HashMap<Uuid, i64> = inputs
        .repos
        .reply_ledger
        .extras_sent_between(day.0, day.1)
        .await?
        .into_iter()
        .collect();
    let mut report = ReconcileReport {
        payers: payers.len(),
        ..ReconcileReport::default()
    };
    for payer in payers {
        let sent = reported.get(&payer).copied();
        match reconcile_payer(inputs, payer, sent, day, now).await {
            Ok(found) => {
                report.orphans_closed += found.orphans_closed;
                report.mismatches += usize::from(found.mismatch);
                report.unbilled_seat_replies += found.unbilled_seat_replies;
            }
            Err(e) => {
                warn!(user_id = %payer, error = %e, "the reconcile could not check a payer's extra replies");
                report.failed += 1;
            }
        }
    }
    info!(
        payers = report.payers,
        orphans_closed = report.orphans_closed,
        mismatches = report.mismatches,
        unbilled_seat_replies = report.unbilled_seat_replies,
        failed = report.failed,
        "extra replies reconciled"
    );
    Ok(report)
}

/// The day the reconcile compares: the one that ended [`COMPARED_DAY_ENDS`]
/// before `now`.
///
/// Both bounds are on the whole minute, as the provider reads its count, so
/// the replies reported are counted over the same range.
fn compared_day(now: Timestamp) -> (Timestamp, Timestamp) {
    let to = usage_minute(now - COMPARED_DAY_ENDS);
    (usage_minute(to - Elapsed::days(1)), to)
}

/// Reconcile `payer`, who had `sent` extra replies of the compared `day`
/// reported.
async fn reconcile_payer(
    inputs: &OverageInputs<'_>,
    payer: Uuid,
    sent: Option<i64>,
    day: (Timestamp, Timestamp),
    now: Timestamp,
) -> AppResult<PayerReconciled> {
    let mut found = PayerReconciled::default();
    let (row, plan) = {
        let _guard = inputs.repos.subscriptions.lock_billing(payer).await?;
        let state = converge_locked(inputs, payer, now).await?;
        let mut row = inputs.repos.reply_overage_settings.get(payer).await?;
        let plan = inputs
            .repos
            .subscriptions
            .get_subscription_by_user(payer)
            .await?;
        // An opening row's subscription may be the one its open is about to
        // adopt: never closed as an orphan.
        if state != ExtrasState::Opening {
            if let Some(customer) = customer_of(row.as_ref(), plan.as_ref()) {
                let live = inputs.provider.live_extras(&customer).await?;
                found.orphans_closed = close_orphans(inputs, payer, &live, row.as_ref()).await?;
                if let Some(named) = row.as_mut() {
                    refresh_named(inputs, named, &live, now).await?;
                }
                // Every extras subscription but the named one is closed by
                // now, so a meter refusal is asked again, whether this run
                // or an earlier one (or the provider) ended what billed it.
                if row.as_ref().is_some_and(refused_for_a_meter) {
                    row = reopen_after_orphans(inputs, payer, now).await?;
                }
            }
        }
        (row, plan)
    };
    if let Some(plan) = plan.as_ref() {
        found.unbilled_seat_replies = unbilled_seat_replies(inputs, plan, now).await?;
    }
    let selling = row
        .as_ref()
        .is_some_and(|row| matches!(row.state, ExtrasState::Live | ExtrasState::Closing));
    if sent.is_some() || selling {
        if let Some(customer) = customer_of(row.as_ref(), plan.as_ref()) {
            found.mismatch = compare(inputs, payer, &customer, sent.unwrap_or(0), day).await?;
        }
    }
    Ok(found)
}

/// The customer `row`'s payer is billed as at the provider: the row's, else
/// their plan's.
fn customer_of(row: Option<&ExtrasSettings>, plan: Option<&Subscription>) -> Option<String> {
    row.and_then(|row| row.provider_customer_id.clone())
        .or_else(|| plan.map(|plan| plan.provider_customer_id.clone()))
}

/// Close every extras subscription of `live` that `row` does not name.
///
/// `live` is what the payer's customer holds live at the provider. Returns
/// how many were closed. The caller holds the payer's billing lock.
async fn close_orphans(
    inputs: &OverageInputs<'_>,
    payer: Uuid,
    live: &[ExtrasSubscription],
    row: Option<&ExtrasSettings>,
) -> AppResult<usize> {
    let named = row.and_then(|row| row.provider_subscription_id.as_deref());
    let orphans = live
        .iter()
        .filter(|live| Some(live.provider_subscription_id.as_str()) != named);
    let mut closed = 0;
    for orphan in orphans {
        inputs
            .provider
            .close_extras(&orphan.provider_subscription_id)
            .await?;
        error!(
            user_id = %payer,
            provider_subscription_id = %orphan.provider_subscription_id,
            "an extras subscription no row named was billing the payer; closed"
        );
        closed += 1;
    }
    Ok(closed)
}

/// Store on `row` the provider's status and period of the subscription it names.
///
/// Read from `live`, so a webhook that was lost leaves no stale period or
/// hold behind. The caller holds the payer's billing lock.
async fn refresh_named(
    inputs: &OverageInputs<'_>,
    row: &mut ExtrasSettings,
    live: &[ExtrasSubscription],
    now: Timestamp,
) -> AppResult<()> {
    if row.carrier != Some(ExtrasCarrier::Extras) {
        return Ok(());
    }
    let Some(named) = row.provider_subscription_id.clone() else {
        return Ok(());
    };
    let Some(held) = live
        .iter()
        .find(|live| live.provider_subscription_id == named)
    else {
        return end_unlisted(inputs, row, &named, now).await;
    };
    let period_start = held.current_period_start.or(row.period_start);
    let period_end = held.current_period_end.or(row.period_end);
    if row.subscription_status.as_deref() == Some(held.status.as_str())
        && row.period_start == period_start
        && row.period_end == period_end
    {
        return Ok(());
    }
    info!(
        user_id = %row.user_id,
        provider_subscription_id = %named,
        status = %held.status,
        was = ?row.subscription_status,
        "the extras subscription's status or period differed from the provider's; stored"
    );
    row.subscription_status = Some(held.status.clone());
    row.period_start = period_start;
    row.period_end = period_end;
    row.last_event_at = Some(now);
    row.updated_at = now;
    inputs.repos.reply_overage_settings.save(row).await
}

/// The subscription a live row names is not live at the provider any more,
/// and its end was never applied to the row.
///
/// The row is ended as the provider's end event would end it, once it has
/// stood unchanged for [`UNLISTED_SETTLE`]: a younger row may name a
/// subscription the list was read too early to show, and the next run looks
/// again. Left alone, the row would sell replies nothing invoices.
async fn end_unlisted(
    inputs: &OverageInputs<'_>,
    row: &mut ExtrasSettings,
    named: &str,
    now: Timestamp,
) -> AppResult<()> {
    if row.state != ExtrasState::Live || row.updated_at + UNLISTED_SETTLE > now {
        warn!(
            user_id = %row.user_id,
            provider_subscription_id = named,
            "the extras subscription the row names is not live at the provider; its end event \
             decides"
        );
        return Ok(());
    }
    let dropped =
        store_provider_end(&ExtrasRepos::of_registry(inputs.repos), row, None, now).await?;
    error!(
        user_id = %row.user_id,
        provider_subscription_id = named,
        dropped,
        "the extras subscription a live row named had ended at the billing provider and its end \
         was never applied; the reconcile ended the row and cleared the opt-in"
    );
    Ok(())
}

/// Whether `row` was refused because another subscription bills the meter.
///
/// Once the customer holds no extras subscription but the one the row
/// names, that cause is gone.
fn refused_for_a_meter(row: &ExtrasSettings) -> bool {
    row.state == ExtrasState::Off && row.refused_for == Some(ExtrasRefusal::MeterInUse)
}

/// Clear a meter refusal once no other extras subscription is live, and
/// open again.
///
/// Done in the same lock hold, so a coach seat, which never asks again by
/// itself, does not stay off. Returns the row as it was left. The caller
/// holds the payer's billing lock.
async fn reopen_after_orphans(
    inputs: &OverageInputs<'_>,
    payer: Uuid,
    now: Timestamp,
) -> AppResult<Option<ExtrasSettings>> {
    let settings = inputs.repos.reply_overage_settings.as_ref();
    if let Some(mut refused) = settings.get(payer).await? {
        refused.refused_for = None;
        refused.last_error = None;
        refused.updated_at = now;
        settings.save(&refused).await?;
        let state = converge_locked(inputs, payer, now).await?;
        info!(user_id = %payer, state = %state, "the meter another subscription billed is free; extra replies asked again");
    }
    settings.get(payer).await
}

/// The extra replies sold on a coach seat the provider ended before its
/// period did, within the last day (a dunning, dashboard or admin cancel,
/// not the payer's own at the period's end): logged at ERROR, as such a
/// cancel may drop the seat's metered usage.
async fn unbilled_seat_replies(
    inputs: &OverageInputs<'_>,
    plan: &Subscription,
    now: Timestamp,
) -> AppResult<i64> {
    let (Some(start), Some(end), Some(ended_at)) = (
        plan.current_period_start,
        plan.current_period_end,
        seat_ended_at(plan),
    ) else {
        return Ok(0);
    };
    let ended_early = plan.plan_tier == UserTier::Professional
        && plan.status == SubscriptionStatus::Canceled
        && ended_at < end
        && ended_at >= now - Elapsed::days(1)
        && ended_at < now;
    if !ended_early {
        return Ok(0);
    }
    let sold = inputs
        .repos
        .reply_ledger
        .overage_replies(plan.user_id, start, ended_at)
        .await?;
    if sold > 0 {
        error!(
            user_id = %plan.user_id,
            provider_subscription_id = ?plan.provider_subscription_id,
            extra_replies = sold,
            period_start = %start,
            ended_at = %ended_at,
            "a coach seat ended before its period did; its extra replies may not be invoiced"
        );
    }
    Ok(sold)
}

/// When the provider ended the canceled `plan`, by its clock.
///
/// The time of the event that ended it, which the cancel stores as the row's
/// last event: Stripe documents `customer.subscription.deleted` as occurring
/// when the subscription ends (its `created` was not measured; the event
/// carries no `ended_at` the platform reads). An `updated` event the provider
/// sends after the end moves that time later. Its
/// `canceled_at` is no end time: on a plan set to end at its period's end it
/// is when that was asked, weeks before the end (measured on test clocks,
/// 2026-12-17), and whether a row still holds that flag depends on an update
/// event that may have been lost. A row with no event time ended at
/// `canceled_at` only when it was not set to end with its period.
fn seat_ended_at(plan: &Subscription) -> Option<Timestamp> {
    plan.last_event_at
        .or_else(|| plan.canceled_at.filter(|_| !plan.cancel_at_period_end))
}

/// Whether what the provider counted for `customer` over `day` differs from
/// the `sent` replies reported; a difference is logged at ERROR.
async fn compare(
    inputs: &OverageInputs<'_>,
    payer: Uuid,
    customer: &str,
    sent: i64,
    day: (Timestamp, Timestamp),
) -> AppResult<bool> {
    let counted = inputs
        .provider
        .extra_replies_counted(customer, day.0, day.1)
        .await?;
    let differs = u64::try_from(sent) != Ok(counted);
    if differs {
        error!(
            user_id = %payer,
            reported = sent,
            counted,
            from = %day.0,
            to = %day.1,
            "the extra replies the provider counted differ from the ones reported"
        );
    }
    Ok(differs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compared_day_is_on_the_minutes_the_provider_counts() {
        let now: Timestamp = "2027-01-20T08:00:42.250Z"
            .parse()
            .expect("bug in the test: a timestamp that does not parse");
        let (from, to) = compared_day(now);
        assert_eq!(
            (from, to),
            (
                "2027-01-18T08:00:00Z"
                    .parse()
                    .expect("bug in the test: a timestamp that does not parse"),
                "2027-01-19T08:00:00Z"
                    .parse()
                    .expect("bug in the test: a timestamp that does not parse"),
            ),
            "bug: the reconcile compares a range the provider does not count over"
        );
    }

    #[test]
    fn the_compared_day_is_a_whole_day_that_ended_a_day_ago() {
        let now: Timestamp = "2027-01-20T08:00:00Z"
            .parse()
            .expect("bug in the test: a timestamp that does not parse");
        let (from, to) = compared_day(now);
        assert_eq!(
            to,
            now - Elapsed::days(1),
            "bug: the reconcile compares replies still inside their retry window"
        );
        assert_eq!(
            to - from,
            Elapsed::days(1),
            "bug: the reconcile compares more or less than a day"
        );
        assert!(
            COMPARED_DAY_ENDS > DUPLICATE_WINDOW,
            "bug: a reply still being retried is compared as missing"
        );
    }
}
