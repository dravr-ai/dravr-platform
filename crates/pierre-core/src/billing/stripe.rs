// ABOUTME: StripeProvider — BillingProvider adapter over the standalone dravr-stripe capability crate
// ABOUTME: Maps trait DTOs <-> Stripe types, resolves plan tiers to Stripe price ids from env config
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Stripe billing provider
//!
//! [`StripeProvider`] implements [`BillingProvider`] by delegating to the
//! standalone `dravr-stripe` crate. It owns the platform-specific glue that
//! `dravr-stripe` deliberately knows nothing about:
//!
//! - **Tier ↔ price mapping** — the trait's [`CheckoutRequest::tier`] is a
//!   logical plan name (`starter` / `professional` / `enterprise`); Stripe
//!   needs a `price_…` id. The mapping is read from environment config
//!   ([`StripePriceConfig::from_env`]), together with the per-athlete add-on
//!   price the Professional plan bills above the athletes it includes. It is
//!   read both ways: a subscription event's tier is the tier of the price it
//!   bills, so a plan changed in the Billing Portal moves the tier.
//! - **Metadata round-trip** — `tenant_id`, `user_id`, and `plan_tier` are
//!   attached to the checkout session so they survive onto the
//!   `customer.subscription.*` webhooks and rebuild a
//!   [`SubscriptionEventPayload`]. The metadata's `plan_tier` is only the
//!   fallback for a subscription whose prices name no configured tier.
//! - **Event normalization** — Stripe's `customer.subscription.created`,
//!   `.updated`, `.deleted`, and `invoice.payment_failed` events map onto the
//!   trait's [`BillingEvent`] variants.
//!
//! Construction is env-gated by the platform binary: when `STRIPE_SECRET_KEY`
//! and `STRIPE_WEBHOOK_SECRET` are present, the binary wires `StripeProvider`;
//! otherwise it keeps the in-tree `DummyProvider`.

use std::collections::HashMap;
use std::env;

use async_trait::async_trait;
use dravr_stripe::{
    CheckoutParams, ItemQuantityChange, PortalParams, StripeClient, StripeError, StripeEvent,
    StripeEventData, SubscriptionEvent,
};
use dravr_tronc::dates::Timestamp;
use tracing::{info, warn};

use crate::billing::{
    BillingEvent, BillingProvider, CheckoutPromotion, CheckoutRequest, CheckoutResponse,
    EventEnvelope, ExtraAthletesRequest, Invoice, PortalRequest, PortalResponse,
    SubscriptionEventPayload, WebhookPayload,
};
use crate::errors::{AppError, AppResult};

/// Slug used for `/webhooks/stripe` and the `subscriptions.provider` column.
pub const STRIPE_PROVIDER_NAME: &str = "stripe";

/// Header carrying the Stripe webhook signature (lowercased by the route layer).
const SIGNATURE_HEADER: &str = "stripe-signature";

/// Metadata keys round-tripped through the checkout session onto webhooks.
const META_TENANT_ID: &str = "tenant_id";
const META_USER_ID: &str = "user_id";
const META_PLAN_TIER: &str = "plan_tier";

/// Plan-tier → Stripe price id mapping, read from environment config.
///
/// `starter` is the free tier and has no price (no checkout is created for
/// it). `professional` is required, with the per-athlete add-on it bills for
/// every athlete above the ones it includes. `enterprise` is sold by quote, so
/// its price is optional: without one, an enterprise checkout is refused.
#[derive(Debug, Clone)]
pub struct StripePriceConfig {
    /// Stripe price id for the `professional` tier (the US$79/month plan).
    pub professional: String,
    /// Stripe price id for the `enterprise` tier, when one is sold online.
    pub enterprise: Option<String>,
    /// Stripe price id of the per-athlete add-on (US$5/month an athlete)
    /// billed for each athlete above the Professional plan's allowance. A
    /// recurring, per-unit price in the same currency and interval as
    /// `professional`, since it is a second line item on that subscription.
    pub professional_extra_athlete: String,
    /// Stripe promotion code id (`promo_…`) of the founding offer alpha
    /// testers get at checkout (carnet#2026), when one exists. Without it a
    /// checkout proceeds at full price.
    pub founding50_promotion: Option<String>,
}

impl StripePriceConfig {
    /// Read the price mapping from `STRIPE_PRICE_PROFESSIONAL`,
    /// `STRIPE_PRICE_PROFESSIONAL_EXTRA_ATHLETE` and, when set,
    /// `STRIPE_PRICE_ENTERPRISE` and `STRIPE_PROMOTION_FOUNDING50`.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::config`] if a required variable is unset or empty.
    pub fn from_env() -> AppResult<Self> {
        Ok(Self {
            professional: required_env("STRIPE_PRICE_PROFESSIONAL")?,
            enterprise: optional_env("STRIPE_PRICE_ENTERPRISE"),
            professional_extra_athlete: required_env("STRIPE_PRICE_PROFESSIONAL_EXTRA_ATHLETE")?,
            founding50_promotion: optional_env("STRIPE_PROMOTION_FOUNDING50"),
        })
    }

    /// The Stripe promotion code id an offer is sold under, or `None` when
    /// none is configured for it.
    fn promotion_code_for(&self, promotion: CheckoutPromotion) -> Option<&str> {
        match promotion {
            CheckoutPromotion::Founding50 => self.founding50_promotion.as_deref(),
        }
    }

    /// Resolve a logical tier to its Stripe price id.
    fn price_for(&self, tier: &str) -> AppResult<&str> {
        let price = match tier {
            "professional" => Some(self.professional.as_str()),
            "enterprise" => self.enterprise.as_deref(),
            _ => None,
        };
        price.ok_or_else(|| {
            AppError::invalid_input(format!("no Stripe price configured for tier '{tier}'"))
        })
    }

    /// The plan tier a Stripe price sells, or `None` for a price that is not
    /// a plan (the per-athlete add-on, a metered price, an unknown price).
    fn tier_for_price(&self, price_id: &str) -> Option<&'static str> {
        if price_id == self.professional {
            Some("professional")
        } else if self.enterprise.as_deref() == Some(price_id) {
            Some("enterprise")
        } else {
            None
        }
    }
}

/// An environment variable's value, or `None` when it is unset or blank.
fn optional_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|value| !value.trim().is_empty())
}

fn required_env(key: &str) -> AppResult<String> {
    match env::var(key) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(AppError::config(format!(
            "{key} must be set for the Stripe billing provider"
        ))),
    }
}

/// [`BillingProvider`] backed by `dravr-stripe`.
#[derive(Debug, Clone)]
pub struct StripeProvider {
    client: StripeClient,
    prices: StripePriceConfig,
}

impl StripeProvider {
    /// Build a provider from an explicit client + price config.
    #[must_use]
    pub const fn new(client: StripeClient, prices: StripePriceConfig) -> Self {
        Self { client, prices }
    }

    /// SHA-256 fingerprint of the configured secret key (first 8 hex + length),
    /// for "is the right key loaded?" startup diagnostics. Never the raw key.
    #[must_use]
    pub fn client_fingerprint(&self) -> String {
        self.client.secret_fingerprint()
    }

    /// Build a provider from environment configuration:
    /// `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, `STRIPE_PRICE_PROFESSIONAL`,
    /// `STRIPE_PRICE_PROFESSIONAL_EXTRA_ATHLETE`, and optionally
    /// `STRIPE_PRICE_ENTERPRISE` and `STRIPE_PROMOTION_FOUNDING50`.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::config`] if any required variable is missing.
    pub fn from_env() -> AppResult<Self> {
        let secret_key = required_env("STRIPE_SECRET_KEY")?;
        let webhook_secret = required_env("STRIPE_WEBHOOK_SECRET")?;
        let prices = StripePriceConfig::from_env()?;
        Ok(Self::new(
            StripeClient::new(secret_key, webhook_secret),
            prices,
        ))
    }
}

#[async_trait]
impl BillingProvider for StripeProvider {
    fn name(&self) -> &'static str {
        STRIPE_PROVIDER_NAME
    }

    async fn start_checkout(&self, req: &CheckoutRequest) -> AppResult<CheckoutResponse> {
        let price_id = self.prices.price_for(&req.tier)?;
        let mut metadata = HashMap::with_capacity(3);
        metadata.insert(META_TENANT_ID.to_owned(), req.tenant_id.clone());
        metadata.insert(META_USER_ID.to_owned(), req.user_id.clone());
        metadata.insert(META_PLAN_TIER.to_owned(), req.tier.clone());
        let promotion_code = req.promotion.and_then(|offer| {
            let code = self.prices.promotion_code_for(offer);
            if code.is_none() {
                // The buyer qualifies but no promotion exists at Stripe yet:
                // the checkout goes ahead at full price rather than failing.
                warn!(
                    promotion = offer.as_str(),
                    "no Stripe promotion code configured for the offer; checkout at full price"
                );
            }
            code.map(str::to_owned)
        });

        let mut params = CheckoutParams {
            price_id: price_id.to_owned(),
            success_url: req.success_url.clone(),
            cancel_url: req.cancel_url.clone(),
            // The user's existing Stripe customer, so a returning
            // subscriber keeps one customer and one portal.
            customer_id: req.provider_customer_id.clone(),
            client_reference_id: Some(req.user_id.clone()),
            metadata,
            // Applied for the buyer, with no code to type: Stripe refuses
            // `allow_promotion_codes` beside it, and the default leaves
            // that off.
            promotion_code,
            ..CheckoutParams::default()
        };

        let first = self.client.create_checkout_session(&params).await;
        let session = match first {
            Err(err) if params.promotion_code.is_some() && is_invalid_request(&err) => {
                // The offer ends by its own expiry at Stripe, which then
                // refuses a session naming it: the buyer still checks out,
                // at full price.
                warn!(
                    error = %err,
                    "Stripe refused the checkout's promotion code; retrying at full price"
                );
                params.promotion_code = None;
                self.client.create_checkout_session(&params).await
            }
            outcome => outcome,
        }
        .map_err(map_stripe_err)?;

        Ok(CheckoutResponse {
            checkout_url: session.url,
        })
    }

    async fn open_portal(&self, req: &PortalRequest) -> AppResult<PortalResponse> {
        let session = self
            .client
            .create_portal_session(&PortalParams {
                customer_id: req.provider_customer_id.clone(),
                return_url: req.return_url.clone(),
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

        normalize_event(event, &self.prices)
    }

    async fn list_invoices(&self, provider_customer_id: &str) -> AppResult<Vec<Invoice>> {
        let invoices = self
            .client
            .list_invoices(provider_customer_id)
            .await
            .map_err(map_stripe_err)?;

        Ok(invoices.into_iter().map(map_invoice).collect())
    }

    async fn set_extra_athletes(&self, req: &ExtraAthletesRequest) -> AppResult<()> {
        let change = self
            .client
            .set_price_quantity(
                &req.provider_subscription_id,
                &self.prices.professional_extra_athlete,
                req.quantity,
            )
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
}

/// Whether Stripe refused a request as invalid (a 400 `invalid_request_error`),
/// such as a session naming an expired or inactive promotion code.
fn is_invalid_request(err: &StripeError) -> bool {
    matches!(
        err,
        StripeError::Api { status: 400, error_type, .. } if error_type == "invalid_request_error"
    )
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

/// Translate a verified [`StripeEvent`] into the trait's [`EventEnvelope`],
/// reading a subscription's tier from the prices it bills through `prices`.
///
/// Subscription events become `SubscriptionUpserted` (or `SubscriptionCanceled`
/// for `customer.subscription.deleted`), a failed invoice with a subscription id
/// becomes `PaymentFailed`, and everything else is `Ignored`. Private, so the
/// only way in is `parse_webhook`, which verifies the signature first.
///
/// # Errors
///
/// Invalid input when the event's `created` time is not a representable
/// instant: without it the event cannot be ordered against the others.
fn normalize_event(event: StripeEvent, prices: &StripePriceConfig) -> AppResult<EventEnvelope> {
    let occurred_at = unix_to_datetime(event.created).ok_or_else(|| {
        AppError::invalid_input(format!(
            "Stripe event {} has an invalid created time {}",
            event.id, event.created
        ))
    })?;
    let billing_event = match (&event.event_type, event.data) {
        (event_type, StripeEventData::Subscription(sub))
            if event_type == "customer.subscription.deleted" =>
        {
            BillingEvent::SubscriptionCanceled {
                provider_subscription_id: sub.subscription_id,
                canceled_at: sub.canceled_at.and_then(unix_to_datetime),
            }
        }
        (_, StripeEventData::Subscription(sub)) => {
            BillingEvent::SubscriptionUpserted(Box::new(subscription_payload(*sub, prices)))
        }
        (_, StripeEventData::InvoicePaymentFailed { subscription_id }) => {
            subscription_id.map_or(BillingEvent::Ignored, |id| BillingEvent::PaymentFailed {
                provider_subscription_id: id,
            })
        }
        (_, StripeEventData::Other(_)) => BillingEvent::Ignored,
    };

    Ok(EventEnvelope {
        event_id: event.id,
        event_type: event.event_type,
        event: billing_event,
        occurred_at,
    })
}

/// Build a [`SubscriptionEventPayload`] from a parsed Stripe subscription.
///
/// The tier is the one the subscription's own prices sell: the metadata
/// written at checkout still names the first plan after a change in the
/// Billing Portal. The metadata's tier is read only when no line item bills a
/// configured plan price, and `starter` when neither names one.
fn subscription_payload(
    sub: SubscriptionEvent,
    prices: &StripePriceConfig,
) -> SubscriptionEventPayload {
    let tenant_id = sub
        .metadata
        .get(META_TENANT_ID)
        .cloned()
        .unwrap_or_default();
    let user_id = sub.metadata.get(META_USER_ID).cloned().unwrap_or_default();
    let plan_tier = sub
        .items
        .iter()
        .find_map(|item| prices.tier_for_price(&item.price_id))
        .map(str::to_owned)
        .or_else(|| sub.metadata.get(META_PLAN_TIER).cloned())
        .unwrap_or_else(|| "starter".to_owned());

    let metadata = serde_json::to_value(&sub.metadata).ok();

    SubscriptionEventPayload {
        provider_customer_id: sub.customer_id,
        provider_subscription_id: Some(sub.subscription_id),
        tenant_id,
        user_id,
        plan_tier,
        status: sub.status,
        current_period_start: sub.current_period_start.and_then(unix_to_datetime),
        current_period_end: sub.current_period_end.and_then(unix_to_datetime),
        cancel_at_period_end: sub.cancel_at_period_end,
        canceled_at: sub.canceled_at.and_then(unix_to_datetime),
        trial_end: sub.trial_end.and_then(unix_to_datetime),
        metadata,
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
