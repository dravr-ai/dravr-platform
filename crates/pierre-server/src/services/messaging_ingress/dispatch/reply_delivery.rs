// ABOUTME: Sends a laid-out messaging reply: the placeholder settled with its words, then every other message
// ABOUTME: A reply with no words still goes out whole, and its "thinking…" placeholder is deleted, never left open

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Delivering a [`RenderedReply`].
//!
//! Where a channel streams status, the athlete is looking at a "thinking…"
//! placeholder, and only text can replace it: canot's status adapter edits a
//! message's text, never turns it into a card or a picture. So the placeholder
//! is settled with the reply's first message, and everything after it — the
//! rest of the prose, then each card, chart and control in the order the
//! layout put them, then the usage notice — goes out as messages of its own.
//!
//! A reply with no words is still a reply. Returning when there is no prose
//! message to settle the placeholder with would skip every attachment with
//! it, so a chart-only answer, or buttons alone, would reach nobody (live
//! incident corpus run 47800422648). Its messages go out, and the placeholder
//! — which has no words to become — is deleted after them.

use std::slice;

use pierre_core::models::messaging::{ChannelConfig, MessageContent};
use pierre_core::models::ConversationTurnId;
use tracing::{info, warn};

use super::super::agui::MessagingAgUiWiring;
use super::super::block_render::{RenderedReply, WRITTEN_BY_PLATFORM};
use super::super::room_echo::deletion_failure_label;
use super::super::PendingDispatch;
use super::{reply_message, send_outbound_response};

/// Route the assistant reply back to the athlete.
///
/// Prefers settling the in-channel status placeholder when the bridge is
/// active, so status and reply collapse into a single chat message. Falls
/// back to the standard outbound send when the bridge is disabled
/// (`WhatsApp`/Messenger), inactive (credentials missing), or errored mid-turn
/// (edit rejected).
///
/// `rendered.prose` arrives already split to what one message on this channel
/// carries, so a long answer is several bubbles rather than a truncated one.
/// The placeholder — a single editable message — settles the first of them.
///
/// AG-UI streams the reply by editing the placeholder it already posted, so
/// once it settles, the first message is delivered and a second send would
/// duplicate it. It settles that message only: the continuation and the
/// attachments are different messages and still go out. Returning there
/// once silently dropped every chart on Slack, which streams status always
/// (observed 2026-08-20).
///
/// A reply with no words — buttons, a chart or a reconnect control alone —
/// has nothing to settle the placeholder with. The status updates stop, the
/// messages go out, and the placeholder is deleted
/// ([`close_wordless_placeholder`]).
pub(super) async fn deliver_reply(
    dispatch: &PendingDispatch,
    messaging_agui: Option<&MessagingAgUiWiring>,
    channel_config: &ChannelConfig,
    rendered: RenderedReply,
    turn_id: ConversationTurnId,
    assistant_message_id: &str,
) {
    let first_words = rendered.prose.first().cloned();
    let settled = match (messaging_agui, first_words.as_deref()) {
        (Some(wiring), Some(words)) => {
            wiring
                .finalize_reply(words, dispatch, Some(assistant_message_id))
                .await
        }
        _ => false,
    };
    // Left running, the consumer would keep writing progress into a
    // placeholder this reply is about to delete.
    let wordless_placeholder = messaging_agui
        .and_then(|wiring| wiring.placeholder_message_id().map(|id| (wiring, id)))
        .filter(|_| first_words.is_none());
    if let Some((wiring, _)) = wordless_placeholder {
        wiring.stop_status_updates();
    }
    let stand_in = wordless_placeholder.map(|_| placeholder_stand_in(&rendered.attachments));

    // The words lead `into_messages`, so a settled placeholder carries the
    // first of them and the rest go out after it.
    let messages = rendered.into_messages();
    let mut accepted = usize::from(settled);
    let mut failed = 0_usize;
    for content in messages.into_iter().skip(usize::from(settled)) {
        if send_outbound_response(
            dispatch,
            channel_config,
            &reply_message(dispatch, turn_id, content),
            Some(assistant_message_id),
        )
        .await
        {
            accepted += 1;
        } else {
            failed += 1;
        }
    }
    if let (Some((wiring, placeholder_id)), Some(stand_in)) = (wordless_placeholder, stand_in) {
        close_wordless_placeholder(dispatch, wiring, placeholder_id, channel_config, &stand_in)
            .await;
    }
    // `accepted` counts the settled placeholder as the message it became;
    // `failed` messages were queued for the retry worker.
    if failed == 0 {
        info!(
            channel = %dispatch.channel,
            placeholder_settled = settled,
            accepted,
            failed,
            "messaging reply handed to the channel"
        );
    } else {
        warn!(
            channel = %dispatch.channel,
            placeholder_settled = settled,
            accepted,
            failed,
            "messaging reply handed to the channel"
        );
    }
}

/// Send a card that is the turn's whole answer, then take the placeholder
/// down as a reply with no words does.
///
/// The card is a command's, no coaching answer, so no assistant message is
/// pointed at and an emoji on it rates nothing.
pub(super) async fn deliver_card(
    dispatch: &PendingDispatch,
    messaging_agui: Option<&MessagingAgUiWiring>,
    channel_config: &ChannelConfig,
    card: MessageContent,
) {
    let placeholder =
        messaging_agui.and_then(|wiring| wiring.placeholder_message_id().map(|id| (wiring, id)));
    if let Some((wiring, _)) = placeholder {
        wiring.stop_status_updates();
    }
    let message = reply_message(dispatch, dispatch.turn_id, card);
    send_outbound_response(dispatch, channel_config, &message, None).await;
    if let Some((wiring, id)) = placeholder {
        let stand_in = placeholder_stand_in(slice::from_ref(&message.content));
        close_wordless_placeholder(dispatch, wiring, id, channel_config, &stand_in).await;
    }
}

/// Take down the placeholder of a reply that has no words, once its messages
/// are out.
///
/// Deleted, because nothing the reply holds is the answer to write into it:
/// left standing, the athlete reads "thinking…" over an answer that already
/// arrived. Where the channel cannot delete (canot deletes on Telegram,
/// Discord and Slack; not on `WhatsApp` or Messenger) or refuses to (a Slack
/// bot answered `cant_delete_message`), it is settled with `stand_in` instead,
/// the reply's card title or chart caption, so it at least stops saying the
/// answer is still coming.
///
/// The settle passes no assistant message: what the placeholder then holds is
/// a heading, not the answer, so an emoji on it rates nothing.
async fn close_wordless_placeholder(
    dispatch: &PendingDispatch,
    wiring: &MessagingAgUiWiring,
    placeholder_id: &str,
    channel_config: &ChannelConfig,
    stand_in: &str,
) {
    // AG-UI posts a placeholder only into a named conversation, so one is
    // always there to delete from; were it not, the placeholder is still
    // settled below rather than left saying "thinking…".
    let reason = match dispatch.conversation_id.as_deref() {
        Some(conversation_id) => match dispatch
            .adapter
            .delete_message(conversation_id, placeholder_id, channel_config)
            .await
        {
            Ok(()) => {
                info!(
                    channel = %dispatch.channel,
                    "status placeholder of a reply with no words deleted"
                );
                return;
            }
            // A fixed phrase and the HTTP status, never the vendor's text.
            Err(error) => deletion_failure_label(&error),
        },
        None => "no conversation to delete it from".to_owned(),
    };
    let settled = wiring.finalize_reply(stand_in, dispatch, None).await;
    warn!(
        channel = %dispatch.channel,
        reason = %reason,
        settled_with_stand_in = settled,
        "could not delete the status placeholder of a reply with no words; settling it with the reply's heading"
    );
}

/// What an undeletable placeholder of a reply with no words is settled with:
/// the title of the reply's first titled card (the agent heading its buttons,
/// or the provider a reconnect control names), else the caption of its first
/// chart, else the product's name.
fn placeholder_stand_in(attachments: &[MessageContent]) -> String {
    let card_title = attachments.iter().find_map(|attachment| match attachment {
        MessageContent::Card { title, .. } if !title.trim().is_empty() => Some(title),
        MessageContent::Card { .. }
        | MessageContent::Media { .. }
        | MessageContent::Text { .. }
        | MessageContent::RichText { .. }
        | MessageContent::Location { .. } => None,
    });
    let caption = || {
        attachments.iter().find_map(|attachment| match attachment {
            MessageContent::Media {
                caption: Some(caption),
                ..
            } if !caption.trim().is_empty() => Some(caption),
            MessageContent::Media { .. }
            | MessageContent::Card { .. }
            | MessageContent::Text { .. }
            | MessageContent::RichText { .. }
            | MessageContent::Location { .. } => None,
        })
    };
    card_title
        .or_else(caption)
        .map_or_else(|| WRITTEN_BY_PLATFORM.to_owned(), Clone::clone)
}

#[cfg(test)]
mod tests {
    use pierre_core::models::messaging::CardAction;

    use super::*;

    fn chart(caption: Option<&str>) -> MessageContent {
        MessageContent::Media {
            url: "https://dravr.ai/viz/token".to_owned(),
            mime_type: "image/png".to_owned(),
            caption: caption.map(str::to_owned),
        }
    }

    fn card(title: &str) -> MessageContent {
        MessageContent::Card {
            title: title.to_owned(),
            body: String::new(),
            actions: vec![CardAction {
                label: "Oui".to_owned(),
                action_type: "postback".to_owned(),
                value: "qr:0:Oui".to_owned(),
            }],
        }
    }

    #[test]
    fn a_card_title_stands_in_before_any_caption() {
        assert_eq!(
            placeholder_stand_in(&[chart(Some("Charge")), card("Coach Endurance")]),
            "Coach Endurance",
            "bug: the card's title must stand in for the placeholder before a chart's caption"
        );
    }

    #[test]
    fn a_chart_only_reply_stands_in_with_its_first_caption() {
        assert_eq!(
            placeholder_stand_in(&[chart(None), chart(Some("Charge des 6 semaines"))]),
            "Charge des 6 semaines",
            "bug: a chart-only reply's placeholder must take the first non-blank caption"
        );
    }

    #[test]
    fn a_reply_with_no_text_anywhere_stands_in_with_the_product_name() {
        assert_eq!(
            placeholder_stand_in(&[chart(Some("  ")), card(" ")]),
            WRITTEN_BY_PLATFORM,
            "bug: with no title and no caption the placeholder still stops saying thinking"
        );
    }
}
