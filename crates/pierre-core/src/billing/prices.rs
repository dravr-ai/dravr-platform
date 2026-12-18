// ABOUTME: The price catalogue the platform sells from — which product, interval and currency each lookup key names
// ABOUTME: Read from catalogue.json, the file the Stripe account is built from, so no price or price id is configured anywhere else
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Prices
//!
//! `catalogue.json` declares what Dravr sells: each price's lookup key, the
//! product it belongs to, how often it bills and its amount per currency. The
//! same file builds the Stripe account (`scripts/billing`), so a lookup key
//! here names the same price there.
//!
//! A real provider serves this book with the amounts its own price list
//! holds; the [`DummyProvider`](super::dummy::DummyProvider) serves it as it
//! is written.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::models::UserTier;

/// The catalogue file, compiled in.
const CATALOGUE: &str = include_str!("catalogue.json");

/// How often a price bills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BillingInterval {
    /// Every month.
    #[default]
    Month,
    /// Every year.
    Year,
}

impl BillingInterval {
    /// The interval's slug, as the catalogue, Stripe and the API spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Year => "year",
        }
    }
}

impl fmt::Display for BillingInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a price counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceUsage {
    /// A quantity set on the subscription.
    Licensed,
    /// Usage reported as it happens.
    Metered,
}

impl PriceUsage {
    /// The usage type as the catalogue and Stripe spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Licensed => "licensed",
            Self::Metered => "metered",
        }
    }
}

/// A product of the catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogueProduct {
    /// An athlete's first paid plan.
    AthletePlus,
    /// An athlete's larger paid plan.
    AthletePro,
    /// The coach's plan.
    CoachSeat,
    /// One athlete above the ones the coach's plan includes.
    CoachExtraAthlete,
    /// Replies past a plan's allowance.
    ExtraReplies,
}

impl CatalogueProduct {
    /// The tier the product buys, or `None` for an add-on, which buys none.
    #[must_use]
    pub const fn plan_tier(self) -> Option<UserTier> {
        match self {
            Self::AthletePlus => Some(UserTier::AthletePlus),
            Self::AthletePro => Some(UserTier::AthletePro),
            Self::CoachSeat => Some(UserTier::Professional),
            Self::CoachExtraAthlete | Self::ExtraReplies => None,
        }
    }
}

/// An amount per currency, keyed by lowercase ISO-4217 code, in the
/// currency's smallest unit.
pub type Amounts = BTreeMap<String, i64>;

/// One price of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CataloguePrice {
    /// The stable name the provider publishes the price under.
    pub lookup_key: String,
    /// The product it sells.
    pub product: CatalogueProduct,
    /// How often it bills.
    pub interval: BillingInterval,
    /// What it counts.
    pub usage: PriceUsage,
    /// Its amount in each currency.
    pub amounts: Amounts,
}

/// Everything Dravr sells, with its amounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceBook {
    /// The currency a buyer is shown when nothing says another.
    pub default_currency: String,
    /// Every currency a price is sold in, the default first.
    pub currencies: Vec<String>,
    /// Whether the amounts carry tax (`exclusive`: added on top).
    pub tax_behavior: String,
    /// Every price, in catalogue order.
    pub prices: Vec<CataloguePrice>,
    /// The event name every extra reply is reported to the provider's meter
    /// under.
    pub meter_event_name: String,
}

/// `catalogue.json`, the keys this book reads.
#[derive(Deserialize)]
struct CatalogueFile {
    currency: String,
    currency_options: Vec<String>,
    tax_behavior: String,
    products: Vec<CatalogueFileProduct>,
    meter: CatalogueFileMeter,
}

/// The meter block of `catalogue.json`, the key this book reads.
#[derive(Deserialize)]
struct CatalogueFileMeter {
    event_name: String,
}

#[derive(Deserialize)]
struct CatalogueFileProduct {
    key: CatalogueProduct,
    prices: Vec<CatalogueFilePrice>,
}

#[derive(Deserialize)]
struct CatalogueFilePrice {
    lookup_key: String,
    interval: BillingInterval,
    usage_type: PriceUsage,
    amounts: Amounts,
}

impl PriceBook {
    /// The book `catalogue.json` declares.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when the compiled-in file does not read
    /// as a catalogue.
    pub fn catalogue() -> AppResult<Self> {
        let file: CatalogueFile = serde_json::from_str(CATALOGUE)
            .map_err(|e| AppError::config(format!("the price catalogue does not read: {e}")))?;
        let mut currencies = vec![file.currency.clone()];
        currencies.extend(file.currency_options);
        let prices = file
            .products
            .into_iter()
            .flat_map(|product| {
                let sold = product.key;
                product.prices.into_iter().map(move |price| CataloguePrice {
                    lookup_key: price.lookup_key,
                    product: sold,
                    interval: price.interval,
                    usage: price.usage_type,
                    amounts: price.amounts,
                })
            })
            .collect();
        Ok(Self {
            default_currency: file.currency,
            currencies,
            tax_behavior: file.tax_behavior,
            prices,
            meter_event_name: file.meter.event_name,
        })
    }

    /// The price published under `lookup_key`.
    #[must_use]
    pub fn price(&self, lookup_key: &str) -> Option<&CataloguePrice> {
        self.prices
            .iter()
            .find(|price| price.lookup_key == lookup_key)
    }

    /// The prices `tier` is sold at, one per interval. Empty for a tier that
    /// is free or sold by quote.
    pub fn plan_prices(&self, tier: &UserTier) -> impl Iterator<Item = &CataloguePrice> {
        let tier = tier.clone();
        self.prices
            .iter()
            .filter(move |price| price.product.plan_tier().as_ref() == Some(&tier))
    }

    /// The price `tier` is sold at by the `interval`.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error when the plan is not sold that way.
    pub fn plan_price(
        &self,
        tier: &UserTier,
        interval: BillingInterval,
    ) -> AppResult<&CataloguePrice> {
        self.plan_prices(tier)
            .find(|price| price.interval == interval)
            .ok_or_else(|| {
                AppError::invalid_input(format!(
                    "the '{}' plan is not sold by the {interval}",
                    tier.as_str()
                ))
            })
    }

    /// The price of one athlete above the ones the coach's plan includes.
    #[must_use]
    pub fn extra_athlete(&self) -> Option<&CataloguePrice> {
        self.prices
            .iter()
            .find(|price| price.product == CatalogueProduct::CoachExtraAthlete)
    }

    /// The price of one reply past `tier`'s allowance, or `None` for a tier
    /// that sells none.
    #[must_use]
    pub fn extra_reply(&self, tier: &UserTier) -> Option<&CataloguePrice> {
        let lookup_key = match tier {
            UserTier::AthletePlus => "reply_overage_plus",
            UserTier::AthletePro | UserTier::Professional => "reply_overage",
            UserTier::Starter | UserTier::Enterprise => return None,
        };
        self.price(lookup_key)
    }

    /// `currency` as the book spells it, when prices are sold in it.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error naming the currencies sold.
    pub fn sold_currency(&self, currency: &str) -> AppResult<&str> {
        self.currencies
            .iter()
            .find(|sold| sold.eq_ignore_ascii_case(currency))
            .map(String::as_str)
            .ok_or_else(|| {
                AppError::invalid_input(format!(
                    "plans are not sold in '{currency}'; choose one of: {}",
                    self.currencies.join(", ")
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> PriceBook {
        PriceBook::catalogue().expect("the compiled-in catalogue reads")
    }

    #[test]
    fn every_price_has_an_amount_in_every_currency_and_a_key_of_its_own() {
        let book = book();
        assert_eq!(
            book.currencies.first(),
            Some(&book.default_currency),
            "bug: the default currency is not the first one sold"
        );
        for price in &book.prices {
            for currency in &book.currencies {
                assert!(
                    price
                        .amounts
                        .get(currency)
                        .is_some_and(|amount| *amount > 0),
                    "bug: {} has no amount in {currency}",
                    price.lookup_key
                );
            }
            assert_eq!(
                book.prices
                    .iter()
                    .filter(|other| other.lookup_key == price.lookup_key)
                    .count(),
                1,
                "bug: two prices share the key {}",
                price.lookup_key
            );
        }
    }

    #[test]
    fn a_lookup_key_names_the_plan_it_sells() {
        let book = book();
        for (lookup_key, tier) in [
            ("athlete_plus_monthly", Some(UserTier::AthletePlus)),
            ("athlete_plus_annual", Some(UserTier::AthletePlus)),
            ("athlete_pro_monthly", Some(UserTier::AthletePro)),
            ("athlete_pro_annual", Some(UserTier::AthletePro)),
            ("coach_seat_monthly", Some(UserTier::Professional)),
            ("coach_extra_athlete_monthly", None),
            ("reply_overage_plus", None),
            ("reply_overage", None),
        ] {
            let price = book.price(lookup_key).expect("the key is in the catalogue");
            assert_eq!(
                price.product.plan_tier(),
                tier,
                "bug: {lookup_key} sells another tier"
            );
        }
    }

    #[test]
    fn each_plan_is_found_by_tier_and_interval() {
        let book = book();
        for (tier, interval, lookup_key) in [
            (
                UserTier::AthletePlus,
                BillingInterval::Month,
                "athlete_plus_monthly",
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
            assert_eq!(
                book.plan_price(&tier, interval)
                    .map(|price| price.lookup_key.as_str())
                    .ok(),
                Some(lookup_key),
                "bug: {tier} by the {interval} is another price"
            );
        }
        for (tier, interval) in [
            (UserTier::Starter, BillingInterval::Month),
            (UserTier::Enterprise, BillingInterval::Month),
            (UserTier::Professional, BillingInterval::Year),
        ] {
            assert!(
                book.plan_price(&tier, interval).is_err(),
                "bug: {tier} by the {interval} has a price"
            );
        }
    }

    #[test]
    fn only_the_plans_with_extra_replies_have_a_price_for_one() {
        let book = book();
        for tier in &UserTier::ALL {
            let price = book.extra_reply(tier);
            let sold = !matches!(tier, UserTier::Starter | UserTier::Enterprise);
            assert_eq!(price.is_some(), sold, "bug: {tier}'s extra reply price");
            assert!(
                price.is_none_or(|price| price.product == CatalogueProduct::ExtraReplies
                    && price.usage == PriceUsage::Metered),
                "bug: {tier}'s extra reply is not a metered reply price"
            );
        }
        assert!(
            book.extra_athlete().is_some(),
            "bug: the coach's extra athlete has no price"
        );
    }

    #[test]
    fn the_meter_event_name_is_read_from_the_catalogue() {
        let file: serde_json::Value = serde_json::from_str(CATALOGUE).unwrap();
        assert_eq!(
            book().meter_event_name,
            file["meter"]["event_name"],
            "bug: extra replies are reported under a name the catalogue's meter does not count"
        );
    }

    #[test]
    fn a_currency_is_read_in_any_case_and_an_unsold_one_is_refused() {
        let book = book();
        assert_eq!(book.sold_currency("CAD").ok(), Some("cad"));
        let refusal = book
            .sold_currency("jpy")
            .expect_err("no price is sold in yen");
        assert!(
            refusal.message.contains("usd, cad, eur"),
            "bug: the refusal does not name the currencies sold: {}",
            refusal.message
        );
    }
}
