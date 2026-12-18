// ABOUTME: In-tree DummyProvider for the BillingProvider trait — drives tests + local dev only
// ABOUTME: Returns deterministic example.test URLs and refuses every inbound webhook
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Dummy billing provider
//!
//! Reference impl of [`BillingProvider`] that returns deterministic,
//! example-domain URLs. Production binaries wire a real provider
//! (`dravr-stripe`, `dravr-revenuecat`, …) when its secrets are present;
//! this impl is what runs otherwise, so the platform compiles, tests run,
//! and local development works without a billing vendor configured.
//!
//! It has no signing secret, so it has no webhook it can verify — and a
//! webhook it cannot verify is one it must not apply. `parse_webhook`
//! refuses every body. The receiver at `/webhooks/{provider}` is mounted
//! whenever this provider is active, which includes any deployment whose
//! Stripe secrets are absent, and it writes `users.tier` and
//! `tenants.plan` for whatever ids the event names: until 2026-09-18 this
//! parser decoded an unsigned body straight into that write, so an
//! anonymous caller could set any user's tier (carnet#454). Tests that
//! need a billing event drive `dispatch_billing_event` directly.
//!
//! It sells no extra replies: there is no meter to report one to, so an
//! opening is refused for good and a report fails rather than say it was
//! counted.

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use uuid::Uuid;

use crate::billing::prices::PriceBook;
use crate::billing::{
    BillingProvider, CheckoutPromotion, CheckoutRequest, CheckoutResponse, EventEnvelope,
    ExtraAthletesRequest, ExtrasClosed, ExtrasOpened, ExtrasOpening, ExtrasRefusal,
    ExtrasSubscription, Invoice, LivePlan, PortalRequest, PortalResponse, ResumeResponse,
    SeatExtras, WebhookPayload,
};
use crate::errors::{AppError, AppResult};
use async_trait::async_trait;

/// Why the dummy provider refuses every extra reply.
const NO_EXTRAS: &str = "the dummy billing provider sells no extra replies";

/// Slug used for `/webhooks/dummy` and the `subscriptions.provider` column.
pub const DUMMY_PROVIDER_NAME: &str = "dummy";

/// Reference [`BillingProvider`] used in tests + local development.
///
/// Returns deterministic URLs under `https://example.test/...` so the
/// frontend redirect path can be observed end-to-end without hitting
/// any real billing API.
#[derive(Debug, Default, Clone)]
pub struct DummyProvider;

impl DummyProvider {
    /// Construct a fresh `DummyProvider`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl BillingProvider for DummyProvider {
    fn name(&self) -> &'static str {
        DUMMY_PROVIDER_NAME
    }

    /// The catalogue as it is written: the plans a real provider sells.
    async fn prices(&self) -> AppResult<Arc<PriceBook>> {
        PriceBook::catalogue().map(Arc::new)
    }

    /// No vendor stands behind this provider, so no customer of it is ever
    /// billed.
    async fn live_plans(&self, _provider_customer_id: &str) -> AppResult<Vec<LivePlan>> {
        Ok(Vec::new())
    }

    async fn resume(&self, _provider_subscription_id: &str) -> AppResult<ResumeResponse> {
        Err(AppError::invalid_input(
            "the dummy billing provider holds no subscription to resume",
        ))
    }

    async fn start_checkout(&self, req: &CheckoutRequest) -> AppResult<CheckoutResponse> {
        PriceBook::catalogue()?.plan_price(&req.tier, req.interval)?;
        // The reused customer rides on the URL so a test can see which
        // customer a checkout would bill.
        let customer = req
            .provider_customer_id
            .as_deref()
            .map_or_else(String::new, |id| format!("&customer={id}"));
        // So does the offer, so a test can see which one the platform chose.
        let promotion = req.promotion.map_or_else(String::new, |offer| {
            let discount = match offer {
                CheckoutPromotion::FoundingAthlete(discount) => format!(
                    "&percent_off={}&months={}",
                    discount.percent_off, discount.months
                ),
                CheckoutPromotion::FoundingCoach => String::new(),
            };
            format!("&promotion={}{discount}", offer.as_str())
        });
        let trial = req
            .trial_days
            .map_or_else(String::new, |days| format!("&trial_days={days}"));
        Ok(CheckoutResponse {
            checkout_url: format!(
                "https://example.test/checkout?tier={}&interval={}&currency={}&tenant={}&user={}\
                 {customer}{promotion}{trial}",
                req.tier.as_str(),
                req.interval,
                req.currency,
                req.tenant_id,
                req.user_id
            ),
        })
    }

    async fn open_portal(&self, req: &PortalRequest) -> AppResult<PortalResponse> {
        Ok(PortalResponse {
            portal_url: format!(
                "https://example.test/portal?customer={}",
                req.provider_customer_id
            ),
        })
    }

    async fn parse_webhook(&self, _payload: WebhookPayload<'_>) -> AppResult<EventEnvelope> {
        Err(AppError::auth_invalid(
            "the dummy billing provider verifies no webhook signature; inbound webhooks are refused",
        ))
    }

    async fn list_invoices(&self, _provider_customer_id: &str) -> AppResult<Vec<Invoice>> {
        Ok(Vec::new())
    }

    /// No billing vendor stands behind this provider, so there is no invoice
    /// for a per-athlete charge to land on: the call is accepted and nothing
    /// is billed, exactly as its checkout bills nothing.
    async fn set_extra_athletes(&self, _req: &ExtraAthletesRequest) -> AppResult<()> {
        Ok(())
    }

    async fn open_extras(&self, _req: &ExtrasOpening) -> AppResult<ExtrasOpened> {
        Ok(ExtrasOpened::Refused {
            reason: NO_EXTRAS.to_owned(),
            cause: ExtrasRefusal::Other,
        })
    }

    async fn add_seat_extras(&self, _req: &SeatExtras) -> AppResult<ExtrasOpened> {
        Ok(ExtrasOpened::Refused {
            reason: NO_EXTRAS.to_owned(),
            cause: ExtrasRefusal::Other,
        })
    }

    async fn close_extras(&self, _provider_subscription_id: &str) -> AppResult<ExtrasClosed> {
        Err(AppError::invalid_input(format!(
            "{NO_EXTRAS}, so it holds no extras subscription to close"
        )))
    }

    /// It never opens one, so no customer of it has one.
    async fn live_extras(&self, _provider_customer_id: &str) -> AppResult<Vec<ExtrasSubscription>> {
        Ok(Vec::new())
    }

    async fn report_extra_reply(
        &self,
        _provider_customer_id: &str,
        _turn_id: Uuid,
        _delivered_at: Timestamp,
    ) -> AppResult<()> {
        Err(AppError::invalid_input(format!(
            "{NO_EXTRAS}; it has no meter to report one to"
        )))
    }

    async fn extra_replies_counted(
        &self,
        _provider_customer_id: &str,
        _from: Timestamp,
        _to: Timestamp,
    ) -> AppResult<u64> {
        Err(AppError::invalid_input(format!(
            "{NO_EXTRAS}; it has no meter to count from"
        )))
    }
}
