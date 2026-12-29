// ABOUTME: A routine post no linked chat could take: recorded, then laid out for the chat the athlete writes from that day
// ABOUTME: The record is an unposted once-claim; releasing it is the take, so the post follows the athlete once

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1949. A routine post lands in the app when no linked chat can take
//! it: each DM's window is closed (Meta's 24 hours on `WhatsApp` and
//! Messenger) or the link was never written on. When the athlete writes on a
//! DM later the same local day and the post is still unread in the app, it
//! follows them there: after the agent's answer to what they wrote, under a
//! lead-in, once. A post their door keeps in the app does not follow.
//!
//! No table of its own. The post is recorded as a claim that never posts,
//! purpose [`HELD_POST`], subject `<purpose>:<thread>:<message>`, stamped
//! when it was held. Releasing the claim with its lease token is the take:
//! of two replicas serving two messages at once, one takes it. A claim from
//! an earlier local day, or for a post read in the app, is released when
//! next read, unsent.
//!
//! A check-in does not follow: a DM written the same day is its answer
//! already. Nothing follows an account refused for the Terms it owes
//! (carnet#1081): its held posts are read again at delivery, and stay in the
//! app.

use std::fmt;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::{
    ActionKind, AssistantTurn, ReplyBlock, ScenePublishRequest, TurnAction,
};
use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_HELD_LEAD_IN;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{PersistedReplyBlock, PostPurpose, ACTIONS_BLOCK_TYPE};
use pierre_database::repositories::UnpostedClaim;
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::legal_acceptance::send_held;
use serde_json::Value;
use tracing::{debug, warn};

use super::PostAthlete;
use crate::mcp::resources::ServerContext;
use crate::services::messaging_ingress::block_render::{render_reply, RenderedReply};
use crate::services::messaging_ingress::scene_publisher::{
    athlete_color_scheme, MessagingScenePublisher,
};
use crate::services::messaging_ingress::surface::messaging_render_profile;

/// The claim purpose a held post is recorded under.
pub(crate) const HELD_POST: &str = "held_post";

/// How old a held post's record may grow before a new one clears it: past
/// it the post was held on an earlier local day in every zone, and can no
/// longer follow anyone.
const HELD_RECORD_LIFETIME: Elapsed = Elapsed::hours(48);

/// Record that the post `message_id` for `purpose`, stored in the athlete's
/// thread `conversation_id`, was held off their chats at `now`, so it can
/// follow them to the next one they write on today.
///
/// The athlete's records older than [`HELD_RECORD_LIFETIME`] are released
/// first: an athlete who never writes on a DM again would otherwise keep
/// one per held post. A check-in is never recorded. A failed write is
/// logged: the post stays in the app, where it already is.
pub(crate) async fn record_held(
    resources: &ServerContext,
    athlete: PostAthlete,
    purpose: PostPurpose,
    conversation_id: &str,
    message_id: &str,
    now: Timestamp,
) {
    if purpose == PostPurpose::CheckIn {
        return;
    }
    release_expired(resources, athlete, now - HELD_RECORD_LIFETIME).await;
    let subject = format!("{}:{conversation_id}:{message_id}", purpose.as_str());
    match resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_once(
            athlete.tenant_id,
            athlete.user_id,
            HELD_POST,
            &subject,
            now,
            now,
        )
        .await
    {
        Ok(Some(_)) => {}
        Ok(None) => debug!("Held post: this post was recorded already"),
        Err(e) => {
            warn!(error = %e, "Held post: not recorded; it stays in the app only");
        }
    }
}

/// A post held off the athlete's chats earlier today, still unread in the
/// app.
pub(crate) struct HeldPost {
    /// The claim's subject, which names it.
    subject: String,
    /// The token that takes it.
    lease_token: String,
    /// What the post was, as its delivery reported it (`routine`, say).
    purpose: String,
    /// The athlete's thread the post is stored in.
    conversation_id: String,
    /// The stored post.
    message_id: String,
}

/// Prints every field but the lease token, which grants the right to take
/// the post and so stays out of logs and panics.
impl fmt::Debug for HeldPost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldPost")
            .field("subject", &self.subject)
            .field("lease_token", &"[redacted]")
            .field("purpose", &self.purpose)
            .field("conversation_id", &self.conversation_id)
            .field("message_id", &self.message_id)
            .finish()
    }
}

impl HeldPost {
    /// The held post `claim` records; the claim back when its subject does
    /// not read as one.
    fn of(claim: UnpostedClaim) -> Result<Self, UnpostedClaim> {
        let mut parts = claim.subject.splitn(3, ':');
        let (Some(purpose), Some(conversation_id), Some(message_id)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(claim);
        };
        Ok(Self {
            purpose: purpose.to_owned(),
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            subject: claim.subject,
            lease_token: claim.lease_token,
        })
    }

    /// What the post was, as its delivery reported it.
    pub(crate) fn purpose(&self) -> &str {
        &self.purpose
    }

    /// The stored post's id.
    pub(crate) fn message_id(&self) -> &str {
        &self.message_id
    }

    /// Take the post to send it. `false` when another message took it first,
    /// or the take failed (logged): either way it is not sent from here.
    pub(crate) async fn take(&self, resources: &ServerContext, athlete: PostAthlete) -> bool {
        release(resources, athlete, &self.subject, &self.lease_token).await
    }

    /// The post laid out for `channel` in `locale`: the lead-in, its text,
    /// then its charts as images and the buttons it ends on, as a live reply on
    /// that channel is. A channel that draws no buttons gets the words. `None`
    /// when the stored post cannot be read (logged) or is gone.
    pub(crate) async fn render(
        &self,
        resources: &Arc<ServerContext>,
        athlete: PostAthlete,
        channel: ChannelType,
        locale: &str,
    ) -> Option<RenderedReply> {
        use pierre_chat_pipeline::ScenePublisher;

        let user = athlete.user_id.to_string();
        let message = match resources
            .common
            .repos
            .chat
            .get_message(
                &self.conversation_id,
                &user,
                athlete.tenant_id,
                &self.message_id,
            )
            .await
        {
            Ok(message) => message?,
            Err(e) => {
                warn!(error = %e, "Held post: the stored post is unreadable; not sent");
                return None;
            }
        };
        let profile = messaging_render_profile(channel, locale);
        // The post was laid out for the app, which draws a chart from its
        // spec; a chat fetches an image, minted by the publisher a live
        // reply's charts go through.
        let charts = match message.content_blocks.as_deref() {
            Some(specs) => MessagingScenePublisher::new(
                Arc::clone(resources),
                profile.render,
                athlete_color_scheme(resources, athlete.user_id).await,
            )
            .publish(&ScenePublishRequest {
                specs,
                conversation_id: &self.conversation_id,
                user_id: &user,
                tenant_id: athlete.tenant_id,
                message_id: &self.message_id,
                locale,
            }),
            None => Vec::new(),
        };
        let buttons = if profile.render.blocks.action_buttons {
            stored_buttons(message.content_blocks.as_deref())
        } else {
            None
        };
        let strings = &resources.mcp.messaging_strings_registry;
        let lead_in = strings.get(KEY_PLATFORM_POST_HELD_LEAD_IN, locale);
        let mut blocks = vec![ReplyBlock::Prose {
            text: format!("{lead_in}\n\n{}", message.content),
        }];
        blocks.extend(charts.into_iter().map(|chart| ReplyBlock::SceneImage {
            url: chart.url,
            mime_type: chart.mime_type,
            caption: chart.caption,
        }));
        blocks.extend(buttons);
        let assistant = AssistantTurn {
            message,
            blocks,
            finish_reason: None,
        };
        Some(render_reply(
            &profile.render,
            &assistant,
            None,
            strings,
            locale,
        ))
    }
}

/// The buttons a stored post ends on, read back from its `content_blocks`;
/// `None` for a post that carries none, or whose entry does not read (logged).
fn stored_buttons(stored: Option<&str>) -> Option<ReplyBlock> {
    let entries: Vec<Value> = serde_json::from_str(stored?)
        .inspect_err(|e| warn!(error = %e, "Held post: its stored blocks are unreadable"))
        .ok()?;
    let entry = entries
        .into_iter()
        .find(|entry| entry.get("type").and_then(Value::as_str) == Some(ACTIONS_BLOCK_TYPE))?;
    let block = serde_json::from_value::<PersistedReplyBlock>(entry)
        .inspect_err(|e| warn!(error = %e, "Held post: its stored buttons are unreadable"))
        .ok()?;
    let PersistedReplyBlock::Actions { title, actions } = block else {
        return None;
    };
    Some(ReplyBlock::Actions {
        title,
        actions: actions
            .into_iter()
            .map(|action| TurnAction {
                label: action.label,
                kind: ActionKind::from_wire(&action.action_type),
                value: action.value,
            })
            .collect(),
    })
}

/// The posts held off `athlete`'s chats since their local midnight before
/// `now` that they have not read in the app, oldest first.
///
/// A held post from an earlier day, one they read in the app, and a record
/// that names no post are released here, unsent. An unreadable record or
/// read marker skips the post this time (logged). None follows an account
/// that owes the Terms ([`send_held`]): the records stay, and expire.
pub(crate) async fn held_and_unread(
    resources: &ServerContext,
    athlete: PostAthlete,
    now: Timestamp,
) -> Vec<HeldPost> {
    let Some(claims) = held_records(resources, athlete).await else {
        return Vec::new();
    };
    if claims.is_empty() {
        return Vec::new();
    }
    if send_held(&resources.common.repos, athlete.user_id).await {
        debug!(user_id = %athlete.user_id, "Held post: the account owes the Terms; nothing follows");
        return Vec::new();
    }
    let zone = athlete_zone(&resources.common.repos, athlete.user_id).await;
    let today = match zone.start_of_day(zone.date_at(now)) {
        Ok(today) => today,
        Err(e) => {
            warn!(error = %e, "Held post: the athlete's local midnight is unreadable");
            return Vec::new();
        }
    };
    let mut owed = Vec::new();
    for claim in claims {
        if let Some(post) = still_owed(resources, athlete, claim, today).await {
            owed.push(post);
        }
    }
    owed
}

/// `claim`'s post when it is still owed: held since `today` began and unread
/// in the app. A record from an earlier day, for a post read in the app, or
/// naming no post is released; an unreadable read marker leaves it for the
/// next message (logged).
async fn still_owed(
    resources: &ServerContext,
    athlete: PostAthlete,
    claim: UnpostedClaim,
    today: Timestamp,
) -> Option<HeldPost> {
    let earlier_day = claim.claimed_at < today;
    let post = match HeldPost::of(claim) {
        Ok(post) => post,
        Err(claim) => {
            release(resources, athlete, &claim.subject, &claim.lease_token).await;
            return None;
        }
    };
    if earlier_day {
        post.take(resources, athlete).await;
        return None;
    }
    match resources
        .common
        .repos
        .chat
        .has_read_message(
            &post.conversation_id,
            &athlete.user_id.to_string(),
            athlete.tenant_id,
            &post.message_id,
        )
        .await
    {
        Ok(false) => Some(post),
        Ok(true) => {
            post.take(resources, athlete).await;
            None
        }
        Err(e) => {
            warn!(error = %e, "Held post: whether the athlete read it is unknown; not sent this time");
            None
        }
    }
}

/// Every record of a post held for `athlete` that has not followed them,
/// oldest first; `None` when they cannot be read (logged).
async fn held_records(
    resources: &ServerContext,
    athlete: PostAthlete,
) -> Option<Vec<UnpostedClaim>> {
    resources
        .common
        .repos
        .platform_post_claims
        .unposted_platform_posts(athlete.tenant_id, athlete.user_id, HELD_POST)
        .await
        .inspect_err(
            |e| warn!(error = %e, "Held post: the posts held for the athlete are unreadable"),
        )
        .ok()
}

/// Release `athlete`'s held-post records taken before `before`, unsent. An
/// unreadable list releases nothing.
async fn release_expired(resources: &ServerContext, athlete: PostAthlete, before: Timestamp) {
    let Some(claims) = held_records(resources, athlete).await else {
        return;
    };
    for claim in claims.iter().filter(|claim| claim.claimed_at < before) {
        release(resources, athlete, &claim.subject, &claim.lease_token).await;
    }
}

/// Release the held-post claim `subject` under `lease_token`: whether this
/// call released it. A failed release is logged and reads `false`.
async fn release(
    resources: &ServerContext,
    athlete: PostAthlete,
    subject: &str,
    lease_token: &str,
) -> bool {
    resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            athlete.tenant_id,
            athlete.user_id,
            HELD_POST,
            subject,
            lease_token,
        )
        .await
        .unwrap_or_else(|e| {
            warn!(error = %e, "Held post: the record could not be released");
            false
        })
}

#[cfg(test)]
mod tests {
    use pierre_chat_pipeline::stages::command_persistence::actions_content_blocks;

    use super::*;

    #[test]
    fn a_held_question_keeps_the_buttons_it_was_stored_with() {
        let button = |label: &str, value: &str| TurnAction {
            label: label.to_owned(),
            kind: ActionKind::Postback,
            value: value.to_owned(),
        };
        let asked = vec![
            button("Yes, switch", "lo:yes:road-running-agent"),
            button("Keep Mobility", "lo:no:road-running-agent"),
        ];
        let stored = actions_content_blocks(None, &asked)
            .expect("the buttons encode")
            .expect("two buttons are stored");
        let Some(ReplyBlock::Actions { title, actions }) = stored_buttons(Some(&stored)) else {
            panic!("bug: the question follows with nothing to answer it with");
        };
        assert_eq!(title, None, "bug: the buttons gained a title");
        let read: Vec<(&str, &str)> = actions
            .iter()
            .map(|action| (action.label.as_str(), action.value.as_str()))
            .collect();
        assert_eq!(
            read,
            [
                ("Yes, switch", "lo:yes:road-running-agent"),
                ("Keep Mobility", "lo:no:road-running-agent"),
            ],
            "bug: the buttons were not read back as stored"
        );
    }

    #[test]
    fn a_post_of_words_or_charts_has_no_buttons() {
        for stored in [None, Some(r#"[{"type":"line","title":"Load"}]"#)] {
            assert!(
                stored_buttons(stored).is_none(),
                "bug: buttons were read from {stored:?}"
            );
        }
    }
}
