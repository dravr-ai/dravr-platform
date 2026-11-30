// ABOUTME: Reads the monitoring contract, the log markers and metric names the deployment's alerts filter on
// ABOUTME: The parity tests hold the code's log lines to it; dravr-chantier's CI holds the terraform filters to the same file
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The monitoring contract (`crates/pierre-logging/monitoring-contract.txt`).
//!
//! A log-based alert matches the words of a log line, and nothing at runtime
//! joins the two. The contract file is the one copy of those words both sides
//! are checked against: a test here makes the code emit the line and asserts it
//! against [`values`], and dravr-chantier checks its terraform filters against
//! the same file at the platform sha it deployed. The file's header gives the
//! format and the rule that it carries names only, never thresholds.

/// The contract file, compiled in so a test reads the copy it was built with.
pub const CONTRACT: &str = include_str!("../../pierre-logging/monitoring-contract.txt");

/// Every value the contract lists under `key`, in file order.
///
/// A key may repeat to list several values (a metric's extracted fields).
/// The value is everything between the first and the last double quote on
/// the line, verbatim.
#[must_use]
pub fn values(key: &str) -> Vec<&'static str> {
    CONTRACT
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let (name, rest) = line.split_once('=')?;
            if name.trim() != key {
                return None;
            }
            let start = rest.find('"')?;
            let end = rest.rfind('"')?;
            (end > start).then(|| &rest[start + 1..end])
        })
        .collect()
}

/// The single value the contract lists under `key`, or `None` when it lists
/// `key` not exactly once: a test reading a marker fails on `None` rather than
/// compare against nothing.
#[must_use]
pub fn value(key: &str) -> Option<&'static str> {
    match values(key).as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

/// Every key the contract lists that starts with `prefix`, deduplicated, in
/// file order.
#[must_use]
pub fn keys_with_prefix(prefix: &str) -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = Vec::new();
    for line in CONTRACT.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if let Some((name, _)) = line.split_once('=') {
            let name = name.trim();
            if name.starts_with(prefix) && !keys.contains(&name) {
                keys.push(name);
            }
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::{keys_with_prefix, value, values};

    #[test]
    fn a_value_keeps_its_trailing_space() {
        assert_eq!(
            value("metric.mcp_tool_quota_exceeded.message_matches"),
            Some("^Tool call quota exceeded: ")
        );
    }

    #[test]
    fn a_repeated_key_lists_every_value_in_order() {
        assert_eq!(
            values("metric.provider_budget_spent.extract"),
            ["provider", "app"]
        );
    }

    #[test]
    fn an_absent_key_lists_nothing() {
        assert_eq!(
            values("metric.no_such_metric.message_matches"),
            Vec::<&str>::new()
        );
        assert_eq!(value("metric.no_such_metric.message_matches"), None);
    }

    #[test]
    fn a_repeated_key_has_no_single_value() {
        assert_eq!(value("metric.provider_budget_spent.extract"), None);
    }

    #[test]
    fn keys_are_listed_once_each() {
        let keys = keys_with_prefix("log_exclusion.group_invite_request_urls.");
        assert_eq!(
            keys,
            [
                "log_exclusion.group_invite_request_urls.request_url_matches",
                "log_exclusion.group_invite_request_urls.referer_matches",
            ]
        );
    }

    /// The contract carries names only: no line may hold a threshold or
    /// window key, so a careless addition cannot publish one.
    #[test]
    fn the_contract_holds_no_threshold_or_window() {
        for line in super::CONTRACT.lines() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            let key = line.split_once('=').map_or("", |(key, _)| key);
            for word in [
                "threshold",
                "window",
                "duration",
                "channel",
                "project",
                "billing",
            ] {
                assert!(
                    !key.contains(word),
                    "the monitoring contract lists names only, not {word}: {line}"
                );
            }
        }
    }
}
