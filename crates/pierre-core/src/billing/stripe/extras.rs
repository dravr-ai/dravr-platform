// ABOUTME: Extra replies at Stripe — their own metered subscription, a seat's metered line, meter events and the meter's count
// ABOUTME: Maps every Stripe error of an opening onto one outcome: unknown, refused for good, or retried under a new decision
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Extra replies at Stripe
//!
//! A Plus or Pro payer's extra replies bill on a monthly metered subscription
//! of their own, marked [`KIND_EXTRAS`], in the plan's currency and on the
//! plan's payment method. A coach's bill as a metered line of the seat. Each
//! reply is one meter event whose identifier is the reply's turn: Stripe
//! counts the first and refuses a repeat, which reads as reported.

use std::collections::HashMap;

use dravr_stripe::{
    MeterEventParams, MeterUsageParams, MeteredSubscriptionParams, StripeError, SubscriptionEvent,
    SubscriptionLine,
};
use dravr_tronc::dates::Timestamp;
use tracing::{error, info, warn};
use uuid::Uuid;

use super::{
    is_extras, map_stripe_err, unix_to_datetime, StripeProvider, KIND_EXTRAS, META_CATALOGUE,
    META_KIND, META_TENANT_ID, META_USER_ID,
};
use crate::billing::prices::CatalogueProduct;
use crate::billing::stripe_prices::stripe_refused;
use crate::billing::{
    usage_minute, BillingEvent, ExtrasClosed, ExtrasOpened, ExtrasOpening, ExtrasRefusal,
    ExtrasSubscription, SeatExtras,
};
use crate::errors::{AppError, AppResult};
use crate::models::SubscriptionStatus;

/// The largest count an `f64` holds exactly (2^53).
const LARGEST_EXACT_COUNT: f64 = 9_007_199_254_740_992.0;

/// How far from a whole number a meter's sum may be and still be one.
const WHOLE_UNIT_TOLERANCE: f64 = 1e-6;

impl StripeProvider {
    /// Open the payer's extra replies on a subscription of their own.
    ///
    /// # Errors
    ///
    /// Returns an error when the outcome is unknown: the price list did not
    /// read, or Stripe did not answer or answered something unreadable.
    pub(super) async fn open_own_extras(&self, req: &ExtrasOpening) -> AppResult<ExtrasOpened> {
        let priced = self.prices.current().await?;
        if let Some(refused) = not_an_extras_price(
            priced.book.price(&req.price_key).map(|price| price.product),
            &req.price_key,
        ) {
            return Ok(refused);
        }
        let price_id = priced.id(&req.price_key)?.to_owned();
        let live = match self
            .client
            .list_live_subscriptions(&req.provider_customer_id)
            .await
        {
            Ok(live) => live,
            Err(err) => return open_outcome(err),
        };
        let Some(plan) = live
            .iter()
            .find(|sub| sub.subscription_id == req.plan_subscription_id && !is_extras(sub))
        else {
            return Ok(ExtrasOpened::Refused {
                reason: format!(
                    "plan subscription {} is not live at Stripe",
                    req.plan_subscription_id
                ),
                cause: ExtrasRefusal::Other,
            });
        };
        let params = MeteredSubscriptionParams {
            customer_id: req.provider_customer_id.clone(),
            price_id,
            metadata: HashMap::from([
                (META_TENANT_ID.to_owned(), req.tenant_id.clone()),
                (META_USER_ID.to_owned(), req.user_id.clone()),
                (META_KIND.to_owned(), KIND_EXTRAS.to_owned()),
            ]),
            currency: plan.currency.clone(),
            default_payment_method: plan.default_payment_method.clone(),
            automatic_tax: true,
            idempotency_key: format!("extras-open-{}", req.decision_id),
        };
        match self.client.create_metered_subscription(&params).await {
            Ok(sub) => {
                // Stripe object ids only — nothing secret.
                info!(
                    provider_subscription_id = %sub.subscription_id,
                    plan_subscription_id = %req.plan_subscription_id,
                    "extra replies open on their own Stripe subscription"
                );
                Ok(ExtrasOpened::Open(self.extras_subscription(&sub)))
            }
            Err(err) => open_outcome(err),
        }
    }

    /// Add the extra reply price to the coach's seat.
    ///
    /// # Errors
    ///
    /// Returns an error when the outcome is unknown, as
    /// [`Self::open_own_extras`] does.
    pub(super) async fn add_extras_to_seat(&self, req: &SeatExtras) -> AppResult<ExtrasOpened> {
        let priced = self.prices.current().await?;
        if let Some(refused) = not_an_extras_price(
            priced.book.price(&req.price_key).map(|price| price.product),
            &req.price_key,
        ) {
            return Ok(refused);
        }
        let price_id = priced.id(&req.price_key)?;
        let key = format!("extras-seat-{}", req.decision_id);
        if let Err(err) = self
            .client
            .add_metered_price(&req.provider_subscription_id, price_id, &key)
            .await
        {
            return open_outcome(err);
        }
        let live = match self
            .client
            .list_live_subscriptions(&req.provider_customer_id)
            .await
        {
            Ok(live) => live,
            Err(err) => return open_outcome(err),
        };
        Ok(live
            .iter()
            .find(|sub| sub.subscription_id == req.provider_subscription_id)
            .map_or_else(
                || ExtrasOpened::Refused {
                    reason: format!(
                        "seat subscription {} is no longer live at Stripe",
                        req.provider_subscription_id
                    ),
                    cause: ExtrasRefusal::Other,
                },
                |seat| ExtrasOpened::Open(self.extras_subscription(seat)),
            ))
    }

    /// End a subscription that bills only extra replies, invoicing its usage.
    ///
    /// Stripe returns one that is over already as it stands, so the answer
    /// is read: canceled before this call, it was over already.
    ///
    /// # Errors
    ///
    /// Returns an external-service error when Stripe does not end it, or when
    /// the subscription bills anything by quantity and so is never ended here.
    pub(super) async fn close_own_extras(
        &self,
        provider_subscription_id: &str,
    ) -> AppResult<ExtrasClosed> {
        let asked = Timestamp::now();
        let closed = self
            .client
            .cancel_metered_subscription(provider_subscription_id)
            .await
            .map_err(map_stripe_err)?;
        info!(
            provider_subscription_id,
            status = %closed.status,
            "extra replies subscription ended at Stripe"
        );
        Ok(what_closed(&closed, asked))
    }

    /// The customer's live subscriptions marked [`KIND_EXTRAS`].
    ///
    /// # Errors
    ///
    /// Returns an external-service error when Stripe does not list them.
    pub(super) async fn live_own_extras(
        &self,
        provider_customer_id: &str,
    ) -> AppResult<Vec<ExtrasSubscription>> {
        let live = self
            .client
            .list_live_subscriptions(provider_customer_id)
            .await
            .map_err(map_stripe_err)?;
        Ok(live
            .iter()
            .filter(|sub| is_extras(sub))
            .map(|sub| self.extras_subscription(sub))
            .collect())
    }

    /// Report one extra reply to the catalogue's meter, stamped with its
    /// delivery so it lands on the invoice of the period it was sold in.
    ///
    /// A report Stripe refuses because it holds an event under the turn's
    /// identifier already is the reply reported: that earlier event is the
    /// one Stripe counts, stamped with the same delivery.
    ///
    /// # Errors
    ///
    /// Returns an external-service error when Stripe does not record it.
    pub(super) async fn report_reply(
        &self,
        provider_customer_id: &str,
        turn_id: Uuid,
        delivered_at: Timestamp,
    ) -> AppResult<()> {
        let identifier = turn_id.to_string();
        let recorded = self
            .client
            .record_meter_event(&MeterEventParams {
                event_name: self.prices.meter_event_name().to_owned(),
                stripe_customer_id: provider_customer_id.to_owned(),
                value: 1,
                identifier: identifier.clone(),
                timestamp: Some(delivered_at.epoch_seconds()),
            })
            .await;
        match recorded {
            Ok(_) => Ok(()),
            // dravr-stripe returns this only for the identifier sent: Stripe
            // holds the unit already, from a report whose answer was lost.
            Err(StripeError::IdentifierAlreadyUsed { .. }) => {
                info!(
                    identifier = %identifier,
                    "Stripe holds this extra reply's meter event already; the earlier report counts"
                );
                Ok(())
            }
            Err(err) => Err(map_stripe_err(err)),
        }
    }

    /// What the meter counted for the customer between `from` and `to`, each
    /// taken down to its minute.
    ///
    /// # Errors
    ///
    /// Returns an error when the price list or the meter does not read, or
    /// the meter's sum is not a whole count.
    pub(super) async fn replies_counted(
        &self,
        provider_customer_id: &str,
        from: Timestamp,
        to: Timestamp,
    ) -> AppResult<u64> {
        let start_time = whole_minute(from);
        let end_time = whole_minute(to);
        if start_time >= end_time {
            return Ok(0);
        }
        let priced = self.prices.current().await?;
        let summary = self
            .client
            .meter_usage(&MeterUsageParams {
                meter_id: priced.meter_id.clone(),
                stripe_customer_id: provider_customer_id.to_owned(),
                start_time,
                end_time,
            })
            .await
            .map_err(map_stripe_err)?;
        summary.map_or(Ok(0), |summary| whole_units(summary.aggregated_value))
    }

    /// What a `customer.subscription.*` event of an extras subscription
    /// says. An ended one is `canceled`, whatever else the event carries.
    pub(super) fn extras_change(
        &self,
        event_type: &str,
        sub: &SubscriptionEvent,
        user_id: &str,
    ) -> BillingEvent {
        let mut now = self.extras_subscription(sub);
        if event_type == "customer.subscription.deleted" {
            SubscriptionStatus::Canceled
                .as_str()
                .clone_into(&mut now.status);
        }
        BillingEvent::ExtrasChanged {
            provider_subscription_id: now.provider_subscription_id,
            provider_customer_id: sub.customer_id.clone(),
            user_id: user_id.to_owned(),
            status: now.status,
            price_key: now.price_key,
            current_period_start: now.current_period_start,
            current_period_end: now.current_period_end,
        }
    }

    /// `sub` as it bills extra replies: the period is its extra reply
    /// line's, which on a seat can differ from the plan's.
    fn extras_subscription(&self, sub: &SubscriptionEvent) -> ExtrasSubscription {
        let line = sub
            .items
            .iter()
            .find(|line| self.line_product(line) == Some(CatalogueProduct::ExtraReplies));
        let starts = line
            .and_then(|line| line.current_period_start)
            .or(sub.current_period_start);
        let ends = line
            .and_then(|line| line.current_period_end)
            .or(sub.current_period_end);
        ExtrasSubscription {
            provider_subscription_id: sub.subscription_id.clone(),
            status: sub.status.clone(),
            price_key: line.and_then(|line| self.line_key(line)),
            current_period_start: starts.and_then(unix_to_datetime),
            current_period_end: ends.and_then(unix_to_datetime),
        }
    }

    /// The catalogue lookup key a line bills, read as [`Self::line_product`]
    /// reads its product.
    fn line_key(&self, line: &SubscriptionLine) -> Option<String> {
        [
            line.lookup_key.as_deref(),
            line.price_metadata.get(META_CATALOGUE).map(String::as_str),
        ]
        .into_iter()
        .flatten()
        .find(|key| self.prices.product(key).is_some())
        .map(str::to_owned)
    }
}

/// The refusal of an opening at `price_key`, which sells `product`, when it
/// is not an extra reply price.
fn not_an_extras_price(product: Option<CatalogueProduct>, price_key: &str) -> Option<ExtrasOpened> {
    if product == Some(CatalogueProduct::ExtraReplies) {
        return None;
    }
    error!(
        price_key,
        "extra replies were to open at a price the catalogue does not sell for them"
    );
    Some(ExtrasOpened::Refused {
        reason: format!("'{price_key}' is not an extra reply price"),
        cause: ExtrasRefusal::Other,
    })
}

/// What an opening Stripe answered with `err` did.
///
/// # Errors
///
/// Returns an error for an unknown outcome, retried under the same decision.
fn open_outcome(err: StripeError) -> AppResult<ExtrasOpened> {
    let reason = err.to_string();
    let refused = stripe_refused(&err);
    match err {
        err @ (StripeError::Transport(_) | StripeError::Decode(_)) => Err(map_stripe_err(err)),
        StripeError::Api { .. } => Ok(if refused {
            ExtrasOpened::Refused {
                reason,
                cause: ExtrasRefusal::Other,
            }
        } else {
            ExtrasOpened::RetryNewDecision { reason }
        }),
        StripeError::StaleReplay(_) => Ok(ExtrasOpened::RetryNewDecision { reason }),
        StripeError::MeterAlreadyBilled { .. } => {
            warn!(
                error = %reason,
                "extra replies were not opened: the customer pays for the meter already"
            );
            Ok(ExtrasOpened::Refused {
                reason,
                cause: ExtrasRefusal::MeterInUse,
            })
        }
        StripeError::NoPaymentMethod { .. } => Ok(ExtrasOpened::Refused {
            reason,
            cause: ExtrasRefusal::NoPaymentMethod,
        }),
        StripeError::InvalidRequest(_) => {
            error!(
                error = %reason,
                "extra replies were not opened: the request is wrong for the Stripe account"
            );
            Ok(ExtrasOpened::Refused {
                reason,
                cause: ExtrasRefusal::Other,
            })
        }
        err @ (StripeError::SignatureVerification(_)
        | StripeError::InvalidPayload(_)
        | StripeError::IdentifierAlreadyUsed { .. }) => {
            error!(
                error = %reason,
                "an extra replies opening answered with an error only another call gives"
            );
            Err(map_stripe_err(err))
        }
    }
}

/// What a close Stripe answered with `closed`, asked at `asked`, did.
///
/// An ended subscription that ended before the second the call was asked in
/// was over already. Stripe's clock is its own: an end this call made can
/// read a second or so early, which the caller's clock skew margin covers.
/// An ended one with no end time is taken as ended now: Stripe sets one on
/// every cancel.
fn what_closed(closed: &SubscriptionEvent, asked: Timestamp) -> ExtrasClosed {
    let over = closed
        .status
        .parse::<SubscriptionStatus>()
        .is_ok_and(SubscriptionStatus::is_over);
    if !over {
        return ExtrasClosed::EndedNow;
    }
    ended_when(closed)
        .filter(|ended| *ended < asked.trunc_subsecs(0))
        .map_or(ExtrasClosed::EndedNow, |ended_at| {
            ExtrasClosed::AlreadyOver { ended_at }
        })
}

/// When the ended subscription `closed` ended, by Stripe's clock.
///
/// Stripe's `ended_at` says so. Without it, one set to end at its period's
/// end ended with that period: its `canceled_at` is when the end was asked
/// for, which can be weeks earlier (measured on test clocks, 2026-12-17), and
/// any other ended at `canceled_at`.
fn ended_when(closed: &SubscriptionEvent) -> Option<Timestamp> {
    let ended = if closed.ended_at.is_some() {
        closed.ended_at
    } else if closed.cancel_at_period_end {
        closed
            .items
            .iter()
            .filter_map(|line| line.current_period_end)
            .max()
            .or(closed.current_period_end)
    } else {
        closed.canceled_at
    };
    ended.and_then(unix_to_datetime)
}

/// `at` taken down to its minute, in Unix seconds: Stripe reads a meter
/// usage range on whole minutes.
fn whole_minute(at: Timestamp) -> i64 {
    usage_minute(at).epoch_seconds()
}

/// The count a meter's `sum` stands for.
///
/// # Errors
///
/// Returns an external-service error for a sum that is negative, not a whole
/// number, or too large to be one exactly.
fn whole_units(sum: f64) -> AppResult<u64> {
    let rounded = sum.round();
    if !sum.is_finite()
        || rounded < 0.0
        || rounded > LARGEST_EXACT_COUNT
        || (sum - rounded).abs() > WHOLE_UNIT_TOLERANCE
    {
        return Err(AppError::external_service(
            "Stripe",
            format!("the extra replies meter summed {sum}, which is no count of replies"),
        ));
    }
    Ok(rounded as u64)
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Elapsed;

    use super::*;

    fn api(status: u16) -> StripeError {
        StripeError::Api {
            status,
            error_type: "invalid_request_error".to_owned(),
            message: "said by the test".to_owned(),
        }
    }

    /// Which outcome an opening's error is: `unknown` for an `Err`, else the
    /// variant's name.
    fn outcome(err: StripeError) -> &'static str {
        match open_outcome(err) {
            Err(_) => "unknown",
            Ok(ExtrasOpened::Open(_)) => "open",
            Ok(ExtrasOpened::Refused {
                cause: ExtrasRefusal::Other,
                ..
            }) => "refused",
            Ok(ExtrasOpened::Refused {
                cause: ExtrasRefusal::MeterInUse,
                ..
            }) => "refused_meter_in_use",
            Ok(ExtrasOpened::Refused {
                cause: ExtrasRefusal::NoPaymentMethod,
                ..
            }) => "refused_no_payment_method",
            Ok(ExtrasOpened::RetryNewDecision { .. }) => "retry_new_decision",
        }
    }

    #[test]
    fn every_stripe_error_maps_to_one_open_outcome() {
        for (err, expected) in [
            (StripeError::Transport("timed out".to_owned()), "unknown"),
            (StripeError::Decode("truncated".to_owned()), "unknown"),
            (api(429), "retry_new_decision"),
            (api(500), "retry_new_decision"),
            (api(503), "retry_new_decision"),
            (api(400), "refused"),
            (api(402), "refused"),
            (api(404), "refused"),
            (
                StripeError::StaleReplay("sub_gone".to_owned()),
                "retry_new_decision",
            ),
            (
                StripeError::MeterAlreadyBilled {
                    meter: "mtr_replies".to_owned(),
                    subscription_id: "sub_other".to_owned(),
                    price_id: "price_other".to_owned(),
                },
                "refused_meter_in_use",
            ),
            (
                StripeError::InvalidRequest("price bills no meter".to_owned()),
                "refused",
            ),
            (
                StripeError::NoPaymentMethod {
                    customer_id: "cus_1".to_owned(),
                },
                "refused_no_payment_method",
            ),
            (
                StripeError::SignatureVerification("not a webhook".to_owned()),
                "unknown",
            ),
            (
                StripeError::InvalidPayload("not a webhook".to_owned()),
                "unknown",
            ),
            (
                StripeError::IdentifierAlreadyUsed {
                    identifier: "turn-1".to_owned(),
                },
                "unknown",
            ),
        ] {
            let said = err.to_string();
            assert_eq!(
                outcome(err),
                expected,
                "bug: {said} opens as another outcome"
            );
        }
    }

    #[test]
    fn a_meter_sum_is_a_whole_count_or_refused() {
        assert_eq!(whole_units(0.0).ok(), Some(0), "an empty meter counts none");
        assert_eq!(
            whole_units(42.000_000_1).ok(),
            Some(42),
            "a sum Stripe sends as a float is the count it stands for"
        );
        for sum in [-1.0, 2.5, f64::NAN, f64::INFINITY, 1e20] {
            assert!(
                whole_units(sum).is_err(),
                "bug: a meter sum of {sum} was taken for a count"
            );
        }
    }

    fn ended(status: &str, canceled_at: Option<i64>) -> SubscriptionEvent {
        SubscriptionEvent {
            subscription_id: "sub_extras".to_owned(),
            customer_id: "cus_1".to_owned(),
            status: status.to_owned(),
            current_period_start: None,
            current_period_end: None,
            cancel_at_period_end: false,
            canceled_at,
            ended_at: None,
            cancellation_reason: None,
            trial_end: None,
            currency: None,
            default_payment_method: None,
            metadata: HashMap::new(),
            items: Vec::new(),
        }
    }

    #[test]
    fn a_close_of_a_subscription_over_already_says_when_it_ended() {
        let asked = Timestamp::from_epoch_seconds(1_765_000_000).unwrap();
        let dunning = asked - Elapsed::hours(2);
        assert_eq!(
            what_closed(&ended("canceled", Some(dunning.epoch_seconds())), asked),
            ExtrasClosed::AlreadyOver { ended_at: dunning },
            "bug: a subscription Stripe's dunning ended reads as ended by our close"
        );
        assert_eq!(
            what_closed(&ended("canceled", Some(asked.epoch_seconds())), asked),
            ExtrasClosed::EndedNow,
            "bug: the cancel this call made reads as one before it"
        );
        assert_eq!(
            what_closed(&ended("active", Some(dunning.epoch_seconds())), asked),
            ExtrasClosed::EndedNow,
            "bug: a cancellation time on a live subscription reads as an end"
        );
    }

    #[test]
    fn a_subscription_set_to_end_with_its_period_ended_then_not_when_it_was_set() {
        let asked = Timestamp::from_epoch_seconds(1_765_000_000).unwrap();
        let set = asked - Elapsed::days(10);
        let at_period_end = |period_end: Timestamp| SubscriptionEvent {
            cancel_at_period_end: true,
            current_period_end: Some(period_end.epoch_seconds()),
            ..ended("canceled", Some(set.epoch_seconds()))
        };
        assert_eq!(
            what_closed(&at_period_end(asked + Elapsed::days(5)), asked),
            ExtrasClosed::EndedNow,
            "bug: our close of a subscription set to end with its period reads as an end \
             before it, dated when the end was set"
        );
        let period_end = asked - Elapsed::hours(1);
        assert_eq!(
            what_closed(&at_period_end(period_end), asked),
            ExtrasClosed::AlreadyOver {
                ended_at: period_end
            },
            "bug: a subscription that ended with its period is dated when its end was set"
        );
    }

    #[test]
    fn a_subscription_dunning_ended_before_its_period_end_ended_when_stripe_says() {
        let asked = Timestamp::from_epoch_seconds(1_765_000_000).unwrap();
        let dunning = asked - Elapsed::days(3);
        let set_to_end_then_dunned = SubscriptionEvent {
            cancel_at_period_end: true,
            current_period_end: Some((asked + Elapsed::days(5)).epoch_seconds()),
            ended_at: Some(dunning.epoch_seconds()),
            cancellation_reason: Some("payment_failed".to_owned()),
            ..ended(
                "canceled",
                Some((asked - Elapsed::days(10)).epoch_seconds()),
            )
        };
        assert_eq!(
            what_closed(&set_to_end_then_dunned, asked),
            ExtrasClosed::AlreadyOver { ended_at: dunning },
            "bug: a subscription set to end with its period, ended early by dunning, \
             reads as ended by our close, which keeps the opt-in on a failed card"
        );
    }

    #[test]
    fn a_usage_range_is_read_on_whole_minutes() {
        let at = Timestamp::from_epoch_seconds(1_765_000_059).unwrap();
        assert_eq!(
            whole_minute(at),
            1_765_000_020,
            "bug: the range is not on the minute it falls in"
        );
    }
}
