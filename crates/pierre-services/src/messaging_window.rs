// ABOUTME: Whether a chat may be written to unprompted right now: Meta's 24-hour window, read off the DM's last inbound
// ABOUTME: The one definition the window-bound senders read: routine posts, backfill notices, commitment verdicts

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The re-engagement window (carnet#1947).
//!
//! `WhatsApp` and Messenger reject a plain-text message the platform starts
//! more than 24 hours after the person last wrote. Telegram, Slack and
//! Discord take one whenever the person started the bot. A sender that must
//! not write into a closed window asks [`channel_allows_proactive`], so the
//! window is defined once.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::messaging::ChannelType;
use serde_json::Value;

/// Meta's re-engagement window for `WhatsApp` and Messenger. Outside it a plain
/// text send is rejected.
const REENGAGEMENT_WINDOW: Elapsed = Elapsed::hours(24);

/// Whether an unsolicited message may be sent on `channel` right now.
///
/// `last_inbound` is the person's last message on the exact session the
/// message would go to: per session and not per user, because one person can
/// hold a DM plus a group chat on the same channel and only one of them may be
/// open.
///
/// A missing or unparseable `last_inbound` reads as closed on the windowed
/// channels: silently failing a send is worse than waiting.
#[must_use]
pub fn channel_allows_proactive(
    channel: ChannelType,
    last_inbound: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    match channel {
        // Bot-initiated messages are unrestricted for a user who started the bot.
        ChannelType::Telegram | ChannelType::Slack | ChannelType::Discord => true,
        // Meta's 24-hour customer-service window.
        // LIMITATION(registre#832): `ChannelType::WhatsApp` has no template send.
        ChannelType::WhatsApp | ChannelType::Messenger => {
            last_inbound.is_some_and(|at| now - at < REENGAGEMENT_WINDOW)
        }
    }
}

/// The person's last inbound message on a messaging session row.
///
/// It is the `last_inbound` [`channel_allows_proactive`] reads. Only an
/// inbound message touches the session, so its `last_message_at` is that
/// instant; `None` when the row carries none that parses, which the window
/// reads as closed.
#[must_use]
pub fn session_last_inbound(session: &Value) -> Option<Timestamp> {
    session
        .get("last_message_at")
        .and_then(Value::as_str)
        .and_then(|raw| Timestamp::parse_from_rfc3339(raw).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_form_channels_take_an_unsolicited_message_any_time() {
        let now = Timestamp::now();
        let ancient = Some(now - Elapsed::days(90));
        for channel in [
            ChannelType::Telegram,
            ChannelType::Slack,
            ChannelType::Discord,
        ] {
            assert!(
                channel_allows_proactive(channel, ancient, now),
                "{channel:?} bots may message a user who started them, whenever"
            );
            assert!(
                channel_allows_proactive(channel, None, now),
                "{channel:?} does not need a prior inbound at all"
            );
        }
    }

    #[test]
    fn meta_channels_are_gated_on_the_reengagement_window() {
        let now = Timestamp::now();
        for channel in [ChannelType::WhatsApp, ChannelType::Messenger] {
            assert!(
                channel_allows_proactive(channel, Some(now - Elapsed::hours(3)), now),
                "{channel:?} is open inside the 24h window"
            );
            assert!(
                !channel_allows_proactive(channel, Some(now - Elapsed::hours(25)), now),
                "{channel:?} rejects a plain send outside it, so we must not try"
            );
            assert!(
                !channel_allows_proactive(channel, None, now),
                "{channel:?} with no known inbound reads as closed: silence beats a failed send"
            );
        }
    }

    #[test]
    fn the_window_boundary_is_exactly_24_hours() {
        let now = Timestamp::now();
        assert!(
            channel_allows_proactive(
                ChannelType::WhatsApp,
                Some(now - Elapsed::hours(24) + Elapsed::seconds(1)),
                now
            ),
            "a second inside the window is still open"
        );
        assert!(
            !channel_allows_proactive(ChannelType::WhatsApp, Some(now - Elapsed::hours(24)), now),
            "the 24th hour itself is closed"
        );
    }

    #[test]
    fn a_session_row_gives_its_last_inbound() {
        let at = Timestamp::parse_from_rfc3339("2026-12-01T22:56:00Z").unwrap();
        assert_eq!(
            session_last_inbound(&serde_json::json!({ "last_message_at": "2026-12-01T22:56:00Z" })),
            Some(at),
            "an RFC 3339 last_message_at is the last inbound"
        );
        assert_eq!(
            session_last_inbound(&serde_json::json!({ "last_message_at": "yesterday" })),
            None,
            "an unparseable one reads as none, which the window reads as closed"
        );
        assert_eq!(
            session_last_inbound(&serde_json::json!({})),
            None,
            "a row with none reads as none"
        );
    }
}
