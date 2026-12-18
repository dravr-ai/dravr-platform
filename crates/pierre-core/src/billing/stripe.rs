// ABOUTME: StripeProvider — BillingProvider adapter over the standalone dravr-stripe capability crate
// ABOUTME: Maps trait DTOs <-> Stripe types; which price sells which plan comes from the catalogue's lookup keys
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Stripe billing provider
//!
//! [`StripeProvider`] implements [`BillingProvider`] by delegating to the
//! standalone `dravr-stripe` crate. It owns the platform-specific glue that
//! `dravr-stripe` deliberately knows nothing about:
//!
//! - **Plan ↔ price mapping** — the [`PriceBook`] names each price by its
//!   lookup key, and the account says which price id and amounts stand behind
//!   it (`stripe_prices`). It is read both ways: a subscription's tier is the
//!   tier of the price it bills, so a plan changed in the Billing Portal
//!   moves the tier.
//! - **Metadata round-trip** — `tenant_id`, `user_id`, and `plan_tier` are
//!   attached to the checkout session so they survive onto the
//!   `customer.subscription.*` webhooks and rebuild a
//!   [`SubscriptionEventPayload`]. A subscription without them is not one
//!   this platform sold and is ignored. One marked `dravr_kind=extras`
//!   carries extra replies beside a plan and is never one itself: its events
//!   are [`BillingEvent::ExtrasChanged`] (see `extras`).
//! - **Event normalization** — Stripe's `customer.subscription.*` events and
//!   `invoice.payment_failed` map onto the trait's [`BillingEvent`] variants.
//!   `paused` and `resumed` carry the subscription like any update, so its
//!   status says what they did.
//!
//! The platform binary wires it when the Stripe secrets are present; without
//! them it keeps the in-tree `DummyProvider`.

mod extras;

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_stripe::{
    CheckoutParams, ItemQuantityChange, MissingPaymentMethod, PaymentMethodCollection,
    PercentCoupon, PortalParams, StripeClient, StripeError, StripeEvent, StripeEventData,
    SubscriptionEvent, SubscriptionLine,
};
use dravr_tronc::dates::Timestamp;
use sha2::{Digest, Sha256};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::billing::prices::{CatalogueProduct, PriceBook, PriceUsage};
use crate::billing::stripe_prices::{PriceListError, PricedCatalogue, StripePrices};
use crate::billing::{
    BillingEvent, BillingProvider, CheckoutPromotion, CheckoutRequest, CheckoutResponse,
    EventEnvelope, ExtraAthletesRequest, ExtrasClosed, ExtrasOpened, ExtrasOpening,
    ExtrasSubscription, Invoice, LivePlan, PortalRequest, PortalResponse, ResumeResponse,
    SeatExtras, SubscriptionEventPayload, WebhookPayload,
};
use crate::errors::{AppError, AppResult};
use crate::models::{PercentDiscount, SubscriptionStatus};

/// Slug used for `/webhooks/stripe` and the `subscriptions.provider` column.
pub const STRIPE_PROVIDER_NAME: &str = "stripe";

/// Header carrying the Stripe webhook signature (lowercased by the route layer).
const SIGNATURE_HEADER: &str = "stripe-signature";

/// Metadata keys round-tripped through the checkout session onto webhooks.
const META_TENANT_ID: &str = "tenant_id";
const META_USER_ID: &str = "user_id";
const META_PLAN_TIER: &str = "plan_tier";

/// Metadata key saying what a subscription is for, set on one that is not a
/// plan.
const META_KIND: &str = "dravr_kind";

/// [`META_KIND`] of a subscription that bills extra usage beside a plan.
const KIND_EXTRAS: &str = "extras";

/// Metadata key the catalogue script writes on what it makes, naming it: a
/// price by its lookup key, the portal configuration by [`PORTAL_MARK`].
const META_CATALOGUE: &str = "dravr_catalogue";

/// [`META_CATALOGUE`] of the portal configuration.
const PORTAL_MARK: &str = "portal";

/// How long a repeated checkout request opens the session it already opened.
/// Long enough for a double click or a return from Stripe's page, short
/// enough that a failure Stripe saved under the key is soon left behind.
const CHECKOUT_REPEAT_SECS: i64 = 600;

/// What a founding athlete reads beside the discount on Stripe's pages.
const FOUNDING_ATHLETE_NAME: &str = "Founding athlete price";

/// [`BillingProvider`] backed by `dravr-stripe`.
#[derive(Debug)]
pub struct StripeProvider {
    client: StripeClient,
    prices: StripePrices,
    founding_coach: Option<String>,
}

impl StripeProvider {
    /// Build a provider over `client`, selling the catalogue.
    ///
    /// `founding_coach` is the promotion code id (`promo_…`) behind
    /// [`CheckoutPromotion::FoundingCoach`]; without one, that offer is sold
    /// at full price.
    ///
    /// No price is read yet: call [`Self::check_prices`] before serving.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when the catalogue does not read.
    pub fn try_new(client: StripeClient, founding_coach: Option<String>) -> AppResult<Self> {
        Ok(Self {
            prices: StripePrices::new(client.clone(), PriceBook::catalogue()?),
            client,
            founding_coach,
        })
    }

    /// SHA-256 fingerprint of the configured secret key (first 8 hex + length),
    /// for "is the right key loaded?" startup diagnostics. Never the raw key.
    #[must_use]
    pub fn client_fingerprint(&self) -> String {
        self.client.secret_fingerprint()
    }

    /// Read the account's prices and hold them to the catalogue.
    ///
    /// A Stripe that does not answer is logged and not an error: the prices
    /// are read by the first request that needs them, and an outage there must
    /// not keep the rest of the server from starting.
    ///
    /// # Errors
    ///
    /// Returns a configuration error naming each lookup key whose price is
    /// missing, inactive, duplicated or of another kind, or an external-service
    /// error when Stripe refuses the key.
    pub async fn check_prices(&self) -> AppResult<()> {
        match self.prices.refresh().await {
            Ok(_) => Ok(()),
            Err(PriceListError::Unreachable(err)) => {
                error!(
                    error = %err,
                    "Stripe did not answer at startup; prices are read when first needed"
                );
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    /// What Stripe is asked for a checkout, its offer aside.
    fn checkout_params(req: &CheckoutRequest, price_id: &str) -> CheckoutParams {
        let metadata = HashMap::from([
            (META_TENANT_ID.to_owned(), req.tenant_id.clone()),
            (META_USER_ID.to_owned(), req.user_id.clone()),
            (META_PLAN_TIER.to_owned(), req.tier.as_str().to_owned()),
        ]);
        CheckoutParams {
            price_id: price_id.to_owned(),
            success_url: req.success_url.clone(),
            cancel_url: req.cancel_url.clone(),
            // The user's existing Stripe customer, so a returning
            // subscriber keeps one customer and one portal.
            customer_id: req.provider_customer_id.clone(),
            customer_email: req.customer_email.clone(),
            client_reference_id: Some(req.user_id.clone()),
            metadata,
            trial_period_days: req.trial_days,
            payment_method_collection: req.trial_days.map(|_| PaymentMethodCollection::IfRequired),
            trial_missing_payment_method: req.trial_days.map(|_| MissingPaymentMethod::Pause),
            automatic_tax: true,
            tax_id_collection: true,
            locale: Some(req.locale.clone()),
            currency: Some(req.currency.clone()),
            ..CheckoutParams::default()
        }
    }

    /// Put the checkout's offer on `params`. It is applied for the buyer, with
    /// no code to type.
    ///
    /// # Errors
    ///
    /// Returns the provider's error when the founding athletes' coupon can
    /// neither be read nor made: their checkout fails rather than charge them
    /// full price.
    async fn apply_offer(
        &self,
        req: &CheckoutRequest,
        params: &mut CheckoutParams,
    ) -> AppResult<()> {
        match req.promotion {
            None => {}
            Some(CheckoutPromotion::FoundingAthlete(discount)) => {
                let coupon = founding_coupon(discount);
                self.client
                    .ensure_percent_coupon(&coupon)
                    .await
                    .map_err(map_stripe_err)?;
                params.coupon = Some(coupon.id);
            }
            Some(CheckoutPromotion::FoundingCoach) => {
                params.promotion_code.clone_from(&self.founding_coach);
                if params.promotion_code.is_none() {
                    // The buyer qualifies but no promotion exists at Stripe
                    // yet: the checkout goes ahead at full price.
                    warn!(
                        "no Stripe promotion code configured for founding coaches; checkout at \
                         full price"
                    );
                }
            }
        }
        Ok(())
    }

    /// The price id now behind `lookup_key` when it is no longer `price_id`:
    /// Stripe refuses a price replaced since the list was last read.
    async fn replacement(&self, lookup_key: &str, price_id: &str) -> Option<String> {
        let priced = self
            .prices
            .refresh()
            .await
            .map_err(|err| {
                let err = AppError::from(err);
                warn!(error = %err, "Stripe prices did not read after a refused checkout");
            })
            .ok()?;
        let now = priced.id(lookup_key).ok()?;
        (now != price_id).then(|| now.to_owned())
    }

    /// The product a subscription line bills, when the catalogue knows it.
    ///
    /// A price that was replaced has lost its lookup key to the new one, and
    /// a subscriber keeps the price they bought at: its metadata still names
    /// the key.
    fn line_product(&self, line: &SubscriptionLine) -> Option<CatalogueProduct> {
        [
            line.lookup_key.as_deref(),
            line.price_metadata.get(META_CATALOGUE).map(String::as_str),
        ]
        .into_iter()
        .flatten()
        .find_map(|key| self.prices.product(key))
    }

    /// The portal configuration the catalogue script made.
    ///
    /// The account's default one offers what the Dashboard says, not the
    /// plans sold here, so running on it is logged as an error. It still lets
    /// a subscriber change their card, which a refusal would not, so a list
    /// that does not read falls back to it too.
    async fn portal_configuration(&self) -> Option<String> {
        let listed = match self.client.list_portal_configurations().await {
            Ok(listed) => listed,
            Err(err) => {
                error!(
                    error = %err,
                    "Stripe's portal configurations did not read; the portal opens with the \
                     account's default one"
                );
                return None;
            }
        };
        let ours = listed.into_iter().find(|one| {
            one.active && one.metadata.get(META_CATALOGUE).map(String::as_str) == Some(PORTAL_MARK)
        });
        if ours.is_none() {
            error!(
                "the Stripe account has no portal configuration from the catalogue script; \
                 the portal opens with the account's default one"
            );
        }
        ours.map(|one| one.id)
    }

    /// The line of `sub` that bills a plan.
    fn plan_line<'sub>(&self, sub: &'sub SubscriptionEvent) -> Option<&'sub SubscriptionLine> {
        sub.items.iter().find(|line| {
            self.line_product(line)
                .is_some_and(|product| product.plan_tier().is_some())
        })
    }

    /// The price id of the per-athlete line `sub` already carries.
    ///
    /// A line whose price the catalogue script did not make can name no
    /// product. It is the add-on when the plan is known and it is the only
    /// other licensed line.
    ///
    /// # Errors
    ///
    /// Returns an external-service error when no line can be told to be the
    /// plan's: adding a second per-athlete price would bill athletes twice.
    fn extra_athlete_line(&self, sub: &SubscriptionEvent) -> AppResult<Option<String>> {
        let licensed: Vec<&SubscriptionLine> = sub
            .items
            .iter()
            .filter(|line| line.usage_type.as_deref() != Some(PriceUsage::Metered.as_str()))
            .collect();
        if let Some(line) = licensed
            .iter()
            .find(|line| self.line_product(line) == Some(CatalogueProduct::CoachExtraAthlete))
        {
            return Ok(Some(line.price_id.clone()));
        }
        if licensed.len() < 2 {
            return Ok(None);
        }
        let plan = self.plan_line(sub).ok_or_else(|| {
            AppError::external_service(
                "Stripe",
                format!(
                    "subscription {} bills no price of the catalogue, so its per-athlete line \
                     cannot be told from its plan",
                    sub.subscription_id
                ),
            )
        })?;
        Ok(licensed
            .iter()
            .find(|line| line.item_id != plan.item_id)
            .map(|line| line.price_id.clone()))
    }

    /// Translate a verified [`StripeEvent`] into the trait's [`EventEnvelope`].
    ///
    /// A subscription event becomes `SubscriptionUpserted` (or
    /// `SubscriptionCanceled` for `customer.subscription.deleted`) when the
    /// subscription is a plan this platform sold, and `ExtrasChanged` when it
    /// carries its extra replies; a failed invoice with a subscription id
    /// becomes `PaymentFailed`, and everything else is `Ignored`.
    ///
    /// # Errors
    ///
    /// Invalid input when the event's `created` time is not a representable
    /// instant: without it the event cannot be ordered against the others.
    fn normalize_event(&self, event: StripeEvent) -> AppResult<EventEnvelope> {
        let occurred_at = unix_to_datetime(event.created).ok_or_else(|| {
            AppError::invalid_input(format!(
                "Stripe event {} has an invalid created time {}",
                event.id, event.created
            ))
        })?;
        let billing_event = match event.data {
            StripeEventData::Subscription(sub) => self.subscription_change(&event.event_type, &sub),
            StripeEventData::InvoicePaymentFailed { subscription_id } => {
                subscription_id.map_or(BillingEvent::Ignored, |id| BillingEvent::PaymentFailed {
                    provider_subscription_id: id,
                })
            }
            StripeEventData::Other(_) => BillingEvent::Ignored,
        };

        Ok(EventEnvelope {
            event_id: event.id,
            event_type: event.event_type,
            event: billing_event,
            occurred_at,
        })
    }

    /// What a `customer.subscription.*` event changed, for a plan or the
    /// extra replies this platform sold. An ended extras subscription is
    /// `ExtrasChanged`, never `SubscriptionCanceled`.
    fn subscription_change(&self, event_type: &str, sub: &SubscriptionEvent) -> BillingEvent {
        let sold_to = (
            sub.metadata.get(META_TENANT_ID),
            sub.metadata.get(META_USER_ID),
        );
        let (Some(tenant_id), Some(user_id)) = sold_to else {
            info!(
                provider_subscription_id = %sub.subscription_id,
                event_type,
                "Stripe subscription was not sold by this platform; event ignored"
            );
            return BillingEvent::Ignored;
        };
        if is_extras(sub) {
            return self.extras_change(event_type, sub, user_id);
        }
        if event_type == "customer.subscription.deleted" {
            return BillingEvent::SubscriptionCanceled {
                provider_subscription_id: sub.subscription_id.clone(),
                user_id: user_id.clone(),
                canceled_at: sub.canceled_at.and_then(unix_to_datetime),
            };
        }
        BillingEvent::SubscriptionUpserted(Box::new(
            self.subscription_payload(sub, tenant_id, user_id),
        ))
    }

    /// Build a [`SubscriptionEventPayload`] from a plan's subscription.
    ///
    /// The billing period is the plan line's: a metered line beside it can
    /// run on another one.
    fn subscription_payload(
        &self,
        sub: &SubscriptionEvent,
        tenant_id: &str,
        user_id: &str,
    ) -> SubscriptionEventPayload {
        let plan = self.plan_line(sub);
        let period = plan.or_else(|| {
            sub.items
                .iter()
                .find(|line| line.usage_type.as_deref() != Some(PriceUsage::Metered.as_str()))
        });
        let starts = period
            .and_then(|line| line.current_period_start)
            .or(sub.current_period_start);
        let ends = period
            .and_then(|line| line.current_period_end)
            .or(sub.current_period_end);

        SubscriptionEventPayload {
            provider_customer_id: sub.customer_id.clone(),
            provider_subscription_id: Some(sub.subscription_id.clone()),
            tenant_id: tenant_id.to_owned(),
            user_id: user_id.to_owned(),
            billed_tier: plan
                .and_then(|line| self.line_product(line))
                .and_then(CatalogueProduct::plan_tier),
            purchased_tier: sub
                .metadata
                .get(META_PLAN_TIER)
                .and_then(|tier| tier.parse().ok()),
            status: sub.status.clone(),
            current_period_start: starts.and_then(unix_to_datetime),
            current_period_end: ends.and_then(unix_to_datetime),
            cancel_at_period_end: sub.cancel_at_period_end,
            canceled_at: sub.canceled_at.and_then(unix_to_datetime),
            trial_end: sub.trial_end.and_then(unix_to_datetime),
            metadata: serde_json::to_value(&sub.metadata).ok(),
        }
    }
}

#[async_trait]
impl BillingProvider for StripeProvider {
    fn name(&self) -> &'static str {
        STRIPE_PROVIDER_NAME
    }

    async fn prices(&self) -> AppResult<Arc<PriceBook>> {
        let priced = self.prices.current().await?;
        Ok(Arc::clone(&priced.book))
    }

    async fn live_plans(&self, provider_customer_id: &str) -> AppResult<Vec<LivePlan>> {
        let live = self
            .client
            .list_live_subscriptions(provider_customer_id)
            .await
            .map_err(map_stripe_err)?;
        Ok(live
            .into_iter()
            .filter(|sub| !is_extras(sub))
            .map(|sub| LivePlan {
                provider_subscription_id: sub.subscription_id,
                status: sub.status,
            })
            .collect())
    }

    async fn resume(&self, provider_subscription_id: &str) -> AppResult<ResumeResponse> {
        let status = match self
            .client
            .resume_subscription(provider_subscription_id)
            .await
        {
            Ok(sub) => sub.status,
            // Nothing to charge, so nothing was done: it is as it was.
            Err(StripeError::NoPaymentMethod { .. }) => {
                SubscriptionStatus::Paused.as_str().to_owned()
            }
            // The card was refused and the plan was not seen to leave its
            // pause. The subscriber fixes it where they add a card.
            Err(err) if is_card_refusal(&err) => {
                warn!(
                    error = %err,
                    provider_subscription_id,
                    "the card of a resumed plan was refused; it is still paused"
                );
                SubscriptionStatus::Paused.as_str().to_owned()
            }
            Err(err) => return Err(map_stripe_err(err)),
        };
        Ok(ResumeResponse { status })
    }

    /// Open a hosted session for the plan's price.
    ///
    /// Stripe refuses a session as invalid for two reasons that say nothing
    /// about the buyer, and each is tried once more: a price replaced since
    /// the list was read is named by its new id, and a promotion code that has
    /// ended or is spent is dropped, so the buyer checks out at full price.
    async fn start_checkout(&self, req: &CheckoutRequest) -> AppResult<CheckoutResponse> {
        let priced: Arc<PricedCatalogue> = self.prices.current().await?;
        let price = priced.book.plan_price(&req.tier, req.interval)?;
        let mut params = Self::checkout_params(req, priced.id(&price.lookup_key)?);
        self.apply_offer(req, &mut params).await?;

        let mut price_checked = false;
        loop {
            params.idempotency_key =
                Some(checkout_key(req, &params, Timestamp::now().epoch_seconds()));
            let err = match self.client.create_checkout_session(&params).await {
                Ok(session) => {
                    return Ok(CheckoutResponse {
                        checkout_url: session.url,
                    })
                }
                Err(err) if is_invalid_request(&err) => err,
                Err(err) => return Err(map_stripe_err(err)),
            };
            if !price_checked {
                price_checked = true;
                if let Some(id) = self.replacement(&price.lookup_key, &params.price_id).await {
                    info!(
                        lookup_key = %price.lookup_key,
                        "the price was replaced at Stripe; checkout retried with the one in force"
                    );
                    params.price_id = id;
                    continue;
                }
            }
            if params.promotion_code.take().is_none() {
                return Err(map_stripe_err(err));
            }
            warn!(
                error = %err,
                "Stripe refused the checkout's promotion code; retrying at full price"
            );
        }
    }

    async fn open_portal(&self, req: &PortalRequest) -> AppResult<PortalResponse> {
        let session = self
            .client
            .create_portal_session(&PortalParams {
                customer_id: req.provider_customer_id.clone(),
                return_url: req.return_url.clone(),
                configuration: self.portal_configuration().await,
            })
            .await
            .map_err(map_stripe_err)?;

        Ok(PortalResponse {
            portal_url: session.url,
        })
    }

    async fn parse_webhook(&self, payload: WebhookPayload<'_>) -> AppResult<EventEnvelope> {
        let signature = payload
            .headers
            .get(SIGNATURE_HEADER)
            .ok_or_else(|| AppError::invalid_input("missing Stripe-Signature header"))?;

        let event = self
            .client
            .construct_event(signature, payload.body)
            .map_err(map_stripe_err)?;

        self.normalize_event(event)
    }

    async fn list_invoices(&self, provider_customer_id: &str) -> AppResult<Vec<Invoice>> {
        let invoices = self
            .client
            .list_invoices(provider_customer_id)
            .await
            .map_err(map_stripe_err)?;

        Ok(invoices.into_iter().map(map_invoice).collect())
    }

    /// Set the per-athlete line to `req.quantity`.
    ///
    /// A coach who bought at a price replaced since keeps it: the line they
    /// already have is the one set, and the price in force is only used to
    /// add one.
    async fn set_extra_athletes(&self, req: &ExtraAthletesRequest) -> AppResult<()> {
        let live = self
            .client
            .list_live_subscriptions(&req.provider_customer_id)
            .await
            .map_err(map_stripe_err)?;
        let held = live
            .iter()
            .find(|sub| sub.subscription_id == req.provider_subscription_id)
            .map(|sub| self.extra_athlete_line(sub))
            .transpose()?
            .flatten();
        let price_id = match held {
            Some(price_id) => price_id,
            None if req.quantity == 0 => return Ok(()),
            None => {
                let priced = self.prices.current().await?;
                let price = priced.book.extra_athlete().ok_or_else(|| {
                    AppError::config("the price catalogue sells no extra athlete")
                })?;
                priced.id(&price.lookup_key)?.to_owned()
            }
        };
        let change = self
            .client
            .set_price_quantity(&req.provider_subscription_id, &price_id, req.quantity)
            .await
            .map_err(map_stripe_err)?;

        if change != ItemQuantityChange::Unchanged {
            // Stripe object ids and a count only — nothing secret.
            info!(
                provider_subscription_id = %req.provider_subscription_id,
                quantity = req.quantity,
                change = ?change,
                "stripe per-athlete add-on quantity set"
            );
        }
        Ok(())
    }

    async fn open_extras(&self, req: &ExtrasOpening) -> AppResult<ExtrasOpened> {
        self.open_own_extras(req).await
    }

    async fn add_seat_extras(&self, req: &SeatExtras) -> AppResult<ExtrasOpened> {
        self.add_extras_to_seat(req).await
    }

    async fn close_extras(&self, provider_subscription_id: &str) -> AppResult<ExtrasClosed> {
        self.close_own_extras(provider_subscription_id).await
    }

    async fn live_extras(&self, provider_customer_id: &str) -> AppResult<Vec<ExtrasSubscription>> {
        self.live_own_extras(provider_customer_id).await
    }

    async fn report_extra_reply(
        &self,
        provider_customer_id: &str,
        turn_id: Uuid,
        delivered_at: Timestamp,
    ) -> AppResult<()> {
        self.report_reply(provider_customer_id, turn_id, delivered_at)
            .await
    }

    async fn extra_replies_counted(
        &self,
        provider_customer_id: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<u64> {
        self.replies_counted(provider_customer_id, from, to).await
    }
}

/// Whether `sub` bills extra usage beside a plan, so it is never one itself.
fn is_extras(sub: &SubscriptionEvent) -> bool {
    sub.metadata.get(META_KIND).map(String::as_str) == Some(KIND_EXTRAS)
}

/// The coupon that gives founding athletes `discount`.
///
/// Stripe lets no coupon's discount be edited, so each percentage and length
/// has a coupon of its own, and those who bought at another one keep it.
fn founding_coupon(discount: PercentDiscount) -> PercentCoupon {
    PercentCoupon {
        id: format!(
            "dravr_founding_{}pct_{}mo",
            discount.percent_off, discount.months
        ),
        name: FOUNDING_ATHLETE_NAME.to_owned(),
        percent_off: discount.percent_off,
        duration_in_months: discount.months,
    }
}

/// The idempotency key of one checkout attempt at `now`.
///
/// Everything the session is made from goes in, so a repeat within
/// [`CHECKOUT_REPEAT_SECS`] answers with the session it already opened and a
/// changed choice, a replaced price or a dropped offer opens another. So does
/// the subscription the user had before: buying again what was just canceled
/// is a new purchase.
fn checkout_key(req: &CheckoutRequest, params: &CheckoutParams, now: i64) -> String {
    let attempt = [
        params.price_id.as_str(),
        &req.user_id,
        &req.tenant_id,
        req.tier.as_str(),
        &req.currency,
        &req.locale,
        &params.success_url,
        &params.cancel_url,
        params.customer_id.as_deref().unwrap_or_default(),
        params.customer_email.as_deref().unwrap_or_default(),
        params.coupon.as_deref().unwrap_or_default(),
        params.promotion_code.as_deref().unwrap_or_default(),
        &params
            .trial_period_days
            .map_or_else(String::new, |days| days.to_string()),
        req.ended_subscription_id.as_deref().unwrap_or_default(),
        &now.div_euclid(CHECKOUT_REPEAT_SECS).to_string(),
    ]
    .join("\n");
    format!("checkout-{:x}", Sha256::digest(attempt))
}

/// Whether Stripe refused a request as invalid (a 400 `invalid_request_error`),
/// such as a session naming a price or a promotion code that is no longer active.
fn is_invalid_request(err: &StripeError) -> bool {
    matches!(
        err,
        StripeError::Api { status: 400, error_type, .. } if error_type == "invalid_request_error"
    )
}

/// Whether Stripe refused to charge the customer's card.
fn is_card_refusal(err: &StripeError) -> bool {
    matches!(err, StripeError::Api { error_type, .. } if error_type == "card_error")
}

/// Map a `dravr-stripe` error onto the platform's [`AppError`].
fn map_stripe_err(err: StripeError) -> AppError {
    match err {
        StripeError::SignatureVerification(reason) => {
            AppError::invalid_input(format!("Stripe signature verification failed: {reason}"))
        }
        StripeError::InvalidPayload(reason) => {
            AppError::invalid_input(format!("Stripe webhook payload invalid: {reason}"))
        }
        StripeError::Api { message, .. } => AppError::external_service("Stripe", message),
        other => AppError::external_service("Stripe", other.to_string()),
    }
}

/// Map a `dravr-stripe` invoice onto the trait's [`Invoice`].
fn map_invoice(inv: dravr_stripe::StripeInvoice) -> Invoice {
    Invoice {
        id: inv.id,
        number: inv.number,
        amount_paid: inv.amount_paid,
        amount_due: inv.amount_due,
        currency: inv.currency,
        status: inv.status,
        created: inv.created,
        hosted_invoice_url: inv.hosted_invoice_url,
        invoice_pdf: inv.invoice_pdf,
    }
}

/// Convert a Unix epoch (seconds) to a UTC datetime, dropping invalid values.
fn unix_to_datetime(epoch: i64) -> Option<Timestamp> {
    Timestamp::from_epoch_seconds(epoch).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::billing::prices::BillingInterval;
    use crate::models::UserTier;

    fn request() -> CheckoutRequest {
        CheckoutRequest {
            tier: UserTier::AthletePlus,
            interval: BillingInterval::Month,
            currency: "usd".to_owned(),
            tenant_id: "ten-1".to_owned(),
            user_id: "user-1".to_owned(),
            success_url: "https://app.test/ok".to_owned(),
            cancel_url: "https://app.test/cancel".to_owned(),
            provider_customer_id: None,
            ended_subscription_id: None,
            customer_email: None,
            locale: "en".to_owned(),
            trial_days: None,
            promotion: None,
        }
    }

    fn params() -> CheckoutParams {
        CheckoutParams {
            price_id: "price_1".to_owned(),
            ..CheckoutParams::default()
        }
    }

    #[test]
    fn a_repeated_checkout_keeps_its_key_until_the_window_ends() {
        let first = checkout_key(&request(), &params(), 0);
        assert_eq!(
            first,
            checkout_key(&request(), &params(), CHECKOUT_REPEAT_SECS - 1),
            "bug: a double click opens two sessions"
        );
        assert_ne!(
            first,
            checkout_key(&request(), &params(), CHECKOUT_REPEAT_SECS),
            "bug: a failure Stripe saved under the key is replayed for good"
        );
    }

    #[test]
    fn a_checkout_for_anything_else_has_a_key_of_its_own() {
        let first = checkout_key(&request(), &params(), 0);
        let canceled = CheckoutRequest {
            ended_subscription_id: Some("sub_ended".to_owned()),
            ..request()
        };
        assert_ne!(
            first,
            checkout_key(&canceled, &params(), 0),
            "bug: buying again after a cancellation answers with the paid session"
        );
        for other in [
            CheckoutParams {
                price_id: "price_2".to_owned(),
                ..params()
            },
            CheckoutParams {
                promotion_code: Some("promo_1".to_owned()),
                ..params()
            },
            CheckoutParams {
                trial_period_days: Some(60),
                ..params()
            },
            CheckoutParams {
                customer_id: Some("cus_1".to_owned()),
                ..params()
            },
        ] {
            assert_ne!(
                first,
                checkout_key(&request(), &other, 0),
                "bug: {other:?} answers with another checkout's session"
            );
        }
    }
}
