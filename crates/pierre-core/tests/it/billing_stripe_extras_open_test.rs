// ABOUTME: How the Stripe adapter opens extra replies on a coach's seat, and the openings it refuses before writing
// ABOUTME: Each test reads the raw requests a local stand-in received

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Opening extra replies with the `billing-stripe` provider: the metered line
//! a seat gains, and the openings refused before Stripe is written to.

use dravr_tronc::dates::Timestamp;
use pierre_core::billing::{
    BillingProvider, ExtrasOpened, ExtrasOpening, ExtrasRefusal, ExtrasSubscription, SeatExtras,
};
use serde_json::{json, Value};

use crate::billing_stripe_calls_test::{form, idempotency_key, metered_line};
use crate::stripe_stub::{catalogue_prices, price_id, price_list as list, StripeStub};

/// The catalogue's extra reply price a coach's seat bills.
const SEAT_EXTRA: &str = "reply_overage";

/// The catalogue's extra reply price a Plus plan bills on its own subscription.
const PLUS_EXTRA: &str = "reply_overage_plus";

/// Where the seat's own line starts its period.
const SEAT_PERIOD_START: i64 = 1_764_000_000;

/// Where the metered line starts its period, apart from the seat line's.
const LINE_PERIOD_START: i64 = 1_765_000_000;

/// One month of 31 days, in seconds.
const MONTH_SECS: i64 = 2_678_400;

/// A subscription of `cus_coach` in `status`, billing `lines`.
fn subscription(id: &str, status: &str, lines: &[Value]) -> Value {
    json!({
        "id": id,
        "customer": "cus_coach",
        "status": status,
        "metadata": { "tenant_id": "ten-1", "user_id": "user-1" },
        "items": { "object": "list", "has_more": false, "data": lines }
    })
}

/// A line billing one unit of the licensed price under `lookup_key`, from
/// `SEAT_PERIOD_START` for a month.
fn licensed_line(lookup_key: &str) -> Value {
    json!({
        "id": format!("si_{lookup_key}"),
        "quantity": 1,
        "current_period_start": SEAT_PERIOD_START,
        "current_period_end": SEAT_PERIOD_START + MONTH_SECS,
        "price": {
            "id": price_id(lookup_key),
            "lookup_key": lookup_key,
            "recurring": { "interval": "month", "usage_type": "licensed" }
        }
    })
}

/// The extras of `cus_coach` opening at `price_key` beside `sub_plan`.
fn opening(price_key: &str) -> ExtrasOpening {
    ExtrasOpening {
        provider_customer_id: "cus_coach".to_owned(),
        plan_subscription_id: "sub_plan".to_owned(),
        price_key: price_key.to_owned(),
        tenant_id: "ten-1".to_owned(),
        user_id: "user-1".to_owned(),
        decision_id: "decision-1".to_owned(),
    }
}

/// The extras of `cus_coach` added at `price_key` to the seat `sub_coach`.
fn seat_extras(price_key: &str) -> SeatExtras {
    SeatExtras {
        provider_customer_id: "cus_coach".to_owned(),
        provider_subscription_id: "sub_coach".to_owned(),
        price_key: price_key.to_owned(),
        decision_id: "decision-1".to_owned(),
    }
}

/// The path of `request`, its query left out.
fn path(request: &str) -> &str {
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("bug: the stub received a request with no target");
    target.split('?').next().unwrap_or(target)
}

#[tokio::test]
async fn extras_on_a_seat_add_the_metered_line_and_bill_from_its_period() {
    let seat = subscription(
        "sub_coach",
        "active",
        &[licensed_line("coach_seat_monthly")],
    );
    let lines = [
        licensed_line("coach_seat_monthly"),
        metered_line(SEAT_EXTRA, LINE_PERIOD_START),
    ];
    let price = catalogue_prices()
        .into_iter()
        .find(|price| price["lookup_key"] == SEAT_EXTRA)
        .expect("bug: the catalogue sells no extra reply price for a seat");
    let stub = StripeStub::start(vec![
        // The price's meter, the seat's customer, then what bills the meter.
        (200, price),
        (200, seat.clone()),
        (200, list(&[seat])),
        // The line added, then found among the seat's lines.
        (200, json!({ "id": format!("si_{SEAT_EXTRA}") })),
        (200, list(&lines)),
        // The seat as it bills now.
        (200, list(&[subscription("sub_coach", "active", &lines)])),
    ])
    .await;
    let outcome = stub
        .provider()
        .add_seat_extras(&seat_extras(SEAT_EXTRA))
        .await
        .expect("bug: a seat that takes the metered line reads as an unknown outcome");
    assert_eq!(
        outcome,
        ExtrasOpened::Open(ExtrasSubscription {
            provider_subscription_id: "sub_coach".to_owned(),
            status: "active".to_owned(),
            price_key: Some(SEAT_EXTRA.to_owned()),
            current_period_start: Timestamp::from_epoch_seconds(LINE_PERIOD_START).ok(),
            current_period_end: Timestamp::from_epoch_seconds(LINE_PERIOD_START + MONTH_SECS)
                .ok(),
        }),
        "bug: the seat's extras read as another subscription, price or period than the metered line's"
    );
    let calls = stub.calls();
    assert_eq!(
        calls.len(),
        6,
        "bug: adding the line asked Stripe something else: {calls:?}"
    );
    assert_eq!(
        path(&calls[0]),
        format!("/v1/prices/{}", price_id(SEAT_EXTRA)),
        "bug: the meter was read from another price"
    );
    let added = &calls[3];
    assert!(
        added.starts_with("POST /v1/subscription_items "),
        "bug: the extras were not added as a line of the seat: {added}"
    );
    assert_eq!(
        form(added),
        [
            "subscription=sub_coach",
            &format!("price={}", price_id(SEAT_EXTRA))
        ],
        "bug: the line is not the extra reply price on the seat, or carries a quantity"
    );
    assert_eq!(
        idempotency_key(added),
        "extras-seat-decision-1",
        "bug: a retry of the same decision could add a second line"
    );
    assert!(
        calls[5].starts_with("GET /v1/subscriptions?customer=cus_coach&"),
        "bug: the opened seat was read from another customer or endpoint: {}",
        calls[5]
    );
}

#[tokio::test]
async fn an_opening_at_a_price_that_is_no_extra_reply_is_refused_before_stripe_is_asked() {
    for price_key in [
        "athlete_plus_monthly",
        "coach_seat_monthly",
        "no_such_price",
    ] {
        let refused = ExtrasOpened::Refused {
            reason: format!("'{price_key}' is not an extra reply price"),
            cause: ExtrasRefusal::Other,
        };
        let stub = StripeStub::start(Vec::new()).await;
        let own = stub
            .provider()
            .open_extras(&opening(price_key))
            .await
            .expect("bug: a price that is no extra reply reads as an unknown outcome");
        assert_eq!(
            own, refused,
            "bug: extras opened on their own subscription at {price_key}"
        );
        let on_seat = stub
            .provider()
            .add_seat_extras(&seat_extras(price_key))
            .await
            .expect("bug: a price that is no extra reply reads as an unknown outcome");
        assert_eq!(
            on_seat, refused,
            "bug: extras were added to a seat at {price_key}"
        );
        assert!(
            stub.calls().is_empty(),
            "bug: Stripe was asked to bill {price_key} as extra replies: {:?}",
            stub.calls()
        );
    }
}

#[tokio::test]
async fn extras_beside_a_plan_that_is_not_live_are_refused_before_one_is_created() {
    let ended = subscription(
        "sub_plan",
        "canceled",
        &[licensed_line("athlete_plus_monthly")],
    );
    let mut extras_only = subscription(
        "sub_plan",
        "active",
        &[metered_line(PLUS_EXTRA, LINE_PERIOD_START)],
    );
    extras_only["metadata"]["dravr_kind"] = json!("extras");
    for (case, live) in [
        ("no subscription", Vec::new()),
        ("the plan ended", vec![ended]),
        ("the id bills only extras", vec![extras_only]),
    ] {
        let stub = StripeStub::start(vec![(200, list(&live))]).await;
        let outcome = stub
            .provider()
            .open_extras(&opening(PLUS_EXTRA))
            .await
            .expect("bug: a plan that is not live reads as an unknown outcome");
        assert_eq!(
            outcome,
            ExtrasOpened::Refused {
                reason: "plan subscription sub_plan is not live at Stripe".to_owned(),
                cause: ExtrasRefusal::Other,
            },
            "bug: extras opened beside a plan that is not live ({case})"
        );
        let listed = stub.only_call();
        assert!(
            listed.starts_with("GET /v1/subscriptions?customer=cus_coach&"),
            "bug: the plan was looked for at another customer or endpoint ({case}): {listed}"
        );
    }
}
