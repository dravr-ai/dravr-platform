// ABOUTME: The reply a messaging athlete gets while their account owes the Terms: a card linking to the hosted accept page
// ABOUTME: A direct message gets the card with a link minted for that athlete; a group gets a line that names no link (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Terms card (carnet#1081, stage 2).
//!
//! A chat turn of an account that owes an acceptance of the Terms and the
//! Privacy Policy is refused at the channel link, and the athlete is answered
//! here instead of by the agent.
//!
//! **Security: direct messages only carry the link.** The link opens a page
//! that records an agreement in the athlete's name, so it is posted only in a
//! direct message; a group gets [`KEY_LEGAL_CARD_GROUP`], which asks the
//! athlete to message the bot directly. An ambient group stays silent, as it
//! does for every refusal.

use dravr_canot::turn::ConversationTurnId as CanotTurnId;
use pierre_contremaitre::legal_strings::{
    KEY_LEGAL_CARD_BUTTON, KEY_LEGAL_CARD_GROUP, KEY_LEGAL_CARD_PROMPT, KEY_LEGAL_CARD_TITLE,
};
use pierre_core::models::messaging::{CardAction, ChannelType, MessageContent, OutgoingMessage};
use pierre_core::models::TenantId;
use pierre_database::repositories::shorten_url;
use pierre_middleware::provider_link_token::{mint_legal_accept_link_token, LEGAL_ACCEPT_PATH};
use tracing::warn;
use uuid::Uuid;

use super::card_or_rich_text;
use super::connect::resolve_user_and_tenant;
use super::surface::messaging_render_profile;
use crate::mcp::resources::ServerContext;

/// Where the reply goes and how it is laid out.
pub(super) struct LegalCardTarget<'a> {
    /// The bot's tenant, under which the channel link is stored.
    pub(super) tenant_id: TenantId,
    /// The channel's slug (`telegram`, `slack`, ...).
    pub(super) channel: &'a str,
    /// The channel's kind, which decides how a card renders.
    pub(super) channel_type: ChannelType,
    /// The sender, who the link is minted for.
    pub(super) sender_id: &'a str,
    /// The thread the reply belongs to.
    pub(super) thread_id: Option<String>,
    /// A direct message: the only place the link is posted.
    pub(super) is_direct_message: bool,
    /// The language the reply is written in.
    pub(super) locale: &'a str,
}

/// The reply to a turn refused for the Terms: in a direct message, a card
/// whose button opens the hosted accept page for the athlete the channel
/// link names; in a group, or when no link can be minted, the line that asks
/// the athlete to message the bot directly.
pub(super) async fn legal_acceptance_reply(
    resources: &ServerContext,
    target: LegalCardTarget<'_>,
) -> OutgoingMessage {
    let strings = &resources.mcp.messaging_strings_registry;
    let content = match accept_url(resources, &target).await {
        Some(url) => card_or_rich_text(
            &messaging_render_profile(target.channel_type, target.locale).render,
            strings.get(KEY_LEGAL_CARD_TITLE, target.locale),
            strings.get(KEY_LEGAL_CARD_PROMPT, target.locale),
            vec![CardAction {
                label: strings.get(KEY_LEGAL_CARD_BUTTON, target.locale),
                action_type: "url".to_owned(),
                value: url,
            }],
        ),
        None => MessageContent::Text {
            body: strings.get(KEY_LEGAL_CARD_GROUP, target.locale),
        },
    };
    OutgoingMessage {
        channel_type: target.channel_type,
        recipient_id: target.sender_id.to_owned(),
        content,
        turn_id: CanotTurnId::new(),
        reply_to: None,
        thread_id: target.thread_id,
    }
}

/// The hosted accept page's link for the sender, shortened to a dot-free
/// `<base>/r/<code>` as the connect card's is; `None` outside a direct
/// message, for a sender no channel link names, or when minting fails.
async fn accept_url(resources: &ServerContext, target: &LegalCardTarget<'_>) -> Option<String> {
    if !target.is_direct_message {
        return None;
    }
    let (user_id, active_tenant): (Uuid, Uuid) = resolve_user_and_tenant(
        resources,
        target.tenant_id,
        target.channel,
        target.sender_id,
    )
    .await?;
    let token = mint_legal_accept_link_token(
        user_id,
        active_tenant,
        target.channel,
        target.thread_id.as_deref(),
        &resources.auth.admin_jwt_secret,
    )
    .map_err(|e| warn!(error = %e, "Failed to mint the Terms link-token"))
    .ok()?;
    let base_url = &resources.common.config.base_url;
    let full_url = format!(
        "{base_url}{LEGAL_ACCEPT_PATH}?token={}",
        urlencoding::encode(&token)
    );
    Some(
        shorten_url(
            resources.common.repos.short_links.as_ref(),
            base_url,
            &full_url,
            &active_tenant.to_string(),
            &user_id.to_string(),
        )
        .await,
    )
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::MessagingStringsRegistry;
    use pierre_core::models::SUPPORTED_LOCALES;

    use super::*;

    /// `WhatsApp`'s `cta_url` caps: a card past them falls back to text.
    const CTA_LABEL_MAX: usize = 20;
    const CTA_BODY_MAX: usize = 1024;

    #[test]
    fn the_terms_card_fits_a_whatsapp_cta_url_in_every_locale() {
        let registry = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            let label = registry.get(KEY_LEGAL_CARD_BUTTON, locale);
            assert!(!label.trim().is_empty(), "{locale} button label is empty");
            assert!(
                label.chars().count() <= CTA_LABEL_MAX,
                "{locale} {KEY_LEGAL_CARD_BUTTON} is {label:?}, past the cta_url label cap"
            );
            assert!(
                !registry.get(KEY_LEGAL_CARD_TITLE, locale).trim().is_empty(),
                "{locale} {KEY_LEGAL_CARD_TITLE} is empty; Slack and Messenger reject it"
            );
            assert!(
                registry.get(KEY_LEGAL_CARD_PROMPT, locale).chars().count() <= CTA_BODY_MAX,
                "{locale} {KEY_LEGAL_CARD_PROMPT} is past the cta_url body cap"
            );
        }
    }
}
