// ABOUTME: The server's rustls client TLS: aws-lc-rs with post-quantum key exchange preferred
// ABOUTME: One config for the sockets it dials, and the process default for every implicit rustls builder
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! rustls client TLS for the server binary (carnet#1962).
//!
//! The provider is aws-lc-rs because ring has no ML-KEM: with rustls's
//! `prefer-post-quantum` feature its first key share is the hybrid
//! `X25519MLKEM768`, with X25519 and the NIST curves after it for a server
//! that has no ML-KEM.
//!
//! Two rustls providers are linked into this binary: aws-lc-rs here, ring
//! through reqwest's `rustls-tls` and sqlx. With both, rustls cannot pick a
//! process default from its crate features, and any `ClientConfig::builder()`
//! that names no provider panics. tokio-tungstenite's own connector is one
//! (dravr-canot's Discord Gateway dials through it), so the binary installs
//! aws-lc-rs as the process default before it starts anything, and the
//! sockets this crate dials name the provider outright.

#[cfg(feature = "client-messaging")]
use std::sync::{Arc, OnceLock};

use rustls::crypto::{aws_lc_rs, CryptoProvider};
#[cfg(feature = "client-messaging")]
use rustls::{ClientConfig, RootCertStore};
use tracing::debug;

/// Make aws-lc-rs, post-quantum first, the process's default rustls provider.
///
/// Called once at the top of the server binary, before any task can build a
/// rustls config. Another default already installed is kept: rustls allows
/// one per process, and the first one stands.
pub fn install_process_crypto_provider() {
    if CryptoProvider::install_default(aws_lc_rs::default_provider()).is_err() {
        debug!("a process-default rustls provider was already installed; kept it");
    }
}

/// The client config the server's own sockets dial with: the webpki roots
/// on aws-lc-rs, built once.
///
/// It names its provider, so it never depends on the process default.
///
/// # Errors
///
/// When rustls refuses the default protocol versions for the provider,
/// which aws-lc-rs supports, so it holds in practice.
#[cfg(feature = "client-messaging")]
pub(crate) fn post_quantum_client_config() -> Result<Arc<ClientConfig>, rustls::Error> {
    static CONFIG: OnceLock<Result<Arc<ClientConfig>, rustls::Error>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            let config =
                ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()?
                    .with_root_certificates(roots)
                    .with_no_client_auth();
            Ok(Arc::new(config))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use rustls::{ClientConfig, NamedGroup, RootCertStore};

    use super::*;

    fn group_names(provider: &CryptoProvider) -> Vec<NamedGroup> {
        provider
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect()
    }

    #[cfg(feature = "client-messaging")]
    #[test]
    fn the_socket_config_offers_x25519mlkem768_first() {
        let config = post_quantum_client_config().unwrap();
        let groups = group_names(config.crypto_provider());
        assert_eq!(
            groups.first(),
            Some(&NamedGroup::X25519MLKEM768),
            "bug: the socket config must offer the hybrid post-quantum group first"
        );
        assert!(
            groups.contains(&NamedGroup::X25519),
            "bug: the socket config must keep X25519 for a server without ML-KEM"
        );
        let again = post_quantum_client_config().unwrap();
        assert!(
            Arc::ptr_eq(&config, &again),
            "bug: the socket config must be built once and shared"
        );
    }

    /// With ring and aws-lc-rs both linked, a builder that names no provider
    /// panics unless a default is installed; after the install it builds, on
    /// the post-quantum order.
    #[test]
    fn an_implicit_builder_works_after_the_install() {
        install_process_crypto_provider();
        install_process_crypto_provider();
        let config = ClientConfig::builder()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        let groups = group_names(config.crypto_provider());
        assert_eq!(
            groups.first(),
            Some(&NamedGroup::X25519MLKEM768),
            "bug: the installed process default must be aws-lc-rs, post-quantum first"
        );
    }
}
