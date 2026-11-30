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

use std::error::Error;
use std::fmt;

/// The contract file, compiled in so a test reads the copy it was built with.
const CONTRACT: &str = include_str!("../../pierre-logging/monitoring-contract.txt");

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

/// The contract lists a key not exactly once where a test reads one value.
#[derive(Debug)]
pub struct NotListedOnce {
    key: String,
    found: usize,
}

impl fmt::Display for NotListedOnce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the monitoring contract lists {} {} times, not once",
            self.key, self.found
        )
    }
}

impl Error for NotListedOnce {}

/// The single value the contract lists under `key`: a test reading a marker
/// fails rather than compare against nothing.
///
/// # Errors
///
/// [`NotListedOnce`], naming `key`, when the contract lists it zero or
/// several times.
pub fn value(key: &str) -> Result<&'static str, NotListedOnce> {
    match values(key).as_slice() {
        [one] => Ok(one),
        listed => Err(NotListedOnce {
            key: key.to_owned(),
            found: listed.len(),
        }),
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
    use super::{keys_with_prefix, value, values, CONTRACT};

    #[test]
    fn a_value_keeps_its_trailing_space() {
        assert_eq!(
            value("metric.mcp_tool_quota_exceeded.message_matches").ok(),
            Some("^Tool call quota exceeded: "),
            "the parser must keep everything between the quotes, trailing space included"
        );
    }

    #[test]
    fn a_repeated_key_lists_every_value_in_order() {
        assert_eq!(
            values("metric.provider_budget_spent.extract"),
            ["provider", "app"],
            "the parser must list a repeated key's values in file order"
        );
    }

    #[test]
    fn an_absent_key_lists_nothing_and_its_error_names_it() {
        let key = "metric.no_such_metric.message_matches";
        assert_eq!(
            values(key),
            Vec::<&str>::new(),
            "the parser invented a value for an absent key"
        );
        let error = value(key).expect_err("an absent key has no single value");
        assert_eq!(
            error.to_string(),
            format!("the monitoring contract lists {key} 0 times, not once"),
            "the error must name the key a test asked for"
        );
    }

    #[test]
    fn a_repeated_key_has_no_single_value() {
        let error = value("metric.provider_budget_spent.extract")
            .expect_err("a repeated key has no single value");
        assert!(
            error
                .to_string()
                .contains("provider_budget_spent.extract 2 times"),
            "the error must name the key and how often it is listed: {error}"
        );
    }

    #[test]
    fn keys_are_listed_once_each() {
        let keys = keys_with_prefix("log_exclusion.group_invite_request_urls.");
        assert_eq!(
            keys,
            [
                "log_exclusion.group_invite_request_urls.request_url_matches",
                "log_exclusion.group_invite_request_urls.referer_matches",
            ],
            "a key repeated or listed twice must come back once, in file order"
        );
    }

    /// Every line that is not blank or a comment is `key = "value"`, so a
    /// malformed entry fails here rather than vanish from every lookup.
    #[test]
    fn every_entry_is_a_key_and_a_quoted_value() {
        for line in CONTRACT.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (key, rest) = trimmed
                .split_once('=')
                .unwrap_or_else(|| panic!("the contract has an entry with no `=`: {line}"));
            let key = key.trim();
            let rest = rest.trim();
            assert!(
                !key.is_empty() && !key.contains(char::is_whitespace),
                "the contract has an entry with no single-word key: {line}"
            );
            assert!(
                rest.len() > 2 && rest.starts_with('"') && rest.ends_with('"'),
                "the contract has an entry whose value is not one non-empty quoted string: {line}"
            );
        }
    }

    /// The contract carries names only: no line may hold a threshold or
    /// window key, so a careless addition cannot publish one.
    #[test]
    fn the_contract_holds_no_threshold_or_window() {
        for line in CONTRACT.lines() {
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
