// ABOUTME: What the founding offer takes off an athlete's plan for an alpha tester, as an admin set it
// ABOUTME: One answer for the checkout that applies it and for every text that promises it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The founding offer (carnet#1062): `billing_launch.founding_percent_off` for
//! `billing_launch.founding_months`, until `billing_launch.window_end`. Who is
//! offered it, an account with an alpha membership, is the caller's to check.

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_config::cohorts::{
    DEFAULT_FOUNDING_MONTHS, DEFAULT_FOUNDING_PERCENT_OFF, FOUNDING_MONTHS_KEY,
    FOUNDING_PERCENT_OFF_KEY,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{until_from_date, PercentDiscount};
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use uuid::Uuid;

use super::launch_window_end;

/// The last day of the billing launch window, in Montreal and whole; `None`
/// once it is over at `now`.
///
/// # Errors
///
/// As [`launch_window_end`].
pub async fn open_launch_window(
    config: Option<&dyn AdminConfigLookup>,
    now: Timestamp,
) -> AppResult<Option<CivilDate>> {
    let last_day = launch_window_end(config).await?;
    Ok((now < until_from_date(last_day)?).then_some(last_day))
}

/// What the founding offer takes off an athlete's plan bought at `now`.
///
/// The account's own override is read first, then the system-wide value.
/// `None` once the launch window has ended, or while the offer is set to 0%.
///
/// # Errors
///
/// Returns an internal error when a stored value is out of range (a row
/// edited in the database never went through the catalog's check): the
/// checkout fails rather than sell at a price nobody chose.
pub async fn founding_discount(
    config: Option<&dyn AdminConfigLookup>,
    user_id: Uuid,
    now: Timestamp,
) -> AppResult<Option<PercentDiscount>> {
    if open_launch_window(config, now).await?.is_none() {
        return Ok(None);
    }
    let percent_off = whole_number(
        config,
        Some(user_id),
        FOUNDING_PERCENT_OFF_KEY,
        DEFAULT_FOUNDING_PERCENT_OFF,
    )
    .await?;
    if percent_off == 0 {
        return Ok(None);
    }
    let months = whole_number(
        config,
        Some(user_id),
        FOUNDING_MONTHS_KEY,
        DEFAULT_FOUNDING_MONTHS,
    )
    .await?;
    Ok(Some(PercentDiscount {
        percent_off,
        months,
    }))
}

/// `key` as it applies to `user_id`, their own override first.
///
/// Then the system-wide value, which alone answers for `None` (a visitor);
/// `default` when no configuration is wired or the parameter is unregistered.
///
/// # Errors
///
/// Returns the configuration read's own error, and an internal error for a
/// stored value that is not a whole number in range.
pub(crate) async fn whole_number<T: TryFrom<u64>>(
    config: Option<&dyn AdminConfigLookup>,
    user_id: Option<Uuid>,
    key: &str,
    default: T,
) -> AppResult<T> {
    let Some(config) = config else {
        return Ok(default);
    };
    let user = user_id.map(|user_id| user_id.to_string());
    let scope = ConfigLookupScope {
        user_id: user.as_deref(),
        tenant_id: None,
    };
    let Some(value) = config.get_value(key, scope).await? else {
        return Ok(default);
    };
    value
        .as_u64()
        .and_then(|number| T::try_from(number).ok())
        .ok_or_else(|| AppError::internal(format!("{key} holds {value}, out of its range")))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use async_trait::async_trait;
    use dravr_tronc::dates::Elapsed;
    use pierre_config::cohorts::BILLING_WINDOW_END_KEY;
    use serde_json::{json, Value};

    use super::*;

    /// Admin configuration holding these values and no others.
    struct Stored(HashMap<&'static str, Value>);

    impl Stored {
        /// The window ends on 2027-03-31, and `key` holds `value`.
        fn with(key: &'static str, value: Value) -> Self {
            Self(HashMap::from([
                (BILLING_WINDOW_END_KEY, json!("2027-03-31")),
                (key, value),
            ]))
        }
    }

    #[async_trait]
    impl AdminConfigLookup for Stored {
        async fn get_value(
            &self,
            key: &str,
            _scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            Ok(self.0.get(key).cloned())
        }

        async fn get_override_value(
            &self,
            key: &str,
            scope: ConfigLookupScope<'_>,
        ) -> AppResult<Option<Value>> {
            self.get_value(key, scope).await
        }
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_from_rfc3339(text).unwrap()
    }

    async fn discount(stored: &Stored, now: Timestamp) -> AppResult<Option<PercentDiscount>> {
        founding_discount(Some(stored), Uuid::nil(), now).await
    }

    #[tokio::test]
    async fn the_offer_holds_through_the_last_second_of_the_windows_last_day_in_montreal() {
        let stored = Stored::with(FOUNDING_PERCENT_OFF_KEY, json!(50));
        // Montreal is on daylight time by then: midnight is 04:00 UTC.
        let over = at("2027-04-01T04:00:00Z");
        assert_eq!(
            discount(&stored, over - Elapsed::seconds(1)).await.unwrap(),
            Some(PercentDiscount {
                percent_off: 50,
                months: DEFAULT_FOUNDING_MONTHS
            }),
            "bug: the offer ends before its last day does"
        );
        assert_eq!(
            discount(&stored, over).await.unwrap(),
            None,
            "bug: the offer outlives its last day"
        );
    }

    #[tokio::test]
    async fn a_stored_value_that_is_no_whole_number_is_an_error_and_not_the_default() {
        let now = at("2027-02-01T12:00:00Z");
        for value in [json!("50"), json!(-1), json!(300), json!(12.5), Value::Null] {
            let stored = Stored::with(FOUNDING_PERCENT_OFF_KEY, value.clone());
            assert!(
                discount(&stored, now).await.is_err(),
                "bug: a discount stored as {value} sells at a price nobody chose"
            );
        }
        let stored = Stored::with(FOUNDING_MONTHS_KEY, json!("12"));
        assert!(
            discount(&stored, now).await.is_err(),
            "bug: a length stored as text discounts for a time nobody chose"
        );
    }
}
