// ABOUTME: What the Stripe adapter asks Stripe for — checkout sessions, live plans, a resume, the per-athlete line
// ABOUTME: Each test reads the raw request a local stand-in received

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The requests of the `billing-stripe` provider.
#![allow(missing_docs, clippy::unwrap_used)]

use pierre_core::billing::prices::BillingInterval;
use pierre_core::billing::{
    BillingProvider, CheckoutPromotion, CheckoutRequest, ExtraAthletesRequest, PortalRequest,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::{PercentDiscount, UserTier};
use serde_json::{json, Value};

use crate::stripe_stub::{
    catalogue_prices, price_id, price_list as list, provider_at, StripeStub, NOWHERE,
};

fn checkout(tier: UserTier) -> CheckoutRequest {
    CheckoutRequest {
        tier,
        interval: BillingInterval::Month,
        currency: "cad".to_owned(),
        tenant_id: "ten-1".to_owned(),
        user_id: "user-1".to_owned(),
        success_url: "https://app.test/ok".to_owned(),
        cancel_url: "https://app.test/cancel".to_owned(),
        provider_customer_id: None,
        ended_subscription_id: None,
        customer_email: Some("runner@example.test".to_owned()),
        locale: "fr".to_owned(),
        trial_days: None,
        promotion: None,
    }
}

fn session() -> (u16, Value) {
    (
        200,
        json!({ "id": "cs_1", "url": "https://checkout.test/cs_1" }),
    )
}

/// A 400 Stripe answers to a request it finds invalid.
fn refusal(message: &str) -> (u16, Value) {
    (
        400,
        json!({ "error": { "type": "invalid_request_error", "message": message } }),
    )
}

/// The posted form of `request`, percent-decoded, one `key=value` per entry.
fn form(request: &str) -> Vec<String> {
    let body = request.split("\r\n\r\n").nth(1).unwrap();
    body.split('&')
        .map(|pair| {
            percent_encoding::percent_decode_str(&pair.replace('+', " "))
                .decode_utf8()
                .unwrap()
                .into_owned()
        })
        .collect()
}

/// Assert `request` posts every one of `entries`.
fn assert_posts(request: &str, entries: &[&str]) {
    let posted = form(request);
    for entry in entries {
        assert!(
            posted.iter().any(|pair| pair == entry),
            "bug: the request does not post {entry}: {posted:?}"
        );
    }
}

/// The `Idempotency-Key` of `request`.
fn idempotency_key(request: &str) -> String {
    request
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("idempotency-key")
                .then(|| value.trim().to_owned())
        })
        .expect("bug: a checkout is sent with no idempotency key")
}

#[tokio::test]
async fn each_plan_and_interval_checks_out_at_its_own_price() {
    for (tier, interval, lookup_key) in [
        (
            UserTier::AthletePlus,
            BillingInterval::Month,
            "athlete_plus_monthly",
        ),
        (
            UserTier::AthletePlus,
            BillingInterval::Year,
            "athlete_plus_annual",
        ),
        (
            UserTier::AthletePro,
            BillingInterval::Year,
            "athlete_pro_annual",
        ),
        (
            UserTier::Professional,
            BillingInterval::Month,
            "coach_seat_monthly",
        ),
    ] {
        let stub = StripeStub::start(vec![session()]).await;
        let request = CheckoutRequest {
            interval,
            ..checkout(tier)
        };
        let response = stub.provider().start_checkout(&request).await.unwrap();
        assert_eq!(response.checkout_url, "https://checkout.test/cs_1");
        let posted = stub.only_call();
        assert!(posted.starts_with("POST /v1/checkout/sessions "));
        assert_posts(
            &posted,
            &[&format!("line_items[0][price]={}", price_id(lookup_key))],
        );
    }
}

#[tokio::test]
async fn a_plan_not_sold_is_refused_before_stripe_is_asked() {
    for (tier, interval) in [
        (UserTier::Starter, BillingInterval::Month),
        (UserTier::Enterprise, BillingInterval::Month),
        (UserTier::Professional, BillingInterval::Year),
    ] {
        let stub = StripeStub::start(Vec::new()).await;
        let request = CheckoutRequest {
            interval,
            ..checkout(tier.clone())
        };
        let err = stub.provider().start_checkout(&request).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput, "{err:?}");
        assert!(err.message.contains(tier.as_str()), "{}", err.message);
        assert!(stub.calls().is_empty(), "bug: a session was asked for");
    }
}

#[tokio::test]
async fn a_first_purchase_names_the_buyer_their_language_currency_and_tax() {
    let stub = StripeStub::start(vec![session()]).await;
    stub.provider()
        .start_checkout(&checkout(UserTier::AthletePlus))
        .await
        .unwrap();
    let posted = stub.only_call();
    assert_posts(
        &posted,
        &[
            "customer_email=runner@example.test",
            "client_reference_id=user-1",
            "locale=fr",
            "currency=cad",
            "automatic_tax[enabled]=true",
            "tax_id_collection[enabled]=true",
            "subscription_data[metadata][tenant_id]=ten-1",
            "subscription_data[metadata][user_id]=user-1",
            "subscription_data[metadata][plan_tier]=athlete_plus",
        ],
    );
    assert!(
        !posted.contains("trial_period_days") && !posted.contains("discounts"),
        "bug: a buyer with no offer got one: {posted}"
    );
    // Every request pins the API version the parser reads.
    assert!(
        posted.to_ascii_lowercase().contains(&format!(
            "stripe-version: {}",
            dravr_stripe::STRIPE_API_VERSION
        )),
        "{posted}"
    );
}

#[tokio::test]
async fn a_returning_buyer_keeps_their_customer() {
    let stub = StripeStub::start(vec![session()]).await;
    let request = CheckoutRequest {
        provider_customer_id: Some("cus_existing".to_owned()),
        ..checkout(UserTier::AthletePlus)
    };
    stub.provider().start_checkout(&request).await.unwrap();
    let posted = stub.only_call();
    assert_posts(&posted, &["customer=cus_existing"]);
    assert!(
        !posted.contains("customer_email"),
        "bug: an email beside a customer, which Stripe refuses: {posted}"
    );
}

#[tokio::test]
async fn a_trial_asks_for_no_card_and_pauses_without_one() {
    let stub = StripeStub::start(vec![session()]).await;
    let request = CheckoutRequest {
        trial_days: Some(60),
        ..checkout(UserTier::Professional)
    };
    stub.provider().start_checkout(&request).await.unwrap();
    assert_posts(
        &stub.only_call(),
        &[
            "subscription_data[trial_period_days]=60",
            "payment_method_collection=if_required",
            "subscription_data[trial_settings][end_behavior][missing_payment_method]=pause",
        ],
    );
}

#[tokio::test]
async fn a_repeated_checkout_is_the_same_request_to_stripe() {
    let stub = StripeStub::start(vec![session(), session(), session()]).await;
    let provider = stub.provider();
    let plus = checkout(UserTier::AthletePlus);
    provider.start_checkout(&plus).await.unwrap();
    provider.start_checkout(&plus).await.unwrap();
    provider
        .start_checkout(&checkout(UserTier::AthletePro))
        .await
        .unwrap();
    let keys: Vec<String> = stub
        .calls()
        .iter()
        .map(|call| idempotency_key(call))
        .collect();
    assert_ne!(
        keys[0], keys[2],
        "bug: another plan opens the first session"
    );
    // The two repeats fall in one window except at its edge, which the
    // adapter's own unit test pins with a fixed clock.
    assert!(keys.iter().all(|key| key.starts_with("checkout-")));
}

/// The founding coaches' promotion code.
const COACH_CODE: &str = "promo_foundingcoach";

/// A coach checkout carrying the founding coaches' offer.
fn coach_checkout() -> CheckoutRequest {
    CheckoutRequest {
        promotion: Some(CheckoutPromotion::FoundingCoach),
        ..checkout(UserTier::Professional)
    }
}

/// A Plus checkout carrying the founding athletes' offer.
fn founding_checkout(percent_off: u8, months: u32) -> CheckoutRequest {
    CheckoutRequest {
        promotion: Some(CheckoutPromotion::FoundingAthlete(PercentDiscount {
            percent_off,
            months,
        })),
        ..checkout(UserTier::AthletePlus)
    }
}

/// A coupon as Stripe answers it.
fn coupon(percent_off: u8, months: u32) -> (u16, Value) {
    (
        200,
        json!({
            "id": format!("dravr_founding_{percent_off}pct_{months}mo"), "object": "coupon",
            "percent_off": f64::from(percent_off), "duration": "repeating",
            "duration_in_months": months, "valid": true
        }),
    )
}

/// What Stripe answers for a coupon it does not have.
fn no_coupon() -> (u16, Value) {
    (
        404,
        json!({ "error": {
            "type": "invalid_request_error", "code": "resource_missing", "message": "No such coupon"
        }}),
    )
}

#[tokio::test]
async fn a_founding_coach_gets_their_promotion_code() {
    let stub = StripeStub::start(vec![session()]).await;
    stub.provider_with(COACH_CODE)
        .start_checkout(&coach_checkout())
        .await
        .unwrap();
    let posted = stub.only_call();
    assert_posts(
        &posted,
        &["discounts[0][promotion_code]=promo_foundingcoach"],
    );
    // Stripe refuses a typed-code field beside an applied discount.
    assert!(!posted.contains("allow_promotion_codes"), "{posted}");
}

#[tokio::test]
async fn a_founding_athlete_gets_the_discount_set_made_at_stripe_when_it_is_new() {
    let stub = StripeStub::start(vec![no_coupon(), coupon(30, 6), session()]).await;
    stub.provider()
        .start_checkout(&founding_checkout(30, 6))
        .await
        .unwrap();
    let calls = stub.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(
        calls[0].starts_with("GET /v1/coupons/dravr_founding_30pct_6mo "),
        "{}",
        calls[0]
    );
    assert!(calls[1].starts_with("POST /v1/coupons "), "{}", calls[1]);
    assert_posts(
        &calls[1],
        &[
            "id=dravr_founding_30pct_6mo",
            "name=Founding athlete price",
            "percent_off=30",
            "duration=repeating",
            "duration_in_months=6",
        ],
    );
    assert_posts(
        &calls[2],
        &["discounts[0][coupon]=dravr_founding_30pct_6mo"],
    );
    assert!(!calls[2].contains("allow_promotion_codes"), "{}", calls[2]);
}

#[tokio::test]
async fn another_discount_opens_another_session() {
    let stub = StripeStub::start(vec![coupon(50, 12), session(), coupon(100, 12), session()]).await;
    let provider = stub.provider();
    for percent_off in [50, 100] {
        provider
            .start_checkout(&founding_checkout(percent_off, 12))
            .await
            .unwrap();
    }
    let calls = stub.calls();
    assert_posts(
        &calls[3],
        &["discounts[0][coupon]=dravr_founding_100pct_12mo"],
    );
    assert_ne!(
        idempotency_key(&calls[1]),
        idempotency_key(&calls[3]),
        "bug: a waived price opens the half-price session"
    );
}

/// The buyer was promised a discount: no session is opened without it.
#[tokio::test]
async fn a_founding_athlete_is_never_sent_to_pay_full_price() {
    for replies in [
        // The coupon of that name gives something else.
        vec![coupon(40, 12), session()],
        // Stripe refuses the session that carries it.
        vec![coupon(50, 12), refusal("Coupon expired"), session()],
    ] {
        let sent = replies.len() - 1;
        let stub = StripeStub::start(replies).await;
        stub.provider()
            .start_checkout(&founding_checkout(50, 12))
            .await
            .unwrap_err();
        let calls = stub.calls();
        assert_eq!(calls.len(), sent, "bug: a full-price session: {calls:?}");
    }
}

#[tokio::test]
async fn a_coach_offer_with_no_promotion_code_checks_out_at_full_price() {
    let stub = StripeStub::start(vec![session()]).await;
    stub.provider()
        .start_checkout(&coach_checkout())
        .await
        .unwrap();
    assert!(!stub.only_call().contains("discounts"));
}

#[tokio::test]
async fn an_expired_offer_checks_out_at_full_price() {
    let stub = StripeStub::start(vec![refusal("This promotion code has expired"), session()]).await;
    stub.provider_with(COACH_CODE)
        .start_checkout(&coach_checkout())
        .await
        .unwrap();
    let calls = stub.calls();
    assert_eq!(calls.len(), 2, "one refused session, one retry");
    assert_posts(
        &calls[0],
        &["discounts[0][promotion_code]=promo_foundingcoach"],
    );
    assert!(
        !calls[1].contains("discounts"),
        "bug: the retry still named the refused promotion code: {}",
        calls[1]
    );
    assert_ne!(
        idempotency_key(&calls[0]),
        idempotency_key(&calls[1]),
        "bug: Stripe answers the retry with the refusal it saved"
    );
}

#[tokio::test]
async fn a_price_replaced_since_it_was_read_is_bought_at_the_new_one() {
    let stub = StripeStub::start(vec![
        coupon(50, 12),
        refusal("The price is inactive"),
        session(),
    ])
    .await;
    let provider = stub.provider();
    provider.check_prices().await.unwrap();
    let mut prices = catalogue_prices();
    for price in &mut prices {
        if price["lookup_key"] == "athlete_plus_monthly" {
            price["id"] = json!("price_plus_v2");
        }
    }
    stub.publish(&prices);

    provider
        .start_checkout(&founding_checkout(50, 12))
        .await
        .unwrap();
    let calls = stub.calls();
    assert_eq!(calls.len(), 3, "the coupon, one refused session, one retry");
    assert_posts(
        &calls[2],
        &[
            "line_items[0][price]=price_plus_v2",
            "discounts[0][coupon]=dravr_founding_50pct_12mo",
        ],
    );
}

#[tokio::test]
async fn a_checkout_stripe_keeps_refusing_fails_with_its_reason() {
    let stub = StripeStub::start(vec![refusal("No such thing"), refusal("No such price")]).await;
    let err = stub
        .provider_with(COACH_CODE)
        .start_checkout(&coach_checkout())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ExternalServiceError, "{err:?}");
    assert!(err.message.contains("No such price"), "{}", err.message);
    assert_eq!(stub.calls().len(), 2, "bug: retried more than once");

    // With no offer to drop there is nothing to change, so nothing to retry.
    let stub = StripeStub::start(vec![refusal("No such price")]).await;
    let err = stub
        .provider()
        .start_checkout(&checkout(UserTier::AthletePlus))
        .await
        .unwrap_err();
    assert!(err.message.contains("No such price"), "{}", err.message);
    stub.only_call();
}

/// A live subscription of `cus_coach` billing `lines`: each a price id, the
/// lookup key it is published under and its quantity.
fn subscription(id: &str, status: &str, lines: &[(&str, Option<&str>, u64)]) -> Value {
    let data: Vec<Value> = lines
        .iter()
        .map(|(price, lookup_key, quantity)| {
            json!({
                "id": format!("si_{price}"),
                "quantity": quantity,
                "price": {
                    "id": price,
                    "lookup_key": lookup_key,
                    "recurring": { "interval": "month", "usage_type": "licensed" }
                }
            })
        })
        .collect();
    json!({
        "id": id,
        "customer": "cus_coach",
        "status": status,
        "metadata": { "tenant_id": "ten-1", "user_id": "user-1" },
        "items": { "object": "list", "has_more": false, "data": data }
    })
}

#[tokio::test]
async fn live_plans_leave_out_what_ended_and_what_only_carries_extras() {
    let mut extras = subscription("sub_extras", "active", &[]);
    extras["metadata"]["dravr_kind"] = json!("extras");
    let stub = StripeStub::start(vec![(
        200,
        list(&[
            extras,
            subscription("sub_ended", "canceled", &[]),
            subscription("sub_paused", "paused", &[]),
        ]),
    )])
    .await;
    let live = stub.provider().live_plans("cus_coach").await.unwrap();
    let ids: Vec<&str> = live
        .iter()
        .map(|plan| plan.provider_subscription_id.as_str())
        .collect();
    assert_eq!(ids, ["sub_paused"], "bug: another list of live plans");
    assert_eq!(live[0].status, "paused");
    assert!(stub
        .only_call()
        .starts_with("GET /v1/subscriptions?customer=cus_coach&"));
}

/// `sub_coach` in `status`, its customer charged on a card it carries itself.
fn with_card(status: &str) -> Value {
    let mut sub = subscription("sub_coach", status, &[]);
    sub["default_payment_method"] = json!("pm_1");
    sub
}

#[tokio::test]
async fn a_paused_plan_is_resumed_charged_and_says_its_status() {
    let declined = json!({ "error": { "type": "card_error", "message": "declined" } });
    for (charge, status) in [
        ((200, json!({ "id": "in_1" })), "active"),
        ((402, declined), "past_due"),
    ] {
        let mut resumed = with_card("paused");
        resumed["latest_invoice"] = json!("in_1");
        let stub = StripeStub::start(vec![
            (200, with_card("paused")),
            (200, resumed),
            (200, json!({ "id": "in_1" })),
            charge,
            (200, with_card(status)),
        ])
        .await;
        let resumed = stub.provider().resume("sub_coach").await.unwrap();
        assert_eq!(resumed.status, status);
        let calls = stub.calls();
        assert!(calls[1].starts_with("POST /v1/subscriptions/sub_coach/resume "));
        assert!(calls[3].starts_with("POST /v1/invoices/in_1/pay "));
    }

    let err = provider_at(NOWHERE, None)
        .resume("sub_coach")
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ExternalServiceError);
}

#[tokio::test]
async fn a_refused_card_that_leaves_the_plan_paused_is_no_failure() {
    let mut resumed = with_card("paused");
    resumed["latest_invoice"] = json!("in_1");
    let declined = json!({ "error": { "type": "card_error", "message": "declined" } });
    let stub = StripeStub::start(vec![
        (200, with_card("paused")),
        (200, resumed),
        (200, json!({ "id": "in_1" })),
        (402, declined),
        (200, with_card("paused")),
    ])
    .await;
    let resumed = stub.provider().resume("sub_coach").await.unwrap();
    assert_eq!(
        resumed.status, "paused",
        "bug: the page cannot send the subscriber to change the card"
    );
}

#[tokio::test]
async fn a_paused_plan_with_no_card_stays_paused_and_is_no_failure() {
    let stub = StripeStub::start(vec![
        (200, subscription("sub_coach", "paused", &[])),
        (200, json!({ "id": "cus_coach" })),
    ])
    .await;
    let resumed = stub.provider().resume("sub_coach").await.unwrap();
    assert_eq!(
        resumed.status, "paused",
        "bug: the page cannot send the subscriber to add a card"
    );
    assert!(
        stub.calls().iter().all(|call| call.starts_with("GET ")),
        "bug: a plan nothing can pay for was started: {:?}",
        stub.calls()
    );
}

#[tokio::test]
async fn the_portal_opens_with_the_catalogues_configuration() {
    let other = json!({ "id": "bpc_default", "active": true, "is_default": true, "metadata": {} });
    let mut retired = json!({ "id": "bpc_old", "active": false, "is_default": false });
    retired["metadata"] = json!({ "dravr_catalogue": "portal" });
    let mut ours = retired.clone();
    ours["id"] = json!("bpc_ours");
    ours["active"] = json!(true);
    let request = PortalRequest {
        provider_customer_id: "cus_coach".to_owned(),
        return_url: "https://app.test/billing".to_owned(),
    };
    for (configurations, named) in [
        (vec![other.clone(), retired.clone(), ours], true),
        // None of ours: a subscriber can still change their card.
        (vec![other, retired], false),
    ] {
        let opened = json!({ "id": "bps_1", "url": "https://portal.test/bps_1" });
        let stub = StripeStub::start(vec![(200, list(&configurations)), (200, opened)]).await;
        let portal = stub.provider().open_portal(&request).await.unwrap();
        assert_eq!(portal.portal_url, "https://portal.test/bps_1");
        let sent = form(&stub.calls()[1]);
        assert_eq!(
            sent.contains(&"configuration=bpc_ours".to_owned()),
            named,
            "bug: the portal offers other plans than ours: {sent:?}"
        );
        assert_eq!(
            sent.iter().any(|field| field.starts_with("configuration=")),
            named,
            "bug: a configuration that is not ours was named: {sent:?}"
        );
    }
}

#[tokio::test]
async fn the_portal_opens_when_its_configurations_do_not_read() {
    let refused = json!({ "error": { "type": "invalid_request_error", "message": "no access" } });
    let opened = json!({ "id": "bps_1", "url": "https://portal.test/bps_1" });
    let stub = StripeStub::start(vec![(403, refused), (200, opened)]).await;
    let portal = stub
        .provider()
        .open_portal(&PortalRequest {
            provider_customer_id: "cus_coach".to_owned(),
            return_url: "https://app.test/billing".to_owned(),
        })
        .await
        .expect("bug: a subscriber cannot change their card because a list did not read");
    assert_eq!(portal.portal_url, "https://portal.test/bps_1");
    let sent = form(&stub.calls()[1]);
    assert!(!sent.iter().any(|field| field.starts_with("configuration=")));
}

const SEAT: &str = "price_coach_seat_monthly";
const ATHLETE: &str = "price_coach_extra_athlete_monthly";
const SEAT_KEY: Option<&str> = Some("coach_seat_monthly");
const ATHLETE_KEY: Option<&str> = Some("coach_extra_athlete_monthly");

fn extra_athletes(quantity: u64) -> ExtraAthletesRequest {
    ExtraAthletesRequest {
        provider_customer_id: "cus_coach".to_owned(),
        provider_subscription_id: "sub_coach".to_owned(),
        quantity,
    }
}

/// Set `quantity` extra athletes on `sub_coach` billing `lines`, the write
/// answered by `written`. Returns the calls made.
async fn set_athletes(
    quantity: u64,
    lines: &[(&str, Option<&str>, u64)],
    written: Option<(u16, Value)>,
) -> Vec<String> {
    let coach = subscription("sub_coach", "active", lines);
    let items = coach["items"]["data"].as_array().unwrap().clone();
    let mut replies = vec![(200, list(&[coach])), (200, list(&items))];
    replies.extend(written);
    let stub = StripeStub::start(replies).await;
    stub.provider()
        .set_extra_athletes(&extra_athletes(quantity))
        .await
        .unwrap();
    stub.calls()
}

fn item(price: &str, quantity: u64) -> (u16, Value) {
    (
        200,
        json!({ "id": format!("si_{price}"), "price": { "id": price }, "quantity": quantity }),
    )
}

#[tokio::test]
async fn extra_athletes_add_the_per_athlete_price_at_the_billed_quantity() {
    let calls = set_athletes(3, &[(SEAT, SEAT_KEY, 1)], Some(item(ATHLETE, 3))).await;
    assert!(calls[2].starts_with("POST /v1/subscription_items "));
    assert_eq!(
        form(&calls[2]),
        [
            "subscription=sub_coach",
            &format!("price={ATHLETE}"),
            "quantity=3"
        ],
        "the add-on is the per-athlete price, never the plan's"
    );
}

#[tokio::test]
async fn extra_athletes_update_the_line_already_on_the_subscription() {
    let held = [(SEAT, SEAT_KEY, 1), (ATHLETE, ATHLETE_KEY, 2)];
    let calls = set_athletes(5, &held, Some(item(ATHLETE, 5))).await;
    assert!(calls[2].starts_with(&format!("POST /v1/subscription_items/si_{ATHLETE} ")));
    assert_eq!(form(&calls[2]), ["quantity=5"]);
}

#[tokio::test]
async fn a_coach_on_a_replaced_per_athlete_price_keeps_one_line() {
    // The key has moved to a new price, so the line's own price has none.
    let held = [(SEAT, SEAT_KEY, 1), ("price_athlete_old", None, 2)];
    let calls = set_athletes(5, &held, Some(item("price_athlete_old", 5))).await;
    assert!(
        calls[2].starts_with("POST /v1/subscription_items/si_price_athlete_old "),
        "bug: a second per-athlete price bills the same athletes twice: {}",
        calls[2]
    );
}

#[tokio::test]
async fn a_per_athlete_line_that_cannot_be_told_from_the_plan_is_left_alone() {
    let coach = subscription(
        "sub_coach",
        "active",
        &[("price_a", None, 1), ("price_b", None, 2)],
    );
    let stub = StripeStub::start(vec![(200, list(&[coach]))]).await;
    let err = stub
        .provider()
        .set_extra_athletes(&extra_athletes(5))
        .await
        .unwrap_err();
    assert!(err.message.contains("sub_coach"), "{}", err.message);
    stub.only_call();
}

#[tokio::test]
async fn zero_extra_athletes_remove_the_line_or_ask_for_nothing() {
    let held = [(SEAT, SEAT_KEY, 1), (ATHLETE, ATHLETE_KEY, 2)];
    let deleted = Some((200, json!({ "id": "si_gone", "deleted": true })));
    let calls = set_athletes(0, &held, deleted).await;
    assert!(
        calls[2].starts_with(&format!("DELETE /v1/subscription_items/si_{ATHLETE} ")),
        "a coach back within the included athletes carries no add-on line: {}",
        calls[2]
    );

    let calls = set_athletes(0, &[(SEAT, SEAT_KEY, 1)], None).await;
    assert_eq!(
        calls.len(),
        1,
        "bug: a charge of nothing was set: {calls:?}"
    );
}

#[tokio::test]
async fn a_refused_per_athlete_line_becomes_external_service() {
    let coach = subscription("sub_coach", "active", &[(SEAT, SEAT_KEY, 1)]);
    let items = coach["items"]["data"].as_array().unwrap().clone();
    let stub = StripeStub::start(vec![
        (200, list(&[coach])),
        (200, list(&items)),
        refusal("No such price: 'price_athlete'"),
    ])
    .await;
    let err = stub
        .provider()
        .set_extra_athletes(&extra_athletes(1))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ExternalServiceError);
    assert!(err.message.contains("No such price"), "{}", err.message);
}
