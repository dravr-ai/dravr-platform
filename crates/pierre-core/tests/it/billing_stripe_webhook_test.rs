// ABOUTME: Signed Stripe webhooks become the platform's billing events
// ABOUTME: The tier is the price billed, the period is the plan line's, and what this platform did not sell is ignored

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Stripe event normalization for the `billing-stripe` provider.
#![allow(missing_docs, clippy::unwrap_used)]

use std::collections::HashMap;

use dravr_tronc::dates::Timestamp;
use hmac::{Hmac, Mac};
use pierre_core::billing::{
    BillingEvent, BillingProvider, EventEnvelope, SubscriptionEventPayload, WebhookPayload,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::UserTier;
use serde_json::{json, Value};
use sha2::Sha256;

use crate::stripe_stub::{provider_at, NOWHERE, WEBHOOK_SECRET};

/// The `Stripe-Signature` header Stripe would send for `body` right now:
/// HMAC-SHA256 over `"{t}.{body}"` with the webhook secret, hex-encoded.
fn sign(body: &[u8]) -> String {
    let timestamp = Timestamp::now().epoch_seconds();
    let mut mac = Hmac::<Sha256>::new_from_slice(WEBHOOK_SECRET.as_bytes()).unwrap();
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!(
        "t={timestamp},v1={}",
        hex::encode(mac.finalize().into_bytes())
    )
}

/// Deliver `event` as a correctly signed webhook: normalization is reachable
/// only through `parse_webhook`, which verifies the signature first.
async fn deliver(event: &Value) -> EventEnvelope {
    let body = serde_json::to_vec(event).unwrap();
    let headers = HashMap::from([("stripe-signature".to_owned(), sign(&body))]);
    provider_at(NOWHERE, None)
        .parse_webhook(WebhookPayload {
            headers: &headers,
            body: &body,
        })
        .await
        .unwrap()
}

/// When every fixture event was created, by Stripe's clock (Unix seconds).
const EVENT_CREATED: i64 = 1_700_000_100;

fn subscription_event(id: &str, event_type: &str, status: &str) -> Value {
    json!({
        "id": id,
        "type": event_type,
        "created": EVENT_CREATED,
        "data": { "object": {
            "id": "sub_1",
            "customer": "cus_1",
            "status": status,
            "current_period_start": 1_700_000_000,
            "current_period_end": 1_702_592_000,
            "cancel_at_period_end": false,
            "metadata": {
                "tenant_id": "ten-1",
                "user_id": "user-1",
                "plan_tier": "professional"
            }
        }}
    })
}

#[tokio::test]
async fn normalize_subscription_created_maps_to_upserted() {
    let envelope = deliver(&subscription_event(
        "evt_1",
        "customer.subscription.created",
        "active",
    ))
    .await;
    assert_eq!(envelope.event_id, "evt_1");
    assert_eq!(
        envelope.occurred_at.epoch_seconds(),
        EVENT_CREATED,
        "the envelope is ordered by the event's own created time"
    );
    let BillingEvent::SubscriptionUpserted(payload) = envelope.event else {
        unreachable!("expected SubscriptionUpserted")
    };
    assert_eq!(payload.tenant_id, "ten-1");
    assert_eq!(payload.user_id, "user-1");
    assert_eq!(payload.purchased_tier, Some(UserTier::Professional));
    assert_eq!(payload.status, "active");
    assert_eq!(payload.provider_customer_id, "cus_1");
    assert_eq!(payload.provider_subscription_id.as_deref(), Some("sub_1"));
    assert!(payload.current_period_end.is_some());
}

#[tokio::test]
async fn normalize_subscription_deleted_maps_to_canceled() {
    let envelope = deliver(&subscription_event(
        "evt_2",
        "customer.subscription.deleted",
        "canceled",
    ))
    .await;
    let BillingEvent::SubscriptionCanceled {
        provider_subscription_id,
        user_id,
        ..
    } = envelope.event
    else {
        unreachable!("expected SubscriptionCanceled")
    };
    assert_eq!(provider_subscription_id, "sub_1");
    assert_eq!(user_id, "user-1");
}

#[tokio::test]
async fn normalize_invoice_payment_failed_maps_to_payment_failed() {
    let envelope = deliver(&json!({
        "id": "evt_3",
        "type": "invoice.payment_failed",
        "created": EVENT_CREATED,
        "data": { "object": { "id": "in_1", "subscription": "sub_9" } }
    }))
    .await;
    let BillingEvent::PaymentFailed {
        provider_subscription_id,
    } = envelope.event
    else {
        unreachable!("expected PaymentFailed")
    };
    assert_eq!(provider_subscription_id, "sub_9");
}

#[tokio::test]
async fn normalize_unknown_event_is_ignored() {
    let envelope = deliver(&json!({
        "id": "evt_4",
        "type": "charge.refunded",
        "created": EVENT_CREATED,
        "data": { "object": { "id": "ch_1" } }
    }))
    .await;
    assert!(matches!(envelope.event, BillingEvent::Ignored));
}

#[tokio::test]
async fn invoice_payment_failed_without_subscription_is_ignored() {
    let envelope = deliver(&json!({
        "id": "evt_5",
        "type": "invoice.payment_failed",
        "created": EVENT_CREATED,
        "data": { "object": { "id": "in_2" } }
    }))
    .await;
    assert!(matches!(envelope.event, BillingEvent::Ignored));
}

#[tokio::test]
async fn normalize_basil_invoice_payment_failed_reads_the_parent_subscription() {
    // From 2025-03-31.basil a failed invoice names its subscription under
    // parent.subscription_details, not invoice.subscription.
    let envelope = deliver(&json!({
        "id": "evt_basil_1",
        "type": "invoice.payment_failed",
        "created": EVENT_CREATED,
        "data": { "object": {
            "id": "in_basil",
            "parent": {
                "type": "subscription_details",
                "subscription_details": { "subscription": "sub_basil" }
            }
        }}
    }))
    .await;
    let BillingEvent::PaymentFailed {
        provider_subscription_id,
    } = envelope.event
    else {
        unreachable!("expected PaymentFailed")
    };
    assert_eq!(
        provider_subscription_id, "sub_basil",
        "bug: a basil failed invoice lost the subscription its parent names"
    );
}

/// One line of a subscription: what it bills, how, and from when.
fn line(lookup_key: Option<&str>, usage_type: &str, period_start: i64) -> Value {
    json!({
        "id": format!("si_{}_{usage_type}", lookup_key.unwrap_or("unknown")),
        "quantity": 1,
        "current_period_start": period_start,
        "current_period_end": period_start + 2_678_400,
        "price": {
            "id": format!("price_{}", lookup_key.unwrap_or("unknown")),
            "lookup_key": lookup_key,
            "recurring": { "interval": "month", "usage_type": usage_type }
        }
    })
}

/// A basil-shaped update of a subscription bought as a coach's plan, billing
/// `lines`, with `metadata` beside the buyer's.
async fn billing_lines(lines: Vec<Value>, metadata: &[(&str, &str)]) -> BillingEvent {
    let mut event = subscription_event("evt_basil_2", "customer.subscription.updated", "active");
    let object = &mut event["data"]["object"];
    object["items"] = json!({ "object": "list", "data": lines });
    for (key, value) in metadata {
        object["metadata"][*key] = json!(value);
    }
    deliver(&event).await.event
}

/// The payload of an event that changed a plan.
fn plan(event: BillingEvent) -> SubscriptionEventPayload {
    let BillingEvent::SubscriptionUpserted(payload) = event else {
        unreachable!("expected SubscriptionUpserted, got {event:?}")
    };
    *payload
}

#[tokio::test]
async fn a_plan_changed_in_the_portal_takes_the_tier_of_the_price_it_bills() {
    for (lookup_key, tier) in [
        ("athlete_plus_monthly", UserTier::AthletePlus),
        ("athlete_pro_monthly", UserTier::AthletePro),
        ("athlete_pro_annual", UserTier::AthletePro),
        ("coach_seat_monthly", UserTier::Professional),
    ] {
        let payload = plan(
            billing_lines(
                vec![line(Some(lookup_key), "licensed", 1_765_000_000)],
                &[("plan_tier", "athlete_plus")],
            )
            .await,
        );
        assert_eq!(
            payload.billed_tier,
            Some(tier),
            "bug: {lookup_key} gives another tier"
        );
        assert_eq!(
            payload.purchased_tier,
            Some(UserTier::AthletePlus),
            "bug: the plan bought first is lost"
        );
    }
}

#[tokio::test]
async fn a_subscriber_on_a_replaced_price_keeps_the_plan_it_sold() {
    // The lookup key has moved to the new price; the old one's metadata stays.
    let mut replaced = line(None, "licensed", 1_765_000_000);
    replaced["price"]["metadata"] = json!({ "dravr_catalogue": "athlete_pro_monthly" });
    let payload = plan(billing_lines(vec![replaced], &[("plan_tier", "athlete_plus")]).await);
    assert_eq!(
        payload.billed_tier,
        Some(UserTier::AthletePro),
        "bug: a price change took the plan from everyone already paying"
    );
}

#[tokio::test]
async fn the_tier_and_the_period_are_the_plan_lines_wherever_it_sits() {
    let payload = plan(
        billing_lines(
            vec![
                line(Some("reply_overage"), "metered", 1_764_000_000),
                line(
                    Some("coach_extra_athlete_monthly"),
                    "licensed",
                    1_764_500_000,
                ),
                line(Some("coach_seat_monthly"), "licensed", 1_765_000_000),
            ],
            &[],
        )
        .await,
    );
    assert_eq!(payload.billed_tier, Some(UserTier::Professional));
    assert_eq!(
        payload.current_period_start.map(Timestamp::epoch_seconds),
        Some(1_765_000_000),
        "bug: the period is another line's"
    );
    assert_eq!(
        payload.current_period_end.map(Timestamp::epoch_seconds),
        Some(1_767_678_400),
        "bug: the period end was not read from the plan's line"
    );
}

#[tokio::test]
async fn a_price_the_catalogue_does_not_know_bills_no_tier() {
    let payload = plan(billing_lines(vec![line(None, "licensed", 1_765_000_000)], &[]).await);
    assert_eq!(
        payload.billed_tier, None,
        "bug: an unknown price was taken for a plan"
    );
    assert_eq!(
        payload.purchased_tier,
        Some(UserTier::Professional),
        "bug: a subscription billing an unknown price lost the plan it was bought as"
    );

    let payload = plan(
        billing_lines(
            vec![line(None, "licensed", 1_765_000_000)],
            &[("plan_tier", "gold")],
        )
        .await,
    );
    assert_eq!(
        (payload.billed_tier, payload.purchased_tier),
        (None, None),
        "bug: a plan nobody sells was given a tier"
    );
}

/// The extras event `event` is, unpacked: status, lookup key and period.
fn extras(event: BillingEvent) -> (String, Option<String>, Option<i64>, Option<i64>) {
    let BillingEvent::ExtrasChanged {
        provider_subscription_id,
        provider_customer_id,
        user_id,
        status,
        price_key,
        current_period_start,
        current_period_end,
    } = event
    else {
        unreachable!("expected ExtrasChanged, got {event:?}")
    };
    assert_eq!(
        (
            provider_subscription_id.as_str(),
            provider_customer_id.as_str(),
            user_id.as_str()
        ),
        ("sub_1", "cus_1", "user-1"),
        "bug: an extras event names another subscription, customer or payer"
    );
    (
        status,
        price_key,
        current_period_start.map(Timestamp::epoch_seconds),
        current_period_end.map(Timestamp::epoch_seconds),
    )
}

#[tokio::test]
async fn an_extras_event_is_never_a_plan_event() {
    let marked = [("dravr_kind", "extras")];
    let event = billing_lines(
        vec![line(Some("reply_overage_plus"), "metered", 1_765_000_000)],
        &marked,
    )
    .await;
    assert_eq!(
        extras(event),
        (
            "active".to_owned(),
            Some("reply_overage_plus".to_owned()),
            Some(1_765_000_000),
            Some(1_767_678_400)
        ),
        "bug: an extras subscription was read as a plan, or lost its price or its period"
    );

    let mut ended = subscription_event("evt_x", "customer.subscription.deleted", "active");
    ended["data"]["object"]["metadata"]["dravr_kind"] = json!("extras");
    let (status, ..) = extras(deliver(&ended).await.event);
    assert_eq!(
        status, "canceled",
        "bug: the end of an extras subscription ends the plan, or reads as live"
    );
}

#[tokio::test]
async fn a_seat_with_a_metered_line_still_reads_as_the_coach_plan() {
    let mut metered = line(Some("reply_overage"), "metered", 1_764_000_000);
    metered["price"]["recurring"]["meter"] = json!("mtr_replies");
    let payload = plan(
        billing_lines(
            vec![
                metered,
                line(Some("coach_seat_monthly"), "licensed", 1_765_000_000),
            ],
            &[],
        )
        .await,
    );
    assert_eq!(
        payload.billed_tier,
        Some(UserTier::Professional),
        "bug: extra replies on a seat took the coach's plan away"
    );
    assert_eq!(
        payload.current_period_start.map(Timestamp::epoch_seconds),
        Some(1_765_000_000),
        "bug: the seat's period was read from its extra replies line"
    );
}

#[tokio::test]
async fn a_subscription_this_platform_did_not_sell_is_ignored() {
    for event_type in [
        "customer.subscription.created",
        "customer.subscription.updated",
        "customer.subscription.deleted",
    ] {
        let mut event = subscription_event("evt_foreign", event_type, "active");
        event["data"]["object"]["metadata"] = json!({});
        let outcome = deliver(&event).await.event;
        assert!(
            matches!(outcome, BillingEvent::Ignored),
            "bug: a foreign {event_type} was read as ours: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn a_pause_and_a_resume_carry_the_status_they_set() {
    for (event_type, status) in [
        ("customer.subscription.paused", "paused"),
        ("customer.subscription.resumed", "active"),
    ] {
        let payload = plan(
            deliver(&subscription_event("evt_pause", event_type, status))
                .await
                .event,
        );
        assert_eq!(payload.status, status, "bug: {event_type} lost its status");
    }
}

#[tokio::test]
async fn bad_webhook_signature_becomes_invalid_input() {
    let now = Timestamp::now().epoch_seconds();
    let mut headers = HashMap::new();
    headers.insert(
        "stripe-signature".to_owned(),
        format!("t={now},v1=00000000000000000000000000000000"),
    );
    let body =
        br#"{"id":"evt_forged","type":"customer.subscription.deleted","data":{"object":{}}}"#;
    let err = provider_at(NOWHERE, None)
        .parse_webhook(WebhookPayload {
            headers: &headers,
            body,
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(err.message.contains("signature verification failed"));
}
