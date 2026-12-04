// ABOUTME: `pierre-cli settings connect-order` — show or flip which way a new connection of a provider goes first
// ABOUTME: Thin HTTP wrapper over /admin/settings/connect-order with the cached device-login token (super-admin)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Remote management of the per-provider connect order (carnet#1472,
//! carnet#1494).
//!
//! `sign-in` first (the default): the account sign-in whatever the seats;
//! any failed sign-in offers the Dravr sign-in extension where the browser
//! can run one, then the OAuth while a seat is free, and the OAuth stays open
//! to whoever starts it (carnet#1617). `oauth` first, the kill switch: a new
//! connection goes through the provider's OAuth while a seat is free, then
//! the account sign-in. Existing connections are never re-routed. The retired
//! `extension_first` order is no longer offered; a row still holding it reads
//! as sign-in first.

use clap::{Subcommand, ValueEnum};
use std::io::{self, IsTerminal};

use pierre_auth::connect_order::{order_is_adjustable, ConnectOrder, CONNECT_ORDER_PROVIDERS};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::errors::AppResult;
use serde_json::{json, Value};

use super::settings::{client, display_value};

const CONNECT_ORDER_PATH: &str = "/admin/settings/connect-order";

/// The providers that carry a connect order.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum OrderProvider {
    /// Strava
    Strava,
    /// Garmin
    Garmin,
    /// `TrainingPeaks`
    Trainingpeaks,
    /// COROS
    Coros,
}

impl OrderProvider {
    const fn wire(self) -> &'static str {
        match self {
            Self::Strava => oauth_providers::STRAVA,
            Self::Garmin => oauth_providers::GARMIN,
            Self::Trainingpeaks => oauth_providers::TRAININGPEAKS,
            Self::Coros => oauth_providers::COROS,
        }
    }
}

/// Which way a new connection goes first.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum FirstWay {
    /// The account sign-in, whatever the seats; a failure offers the
    /// sign-in extension, then the OAuth (the default)
    SignIn,
    /// The provider's OAuth while a seat is free, then the account sign-in
    Oauth,
}

impl FirstWay {
    const fn order(self) -> ConnectOrder {
        match self {
            Self::SignIn => ConnectOrder::SignInFirst,
            Self::Oauth => ConnectOrder::OAuthFirst,
        }
    }
}

/// Verbs for `settings connect-order`.
#[non_exhaustive]
#[derive(Subcommand)]
pub(crate) enum ConnectOrderAction {
    /// Show each provider's connect order
    Show,
    /// Set one provider's connect order, for new connections
    Set {
        /// The provider to flip
        #[arg(long, value_enum)]
        provider: OrderProvider,
        /// Which way a new connection goes first
        #[arg(long, value_enum)]
        first: FirstWay,
    },
}

/// Dispatch a `settings connect-order` verb.
///
/// # Errors
/// Returns an error if not logged in, or the server refuses the request (a
/// token without super-admin is refused).
pub(crate) async fn dispatch(action: ConnectOrderAction) -> AppResult<()> {
    match action {
        ConnectOrderAction::Show => {
            let response = client()?.get_json(CONNECT_ORDER_PATH).await?;
            print_orders(&response);
        }
        ConnectOrderAction::Set { provider, first } => {
            let body = set_body(provider, first);
            let response = client()?.put_json(CONNECT_ORDER_PATH, &body).await?;
            println!(
                "  {} now connects {} first, for new connections.",
                provider.wire(),
                first_label(first.order().as_str())
            );
            print_orders(&response);
        }
    }
    Ok(())
}

/// The PUT body for one provider's order.
fn set_body(provider: OrderProvider, first: FirstWay) -> Value {
    json!({ "provider": provider.wire(), "order": first.order().as_str() })
}

/// The admin's words for a stored order; a form this build does not know
/// is shown as it came.
fn first_label(order: &str) -> &str {
    match ConnectOrder::parse(order) {
        Some(ConnectOrder::OAuthFirst) => "OAuth",
        Some(ConnectOrder::SignInFirst) => "sign-in",
        None => order,
    }
}

fn print_orders(response: &Value) {
    println!("  Connect order (new connections only)");
    let dim = io::stdout().is_terminal();
    for provider in CONNECT_ORDER_PROVIDERS {
        let order = display_value(response.pointer(&format!("/data/orders/{provider}")));
        println!("{}", order_line(provider, &order, dim));
    }
}

/// One provider's line. A provider whose order changes nothing (no OAuth:
/// TrainingPeaks, COROS) says so, grayed when `dim` (a terminal).
fn order_line(provider: &str, order: &str, dim: bool) -> String {
    let line = format!("  {provider:<13}  {} first  ({order})", first_label(order));
    if order_is_adjustable(provider) {
        line
    } else if dim {
        format!("\x1b[2m{line}  sign-in only (no OAuth)\x1b[0m")
    } else {
        format!("{line}  sign-in only (no OAuth)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The literals are wire values: the PUT body `/admin/settings/connect-order` parses.
    #[test]
    fn the_flags_send_the_wire_forms_the_server_parses() {
        assert_eq!(
            set_body(OrderProvider::Strava, FirstWay::SignIn),
            json!({ "provider": "strava", "order": "sign_in_first" }),
            "bug: --provider strava --first sign-in sends another body"
        );
        assert_eq!(
            set_body(OrderProvider::Garmin, FirstWay::Oauth),
            json!({ "provider": "garmin", "order": "oauth_first" }),
            "bug: --provider garmin --first oauth sends another body"
        );
        assert_eq!(
            set_body(OrderProvider::Coros, FirstWay::SignIn),
            json!({ "provider": "coros", "order": "sign_in_first" }),
            "bug: --provider coros --first sign-in sends another body"
        );
        assert_eq!(
            set_body(OrderProvider::Trainingpeaks, FirstWay::SignIn),
            json!({ "provider": "trainingpeaks", "order": "sign_in_first" }),
            "bug: --provider trainingpeaks --first sign-in sends another body"
        );
    }

    /// Every provider the server orders is one the CLI can name.
    #[test]
    fn every_ordered_provider_has_a_flag() {
        let named: Vec<&str> = [
            OrderProvider::Strava,
            OrderProvider::Garmin,
            OrderProvider::Trainingpeaks,
            OrderProvider::Coros,
        ]
        .iter()
        .map(|provider| provider.wire())
        .collect();
        assert_eq!(
            named, CONNECT_ORDER_PROVIDERS,
            "bug: a provider the server orders cannot be flipped from the CLI"
        );
    }

    /// TrainingPeaks and COROS have no OAuth: their line says they sign in
    /// only, grayed on a terminal; Strava's and Garmin's lines are plain.
    #[test]
    fn a_provider_with_no_oauth_is_shown_grayed_as_sign_in_only() {
        let coros = order_line(oauth_providers::COROS, "sign_in_first", true);
        assert!(
            coros.starts_with("\x1b[2m") && coros.ends_with("sign-in only (no OAuth)\x1b[0m"),
            "bug: COROS is not grayed as sign-in only: {coros:?}"
        );
        assert_eq!(
            order_line(oauth_providers::TRAININGPEAKS, "sign_in_first", false),
            "  trainingpeaks  sign-in first  (sign_in_first)  sign-in only (no OAuth)",
            "bug: piped output carries escape codes or drops the sign-in-only note"
        );
        assert_eq!(
            order_line(oauth_providers::STRAVA, "oauth_first", true),
            "  strava         OAuth first  (oauth_first)",
            "bug: Strava, which has an OAuth, is grayed"
        );
    }

    #[test]
    fn a_stored_order_reads_as_the_way_it_puts_first() {
        assert_eq!(
            first_label("oauth_first"),
            "OAuth",
            "bug: the OAuth-first order is mislabelled"
        );
        assert_eq!(
            first_label("sign_in_first"),
            "sign-in",
            "bug: the sign-in-first order is mislabelled"
        );
        assert_eq!(
            first_label("extension_first"),
            "sign-in",
            "bug: a row under the retired extension-first order is not read as sign-in first"
        );
        assert_eq!(first_label("?"), "?", "bug: an unknown form is hidden");
    }
}
