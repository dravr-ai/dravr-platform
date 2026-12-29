// ABOUTME: The APNs provider key the platform pushes Dravr's iOS app with, read from APNS_KEY_ID and APNS_PRIVATE_KEY
// ABOUTME: Push is off unless both are set and the .p8 signs; one without the other is an error naming the missing one

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The APNs provider key (carnet#1857).
//!
//! One dedicated `.p8` key, issued to [`MOBILE_TEAM_ID`], signs every
//! provider token; pushes name [`MOBILE_BUNDLE_ID`] as their topic. Apple's
//! portal scopes a key to an environment when it is created: the key must
//! be created for "Sandbox & Production", or development builds (sandbox
//! tokens) and `TestFlight` and App Store builds (production tokens) are
//! not both reached. A push to the environment a key does not serve is
//! answered as a provider misconfiguration, logged, and leaves the device
//! alone.
//!
//! The key is optional: without it nothing is pushed, while devices still
//! register and every notification is still stored and listed in the app.

use std::env;

use dravr_tronc::apple::{AppleKeyError, AppleP8Key};
use tracing::{error, info};

use crate::config::oauth::configured_credential;
use crate::oauth2_server::first_party::MOBILE_TEAM_ID;

/// The environment variable holding the APNs key's 10-character Key ID.
pub const APNS_KEY_ID_VAR: &str = "APNS_KEY_ID";

/// The environment variable holding the APNs `.p8` key's PEM, its newlines
/// written as `\n` escapes or kept.
pub const APNS_PRIVATE_KEY_VAR: &str = "APNS_PRIVATE_KEY";

/// What the APNs configuration comes to.
#[derive(Debug)]
pub enum ApnsKeySetup {
    /// Neither variable is set: push is off by choice.
    Off,
    /// One variable is set and the other is not: push is off, and the
    /// deployment is half-configured.
    Missing(&'static str),
    /// Both are set but the key does not load: push is off.
    Refused(AppleKeyError),
    /// The key signs: push is on.
    Ready(AppleP8Key),
}

impl ApnsKeySetup {
    /// The setup [`APNS_KEY_ID_VAR`] and [`APNS_PRIVATE_KEY_VAR`] describe.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_values(
            env::var(APNS_KEY_ID_VAR).ok(),
            env::var(APNS_PRIVATE_KEY_VAR).ok(),
        )
    }

    /// The setup a key id and a PEM describe, a blank value or the
    /// infrastructure's placeholder counting as absent
    /// ([`configured_credential`]).
    #[must_use]
    fn from_values(key_id: Option<String>, private_key: Option<String>) -> Self {
        match (
            configured_credential(key_id),
            configured_credential(private_key),
        ) {
            (None, None) => Self::Off,
            (Some(_), None) => Self::Missing(APNS_PRIVATE_KEY_VAR),
            (None, Some(_)) => Self::Missing(APNS_KEY_ID_VAR),
            (Some(key_id), Some(pem)) => {
                match AppleP8Key::from_pem(MOBILE_TEAM_ID, &key_id, &pem) {
                    Ok(key) => Self::Ready(key),
                    Err(e) => Self::Refused(e),
                }
            }
        }
    }

    /// The key push signs with, when there is one; a setup that leaves push
    /// off is logged, as an error when the deployment is half-configured.
    #[must_use]
    pub fn into_key(self) -> Option<AppleP8Key> {
        match self {
            Self::Ready(key) => {
                log_push_on(&key);
                Some(key)
            }
            Self::Off => {
                log_push_off_by_choice();
                None
            }
            Self::Missing(name) => {
                log_push_off(&format!("{name} is not set"));
                None
            }
            Self::Refused(e) => {
                log_push_off(&format!("the key does not load as one that signs: {e}"));
                None
            }
        }
    }
}

fn log_push_on(key: &AppleP8Key) {
    info!(key_id = %key.key_id(), "APNs push is on");
}

fn log_push_off_by_choice() {
    info!("APNs push is off: {APNS_KEY_ID_VAR} and {APNS_PRIVATE_KEY_VAR} are not set");
}

/// A half-configured deployment: an error, so it pages.
fn log_push_off(why: &str) {
    error!("APNs push is off: {why}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_oidc::tests::generated_p8;

    /// What Terraform seeds both secrets with until the key is added.
    const PLACEHOLDER: &str = "PLACEHOLDER_FILL_MANUALLY";

    fn from_values(key_id: Option<&str>, private_key: Option<&str>) -> ApnsKeySetup {
        ApnsKeySetup::from_values(
            key_id.map(ToOwned::to_owned),
            private_key.map(ToOwned::to_owned),
        )
    }

    #[test]
    fn push_is_off_unless_both_values_are_set() {
        assert!(
            matches!(from_values(None, None), ApnsKeySetup::Off),
            "bug: no APNs variable set did not read as push off by choice"
        );
        assert!(
            matches!(from_values(Some("  "), Some("")), ApnsKeySetup::Off),
            "bug: blank APNs variables did not read as unset"
        );
        assert!(
            matches!(
                from_values(Some(PLACEHOLDER), Some(PLACEHOLDER)),
                ApnsKeySetup::Off
            ),
            "bug: the infrastructure's placeholders did not read as push off by choice"
        );
        let pem = generated_p8();
        assert!(
            matches!(
                from_values(Some("KEY1234567"), None),
                ApnsKeySetup::Missing(APNS_PRIVATE_KEY_VAR)
            ),
            "bug: a key id without its PEM did not name the missing PEM"
        );
        assert!(
            matches!(
                from_values(None, Some(&pem)),
                ApnsKeySetup::Missing(APNS_KEY_ID_VAR)
            ),
            "bug: a PEM without its key id did not name the missing key id"
        );
        assert!(
            matches!(
                from_values(Some("KEY1234567"), Some(PLACEHOLDER)),
                ApnsKeySetup::Missing(APNS_PRIVATE_KEY_VAR)
            ),
            "bug: a key id beside a placeholder PEM did not name the missing PEM"
        );
    }

    #[test]
    fn a_key_that_signs_turns_push_on_under_the_apps_team() {
        let one_line = generated_p8().replace('\n', "\\n");
        let ApnsKeySetup::Ready(key) = from_values(Some(" KEY1234567 "), Some(&one_line)) else {
            panic!("bug: a signing key left push off");
        };
        assert_eq!(
            key.team_id(),
            MOBILE_TEAM_ID,
            "bug: the APNs key is not issued under the app's team"
        );
        assert_eq!(
            key.key_id(),
            "KEY1234567",
            "bug: the key id was not trimmed or not kept"
        );
    }

    #[test]
    fn a_key_that_does_not_sign_leaves_push_off() {
        assert!(
            matches!(
                from_values(Some("KEY1234567"), Some("not a pem")),
                ApnsKeySetup::Refused(AppleKeyError::NotAnEs256Key { .. })
            ),
            "bug: a PEM that does not sign turned push on"
        );
    }
}
