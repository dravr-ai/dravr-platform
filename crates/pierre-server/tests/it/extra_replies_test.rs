// ABOUTME: A payer's extra replies moved by converge against a scripted provider: open, a lost answer, an undo, a close (carnet#1062)
// ABOUTME: The provider keeps what it opened per decision and each report per identifier, as Stripe does, and can lose an answer

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Every case here is a subscription that bills somebody: one opened twice,
//! one left open after an opt-out, or one closed before what it sold was
//! counted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_config::cohorts::BILLING_OPEN_KEY;
use pierre_core::billing::prices::PriceBook;
use pierre_core::billing::{
    BillingEvent, BillingProvider, CheckoutRequest, CheckoutResponse, EventEnvelope,
    ExtraAthletesRequest, ExtrasClosed, ExtrasOpened, ExtrasOpening, ExtrasRefusal,
    ExtrasSubscription, Invoice, LivePlan, PortalRequest, PortalResponse, ResumeResponse,
    SeatExtras, WebhookPayload,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, SubscriptionStatus, Tenant, TenantId, User, UserTier};
use pierre_database::repositories::{ExtrasCarrier, ExtrasSettings, ExtrasState};
use pierre_database::RepositoryRegistry;
use pierre_routes_billing::{dispatch_billing_event, EventOutcome};
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use pierre_services::reply_overage::{self, converge, ExtrasChoice, OverageInputs};
use pierre_test_support::db::create_test_db;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::helpers::notify_capture::{capture_notify, named, only, NotifyEvent};

/// The scripted provider's slug, stored on the settings row.
pub(crate) const PROVIDER: &str = "scripted";

/// Admin configuration with billing open and nothing else.
pub(crate) struct Open;

#[async_trait]
impl AdminConfigLookup for Open {
    async fn get_value(&self, key: &str, _: ConfigLookupScope<'_>) -> AppResult<Option<Value>> {
        Ok((key == BILLING_OPEN_KEY).then(|| json!(true)))
    }

    async fn get_override_value(
        &self,
        _: &str,
        _: ConfigLookupScope<'_>,
    ) -> AppResult<Option<Value>> {
        Ok(None)
    }
}

/// One extra reply a report reached the provider with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reported {
    /// The customer billed.
    pub(crate) customer: String,
    /// The meter event's identifier.
    pub(crate) turn_id: Uuid,
    /// The meter event's time.
    pub(crate) delivered_at: Timestamp,
}

/// A provider that opens one extras subscription per decision, as an
/// idempotency key replays its first answer, counts one reply per
/// identifier, as a meter does, and can lose the next answer of either or
/// refuse the next open.
#[derive(Default)]
pub(crate) struct ScriptedExtras {
    /// What each decision opened.
    pub(crate) opened: Mutex<HashMap<String, ExtrasSubscription>>,
    /// Every open asked, in order.
    pub(crate) asked: Mutex<Vec<ExtrasOpening>>,
    /// Every seat line asked.
    pub(crate) seats: Mutex<Vec<SeatExtras>>,
    /// Every subscription closed.
    pub(crate) closed: Mutex<Vec<String>>,
    /// Whether the next open opens and then loses its answer.
    pub(crate) lose_next_answer: AtomicBool,
    /// The refusal the next open or seat line answers with, as Stripe's
    /// `MeterAlreadyBilled` or `NoPaymentMethod` map to one.
    pub(crate) refuse_next: Mutex<Option<ExtrasRefusal>>,
    /// Extras subscriptions live at the provider that no open here created.
    pub(crate) planted: Mutex<Vec<ExtrasSubscription>>,
    /// Every report that reached the provider, repeats included.
    pub(crate) reports: Mutex<Vec<Reported>>,
    /// Whether the next report reaches the provider and then loses its
    /// answer.
    pub(crate) lose_next_report: AtomicBool,
    /// Whether the next close ends the subscription and then loses its
    /// answer.
    pub(crate) lose_next_close: AtomicBool,
    /// Whether the price list cannot be read, as when Stripe is down.
    pub(crate) prices_unreadable: AtomicBool,
    /// Subscriptions over at the provider already, with when they ended: a
    /// close of one says so, as Stripe returns one over as it stands.
    pub(crate) over: Mutex<HashMap<String, Timestamp>>,
}

impl ScriptedExtras {
    pub(crate) fn subscription(id: String, price_key: &str) -> ExtrasSubscription {
        let now = Timestamp::now();
        ExtrasSubscription {
            provider_subscription_id: id,
            status: "active".to_owned(),
            price_key: Some(price_key.to_owned()),
            current_period_start: Some(now - Elapsed::days(1)),
            current_period_end: Some(now + Elapsed::days(29)),
        }
    }

    pub(crate) fn opened(&self) -> usize {
        self.opened.lock().unwrap().len()
    }

    /// The extras subscriptions live at the provider: opened here and not
    /// closed, and planted.
    pub(crate) fn live(&self) -> Vec<ExtrasSubscription> {
        let closed = self.closed.lock().unwrap().clone();
        let mut live: Vec<ExtrasSubscription> = self
            .opened
            .lock()
            .unwrap()
            .values()
            .chain(self.planted.lock().unwrap().iter())
            .filter(|sub| !closed.contains(&sub.provider_subscription_id))
            .cloned()
            .collect();
        live.sort_by(|a, b| a.provider_subscription_id.cmp(&b.provider_subscription_id));
        live
    }

    /// The refusal scripted for this open, once.
    fn refused(&self) -> Option<ExtrasOpened> {
        self.refuse_next
            .lock()
            .unwrap()
            .take()
            .map(|cause| ExtrasOpened::Refused {
                reason: format!("refused by the script: {}", cause.as_str()),
                cause,
            })
    }

    /// The extra replies the meter counted: one per identifier.
    pub(crate) fn counted(&self) -> usize {
        self.reports
            .lock()
            .unwrap()
            .iter()
            .map(|report| report.turn_id)
            .collect::<HashSet<_>>()
            .len()
    }
}

#[async_trait]
impl BillingProvider for ScriptedExtras {
    fn name(&self) -> &'static str {
        PROVIDER
    }

    async fn prices(&self) -> AppResult<Arc<PriceBook>> {
        if self.prices_unreadable.load(Ordering::SeqCst) {
            return Err(AppError::internal("the price list could not be read"));
        }
        PriceBook::catalogue().map(Arc::new)
    }

    async fn live_plans(&self, _provider_customer_id: &str) -> AppResult<Vec<LivePlan>> {
        Err(AppError::internal("no plan is read in these tests"))
    }

    async fn resume(&self, _provider_subscription_id: &str) -> AppResult<ResumeResponse> {
        Err(AppError::internal("no plan resumes in these tests"))
    }

    async fn start_checkout(&self, _req: &CheckoutRequest) -> AppResult<CheckoutResponse> {
        Err(AppError::internal("no checkout is part of these tests"))
    }

    async fn open_portal(&self, _req: &PortalRequest) -> AppResult<PortalResponse> {
        Err(AppError::internal("no portal is part of these tests"))
    }

    async fn parse_webhook(&self, _payload: WebhookPayload<'_>) -> AppResult<EventEnvelope> {
        Err(AppError::internal(
            "webhooks are dispatched directly in these tests",
        ))
    }

    async fn list_invoices(&self, _provider_customer_id: &str) -> AppResult<Vec<Invoice>> {
        Err(AppError::internal("no invoice is part of these tests"))
    }

    async fn set_extra_athletes(&self, _req: &ExtraAthletesRequest) -> AppResult<()> {
        Err(AppError::internal("no athlete is billed in these tests"))
    }

    async fn open_extras(&self, req: &ExtrasOpening) -> AppResult<ExtrasOpened> {
        self.asked.lock().unwrap().push(req.clone());
        if let Some(refused) = self.refused() {
            return Ok(refused);
        }
        let opened = {
            let mut opened = self.opened.lock().unwrap();
            let next = opened.len();
            opened
                .entry(req.decision_id.clone())
                .or_insert_with(|| Self::subscription(format!("sub_extras_{next}"), &req.price_key))
                .clone()
        };
        if self.lose_next_answer.swap(false, Ordering::SeqCst) {
            return Err(AppError::internal("the answer was lost on the way back"));
        }
        Ok(ExtrasOpened::Open(opened))
    }

    async fn add_seat_extras(&self, req: &SeatExtras) -> AppResult<ExtrasOpened> {
        self.seats.lock().unwrap().push(req.clone());
        if let Some(refused) = self.refused() {
            return Ok(refused);
        }
        Ok(ExtrasOpened::Open(Self::subscription(
            req.provider_subscription_id.clone(),
            &req.price_key,
        )))
    }

    async fn close_extras(&self, provider_subscription_id: &str) -> AppResult<ExtrasClosed> {
        self.closed
            .lock()
            .unwrap()
            .push(provider_subscription_id.to_owned());
        if self.lose_next_close.swap(false, Ordering::SeqCst) {
            return Err(AppError::internal(
                "the close's answer was lost on the way back",
            ));
        }
        Ok(self
            .over
            .lock()
            .unwrap()
            .get(provider_subscription_id)
            .map_or(ExtrasClosed::EndedNow, |&ended_at| {
                ExtrasClosed::AlreadyOver { ended_at }
            }))
    }

    async fn live_extras(&self, _provider_customer_id: &str) -> AppResult<Vec<ExtrasSubscription>> {
        Ok(self.live())
    }

    async fn report_extra_reply(
        &self,
        provider_customer_id: &str,
        turn_id: Uuid,
        delivered_at: Timestamp,
    ) -> AppResult<()> {
        self.reports.lock().unwrap().push(Reported {
            customer: provider_customer_id.to_owned(),
            turn_id,
            delivered_at,
        });
        if self.lose_next_report.swap(false, Ordering::SeqCst) {
            return Err(AppError::internal(
                "the report's answer was lost on the way back",
            ));
        }
        Ok(())
    }

    async fn extra_replies_counted(
        &self,
        provider_customer_id: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<u64> {
        let turns: HashSet<Uuid> = self
            .reports
            .lock()
            .unwrap()
            .iter()
            .filter(|report| {
                report.customer == provider_customer_id
                    && report.delivered_at >= from
                    && report.delivered_at < to
            })
            .map(|report| report.turn_id)
            .collect();
        Ok(u64::try_from(turns.len()).unwrap())
    }
}

/// A payer with a plan of `tier` in `status`.
pub(crate) struct Payer {
    pub(crate) id: Uuid,
    pub(crate) tenant: TenantId,
    pub(crate) tier: UserTier,
}

impl Payer {
    pub(crate) fn customer(&self) -> String {
        format!("cus_{}", self.id.simple())
    }
}

pub(crate) async fn payer(
    repos: &RepositoryRegistry,
    tier: UserTier,
    status: SubscriptionStatus,
) -> Payer {
    let mut user = User::new(
        format!("extras-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        None,
    );
    user.tier = tier.clone();
    let id = repos.users.create(&user).await.unwrap();
    let tenant = Tenant::new(
        "Extras Tenant".to_owned(),
        format!("extras-{}", Uuid::new_v4()),
        None,
        tier.tenant_plan().as_str().to_owned(),
        id,
    );
    repos.tenants.create(&tenant).await.unwrap();
    let payer = Payer {
        id,
        tenant: tenant.id,
        tier,
    };
    plan(repos, &payer, status).await;
    payer
}

/// Write `payer`'s plan row as `status` at their tier.
pub(crate) async fn plan(repos: &RepositoryRegistry, payer: &Payer, status: SubscriptionStatus) {
    let now = Timestamp::now();
    repos
        .subscriptions
        .upsert_subscription(&Subscription {
            id: Uuid::new_v4(),
            tenant_id: payer.tenant,
            user_id: payer.id,
            provider: PROVIDER.to_owned(),
            provider_customer_id: payer.customer(),
            provider_subscription_id: Some(format!("sub_plan_{}", payer.id.simple())),
            status,
            plan_tier: payer.tier.clone(),
            current_period_start: Some(now - Elapsed::days(3)),
            current_period_end: Some(now + Elapsed::days(27)),
            cancel_at_period_end: false,
            canceled_at: None,
            trial_end: None,
            metadata: None,
            created_at: now,
            updated_at: now,
            last_event_at: Some(now),
        })
        .await
        .unwrap()
        .expect("test setup: the plan row is written");
}

/// Opt `payer` in, or out, with a cap of 50.
pub(crate) async fn choose(repos: &RepositoryRegistry, payer: &Payer, enabled: bool) {
    let now = Timestamp::now();
    let mut row = repos
        .reply_overage_settings
        .get(payer.id)
        .await
        .unwrap()
        .unwrap_or_else(|| ExtrasSettings::off(payer.id, now));
    row.enabled = enabled;
    row.monthly_cap_units = Some(50);
    row.updated_at = now;
    repos.reply_overage_settings.save(&row).await.unwrap();
}

pub(crate) async fn row(repos: &RepositoryRegistry, payer: &Payer) -> ExtrasSettings {
    repos
        .reply_overage_settings
        .get(payer.id)
        .await
        .unwrap()
        .expect("the payer's extras row exists")
}

pub(crate) async fn step(
    repos: &RepositoryRegistry,
    provider: &ScriptedExtras,
    payer: &Payer,
    now: Timestamp,
) -> ExtrasState {
    let inputs = OverageInputs {
        repos,
        provider,
        admin_config: Some(&Open),
    };
    converge(&inputs, payer.id, now).await.unwrap()
}

/// Past the wait after sales stop, so a close may go ahead.
pub(crate) fn settled() -> Timestamp {
    Timestamp::now() + Elapsed::minutes(6)
}

#[tokio::test]
async fn a_crash_while_opening_finds_the_subscription_it_opened() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;

    provider.lose_next_answer.store(true, Ordering::SeqCst);
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Opening,
        "bug: an open whose answer was lost is taken as settled"
    );
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Live,
        "bug: the next pass does not find what the lost open created"
    );
    let asked = provider.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "bug: the open was not asked again");
    assert_eq!(
        asked[0].decision_id, asked[1].decision_id,
        "bug: the retry of an unknown outcome uses a new decision and opens a second subscription"
    );
    assert_eq!(
        provider.opened(),
        1,
        "bug: the payer is billed on two subscriptions"
    );
    let live = row(repos, &plus).await;
    assert_eq!(
        live.provider_subscription_id.as_deref(),
        Some("sub_extras_0"),
        "bug: the row names another subscription than the one opened"
    );
    assert_eq!(
        live.price_key.as_deref(),
        Some("reply_overage_plus"),
        "bug: a Plus payer's extras opened at another price"
    );
}

#[tokio::test]
async fn an_opt_out_while_opening_cancels_what_stripe_created() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    provider.lose_next_answer.store(true, Ordering::SeqCst);
    step(repos, &provider, &plus, Timestamp::now()).await;

    choose(repos, &plus, false).await;
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Off,
        "bug: an opt-out while opening leaves the row opening"
    );
    assert_eq!(
        provider.closed.lock().unwrap().as_slice(),
        ["sub_extras_0".to_owned()],
        "bug: the subscription the lost open created keeps billing after the opt-out"
    );
    assert_eq!(
        row(repos, &plus).await.closed_subscription_id.as_deref(),
        Some("sub_extras_0"),
        "bug: the end of our own close will read as an end at the provider"
    );
}

#[tokio::test]
async fn closing_waits_for_the_last_report_to_settle_before_it_cancels() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    step(repos, &provider, &plus, Timestamp::now()).await;

    choose(repos, &plus, false).await;
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Closing,
        "bug: an opt-out does not stop sales"
    );
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Closing,
        "bug: the subscription closes before the provider counted the last report"
    );
    assert!(
        provider.closed.lock().unwrap().is_empty(),
        "bug: a close went out before the wait"
    );
    assert_eq!(
        step(repos, &provider, &plus, settled()).await,
        ExtrasState::Off,
        "bug: a settled close never happens"
    );
    assert_eq!(
        provider.closed.lock().unwrap().as_slice(),
        ["sub_extras_0".to_owned()],
        "bug: the opted-out subscription is not closed"
    );
}

#[tokio::test]
async fn plus_to_pro_bills_at_the_new_price_and_our_own_cancel_keeps_the_opt_in() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let mut payer = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &payer, true).await;
    step(repos, &provider, &payer, Timestamp::now()).await;

    payer.tier = UserTier::AthletePro;
    plan(repos, &payer, SubscriptionStatus::Active).await;
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePro)
        .await
        .unwrap();
    assert_eq!(
        step(repos, &provider, &payer, Timestamp::now()).await,
        ExtrasState::Closing,
        "bug: the Plus extras keep selling after the plan became Pro"
    );
    assert_eq!(
        step(repos, &provider, &payer, settled()).await,
        ExtrasState::Live,
        "bug: the Pro extras do not open once the Plus ones close"
    );
    let live = row(repos, &payer).await;
    assert_eq!(
        live.price_key.as_deref(),
        Some("reply_overage"),
        "bug: the Pro payer is billed at the Plus price"
    );
    assert_eq!(
        provider.closed.lock().unwrap().as_slice(),
        ["sub_extras_0".to_owned()],
        "bug: the Plus extras subscription is left billing beside the Pro one"
    );

    assert_eq!(
        plus_extras_ended(repos, &payer, Timestamp::now()).await,
        EventOutcome::Applied,
        "bug: the end of our own close is refused"
    );
    let after = row(repos, &payer).await;
    assert!(
        after.enabled,
        "bug: the end of our own close clears the opt-in"
    );
    assert_eq!(
        after.state,
        ExtrasState::Live,
        "bug: the end of the old subscription stops the new one"
    );
}

/// A Plus payer opted in whose plan became Pro, so their Plus extras are
/// closing and nothing has asked the provider to end them yet.
async fn plus_extras_closing(repos: &RepositoryRegistry, provider: &ScriptedExtras) -> Payer {
    let mut payer = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &payer, true).await;
    step(repos, provider, &payer, Timestamp::now()).await;
    payer.tier = UserTier::AthletePro;
    plan(repos, &payer, SubscriptionStatus::Active).await;
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePro)
        .await
        .unwrap();
    assert_eq!(
        step(repos, provider, &payer, Timestamp::now()).await,
        ExtrasState::Closing,
        "test setup: the Plus extras are closing"
    );
    payer
}

/// Deliver the end of `payer`'s Plus extras subscription, dated `occurred_at`.
async fn plus_extras_ended(
    repos: &RepositoryRegistry,
    payer: &Payer,
    occurred_at: Timestamp,
) -> EventOutcome {
    let ended = BillingEvent::ExtrasChanged {
        provider_subscription_id: "sub_extras_0".to_owned(),
        provider_customer_id: payer.customer(),
        user_id: payer.id.to_string(),
        status: "canceled".to_owned(),
        price_key: Some("reply_overage_plus".to_owned()),
        current_period_start: None,
        current_period_end: None,
    };
    dispatch_billing_event(
        &repos.auth_repos(),
        &repos.usage_repos(),
        PROVIDER,
        occurred_at,
        &ended,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_end_of_a_subscription_being_closed_is_our_own_close() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let payer = plus_extras_closing(repos, &provider).await;

    // Our close reached the provider and its answer was lost; its deletion
    // arrives before the row stored it.
    provider.lose_next_close.store(true, Ordering::SeqCst);
    let asked = settled();
    assert_eq!(
        step(repos, &provider, &payer, asked).await,
        ExtrasState::Closing,
        "test setup: a close whose answer was lost leaves the row closing"
    );
    assert!(
        row(repos, &payer).await.close_requested_at.is_some(),
        "bug: the row does not say it asked the provider to close"
    );
    assert_eq!(
        plus_extras_ended(repos, &payer, asked + Elapsed::seconds(1)).await,
        EventOutcome::Applied,
        "bug: the end of our own close is not applied, so nothing reopens"
    );
    let after = row(repos, &payer).await;
    assert!(
        after.enabled,
        "bug: the end of a subscription closed here clears the opt-in"
    );
    assert_eq!(
        (after.state, after.closed_subscription_id.as_deref()),
        (ExtrasState::Off, Some("sub_extras_0")),
        "bug: the end of our own close is not recorded as ours"
    );
    assert_eq!(
        step(repos, &provider, &payer, Timestamp::now()).await,
        ExtrasState::Live,
        "bug: the Pro extras do not open after the Plus ones ended"
    );
}

#[tokio::test]
async fn a_dunning_end_before_our_close_was_asked_clears_the_opt_in() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let payer = plus_extras_closing(repos, &provider).await;

    // The provider's dunning ends the Plus extras while the row waits for
    // its last report to settle, before it asks for any close.
    assert_eq!(
        plus_extras_ended(repos, &payer, Timestamp::now()).await,
        EventOutcome::Applied,
        "bug: the end of the extras subscription at the provider is refused"
    );
    let after = row(repos, &payer).await;
    assert_eq!(
        after.state,
        ExtrasState::Off,
        "bug: an extras subscription the provider ended still sells"
    );
    assert!(
        !after.enabled,
        "bug: an end the provider's dunning made reads as our own close, so the opt-in reopens it"
    );
    assert!(
        provider.closed.lock().unwrap().is_empty(),
        "test setup: nothing asked the provider to close"
    );
}

#[tokio::test]
async fn a_coach_seat_sells_extras_without_opt_in_once_active_and_not_on_trial() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Trialing).await;
    assert_eq!(
        step(repos, &provider, &coach, Timestamp::now()).await,
        ExtrasState::Off,
        "bug: a seat on trial sells extra replies"
    );
    assert!(
        provider.seats.lock().unwrap().is_empty(),
        "bug: a metered line is added to a seat on trial"
    );

    plan(repos, &coach, SubscriptionStatus::Active).await;
    assert_eq!(
        step(repos, &provider, &coach, Timestamp::now()).await,
        ExtrasState::Live,
        "bug: a paid seat needs an opt-in for its extra replies"
    );
    let live = row(repos, &coach).await;
    assert_eq!(
        live.carrier,
        Some(ExtrasCarrier::Seat),
        "bug: a seat's extra replies are billed off the seat"
    );
    assert!(
        !live.enabled,
        "bug: a seat's automatic extras wrote the Plus opt-in"
    );
}

#[tokio::test]
async fn a_coach_who_becomes_plus_buys_nothing_until_they_opt_in_with_a_cap() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let mut payer = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    step(repos, &provider, &payer, Timestamp::now()).await;

    payer.tier = UserTier::AthletePlus;
    plan(repos, &payer, SubscriptionStatus::Active).await;
    repos
        .users
        .set_tier(payer.id, UserTier::AthletePlus)
        .await
        .unwrap();
    step(repos, &provider, &payer, Timestamp::now()).await;
    assert_eq!(
        step(repos, &provider, &payer, settled()).await,
        ExtrasState::Off,
        "bug: a former coach is sold extra replies with no opt-in"
    );
    assert!(
        provider.asked.lock().unwrap().is_empty(),
        "bug: an extras subscription was opened for a payer who never opted in"
    );

    choose(repos, &payer, true).await;
    assert_eq!(
        step(repos, &provider, &payer, Timestamp::now()).await,
        ExtrasState::Live,
        "bug: an opt-in with a cap opens nothing"
    );
}

#[tokio::test]
async fn a_close_finding_the_subscription_ended_by_the_provider_clears_the_opt_in() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let payer = plus_extras_closing(repos, &provider).await;

    // The provider's dunning ends the Plus extras while the row waits for
    // its last report to settle; its webhook is not delivered yet.
    provider
        .over
        .lock()
        .unwrap()
        .insert("sub_extras_0".to_owned(), Timestamp::now());
    assert_eq!(
        step(repos, &provider, &payer, settled()).await,
        ExtrasState::Off,
        "bug: a close that finds the subscription ended by the provider reopens extras"
    );
    let after = row(repos, &payer).await;
    assert!(
        !after.enabled,
        "bug: the provider's end reads as our own close, so the opt-in reopens what its dunning ended"
    );
    assert_eq!(
        provider.opened(),
        1,
        "bug: the Pro extras opened after the provider ended the Plus ones"
    );
}

#[tokio::test]
async fn a_close_finding_our_own_lost_close_keeps_the_opt_in() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let payer = plus_extras_closing(repos, &provider).await;

    // Our close ended the subscription and its answer was lost; the next
    // pass asks again and finds it over since just after our ask.
    provider.lose_next_close.store(true, Ordering::SeqCst);
    let asked = settled();
    assert_eq!(
        step(repos, &provider, &payer, asked).await,
        ExtrasState::Closing,
        "test setup: a close whose answer was lost leaves the row closing"
    );
    provider
        .over
        .lock()
        .unwrap()
        .insert("sub_extras_0".to_owned(), asked + Elapsed::seconds(1));
    assert_eq!(
        step(repos, &provider, &payer, asked + Elapsed::minutes(1)).await,
        ExtrasState::Live,
        "bug: the Pro extras do not open after our own close of the Plus ones"
    );
    let after = row(repos, &payer).await;
    assert!(
        after.enabled,
        "bug: our own close, found over on its retry, clears the opt-in"
    );
    assert_eq!(
        after.closed_subscription_id.as_deref(),
        Some("sub_extras_0"),
        "bug: the end of our own close will read as an end at the provider"
    );
}

#[tokio::test]
async fn opting_in_again_after_a_lost_close_opens_anew_and_never_resumes_the_old_one() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Live,
        "test setup: the Plus extras open"
    );
    choose(repos, &plus, false).await;
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Closing,
        "test setup: opting out stops the sales and waits to close"
    );

    // The close reached the provider, which ended the subscription, and its
    // answer was lost; the payer then opts back in at the same price.
    provider.lose_next_close.store(true, Ordering::SeqCst);
    let asked = settled();
    assert_eq!(
        step(repos, &provider, &plus, asked).await,
        ExtrasState::Closing,
        "test setup: a close whose answer was lost leaves the row closing"
    );
    choose(repos, &plus, true).await;
    assert_eq!(
        step(repos, &provider, &plus, asked + Elapsed::minutes(1)).await,
        ExtrasState::Live,
        "bug: opting in again after a lost close leaves the extras off"
    );
    let after = row(repos, &plus).await;
    assert_ne!(
        after.provider_subscription_id.as_deref(),
        Some("sub_extras_0"),
        "bug: the extras went live again on a subscription the provider was asked to end"
    );
    assert_eq!(
        (after.enabled, after.closed_subscription_id.as_deref()),
        (true, Some("sub_extras_0")),
        "bug: the finished close is not recorded as ours, so its end event would clear the opt-in"
    );
}

/// The payer's choice through the service, as the route records it.
async fn choose_extras(
    repos: &RepositoryRegistry,
    provider: &ScriptedExtras,
    payer: &Payer,
    enabled: bool,
    monthly_cap: Option<i64>,
) {
    let inputs = OverageInputs {
        repos,
        provider,
        admin_config: Some(&Open),
    };
    reply_overage::choose(
        &inputs,
        payer.id,
        &ExtrasChoice {
            enabled,
            monthly_cap,
        },
        Timestamp::now(),
    )
    .await
    .unwrap();
}

/// Assert `event` names `payer`, on their plan's tenant and tier.
fn names_the_payer(event: &NotifyEvent, payer: &Payer) {
    assert_eq!(
        (
            event.field("user_id"),
            event.field("tenant_id"),
            event.field("plan_tier"),
        ),
        (
            payer.id.to_string().as_str(),
            payer.tenant.to_string().as_str(),
            payer.tier.as_str(),
        ),
        "bug: {} does not name the payer on their plan's tenant and tier",
        event.event
    );
}

#[tokio::test]
async fn turning_extras_on_and_off_announces_each_change_once_and_a_repeat_announces_nothing() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    let (events, _guard) = capture_notify();

    choose_extras(repos, &provider, &plus, true, Some(50)).await;
    choose_extras(repos, &provider, &plus, true, Some(50)).await;
    let on = only(&events, "extra_replies.turned_on");
    names_the_payer(&on, &plus);
    assert_eq!(
        (on.field("carrier"), on.field("cap")),
        ("extras", "50"),
        "bug: the opt-in does not say what it bills on and its cap"
    );

    choose_extras(repos, &provider, &plus, true, Some(80)).await;
    let changed = only(&events, "extra_replies.cap_changed");
    names_the_payer(&changed, &plus);
    assert_eq!(
        (changed.field("cap"), changed.field("previous_cap")),
        ("80", "50"),
        "bug: a new cap does not say what it replaced"
    );

    choose_extras(repos, &provider, &plus, false, Some(80)).await;
    choose_extras(repos, &provider, &plus, false, Some(80)).await;
    let off = only(&events, "extra_replies.turned_off");
    names_the_payer(&off, &plus);
    assert_eq!(
        named(&events, "extra_replies.turned_on").len(),
        1,
        "bug: a repeated choice announced a second opt-in"
    );
    assert_eq!(
        named(&events, "extra_replies.cap_changed").len(),
        1,
        "bug: an opt-out that keeps the cap announced a new cap"
    );
}

#[tokio::test]
async fn a_seat_cap_change_announces_cap_changed() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let coach = payer(repos, UserTier::Professional, SubscriptionStatus::Active).await;
    let (events, _guard) = capture_notify();

    choose_extras(repos, &provider, &coach, true, Some(20)).await;
    let changed = only(&events, "extra_replies.cap_changed");
    names_the_payer(&changed, &coach);
    assert_eq!(
        (
            changed.field("carrier"),
            changed.field("cap"),
            changed.field("previous_cap"),
        ),
        ("seat", "20", "none"),
        "bug: a seat's first cap does not read as a cap set where there was none"
    );
    assert!(
        named(&events, "extra_replies.turned_on").is_empty(),
        "bug: a seat's automatic extras announced an opt-in"
    );
}

#[tokio::test]
async fn an_open_announces_opened_on_the_payers_tenant() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    let (events, _guard) = capture_notify();

    // A lost answer opens nothing yet; the retry finds what it opened.
    provider.lose_next_answer.store(true, Ordering::SeqCst);
    step(repos, &provider, &plus, Timestamp::now()).await;
    assert!(
        named(&events, "extra_replies.opened").is_empty(),
        "bug: an open whose answer was lost is announced as open"
    );
    step(repos, &provider, &plus, Timestamp::now()).await;
    step(repos, &provider, &plus, Timestamp::now()).await;
    let opened = only(&events, "extra_replies.opened");
    names_the_payer(&opened, &plus);
    assert_eq!(
        (
            opened.field("carrier"),
            opened.field("adopted"),
            opened.field("price_key"),
        ),
        ("extras", "false", "reply_overage_plus"),
        "bug: our own open does not say what it bills on"
    );
}

#[tokio::test]
async fn a_provider_refusal_announces_its_cause_never_its_text() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    let (events, _guard) = capture_notify();

    *provider.refuse_next.lock().unwrap() = Some(ExtrasRefusal::NoPaymentMethod);
    assert_eq!(
        step(repos, &provider, &plus, Timestamp::now()).await,
        ExtrasState::Off,
        "test setup: a refused open leaves the row off"
    );
    step(repos, &provider, &plus, Timestamp::now()).await;
    let refused = only(&events, "extra_replies.refused");
    names_the_payer(&refused, &plus);
    assert_eq!(
        (
            refused.field("refused_by"),
            refused.field("cause"),
            refused.field("carrier"),
        ),
        ("provider", "no_payment_method", "extras"),
        "bug: the refusal does not name its cause"
    );
    assert!(
        refused
            .fields
            .values()
            .all(|value| !value.contains("refused by the script")),
        "bug: the provider's own text reaches the event: {:?}",
        refused.fields
    );
}

#[tokio::test]
async fn our_close_announces_closed_by_dravr() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let plus = payer(repos, UserTier::AthletePlus, SubscriptionStatus::Active).await;
    choose(repos, &plus, true).await;
    step(repos, &provider, &plus, Timestamp::now()).await;
    choose(repos, &plus, false).await;
    let (events, _guard) = capture_notify();

    step(repos, &provider, &plus, Timestamp::now()).await;
    assert!(
        named(&events, "extra_replies.closed").is_empty(),
        "bug: extra replies that stopped selling are announced closed before they close"
    );
    assert_eq!(
        step(repos, &provider, &plus, settled()).await,
        ExtrasState::Off,
        "test setup: the settled close happens"
    );
    let closed = only(&events, "extra_replies.closed");
    names_the_payer(&closed, &plus);
    assert_eq!(
        (closed.field("carrier"), closed.field("ended_by")),
        ("extras", "dravr"),
        "bug: our own close is not announced as ours"
    );
}

#[tokio::test]
async fn a_provider_end_found_by_our_close_announces_closed_by_the_provider() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let provider = ScriptedExtras::default();
    let payer = plus_extras_closing(repos, &provider).await;
    provider
        .over
        .lock()
        .unwrap()
        .insert("sub_extras_0".to_owned(), Timestamp::now());
    let (events, _guard) = capture_notify();

    step(repos, &provider, &payer, settled()).await;
    let closed = only(&events, "extra_replies.closed");
    names_the_payer(&closed, &payer);
    assert_eq!(
        (
            closed.field("carrier"),
            closed.field("ended_by"),
            closed.field("dropped"),
        ),
        ("extras", "provider", "0"),
        "bug: an end the provider made reads as our own close"
    );
}
