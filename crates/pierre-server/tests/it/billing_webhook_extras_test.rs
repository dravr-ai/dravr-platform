// ABOUTME: The billing webhook against a payer's extra replies: their own subscription's events never touch the plan (carnet#1062)
// ABOUTME: Drives dispatch_billing_event with synthetic events and reads the settings row, the plan row and the tier back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An extras subscription bills beside a plan and is never one: its events
//! move the settings row only, and a plan's event stops the sales it no
//! longer calls for in its own lock hold.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::billing::{BillingEvent, SubscriptionEventPayload};
use pierre_core::models::{SubscriptionStatus, TenantId, UserTier};
use pierre_database::backends::factory::Database;
use pierre_database::repositories::{ExtrasCarrier, ExtrasSettings, ExtrasState, UserTierOverride};
use pierre_database::RepositoryRegistry;
use pierre_routes_billing::{dispatch_billing_event, EventOutcome};
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

use crate::billing_webhook_dispatch_test::{
    seed_starter_user_and_tenant, upsert_payload, TEST_PROVIDER,
};
use crate::helpers::notify_capture::{capture_notify, named, only, NotifyEvent};

/// The extras subscription the payer's row names.
const EXTRAS_ID: &str = "sub_extras_live";

/// A Plus payer whose extra replies sell on their own subscription.
struct Payer {
    user_id: Uuid,
    tenant_id: TenantId,
    customer: String,
    plan_id: String,
}

impl Payer {
    fn plan(&self, tier: &str, status: &str) -> BillingEvent {
        BillingEvent::SubscriptionUpserted(Box::new(self.payload(tier, status)))
    }

    fn payload(&self, tier: &str, status: &str) -> SubscriptionEventPayload {
        upsert_payload(
            self.tenant_id,
            self.user_id,
            &self.customer,
            Some(&self.plan_id),
            tier,
            status,
        )
    }

    fn extras(&self, id: &str, status: &str) -> BillingEvent {
        BillingEvent::ExtrasChanged {
            provider_subscription_id: id.to_owned(),
            provider_customer_id: self.customer.clone(),
            user_id: self.user_id.to_string(),
            status: status.to_owned(),
            price_key: Some("reply_overage_plus".to_owned()),
            current_period_start: Some(Timestamp::now() - Elapsed::days(2)),
            current_period_end: Some(Timestamp::now() + Elapsed::days(28)),
        }
    }
}

async fn dispatch(repos: &RepositoryRegistry, event: &BillingEvent) -> EventOutcome {
    let auth = repos.auth_repos();
    let usage = repos.usage_repos();
    dispatch_billing_event(&auth, &usage, TEST_PROVIDER, Timestamp::now(), event)
        .await
        .unwrap()
}

/// A payer on an active Plus plan whose extras subscription is live.
async fn plus_payer(db: &Database) -> Payer {
    let repos = db.repositories();
    let (user_id, tenant_id) = seed_starter_user_and_tenant(db).await;
    let payer = Payer {
        user_id,
        tenant_id,
        customer: format!("cus_extras_{}", user_id.simple()),
        plan_id: format!("sub_plan_{}", user_id.simple()),
    };
    assert_eq!(
        dispatch(repos, &payer.plan("athlete_plus", "active")).await,
        EventOutcome::Applied,
        "test setup: the Plus plan is applied"
    );
    let now = Timestamp::now();
    let mut row = ExtrasSettings::off(user_id, now);
    row.enabled = true;
    row.monthly_cap_units = Some(50);
    row.state = ExtrasState::Live;
    row.carrier = Some(ExtrasCarrier::Extras);
    row.provider = Some(TEST_PROVIDER.to_owned());
    row.provider_customer_id = Some(payer.customer.clone());
    row.provider_subscription_id = Some(EXTRAS_ID.to_owned());
    row.subscription_status = Some("active".to_owned());
    row.price_key = Some("reply_overage_plus".to_owned());
    row.period_start = Some(now - Elapsed::days(2));
    row.period_end = Some(now + Elapsed::days(28));
    repos.reply_overage_settings.save(&row).await.unwrap();
    payer
}

async fn settings(repos: &RepositoryRegistry, payer: &Payer) -> ExtrasSettings {
    repos
        .reply_overage_settings
        .get(payer.user_id)
        .await
        .unwrap()
        .expect("the payer's extras row exists")
}

#[tokio::test]
async fn a_plan_update_does_not_clear_a_declined_extras_invoice() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    assert_eq!(
        dispatch(repos, &payer.extras(EXTRAS_ID, "past_due")).await,
        EventOutcome::Applied,
        "bug: a declined extras invoice is not applied"
    );
    assert_eq!(
        dispatch(repos, &payer.plan("athlete_plus", "active")).await,
        EventOutcome::Applied,
        "bug: a plan renewal is refused"
    );
    let row = settings(repos, &payer).await;
    assert_eq!(
        row.subscription_status.as_deref(),
        Some("past_due"),
        "bug: a paid plan clears the hold an unpaid extras invoice put on its sales"
    );
    assert_eq!(
        row.state,
        ExtrasState::Live,
        "bug: a same-tier plan renewal closes the extras subscription"
    );
}

#[tokio::test]
async fn an_extras_event_leaves_the_plan_row_and_the_tier_as_they_were() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    assert_eq!(
        dispatch(repos, &payer.extras(EXTRAS_ID, "canceled")).await,
        EventOutcome::Applied,
        "bug: the end of an extras subscription is not applied"
    );
    let plan = repos
        .subscriptions
        .get_subscription_by_user(payer.user_id)
        .await
        .unwrap()
        .expect("the plan row exists");
    assert_eq!(
        plan.status,
        SubscriptionStatus::Active,
        "bug: the end of an extras subscription ends the plan"
    );
    assert_eq!(
        plan.provider_subscription_id.as_deref(),
        Some(payer.plan_id.as_str()),
        "bug: an extras subscription took the plan's row"
    );
    let user = repos
        .users
        .get_global(payer.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        user.tier,
        UserTier::AthletePlus,
        "bug: an extras event moved the account's tier"
    );
    let row = settings(repos, &payer).await;
    assert_eq!(
        row.state,
        ExtrasState::Off,
        "bug: an extras subscription ended at the provider still sells"
    );
    assert!(
        !row.enabled,
        "bug: an extras subscription ended at the provider reopens by itself"
    );
}

#[tokio::test]
async fn a_failed_extras_payment_does_not_mark_the_plan_past_due() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let failed = BillingEvent::PaymentFailed {
        provider_subscription_id: EXTRAS_ID.to_owned(),
    };
    assert_eq!(
        dispatch(repos, &failed).await,
        EventOutcome::Applied,
        "bug: a failed extras payment is not applied"
    );
    let plan = repos
        .subscriptions
        .get_subscription_by_user(payer.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        plan.status,
        SubscriptionStatus::Active,
        "bug: an unpaid extras invoice marks the plan past due"
    );
    assert_eq!(
        settings(repos, &payer).await.subscription_status.as_deref(),
        Some("past_due"),
        "bug: an unpaid extras invoice leaves its sales open"
    );
}

#[tokio::test]
async fn an_event_for_a_replaced_extras_subscription_is_ignored() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let mut row = settings(repos, &payer).await;
    row.closed_subscription_id = Some("sub_extras_closed".to_owned());
    repos.reply_overage_settings.save(&row).await.unwrap();

    assert_eq!(
        dispatch(repos, &payer.extras("sub_extras_closed", "canceled")).await,
        EventOutcome::Applied,
        "bug: the end of a subscription closed here is not taken"
    );
    assert_eq!(
        dispatch(repos, &payer.extras("sub_extras_stranger", "active")).await,
        EventOutcome::Superseded,
        "bug: an event for a subscription no row names is applied"
    );
    let after = settings(repos, &payer).await;
    assert_eq!(
        after, row,
        "bug: the end of a closed subscription, or a stranger's event, changed the row"
    );
    assert!(
        after.enabled,
        "bug: the expected end of our own close clears the opt-in"
    );
}

#[tokio::test]
async fn a_tier_change_under_an_admin_override_still_stops_extras_sales() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let now = Timestamp::now();
    repos
        .user_tier_overrides
        .upsert(&UserTierOverride {
            user_id: payer.user_id,
            tier: UserTier::AthletePlus,
            note: Some("admin tier override via test".to_owned()),
            set_by: None,
            set_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    assert_eq!(
        dispatch(repos, &payer.plan("athlete_pro", "active")).await,
        EventOutcome::Applied,
        "bug: a plan change under an override is refused"
    );
    let row = settings(repos, &payer).await;
    assert_eq!(
        row.state,
        ExtrasState::Closing,
        "bug: extra replies keep selling at the Plus price after the plan became Pro"
    );
    assert!(
        row.closing_since.is_some(),
        "bug: a closing row does not say when sales stopped"
    );
}

#[tokio::test]
async fn an_open_whose_answer_was_lost_is_adopted_by_its_event() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let mut row = settings(repos, &payer).await;
    row.state = ExtrasState::Opening;
    row.provider_subscription_id = None;
    row.subscription_status = None;
    row.period_start = None;
    row.period_end = None;
    row.decision_id = Some("decision-lost".to_owned());
    repos.reply_overage_settings.save(&row).await.unwrap();

    assert_eq!(
        dispatch(repos, &payer.extras("sub_extras_found", "active")).await,
        EventOutcome::Applied,
        "bug: the event of a subscription our lost open created is not taken"
    );
    let adopted = settings(repos, &payer).await;
    assert_eq!(
        adopted.provider_subscription_id.as_deref(),
        Some("sub_extras_found"),
        "bug: the subscription a lost open created is never named, so it bills unseen"
    );
    assert_eq!(
        adopted.state,
        ExtrasState::Live,
        "bug: an adopted subscription the payer still wants does not sell"
    );
    assert!(
        adopted.period_end.is_some(),
        "bug: an adopted subscription's billing window is not stored, so no cap can count"
    );
}

#[tokio::test]
async fn an_end_dated_before_the_rows_last_event_still_ends_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    // The reconcile stamped the row with its own clock after the provider
    // ended the subscription, so the end event reads older than the row.
    let mut row = settings(repos, &payer).await;
    row.last_event_at = Some(Timestamp::now() + Elapsed::hours(1));
    repos.reply_overage_settings.save(&row).await.unwrap();

    assert_eq!(
        dispatch(repos, &payer.extras(EXTRAS_ID, "past_due")).await,
        EventOutcome::Superseded,
        "test setup: an older status change than the row's last event is superseded"
    );
    assert_eq!(
        dispatch(repos, &payer.extras(EXTRAS_ID, "canceled")).await,
        EventOutcome::Applied,
        "bug: an end older than the row's last event is taken as superseded"
    );
    let after = settings(repos, &payer).await;
    assert_eq!(
        (after.state, after.enabled),
        (ExtrasState::Off, false),
        "bug: a row keeps selling on a subscription the provider ended"
    );
}

/// Assert `event` names `payer` on their Plus plan's tenant.
fn names_the_plus_payer(event: &NotifyEvent, payer: &Payer) {
    assert_eq!(
        (
            event.field("user_id"),
            event.field("tenant_id"),
            event.field("plan_tier"),
            event.field("carrier"),
        ),
        (
            payer.user_id.to_string().as_str(),
            payer.tenant_id.to_string().as_str(),
            "athlete_plus",
            "extras",
        ),
        "bug: {} does not name the payer on their plan's tenant",
        event.event
    );
}

#[tokio::test]
async fn an_adopted_open_announces_opened_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let mut row = settings(repos, &payer).await;
    row.state = ExtrasState::Opening;
    row.provider_subscription_id = None;
    row.subscription_status = None;
    row.decision_id = Some("decision-lost".to_owned());
    repos.reply_overage_settings.save(&row).await.unwrap();
    let (events, _guard) = capture_notify();

    for _ in 0..2 {
        assert_eq!(
            dispatch(repos, &payer.extras("sub_extras_found", "active")).await,
            EventOutcome::Applied,
            "test setup: the found subscription's event is applied"
        );
    }
    let opened = only(&events, "extra_replies.opened");
    names_the_plus_payer(&opened, &payer);
    assert_eq!(
        opened.field("adopted"),
        "true",
        "bug: an adoption reads as our own open"
    );
}

#[tokio::test]
async fn a_provider_end_announces_closed_by_the_provider() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let (events, _guard) = capture_notify();

    for _ in 0..2 {
        dispatch(repos, &payer.extras(EXTRAS_ID, "canceled")).await;
    }
    let closed = only(&events, "extra_replies.closed");
    names_the_plus_payer(&closed, &payer);
    assert_eq!(
        (closed.field("ended_by"), closed.field("dropped")),
        ("provider", "0"),
        "bug: an end the provider made does not read as the provider's"
    );
}

#[tokio::test]
async fn a_closed_here_end_announces_closed_by_dravr_and_the_replay_nothing() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let payer = plus_payer(&db).await;
    let asked = Timestamp::now() - Elapsed::seconds(10);
    let mut row = settings(repos, &payer).await;
    row.state = ExtrasState::Closing;
    row.closing_since = Some(asked - Elapsed::minutes(6));
    row.close_requested_at = Some(asked);
    repos.reply_overage_settings.save(&row).await.unwrap();
    let (events, _guard) = capture_notify();

    for _ in 0..2 {
        assert_eq!(
            dispatch(repos, &payer.extras(EXTRAS_ID, "canceled")).await,
            EventOutcome::Applied,
            "test setup: the end of our own close is applied"
        );
    }
    let closed = only(&events, "extra_replies.closed");
    names_the_plus_payer(&closed, &payer);
    assert_eq!(
        (closed.field("ended_by"), closed.field("dropped")),
        ("dravr", "0"),
        "bug: the end of our own close does not read as ours"
    );
    assert!(
        settings(repos, &payer).await.enabled,
        "test setup: our own close keeps the opt-in"
    );
    assert!(
        named(&events, "extra_replies.opened").is_empty(),
        "bug: a close announced an open"
    );
}
