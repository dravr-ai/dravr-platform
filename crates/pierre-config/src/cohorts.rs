// ABOUTME: The default end date of each user cohort, the alpha fair-use ceiling, the launch window's end and the billing switch (carnet#2026)
// ABOUTME: Registers the keys and owns their grammar — a YYYY-MM-DD date or "none" — so the write path and the resolver read one rule

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The default end date of a cohort membership as admin configuration
//! (carnet#2026).
//!
//! `cohort.alpha.default_until`: the last day an alpha membership holds when
//! the admin who grants it names no end, read in Montreal (see
//! `pierre_core::models::until_from_date`). Every designation path takes it
//! from here: the admin API and `pierre-cli user cohort set`, an alpha
//! invitation and a signup code minted for the cohort. Set with
//! `pierre-cli config set`, read system-wide only: a tenant or user row is
//! never read.
//!
//! The value is text: a `YYYY-MM-DD` date, or [`NO_END`] for a membership with
//! no end. Default [`DEFAULT_ALPHA_UNTIL`], the end of the alpha window the
//! 2026-12-06 price card settled. `cohort.staff.default_until` defaults to
//! [`NO_END`]: a staff account stays staff until an admin removes it.
//! `cohort.founding_coach.default_until` does too: the offer ends at the
//! billing provider, by its own redemptions.
//!
//! [`FAIR_USE_CEILING_KEY`] (`fair_use.monthly_cost_ceiling_usd`): the
//! month-to-date LLM cost, in US dollars, under which an active alpha
//! membership lifts the reply caps. Above it the account's tier caps apply
//! again. Default [`DEFAULT_FAIR_USE_CEILING_USD`], the "about US$30 a month"
//! of the 2026-12-06 price card §7. Staff lifts every cap and reads no
//! ceiling. Grouped under the cohort category, since only a cohort reads it.
//!
//! [`BILLING_WINDOW_END_KEY`] (`billing_launch.window_end`): the last day of
//! the billing launch window, read in Montreal, the day the founding offer for
//! alpha testers ends and the last day a period takes the launch's monthly
//! replies. Every alpha member is reminded in their agent thread 14
//! days before it. Default [`DEFAULT_BILLING_WINDOW_END`]. A date only: the
//! window always ends. Grouped under the cohort category: the alpha reminder,
//! the founding offer and the monthly replies read it.
//!
//! [`FOUNDING_PERCENT_OFF_KEY`] (`billing_launch.founding_percent_off`) and
//! [`FOUNDING_MONTHS_KEY`] (`billing_launch.founding_months`): what that offer
//! takes off an athlete's plan and for how long, by default half of it for a
//! year. 0 percent ends the offer, 100 waives the price. Read per athlete, so
//! a `--user` override changes it for one account.
//!
//! [`BILLING_OPEN_KEY`] (`billing_launch.open`): whether an account may buy a
//! plan, and whether its plan's monthly replies
//! ([`crate::reply_allowance`]) and the free plan's tool calls limit it.
//! Closed until it is set, and read per account: a `--user` override opens
//! billing for one account before everyone. Grouped beside the launch
//! window's end.

use std::collections::HashMap;
use std::hash::BuildHasher;

use dravr_tronc::dates::CivilDate;
use pierre_core::models::UserCohort;

use crate::admin_definitions::ParameterDefinition;
use crate::admin_types::{ConfigDataType, ParameterRange};

/// Catalog category the parameters are grouped under.
pub const CATEGORY: &str = "cohort";

/// The alpha cohort's default end date.
pub const ALPHA_DEFAULT_UNTIL_KEY: &str = "cohort.alpha.default_until";

/// The alpha cohort's end date while the parameter is unset.
pub const DEFAULT_ALPHA_UNTIL: &str = "2027-01-31";

/// The staff cohort's default end date.
pub const STAFF_DEFAULT_UNTIL_KEY: &str = "cohort.staff.default_until";

/// The founding coach cohort's default end date.
pub const FOUNDING_COACH_DEFAULT_UNTIL_KEY: &str = "cohort.founding_coach.default_until";

/// The value that names a membership with no end date.
pub const NO_END: &str = "none";

/// The month-to-date LLM cost, in US dollars, under which an active alpha
/// membership lifts the reply caps.
pub const FAIR_USE_CEILING_KEY: &str = "fair_use.monthly_cost_ceiling_usd";

/// The fair-use ceiling while the parameter is unset, in US dollars.
pub const DEFAULT_FAIR_USE_CEILING_USD: f64 = 30.0;

/// The largest ceiling an admin may set, in US dollars.
const MAX_FAIR_USE_CEILING_USD: f64 = 10_000.0;

/// The last day of the billing launch window, when the founding offer ends.
pub const BILLING_WINDOW_END_KEY: &str = "billing_launch.window_end";

/// The launch window's last day while the parameter is unset.
pub const DEFAULT_BILLING_WINDOW_END: &str = "2027-03-31";

/// The percentage the founding offer takes off an athlete's plan.
pub const FOUNDING_PERCENT_OFF_KEY: &str = "billing_launch.founding_percent_off";

/// The founding offer's percentage while the parameter is unset.
pub const DEFAULT_FOUNDING_PERCENT_OFF: u8 = 50;

/// How many months of invoices the founding offer discounts.
pub const FOUNDING_MONTHS_KEY: &str = "billing_launch.founding_months";

/// The founding offer's length while the parameter is unset.
pub const DEFAULT_FOUNDING_MONTHS: u32 = 12;

/// The longest founding offer an admin may set, in months.
const MAX_FOUNDING_MONTHS: u32 = 60;

/// Whether an account may buy a plan and is held to its plan's replies;
/// `false` until an admin opens it.
pub const BILLING_OPEN_KEY: &str = "billing_launch.open";

/// The parameter holding `cohort`'s default end date.
#[must_use]
pub const fn default_until_key(cohort: UserCohort) -> &'static str {
    match cohort {
        UserCohort::Alpha => ALPHA_DEFAULT_UNTIL_KEY,
        UserCohort::Staff => STAFF_DEFAULT_UNTIL_KEY,
        UserCohort::FoundingCoach => FOUNDING_COACH_DEFAULT_UNTIL_KEY,
    }
}

/// `cohort`'s default end date while its parameter is unset, as the parameter
/// would hold it.
#[must_use]
pub const fn compiled_default_until(cohort: UserCohort) -> &'static str {
    match cohort {
        UserCohort::Alpha => DEFAULT_ALPHA_UNTIL,
        UserCohort::Staff | UserCohort::FoundingCoach => NO_END,
    }
}

/// Read an end date as an admin writes one: [`NO_END`] (any case) for no end,
/// otherwise a `YYYY-MM-DD` date, the last day the membership holds.
///
/// # Errors
///
/// Returns a sentence naming the two accepted forms when the text is neither.
pub fn parse_until(text: &str) -> Result<Option<CivilDate>, String> {
    let trimmed = text.trim();
    if trimmed.eq_ignore_ascii_case(NO_END) {
        return Ok(None);
    }
    trimmed.parse::<CivilDate>().map(Some).map_err(|e| {
        format!("'{text}' is not an end date: write YYYY-MM-DD, or {NO_END} for no end ({e})")
    })
}

/// Read the launch window's last day as an admin writes it: a `YYYY-MM-DD`
/// date. Unlike a cohort's end, the window always ends, so `none` is refused.
///
/// # Errors
///
/// Returns a sentence naming the accepted form when the text is not a date.
pub fn parse_window_end(text: &str) -> Result<CivilDate, String> {
    text.trim().parse::<CivilDate>().map_err(|e| {
        format!("'{text}' is not the launch window's last day: write YYYY-MM-DD ({e})")
    })
}

/// Why `value` cannot be stored under `key` when `key` holds a cohort's end
/// or the launch window's end; `None` otherwise.
#[must_use]
pub fn shape_error(key: &str, value: &serde_json::Value) -> Option<String> {
    if key == BILLING_WINDOW_END_KEY {
        return parse_window_end(value.as_str()?).err();
    }
    if !UserCohort::ALL
        .into_iter()
        .any(|cohort| default_until_key(cohort) == key)
    {
        return None;
    }
    let text = value.as_str()?;
    parse_until(text).err()
}

/// Register one default end date per cohort, the alpha fair-use ceiling, the
/// launch window's end, the founding offer and the billing switch.
pub fn register_cohorts<S: BuildHasher>(defs: &mut HashMap<String, ParameterDefinition, S>) {
    for cohort in UserCohort::ALL {
        let key = default_until_key(cohort);
        defs.insert(
            key.to_owned(),
            ParameterDefinition {
                key: key.to_owned(),
                display_name: format!("Default End of the {} Cohort", cohort.label()),
                description: format!(
                    "The last day a {label} membership holds when the admin who grants it names \
                     no end: through the admin API, pierre-cli user cohort set, an invitation or a \
                     signup code. YYYY-MM-DD, read in Montreal, or {NO_END} for no end. Changing it \
                     moves no existing membership. Read system-wide only.",
                    label = cohort.label()
                ),
                category: CATEGORY.to_owned(),
                data_type: ConfigDataType::String,
                default_value: serde_json::json!(compiled_default_until(cohort)),
                valid_range: None,
                enum_options: None,
                units: None,
                scientific_basis: None,
                env: None,
                is_runtime_configurable: true,
                requires_restart: false,
            },
        );
    }
    defs.insert(
        FAIR_USE_CEILING_KEY.to_owned(),
        ParameterDefinition {
            key: FAIR_USE_CEILING_KEY.to_owned(),
            display_name: "Alpha Fair-Use Monthly Cost Ceiling".to_owned(),
            description: "The month-to-date LLM cost, in US dollars, under which an active alpha \
                          membership lifts the account's reply and message caps. Once what the \
                          account's own requests cost this UTC month reaches it, whoever's seat \
                          pays, the tier caps apply again until the month turns. Token and tool-call caps still apply to \
                          alpha. Staff lifts every cap and reads no ceiling. Read system-wide \
                          only."
                .to_owned(),
            category: CATEGORY.to_owned(),
            data_type: ConfigDataType::Float,
            default_value: serde_json::json!(DEFAULT_FAIR_USE_CEILING_USD),
            valid_range: Some(ParameterRange {
                min: serde_json::json!(0.0),
                max: serde_json::json!(MAX_FAIR_USE_CEILING_USD),
                step: Some(1.0),
            }),
            enum_options: None,
            units: Some("USD/month".to_owned()),
            scientific_basis: None,
            env: None,
            is_runtime_configurable: true,
            requires_restart: false,
        },
    );
    defs.insert(
        BILLING_WINDOW_END_KEY.to_owned(),
        ParameterDefinition {
            key: BILLING_WINDOW_END_KEY.to_owned(),
            display_name: "End of the Billing Launch Window".to_owned(),
            description: "The last day of the billing launch window, YYYY-MM-DD read in \
                          Montreal: the founding offer for alpha testers ends with it, and no \
                          checkout started after that day carries it. The launch's larger \
                          monthly reply allowances end with it too. Every \
                          alpha member, ended memberships included, is reminded in their agent \
                          thread 14 days before. Moving it owes each member a new reminder. \
                          Read system-wide only."
                .to_owned(),
            category: CATEGORY.to_owned(),
            data_type: ConfigDataType::String,
            default_value: serde_json::json!(DEFAULT_BILLING_WINDOW_END),
            valid_range: None,
            enum_options: None,
            units: None,
            scientific_basis: None,
            env: None,
            is_runtime_configurable: true,
            requires_restart: false,
        },
    );
    register_founding_offer(defs);
    defs.insert(
        BILLING_OPEN_KEY.to_owned(),
        ParameterDefinition {
            key: BILLING_OPEN_KEY.to_owned(),
            display_name: "Billing Open".to_owned(),
            description: "Whether an account may buy a plan. While it is off, every checkout is \
                          refused, subscriptions that already exist are untouched, replies are \
                          recorded and limit nobody, and the free plan's daily tool calls are \
                          those of a paid plan. A coach's switch decides for the athletes their \
                          plan pays for. Resolved per account: user, then system-wide; a tenant \
                          row is not read. Open it for one account with --user before opening it \
                          for everyone."
                .to_owned(),
            category: CATEGORY.to_owned(),
            data_type: ConfigDataType::Boolean,
            default_value: serde_json::json!(false),
            valid_range: None,
            enum_options: None,
            units: None,
            scientific_basis: None,
            env: None,
            is_runtime_configurable: true,
            requires_restart: false,
        },
    );
}

/// Register what the founding offer takes off an athlete's plan and for how
/// long.
fn register_founding_offer<S: BuildHasher>(defs: &mut HashMap<String, ParameterDefinition, S>) {
    for (key, display_name, description, default, (min, max), units) in [
        (
            FOUNDING_PERCENT_OFF_KEY,
            "Founding Offer Discount",
            "The percentage the founding offer takes off an athlete's plan, for every account \
             with an alpha membership, ended ones included, that buys Plus or Pro before the \
             launch window ends. Applied at checkout with no code to type. 0 ends the offer, and \
             no reminder or banner mentions it; 100 waives the price, and the plan bills in full \
             once the offer's months are over. \
             Changing it moves no plan already bought. Resolved per account: user, then \
             system-wide; a tenant row is not read.",
            u32::from(DEFAULT_FOUNDING_PERCENT_OFF),
            (0, 100),
            "%",
        ),
        (
            FOUNDING_MONTHS_KEY,
            "Founding Offer Length",
            "How many months the founding offer discounts what is billed, from the day the plan is \
             bought. A yearly invoice billed within them is discounted whole: up to 12 months, a \
             plan paid by the year has its first year discounted, past 12 its second one too, \
             past 24 its third, and so on. Changing it moves no plan already bought. Resolved per \
             account: user, then system-wide; a tenant row is not read.",
            DEFAULT_FOUNDING_MONTHS,
            (1, MAX_FOUNDING_MONTHS),
            "months",
        ),
    ] {
        defs.insert(
            key.to_owned(),
            ParameterDefinition {
                key: key.to_owned(),
                display_name: display_name.to_owned(),
                description: description.to_owned(),
                category: CATEGORY.to_owned(),
                data_type: ConfigDataType::Integer,
                default_value: serde_json::json!(default),
                valid_range: Some(ParameterRange {
                    min: serde_json::json!(min),
                    max: serde_json::json!(max),
                    step: Some(1.0),
                }),
                enum_options: None,
                units: Some(units.to_owned()),
                scientific_basis: None,
                env: None,
                is_runtime_configurable: true,
                requires_restart: false,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin_types::validate_parameter_value;

    #[test]
    fn a_date_or_none_is_an_end_and_anything_else_is_refused() {
        assert_eq!(
            parse_until("2027-01-31").unwrap(),
            Some(CivilDate::from_ymd(2027, 1, 31).unwrap())
        );
        assert_eq!(parse_until("none").unwrap(), None);
        assert_eq!(parse_until(" NONE ").unwrap(), None);
        for text in ["", "never", "2027-02-30", "31/01/2027", "2027-01"] {
            assert!(parse_until(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn only_a_cohort_default_has_this_shape_check() {
        assert!(shape_error(ALPHA_DEFAULT_UNTIL_KEY, &serde_json::json!("2027-03-31")).is_none());
        assert!(shape_error(ALPHA_DEFAULT_UNTIL_KEY, &serde_json::json!("none")).is_none());
        assert!(shape_error(ALPHA_DEFAULT_UNTIL_KEY, &serde_json::json!("soon")).is_some());
        assert!(shape_error("calendar.read_horizon_days", &serde_json::json!("soon")).is_none());
    }

    #[test]
    fn the_window_end_is_a_date_and_never_none() {
        assert_eq!(
            parse_window_end("2027-03-31"),
            Ok(CivilDate::from_ymd(2027, 3, 31).unwrap())
        );
        for text in ["none", "", "2027-02-30", "31/03/2027"] {
            assert!(parse_window_end(text).is_err(), "{text:?} was accepted");
        }
        assert!(shape_error(BILLING_WINDOW_END_KEY, &serde_json::json!("2027-04-30")).is_none());
        assert!(shape_error(BILLING_WINDOW_END_KEY, &serde_json::json!("none")).is_some());
    }

    // The compiled defaults themselves (2027-01-31, 2027-03-31, US$30) are
    // pinned by behaviour where they act: admin_cohorts_test,
    // cohort_reminder_test and alpha_quota_test.
    #[test]
    fn the_window_end_registers_its_default_under_the_cohort_category() {
        let mut defs = HashMap::new();
        register_cohorts(&mut defs);
        let def = &defs[BILLING_WINDOW_END_KEY];
        assert_eq!(
            def.category, CATEGORY,
            "bug: the window end is listed outside the cohort category"
        );
        assert_eq!(
            def.data_type,
            ConfigDataType::String,
            "bug: the window end is not stored as text"
        );
        assert!(
            parse_window_end(def.default_value.as_str().unwrap()).is_ok(),
            "bug: the compiled window end is not a date"
        );
    }

    #[test]
    fn the_founding_offer_takes_a_whole_percentage_up_to_a_waived_price() {
        let mut defs = HashMap::new();
        register_cohorts(&mut defs);
        for (key, accepted, refused) in [
            (
                FOUNDING_PERCENT_OFF_KEY,
                [0, 100],
                [serde_json::json!(101), serde_json::json!(12.5)],
            ),
            (
                FOUNDING_MONTHS_KEY,
                [1, 60],
                [serde_json::json!(0), serde_json::json!(61)],
            ),
        ] {
            let def = &defs[key];
            assert!(
                validate_parameter_value(def, &def.default_value).is_ok(),
                "bug: {key}'s compiled default is out of its own range"
            );
            for value in accepted {
                assert!(
                    validate_parameter_value(def, &serde_json::json!(value)).is_ok(),
                    "bug: {key} refuses {value}"
                );
            }
            for value in refused {
                assert!(
                    validate_parameter_value(def, &value).is_err(),
                    "bug: {key} accepts {value}"
                );
            }
        }
    }

    #[test]
    fn billing_registers_closed_as_a_switch_an_admin_flips_at_runtime() {
        let mut defs = HashMap::new();
        register_cohorts(&mut defs);
        let def = &defs[BILLING_OPEN_KEY];
        assert_eq!(
            def.default_value,
            serde_json::json!(false),
            "bug: a server nobody configured sells plans"
        );
        assert_eq!(
            def.data_type,
            ConfigDataType::Boolean,
            "bug: the billing switch takes something other than true or false"
        );
        assert!(
            def.is_runtime_configurable && !def.requires_restart && def.env.is_none(),
            "bug: the billing switch needs a restart or an environment variable"
        );
    }

    #[test]
    fn every_cohort_registers_a_default_that_parses() {
        let mut defs = HashMap::new();
        register_cohorts(&mut defs);
        for cohort in UserCohort::ALL {
            let def = &defs[default_until_key(cohort)];
            let text = def.default_value.as_str().unwrap();
            assert!(
                parse_until(text).is_ok(),
                "bug: {}'s compiled default is not an end date",
                cohort.label()
            );
        }
        assert_eq!(
            parse_until(
                defs[STAFF_DEFAULT_UNTIL_KEY]
                    .default_value
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
            None,
            "bug: a staff membership ends by default"
        );
    }

    #[test]
    fn the_fair_use_ceiling_registers_as_a_number_under_the_cohort_category() {
        let mut defs = HashMap::new();
        register_cohorts(&mut defs);
        let def = &defs[FAIR_USE_CEILING_KEY];
        assert_eq!(
            def.category, CATEGORY,
            "bug: the fair-use ceiling is listed outside the cohort category"
        );
        assert_eq!(
            def.data_type,
            ConfigDataType::Float,
            "bug: the fair-use ceiling is not a number, so the quota check falls back to its default"
        );
    }
}
