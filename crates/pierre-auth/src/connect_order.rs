// ABOUTME: The admin's per-provider connect order: the account sign-in first (the default), or the OAuth (the kill switch)
// ABOUTME: Read from system_settings on every decision, so `pierre-cli settings connect-order` flips it with no deploy
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Which way a new connection of a provider goes first (carnet#1472,
//! carnet#1494, carnet#1617).
//!
//! Every provider with an account sign-in (the usr/pwd mirror) carries an
//! order. By default ([`ConnectOrder::SignInFirst`]) a connection signs in
//! with the account first, whatever the seats. ANY failed sign-in then
//! offers the Dravr sign-in browser extension, where the browser can run one
//! (run it when installed, the store page when not), and after it the
//! provider's OAuth, where the provider has one and a seat is free. The
//! OAuth stays open to anyone who starts it. The order is the admin's kill
//! switch: flipped to [`ConnectOrder::OAuthFirst`], a new connection goes
//! through the provider's OAuth while a seat is free and signs in once the
//! seats are gone. A provider with no OAuth Pierre can call (TrainingPeaks,
//! COROS) has no seat, so it signs in under every order.
//!
//! The order decides new connections only. A dead grant reconnects through
//! the hosted sign-in whatever the order, which carries the same
//! extension-then-OAuth step on a failure, and nothing is re-routed when the
//! order flips.

use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::backends::{OAuthTokenRepository, ProviderConnectionRepository};
use pierre_database::database::system_settings::SETTING_CONNECT_ORDER_PREFIX;
use pierre_database::repositories::SystemSettingsRepository;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::config::oauth::OAuthConfig;
use crate::{garmin_seats, strava_pool};

/// The stored form of the retired extension-first order.
///
/// Before carnet#1617 a web client with the sign-in extension started it
/// before the credentials form under this order. The account sign-in now
/// always goes first and offers the extension after a failure, so a row an
/// admin stored with this form reads as [`ConnectOrder::SignInFirst`]. It is
/// never written again, and the admin route and the CLI refuse it.
pub const RETIRED_EXTENSION_FIRST: &str = "extension_first";

/// Which way a new connection of one provider goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectOrder {
    /// The provider's OAuth while a seat is free, then the account sign-in:
    /// the admin's kill switch for a sign-in outage.
    #[serde(rename = "oauth_first")]
    OAuthFirst,
    /// The account sign-in, whatever the seats. A failed sign-in offers the
    /// sign-in extension, then the OAuth while a seat is free; the OAuth
    /// stays startable. The default. The retired `extension_first` form
    /// reads as this order.
    #[serde(rename = "sign_in_first", alias = "extension_first")]
    SignInFirst,
}

impl ConnectOrder {
    /// The stored and wire form: `sign_in_first` or `oauth_first`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OAuthFirst => "oauth_first",
            Self::SignInFirst => "sign_in_first",
        }
    }

    /// Whether a new connection signs in with the account before any OAuth.
    #[must_use]
    pub const fn signs_in_first(self) -> bool {
        !matches!(self, Self::OAuthFirst)
    }

    /// Parse a stored or wire form; `None` for anything else.
    ///
    /// Reads the retired [`RETIRED_EXTENSION_FIRST`] as
    /// [`Self::SignInFirst`]: a row an admin stored before carnet#1617 keeps
    /// reading. A write goes through [`Self::parse_to_write`], which refuses
    /// it.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "oauth_first" => Some(Self::OAuthFirst),
            // The retired extension-first order: stored rows only, never written.
            "sign_in_first" | RETIRED_EXTENSION_FIRST => Some(Self::SignInFirst),
            _ => None,
        }
    }

    /// Parse a form an admin asks to store: `sign_in_first` or
    /// `oauth_first`, never the retired [`RETIRED_EXTENSION_FIRST`].
    #[must_use]
    pub fn parse_to_write(value: &str) -> Option<Self> {
        if value.trim() == RETIRED_EXTENSION_FIRST {
            return None;
        }
        Self::parse(value)
    }
}

/// The providers whose connect order the admin sets.
///
/// Every provider with an account sign-in, by the name the athlete knows it
/// under: the user-facing half of the one mirror table
/// ([`oauth_providers::MIRROR_PAIRS`]).
pub const CONNECT_ORDER_PROVIDERS: [&str; 4] = oauth_providers::MIRRORED_PROVIDERS;

/// The order in force when the admin stored none, or none that reads.
pub const DEFAULT_ORDER: ConnectOrder = ConnectOrder::SignInFirst;

/// The `system_settings` key holding `provider`'s order, or `None` for a
/// provider with no order to set.
fn setting_key(provider: &str) -> Option<String> {
    CONNECT_ORDER_PROVIDERS
        .contains(&provider)
        .then(|| format!("{SETTING_CONNECT_ORDER_PREFIX}{provider}"))
}

/// The order a new `provider` connection follows right now.
///
/// Never fails: a row that cannot be read reads as the default,
/// [`ConnectOrder::SignInFirst`], as everything [`read_connect_order`] maps
/// to it does. For the connect surfaces, which must answer whatever the
/// store does.
pub async fn connect_order(
    settings: &dyn SystemSettingsRepository,
    provider: &str,
) -> ConnectOrder {
    read_connect_order(settings, provider)
        .await
        .unwrap_or_else(|e| {
            warn!(provider, error = %e, "connect order could not be read; using sign_in_first");
            DEFAULT_ORDER
        })
}

/// The order a new `provider` connection follows, or the store's error.
///
/// An absent row and one holding no known form read as
/// [`ConnectOrder::SignInFirst`], which is what is in force then, and so
/// does any provider outside [`CONNECT_ORDER_PROVIDERS`], which has no
/// account sign-in to put first or last. For the admin's read, where a
/// failed read must not be shown as the default.
///
/// # Errors
///
/// The store's error when the row cannot be read.
pub async fn read_connect_order(
    settings: &dyn SystemSettingsRepository,
    provider: &str,
) -> AppResult<ConnectOrder> {
    let Some(key) = setting_key(provider) else {
        return Ok(DEFAULT_ORDER);
    };
    let Some(setting) = settings.get_setting(&key).await? else {
        return Ok(DEFAULT_ORDER);
    };
    Ok(ConnectOrder::parse(&setting.value).unwrap_or_else(|| {
        warn!(
            setting = %key,
            "connect order is neither sign_in_first nor oauth_first; using sign_in_first"
        );
        DEFAULT_ORDER
    }))
}

/// Store `provider`'s order.
///
/// # Errors
///
/// An invalid-input error for a provider outside [`CONNECT_ORDER_PROVIDERS`],
/// before anything is written, and the store's error when the write fails.
pub async fn set_connect_order(
    settings: &dyn SystemSettingsRepository,
    provider: &str,
    order: ConnectOrder,
) -> AppResult<()> {
    let key = setting_key(provider).ok_or_else(|| {
        AppError::invalid_input(format!(
            "no connect order for provider '{provider}'; expected one of: {}",
            CONNECT_ORDER_PROVIDERS.join(", ")
        ))
    })?;
    settings.set_setting(&key, order.as_str()).await
}

/// Whether a NEW connection goes through the provider's OAuth.
///
/// Under `order` with `seats_left` free on its client: OAuth first and a seat
/// to take; otherwise it signs in with the account. The one rule the provider
/// card's recommendation and the chat's connect read (carnet#1477).
#[must_use]
pub fn new_connection_through_oauth(order: ConnectOrder, seats_left: u32) -> bool {
    order == ConnectOrder::OAuthFirst && seats_left > 0
}

/// Whether a NEW connection's failed account sign-in falls back to the OAuth.
///
/// The sign-in goes first by the admin's order
/// ([`ConnectOrder::signs_in_first`]) while a seat is still free; the
/// client offers the sign-in extension before this OAuth where the browser
/// can run one. With the pool full there is no OAuth to fall back to.
#[must_use]
pub const fn sign_in_falls_back_to_oauth(order: ConnectOrder, seats_left: u32) -> bool {
    order.signs_in_first() && seats_left > 0
}

/// Whether `provider`'s connect order changes anything.
///
/// Only a provider with an OAuth Pierre can call (Strava, Garmin) ever
/// connects through it. TrainingPeaks and COROS sign in under every order,
/// so the admin's read shows their order grayed and a write to it is
/// refused (JF 2026-12-03).
#[must_use]
pub fn order_is_adjustable(provider: &str) -> bool {
    provider == oauth_providers::STRAVA || provider == oauth_providers::GARMIN
}

/// `provider`'s connect order and the seats left on its OAuth, read once.
///
/// Strava's seats are its OAuth pool's, Garmin's its Developer Program
/// client's; a provider with no OAuth Pierre can call has none. A seat count
/// that fails reads as none left, as the provider card reads it, so nothing
/// is sent into an OAuth that cannot finish.
pub async fn order_and_seats(
    settings: &dyn SystemSettingsRepository,
    tokens: &dyn OAuthTokenRepository,
    grants: &dyn ProviderConnectionRepository,
    server: &OAuthConfig,
    provider: &str,
) -> (ConnectOrder, u32) {
    let order = connect_order(settings, provider).await;
    let seats = match provider {
        oauth_providers::STRAVA => strava_pool::strava_seat_summary(tokens, server)
            .await
            .map(|summary| summary.left()),
        oauth_providers::GARMIN => garmin_seats::garmin_seat_summary(grants, server)
            .await
            .map(|summary| summary.left()),
        _ => Ok(0),
    }
    .unwrap_or_else(|e| {
        debug!(provider, error = %e, "OAuth seats could not be counted; reading as none left");
        0
    });
    (order, seats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::Timestamp;
    use pierre_database::database::system_settings::SystemSetting;
    use serde_json::json;

    /// A one-row store, or one whose every read fails: the database fault the
    /// real backends cannot be made to raise on demand. The integration suite
    /// `connect_order_test` drives the real store.
    struct OneRowStore(Result<Option<&'static str>, ()>);

    #[async_trait::async_trait]
    impl SystemSettingsRepository for OneRowStore {
        async fn get_setting(&self, key: &str) -> AppResult<Option<SystemSetting>> {
            self.0
                .map(|value| {
                    value.map(|value| SystemSetting {
                        key: key.to_owned(),
                        value: value.to_owned(),
                        description: None,
                        updated_at: Timestamp::now(),
                    })
                })
                .map_err(|()| AppError::internal("the store is down"))
        }

        async fn set_setting(&self, _key: &str, _value: &str) -> AppResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_failed_read_is_an_error_to_the_admin_and_sign_in_first_to_a_connection() {
        let down = OneRowStore(Err(()));
        assert!(
            read_connect_order(&down, oauth_providers::STRAVA)
                .await
                .is_err(),
            "bug: a failed read is shown to the admin as an order"
        );
        assert_eq!(
            connect_order(&down, oauth_providers::STRAVA).await,
            ConnectOrder::SignInFirst,
            "bug: a failed read leaves a connection with no order"
        );
    }

    /// The default is the account sign-in first (carnet#1617), and a row an
    /// admin stored under the retired extension-first order keeps reading,
    /// as the sign-in first.
    #[tokio::test]
    async fn the_stored_order_is_read_and_an_absent_unknown_or_retired_row_reads_sign_in_first() {
        assert_eq!(
            DEFAULT_ORDER,
            ConnectOrder::SignInFirst,
            "bug: the default does not sign in first"
        );
        for (row, expected) in [
            (Some("sign_in_first"), ConnectOrder::SignInFirst),
            (Some("oauth_first"), ConnectOrder::OAuthFirst),
            (Some("extension_first"), ConnectOrder::SignInFirst),
            (Some("sciotte_first"), ConnectOrder::SignInFirst),
            (None, ConnectOrder::SignInFirst),
        ] {
            assert_eq!(
                read_connect_order(&OneRowStore(Ok(row)), oauth_providers::GARMIN)
                    .await
                    .ok(),
                Some(expected),
                "bug: row {row:?} reads as another order"
            );
        }
    }

    #[test]
    fn the_order_round_trips_through_its_stored_form_and_refuses_anything_else() {
        // The forms are pinned as literals on purpose: they are persisted
        // values already written to `system_settings` rows, and wire values
        // the admin route, the CLI and the web client parse.
        for (order, stored) in [
            (ConnectOrder::OAuthFirst, "oauth_first"),
            (ConnectOrder::SignInFirst, "sign_in_first"),
        ] {
            assert_eq!(order.as_str(), stored, "bug: {order:?} stored form");
            assert_eq!(
                ConnectOrder::parse(order.as_str()),
                Some(order),
                "bug: {order:?} round trip"
            );
            assert_eq!(
                ConnectOrder::parse_to_write(order.as_str()),
                Some(order),
                "bug: the admin cannot store {order:?}"
            );
            assert_eq!(
                serde_json::to_value(order).ok(),
                Some(json!(stored)),
                "bug: {order:?} serializes as another form than it is stored under"
            );
        }
        assert_eq!(
            ConnectOrder::parse(" sign_in_first\n"),
            Some(ConnectOrder::SignInFirst),
            "bug: a stored form with surrounding whitespace is refused"
        );
        assert_eq!(
            ConnectOrder::parse("sciotte_first"),
            None,
            "bug: an unknown form parses"
        );
    }

    /// The retired extension-first form still reads, from a stored row and
    /// from the wire, as the sign-in first; no write takes it.
    #[test]
    fn the_retired_extension_first_form_reads_as_sign_in_first_and_is_never_written() {
        assert_eq!(
            ConnectOrder::parse("extension_first"),
            Some(ConnectOrder::SignInFirst),
            "bug: a stored extension_first row no longer reads"
        );
        assert_eq!(
            serde_json::from_value::<ConnectOrder>(json!("extension_first")).ok(),
            Some(ConnectOrder::SignInFirst),
            "bug: an extension_first wire value no longer deserializes"
        );
        assert_eq!(
            ConnectOrder::parse_to_write(" extension_first "),
            None,
            "bug: the admin can still store the retired order"
        );
        assert_eq!(
            ConnectOrder::parse_to_write("sciotte_first"),
            None,
            "bug: the admin can store an unknown form"
        );
    }

    /// Every provider with an account sign-in carries its own order (JF's
    /// directive 5), under a key of its own; the existing Strava and Garmin
    /// rows keep their keys.
    #[test]
    fn every_provider_with_a_sign_in_carries_an_order_each_under_its_own_key() {
        let keys: Vec<String> = CONNECT_ORDER_PROVIDERS
            .iter()
            .filter_map(|provider| setting_key(provider))
            .collect();
        assert_eq!(
            keys,
            [
                "connect_order_strava",
                "connect_order_garmin",
                "connect_order_trainingpeaks",
                "connect_order_coros",
            ],
            "bug: a provider with a sign-in has no order, or one flip moves another provider"
        );
        assert_eq!(
            setting_key(oauth_providers::WHOOP),
            None,
            "bug: a provider with no sign-in carries an order"
        );
        assert_eq!(
            setting_key(oauth_providers::SCIOTTE_GARMIN),
            None,
            "bug: a mirror key carries an order"
        );
    }

    #[test]
    fn a_new_connection_takes_the_oauth_only_when_it_goes_first_with_a_seat() {
        assert!(
            new_connection_through_oauth(ConnectOrder::OAuthFirst, 3),
            "bug: OAuth first with a seat"
        );
        assert!(
            !new_connection_through_oauth(ConnectOrder::OAuthFirst, 0),
            "bug: a full pool signs in"
        );
        assert!(
            !new_connection_through_oauth(ConnectOrder::SignInFirst, 3),
            "bug: sign-in first sends a new connection to the OAuth"
        );
    }

    #[test]
    fn a_failed_sign_in_falls_back_only_while_the_sign_in_goes_first_with_a_seat() {
        assert!(
            sign_in_falls_back_to_oauth(ConnectOrder::SignInFirst, 3),
            "bug: sign-in first has no fallback with a seat free"
        );
        assert!(
            !sign_in_falls_back_to_oauth(ConnectOrder::SignInFirst, 0),
            "bug: sign-in first falls back into a full pool"
        );
        assert!(
            !sign_in_falls_back_to_oauth(ConnectOrder::OAuthFirst, 3),
            "bug: OAuth first never signs in first"
        );
    }

    #[test]
    fn sign_in_first_signs_in_first_and_oauth_first_does_not() {
        assert!(
            ConnectOrder::SignInFirst.signs_in_first(),
            "bug: sign-in first does not sign in first"
        );
        assert!(
            !ConnectOrder::OAuthFirst.signs_in_first(),
            "bug: OAuth first signs in first"
        );
    }

    /// Only the providers with an OAuth Pierre can call have an order that
    /// changes anything; the others sign in whatever it says.
    #[test]
    fn only_strava_and_garmin_have_an_adjustable_order() {
        for (provider, adjustable) in [
            (oauth_providers::STRAVA, true),
            (oauth_providers::GARMIN, true),
            (oauth_providers::TRAININGPEAKS, false),
            (oauth_providers::COROS, false),
        ] {
            assert_eq!(
                order_is_adjustable(provider),
                adjustable,
                "bug: {provider}'s order is misread as adjustable or not"
            );
        }
    }
}
