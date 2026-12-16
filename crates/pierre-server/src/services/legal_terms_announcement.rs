// ABOUTME: The one-time notice asking every account that owes the Terms, and is never refused for them, to accept them
// ABOUTME: Swept by the shared announcement sweep; an account its chat asked this week waits for a later sweep (carnet#1081)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The Terms announcement (carnet#1081, phase C).
//!
//! An account created before the Terms were required is asked to accept them
//! and never refused (`ask_only`). The app asks at each session, a chat after
//! a reply ([`PostPurpose::LegalAsk`]), but neither reaches someone who opens
//! nothing. This tells each such account once, where they read Dravr.
//!
//! No message carries an accept link: one is minted per person and lives an
//! hour, and a notice is read later than that. In the app it names the notice
//! the app already shows; in a DM it says to write, since the reply is
//! followed by the card that carries a fresh link.
//!
//! An account whose chat asked it less than a week ago is skipped, so nobody
//! is asked twice in a row. The other way round is left alone: the DM message
//! promises the card, so the card still follows. The app's words stay in the
//! app: a chat written on later the same day gets the card alone.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::legal_strings::{
    KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS, KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS_CHAT,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{PostPurpose, User};

use super::announcement::{Announcement, Message};
use super::messaging_ingress::legal_ask::ASK_EVERY;
use crate::mcp::resources::ServerContext;
use crate::services::post_delivery::PostAthlete;

/// The one message, worded apart for the app and for a DM.
static MESSAGES: [Message; 1] = [Message {
    subject: "legal_terms",
    key: KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS,
    dm_key: Some(KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS_CHAT),
    sent_count: "accounts_sent",
}];

/// The ask to accept the Terms, as the sweep announces it.
pub(crate) struct LegalTerms;

#[async_trait]
impl Announcement for LegalTerms {
    fn name(&self) -> &'static str {
        "legal_terms"
    }

    fn messages(&self) -> &'static [Message] {
        &MESSAGES
    }

    async fn owed(
        &self,
        resources: &ServerContext,
        user: &User,
        person: PostAthlete,
    ) -> AppResult<Vec<&'static Message>> {
        let repos = &resources.common.repos;
        if !repos
            .legal_acceptances
            .legal_status(user.id)
            .await?
            .ask_only
        {
            return Ok(Vec::new());
        }
        let asked = repos
            .platform_post_claims
            .platform_post_posted_at(
                person.tenant_id,
                person.user_id,
                PostPurpose::LegalAsk.as_str(),
            )
            .await?;
        if asked.is_some_and(|at| at > Timestamp::now() - ASK_EVERY) {
            return Ok(Vec::new());
        }
        Ok(MESSAGES.iter().collect())
    }
}
