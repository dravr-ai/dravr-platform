// ABOUTME: What's New by email: the sender, reply-to, Resend segments, weekly topic and mailing address, read once at startup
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
//! | `RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC` | [`ProductUpdatesEmailConfig::weekly_topic`] |
//! | `PRODUCT_UPDATES_MAILING_ADDRESS` | [`ProductUpdatesEmailConfig::mailing_address`] |
//! | `RESEND_API_ORIGIN` | [`ProductUpdatesEmailConfig::resend_api_origin`]; unset, blank or only slashes is Resend's own |
//!
//! The Resend API key is the server's own `RESEND_API_KEY`, and the webhook's
//! signing secret `RESEND_WEBHOOK_SECRET` lives with the other webhook
//! secrets ([`crate::webhooks::WebhookSecrets`]).
//!
//! `RESEND_PRODUCT_UPDATES_SEGMENTS` maps each language group to its Resend
//! segment id: `{"fr": "…", "en": "…"}`. Every reader sits in their group's
//! segment, `fr` for a French reader and `en` for everyone else, whatever
//! their frequency (carnet#2042: Resend's free plan holds three segments).
//!
//! `RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC` is the id of the Resend topic that
//! separates the frequencies: a weekly reader is subscribed to it, a
//! launches-only reader is not. A weekly post is sent to that topic's
//! subscribers alone, and a launch to the whole segment. The topic is
//! created with `default_subscription: opt_out` and `visibility: private`.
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

/// The variable that sends every Resend call to a stand-in instead: a scheme
/// and authority, such as `http://127.0.0.1:4010`. Nothing deployed sets it.
const RESEND_API_ORIGIN_VAR: &str = "RESEND_API_ORIGIN";

/// What What's New by email is sent with.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductUpdatesEmailConfig {
    /// The sender, e.g. `Dravr <news@dravr.ai>`.
    pub from: Option<String>,
    /// Where a reply goes.
    pub reply_to: Option<String>,
    /// Language group (`fr`, `en`) to Resend segment id.
    pub segments: BTreeMap<String, String>,
    /// The Resend topic the weekly readers are subscribed to.
    pub weekly_topic: Option<String>,
    /// The sender's postal address, which the footer names.
    pub mailing_address: Option<String>,
    /// Where every Resend call goes, What's New, its contacts and the
    /// transactional email alike: Resend's own API unless `RESEND_API_ORIGIN`
    /// names a stand-in that records them (a local run, carnet#1062), or a
    /// test points it at one.
    pub resend_api_origin: String,
}

impl Default for ProductUpdatesEmailConfig {
    fn default() -> Self {
        Self {
            from: None,
            reply_to: None,
            segments: BTreeMap::new(),
            weekly_topic: None,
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
            weekly_topic: non_blank("RESEND_PRODUCT_UPDATES_WEEKLY_TOPIC"),
            mailing_address: non_blank("PRODUCT_UPDATES_MAILING_ADDRESS"),
            resend_api_origin: origin_from(non_blank(RESEND_API_ORIGIN_VAR)),
        }
    }

    /// The stand-in Resend calls go to instead of Resend's own API, when one
    /// is configured.
    #[must_use]
    pub fn stand_in_origin(&self) -> Option<&str> {
        (self.resend_api_origin != RESEND_API_ORIGIN).then_some(self.resend_api_origin.as_str())
    }
}

/// The Resend origin `configured` names, without trailing slashes, or
/// Resend's own when it names none.
fn origin_from(configured: Option<String>) -> String {
    configured
        .map(|origin| origin.trim_end_matches('/').to_owned())
        .filter(|origin| !origin.is_empty())
        .unwrap_or_else(|| RESEND_API_ORIGIN.to_owned())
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
    use super::{origin_from, parse_segments, ProductUpdatesEmailConfig, RESEND_API_ORIGIN};

    #[test]
    fn resend_is_called_unless_a_stand_in_is_configured() {
        let own = ProductUpdatesEmailConfig {
            resend_api_origin: origin_from(None),
            ..ProductUpdatesEmailConfig::default()
        };
        assert_eq!(
            own.resend_api_origin, RESEND_API_ORIGIN,
            "bug: no origin set is not Resend's"
        );
        assert_eq!(
            own.stand_in_origin(),
            None,
            "bug: Resend's own origin read as a stand-in"
        );
        let stand_in = ProductUpdatesEmailConfig {
            resend_api_origin: origin_from(Some("http://127.0.0.1:4010".to_owned())),
            ..ProductUpdatesEmailConfig::default()
        };
        assert_eq!(
            stand_in.stand_in_origin(),
            Some("http://127.0.0.1:4010"),
            "bug: a configured stand-in was not used"
        );
        assert_eq!(
            origin_from(Some("/".to_owned())),
            RESEND_API_ORIGIN,
            "bug: an origin of only slashes named a stand-in"
        );
        let slashed = ProductUpdatesEmailConfig {
            resend_api_origin: origin_from(Some(format!("{RESEND_API_ORIGIN}/"))),
            ..ProductUpdatesEmailConfig::default()
        };
        assert_eq!(
            slashed.stand_in_origin(),
            None,
            "bug: Resend's own origin with a trailing slash read as a stand-in"
        );
    }

    #[test]
    fn segments_parse_from_a_json_object_and_nothing_else() {
        let segments = parse_segments(r#"{"fr": "seg_1", "en": "seg_2"}"#);
        assert_eq!(
            segments.get("fr").map(String::as_str),
            Some("seg_1"),
            "bug: a configured segment was not read"
        );
        assert_eq!(segments.len(), 2, "bug: the map gained or lost a segment");
        for bad in ["not json", "[\"seg_1\"]", r#"{"fr": 1}"#] {
            assert!(
                parse_segments(bad).is_empty(),
                "bug: {bad:?} configured a segment"
            );
        }
    }
}
