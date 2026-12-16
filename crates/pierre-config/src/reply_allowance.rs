// ABOUTME: How many replies a month each plan carries, at launch and after it, as admin parameters (carnet#1062)
// ABOUTME: Registers reply_allowance.* with the compiled numbers as defaults; pierre-services resolves a payer's allowance from them

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The monthly reply allowances as admin configuration (carnet#1062).
//!
//! A plan carries a number of replies a month. Each number is one parameter,
//! so an override of one plan never moves another:
//!
//! ```text
//! pierre-cli config set reply_allowance.monthly.starter 15 --reason "…"
//! pierre-cli config set reply_allowance.monthly.athlete_plus 60 --user athlete@example.com
//! ```
//!
//! - `reply_allowance.monthly.<tier>`: an athlete plan's own number, and for
//!   the coach plan (`professional`) the pool its athletes share.
//! - `reply_allowance.launch_monthly.<tier>`: an athlete plan's number for a
//!   period that starts on or before the launch window's last day
//!   ([`BILLING_WINDOW_END_KEY`](crate::cohorts::BILLING_WINDOW_END_KEY)).
//! - [`EXTRA_ATHLETE_KEY`]: what each athlete billed above a coach plan's
//!   included count adds to its pool.
//!
//! A value is resolved for the account that pays, user then system-wide.
//! Enterprise carries no limit and has no parameter. They are grouped with
//! the other usage quotas.

use std::collections::HashMap;
use std::hash::BuildHasher;

use pierre_core::models::UserTier;

use crate::admin_definitions::ParameterDefinition;
use crate::admin_types::{ConfigDataType, ParameterRange};

/// Catalog category the parameters are grouped under.
const CATEGORY: &str = "usage_quotas";

/// What each athlete billed above a coach plan's included count adds to the
/// coach's monthly pool.
pub const EXTRA_ATHLETE_KEY: &str = "reply_allowance.monthly_per_extra_athlete";

/// [`EXTRA_ATHLETE_KEY`] while the parameter is unset.
pub const DEFAULT_EXTRA_ATHLETE: i64 = 40;

/// The highest number an allowance accepts.
const MAX_REPLIES: i64 = 100_000;

/// The compiled monthly replies of `tier`; `None` for a plan with no limit.
#[must_use]
pub const fn default_monthly(tier: &UserTier) -> Option<i64> {
    match tier {
        UserTier::Starter => Some(10),
        UserTier::AthletePlus => Some(40),
        UserTier::AthletePro => Some(150),
        UserTier::Professional => Some(640),
        UserTier::Enterprise => None,
    }
}

/// The compiled monthly replies of `tier` for a period that starts in the
/// launch window; `None` for a plan the launch gives nothing more.
#[must_use]
pub const fn default_launch_monthly(tier: &UserTier) -> Option<i64> {
    match tier {
        UserTier::Starter => Some(25),
        UserTier::AthletePlus => Some(50),
        UserTier::AthletePro => Some(150),
        UserTier::Professional | UserTier::Enterprise => None,
    }
}

/// The parameter holding `tier`'s monthly replies.
#[must_use]
pub fn monthly_key(tier: &UserTier) -> String {
    format!("reply_allowance.monthly.{}", tier.as_str())
}

/// The parameter holding `tier`'s monthly replies at launch.
#[must_use]
pub fn launch_monthly_key(tier: &UserTier) -> String {
    format!("reply_allowance.launch_monthly.{}", tier.as_str())
}

/// One allowance parameter.
fn definition(
    key: String,
    display_name: String,
    description: &str,
    default: i64,
) -> ParameterDefinition {
    ParameterDefinition {
        key,
        display_name,
        description: format!(
            "{description} Resolved for the account that pays: user, then system-wide; a tenant \
             row is not read. 0 refuses every reply once billing is open for the account."
        ),
        category: CATEGORY.to_owned(),
        data_type: ConfigDataType::Integer,
        default_value: serde_json::json!(default),
        valid_range: Some(ParameterRange {
            min: serde_json::json!(0),
            max: serde_json::json!(MAX_REPLIES),
            step: Some(1.0),
        }),
        enum_options: None,
        units: Some("replies/month".to_owned()),
        scientific_basis: None,
        env: None,
        is_runtime_configurable: true,
        requires_restart: false,
    }
}

/// Register every `reply_allowance.*` parameter.
pub fn register_reply_allowance<S: BuildHasher>(
    defs: &mut HashMap<String, ParameterDefinition, S>,
) {
    let mut add = |def: ParameterDefinition| {
        defs.insert(def.key.clone(), def);
    };
    for tier in &UserTier::ALL {
        let name = tier.display_name();
        if let Some(default) = default_monthly(tier) {
            add(definition(
                monthly_key(tier),
                format!("Monthly Replies ({name})"),
                &format!("The replies a {name} plan carries each period, with no burst past it."),
                default,
            ));
        }
        if let Some(default) = default_launch_monthly(tier) {
            add(definition(
                launch_monthly_key(tier),
                format!("Monthly Replies at Launch ({name})"),
                &format!(
                    "The replies a {name} plan carries in a period that starts on or before the \
                     billing launch window's last day."
                ),
                default,
            ));
        }
    }
    add(definition(
        EXTRA_ATHLETE_KEY.to_owned(),
        "Monthly Replies per Extra Athlete".to_owned(),
        "What each athlete billed above a coach plan's included count adds to the pool the \
         coach's athletes share.",
        DEFAULT_EXTRA_ATHLETE,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered() -> HashMap<String, ParameterDefinition> {
        let mut defs = HashMap::new();
        register_reply_allowance(&mut defs);
        defs
    }

    #[test]
    fn every_limited_plan_is_one_parameter_defaulting_to_its_compiled_number() {
        let defs = registered();
        for tier in &UserTier::ALL {
            assert_eq!(
                defs.get(&monthly_key(tier))
                    .and_then(|def| def.default_value.as_i64()),
                default_monthly(tier),
                "bug: {tier}'s monthly parameter does not hold its compiled number"
            );
            assert_eq!(
                defs.get(&launch_monthly_key(tier))
                    .and_then(|def| def.default_value.as_i64()),
                default_launch_monthly(tier),
                "bug: {tier}'s launch parameter does not hold its compiled number"
            );
        }
        assert_eq!(
            defs[EXTRA_ATHLETE_KEY].default_value.as_i64(),
            Some(DEFAULT_EXTRA_ATHLETE),
            "bug: the extra athlete's share is not registered"
        );
        assert_eq!(defs.len(), 8, "bug: a parameter nobody reads is registered");
    }

    #[test]
    fn the_launch_never_gives_less_than_the_plan() {
        for tier in &UserTier::ALL {
            if let (Some(launch), Some(after)) =
                (default_launch_monthly(tier), default_monthly(tier))
            {
                assert!(
                    launch >= after,
                    "bug: {tier} gets {launch} replies at launch and {after} after it"
                );
            }
        }
    }
}
