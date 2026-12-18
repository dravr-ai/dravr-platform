// ABOUTME: The Stripe price list — what stops a boot, what a running server keeps, and when it reads the list again
// ABOUTME: Each way an account can depart from the catalogue is refused with the lookup key named

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A server sells what the catalogue names, at the amounts Stripe bills. An
//! account that does not hold the catalogue's prices would charge the wrong
//! thing or nothing at all, so it stops the boot.
#![allow(missing_docs, clippy::unwrap_used)]

use pierre_core::billing::BillingProvider;
use pierre_core::errors::ErrorCode;
use serde_json::{json, Value};

use crate::stripe_stub::{catalogue_prices, provider_at, StripeStub, NOWHERE};

/// The catalogue's prices with the one under `lookup_key` changed by `change`.
fn with_changed(lookup_key: &str, change: impl Fn(&mut Value)) -> Vec<Value> {
    let mut prices = catalogue_prices();
    let price = prices
        .iter_mut()
        .find(|price| price["lookup_key"] == lookup_key)
        .unwrap();
    change(price);
    prices
}

#[tokio::test]
async fn an_account_holding_the_catalogue_starts() {
    let stub = StripeStub::start(Vec::new()).await;
    stub.provider().check_prices().await.unwrap();
    assert_eq!(stub.price_reads(), 1, "the eight keys are read in one call");
}

#[tokio::test]
async fn a_boot_is_refused_for_every_way_an_account_departs_from_the_catalogue() {
    const PRO: &str = "athlete_pro_annual";
    const REPLY: &str = "reply_overage";
    let missing: Vec<Value> = catalogue_prices()
        .into_iter()
        .filter(|price| price["lookup_key"] != PRO)
        .collect();
    let mut duplicated = catalogue_prices();
    let mut twin = duplicated
        .iter()
        .find(|price| price["lookup_key"] == PRO)
        .unwrap()
        .clone();
    twin["id"] = json!("price_twin");
    duplicated.push(twin);

    for (prices, lookup_key, reason) in [
        (missing, PRO, "has no price"),
        (duplicated, PRO, "names more than one price"),
        (
            with_changed(PRO, |price| price["active"] = json!(false)),
            PRO,
            "is inactive",
        ),
        (
            with_changed(PRO, |price| price["recurring"] = Value::Null),
            PRO,
            "is not a recurring price",
        ),
        (
            with_changed(PRO, |price| price["recurring"]["interval"] = json!("month")),
            PRO,
            "bills by the month, not by the year",
        ),
        (
            with_changed(PRO, |price| {
                price["recurring"]["usage_type"] = json!("metered");
            }),
            PRO,
            "is not a licensed price",
        ),
        (
            with_changed(REPLY, |price| {
                price["recurring"]["usage_type"] = json!("licensed");
            }),
            REPLY,
            "is not a metered price",
        ),
        (
            with_changed(REPLY, |price| price["recurring"]["meter"] = Value::Null),
            REPLY,
            "bills no meter",
        ),
        (
            with_changed(REPLY, |price| {
                price["recurring"]["meter"] = json!("mtr_other");
            }),
            REPLY,
            "on mtr_other",
        ),
        (
            with_changed(PRO, |price| {
                price["currency_options"]
                    .as_object_mut()
                    .unwrap()
                    .remove("cad");
            }),
            PRO,
            "is not sold in cad",
        ),
        (
            with_changed(PRO, |price| {
                price["currency_options"]["eur"]["tax_behavior"] = json!("inclusive");
            }),
            PRO,
            "does not bill tax as 'exclusive' in eur",
        ),
        (
            with_changed(PRO, |price| {
                price["currency_options"]["usd"]["unit_amount"] = Value::Null;
            }),
            PRO,
            "has no whole amount in usd",
        ),
    ] {
        let stub = StripeStub::start(Vec::new()).await;
        stub.publish(&prices);
        let err = stub
            .provider()
            .check_prices()
            .await
            .expect_err(&format!("bug: the boot accepted a price that {reason}"));
        assert_eq!(err.code, ErrorCode::ConfigError, "{err:?}");
        assert!(
            err.message.contains(&format!("'{lookup_key}' {reason}")),
            "bug: the refusal does not name '{lookup_key}' and that it {reason}: {}",
            err.message
        );
    }
}

#[tokio::test]
async fn a_boot_names_every_key_that_is_wrong() {
    let stub = StripeStub::start(Vec::new()).await;
    stub.publish(&[]);
    let err = stub.provider().check_prices().await.unwrap_err();
    for price in catalogue_prices() {
        let lookup_key = price["lookup_key"].as_str().unwrap();
        assert!(
            err.message.contains(&format!("'{lookup_key}'")),
            "bug: the refusal leaves out {lookup_key}: {}",
            err.message
        );
    }
}

#[tokio::test]
async fn a_refused_key_stops_the_boot_and_an_outage_does_not() {
    let stub = StripeStub::start(Vec::new()).await;
    stub.refuse_prices(401);
    let err = stub.provider().check_prices().await.unwrap_err();
    assert_eq!(
        err.code,
        ErrorCode::ExternalServiceError,
        "bug: a key Stripe refuses started the server: {err:?}"
    );

    stub.refuse_prices(503);
    stub.provider()
        .check_prices()
        .await
        .expect("bug: a Stripe outage keeps the server from starting");
    provider_at(NOWHERE, None)
        .check_prices()
        .await
        .expect("bug: an unreachable Stripe keeps the server from starting");
}

#[tokio::test]
async fn the_prices_shown_are_the_ones_stripe_bills() {
    let stub = StripeStub::start(Vec::new()).await;
    stub.publish(&with_changed("athlete_plus_monthly", |price| {
        price["currency_options"]["cad"]["unit_amount"] = json!(1499);
    }));
    let provider = stub.provider();
    provider.check_prices().await.unwrap();
    let book = provider.prices().await.unwrap();
    assert_eq!(
        book.price("athlete_plus_monthly").unwrap().amounts["cad"],
        1499,
        "bug: the amount shown is the catalogue's, not the one Stripe bills"
    );
    assert_eq!(
        stub.price_reads(),
        1,
        "bug: a list read moments ago was read again"
    );
}

#[tokio::test]
async fn a_server_started_in_an_outage_reads_the_prices_once_stripe_answers() {
    let stub = StripeStub::start(Vec::new()).await;
    let provider = stub.provider();
    stub.refuse_prices(503);
    assert!(
        provider.prices().await.is_err(),
        "bug: prices were served although none was ever read"
    );
    // The next read is due in half a minute, so nothing hammers Stripe.
    assert!(provider.prices().await.is_err());
    assert_eq!(
        stub.price_reads(),
        1,
        "bug: every request calls a Stripe that is down"
    );
}
