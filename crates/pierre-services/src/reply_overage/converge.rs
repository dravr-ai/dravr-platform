// ABOUTME: Moves a payer's extra replies towards what their plan, account and choice call for: open, adopt, close
// ABOUTME: A state machine run under the payer's billing lock; every provider answer is stored before the next step (carnet#1062)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One pass of the extra replies state machine.
//!
//! - **Off, wanted:** billing must be open. The row turns `opening` under a
//!   fresh decision before the provider is asked, so a lost answer is retried
//!   under the same decision and adopts what the first call opened.
//! - **Opening:** the open is asked again. When it is no longer wanted, it is
//!   still asked again, to learn whether the provider opened something, which
//!   is then closed: the row never turns `off` on an unknown outcome.
//! - **Live, no longer wanted as it sells:** `closing`, and every sold reply
//!   is due now.
//! - **Closing:** once nothing is waiting and the last report has settled, an
//!   extras subscription is closed at the provider, which invoices what it
//!   counted; a seat's line stays on the seat. Then what is wanted opens,
//!   unless the provider had ended the subscription before the close was
//!   asked: that clears the opt-in, as its webhook does.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::billing::{
    ExtrasClosed, ExtrasOpened, ExtrasOpening, ExtrasRefusal, ExtrasSubscription, SeatExtras,
};
use pierre_core::errors::AppResult;
use pierre_core::models::Subscription;
use pierre_database::repositories::{ExtrasCarrier, ExtrasSettings, ExtrasState};
use tracing::{error, info, warn};
use uuid::Uuid;

use super::notice::{self, EndedBy, Payer};
use super::send::REPORT_LEASE;
use super::webhook::{asked_to_close, store_provider_end};
use super::{
    on_an_ended_seat, read_facts, turn_off, ExtrasRepos, Facts, NotSold, OverageInputs, Wanted,
};
use crate::billing_switch;

/// How long after sales stop, and after the last report the provider
/// received, an extras subscription is left before it is closed: the
/// provider counts reports asynchronously.
const CLOSE_SETTLE: Elapsed = Elapsed::minutes(5);

/// Move `user_id`'s extra replies one pass towards what is wanted, and return
/// the state they reached.
///
/// Takes the payer's billing lock, so it never runs beside a webhook or
/// another pass for the same payer; the caller must not hold it.
///
/// # Errors
///
/// Returns the repository error of any read or write. A provider that cannot
/// be reached is not an error: its failure is stored on the row and the next
/// pass tries again.
pub async fn converge(
    inputs: &OverageInputs<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let _guard = inputs.repos.subscriptions.lock_billing(user_id).await?;
    converge_locked(inputs, user_id, now).await
}

/// [`converge`] for a caller that already holds the payer's billing lock.
pub(crate) async fn converge_locked(
    inputs: &OverageInputs<'_>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let repos = ExtrasRepos::of_registry(inputs.repos);
    let stored = repos.settings.get(user_id).await?;
    let first = stored.is_none();
    let mut row = stored.unwrap_or_else(|| ExtrasSettings::off(user_id, now));
    let facts = read_facts(&repos, user_id, now).await?;
    let wanted = super::wanted(&facts, &row);
    if first && matches!(wanted, Wanted::Sold { .. }) {
        // Only a seat is wanted with no row yet: a Plus or Pro row is written
        // by the payer's choice first. Stored before anything is asked, so the
        // reconcile, which finds a rowless seat only while it is active, keeps
        // finding it.
        repos.settings.save(&row).await?;
    }
    clear_opt_in_if_plan_over(&repos, &mut row, &facts, &wanted, now).await?;
    if wanted == Wanted::AsTheyAre {
        return Ok(row.state);
    }
    match row.state {
        ExtrasState::Off => open(inputs, &repos, row, &facts, &wanted, now).await,
        ExtrasState::Opening => settle_opening(inputs, &repos, row, &facts, &wanted, now).await,
        ExtrasState::Live => settle_live(&repos, &row, &wanted, now).await,
        ExtrasState::Closing => settle_closing(inputs, &repos, row, &facts, &wanted, now).await,
    }
}

/// Clear the opt-in when the plan has ended and is over, so a later plan
/// starts off.
///
/// An unpaid or paused plan keeps it, to reopen when the plan resumes.
async fn clear_opt_in_if_plan_over(
    repos: &ExtrasRepos<'_>,
    row: &mut ExtrasSettings,
    facts: &Facts,
    wanted: &Wanted,
    now: Timestamp,
) -> AppResult<()> {
    let plan_over = facts
        .plan
        .as_ref()
        .is_some_and(|plan| plan.status.is_over());
    let clears = *wanted == Wanted::NotSold(NotSold::PlanEnded) && row.enabled && plan_over;
    if !clears {
        return Ok(());
    }
    row.enabled = false;
    row.updated_at = now;
    repos.settings.save(row).await?;
    info!(user_id = %row.user_id, "the plan ended; the opt-in to extra replies is cleared");
    Ok(())
}

/// A `live` row: it keeps selling while wanted as it sells; otherwise it
/// turns `closing`, and every sold reply is due now.
async fn settle_live(
    repos: &ExtrasRepos<'_>,
    row: &ExtrasSettings,
    wanted: &Wanted,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    if wanted.sold_as(row) {
        return Ok(ExtrasState::Live);
    }
    repos
        .settings
        .begin_closing(row.user_id, now, now + REPORT_LEASE)
        .await?;
    info!(user_id = %row.user_id, wanted = ?wanted, "extra replies stop selling");
    Ok(ExtrasState::Closing)
}

/// A `closing` row: live again when wanted again as it sold, unless the
/// provider was already asked to end its subscription; otherwise the close
/// goes on.
///
/// Once a close was asked (`close_requested_at`), the subscription may have
/// ended though its answer was lost: going live on it would sell on a
/// subscription nothing invoices, and its end event would then read as the
/// provider's own and clear the opt-in. The close finishes instead, and what
/// is wanted opens anew.
async fn settle_closing(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    facts: &Facts,
    wanted: &Wanted,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    if !wanted.sold_as(&row) || row.close_requested_at.is_some() {
        return finish_closing(inputs, repos, row, facts, wanted, now).await;
    }
    row.state = ExtrasState::Live;
    row.closing_since = None;
    row.updated_at = now;
    repos.settings.save(&row).await?;
    info!(user_id = %row.user_id, "extra replies wanted again as they sold; live again");
    Ok(ExtrasState::Live)
}

/// Open what is wanted for an `off` row. Nothing opens while billing is
/// closed for the payer; one already open is left open when it closes.
async fn open(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    facts: &Facts,
    wanted: &Wanted,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let (Wanted::Sold { carrier, price_key }, Some(plan)) = (wanted, facts.plan.as_ref()) else {
        return Ok(ExtrasState::Off);
    };
    // A refusal is not asked again until something changes: the plan (a
    // newer row), the payer's choice or the reconcile (which clear it), or
    // the price.
    let refused_before = row.refused_for.is_some()
        && row.price_key.as_deref() == Some(price_key.as_str())
        && row.updated_at >= plan.updated_at;
    if refused_before
        || !billing_switch::billing_open(inputs.admin_config, Some(row.user_id)).await?
    {
        return Ok(ExtrasState::Off);
    }
    row.state = ExtrasState::Opening;
    row.carrier = Some(*carrier);
    row.price_key = Some(price_key.clone());
    row.provider = Some(inputs.provider.name().to_owned());
    row.provider_customer_id = Some(plan.provider_customer_id.clone());
    row.provider_subscription_id = None;
    row.subscription_status = None;
    row.period_start = None;
    row.period_end = None;
    row.decision_id = Some(new_decision());
    row.closing_since = None;
    row.close_requested_at = None;
    row.last_error = None;
    row.refused_for = None;
    row.updated_at = now;
    repos.settings.save(&row).await?;
    ask_to_open(inputs, repos, row, plan, now).await
}

/// A fresh idempotency key for one decision to open.
fn new_decision() -> String {
    Uuid::new_v4().to_string()
}

/// Ask the provider to open `row`'s extra replies beside `plan`, under the
/// row's decision, and store its answer.
async fn ask_to_open(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    plan: &Subscription,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let decision_id = decision_to_open(repos, &mut row, now).await?;
    let Some(plan_subscription_id) = plan.provider_subscription_id.clone() else {
        return store_answer(
            repos,
            row,
            plan,
            Ok(ExtrasOpened::Refused {
                reason: "the plan names no subscription at the provider".to_owned(),
                cause: ExtrasRefusal::Other,
            }),
            now,
        )
        .await;
    };
    let answer = ask_provider_to_open(inputs, &row, plan, plan_subscription_id, decision_id).await;
    store_answer(repos, row, plan, answer, now).await
}

/// The row's decision to open; a row with none gets a fresh one, stored
/// before the provider is asked.
async fn decision_to_open(
    repos: &ExtrasRepos<'_>,
    row: &mut ExtrasSettings,
    now: Timestamp,
) -> AppResult<String> {
    if let Some(decision) = row.decision_id.clone() {
        return Ok(decision);
    }
    let decision = new_decision();
    row.decision_id = Some(decision.clone());
    row.updated_at = now;
    repos.settings.save(row).await?;
    Ok(decision)
}

/// Ask the provider to open `row`'s extra replies on the carrier it names,
/// beside `plan`'s subscription `plan_subscription_id`.
async fn ask_provider_to_open(
    inputs: &OverageInputs<'_>,
    row: &ExtrasSettings,
    plan: &Subscription,
    plan_subscription_id: String,
    decision_id: String,
) -> AppResult<ExtrasOpened> {
    let (Some(carrier), Some(price_key)) = (row.carrier, row.price_key.clone()) else {
        return Ok(ExtrasOpened::Refused {
            reason: "an opening row names no carrier or price to bill its extra replies on"
                .to_owned(),
            cause: ExtrasRefusal::Other,
        });
    };
    match carrier {
        ExtrasCarrier::Extras => {
            inputs
                .provider
                .open_extras(&ExtrasOpening {
                    provider_customer_id: plan.provider_customer_id.clone(),
                    plan_subscription_id,
                    price_key,
                    tenant_id: plan.tenant_id.to_string(),
                    user_id: row.user_id.to_string(),
                    decision_id,
                })
                .await
        }
        ExtrasCarrier::Seat => {
            inputs
                .provider
                .add_seat_extras(&SeatExtras {
                    provider_customer_id: plan.provider_customer_id.clone(),
                    provider_subscription_id: plan_subscription_id,
                    price_key,
                    decision_id,
                })
                .await
        }
    }
}

/// Store what the provider answered to an open beside `plan`, then announce
/// an open or a refusal.
async fn store_answer(
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    plan: &Subscription,
    answer: AppResult<ExtrasOpened>,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let asked_on = row.carrier;
    row.updated_at = now;
    row.refused_for = None;
    match answer {
        Ok(ExtrasOpened::Open(opened)) => store_opened(&mut row, opened),
        Ok(ExtrasOpened::Refused { reason, cause }) => store_refusal(&mut row, reason, cause, now),
        Ok(ExtrasOpened::RetryNewDecision { reason }) => {
            warn!(
                user_id = %row.user_id,
                reason = %reason,
                "opening extra replies failed in a way that may pass; tried again under a new decision"
            );
            row.decision_id = None;
            row.last_error = Some(reason);
        }
        Err(e) => {
            warn!(
                user_id = %row.user_id,
                error = %e,
                "opening extra replies has an unknown outcome; tried again under the same decision"
            );
            row.last_error = Some(e.to_string());
        }
    }
    repos.settings.save(&row).await?;
    notice::open_answered(&row, plan, asked_on);
    Ok(row.state)
}

/// Set `row` live on the subscription the provider `opened`.
fn store_opened(row: &mut ExtrasSettings, opened: ExtrasSubscription) {
    row.state = ExtrasState::Live;
    row.close_requested_at = None;
    row.provider_subscription_id = Some(opened.provider_subscription_id);
    if row.carrier == Some(ExtrasCarrier::Extras) {
        row.subscription_status = Some(opened.status);
        row.period_start = opened.current_period_start;
        row.period_end = opened.current_period_end;
    }
    row.decision_id = None;
    row.last_error = None;
    info!(user_id = %row.user_id, carrier = ?row.carrier, "extra replies opened");
}

/// Turn `row` off on a refusal, keeping the price key it was for, `reason`
/// and `cause`, so it is not asked again until something changes.
fn store_refusal(row: &mut ExtrasSettings, reason: String, cause: ExtrasRefusal, now: Timestamp) {
    error!(
        user_id = %row.user_id,
        carrier = ?row.carrier,
        reason = %reason,
        cause = cause.as_str(),
        "the billing provider refused to open extra replies; none sell until the plan, \
         the choice or the configuration changes"
    );
    let refused_key = row.price_key.take();
    turn_off(row, now);
    // Kept on the off row with the error: the key the refusal was for.
    row.price_key = refused_key;
    row.last_error = Some(reason);
    row.refused_for = Some(cause);
}

/// An `opening` row: ask again when it is still wanted as it was asked;
/// otherwise learn what the first ask opened and close it, then open what is
/// wanted now.
async fn settle_opening(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    row: ExtrasSettings,
    facts: &Facts,
    wanted: &Wanted,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    if wanted.sold_as(&row) {
        if let Some(plan) = facts.plan.as_ref() {
            return ask_to_open(inputs, repos, row, plan, now).await;
        }
    }
    let user_id = row.user_id;
    let left = abandon_opening(inputs, repos, row, facts, now).await?;
    if left.state == ExtrasState::Off {
        return open(inputs, repos, left, facts, wanted, now).await;
    }
    info!(user_id = %user_id, state = %left.state, "an open no longer wanted is being undone");
    Ok(left.state)
}

/// Undo an open no longer wanted, and return the row as it was left.
///
/// An extras open asked under a decision may have opened a subscription
/// whose answer was lost: asking again under it returns that one, which is
/// then closed. A cleared decision opened nothing (its answer was an error),
/// and a seat's line stays on the seat. An unknown outcome keeps the row
/// `opening` for the next pass.
async fn abandon_opening(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    facts: &Facts,
    now: Timestamp,
) -> AppResult<ExtrasSettings> {
    match ask_again_to_open(inputs, &row, facts).await {
        Some(Ok(ExtrasOpened::Open(opened))) => {
            close_abandoned_open(inputs, repos, &mut row, opened, now).await?;
        }
        Some(Err(e)) => {
            warn!(user_id = %row.user_id, error = %e, "whether an open no longer wanted opened anything is unknown; asked again on the next pass");
            row.last_error = Some(e.to_string());
            row.updated_at = now;
        }
        Some(Ok(ExtrasOpened::Refused { .. } | ExtrasOpened::RetryNewDecision { .. })) | None => {
            turn_off(&mut row, now);
        }
    }
    repos.settings.save(&row).await?;
    Ok(row)
}

/// Ask the provider again, under `row`'s decision, what an extras open no
/// longer wanted opened; `None` when there is nothing to ask.
async fn ask_again_to_open(
    inputs: &OverageInputs<'_>,
    row: &ExtrasSettings,
    facts: &Facts,
) -> Option<AppResult<ExtrasOpened>> {
    let plan_subscription_id = facts
        .plan
        .as_ref()
        .and_then(|plan| plan.provider_subscription_id.clone());
    match (
        row.carrier,
        row.decision_id.clone(),
        plan_subscription_id,
        facts.plan.as_ref(),
        row.price_key.clone(),
    ) {
        (
            Some(ExtrasCarrier::Extras),
            Some(decision_id),
            Some(plan_subscription_id),
            Some(plan),
            Some(price_key),
        ) => Some(
            inputs
                .provider
                .open_extras(&ExtrasOpening {
                    provider_customer_id: row
                        .provider_customer_id
                        .clone()
                        .unwrap_or_else(|| plan.provider_customer_id.clone()),
                    plan_subscription_id,
                    price_key,
                    tenant_id: plan.tenant_id.to_string(),
                    user_id: row.user_id.to_string(),
                    decision_id,
                })
                .await,
        ),
        (Some(ExtrasCarrier::Extras), Some(_), _, _, _) => {
            warn!(
                user_id = %row.user_id,
                "an open no longer wanted cannot be asked again without its plan subscription \
                 and price; the reconcile closes what it may have opened"
            );
            None
        }
        _ => None,
    }
}

/// Close `opened`, which an open no longer wanted opened: `row` turns `off`,
/// or stays `closing` on it for the next pass when the close fails.
async fn close_abandoned_open(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    row: &mut ExtrasSettings,
    opened: ExtrasSubscription,
    now: Timestamp,
) -> AppResult<()> {
    let id = opened.provider_subscription_id;
    // Marked before the provider is asked, so its end reads as our
    // own close even when this pass dies before storing the answer.
    row.close_requested_at = row.close_requested_at.or(Some(now));
    repos.settings.save(row).await?;
    match inputs.provider.close_extras(&id).await {
        Ok(_) => {
            turn_off(row, now);
            row.closed_subscription_id = Some(id);
            row.last_error = None;
        }
        Err(e) => {
            warn!(user_id = %row.user_id, error = %e, "closing an open no longer wanted failed; tried again on the next pass");
            row.state = ExtrasState::Closing;
            row.provider_subscription_id = Some(id);
            row.subscription_status = Some(opened.status);
            row.period_start = opened.current_period_start;
            row.period_end = opened.current_period_end;
            row.decision_id = None;
            row.closing_since = Some(now);
            row.last_error = Some(e.to_string());
            row.updated_at = now;
        }
    }
    Ok(())
}

/// A `closing` row: once nothing sold is waiting and the last report has
/// settled, end what bills it and turn `off`, then open what is wanted. A
/// subscription the close finds ended by the provider before it was asked
/// turns the row `off` with the opt-in cleared, and nothing opens.
async fn finish_closing(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    mut row: ExtrasSettings,
    facts: &Facts,
    wanted: &Wanted,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let user_id = row.user_id;
    let carrier = row.carrier;
    if on_an_ended_seat(&row, facts.plan.as_ref()) {
        drop_unbillable_on_ended_seat(repos, user_id).await?;
    }
    if close_must_wait(repos, &row, now).await? {
        return Ok(ExtrasState::Closing);
    }
    if let (Some(ExtrasCarrier::Extras), Some(id)) =
        (row.carrier, row.provider_subscription_id.clone())
    {
        if let Some(stopped) = close_at_provider(inputs, repos, &mut row, &id, now).await? {
            return Ok(stopped);
        }
        row.closed_subscription_id = Some(id);
    }
    turn_off(&mut row, now);
    row.last_error = None;
    repos.settings.save(&row).await?;
    info!(user_id = %user_id, "extra replies closed");
    notice::closed(
        &Payer::of_plan(user_id, facts.plan.as_ref()),
        carrier,
        EndedBy::Dravr,
        None,
    );
    open(inputs, repos, row, facts, wanted, now).await
}

/// Drop the extra replies a coach seat that ended left unreported: nothing
/// bills them any more.
async fn drop_unbillable_on_ended_seat(repos: &ExtrasRepos<'_>, user_id: Uuid) -> AppResult<()> {
    let dropped = repos
        .reply_ledger
        .drop_unbillable(user_id, "the coach seat that bills them ended")
        .await?;
    if !dropped.is_empty() {
        error!(
            user_id = %user_id,
            dropped = dropped.len(),
            "a coach seat ended with extra replies not reported; they are not billed"
        );
    }
    Ok(())
}

/// Whether the close must wait: a sold reply is still unsent, or the last
/// report has not had [`CLOSE_SETTLE`] to settle since sales stopped.
async fn close_must_wait(
    repos: &ExtrasRepos<'_>,
    row: &ExtrasSettings,
    now: Timestamp,
) -> AppResult<bool> {
    let pending = repos.reply_ledger.pending_extras(row.user_id).await?;
    if pending.unsent > 0 {
        return Ok(true);
    }
    let since = row.closing_since.unwrap_or(row.updated_at);
    let quiet_from = pending.newest_sent_at.map_or(since, |sent| sent.max(since));
    Ok(now < quiet_from + CLOSE_SETTLE)
}

/// Close the extras subscription `id` at the provider.
///
/// Returns `None` once it is closed, or the state this pass stops in:
/// `closing` on a failure, `off` when the provider had ended it before the
/// close was asked.
async fn close_at_provider(
    inputs: &OverageInputs<'_>,
    repos: &ExtrasRepos<'_>,
    row: &mut ExtrasSettings,
    id: &str,
    now: Timestamp,
) -> AppResult<Option<ExtrasState>> {
    // Marked before the provider is asked, so its end reads as our own
    // close even when this pass dies before storing the answer. A retry
    // keeps the first ask's time: the end may date from it.
    row.close_requested_at = row.close_requested_at.or(Some(now));
    row.updated_at = now;
    repos.settings.save(row).await?;
    match inputs.provider.close_extras(id).await {
        Err(e) => {
            warn!(user_id = %row.user_id, error = %e, "closing extra replies failed; tried again on the next pass");
            row.last_error = Some(e.to_string());
            row.updated_at = now;
            repos.settings.save(row).await?;
            Ok(Some(ExtrasState::Closing))
        }
        Ok(ExtrasClosed::AlreadyOver { ended_at })
            if !asked_to_close(row.close_requested_at, ended_at) =>
        {
            let stopped = ended_before_our_close(repos, row, id, ended_at, now).await?;
            Ok(Some(stopped))
        }
        Ok(ExtrasClosed::AlreadyOver { .. } | ExtrasClosed::EndedNow) => Ok(None),
    }
}

/// A close found `id` over already, ended at `ended_at`, before the row
/// asked for it: the provider ended it (its dunning, an admin), and its
/// webhook has not been applied yet.
///
/// It is treated as that webhook treats it: nothing sells, the opt-in is
/// cleared so nothing reopens by itself, and what was not reported is
/// dropped, since nothing bills it any more.
async fn ended_before_our_close(
    repos: &ExtrasRepos<'_>,
    row: &mut ExtrasSettings,
    id: &str,
    ended_at: Timestamp,
    now: Timestamp,
) -> AppResult<ExtrasState> {
    let dropped = store_provider_end(repos, row, None, now).await?;
    warn!(
        user_id = %row.user_id,
        provider_subscription_id = id,
        ended_at = %ended_at,
        dropped,
        "closing extra replies found the subscription ended at the billing provider before \
         the close was asked; the opt-in is cleared"
    );
    Ok(ExtrasState::Off)
}
