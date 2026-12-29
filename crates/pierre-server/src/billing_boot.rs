// ABOUTME: Which billing provider the server starts with — Stripe when its secrets are set, the dummy one when none is
// ABOUTME: Half a configuration, or an account whose prices are not the catalogue's, stops the boot
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;
use std::time::Duration;

use dravr_stripe::StripeClient;
use pierre_auth::config::credential_env;
use pierre_core::billing::stripe::StripeProvider;
use pierre_core::billing::BillingProvider;
use pierre_core::errors::{AppError, AppResult};
use tokio::time::timeout;
use tracing::{error, info};

/// Stripe's API key.
const SECRET_KEY: &str = "STRIPE_SECRET_KEY";
/// The secret Stripe signs the webhook endpoint's events with.
const WEBHOOK_SECRET: &str = "STRIPE_WEBHOOK_SECRET";
/// The promotion code id (`promo_…`) behind the founding coaches' offer.
const PROMOTION_FOUNDINGCOACH: &str = "STRIPE_PROMOTION_FOUNDINGCOACH";

/// How long the boot waits for Stripe's prices. The server answers nobody
/// until this read ends, so it is kept well under the client's own 30 s.
const PRICE_CHECK_LIMIT: Duration = Duration::from_secs(5);

/// The Stripe account and coach offer the environment names. No price is among
/// them: prices are found by the catalogue's lookup keys.
struct StripeSettings {
    client: StripeClient,
    founding_coach: Option<String>,
}

impl StripeSettings {
    /// Read the settings through `credential`, which answers `None` for one
    /// that is unset. `None` when neither secret is set.
    ///
    /// # Errors
    ///
    /// Returns a configuration error naming the missing secret when only one
    /// is set. The dummy provider in its place would send a paying user to
    /// its placeholder page and refuse every real webhook.
    fn read(credential: impl Fn(&str) -> Option<String>) -> AppResult<Option<Self>> {
        let missing = match (credential(SECRET_KEY), credential(WEBHOOK_SECRET)) {
            (None, None) => return Ok(None),
            (Some(secret_key), Some(webhook_secret)) => {
                return Ok(Some(Self {
                    client: StripeClient::new(secret_key, webhook_secret),
                    founding_coach: credential(PROMOTION_FOUNDINGCOACH),
                }))
            }
            (None, Some(_)) => SECRET_KEY,
            (Some(_), None) => WEBHOOK_SECRET,
        };
        Err(AppError::config(format!(
            "Stripe billing is partially configured, so the server will not start: {missing} is \
             not set"
        )))
    }
}

/// The billing provider to serve, or `None` for the in-tree
/// [`DummyProvider`](pierre_core::billing::dummy::DummyProvider): a server
/// with no Stripe secret shows the same plans and bills nobody.
///
/// A secret still holding the infrastructure's placeholder reads as unset.
///
/// # Errors
///
/// Returns a configuration error when only one of the two secrets is set, or
/// when the account's prices are not the catalogue's; it then names each
/// lookup key that is wrong.
pub async fn build_billing_provider() -> AppResult<Option<Arc<dyn BillingProvider>>> {
    let Some(settings) = StripeSettings::read(credential_env)? else {
        info!("Stripe billing not configured; using DummyProvider");
        return Ok(None);
    };
    start_stripe(settings, PRICE_CHECK_LIMIT).await.map(Some)
}

/// The Stripe provider of `settings`, its prices read and checked.
///
/// Only an answer stops the boot: a refused key or prices that are not the
/// catalogue's are a configuration nobody can buy through, and somebody is
/// there to fix it. A Stripe that is down, or silent for `limit`, is not: a
/// restart or a new instance in the middle of its outage must still serve the
/// rest of the app. Nothing is sold wrongly meanwhile. A checkout reads the
/// prices first and fails until they match, and a webhook finds its plan by
/// the lookup key the event carries, or the tier already stored.
async fn start_stripe(
    settings: StripeSettings,
    limit: Duration,
) -> AppResult<Arc<dyn BillingProvider>> {
    let provider = StripeProvider::try_new(settings.client, settings.founding_coach)?;
    if let Ok(checked) = timeout(limit, provider.check_prices()).await {
        checked?;
    } else {
        error!(
            limit_seconds = limit.as_secs(),
            "Stripe was too slow to answer at startup; prices are read when first needed"
        );
    }
    // secret_fingerprint() is a SHA-256 prefix, never the raw key.
    info!(
        secret_fingerprint = %provider.client_fingerprint(),
        "Stripe billing provider configured"
    );
    Ok(Arc::new(provider))
}

#[cfg(test)]
mod tests {
    use pierre_auth::config::configured_credential;
    use pierre_core::constant_time::UNSET_SECRET_PLACEHOLDER;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::spawn;

    use super::*;

    /// Settings read from `vars`, through the rule the environment is read by.
    fn read(vars: &[(&str, &str)]) -> AppResult<Option<StripeSettings>> {
        StripeSettings::read(|key| {
            let value = vars.iter().find(|(name, _)| *name == key);
            configured_credential(value.map(|(_, value)| (*value).to_owned()))
        })
    }

    #[test]
    fn no_secret_or_only_placeholders_keep_the_dummy_provider() {
        for vars in [
            &[][..],
            &[
                (SECRET_KEY, UNSET_SECRET_PLACEHOLDER),
                (WEBHOOK_SECRET, UNSET_SECRET_PLACEHOLDER),
                (PROMOTION_FOUNDINGCOACH, "promo_1"),
            ],
        ] {
            assert!(
                read(vars).unwrap().is_none(),
                "bug: a server with no Stripe secret starts on Stripe"
            );
        }
    }

    #[test]
    fn one_secret_without_the_other_stops_the_boot_and_names_it() {
        for (set, missing) in [(SECRET_KEY, WEBHOOK_SECRET), (WEBHOOK_SECRET, SECRET_KEY)] {
            let refusal = read(&[(set, "a-secret-value")])
                .err()
                .expect("bug: half a Stripe configuration started the server");
            assert!(
                refusal.message.contains(missing),
                "bug: the refusal does not name {missing}: {}",
                refusal.message
            );
            assert!(
                !refusal.message.contains("a-secret-value"),
                "bug: the refusal prints a secret"
            );
        }
    }

    #[test]
    fn the_founding_coach_offer_is_read_from_its_variable() {
        let settings = read(&[
            (SECRET_KEY, "sk_test_stub"),
            (WEBHOOK_SECRET, "whsec_stub"),
            (PROMOTION_FOUNDINGCOACH, "promo_coach"),
        ])
        .unwrap()
        .expect("both secrets are set");
        assert_eq!(settings.founding_coach.as_deref(), Some("promo_coach"));
    }

    /// Both secrets set, for a Stripe at `base_url`.
    fn account_at(base_url: String) -> StripeSettings {
        StripeSettings {
            client: StripeClient::new("sk_test_stub", "whsec_stub").with_base_url(base_url),
            founding_coach: None,
        }
    }

    /// The listener takes the connection and never answers: an outage that
    /// hangs, which the client alone would wait out for 30 s.
    #[tokio::test]
    async fn a_silent_stripe_does_not_hold_the_boot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let started = timeout(
            Duration::from_secs(10),
            start_stripe(account_at(base_url), Duration::from_millis(200)),
        )
        .await
        .expect("bug: the boot waits for as long as Stripe is silent");
        assert_eq!(
            started
                .expect("bug: an outage at Stripe stops the server from starting")
                .name(),
            "stripe"
        );
        drop(listener);
    }

    /// Both secrets set and an account that sells nothing: the boot stops and
    /// says which price is missing.
    #[tokio::test]
    async fn an_account_without_the_catalogues_prices_stops_the_boot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let stripe = spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let read = socket.read(&mut request).await.unwrap();
            let body = r#"{"object":"list","has_more":false,"data":[]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        let refusal = start_stripe(account_at(base_url), Duration::from_secs(10))
            .await
            .err()
            .expect("bug: a server whose account sells nothing started");
        assert!(
            refusal
                .message
                .contains("'athlete_plus_monthly' has no price"),
            "bug: the refusal does not name the missing price: {}",
            refusal.message
        );
        assert!(stripe.await.unwrap().starts_with("GET /v1/prices?"));
    }
}
