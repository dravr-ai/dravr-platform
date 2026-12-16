// ABOUTME: A served direct message of an account that owes the Terms but is never refused is followed by a card asking to accept them
// ABOUTME: Once a week at most, claimed before it is sent and given back when the channel refuses it (carnet#1081)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Asking an existing account from its chat (carnet#1081, phase C).
//!
//! An account created before the Terms were required is asked to accept them
//! and never refused (`ask_only`). Someone who only writes from a chat never
//! sees the app's notice, so the ask follows the answer to their direct
//! message: after the answer and before the intake question, which stays the
//! last thing asked. A group gets none, since the card's link records an
//! agreement in one person's name.
//!
//! One ask per [`ASK_EVERY`], whatever the chat: the claim is the account's,
//! under its home tenant. Accepting ends the asks, as the account then owes
//! nothing.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::messaging::{ChannelConfig, OutgoingMessage};
use pierre_core::models::PostPurpose;
use tracing::{info, warn};

use super::legal_card::{legal_ask_card, LegalCardTarget};
use super::otp::apply_conversation_recipient;
use super::PendingDispatch;

/// The least time between two asks of one account, and so how long the link on
/// one works: whoever taps it late is not left waiting for the next.
pub(crate) const ASK_EVERY: Elapsed = Elapsed::days(7);

/// Send the ask behind a served direct message, when the account owes the
/// Terms without being refused for them and was not asked this week.
///
/// Best-effort: the answer already went out, so a failure is logged and the
/// next message asks instead.
pub(super) async fn maybe_send(dispatch: &PendingDispatch, channel_config: &ChannelConfig) {
    if dispatch.is_group_chat || !owes_and_is_only_asked(dispatch).await {
        return;
    }
    let Some(token) = claim(dispatch).await else {
        return;
    };
    let sent = match ask(dispatch).await {
        Some(card) => dispatch
            .adapter
            .send(&card, channel_config)
            .await
            .map_err(|e| warn!(error = %e, "Terms ask: the card failed to send"))
            .is_ok(),
        None => false,
    };
    settle(dispatch, &token, sent).await;
}

/// Whether the account owes the Terms and is asked rather than refused. An
/// unreadable acceptance asks nothing: the next message reads it again.
async fn owes_and_is_only_asked(dispatch: &PendingDispatch) -> bool {
    dispatch
        .resources
        .common
        .repos
        .legal_acceptances
        .legal_status(dispatch.auth_result.user_id)
        .await
        .map_err(|e| warn!(error = %e, "Terms ask: the acceptance is unreadable"))
        .is_ok_and(|status| status.ask_only)
}

/// The card, addressed to the direct message it follows.
async fn ask(dispatch: &PendingDispatch) -> Option<OutgoingMessage> {
    let mut card = legal_ask_card(
        &dispatch.resources,
        LegalCardTarget {
            tenant_id: dispatch.channel_tenant_id,
            channel: &dispatch.channel,
            channel_type: dispatch.channel_type,
            sender_id: &dispatch.sender_id,
            thread_id: dispatch.thread_id.clone(),
            is_direct_message: !dispatch.is_group_chat,
            locale: &dispatch.locale,
        },
    )
    .await?;
    apply_conversation_recipient(&mut card, dispatch.conversation_id.as_deref());
    Some(card)
}

/// Take this week's ask, or `None` when it was already made or the claim
/// cannot be taken.
async fn claim(dispatch: &PendingDispatch) -> Option<String> {
    let now = Timestamp::now();
    dispatch
        .resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_since(
            dispatch.user_tenant_id,
            dispatch.auth_result.user_id,
            PostPurpose::LegalAsk.as_str(),
            PostPurpose::NO_SUBJECT,
            now - ASK_EVERY,
            now,
        )
        .await
        .map_err(|e| warn!(error = %e, "Terms ask: the claim could not be taken"))
        .ok()
        .flatten()
}

/// Keep the claim on an ask that went out, or give it back so the next
/// message asks.
async fn settle(dispatch: &PendingDispatch, token: &str, sent: bool) {
    let claims = &dispatch.resources.common.repos.platform_post_claims;
    let (tenant, user) = (dispatch.user_tenant_id, dispatch.auth_result.user_id);
    let (purpose, subject) = (PostPurpose::LegalAsk.as_str(), PostPurpose::NO_SUBJECT);
    let settled = if sent {
        info!(user_id = %user, channel = %dispatch.channel, "Terms ask: sent");
        claims
            .mark_platform_post_posted(tenant, user, purpose, subject, token, Timestamp::now())
            .await
    } else {
        claims
            .release_platform_post(tenant, user, purpose, subject, token)
            .await
    };
    if let Err(e) = settled {
        warn!(error = %e, user_id = %user, sent, "Terms ask: the claim could not be settled");
    }
}
