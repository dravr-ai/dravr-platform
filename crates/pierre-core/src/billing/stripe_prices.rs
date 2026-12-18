// ABOUTME: The Stripe account's prices under the catalogue's lookup keys — checked at boot, read again every few minutes
// ABOUTME: Keeps the last list that matched the catalogue, so an outage at Stripe changes nothing that is sold
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Stripe's price list
//!
//! The catalogue says which lookup keys exist and what each one sells; Stripe
//! says which price id stands behind a key today and what it bills. Changing
//! an amount replaces the price at Stripe and moves the key to the new one,
//! so neither an id nor an amount can be configured here: both are read.
//!
//! The list is read once at boot and again by the first request after
//! [`REFRESH_AFTER`]. A read that fails, or answers a list that does not match
//! the catalogue, leaves the last good one in use and is tried again after
//! [`RETRY_AFTER`].

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use dravr_stripe::{StripeClient, StripeError, StripePrice};
use tracing::{error, info};

use crate::billing::prices::{Amounts, CataloguePrice, CatalogueProduct, PriceBook, PriceUsage};
use crate::errors::{AppError, AppResult};

/// How long a price list is served before the next request reads it again: the
/// longest a price changed at Stripe takes to reach a running server.
const REFRESH_AFTER: Duration = Duration::from_secs(600);

/// How long a failed read waits before the next one is tried.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// The catalogue priced by Stripe, with the price id behind each lookup key.
#[derive(Debug)]
pub(super) struct PricedCatalogue {
    /// The catalogue, each amount the one Stripe bills.
    pub(super) book: Arc<PriceBook>,
    /// Stripe price id by lookup key.
    ids: BTreeMap<String, String>,
    /// The meter (`mtr_…`) every metered price bills from.
    pub(super) meter_id: String,
}

impl PricedCatalogue {
    /// The Stripe price id published under `lookup_key`.
    ///
    /// # Errors
    ///
    /// Returns an internal error for a key the catalogue does not hold: every
    /// key it holds was resolved before this value existed.
    pub(super) fn id(&self, lookup_key: &str) -> AppResult<&str> {
        self.ids
            .get(lookup_key)
            .map(String::as_str)
            .ok_or_else(|| AppError::internal(format!("no Stripe price for '{lookup_key}'")))
    }
}

/// Why the price list could not be taken from Stripe.
#[derive(Debug)]
pub(super) enum PriceListError {
    /// Stripe did not answer: an outage, a timeout or a rate limit.
    Unreachable(StripeError),
    /// Stripe refused the read: a key that is wrong or may not read prices.
    Refused(StripeError),
    /// Stripe's prices are not the catalogue's; the text names each key.
    Mismatch(String),
}

/// Whether Stripe refused the call: a 4xx other than a rate limit, which the
/// same call will meet again. Anything else may pass on its own.
pub(super) const fn stripe_refused(err: &StripeError) -> bool {
    matches!(err, StripeError::Api { status, .. } if *status < 500 && *status != 429)
}

impl From<StripeError> for PriceListError {
    fn from(err: StripeError) -> Self {
        if stripe_refused(&err) {
            Self::Refused(err)
        } else {
            Self::Unreachable(err)
        }
    }
}

impl From<PriceListError> for AppError {
    fn from(err: PriceListError) -> Self {
        match err {
            PriceListError::Unreachable(err) | PriceListError::Refused(err) => {
                Self::external_service("Stripe", format!("the price list did not read: {err}"))
            }
            PriceListError::Mismatch(reason) => Self::config(format!(
                "the Stripe account does not match the price catalogue: {reason}"
            )),
        }
    }
}

/// What has been read so far.
#[derive(Debug)]
struct PriceState {
    /// The last list that matched the catalogue.
    current: Option<Arc<PricedCatalogue>>,
    /// When the next request reads the list again.
    next_read: Instant,
}

/// The price list, shared by every request of the process.
#[derive(Debug)]
pub(super) struct StripePrices {
    client: StripeClient,
    /// The catalogue as it is written: what Stripe's list is checked against.
    catalogue: PriceBook,
    state: RwLock<PriceState>,
}

impl StripePrices {
    /// A list nothing has been read into yet.
    pub(super) fn new(client: StripeClient, catalogue: PriceBook) -> Self {
        Self {
            client,
            catalogue,
            state: RwLock::new(PriceState {
                current: None,
                next_read: Instant::now(),
            }),
        }
    }

    /// The event name extra replies are reported to the meter under, as the
    /// catalogue writes it.
    pub(super) fn meter_event_name(&self) -> &str {
        &self.catalogue.meter_event_name
    }

    /// The product the catalogue sells under `lookup_key`.
    pub(super) fn product(&self, lookup_key: &str) -> Option<CatalogueProduct> {
        self.catalogue.price(lookup_key).map(|price| price.product)
    }

    /// The prices to sell at now, read again from Stripe when they are due.
    ///
    /// One request reads the list while the others are answered from the last
    /// one, so a slow Stripe delays a single caller.
    ///
    /// # Errors
    ///
    /// Returns an error only while no list has matched the catalogue since
    /// the server started.
    pub(super) async fn current(&self) -> AppResult<Arc<PricedCatalogue>> {
        let (held, due) = self.take_turn();
        if !due {
            return held.ok_or_else(|| {
                AppError::external_service("Stripe", "the price list has not been read yet")
            });
        }
        match self.refresh().await {
            Ok(priced) => Ok(priced),
            Err(err) => {
                let err = AppError::from(err);
                error!(error = %err, "Stripe prices did not read; the last list stays in use");
                held.ok_or(err)
            }
        }
    }

    /// The list in use, and whether the caller is the one to read it again.
    fn take_turn(&self) -> (Option<Arc<PricedCatalogue>>, bool) {
        let now = Instant::now();
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let due = now >= state.next_read;
        if due {
            state.next_read = now + RETRY_AFTER;
        }
        (state.current.clone(), due)
    }

    /// Read the list from Stripe now, and keep it when it matches.
    pub(super) async fn refresh(&self) -> Result<Arc<PricedCatalogue>, PriceListError> {
        let keys: Vec<&str> = self
            .catalogue
            .prices
            .iter()
            .map(|price| price.lookup_key.as_str())
            .collect();
        let listed = self.client.list_prices_by_lookup_keys(&keys).await?;
        let priced = Arc::new(price_catalogue(&self.catalogue, &listed)?);
        self.keep(&priced);
        Ok(priced)
    }

    /// Serve `priced` from now on, until the next read is due.
    fn keep(&self, priced: &Arc<PricedCatalogue>) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let moved = state.current.as_ref().is_some_and(|held| {
            held.ids != priced.ids || held.book != priced.book || held.meter_id != priced.meter_id
        });
        state.current = Some(Arc::clone(priced));
        state.next_read = Instant::now() + REFRESH_AFTER;
        drop(state);
        if moved {
            info!("Stripe prices changed; the new ones are in use");
        }
    }
}

/// `catalogue` priced from what Stripe `listed`.
///
/// # Errors
///
/// Returns every way the list departs from the catalogue, each naming its
/// lookup key, and metered prices that bill no meter or different ones. An
/// amount that differs is not one: Stripe bills it, so it is the one shown.
fn price_catalogue(
    catalogue: &PriceBook,
    listed: &[StripePrice],
) -> Result<PricedCatalogue, PriceListError> {
    let mut book = catalogue.clone();
    let mut ids = BTreeMap::new();
    let mut meters = BTreeMap::new();
    let mut problems = Vec::new();
    for price in &mut book.prices {
        match resolve(catalogue, price, listed) {
            Ok(resolved) => {
                ids.insert(price.lookup_key.clone(), resolved.id);
                if let Some(meter) = resolved.meter {
                    meters.insert(meter, price.lookup_key.clone());
                }
                price.amounts = resolved.amounts;
            }
            Err(problem) => problems.push(format!("'{}' {problem}", price.lookup_key)),
        }
    }
    let mut meter_ids = meters.keys();
    let meter_id = match (meter_ids.next(), meter_ids.next()) {
        (Some(meter), None) => Some(meter.clone()),
        (Some(_), Some(_)) => {
            let named: Vec<String> = meters
                .iter()
                .map(|(meter, lookup_key)| format!("'{lookup_key}' on {meter}"))
                .collect();
            problems.push(format!(
                "the metered prices bill different meters ({})",
                named.join(", ")
            ));
            None
        }
        (None, _) => {
            if problems.is_empty() {
                problems.push("no metered price bills a meter".to_owned());
            }
            None
        }
    };
    match meter_id {
        Some(meter_id) if problems.is_empty() => Ok(PricedCatalogue {
            book: Arc::new(book),
            ids,
            meter_id,
        }),
        _ => Err(PriceListError::Mismatch(problems.join("; "))),
    }
}

/// The Stripe price behind one lookup key, as [`resolve`] found it.
struct ResolvedPrice {
    /// Its id.
    id: String,
    /// What it bills in each currency.
    amounts: Amounts,
    /// The meter it bills from, for a metered price.
    meter: Option<String>,
}

/// The Stripe price behind `price`'s lookup key.
///
/// # Errors
///
/// Returns what is wrong with it, to follow the key in a sentence.
fn resolve(
    catalogue: &PriceBook,
    price: &CataloguePrice,
    listed: &[StripePrice],
) -> Result<ResolvedPrice, String> {
    let mut published = listed
        .iter()
        .filter(|candidate| candidate.lookup_key.as_deref() == Some(price.lookup_key.as_str()));
    let Some(found) = published.next() else {
        return Err("has no price".to_owned());
    };
    if published.next().is_some() {
        return Err("names more than one price".to_owned());
    }
    if !found.active {
        return Err(format!("is inactive ({})", found.id));
    }
    let recurring = found
        .recurring
        .as_ref()
        .ok_or_else(|| "is not a recurring price".to_owned())?;
    if recurring.interval != price.interval.as_str() {
        return Err(format!(
            "bills by the {}, not by the {}",
            recurring.interval, price.interval
        ));
    }
    if recurring.usage_type.as_deref() != Some(price.usage.as_str()) {
        return Err(format!("is not a {} price", price.usage.as_str()));
    }
    let meter = match price.usage {
        PriceUsage::Metered => Some(
            recurring
                .meter
                .clone()
                .ok_or_else(|| "bills no meter".to_owned())?,
        ),
        PriceUsage::Licensed => None,
    };
    let amounts = catalogue
        .currencies
        .iter()
        .map(|currency| amount(catalogue, found, currency).map(|amount| (currency.clone(), amount)))
        .collect::<Result<Amounts, String>>()?;
    Ok(ResolvedPrice {
        id: found.id.clone(),
        amounts,
        meter,
    })
}

/// What `price` bills in `currency`, its tax handled as the catalogue says.
fn amount(catalogue: &PriceBook, price: &StripePrice, currency: &str) -> Result<i64, String> {
    let option = price
        .currency_options
        .as_ref()
        .and_then(|options| options.get(currency));
    let (amount, tax_behavior) = match option {
        Some(option) => (option.unit_amount, option.tax_behavior.as_deref()),
        None if price.currency == currency => (price.unit_amount, price.tax_behavior.as_deref()),
        None => return Err(format!("is not sold in {currency}")),
    };
    if tax_behavior != Some(catalogue.tax_behavior.as_str()) {
        return Err(format!(
            "does not bill tax as '{}' in {currency}",
            catalogue.tax_behavior
        ));
    }
    amount.ok_or_else(|| format!("has no whole amount in {currency}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list nothing can be read into: its client calls an address nobody
    /// listens on.
    fn unreachable() -> StripePrices {
        StripePrices::new(
            StripeClient::new("sk_test_stub", "whsec_stub").with_base_url("http://127.0.0.1:9"),
            PriceBook::catalogue().unwrap(),
        )
    }

    /// The catalogue as an account lists it.
    fn priced(prices: &StripePrices) -> Arc<PricedCatalogue> {
        let book = prices.catalogue.clone();
        let ids = book
            .prices
            .iter()
            .map(|price| {
                (
                    price.lookup_key.clone(),
                    format!("price_{}", price.lookup_key),
                )
            })
            .collect();
        Arc::new(PricedCatalogue {
            book: Arc::new(book),
            ids,
            meter_id: "mtr_replies".to_owned(),
        })
    }

    /// Make the next read due now.
    fn expire(prices: &StripePrices) {
        prices.state.write().unwrap().next_read = Instant::now();
    }

    #[tokio::test]
    async fn a_list_is_read_again_once_it_is_old_and_by_one_request_only() {
        let prices = unreachable();
        prices.keep(&priced(&prices));
        assert!(!prices.take_turn().1, "bug: a list just read is read again");

        expire(&prices);
        assert!(
            prices.take_turn().1,
            "bug: a price changed at Stripe never reaches a running server"
        );
        assert!(
            !prices.take_turn().1,
            "bug: every request of the moment reads the list"
        );
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_last_list_in_use() {
        let prices = unreachable();
        prices.keep(&priced(&prices));
        expire(&prices);
        let held = prices
            .current()
            .await
            .expect("bug: a Stripe outage took the prices down");
        assert_eq!(
            held.id("athlete_plus_monthly").unwrap(),
            "price_athlete_plus_monthly"
        );
        let wait = prices
            .state
            .read()
            .unwrap()
            .next_read
            .saturating_duration_since(Instant::now());
        assert!(
            wait <= RETRY_AFTER && !wait.is_zero(),
            "bug: the failed read is tried again in {wait:?}"
        );
    }
}
