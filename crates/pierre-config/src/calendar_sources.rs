// ABOUTME: How far ahead Dravr reads an athlete's calendars, as one platform-wide admin parameter (carnet#2035)
// ABOUTME: Registers the key and clamps what it holds, so the turn, the strip and the write path read one rule
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The calendar read horizon as admin configuration (carnet#2035).
//!
//! `calendar.read_horizon_days`: how many days, from today, Dravr reads of an
//! athlete's connected calendars when it plans, and the strip draws. Set with
//! `pierre-cli config set`, read system-wide only: a tenant or user row is
//! never read. Default 14, at most 60: past that, the summary the agent reads
//! outgrows its budget.

use std::collections::HashMap;
use std::hash::BuildHasher;

use crate::admin_definitions::ParameterDefinition;
use crate::admin_types::{ConfigDataType, ParameterRange};

/// Catalog category the parameter is grouped under.
pub const CATEGORY: &str = "calendar";

/// Days ahead Dravr reads an athlete's calendars.
pub const READ_HORIZON_DAYS_KEY: &str = "calendar.read_horizon_days";

/// The horizon while the parameter is unset.
pub const DEFAULT_READ_HORIZON_DAYS: u32 = 14;

/// The longest horizon a value may name.
pub const MAX_READ_HORIZON_DAYS: u32 = 60;

/// Register the read horizon.
pub fn register_calendar_sources<S: BuildHasher>(
    defs: &mut HashMap<String, ParameterDefinition, S>,
) {
    defs.insert(
        READ_HORIZON_DAYS_KEY.to_owned(),
        ParameterDefinition {
            key: READ_HORIZON_DAYS_KEY.to_owned(),
            display_name: "Calendar Read Horizon".to_owned(),
            description: "Days ahead, from today, Dravr reads of an athlete's connected \
                calendars when it plans a week, changes a day or runs the check-in, and the \
                Agendas strip draws. Read system-wide only."
                .to_owned(),
            category: CATEGORY.to_owned(),
            data_type: ConfigDataType::Integer,
            default_value: serde_json::json!(DEFAULT_READ_HORIZON_DAYS),
            valid_range: Some(ParameterRange {
                min: serde_json::json!(1),
                max: serde_json::json!(MAX_READ_HORIZON_DAYS),
                step: Some(1.0),
            }),
            enum_options: None,
            units: Some("days".to_owned()),
            scientific_basis: None,
            env: None,
            is_runtime_configurable: true,
            requires_restart: false,
        },
    );
}

/// The horizon a stored value names: the default when unset or not a whole
/// number of days, clamped to `1..=MAX_READ_HORIZON_DAYS`.
#[must_use]
pub fn horizon_from_value(value: Option<&serde_json::Value>) -> u32 {
    value
        .and_then(serde_json::Value::as_u64)
        .map_or(DEFAULT_READ_HORIZON_DAYS, |days| {
            u32::try_from(days)
                .unwrap_or(MAX_READ_HORIZON_DAYS)
                .clamp(1, MAX_READ_HORIZON_DAYS)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unset_or_odd_value_reads_as_the_default_and_a_large_one_is_capped() {
        assert_eq!(
            horizon_from_value(None),
            DEFAULT_READ_HORIZON_DAYS,
            "bug: an unset horizon does not read as the default"
        );
        assert_eq!(
            horizon_from_value(Some(&serde_json::json!("fourteen"))),
            DEFAULT_READ_HORIZON_DAYS,
            "bug: a horizon that is not a whole number of days does not read as the default"
        );
        assert_eq!(
            horizon_from_value(Some(&serde_json::json!(21))),
            21,
            "bug: a horizon inside the range does not read as set"
        );
        assert_eq!(
            horizon_from_value(Some(&serde_json::json!(0))),
            1,
            "bug: a zero horizon is not raised to one day"
        );
        assert_eq!(
            horizon_from_value(Some(&serde_json::json!(365))),
            MAX_READ_HORIZON_DAYS,
            "bug: a horizon past the cap is not capped"
        );
    }

    #[test]
    fn the_parameter_registers_with_its_default() {
        let mut defs = HashMap::new();
        register_calendar_sources(&mut defs);
        assert_eq!(
            defs[READ_HORIZON_DAYS_KEY].default_value,
            serde_json::json!(DEFAULT_READ_HORIZON_DAYS),
            "bug: the horizon does not register under its key with its default"
        );
    }
}
