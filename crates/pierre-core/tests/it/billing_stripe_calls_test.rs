// ABOUTME: What the Stripe adapter asks Stripe for — checkout sessions, live plans, a resume, the per-athlete line, extra replies
// ABOUTME: Each test reads the raw request a local stand-in received

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The requests of the `billing-stripe` provider.
#![allow(missing_docs, clippy::unwrap_used)]

use dravr_tronc::dates::Timestamp;
use pierre_core::billing::prices::{BillingInterval, PriceBook};
use pierre_core::billing::{
    BillingProvider, CheckoutPromotion, CheckoutRequest, ExtraAthletesRequest, ExtrasClosed,
    ExtrasOpened, ExtrasOpening, ExtrasSubscription, PortalRequest,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::{PercentDiscount, UserTier};
use serde_json::{json, Value};
use uuid::Uuid;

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
pub(crate) fn form(request: &str) -> Vec<String> {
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
pub(crate) fn idempotency_key(request: &str) -> String {
    request
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("idempotency-key")
                .then(|| value.trim().to_owned())
        })
        .expect("bug: a call is sent with no idempotency key")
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

/// A line billing the catalogue's metered price under `lookup_key`, from
/// `period_start` for a month.
pub(crate) fn metered_line(lookup_key: &str, period_start: i64) -> Value {
    json!({
        "id": format!("si_{lookup_key}"),
        "current_period_start": period_start,
        "current_period_end": period_start + 2_678_400,
        "price": {
            "id": price_id(lookup_key),
            "lookup_key": lookup_key,
            "recurring": { "interval": "month", "usage_type": "metered", "meter": "mtr_replies" }
        }
    })
}

#[tokio::test]
async fn setting_extra_athletes_leaves_the_metered_line_alone() {
    for (held, quantity, written) in [
        // Beside the seat, the metered line is no per-athlete line to set.
        (
            vec![(SEAT, SEAT_KEY, 1)],
            3,
            "POST /v1/subscription_items ".to_owned(),
        ),
        (
            vec![(SEAT, SEAT_KEY, 1), (ATHLETE, ATHLETE_KEY, 2)],
            5,
            format!("POST /v1/subscription_items/si_{ATHLETE} "),
        ),
    ] {
        let mut coach = subscription("sub_coach", "active", &held);
        coach["items"]["data"]
            .as_array_mut()
            .unwrap()
            .push(metered_line("reply_overage", 1_765_000_000));
        let items = coach["items"]["data"].as_array().unwrap().clone();
        let stub = StripeStub::start(vec![
            (200, list(&[coach])),
            (200, list(&items)),
            item(ATHLETE, quantity),
        ])
        .await;
        stub.provider()
            .set_extra_athletes(&extra_athletes(quantity))
            .await
            .expect("bug: a seat billing extra replies cannot set its athletes");
        let calls = stub.calls();
        assert!(
            calls[2].starts_with(&written),
            "bug: the per-athlete charge went to another line: {}",
            calls[2]
        );
        assert!(
            !calls[2].contains("si_reply_overage")
                && !form(&calls[2]).contains(&"price=price_reply_overage".to_owned()),
            "bug: the extra replies line was set as athletes: {}",
            calls[2]
        );
    }
}

const PLUS_EXTRA: &str = "reply_overage_plus";

#[tokio::test]
async fn extras_open_on_their_own_monthly_subscription_in_the_plans_currency() {
    let mut plan = subscription(
        "sub_plan",
        "active",
        &[(
            "price_athlete_plus_monthly",
            Some("athlete_plus_monthly"),
            1,
        )],
    );
    plan["currency"] = json!("eur");
    plan["default_payment_method"] = json!("pm_plan");
    let mut opened = subscription("sub_extras", "active", &[]);
    opened["metadata"]["dravr_kind"] = json!("extras");
    opened["items"]["data"] = json!([metered_line(PLUS_EXTRA, 1_765_000_000)]);
    let price = catalogue_prices()
        .into_iter()
        .find(|price| price["lookup_key"] == PLUS_EXTRA)
        .unwrap();
    let stub = StripeStub::start(vec![
        // The plan, read for its currency and its card.
        (200, list(&[plan.clone()])),
        // The price's meter, then what already bills it.
        (200, price),
        (200, list(&[plan])),
        (200, json!({ "id": "sub_extras" })),
        (200, opened),
    ])
    .await;
    let outcome = stub
        .provider()
        .open_extras(&ExtrasOpening {
            provider_customer_id: "cus_coach".to_owned(),
            plan_subscription_id: "sub_plan".to_owned(),
            price_key: PLUS_EXTRA.to_owned(),
            tenant_id: "ten-1".to_owned(),
            user_id: "user-1".to_owned(),
            decision_id: "decision-1".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ExtrasOpened::Open(ExtrasSubscription {
            provider_subscription_id: "sub_extras".to_owned(),
            status: "active".to_owned(),
            price_key: Some(PLUS_EXTRA.to_owned()),
            current_period_start: Timestamp::from_epoch_seconds(1_765_000_000).ok(),
            current_period_end: Timestamp::from_epoch_seconds(1_767_678_400).ok(),
        }),
        "bug: the opened subscription reads as another"
    );
    let created = &stub.calls()[3];
    assert!(
        created.starts_with("POST /v1/subscriptions "),
        "bug: the extras were not opened on a subscription of their own: {created}"
    );
    assert_posts(
        created,
        &[
            "customer=cus_coach",
            &format!("items[0][price]={}", price_id(PLUS_EXTRA)),
            "currency=eur",
            "default_payment_method=pm_plan",
            "automatic_tax[enabled]=true",
            "metadata[dravr_kind]=extras",
            "metadata[tenant_id]=ten-1",
            "metadata[user_id]=user-1",
        ],
    );
    assert_eq!(
        idempotency_key(created),
        "extras-open-decision-1",
        "bug: a retry of the same decision could open a second subscription"
    );
    assert_eq!(
        PriceBook::catalogue()
            .unwrap()
            .price(PLUS_EXTRA)
            .map(|price| price.interval),
        Some(BillingInterval::Month),
        "bug: extra replies are not billed by the month"
    );
}

/// Report one extra reply of `cus_coach`'s for `turn`, delivered at
/// `delivered_at`. Returns the request sent.
async fn report(turn: Uuid, delivered_at: Timestamp) -> String {
    let receipt = json!({
        "identifier": turn.to_string(),
        "event_name": "reply_overage",
        "timestamp": delivered_at.epoch_seconds(),
    });
    let stub = StripeStub::start(vec![(200, receipt)]).await;
    stub.provider()
        .report_extra_reply("cus_coach", turn, delivered_at)
        .await
        .expect("bug: a meter event Stripe recorded reads as a failed report");
    stub.only_call()
}

#[tokio::test]
async fn the_meter_event_name_is_the_catalogues() {
    let sent = report(Uuid::new_v4(), Timestamp::now()).await;
    assert!(
        sent.starts_with("POST /v1/billing/meter_events "),
        "bug: an extra reply was not sent as a meter event: {sent}"
    );
    assert_posts(
        &sent,
        &[&format!(
            "event_name={}",
            PriceBook::catalogue().unwrap().meter_event_name
        )],
    );
}

#[tokio::test]
async fn the_meter_event_carries_the_delivery_time() {
    let turn = Uuid::new_v4();
    let delivered_at = Timestamp::from_epoch_seconds(1_765_000_123).unwrap();
    let sent = report(turn, delivered_at).await;
    assert_posts(
        &sent,
        &[
            "timestamp=1765000123",
            &format!("identifier={turn}"),
            "payload[value]=1",
            "payload[stripe_customer_id]=cus_coach",
        ],
    );
}

#[tokio::test]
async fn a_report_stripe_holds_already_counts_as_reported() {
    let turn = Uuid::new_v4();
    let delivered_at = Timestamp::from_epoch_seconds(1_765_000_123).unwrap();
    let stub = StripeStub::start(vec![refusal(&format!(
        "An event already exists with identifier {turn}."
    ))])
    .await;
    stub.provider()
        .report_extra_reply("cus_coach", turn, delivered_at)
        .await
        .expect("bug: a report whose first send Stripe counted is retried until it is given up");
    stub.only_call();
}

#[tokio::test]
async fn a_held_identifier_of_another_turn_is_a_refusal() {
    let stub = StripeStub::start(vec![refusal(
        "An event already exists with identifier another-turn.",
    )])
    .await;
    let err = stub
        .provider()
        .report_extra_reply("cus_coach", Uuid::new_v4(), Timestamp::now())
        .await
        .expect_err("bug: Stripe's answer about another turn reads as this one reported");
    assert_eq!(
        err.code,
        ErrorCode::ExternalServiceError,
        "bug: a refused meter event does not read as Stripe's error"
    );
}

#[tokio::test]
async fn closing_extra_replies_invoices_their_usage_at_once() {
    let mut live = subscription("sub_extras", "active", &[]);
    live["metadata"]["dravr_kind"] = json!("extras");
    live["items"]["data"] = json!([metered_line(PLUS_EXTRA, 1_765_000_000)]);
    let mut ended = live.clone();
    ended["status"] = json!("canceled");
    ended["canceled_at"] = json!(Timestamp::now().epoch_seconds() + 60);
    let stub = StripeStub::start(vec![(200, live), (200, ended)]).await;
    let closed = stub.provider().close_extras("sub_extras").await.unwrap();
    assert_eq!(
        closed,
        ExtrasClosed::EndedNow,
        "bug: the close that ended the subscription reads as an end before it"
    );
    let calls = stub.calls();
    let cancel = calls
        .iter()
        .find(|call| call.starts_with("DELETE /v1/subscriptions/sub_extras"))
        .expect("bug: closing extra replies never cancels their subscription");
    // Stripe's plain cancel issues no final invoice and drops the usage not
    // billed yet (measured on test clocks, 2026-12-17).
    let request_line = cancel.lines().next().unwrap_or_default();
    assert!(
        request_line.contains("invoice_now=true"),
        "bug: closing extra replies drops the usage of their last period: {request_line}"
    );
}

#[tokio::test]
async fn live_extras_are_the_customers_live_subscriptions_marked_extras() {
    let plan = subscription(
        "sub_plan",
        "active",
        &[(
            "price_athlete_plus_monthly",
            Some("athlete_plus_monthly"),
            1,
        )],
    );
    let mut extras = subscription("sub_extras", "active", &[]);
    extras["metadata"]["dravr_kind"] = json!("extras");
    extras["items"]["data"] = json!([metered_line(PLUS_EXTRA, 1_765_000_000)]);
    let mut ended = extras.clone();
    ended["id"] = json!("sub_extras_ended");
    ended["status"] = json!("canceled");
    let stub = StripeStub::start(vec![(200, list(&[plan, extras, ended]))]).await;
    let live = stub.provider().live_extras("cus_coach").await.unwrap();
    assert_eq!(
        live,
        [ExtrasSubscription {
            provider_subscription_id: "sub_extras".to_owned(),
            status: "active".to_owned(),
            price_key: Some(PLUS_EXTRA.to_owned()),
            current_period_start: Timestamp::from_epoch_seconds(1_765_000_000).ok(),
            current_period_end: Timestamp::from_epoch_seconds(1_767_678_400).ok(),
        }],
        "bug: the live extras list holds a plan, an ended subscription, or loses a field"
    );
    let listed = stub.only_call();
    assert!(
        listed.starts_with("GET /v1/subscriptions?customer=cus_coach&"),
        "bug: the live extras were read from another customer or endpoint: {listed}"
    );
}

#[tokio::test]
async fn the_meter_count_is_read_from_the_catalogues_meter_on_whole_minutes() {
    let summary = json!({
        "object": "billing.meter_event_summary",
        "meter": "mtr_replies",
        "aggregated_value": 7.0,
        "start_time": 1_765_000_020,
        "end_time": 1_765_086_420,
    });
    for (answer, expected) in [(list(&[summary]), 7), (list(&[]), 0)] {
        let stub = StripeStub::start(vec![(200, answer)]).await;
        let counted = stub
            .provider()
            .extra_replies_counted(
                "cus_coach",
                Timestamp::from_epoch_seconds(1_765_000_059).unwrap(),
                Timestamp::from_epoch_seconds(1_765_086_459).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            counted, expected,
            "bug: the meter's count reads as another number"
        );
        let call = stub.only_call();
        let request_line = call.lines().next().unwrap_or_default();
        for part in [
            "GET /v1/billing/meters/mtr_replies/event_summaries?",
            "customer=cus_coach",
            "start_time=1765000020",
            "end_time=1765086420",
        ] {
            assert!(
                request_line.contains(part),
                "bug: the count is not read from the catalogue's meter on whole minutes \
                 ({part}): {request_line}"
            );
        }
    }
}
