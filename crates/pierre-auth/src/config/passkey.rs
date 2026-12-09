// ABOUTME: The WebAuthn relying party passkeys are bound to: its RP ID and the origins allowed to run a ceremony
// ABOUTME: Read from PASSKEY_RP_ID / PASSKEY_ALLOWED_ORIGINS over the OAuth issuer; a bad value refuses to start (carnet#1849)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::env;

use pierre_core::errors::{AppError, AppResult};
use tracing::debug;
use url::{Host, Url};
use webauthn_rs::{Webauthn, WebauthnBuilder};

/// The relying-party name an authenticator may show beside the account.
const RP_NAME: &str = "Dravr";

/// The host browsers treat as a secure context over plain http.
const LOCALHOST: &str = "localhost";

/// The `WebAuthn` relying party every passkey is bound to.
///
/// The RP ID is baked into each passkey registered under it: changing it
/// later voids them all. `Debug` prints the RP ID and origins, which are
/// public, and nothing else.
#[derive(Debug, Clone)]
pub struct PasskeyConfig {
    rp_id: String,
    origins: Vec<Url>,
    webauthn: Webauthn,
}

impl PasskeyConfig {
    /// The relying party `PASSKEY_RP_ID` and `PASSKEY_ALLOWED_ORIGINS` name
    /// over `issuer_url`, as [`Self::from_values`] reads them.
    ///
    /// # Errors
    /// A configuration error for an origin or RP ID passkeys cannot use.
    pub fn from_env(issuer_url: &str) -> AppResult<Option<Self>> {
        Self::from_values(
            env::var("PASSKEY_RP_ID").ok().as_deref(),
            env::var("PASSKEY_ALLOWED_ORIGINS").ok().as_deref(),
            issuer_url,
        )
    }

    /// The relying party these values name.
    ///
    /// Passkeys are on when the issuer is HTTPS or its host is `localhost`,
    /// which browsers treat as a secure context; otherwise `None`. The RP ID
    /// is `rp_id`, else the issuer's host. The allowed origins are the
    /// comma-separated `allowed_origins`, else the issuer's origin. Under a
    /// `localhost` issuer any port is allowed, so the web app on one port
    /// and the server on another both run ceremonies.
    ///
    /// # Errors
    /// A configuration error, so the server refuses to start, for an issuer
    /// or origin that is not an `https` origin (or `http` on `localhost`) on
    /// a domain name, and for an RP ID that is not that domain or a parent of
    /// it for every origin.
    pub fn from_values(
        rp_id: Option<&str>,
        allowed_origins: Option<&str>,
        issuer_url: &str,
    ) -> AppResult<Option<Self>> {
        let issuer = Url::parse(issuer_url.trim())
            .map_err(|_| AppError::config("Passkeys: the OAuth issuer URL does not parse"))?;
        let issuer_host = issuer.host_str().unwrap_or_default().to_owned();
        let any_port = issuer_host == LOCALHOST;
        if issuer.scheme() != "https" && !any_port {
            debug!(
                issuer = %issuer.origin().ascii_serialization(),
                "Passkeys are off: the issuer is neither https nor localhost"
            );
            return Ok(None);
        }

        let rp_id = present(rp_id).map_or(issuer_host, str::to_owned);
        let origins = match present(allowed_origins) {
            Some(list) => list
                .split(',')
                .map(str::trim)
                .filter(|o| !o.is_empty())
                .map(parse_origin)
                .collect::<AppResult<Vec<_>>>()?,
            None => vec![parse_origin(issuer_url)?],
        };
        let (first, rest) = origins
            .split_first()
            .ok_or_else(|| AppError::config("Passkeys: PASSKEY_ALLOWED_ORIGINS lists no origin"))?;
        for origin in &origins {
            if !rp_id_covers(&rp_id, origin) {
                return Err(AppError::config(format!(
                    "Passkeys: the RP ID {rp_id:?} is neither the host of {} nor a parent domain of it",
                    origin.origin().ascii_serialization()
                )));
            }
        }

        let mut builder = WebauthnBuilder::new(&rp_id, first)
            .map_err(|e| AppError::config(format!("Passkeys: {e}")))?
            .rp_name(RP_NAME)
            .allow_any_port(any_port);
        for origin in rest {
            builder = builder.append_allowed_origin(origin);
        }
        let webauthn = builder
            .build()
            .map_err(|e| AppError::config(format!("Passkeys: {e}")))?;

        Ok(Some(Self {
            rp_id,
            origins,
            webauthn,
        }))
    }

    /// The RP ID every passkey is bound to.
    #[must_use]
    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    /// The origins a ceremony may run from.
    #[must_use]
    pub fn origins(&self) -> &[Url] {
        &self.origins
    }

    /// The `WebAuthn` relying party the ceremonies run against.
    #[must_use]
    pub const fn webauthn(&self) -> &Webauthn {
        &self.webauthn
    }
}

/// `value` as an origin a ceremony may run from: `https`, or `http` on
/// `localhost`, on a domain name rather than an IP address, reduced to its
/// scheme, host and port.
fn parse_origin(value: &str) -> AppResult<Url> {
    let refuse = || {
        AppError::config(
            "Passkeys: an allowed origin must be https://<domain>, or http://localhost",
        )
    };
    let url = Url::parse(value.trim()).map_err(|_| refuse())?;
    let Some(Host::Domain(domain)) = url.host() else {
        return Err(refuse());
    };
    match (url.scheme(), domain) {
        ("https", _) | ("http", LOCALHOST) => {}
        _ => return Err(refuse()),
    }
    Url::parse(&url.origin().ascii_serialization()).map_err(|_| refuse())
}

/// Whether `rp_id` is `origin`'s host or a parent domain of it, the rule a
/// browser applies before it runs a ceremony there.
fn rp_id_covers(rp_id: &str, origin: &Url) -> bool {
    origin
        .domain()
        .is_some_and(|domain| domain == rp_id || domain.ends_with(&format!(".{rp_id}")))
}

/// `value` trimmed, unless it is absent or blank.
fn present(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_core::errors::ErrorCode;

    fn origins(config: &PasskeyConfig) -> Vec<&str> {
        config.origins().iter().map(Url::as_str).collect()
    }

    #[test]
    fn an_https_issuer_turns_passkeys_on_bound_to_its_host() {
        let config = PasskeyConfig::from_values(None, None, "https://app.dravr.ai")
            .unwrap()
            .expect("an https issuer turns passkeys on");
        assert_eq!(config.rp_id(), "app.dravr.ai");
        assert_eq!(origins(&config), vec!["https://app.dravr.ai/"]);
    }

    #[test]
    fn a_localhost_issuer_turns_passkeys_on_over_http() {
        let config = PasskeyConfig::from_values(None, None, "http://localhost:8081")
            .unwrap()
            .expect("localhost is a secure context");
        assert_eq!(config.rp_id(), "localhost");
        assert_eq!(origins(&config), vec!["http://localhost:8081/"]);
    }

    #[test]
    fn an_http_issuer_elsewhere_leaves_passkeys_off() {
        for issuer in ["http://app.dravr.ai", "http://127.0.0.1:8081"] {
            assert!(
                PasskeyConfig::from_values(Some("dravr.ai"), None, issuer)
                    .unwrap()
                    .is_none(),
                "{issuer} is not a secure context, so no passkey is offered"
            );
        }
    }

    #[test]
    fn the_rp_id_and_origins_are_read_and_a_parent_domain_covers_each_origin() {
        let config = PasskeyConfig::from_values(
            Some(" dravr.ai "),
            Some("https://app.dravr.ai, https://mcp.dravr.ai/some/path ,"),
            "https://app.dravr.ai",
        )
        .unwrap()
        .unwrap();
        assert_eq!(config.rp_id(), "dravr.ai");
        assert_eq!(
            origins(&config),
            vec!["https://app.dravr.ai/", "https://mcp.dravr.ai/"],
            "each origin is reduced to scheme, host and port"
        );
    }

    #[test]
    fn an_rp_id_that_does_not_cover_every_origin_refuses_to_start() {
        for (rp_id, list) in [
            (
                "dravr.ai",
                "https://app.dravr.ai,https://pierre-abc.a.run.app",
            ),
            ("app.dravr.ai", "https://mcp.dravr.ai"),
            ("dravr.ai", "https://notdravr.ai"),
        ] {
            let err = PasskeyConfig::from_values(Some(rp_id), Some(list), "https://app.dravr.ai")
                .expect_err("an origin outside the RP ID cannot run a ceremony");
            assert_eq!(err.code, ErrorCode::ConfigError, "{rp_id} over {list}");
        }
    }

    #[test]
    fn an_origin_that_is_not_https_on_a_domain_refuses_to_start() {
        for list in [
            "not a url",
            "http://app.dravr.ai",
            "https://203.0.113.7",
            "ftp://app.dravr.ai",
            " , ",
        ] {
            let err =
                PasskeyConfig::from_values(Some("dravr.ai"), Some(list), "https://app.dravr.ai")
                    .expect_err("an origin no browser runs a ceremony from");
            assert_eq!(
                err.code,
                ErrorCode::ConfigError,
                "{list:?} cannot host a ceremony"
            );
        }
    }
}
