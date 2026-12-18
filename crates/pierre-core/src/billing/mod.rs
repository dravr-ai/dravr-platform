// ABOUTME: Provider-agnostic billing trait + value types — Stripe / RevenueCat / etc. live in dravr-xxx repos
// ABOUTME: pierre-server consumes Arc<dyn BillingProvider>; the in-tree DummyProvider drives tests
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Billing
//!
//! Provider-agnostic billing layer. The platform binary takes a single
//! [`BillingProvider`] implementation (one per `/webhooks/{provider}` slug)
//! and routes checkout / portal / webhook / invoice traffic through it.
//!
//! Concrete providers (Stripe, RevenueCat, Paddle, …) live in their own
//! `dravr-*` repositories and depend on this crate; `pierre-platform`
//! itself stays vendor-free aside from the in-tree
//! [`dummy::DummyProvider`] used in tests and local development.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::billing::prices::{BillingInterval, PriceBook};
use crate::errors::{AppError, AppResult};
use crate::models::{PercentDiscount, UserTier};

pub mod dummy;
/// What is sold, at which price, under which lookup key.
pub mod prices;
#[cfg(feature = "billing-stripe")]
pub mod stripe;
#[cfg(feature = "billing-stripe")]
mod stripe_prices;

/// Inputs for [`BillingProvider::start_checkout`].
///
/// Assembled by the `/api/billing/checkout` route from the authenticated
/// caller (`user_id`, `tenant_id`, email, language, offer) and the wire body
/// (plan, interval, currency, redirect URLs) — it is never deserialized from
/// a request, so a client cannot name the identity a checkout is for or pick
/// its own offer. Every field is provider-agnostic and the impl is
/// responsible for translating to its own checkout-session creation API.
#[derive(Debug, Clone, Serialize)]
pub struct CheckoutRequest {
    /// Plan the user is buying. The provider maps it, with `interval`, to
    /// its own price.
    pub tier: UserTier,
    /// How often the plan bills.
    pub interval: BillingInterval,
    /// Currency to bill in, as the [`PriceBook`] spells it.
    pub currency: String,
    /// Tenant the subscription will attach to — the caller's active tenant.
    pub tenant_id: String,
    /// User initiating the upgrade (entitled to portal access on success)
    /// — the authenticated caller.
    pub user_id: String,
    /// Where the provider redirects on a successful checkout.
    pub success_url: String,
    /// Where the provider redirects when the user cancels checkout.
    pub cancel_url: String,
    /// The provider customer this user already has, read from their own
    /// `subscriptions` row for this provider. Passing it keeps one provider
    /// customer per user instead of a new one on every checkout.
    pub provider_customer_id: Option<String>,
    /// The subscription the user had before and no longer pays for, so a new
    /// purchase is never taken for a repeat of the one that bought it.
    pub ended_subscription_id: Option<String>,
    /// The account's email, for a buyer the provider has no customer for yet.
    pub customer_email: Option<String>,
    /// Language of the hosted pages (`en`, `fr`, …).
    pub locale: String,
    /// Days the plan runs before its first invoice. Such a trial asks for no
    /// card, and the provider pauses the subscription when it ends without
    /// one ([`BillingProvider::resume`] starts it again).
    pub trial_days: Option<u32>,
    /// The offer the checkout applies on the buyer's behalf, decided by the
    /// platform from the buyer's own account, never typed by them.
    pub promotion: Option<CheckoutPromotion>,
}

/// An offer a checkout applies without the buyer typing a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutPromotion {
    /// The founding offer for alpha testers (carnet#2026), at the discount an
    /// admin set.
    FoundingAthlete(PercentDiscount),
    /// The founding price of the coach's plan, for the first coaches. The
    /// provider holds its amount and its end.
    FoundingCoach,
}

impl CheckoutPromotion {
    /// The name the offer goes by in logs and provider-neutral URLs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FoundingAthlete(_) => "founding_athlete",
            Self::FoundingCoach => "foundingcoach",
        }
    }
}

/// Output of [`BillingProvider::start_checkout`].
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CheckoutResponse {
    /// Hosted-checkout URL the client opens to complete payment.
    pub checkout_url: String,
}

/// Inputs for [`BillingProvider::open_portal`].
///
/// Assembled by the `/api/billing/portal` route: the customer id is read
/// from the caller's own `subscriptions` row, so a request body cannot
/// open another customer's portal.
#[derive(Debug, Clone, Serialize)]
pub struct PortalRequest {
    /// Provider-side customer identifier persisted on the
    /// `subscriptions.provider_customer_id` column.
    pub provider_customer_id: String,
    /// Where the provider redirects when the user closes the portal.
    pub return_url: String,
}

/// Output of [`BillingProvider::open_portal`].
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PortalResponse {
    /// Hosted-portal URL the client opens to manage their subscription.
    pub portal_url: String,
}

/// A subscription that can still bill its customer for a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePlan {
    /// Provider-side subscription identifier.
    pub provider_subscription_id: String,
    /// Its lifecycle status, as the provider spells it.
    pub status: String,
}

/// Output of [`BillingProvider::resume`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ResumeResponse {
    /// The subscription's status now. `paused` still when the customer has
    /// nothing on file to charge, `past_due` (rarely `paused`) when the charge
    /// was refused: both are fixed in the portal. The tier comes back with the
    /// provider's webhook, never with this answer.
    pub status: String,
}

/// Inputs for [`BillingProvider::set_extra_athletes`].
///
/// Assembled by the platform from the group owner's own `subscriptions` row
/// and the count of groups they hold, never from a request body.
#[derive(Debug, Clone, Serialize)]
pub struct ExtraAthletesRequest {
    /// Provider-side customer the subscription belongs to
    /// (`subscriptions.provider_customer_id`).
    pub provider_customer_id: String,
    /// Provider-side subscription the per-athlete charge is added to
    /// (`subscriptions.provider_subscription_id`).
    pub provider_subscription_id: String,
    /// Athletes billed above the plan's included allowance. An absolute
    /// count, never a delta: a repeated or late call converges on the same
    /// charge, and `0` removes the charge.
    pub quantity: u64,
}

/// Inputs for [`BillingProvider::open_extras`]: extra replies on a
/// subscription of their own, beside the payer's plan.
///
/// Assembled by the platform from the payer's settings and plan rows, never
/// from a request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasOpening {
    /// Provider-side customer the plan bills.
    pub provider_customer_id: String,
    /// The plan subscription the extras sit beside: they bill in its currency
    /// and on its payment method.
    pub plan_subscription_id: String,
    /// The catalogue lookup key of the extra reply price.
    pub price_key: String,
    /// Tenant the payer's plan was sold in.
    pub tenant_id: String,
    /// The payer.
    pub user_id: String,
    /// The decision to open, which the provider's idempotency key stands
    /// for: a retry after an unknown outcome reuses it.
    pub decision_id: String,
}

/// Inputs for [`BillingProvider::add_seat_extras`]: extra replies as a line
/// of the coach's seat subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatExtras {
    /// Provider-side customer the seat bills.
    pub provider_customer_id: String,
    /// The seat subscription the line is added to.
    pub provider_subscription_id: String,
    /// The catalogue lookup key of the extra reply price.
    pub price_key: String,
    /// The decision to add, which the provider's idempotency key stands for.
    pub decision_id: String,
}

/// A subscription that bills extra replies, as the provider holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtrasSubscription {
    /// Provider-side subscription identifier.
    pub provider_subscription_id: String,
    /// Its lifecycle status, as the provider spells it.
    pub status: String,
    /// The catalogue lookup key of the extra reply price it bills, when the
    /// catalogue knows it.
    pub price_key: Option<String>,
    /// Start of the period its usage is invoiced over.
    pub current_period_start: Option<Timestamp>,
    /// End of that period.
    pub current_period_end: Option<Timestamp>,
}

/// The seconds of the step a provider counts metered usage on.
const USAGE_STEP_SECS: i64 = 60;

/// `at` taken down to the whole minute metered usage is counted on.
///
/// A usage range is read on whole minutes, so a count compared with one
/// floors both bounds with this.
#[must_use]
pub fn usage_minute(at: Timestamp) -> Timestamp {
    let whole = at.trunc_subsecs(0);
    whole - Elapsed::seconds(whole.epoch_seconds().rem_euclid(USAGE_STEP_SECS))
}

/// Why a provider refused to open extra replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtrasRefusal {
    /// The customer has no payment method to bill them on.
    NoPaymentMethod,
    /// Another live subscription of the customer already bills the meter,
    /// as one whose opening answer was lost does until the reconcile closes
    /// it.
    MeterInUse,
    /// A configuration fault or another rule the provider will not waive.
    Other,
}

impl ExtrasRefusal {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoPaymentMethod => "no_payment_method",
            Self::MeterInUse => "meter_in_use",
            Self::Other => "other",
        }
    }

    /// The refusal a stored value names.
    ///
    /// # Errors
    /// Returns an internal error for a value the application does not know.
    pub fn parse(stored: &str) -> AppResult<Self> {
        match stored {
            "no_payment_method" => Ok(Self::NoPaymentMethod),
            "meter_in_use" => Ok(Self::MeterInUse),
            "other" => Ok(Self::Other),
            other => Err(AppError::internal(format!(
                "unknown extra replies refusal '{other}'"
            ))),
        }
    }
}

/// What [`BillingProvider::open_extras`] and
/// [`BillingProvider::add_seat_extras`] answered.
///
/// An `Err` from either is an unknown outcome: retry under the same
/// decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtrasOpened {
    /// The extras bill now, on this subscription.
    Open(ExtrasSubscription),
    /// Permanent: a configuration fault or a rule the provider will not
    /// waive. Not retried until something changes (a new plan, a new opt-in,
    /// an admin, or the reconcile clearing its cause).
    Refused {
        /// What the provider said.
        reason: String,
        /// Why, as far as the provider's answer says.
        cause: ExtrasRefusal,
    },
    /// The provider answered with an error that may pass. Retry under a new
    /// decision: the provider replays a key's first answer, errors included.
    RetryNewDecision {
        /// What the provider said.
        reason: String,
    },
}

/// What [`BillingProvider::close_extras`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtrasClosed {
    /// The subscription was over already, ended at `ended_at` by the
    /// provider's clock: by an earlier close of ours whose answer was lost,
    /// or by the provider itself (its dunning, an admin).
    AlreadyOver {
        /// When it ended.
        ended_at: Timestamp,
    },
    /// This call ended it.
    EndedNow,
}

/// Provider-normalized webhook event.
///
/// Every concrete impl translates its own payload to one of these
/// variants in [`BillingProvider::parse_webhook`]. The platform then
/// applies the variant to the subscriptions / users / tenants
/// repositories without any provider-specific knowledge.
#[derive(Debug, Clone)]
pub enum BillingEvent {
    /// Subscription was created or updated.
    ///
    /// The platform upserts the `subscriptions` row keyed on
    /// `(provider, provider_customer_id)`, then flips
    /// `users.tier` + `tenants.plan` when the status entitles the tier.
    ///
    /// Boxed because [`SubscriptionEventPayload`] is significantly
    /// larger than the other variants — keeping `BillingEvent` itself
    /// small.
    SubscriptionUpserted(Box<SubscriptionEventPayload>),
    /// Subscription was canceled — downgrade the user/tenant to Starter.
    SubscriptionCanceled {
        /// Provider-side subscription identifier whose row to mark canceled.
        provider_subscription_id: String,
        /// User whose subscription it was (from event metadata).
        user_id: String,
        /// Optional cancellation timestamp; defaults to now if `None`.
        canceled_at: Option<Timestamp>,
    },
    /// A subscription that bills extra replies beside a plan changed. It is
    /// never a plan: its end arrives here with status `canceled`, never as
    /// [`Self::SubscriptionCanceled`].
    ExtrasChanged {
        /// Provider-side subscription identifier.
        provider_subscription_id: String,
        /// Provider-side customer it bills.
        provider_customer_id: String,
        /// The payer (from event metadata).
        user_id: String,
        /// Its lifecycle status, as the provider spells it.
        status: String,
        /// The catalogue lookup key of the extra reply price it bills, when
        /// the catalogue knows it.
        price_key: Option<String>,
        /// Start of the period its usage is invoiced over.
        current_period_start: Option<Timestamp>,
        /// End of that period.
        current_period_end: Option<Timestamp>,
    },
    /// A billing payment failed — mark the subscription past-due.
    /// Tier downgrade happens after the dunning grace window, not here.
    PaymentFailed {
        /// Provider-side subscription identifier whose row to flip.
        provider_subscription_id: String,
    },
    /// Provider sent an event the platform does not act on.
    /// Recorded for idempotency, but no DB writes happen.
    Ignored,
}

/// Identifying data for a subscription upsert event.
#[derive(Debug, Clone)]
pub struct SubscriptionEventPayload {
    /// Provider-side customer identifier (upsert key on
    /// `subscriptions.provider_customer_id`).
    pub provider_customer_id: String,
    /// Provider-side subscription identifier (`None` between checkout
    /// and the first subscription-created webhook).
    pub provider_subscription_id: Option<String>,
    /// Tenant the subscription applies to (from event metadata).
    pub tenant_id: String,
    /// User who initiated the upgrade (from event metadata).
    pub user_id: String,
    /// Plan the subscription bills now, read from its prices. `None` when no
    /// line bills a price the catalogue knows, such as a subscriber still on
    /// a price the catalogue has since replaced.
    pub billed_tier: Option<UserTier>,
    /// Plan named when the subscription was bought (from event metadata). A
    /// plan changed since in the portal still names the first one here.
    pub purchased_tier: Option<UserTier>,
    /// Lifecycle status string — must match
    /// [`crate::models::SubscriptionStatus::from_str`].
    pub status: String,
    /// Start of the current billing period.
    pub current_period_start: Option<Timestamp>,
    /// End of the current billing period.
    pub current_period_end: Option<Timestamp>,
    /// Whether the subscription is set to not auto-renew.
    pub cancel_at_period_end: bool,
    /// Timestamp of the cancellation event, if scheduled or applied.
    pub canceled_at: Option<Timestamp>,
    /// Trial end timestamp if the subscription is trialing.
    pub trial_end: Option<Timestamp>,
    /// Free-form provider metadata persisted on the row for audit.
    pub metadata: Option<serde_json::Value>,
}

/// Wrapper around a parsed webhook with the per-event identity used
/// for idempotency.
#[derive(Debug, Clone)]
pub struct EventEnvelope {
    /// Provider-side unique event id (used as the idempotency key in
    /// the `billing_events` table).
    pub event_id: String,
    /// Provider-side event type string for logging / debugging
    /// (`customer.subscription.created`, `subscription.renewed`, etc.).
    pub event_type: String,
    /// Normalized event the platform applies.
    pub event: BillingEvent,
    /// When the provider says the event happened (Stripe's `created`).
    /// Providers neither deliver events in order nor stop retrying a failed
    /// one, so this, not arrival, orders the events of one subscription.
    pub occurred_at: Timestamp,
}

/// One row from a [`BillingProvider::list_invoices`] response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invoice {
    /// Provider-assigned invoice id.
    pub id: Option<String>,
    /// Human-friendly invoice number.
    pub number: Option<String>,
    /// Amount paid in the smallest currency unit (cents for USD).
    pub amount_paid: Option<i64>,
    /// Amount still owed in the smallest currency unit.
    pub amount_due: Option<i64>,
    /// ISO-4217 currency code, lowercase.
    pub currency: Option<String>,
    /// Lifecycle status (`paid`, `open`, `void`, `uncollectible`).
    pub status: Option<String>,
    /// Unix epoch when the invoice was created.
    pub created: Option<i64>,
    /// URL of the provider's hosted invoice page (PDF + payment view).
    pub hosted_invoice_url: Option<String>,
    /// Direct link to the PDF.
    pub invoice_pdf: Option<String>,
}

/// Webhook payload as the trait sees it — headers normalized to
/// lowercase keys + raw body bytes.
///
/// The route layer is responsible for converting axum's `HeaderMap`
/// into a `HashMap<String, String>` (lowercase keys) before handing
/// off to the provider impl.
#[derive(Debug)]
pub struct WebhookPayload<'a> {
    /// All headers, with lowercase keys.
    pub headers: &'a HashMap<String, String>,
    /// Raw request body — the provider verifies its signature against
    /// these exact bytes.
    pub body: &'a [u8],
}

/// Pluggable billing provider.
///
/// Concrete impls (Stripe, `RevenueCat`, …) live in their own
/// `dravr-*` crates and are wired in by the binary's startup. The
/// platform itself only knows this trait + the in-tree
/// [`dummy::DummyProvider`].
#[async_trait]
pub trait BillingProvider: Send + Sync {
    /// Stable identifier for this provider — used as the URL slug for
    /// `/webhooks/{name}` and as the value persisted on
    /// `subscriptions.provider`. Must be lowercase ASCII.
    fn name(&self) -> &'static str;

    /// What is sold, with the amounts the provider bills.
    ///
    /// A provider that keeps its own price list reads it again from time to
    /// time, so a price changed there reaches a running server.
    async fn prices(&self) -> AppResult<Arc<PriceBook>>;

    /// The customer's subscriptions that can still bill a plan, read at the
    /// provider. More than one is a customer billed twice. A subscription
    /// that only carries extras is not a plan and is left out.
    async fn live_plans(&self, provider_customer_id: &str) -> AppResult<Vec<LivePlan>>;

    /// Start a subscription again that was paused because its trial ended
    /// with no card, and charge the period that starts now. One that is not
    /// paused, or whose customer has no card yet, is left as it is.
    async fn resume(&self, provider_subscription_id: &str) -> AppResult<ResumeResponse>;

    /// Create a hosted-checkout session and return its URL.
    async fn start_checkout(&self, req: &CheckoutRequest) -> AppResult<CheckoutResponse>;

    /// Create a hosted-portal session and return its URL.
    async fn open_portal(&self, req: &PortalRequest) -> AppResult<PortalResponse>;

    /// Verify the webhook came from this provider AND parse it into
    /// a normalized [`EventEnvelope`].
    ///
    /// The route layer calls this once per inbound webhook; on `Ok`
    /// the platform looks up the event id in `billing_events`, applies
    /// the event, then marks the id as processed.
    async fn parse_webhook(&self, payload: WebhookPayload<'_>) -> AppResult<EventEnvelope>;

    /// List the most recent invoices for a provider customer, newest
    /// first. The platform caps the visible window to the most recent
    /// 20; impls may return fewer.
    async fn list_invoices(&self, provider_customer_id: &str) -> AppResult<Vec<Invoice>>;

    /// Bill exactly `req.quantity` athletes above the plan's included
    /// allowance on the subscription — the per-athlete add-on.
    ///
    /// Called whenever the number of groups an owner holds changes, and on
    /// every subscription upsert, so the provider-side charge follows the
    /// count the group cap reads.
    async fn set_extra_athletes(&self, req: &ExtraAthletesRequest) -> AppResult<()>;

    /// Open extra replies on a subscription of their own beside the plan. A
    /// live one already on this price is returned as it is, so a retry under
    /// the same decision adopts what the first call opened.
    async fn open_extras(&self, req: &ExtrasOpening) -> AppResult<ExtrasOpened>;

    /// Add the extra reply price to the coach's seat subscription. A seat
    /// that already bills it is returned as it is.
    async fn add_seat_extras(&self, req: &SeatExtras) -> AppResult<ExtrasOpened>;

    /// End a subscription that bills only extra replies, invoicing the usage
    /// counted so far. One that is over already is left as it is, and the
    /// answer says when it ended, so the caller can tell its own close from
    /// the provider's.
    async fn close_extras(&self, provider_subscription_id: &str) -> AppResult<ExtrasClosed>;

    /// The customer's live subscriptions that bill only extra replies, to
    /// find one no settings row names.
    async fn live_extras(&self, provider_customer_id: &str) -> AppResult<Vec<ExtrasSubscription>>;

    /// Report one extra reply of the customer's, delivered at
    /// `delivered_at`, under `turn_id`: a repeat of the same turn is counted
    /// once. The caller stamps its own clock as the time it was sent.
    async fn report_extra_reply(
        &self,
        provider_customer_id: &str,
        turn_id: Uuid,
        delivered_at: Timestamp,
    ) -> AppResult<()>;

    /// How many extra replies the provider counted for the customer from
    /// `from` until `to`, each bound taken down to its minute. For
    /// reconciling against what was reported; it is not what is invoiced.
    async fn extra_replies_counted(
        &self,
        provider_customer_id: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<u64>;
}
