// ABOUTME: The spent-budget line the provider_budget_spent alert counts is the one the limiter logs for a foreground read
// ABOUTME: Drives a real refusal in each share and compares target, message and fields with the monitoring contract
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1491. A log-based alert reads the target and words of a log line.
//! Reworded or moved on one side only, the alert never fires and nothing says
//! so, so the test reads the filter's names from the monitoring contract
//! (crates/pierre-logging/monitoring-contract.txt) and makes the limiter log
//! the line: a foreground refusal must match it, and a
//! background one, the share doing its job, must not.

use std::sync::Arc;

use pierre_providers::request_budget::{
    in_background, ProviderRateLimiter, RequestBudget, ONE_DAY,
};
use pierre_test_support::db::create_test_db;
use pierre_test_support::log_capture::{self, CapturedEvent};
use pierre_test_support::monitoring_contract;

/// The app the refused requests are signed by.
const APP: &str = "alert-test-app";

/// What the `provider_budget_spent` metric matches: the `rust.target` label,
/// the exact message, and the payload fields its labels are extracted from.
struct AlertFilter {
    target: String,
    message: String,
    fields: Vec<String>,
}

impl AlertFilter {
    fn matches(&self, line: &CapturedEvent) -> bool {
        line.target == self.target && line.message() == Some(self.message.as_str())
    }
}

fn alert_filter() -> AlertFilter {
    // Read as data, not code: the metric's filter and the log line are joined
    // by nothing at runtime, so this parity check reads the names the contract
    // lists (and chantier holds the terraform to) and makes the limiter emit
    // the line.
    AlertFilter {
        target: monitoring_contract::value("metric.provider_budget_spent.target_equals")
            .expect("the monitoring contract lists this key once")
            .to_owned(),
        message: monitoring_contract::value("metric.provider_budget_spent.message_equals")
            .expect("the monitoring contract lists this key once")
            .to_owned(),
        fields: monitoring_contract::values("metric.provider_budget_spent.extract")
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

#[tokio::test]
async fn the_alert_counts_the_foreground_refusal_the_limiter_logs_and_only_that() {
    let filter = alert_filter();
    assert!(
        !filter.fields.is_empty(),
        "the provider_budget_spent metric extracts no label from the payload"
    );
    let (lines, _guard) = log_capture::capture_events();

    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let limiter = Arc::new(ProviderRateLimiter::new(
        Arc::clone(&repos.usage_counters),
        Arc::clone(&repos.provider_connections),
    ));
    // A day of four: one background request (25%) spends the background
    // share, three more spend the day.
    limiter.set_budgets("strava", &[(4, ONE_DAY)]);
    let budget = RequestBudget::new(limiter, APP.to_owned(), None);

    in_background(budget.admit("strava"))
        .await
        .expect("the first background request fits the background share");
    in_background(budget.admit("strava"))
        .await
        .expect_err("a background request past its share is refused");
    assert!(
        !lines.events().iter().any(|line| filter.matches(line)),
        "bug: a background refusal, the share doing its job, would page: {:?}",
        lines.events()
    );

    for _ in 0..3 {
        budget
            .admit("strava")
            .await
            .expect("a foreground request keeps the rest of the day");
    }
    budget
        .admit("strava")
        .await
        .expect_err("a foreground request past the day is refused");

    let paged: Vec<CapturedEvent> = lines
        .events()
        .into_iter()
        .filter(|line| filter.matches(line))
        .collect();
    assert_eq!(
        paged.len(),
        1,
        "bug: the foreground refusal no longer logs the line dravr-chantier's \
         provider_budget_monitoring.tf alerts on ({} / {:?}): {:?}",
        filter.target,
        filter.message,
        lines.events()
    );
    for field in &filter.fields {
        assert!(
            // The message is the filter's own match, never a payload label.
            field != "message" && paged[0].fields.contains_key(field),
            "bug: the refusal line carries no `{field}`, which the alert extracts as a label: {:?}",
            paged[0]
        );
    }
}
