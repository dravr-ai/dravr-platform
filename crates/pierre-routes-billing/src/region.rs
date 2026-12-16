// ABOUTME: The currency a visitor is first shown prices in, from the country the load balancer says they are in
// ABOUTME: A default only: the visitor can choose another currency the catalogue is sold in
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::http::HeaderMap;
use pierre_core::billing::prices::PriceBook;

/// Header the load balancer sets to the visitor's two-letter country code
/// (its `client_region` variable).
const CLIENT_REGION_HEADER: &str = "x-client-region";

/// The countries whose currency is the euro.
const EURO_COUNTRIES: [&str; 21] = [
    "AT", "BE", "BG", "CY", "DE", "EE", "ES", "FI", "FR", "GR", "HR", "IE", "IT", "LT", "LU", "LV",
    "MT", "NL", "PT", "SI", "SK",
];

/// The currency to show `book`'s prices in to whoever sent `headers`, and to
/// bill them in unless they choose another: their country's when prices are
/// sold in it, the catalogue's default otherwise.
pub(crate) fn visitor_currency<'book>(book: &'book PriceBook, headers: &HeaderMap) -> &'book str {
    headers
        .get(CLIENT_REGION_HEADER)
        .and_then(|country| country.to_str().ok())
        .and_then(|country| local_currency(&country.trim().to_ascii_uppercase()))
        .and_then(|currency| book.sold_currency(currency).ok())
        .unwrap_or(&book.default_currency)
}

/// The currency of `country`, for a country whose currency is not the US
/// dollar and is one prices may be sold in.
fn local_currency(country: &str) -> Option<&'static str> {
    if country == "CA" {
        Some("cad")
    } else if EURO_COUNTRIES.contains(&country) {
        Some("eur")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn currency_for(country: Option<&str>) -> String {
        let book = PriceBook::catalogue().unwrap();
        let mut headers = HeaderMap::new();
        if let Some(country) = country {
            headers.insert(
                CLIENT_REGION_HEADER,
                HeaderValue::from_str(country).unwrap(),
            );
        }
        visitor_currency(&book, &headers).to_owned()
    }

    #[test]
    fn a_visitor_sees_their_countrys_currency_or_us_dollars() {
        for (country, currency) in [
            (Some("CA"), "cad"),
            (Some("ca"), "cad"),
            (Some("FR"), "eur"),
            (Some("DE"), "eur"),
            (Some("US"), "usd"),
            (Some("GB"), "usd"),
            (Some("CH"), "usd"),
            (Some(""), "usd"),
            (None, "usd"),
        ] {
            assert_eq!(
                currency_for(country),
                currency,
                "bug: a visitor from {country:?} is shown another currency"
            );
        }
    }

    #[test]
    fn a_currency_nothing_is_sold_in_is_never_shown() {
        let mut book = PriceBook::catalogue().unwrap();
        book.currencies.retain(|currency| currency != "eur");
        let mut headers = HeaderMap::new();
        headers.insert(CLIENT_REGION_HEADER, HeaderValue::from_static("FR"));
        assert_eq!(visitor_currency(&book, &headers), "usd");
    }
}
