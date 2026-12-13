// ABOUTME: The quick-reply card render_reply lays out passes every canot channel renderer the platform enables
// ABOUTME: Walks each rendered payload so no channel is handed an empty text, title, label, description or body

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! A reply that ends on the model's quick replies closes on a card with an
//! empty body, titled with the agent the reply speaks as or the product's
//! name. Slack rejects a section block whose text is empty and Discord an
//! embed whose description is, so a card the platform lays out must render,
//! on every channel the server enables (`client-messaging` turns on canot's
//! `all-channels`), into a payload with no blank text element. These tests
//! take the messages `render_reply` produces and hand each one to the
//! channel's own canot renderer, the code the adapter runs before it posts.

use dravr_canot::channels::discord::renderer::DiscordRenderer;
use dravr_canot::channels::messenger::renderer::MessengerRenderer;
use dravr_canot::channels::slack::renderer::SlackRenderer;
use dravr_canot::channels::telegram::renderer::TelegramRenderer;
use dravr_canot::channels::whatsapp::renderer::WhatsAppRenderer;
use dravr_canot::renderer::ResponseRenderer;
use dravr_canot::turn::ConversationTurnId as CanotTurnId;
use pierre_chat_pipeline::{
    build_envelope, ActionKind, QuotaState, SurfaceProfile, TurnAction, TurnState, TurnTelemetry,
};
use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
use pierre_core::models::messaging::{ChannelType, MessageContent, OutgoingMessage};
use pierre_core::models::{
    ConversationRecord, ConversationTurnId, MessageRecord, CHANNEL_TYPE_WEB,
};
use pierre_core::transport::TransportPolicy;
use pierre_mcp_server::services::messaging_ingress::block_render::render_reply;
use pierre_mcp_server::services::messaging_ingress::surface::messaging_surface_request;
use serde_json::{json, Value};

/// Every channel canot's `all-channels` builds, which `client-messaging`
/// enables.
const CHANNELS: [ChannelType; 5] = [
    ChannelType::Slack,
    ChannelType::Discord,
    ChannelType::Telegram,
    ChannelType::WhatsApp,
    ChannelType::Messenger,
];

/// The channels whose surface draws buttons, so a closing card must reach
/// them: the test is vacuous for a channel that produced no card.
const BUTTON_CHANNELS: [ChannelType; 3] = [
    ChannelType::Slack,
    ChannelType::Discord,
    ChannelType::Telegram,
];

/// A one-message reply's words.
const WORDS: &str = "Ta sortie longue de dimanche était bien dosée. On garde ce rythme demain?";

/// The agent a bound reply speaks as.
const AGENT: &str = "Own Agent";

/// The fields a channel shows as words: an empty one is a blank element the
/// channel rejects or draws as nothing.
const TEXT_FIELDS: [&str; 5] = ["text", "title", "label", "description", "body"];

/// The channel's own canot renderer. Exhaustive, so a sixth channel fails to
/// compile here until it is covered.
fn renderer(channel: ChannelType) -> Box<dyn ResponseRenderer> {
    match channel {
        ChannelType::Slack => Box::new(SlackRenderer),
        ChannelType::Discord => Box::new(DiscordRenderer),
        ChannelType::Telegram => Box::new(TelegramRenderer),
        ChannelType::WhatsApp => Box::new(WhatsAppRenderer),
        ChannelType::Messenger => Box::new(MessengerRenderer),
    }
}

fn profile(channel: ChannelType) -> SurfaceProfile {
    SurfaceProfile::resolve(&messaging_surface_request(channel, "fr".to_owned(), None))
}

fn message(id: &str, role: &str, content: &str) -> MessageRecord {
    MessageRecord {
        id: id.to_owned(),
        conversation_id: "conv-1".to_owned(),
        role: role.to_owned(),
        content: content.to_owned(),
        token_count: Some(42),
        prompt_tokens: Some(120),
        model: Some("opus".to_owned()),
        finish_reason: Some("stop".to_owned()),
        content_blocks: None,
        created_at: "2026-12-07T00:00:00Z".to_owned(),
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: None,
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: Vec::new(),
    }
}

fn conversation() -> ConversationRecord {
    ConversationRecord {
        id: "conv-1".to_owned(),
        user_id: "user-1".to_owned(),
        tenant_id: "tenant-1".to_owned(),
        title: "Sortie longue".to_owned(),
        model: "opus".to_owned(),
        agent_id: None,
        session_id: None,
        total_tokens: 162,
        created_at: "2026-12-07T00:00:00Z".to_owned(),
        updated_at: "2026-12-07T00:05:00Z".to_owned(),
        group_id: None,
        channel_type: CHANNEL_TYPE_WEB.to_owned(),
        onboarding_state: None,
        archived_at: None,
        personal: false,
        subject_user_id: None,
        subject_group_id: None,
    }
}

fn telemetry() -> TurnTelemetry {
    TurnTelemetry {
        model: "claude-opus-4".to_owned(),
        provider_name: "copilot_headless".to_owned(),
        tools_called: Vec::new(),
        tool_calls_count: 0,
        activity_list_captured: false,
        activities_prefetched: false,
        usage: None,
        quota_exempt_usage: None,
        identity_leak: None,
        provider_warnings: Vec::new(),
    }
}

/// A turn whose reply is `content` and closes on the model's quick replies,
/// as the quick-replies stage lifts them out of the `dravr-actions` fence:
/// untitled `qr:<slot>:<text>` postbacks. `answered_by` is the agent the
/// reply speaks as, if one is bound.
fn quick_reply_turn(content: &str, answered_by: Option<&str>) -> TurnState {
    let quick_reply = |slot: usize, text: &str| TurnAction {
        label: text.to_owned(),
        kind: ActionKind::Postback,
        value: format!("qr:{slot}:{text}"),
    };
    TurnState {
        turn_id: ConversationTurnId::new(),
        user_message: message("msg-user", "user", "Comment était ma sortie?"),
        assistant_message: message("msg-asst", "assistant", content),
        conversation: conversation(),
        content: content.to_owned(),
        finish_reason: Some("stop".to_owned()),
        activity_list: None,
        introduction_end: None,
        telemetry: telemetry(),
        quota: QuotaState::Ok,
        reconnect: None,
        ai_consent: Vec::new(),
        verdict_chips: Vec::new(),
        scene_images: Vec::new(),
        actions: vec![
            quick_reply(0, "Oui, même rythme"),
            quick_reply(1, "Plus facile"),
            quick_reply(2, "Montre ma semaine"),
        ],
        actions_title: None,
        answered_by: answered_by.map(str::to_owned),
    }
}

/// Every message the reply sends on `channel`, in order, as the dispatch lays
/// it out: the envelope for the channel's surface, then `render_reply` with
/// the envelope's own `answered_by`.
fn reply_messages(channel: ChannelType, state: TurnState) -> Vec<MessageContent> {
    let profile = profile(channel);
    let envelope = build_envelope(&profile, state);
    render_reply(
        &profile.render,
        &envelope.assistant,
        envelope.answered_by.as_deref(),
        &MessagingStringsRegistry::new(),
        "fr",
    )
    .into_messages()
}

/// Every path under `value` where a [`TEXT_FIELDS`] key holds an empty or
/// blank string.
fn blank_text_paths(value: &Value, path: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (key, child) in fields {
                let child_path = format!("{path}.{key}");
                if TEXT_FIELDS.contains(&key.as_str())
                    && child.as_str().is_some_and(|text| text.trim().is_empty())
                {
                    found.push(child_path.clone());
                }
                blank_text_paths(child, &child_path, found);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                blank_text_paths(item, &format!("{path}[{index}]"), found);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// Render every message of a reply on `channel` with canot's renderer and
/// require an `Ok` payload with no blank text element. Returns the cards it
/// rendered, as `(title, body)`.
fn render_all(
    channel: ChannelType,
    messages: &[MessageContent],
    case: &str,
) -> Vec<(String, String)> {
    let renderer = renderer(channel);
    let mut cards = Vec::new();
    for (index, content) in messages.iter().enumerate() {
        if let MessageContent::Card { title, body, .. } = content {
            cards.push((title.clone(), body.clone()));
        }
        let outgoing = OutgoingMessage {
            channel_type: channel,
            recipient_id: "recipient-quick-reply".to_owned(),
            content: content.clone(),
            turn_id: CanotTurnId::new(),
            reply_to: None,
            thread_id: None,
        };
        let payload = renderer.render(&outgoing).unwrap_or_else(|error| {
            panic!("bug: {channel:?} refused message {index} of the {case} reply: {error}; {content:?}")
        });
        let mut blank = Vec::new();
        blank_text_paths(&payload, "$", &mut blank);
        assert!(
            blank.is_empty(),
            "bug: {channel:?} payload of message {index} of the {case} reply has blank text at {blank:?}: {payload}"
        );
    }
    cards
}

/// For each channel, the reply `state_for` builds renders cleanly, and a
/// channel that draws buttons got the closing card titled `title` with no
/// body.
fn assert_renders_everywhere(case: &str, title: &str, state_for: impl Fn() -> TurnState) {
    for channel in CHANNELS {
        let draws_buttons = profile(channel).render.blocks.action_buttons;
        if BUTTON_CHANNELS.contains(&channel) {
            assert!(
                draws_buttons,
                "bug: {channel:?} is expected to draw buttons; the test would be vacuous"
            );
        }
        let messages = reply_messages(channel, state_for());
        let cards = render_all(channel, &messages, case);
        if draws_buttons {
            assert_eq!(
                cards,
                [(title.to_owned(), String::new())],
                "bug: {channel:?} must close the {case} reply on one card titled {title:?}: {messages:?}"
            );
        }
    }
}

/// A one-message reply with quick replies and no agent behind it.
#[test]
fn a_one_message_reply_with_quick_replies_renders_on_every_channel() {
    assert_renders_everywhere("one-message", "Dravr", || quick_reply_turn(WORDS, None));
}

/// The same reply from a bound agent, which heads the card.
#[test]
fn a_one_message_reply_from_an_agent_renders_on_every_channel() {
    assert_renders_everywhere("agent one-message", AGENT, || {
        quick_reply_turn(WORDS, Some(AGENT))
    });
}

/// A reply that is nothing but the buttons, with and without an agent.
#[test]
fn buttons_alone_render_on_every_channel() {
    assert_renders_everywhere("buttons-only", "Dravr", || quick_reply_turn("", None));
    assert_renders_everywhere("agent buttons-only", AGENT, || {
        quick_reply_turn("", Some(AGENT))
    });
}

/// The walk finds a blank element however deep it sits, and names its path.
#[test]
fn the_walk_names_a_nested_blank_text() {
    let payload = json!({
        "blocks": [
            { "type": "section", "text": { "type": "mrkdwn", "text": "" } },
            { "type": "actions", "elements": [{ "text": { "text": "Oui" }, "label": " " }] }
        ],
        "title": "Dravr"
    });
    let mut found = Vec::new();
    blank_text_paths(&payload, "$", &mut found);
    assert_eq!(
        found,
        ["$.blocks[0].text.text", "$.blocks[1].elements[0].label"],
        "bug: the walk must name every blank text by its path, however deep"
    );
}
