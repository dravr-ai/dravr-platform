// ABOUTME: feedback.recorded — the one notify event every kind of athlete feedback emits (carnet#1235)
// ABOUTME: Thumbs ratings, channel reactions and feedback-thread messages all reach the team through this one call site
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! How the team hears about feedback.
//!
//! An athlete gives feedback three ways: a thumb on an agent reply (with an
//! optional reason after a thumbs-down), an emoji reaction on a channel
//! message, and a message in the in-app feedback thread. Each writes its own
//! row and then calls [`emit_feedback_recorded`], so the Slack rule, the
//! `PostHog` mirror and Cloud Logging see one event shape whatever the surface.
//!
//! The event is tier `product` in the contremaitre catalogue: `PostHog`
//! receives it, the text preview included, only for an athlete who opted in
//! to analytics. Slack and Cloud Logging receive it for everyone, which is
//! why the text is cut to [`PREVIEW_CHARS`] rather than carried whole.
//!
//! `feedback_id` names the row the feedback was stored as, so the Reply and
//! Show full text buttons on its Slack card can find it again (carnet#1392):
//! the thread message for `thread`, the `chat_message_feedback` row for
//! `thumbs` and `reaction`.

use bytes::Bytes;
use dravr_tronc::notifications::{SlackClient, SlackConfig, SlackFile, SlackResult};
use dravr_tronc::notify::RoutingRule;
use pierre_contremaitre::notify_routing::NOTIFY_ROUTING_PROVIDER;
use pierre_core::models::TenantId;
use pierre_services::answering_agent::answering_agent;
use secrecy::ExposeSecret;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::ops_slack;

/// The event every kind of feedback emits, whose routing rule names the
/// feedback room: where a screenshot is shared, and where the card's Reply
/// and Show full text buttons are honoured.
pub(crate) const FEEDBACK_RECORDED_EVENT: &str = "feedback.recorded";

/// How many characters of the athlete's text the event carries.
const PREVIEW_CHARS: usize = 280;

/// Where a piece of feedback was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeedbackSource {
    /// A thumb on an agent reply in the web or mobile app.
    Thumbs,
    /// An emoji reaction on a messaging channel's copy of a reply.
    #[cfg(feature = "client-messaging")]
    Reaction,
    /// A message in the in-app feedback thread.
    Thread,
}

impl FeedbackSource {
    /// The catalogue's spelling of the source.
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Thumbs => "thumbs",
            #[cfg(feature = "client-messaging")]
            Self::Reaction => "reaction",
            Self::Thread => "thread",
        }
    }
}

/// One piece of feedback, as the team is told about it. Every field is
/// borrowed from the write that just stored it.
#[derive(Debug)]
pub(crate) struct FeedbackRecorded<'write> {
    /// Tenant the athlete gave it in.
    pub(crate) tenant_id: TenantId,
    /// The athlete.
    pub(crate) user_id: &'write str,
    /// The row it was stored as: the thread message for a thread message,
    /// the `chat_message_feedback` row for a rating or a reaction.
    pub(crate) feedback_id: &'write str,
    /// How it was given.
    pub(crate) source: FeedbackSource,
    /// The client or channel it came from: `app` for the first-party apps,
    /// the channel's name for a reaction.
    pub(crate) surface: &'write str,
    /// `up` or `down` for a rating; `None` for a thread message.
    pub(crate) rating: Option<&'write str>,
    /// The conversation of the reply it is about, if any.
    pub(crate) conversation_id: Option<&'write str>,
    /// The reply it is about, if any.
    pub(crate) message_id: Option<&'write str>,
    /// The agent that wrote that reply, if known.
    pub(crate) agent_id: Option<&'write str>,
    /// What the athlete wrote, if anything.
    pub(crate) comment: Option<&'write str>,
    /// Whether a screenshot came with it, which is shared into the room.
    pub(crate) has_image: bool,
}

/// Tell the team about one piece of feedback.
pub(crate) fn emit_feedback_recorded(feedback: &FeedbackRecorded<'_>) {
    let comment = feedback
        .comment
        .map(str::trim)
        .filter(|text| !text.is_empty());
    info!(
        target: "notify",
        event = "feedback.recorded",
        user_id = %feedback.user_id,
        tenant_id = %feedback.tenant_id,
        feedback_id = %feedback.feedback_id,
        source = feedback.source.as_str(),
        surface = feedback.surface,
        rating = feedback.rating.unwrap_or("none"),
        conversation_id = feedback.conversation_id.unwrap_or("none"),
        message_id = feedback.message_id.unwrap_or("none"),
        agent_id = feedback.agent_id.unwrap_or("none"),
        comment_len = comment.map_or(0, |text| text.chars().count()),
        comment_preview = %comment.map_or_default(preview),
        has_image = feedback.has_image,
        "athlete feedback recorded"
    );
}

/// Share the screenshot of feedback `feedback_id` into the feedback room,
/// beside its card: uploaded into the workspace with Slack's file upload, so
/// the athlete's image never sits behind a public URL.
///
/// Called after the feedback is stored, so the athlete's message stands
/// whether or not Slack takes the file; a failure is logged, never returned.
/// The upload is awaited inside the feedback request, so it is done before
/// the request answers rather than left to run where a Cloud Run instance
/// with `cpu_idle` has no CPU for it (carnet#1352). The room is the one the
/// `feedback.recorded` rule names, never the routing's default room, and a
/// deployment without a bot token or that rule shares nothing. A process
/// whose environment label the rule's `enabled_envs` does not list, such as
/// a laptop, shares nothing either: its card is not posted, so the image
/// would land in the room alone.
pub(crate) async fn share_feedback_image(
    resources: &ServerContext,
    feedback_id: &str,
    media_type: &str,
    bytes: Bytes,
) {
    use dravr_tronc::notify::RoutingProvider;

    let Some(bot_token) = resources.common.config.webhooks.slack_bot_token.as_ref() else {
        warn!(
            feedback_id,
            "SLACK_BOT_TOKEN not configured; the feedback screenshot was not shared"
        );
        return;
    };
    if !shares_in_this_environment(
        NOTIFY_ROUTING_PROVIDER
            .route_for(FEEDBACK_RECORDED_EVENT)
            .as_ref(),
        pierre_logging::notify_environment_label(),
    ) {
        info!(
            feedback_id,
            "the feedback rule does not post from this environment; the screenshot was not shared"
        );
        return;
    }
    let Some(room) = NOTIFY_ROUTING_PROVIDER.event_channel(FEEDBACK_RECORDED_EVENT) else {
        warn!(
            feedback_id,
            "no routing rule names the feedback room; the screenshot was not shared"
        );
        return;
    };
    // Slack's own host in a deployment; the origin a test context's adapter
    // factory names otherwise, so no fixture token reaches Slack.
    #[cfg(feature = "client-messaging")]
    let api_origin = ops_slack::api_origin(resources);
    #[cfg(not(feature = "client-messaging"))]
    let api_origin: Option<String> = None;
    let client = ops_slack::client(
        &SlackConfig {
            bot_token: bot_token.expose_secret().to_owned(),
            error_channel: String::new(),
            signing_secret: None,
        },
        api_origin.as_deref(),
    );
    upload_screenshot(&client, &room, feedback_id, media_type, bytes).await;
}

/// Whether the screenshot goes where its card goes: `rule`, the
/// `feedback.recorded` rule, admits the process's environment `label`.
/// With no label (logging not initialised) the rule's environments are not
/// consulted, as no card was held back by them either.
fn shares_in_this_environment(rule: Option<&RoutingRule>, label: Option<&str>) -> bool {
    match (rule, label) {
        (Some(rule), Some(label)) => rule.allows_env(label),
        (None, Some(_)) => false,
        (_, None) => true,
    }
}

/// Upload `bytes`, the `media_type` screenshot of feedback `feedback_id`,
/// into `room`, and log whether Slack took it.
async fn upload_screenshot(
    client: &SlackClient,
    room: &str,
    feedback_id: &str,
    media_type: &str,
    bytes: Bytes,
) {
    let extension = media_type.strip_prefix("image/").unwrap_or("png");
    let file = SlackFile::new(
        format!("feedback-{feedback_id}.{extension}"),
        Vec::from(bytes),
    )
    .with_title("Screenshot")
    .with_alt_text("A screenshot an athlete attached to their feedback");
    let comment = format!("Screenshot attached to feedback `{feedback_id}`");
    match client.upload_file(room, file, Some(&comment)).await {
        SlackResult::Ok => info!(
            feedback_id,
            "feedback screenshot shared into the feedback room"
        ),
        failed => warn!(feedback_id, outcome = ?failed, "feedback screenshot not shared"),
    }
}

/// The agent that answers `user_id` in the conversation a piece of feedback
/// is about ([`answering_agent`]), so the team sees which agent the athlete
/// was rating.
///
/// A failed lookup is logged and reads as unknown: the feedback is already
/// stored, and the event is worth sending without the name.
pub(crate) async fn conversation_agent(
    resources: &ServerContext,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
) -> Option<String> {
    let repos = &resources.common.repos;
    let answering = match repos
        .chat
        .get_conversation(conversation_id, user_id, tenant_id)
        .await
    {
        Ok(Some(conversation)) => answering_agent(repos, &conversation, user_id, tenant_id).await,
        Ok(None) => Ok(None),
        Err(e) => Err(e),
    };
    match answering {
        Ok(agent) => agent.map(|agent| agent.id.to_string()),
        Err(e) => {
            warn!(error = %e, "feedback: reading the conversation's agent failed");
            None
        }
    }
}

/// A text on one line, cut to [`PREVIEW_CHARS`] characters: the athlete's on
/// the event, and the team's reply on the card it answers.
pub(crate) fn preview(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= PREVIEW_CHARS {
        return collapsed;
    }
    let mut cut: String = collapsed.chars().take(PREVIEW_CHARS).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_comment_is_kept_whole_on_one_line() {
        assert_eq!(
            preview("  the week view\n\nskips   my ride "),
            "the week view skips my ride",
            "bug: a short comment must keep every word, on one line"
        );
    }

    #[test]
    fn the_last_character_that_fits_is_kept_and_the_next_is_cut() {
        let fits = "é".repeat(PREVIEW_CHARS);
        assert_eq!(
            preview(&fits),
            fits,
            "bug: a comment exactly at the bound must travel whole, with no ellipsis"
        );

        let over = "é".repeat(PREVIEW_CHARS + 1);
        let cut = preview(&over);
        assert_eq!(
            cut,
            format!("{fits}…"),
            "bug: one character past the bound must be cut on a character, not a byte, and marked"
        );
    }

    #[test]
    fn a_screenshot_follows_its_card_out_of_an_environment_the_rule_skips() {
        let mut rule = RoutingRule::to_channel("C0FEEDBACK");
        rule.enabled_envs = Some(vec!["development".to_owned(), "production".to_owned()]);
        assert!(
            !shares_in_this_environment(Some(&rule), Some("local")),
            "bug: a laptop must not upload a screenshot whose card the rule keeps out"
        );
        assert!(
            shares_in_this_environment(Some(&rule), Some("development")),
            "bug: the deployed service must share the screenshot beside its card"
        );
        assert!(
            !shares_in_this_environment(None, Some("development")),
            "bug: a disabled feedback rule posts no card, so no screenshot either"
        );
        assert!(
            shares_in_this_environment(Some(&rule), None),
            "bug: with no resolved label the environments were never consulted"
        );
    }

    // Wire values, not a restatement: the dravr-contremaitre catalogue's
    // `feedback.recorded` entry names these three spellings of `source`, and
    // the Slack rule and PostHog insights read them.
    #[test]
    fn sources_spell_the_catalogue_values() {
        for (source, wire) in [
            (FeedbackSource::Thumbs, "thumbs"),
            #[cfg(feature = "client-messaging")]
            (FeedbackSource::Reaction, "reaction"),
            (FeedbackSource::Thread, "thread"),
        ] {
            assert_eq!(
                source.as_str(),
                wire,
                "bug: {source:?} must spell the catalogue's value"
            );
        }
    }
}
