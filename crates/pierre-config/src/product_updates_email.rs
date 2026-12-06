// ABOUTME: What's New by email: the sender, reply-to, Resend segments and mailing address, read once at startup (carnet#2017)
// ABOUTME: Every value optional; a missing one makes the email unavailable and leaves everything else as it is
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The configuration What's New by email is sent with.
//!
//! | Variable | Field |
//! |---|---|
//! | `RESEND_PRODUCT_UPDATES_FROM` | [`ProductUpdatesEmailConfig::from`], e.g. `Dravr <news@dravr.ai>` |
//! | `RESEND_PRODUCT_UPDATES_REPLY_TO` | [`ProductUpdatesEmailConfig::reply_to`] |
//! | `RESEND_PRODUCT_UPDATES_SEGMENTS` | [`ProductUpdatesEmailConfig::segments`], JSON |
//! | `PRODUCT_UPDATES_MAILING_ADDRESS` | [`ProductUpdatesEmailConfig::mailing_address`] |
//!
//! The Resend API key is the server's own `RESEND_API_KEY`, and the webhook's
//! signing secret `RESEND_WEBHOOK_SECRET` lives with the other webhook
//! secrets ([`crate::webhooks::WebhookSecrets`]).
//!
//! `RESEND_PRODUCT_UPDATES_SEGMENTS` maps each segment key to its Resend
//! segment id: `{"weekly-fr": "…", "weekly-en": "…", "launches-fr": "…",
//! "launches-en": "…"}`. A person sits in exactly one, `<frequency>-<group>`,
//! the group being `fr` for a French reader and `en` for everyone else.
//!
//! The mailing address is the sender's postal address Canada's anti-spam law
//! asks every commercial email to carry. It has no default: without it no
//! email is sent.

use std::collections::BTreeMap;
use std::env;

use serde::{Deserialize, Serialize};
use tracing::warn;

/// Where every Resend call goes in a deployment.
pub const RESEND_API_ORIGIN: &str = "https://api.resend.com";

/// What What's New by email is sent with.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductUpdatesEmailConfig {
    /// The sender, e.g. `Dravr <news@dravr.ai>`.
    pub from: Option<String>,
    /// Where a reply goes.
    pub reply_to: Option<String>,
    /// Segment key (`weekly-fr`) to Resend segment id.
    pub segments: BTreeMap<String, String>,
    /// The sender's postal address, which the footer names.
    pub mailing_address: Option<String>,
    /// Where Resend calls go: Resend's own API in every deployment, which
    /// [`Self::from_env`] always sets; a test points it at a local stand-in.
    pub resend_api_origin: String,
}

impl Default for ProductUpdatesEmailConfig {
    fn default() -> Self {
        Self {
            from: None,
            reply_to: None,
            segments: BTreeMap::new(),
            mailing_address: None,
            resend_api_origin: RESEND_API_ORIGIN.to_owned(),
        }
    }
}

impl ProductUpdatesEmailConfig {
    /// Read the configuration from the environment. A blank variable reads
    /// as unset, and segments that are not a JSON object of strings read as
    /// none, with a warning that names the variable and never its value.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            from: non_blank("RESEND_PRODUCT_UPDATES_FROM"),
            reply_to: non_blank("RESEND_PRODUCT_UPDATES_REPLY_TO"),
            segments: non_blank("RESEND_PRODUCT_UPDATES_SEGMENTS")
                .map_or_else(BTreeMap::new, |raw| parse_segments(&raw)),
            mailing_address: non_blank("PRODUCT_UPDATES_MAILING_ADDRESS"),
            resend_api_origin: RESEND_API_ORIGIN.to_owned(),
        }
    }
}

/// The value of `name`, or `None` when it is unset or blank.
fn non_blank(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The segment map a JSON object of strings names; none for anything else.
fn parse_segments(raw: &str) -> BTreeMap<String, String> {
    serde_json::from_str(raw).unwrap_or_else(|_| {
        warn!("RESEND_PRODUCT_UPDATES_SEGMENTS is not a JSON object of segment ids; What's New email is unavailable");
        BTreeMap::new()
    })
}

#[cfg(test)]
mod tests {
    use super::parse_segments;

    #[test]
    fn segments_parse_from_a_json_object_and_nothing_else() {
        let segments = parse_segments(r#"{"weekly-fr": "seg_1", "launches-en": "seg_2"}"#);
        assert_eq!(
            segments.get("weekly-fr").map(String::as_str),
            Some("seg_1"),
            "bug: a configured segment was not read"
        );
        assert_eq!(segments.len(), 2, "bug: the map gained or lost a segment");
        for bad in ["not json", "[\"seg_1\"]", r#"{"weekly-fr": 1}"#] {
            assert!(
                parse_segments(bad).is_empty(),
                "bug: {bad:?} configured a segment"
            );
        }
    }
}
