// ABOUTME: Tests for the dummy billing provider
// ABOUTME: It sells the catalogue's plans through an example.test URL, and refuses an unsigned webhook

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Dummy billing provider behaviour behind the `billing` feature.
#![allow(missing_docs, clippy::unwrap_used)]

use std::collections::HashMap;

use dravr_tronc::dates::Timestamp;
use pierre_core::billing::dummy::DummyProvider;
use pierre_core::billing::prices::{BillingInterval, PriceBook};
use pierre_core::billing::{
    BillingProvider, CheckoutPromotion, CheckoutRequest, ExtrasOpened, ExtrasOpening, SeatExtras,
    WebhookPayload,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::UserTier;
use uuid::Uuid;

fn checkout(tier: UserTier) -> CheckoutRequest {
    CheckoutRequest {
        tier,
        interval: BillingInterval::Month,
        currency: "usd".into(),
        tenant_id: "ten-1".into(),
        user_id: "user-1".into(),
        success_url: "https://app.example/billing?ok".into(),
        cancel_url: "https://app.example/billing?cancel".into(),
        provider_customer_id: None,
        ended_subscription_id: None,
        customer_email: None,
        locale: "en".into(),
        trial_days: None,
        promotion: None,
    }
}

#[tokio::test]
async fn checkout_returns_an_example_test_url_naming_the_purchase() {
    let request = CheckoutRequest {
        trial_days: Some(60),
        promotion: Some(CheckoutPromotion::FoundingCoach),
        ..checkout(UserTier::Professional)
    };
    let resp = DummyProvider::new().start_checkout(&request).await.unwrap();
    assert_eq!(
        resp.checkout_url,
        "https://example.test/checkout?tier=professional&interval=month&currency=usd\
         &tenant=ten-1&user=user-1&promotion=foundingcoach&trial_days=60"
    );
}

#[tokio::test]
async fn it_sells_what_the_catalogue_sells() {
    let p = DummyProvider::new();
    assert_eq!(*p.prices().await.unwrap(), PriceBook::catalogue().unwrap());
    let err = p
        .start_checkout(&checkout(UserTier::Enterprise))
        .await
        .unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::InvalidInput,
        "bug: a plan with no price checks out: {err:?}"
    );
}

#[tokio::test]
async fn parse_webhook_refuses_an_unsigned_upsert() {
    let p = DummyProvider::new();
    let body = br#"{
        "id": "evt_1",
        "type": "subscription.upserted",
        "data": {
            "provider_customer_id": "cus_1",
            "tenant_id": "11111111-1111-1111-1111-111111111111",
            "user_id": "22222222-2222-2222-2222-222222222222",
            "plan_tier": "professional",
            "status": "active"
        }
    }"#;
    let headers = HashMap::new();
    let err = p
        .parse_webhook(WebhookPayload {
            headers: &headers,
            body,
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::AuthInvalid);
}

#[tokio::test]
async fn it_sells_no_extra_replies_and_never_says_one_was_counted() {
    let p = DummyProvider::new();
    let opening = ExtrasOpening {
        provider_customer_id: "cus_1".into(),
        plan_subscription_id: "sub_1".into(),
        price_key: "reply_overage_plus".into(),
        tenant_id: "ten-1".into(),
        user_id: "user-1".into(),
        decision_id: "decision-1".into(),
    };
    let seat = SeatExtras {
        provider_customer_id: "cus_1".into(),
        provider_subscription_id: "sub_1".into(),
        price_key: "reply_overage".into(),
        decision_id: "decision-1".into(),
    };
    for opened in [
        p.open_extras(&opening).await.unwrap(),
        p.add_seat_extras(&seat).await.unwrap(),
    ] {
        assert!(
            matches!(opened, ExtrasOpened::Refused { .. }),
            "bug: the dummy provider opened extra replies nobody bills: {opened:?}"
        );
    }
    assert!(
        p.live_extras("cus_1").await.unwrap().is_empty(),
        "bug: the dummy provider lists an extras subscription it never opened"
    );
    let now = Timestamp::now();
    let refusals = [
        p.report_extra_reply("cus_1", Uuid::new_v4(), now)
            .await
            .expect_err("bug: the dummy provider says an extra reply was recorded"),
        p.extra_replies_counted("cus_1", now, now)
            .await
            .expect_err("bug: the dummy provider reports a count from a meter it does not have"),
        p.close_extras("sub_1")
            .await
            .expect_err("bug: the dummy provider says it closed a subscription it never held"),
    ];
    for err in refusals {
        assert_eq!(
            err.code,
            ErrorCode::InvalidInput,
            "bug: the dummy provider's refusal reads as a fault, not as a request it cannot serve: {err:?}"
        );
    }
}
