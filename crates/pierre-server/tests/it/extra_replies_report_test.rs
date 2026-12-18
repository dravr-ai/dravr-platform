// ABOUTME: Sold extra replies reported, swept and reconciled against a scripted provider, and plan changes that end extras (carnet#1062)
// ABOUTME: A lost answer, a crash after the provider accepted, an orphan, a seat ended early, a mismatch, each billed at most once

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Every case here is a reply billed twice, billed on a subscription that
//! should not exist, or billed and never noticed: a report whose answer was
//! lost, a sender that died after the provider took the report, an extras
//! subscription no row names, a coach seat the provider ended before its
//! period did, and a meter that counted something else than what was sent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::Ordering;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::billing::{
    BillingEvent, BillingProvider, ExtrasRefusal, SubscriptionEventPayload,
};
use pierre_core::models::{Subscription, SubscriptionStatus, UserTier};
use pierre_database::repositories::{
    ExtrasCarrier, ExtrasOffer, ExtrasState, ReplyCount, ReplyMetering,
};
use pierre_database::RepositoryRegistry;
use pierre_routes_billing::{dispatch_billing_event, EventOutcome};
use pierre_services::reply_overage::{
    converge, reconcile, send, sweep, OverageInputs, SendOutcome, REPORT_LEASE,
};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

use crate::extra_replies_test::{
    choose, payer, plan, row, settled, step, Open, Payer, ScriptedExtras, PROVIDER,
};
use crate::helpers::notify_capture::{capture_notify, only};
use crate::reply_allowance_test::{store, Person};

fn inputs<'a>(repos: &'a RepositoryRegistry, provider: &'a ScriptedExtras) -> OverageInputs<'a> {
    OverageInputs {
        repos,
        provider,
        admin_config: Some(&Open),
    }
}

/// A Plus payer whose extra replies are live on their own subscription.
pub(crate) async fn live_plus(repos: &RepositoryRegistry, provider: &ScriptedExtras) -> Payer {
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    assert_eq!(
        step(repos, provider, &plus, Timestamp::now()).await,
        ExtrasState::Live,
        "test setup: the payer's extra replies open"
    );
    plus
}

/// Sell one extra reply of `payer`'s, on what their live row bills it on,
/// and return its turn and when it is due.
async fn sell(repos: &RepositoryRegistry, payer: &Payer) -> (Uuid, Timestamp) {
    let live = row(repos, payer).await;
    let turn_id = Uuid::new_v4();
    let count = ReplyCount {
        turn_id,
        asker: payer.id,
        payer: payer.id,
        tier: payer.tier.clone(),
        period_start: Timestamp::now() - Elapsed::days(3),
        metering: ReplyMetering::UpTo(0),
        extras: Some(ExtrasOffer {
            price_key: live.price_key.clone().expect("a live row has a price"),
            carrier: live.carrier.expect("a live row has a carrier"),
            send_by: None,
        }),
    };
    let asker = Person {
        id: payer.id,
        tenant: payer.tenant,
    };
    store(repos, &asker, &count).await;
    let due = repos
        .reply_ledger
        .extra_reply_due_at(turn_id)
        .await
        .unwrap()
        .expect("bug: the reply past the allowance was not sold as an extra reply");
    // Whole seconds and one more: the stored instant loses precision on one
    // backend or the other.
    (turn_id, due.trunc_subsecs(0) + Elapsed::seconds(1))
}

async fn unsent(repos: &RepositoryRegistry, payer: &Payer) -> i64 {
    repos
        .reply_ledger
        .pending_extras(payer.id)
        .await
        .unwrap()
        .unsent
}

#[tokio::test]
async fn a_sold_reply_waits_for_its_hold_then_is_reported_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let (turn, due) = sell(repos, &plus).await;

    assert_eq!(
        send(&inputs(repos, &provider), turn, Timestamp::now())
            .await
            .unwrap(),
        SendOutcome::NotDue,
        "bug: a sold reply is reported before its void window passed"
    );
    assert_eq!(
        send(&inputs(repos, &provider), turn, due).await.unwrap(),
        SendOutcome::Sent,
        "bug: a due reply is not reported"
    );
    assert_eq!(
        send(&inputs(repos, &provider), turn, due).await.unwrap(),
        SendOutcome::Gone,
        "bug: a reported reply is reported again"
    );
    let reports = provider.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 1, "bug: one reply reached the meter twice");
    assert_eq!(
        reports[0].customer,
        plus.customer(),
        "bug: the reply is billed to another customer"
    );
    assert_eq!(
        unsent(repos, &plus).await,
        0,
        "bug: a sent reply still waits"
    );
}

#[tokio::test]
async fn a_retry_after_a_lost_response_reports_one_identifier() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let (turn, due) = sell(repos, &plus).await;

    provider.lose_next_report.store(true, Ordering::SeqCst);
    let SendOutcome::Retry { at, attempts } =
        send(&inputs(repos, &provider), turn, due).await.unwrap()
    else {
        panic!("bug: a report whose answer was lost is not tried again");
    };
    assert_eq!(attempts, 1, "bug: the first attempt is not counted as one");
    assert!(
        at > due,
        "bug: a failed report is tried again at once, with no wait"
    );
    assert_eq!(
        send(&inputs(repos, &provider), turn, due).await.unwrap(),
        SendOutcome::NotDue,
        "bug: a failed report is retried before its wait ended"
    );
    assert_eq!(
        send(&inputs(repos, &provider), turn, at).await.unwrap(),
        SendOutcome::Sent,
        "bug: the retry is not reported"
    );
    assert_eq!(
        repos
            .reply_ledger
            .pending_extras(plus.id)
            .await
            .unwrap()
            .newest_sent_at,
        Some(at),
        "bug: the retry is stored as sent at the reply's delivery or the provider's answer, not \
         when we reported it, so a pending close stops waiting before the provider counted it"
    );

    let reports = provider.reports.lock().unwrap().clone();
    assert_eq!(
        reports.len(),
        2,
        "bug: the retry never reached the provider"
    );
    assert!(
        reports
            .iter()
            .all(|report| report.turn_id == turn && report.delivered_at == reports[0].delivered_at),
        "bug: the retry carries another identifier or time, so the meter counts it twice: {reports:?}"
    );
    assert_eq!(
        provider.counted(),
        1,
        "bug: a lost answer bills the reply twice"
    );
}

#[tokio::test]
async fn a_crash_between_stripe_and_the_row_bills_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let (turn, due) = sell(repos, &plus).await;

    // A sender claims the row, the provider takes its report, and the sender
    // dies before it settles.
    let claim = repos
        .reply_ledger
        .claim_extra_reply(turn, due, due + REPORT_LEASE, due - Elapsed::hours(20))
        .await
        .unwrap()
        .expect("test setup: the due row is claimed");
    provider
        .report_extra_reply(&plus.customer(), turn, claim.delivered_at)
        .await
        .unwrap();

    assert_eq!(
        send(&inputs(repos, &provider), turn, due + Elapsed::minutes(1))
            .await
            .unwrap(),
        SendOutcome::NotDue,
        "bug: a row is taken from a sender whose lease has not lapsed"
    );
    let swept = sweep(
        &inputs(repos, &provider),
        due + REPORT_LEASE + Elapsed::seconds(1),
    )
    .await
    .unwrap();
    assert_eq!(
        swept.sent, 1,
        "bug: the sweep does not report a row whose sender died"
    );
    assert_eq!(
        provider.counted(),
        1,
        "bug: a crash after the provider took the report bills the reply twice"
    );
    assert_eq!(
        unsent(repos, &plus).await,
        0,
        "bug: the resent reply still waits"
    );
}

#[tokio::test]
async fn a_reply_is_never_reported_once_its_duplicate_window_closed() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let (turn, due) = sell(repos, &plus).await;
    provider.lose_next_report.store(true, Ordering::SeqCst);
    send(&inputs(repos, &provider), turn, due).await.unwrap();

    let swept = sweep(&inputs(repos, &provider), due + Elapsed::hours(21))
        .await
        .unwrap();
    assert_eq!(
        (swept.given_up, swept.sent),
        (1, 0),
        "bug: a reply first tried 21 hours ago is reported again, past the provider's duplicate window"
    );
    assert_eq!(
        provider.reports.lock().unwrap().len(),
        1,
        "bug: a reply past its duplicate window reached the provider again"
    );
}

#[tokio::test]
async fn an_orphaned_extras_subscription_is_cancelled_by_the_reconcile() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    provider
        .planted
        .lock()
        .unwrap()
        .push(ScriptedExtras::subscription(
            "sub_orphan".to_owned(),
            "reply_overage_plus",
        ));

    let report = reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        report.orphans_closed, 1,
        "bug: an extras subscription no row names keeps billing"
    );
    assert_eq!(
        provider.closed.lock().unwrap().as_slice(),
        ["sub_orphan".to_owned()],
        "bug: the reconcile closed the subscription the row bills on"
    );
    assert_eq!(
        row(repos, &plus).await.state,
        ExtrasState::Live,
        "bug: closing an orphan stopped the payer's own extra replies"
    );
}

#[tokio::test]
async fn a_seat_refused_for_a_meter_an_orphan_bills_opens_once_the_reconcile_closes_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    provider
        .planted
        .lock()
        .unwrap()
        .push(ScriptedExtras::subscription(
            "sub_orphan".to_owned(),
            "reply_overage_plus",
        ));
    // Stripe answers MeterAlreadyBilled: the orphan bills the meter.
    *provider.refuse_next.lock().unwrap() = Some(ExtrasRefusal::MeterInUse);
    assert_eq!(
        step(repos, &provider, &coach, Timestamp::now()).await,
        ExtrasState::Off,
        "bug: a seat line the provider refused reads as open"
    );
    assert_eq!(
        row(repos, &coach).await.refused_for,
        Some(ExtrasRefusal::MeterInUse),
        "bug: the refusal's cause is not stored, so nothing can clear it"
    );
    step(repos, &provider, &coach, Timestamp::now()).await;
    assert_eq!(
        provider.seats.lock().unwrap().len(),
        1,
        "bug: a refused seat line is asked again on every pass"
    );

    let report = reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        report.orphans_closed, 1,
        "bug: the subscription billing the meter is left open"
    );
    let after = row(repos, &coach).await;
    assert_eq!(
        (after.state, after.refused_for),
        (ExtrasState::Live, None),
        "bug: a coach seat, which never opts in again, stays off once its meter is free"
    );
    assert_eq!(
        provider.seats.lock().unwrap().len(),
        2,
        "bug: the seat line is not asked again once the orphan is closed"
    );
}

#[tokio::test]
async fn the_reconcile_ending_an_unlisted_row_announces_closed_by_the_provider() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let named = row(repos, &plus)
        .await
        .provider_subscription_id
        .expect("test setup: a live row names its subscription");
    provider.closed.lock().unwrap().push(named);
    let (events, _guard) = capture_notify();

    reconcile(
        &inputs(repos, &provider),
        Timestamp::now() + Elapsed::hours(1),
    )
    .await
    .unwrap();
    let closed = only(&events, "extra_replies.closed");
    assert_eq!(
        (
            closed.field("user_id"),
            closed.field("tenant_id"),
            closed.field("plan_tier"),
            closed.field("carrier"),
            closed.field("ended_by"),
            closed.field("dropped"),
        ),
        (
            plus.id.to_string().as_str(),
            plus.tenant.to_string().as_str(),
            "athlete_plus",
            "extras",
            "provider",
            "0",
        ),
        "bug: the reconcile's end of a row the provider ended unseen is not the provider's close"
    );
}

#[tokio::test]
async fn a_live_row_whose_subscription_ended_unseen_is_ended_by_the_reconcile() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let named = row(repos, &plus)
        .await
        .provider_subscription_id
        .expect("test setup: a live row names its subscription");
    // Stripe's dunning ends it and its end event is never applied.
    provider.closed.lock().unwrap().push(named);

    reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        row(repos, &plus).await.state,
        ExtrasState::Live,
        "bug: a row changed moments ago is ended though the list may predate its subscription"
    );

    reconcile(
        &inputs(repos, &provider),
        Timestamp::now() + Elapsed::hours(1),
    )
    .await
    .unwrap();
    let after = row(repos, &plus).await;
    assert_eq!(
        (after.state, after.enabled),
        (ExtrasState::Off, false),
        "bug: a row keeps selling extra replies on a subscription the provider ended"
    );
}

#[tokio::test]
async fn a_meter_refusal_reopens_once_the_orphan_ended_outside_the_reconcile() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    provider
        .planted
        .lock()
        .unwrap()
        .push(ScriptedExtras::subscription(
            "sub_orphan".to_owned(),
            "reply_overage_plus",
        ));
    *provider.refuse_next.lock().unwrap() = Some(ExtrasRefusal::MeterInUse);
    step(repos, &provider, &coach, Timestamp::now()).await;
    assert_eq!(
        row(repos, &coach).await.refused_for,
        Some(ExtrasRefusal::MeterInUse),
        "test setup: the seat line is refused for a meter the orphan bills"
    );

    // The orphan ends between two reconciles, by the provider or by hand:
    // no reconcile closes it.
    provider.planted.lock().unwrap().clear();
    let report = reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        report.orphans_closed, 0,
        "test setup: no orphan is left to close"
    );
    let after = row(repos, &coach).await;
    assert_eq!(
        (after.state, after.refused_for),
        (ExtrasState::Live, None),
        "bug: a seat refused for a meter stays off once nothing else bills it, unless this reconcile closed it"
    );
}

#[tokio::test]
async fn a_seat_with_no_row_is_opened_by_the_reconcile() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    // A seat paid before extra replies shipped: no reply has converged it,
    // so it has no row.
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    assert!(
        repos
            .reply_overage_settings
            .get(coach.id)
            .await
            .unwrap()
            .is_none(),
        "test setup: the seat has no extras row"
    );

    reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        repos
            .reply_overage_settings
            .get(coach.id)
            .await
            .unwrap()
            .map(|row| row.state),
        Some(ExtrasState::Live),
        "bug: a seat that existed at deploy is never reconciled, so its extra replies never sell"
    );
}

#[tokio::test]
async fn a_seat_converged_while_billing_was_closed_opens_on_the_reconcile() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    let closed = OverageInputs {
        repos,
        provider: &provider,
        admin_config: None,
    };
    assert_eq!(
        converge(&closed, coach.id, Timestamp::now()).await.unwrap(),
        ExtrasState::Off,
        "bug: extra replies open while billing is closed"
    );

    reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        row(repos, &coach).await.state,
        ExtrasState::Live,
        "bug: a seat billing was closed for is never found by the reconcile once it opens"
    );
}

#[tokio::test]
async fn the_reconcile_stores_the_status_and_period_a_lost_webhook_carried() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let start = Timestamp::now().trunc_subsecs(0) + Elapsed::days(29);
    let end = start + Elapsed::days(30);
    for held in provider.opened.lock().unwrap().values_mut() {
        held.status = "past_due".to_owned();
        held.current_period_start = Some(start);
        held.current_period_end = Some(end);
    }

    reconcile(&inputs(repos, &provider), Timestamp::now())
        .await
        .unwrap();
    let after = row(repos, &plus).await;
    assert_eq!(
        after.subscription_status.as_deref(),
        Some("past_due"),
        "bug: an unpaid extras invoice whose webhook was lost keeps selling"
    );
    assert_eq!(
        (after.period_start, after.period_end),
        (Some(start), Some(end)),
        "bug: the cap counts a billing period the provider has left"
    );
}

#[tokio::test]
async fn the_reconcile_reports_a_mismatch_and_sends_nothing() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let (turn, due) = sell(repos, &plus).await;
    send(&inputs(repos, &provider), turn, due).await.unwrap();

    // The compared day is the one that ended a day before the reconcile; a
    // day and a half later it holds this reply.
    let later = Timestamp::now() + Elapsed::hours(36);
    let report = reconcile(&inputs(repos, &provider), later).await.unwrap();
    assert_eq!(
        report.mismatches, 0,
        "bug: a reply the meter counted reads as missing"
    );

    provider.reports.lock().unwrap().clear();
    let report = reconcile(&inputs(repos, &provider), later).await.unwrap();
    assert_eq!(
        report.mismatches, 1,
        "bug: a reply the meter never counted goes unnoticed"
    );
    assert!(
        provider.reports.lock().unwrap().is_empty(),
        "bug: the reconcile reported a reply itself"
    );
}

#[tokio::test]
async fn a_seat_ended_by_stripe_reports_its_unbilled_units() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    assert_eq!(
        step(repos, &provider, &coach, Timestamp::now()).await,
        ExtrasState::Live,
        "test setup: the seat sells extra replies"
    );
    assert_eq!(
        row(repos, &coach).await.carrier,
        Some(ExtrasCarrier::Seat),
        "test setup: the seat bills them"
    );
    sell(repos, &coach).await;

    // The provider ends the seat a moment after the sale, before its period
    // does: whole seconds and two more, so the stored end is after the
    // stored delivery on either backend.
    let now = Timestamp::now().trunc_subsecs(0) + Elapsed::seconds(2);
    let mut ended = seat_plan(&coach, now);
    ended.status = SubscriptionStatus::Canceled;
    ended.canceled_at = Some(now);
    repos
        .subscriptions
        .upsert_subscription(&ended)
        .await
        .unwrap()
        .expect("test setup: the ended plan row is written");

    let report = reconcile(&inputs(repos, &provider), now + Elapsed::minutes(1))
        .await
        .unwrap();
    assert_eq!(
        report.unbilled_seat_replies, 1,
        "bug: a seat ended mid-period hides the extra replies it may not invoice"
    );
    assert!(
        provider.reports.lock().unwrap().is_empty(),
        "bug: the reconcile reported the seat's reply itself"
    );
}

#[tokio::test]
async fn a_seat_that_ended_with_its_period_has_no_unbilled_units() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    assert_eq!(
        step(repos, &provider, &coach, Timestamp::now()).await,
        ExtrasState::Live,
        "test setup: the seat sells extra replies"
    );
    sell(repos, &coach).await;

    // The coach set the seat to end with its period a minute after the sale,
    // and the update that said so was lost: the row never learnt the flag.
    // Stripe dates `canceled_at` when the end was set and sends the end's
    // event when the period ends. Whole seconds, so either backend stores
    // the same instants.
    let sold = Timestamp::now().trunc_subsecs(0) + Elapsed::seconds(1);
    let period_end = sold + Elapsed::hours(2);
    let mut ended = seat_plan(&coach, sold);
    ended.status = SubscriptionStatus::Canceled;
    ended.cancel_at_period_end = false;
    ended.canceled_at = Some(sold + Elapsed::minutes(1));
    ended.current_period_end = Some(period_end);
    ended.last_event_at = Some(period_end);
    repos
        .subscriptions
        .upsert_subscription(&ended)
        .await
        .unwrap()
        .expect("test setup: the ended plan row is written");

    let report = reconcile(&inputs(repos, &provider), period_end + Elapsed::hours(1))
        .await
        .unwrap();
    assert_eq!(
        report.unbilled_seat_replies, 0,
        "bug: a seat that ended with its period, which Stripe invoices, reads as ended \
         before it because the end was set earlier"
    );
}

#[tokio::test]
async fn a_unit_of_a_seat_dunning_ended_is_dropped_not_reported() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    assert_eq!(
        step(repos, &provider, &coach, Timestamp::now()).await,
        ExtrasState::Live,
        "test setup: the seat sells extra replies"
    );
    let (turn, due) = sell(repos, &coach).await;

    // Dunning ends the seat mid-period; the sweep reaches the unit before
    // the end's webhook has turned the row.
    let now = Timestamp::now().trunc_subsecs(0) + Elapsed::seconds(2);
    let mut ended = seat_plan(&coach, now);
    ended.status = SubscriptionStatus::Canceled;
    ended.canceled_at = Some(now);
    repos
        .subscriptions
        .upsert_subscription(&ended)
        .await
        .unwrap()
        .expect("test setup: the ended plan row is written");
    assert_eq!(
        row(repos, &coach).await.state,
        ExtrasState::Live,
        "test setup: nothing turned the row yet"
    );

    assert_eq!(
        send(&inputs(repos, &provider), turn, due.max(now))
            .await
            .unwrap(),
        SendOutcome::Gone,
        "bug: a unit of a seat that ended is reported or retried"
    );
    assert!(
        provider.reports.lock().unwrap().is_empty(),
        "bug: a unit was reported to a seat Stripe ended, where it is invoiced nowhere"
    );
    assert_eq!(
        unsent(repos, &coach).await,
        0,
        "bug: a unit nothing can bill still waits to be reported"
    );
}

/// `coach`'s seat as [`plan`] writes it, as at `now`.
fn seat_plan(coach: &Payer, now: Timestamp) -> Subscription {
    Subscription {
        id: Uuid::new_v4(),
        tenant_id: coach.tenant,
        user_id: coach.id,
        provider: PROVIDER.to_owned(),
        provider_customer_id: coach.customer(),
        provider_subscription_id: Some(format!("sub_plan_{}", coach.id.simple())),
        status: SubscriptionStatus::Active,
        plan_tier: coach.tier.clone(),
        current_period_start: Some(now - Elapsed::days(3)),
        current_period_end: Some(now + Elapsed::days(27)),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: None,
        created_at: now,
        updated_at: now,
        last_event_at: Some(now),
    }
}

#[tokio::test]
async fn opting_out_while_the_plan_is_past_due_ends_the_extras_subscription() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    plan(repos, &plus, SubscriptionStatus::PastDue).await;
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Live,
        "bug: a past due plan alone moves an opted-in payer's extra replies"
    );

    choose(repos, &plus, false).await;
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Closing,
        "bug: an opt-out is ignored while the plan is past due"
    );
    assert_eq!(
        step(repos, &provider, &plus, settled()).await,
        ExtrasState::Off,
        "bug: the opted-out extras never close while the plan is past due"
    );
    assert_eq!(
        provider.closed.lock().unwrap().as_slice(),
        ["sub_extras_0".to_owned()],
        "bug: the extras subscription keeps billing after the opt-out"
    );
}

#[tokio::test]
async fn an_unpaid_or_paused_plan_ends_the_extras_subscription() {
    for status in [SubscriptionStatus::Unpaid, SubscriptionStatus::Paused] {
        let db = create_test_db().await.unwrap();
        let repos = db.repositories();
        let provider = ScriptedExtras::default();
        let plus = live_plus(repos, &provider).await;
        plan(repos, &plus, status).await;

        assert_eq!(
            step(repos, &provider, &plus, Timestamp::now()).await,
            ExtrasState::Closing,
            "bug: a plan in {status:?} keeps selling extra replies"
        );
        assert_eq!(
            step(repos, &provider, &plus, settled()).await,
            ExtrasState::Off,
            "bug: a plan in {status:?} never closes its extra replies"
        );
        assert_eq!(
            provider.live(),
            Vec::new(),
            "bug: a plan in {status:?} leaves its extras subscription billing"
        );
        assert!(
            row(repos, &plus).await.enabled,
            "bug: a plan in {status:?} clears the opt-in, so a resumed plan buys none"
        );
    }
}

/// A plan's end clears the opt-in, so a later plan starts with extra replies
/// off; unpaid and paused keep it (carnet#1062, decided 2026-12-17).
#[tokio::test]
async fn a_plan_that_ended_closes_the_extras_and_clears_the_opt_in() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    plan(repos, &plus, SubscriptionStatus::Canceled).await;

    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Closing,
        "bug: an ended plan keeps selling extra replies"
    );
    assert!(
        !row(repos, &plus).await.enabled,
        "bug: an ended plan keeps the opt-in, so the next plan buys extra replies nobody chose"
    );
    assert_eq!(
        step(repos, &provider, &plus, settled()).await,
        ExtrasState::Off,
        "bug: an ended plan never closes its extra replies"
    );
    assert_eq!(
        provider.live(),
        Vec::new(),
        "bug: an ended plan leaves its extras subscription billing"
    );
}

#[tokio::test]
async fn monthly_to_yearly_at_the_same_tier_keeps_the_extras_subscription() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let monthly = repos
        .subscriptions
        .get_subscription_by_user(plus.id)
        .await
        .unwrap()
        .expect("test setup: the plan row exists");

    // The plan row keeps no interval: a change to yearly at the same tier
    // arrives as the same subscription and tier with a year-long period.
    let start = Timestamp::now().trunc_subsecs(0);
    let end = start + Elapsed::days(365);
    let yearly = BillingEvent::SubscriptionUpserted(Box::new(SubscriptionEventPayload {
        provider_customer_id: plus.customer(),
        provider_subscription_id: monthly.provider_subscription_id.clone(),
        tenant_id: plus.tenant.to_string(),
        user_id: plus.id.to_string(),
        billed_tier: Some(UserTier::AthletePlus),
        purchased_tier: Some(UserTier::AthletePlus),
        status: SubscriptionStatus::Active.as_str().to_owned(),
        current_period_start: Some(start),
        current_period_end: Some(end),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: None,
    }));
    let outcome = dispatch_billing_event(
        &repos.auth_repos(),
        &repos.usage_repos(),
        PROVIDER,
        Timestamp::now(),
        &yearly,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        EventOutcome::Applied,
        "test setup: the change to yearly is applied"
    );
    let changed = repos
        .subscriptions
        .get_subscription_by_user(plus.id)
        .await
        .unwrap()
        .expect("test setup: the plan row exists");
    assert_eq!(
        (
            changed.current_period_start,
            changed.current_period_end,
            changed.provider_subscription_id.as_deref()
        ),
        (
            Some(start),
            Some(end),
            monthly.provider_subscription_id.as_deref()
        ),
        "test setup: the plan row now bills yearly on the same subscription"
    );

    assert_eq!(
        step(repos, &provider, &plus, settled()).await,
        ExtrasState::Live,
        "bug: a change of interval stops the extra replies"
    );
    assert!(
        provider.closed.lock().unwrap().is_empty(),
        "bug: a change of interval closes the extras subscription"
    );
    assert_eq!(
        provider.opened(),
        1,
        "bug: a change of interval opens a second extras subscription"
    );
}

#[tokio::test]
async fn there_is_one_extras_price_after_every_plan_change() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let mut payer = live_plus(repos, &provider).await;

    for (tier, key) in [
        (UserTier::AthletePro, "reply_overage"),
        (UserTier::AthletePlus, "reply_overage_plus"),
        (UserTier::AthletePro, "reply_overage"),
    ] {
        payer.tier = tier.clone();
        plan(repos, &payer, SubscriptionStatus::Active).await;
        repos.users.set_tier(payer.id, tier.clone()).await.unwrap();
        step(repos, &provider, &payer, Timestamp::now()).await;
        assert_eq!(
            step(repos, &provider, &payer, settled()).await,
            ExtrasState::Live,
            "bug: the {tier:?} extras do not open after the plan change"
        );
        let live = provider.live();
        assert_eq!(
            live.len(),
            1,
            "bug: the payer is billed on {} extras subscriptions after becoming {tier:?}",
            live.len()
        );
        assert_eq!(
            live[0].price_key.as_deref(),
            Some(key),
            "bug: the {tier:?} payer's extras bill at another tier's price"
        );
    }
}

#[tokio::test]
async fn the_end_of_our_own_close_drops_what_was_not_reported() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = live_plus(repos, &provider).await;
    let (turn, _) = sell(repos, &plus).await;

    // The row asked the provider to close while a sold reply still waited:
    // the close ends the subscription that would have billed it.
    let asked = Timestamp::now().trunc_subsecs(0);
    let mut closing = row(repos, &plus).await;
    closing.state = ExtrasState::Closing;
    closing.closing_since = Some(asked);
    closing.close_requested_at = Some(asked);
    repos.reply_overage_settings.save(&closing).await.unwrap();
    let ended = BillingEvent::ExtrasChanged {
        provider_subscription_id: closing
            .provider_subscription_id
            .clone()
            .expect("a live row names its subscription"),
        provider_customer_id: plus.customer(),
        user_id: plus.id.to_string(),
        status: "canceled".to_owned(),
        price_key: Some("reply_overage_plus".to_owned()),
        current_period_start: None,
        current_period_end: None,
    };
    let outcome = dispatch_billing_event(
        &repos.auth_repos(),
        &repos.usage_repos(),
        PROVIDER,
        asked + Elapsed::seconds(1),
        &ended,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        EventOutcome::Applied,
        "bug: the end of our own close is not applied"
    );

    let after = row(repos, &plus).await;
    assert_eq!(
        (after.state, after.enabled),
        (ExtrasState::Off, true),
        "bug: the end of our own close is read as one at the provider"
    );
    assert_eq!(
        unsent(repos, &plus).await,
        0,
        "bug: a reply the ended subscription can no longer bill still waits to be reported"
    );
    assert_eq!(
        repos.reply_ledger.extra_reply_due_at(turn).await.unwrap(),
        None,
        "bug: a sweep would report a reply on a subscription that is gone"
    );
    assert!(
        provider.reports.lock().unwrap().is_empty(),
        "bug: a dropped reply reached the meter"
    );
}
