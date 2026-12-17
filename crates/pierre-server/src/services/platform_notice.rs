// ABOUTME: One message the platform words itself and says once to one person: claimed, said, then the claim kept or given back
// ABOUTME: Shared by the alpha reminders and the human coach's reply pool warning; no model turn (carnet#2026, carnet#1062)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A notice said once.
//!
//! A notice is claimed in `platform_post_claims` under
//! [`PostPurpose::Announcement`] and its own subject, in the person's home
//! tenant, then said where they read: the DM they last wrote from, or their
//! agent thread in the app. One that landed keeps its claim, so it is never
//! said again under that subject. One that could be said nowhere (no words in
//! the catalogue, no destination) gives its claim back, and the next attempt
//! says it.

use std::fmt;

use dravr_tronc::dates::Timestamp;
use pierre_core::models::PostPurpose;
use pierre_providers::ai_scope::Provenance;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::post_delivery::{
    say_to_one, Destination, PostAthlete, Said, POST_CLAIM_LEASE,
};

/// The words of a notice in a locale; `None` when the catalogue has none.
type Words<'a> = &'a (dyn Fn(&str) -> Option<String> + Sync);

/// One notice: what it is claimed under, and its words.
#[derive(Clone, Copy)]
pub(crate) struct Notice<'a> {
    /// The claim subject it is said once under. Persisted: changing one says
    /// the notice again to everybody who had it.
    pub subject: &'a str,
    /// The notice as the log lines name it.
    pub label: &'static str,
    /// Its words, by locale.
    pub words: Words<'a>,
}

impl fmt::Debug for Notice<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notice")
            .field("subject", &self.subject)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// What telling one notice came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Told {
    /// Stored, and its claim kept.
    Sent,
    /// Told before, or being told now by whoever holds its claim.
    AlreadySent,
    /// Nothing could be said, or the claim could not be taken (logged).
    Failed,
}

/// What trying to claim one notice came to.
enum Claim {
    /// Taken, under this token.
    Taken(String),
    /// Told before, or being told now.
    Held,
    /// The claim could not be taken (logged).
    Failed,
}

/// Tell `person` `notice` once: claim it, say it, then keep the claim when it
/// landed or give it back when it did not.
pub(crate) async fn tell_once(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    person: PostAthlete,
    notice: Notice<'_>,
    now: Timestamp,
) -> Told {
    let token = match take_claim(resources, person, notice, now).await {
        Claim::Taken(token) => token,
        Claim::Held => return Told::AlreadySent,
        Claim::Failed => return Told::Failed,
    };
    if say(resources, resolver, person, notice, now).await {
        keep_claim(resources, person, notice, &token, now).await;
        info!(notice = notice.label, user_id = %person.user_id, "Platform notice: said");
        Told::Sent
    } else {
        give_claim_back(resources, person, notice, &token).await;
        Told::Failed
    }
}

/// Claim `notice` for `person` under its subject.
async fn take_claim(
    resources: &ServerContext,
    person: PostAthlete,
    notice: Notice<'_>,
    now: Timestamp,
) -> Claim {
    match resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_once(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            notice.subject,
            now - POST_CLAIM_LEASE,
            now,
        )
        .await
    {
        Ok(Some(token)) => Claim::Taken(token),
        Ok(None) => Claim::Held,
        Err(e) => {
            warn!(error = %e, notice = notice.label, user_id = %person.user_id, "Platform notice: the claim could not be taken");
            Claim::Failed
        }
    }
}

/// Say `notice` to `person`; whether it landed anywhere.
async fn say(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    person: PostAthlete,
    notice: Notice<'_>,
    now: Timestamp,
) -> bool {
    let provenance = Provenance::default();
    let said = Said {
        purpose: PostPurpose::Announcement,
        provenance: &provenance,
    };
    let destination = Destination::resolve(resources, person, now).await;
    say_to_one(resources, resolver, person, destination, notice.words, said)
        .await
        .is_some()
}

/// Keep the claim of a notice that landed, so nothing repeats it.
async fn keep_claim(
    resources: &ServerContext,
    person: PostAthlete,
    notice: Notice<'_>,
    token: &str,
    now: Timestamp,
) {
    match resources
        .common
        .repos
        .platform_post_claims
        .mark_platform_post_posted(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            notice.subject,
            token,
            now,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            warn!(notice = notice.label, user_id = %person.user_id, "Platform notice: the claim no longer held its row");
        }
        Err(e) => {
            warn!(error = %e, notice = notice.label, user_id = %person.user_id, "Platform notice: marking it said failed");
        }
    }
}

/// Give back the claim of a notice that could be said nowhere, so the next
/// attempt says it.
async fn give_claim_back(
    resources: &ServerContext,
    person: PostAthlete,
    notice: Notice<'_>,
    token: &str,
) {
    if let Err(e) = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            person.tenant_id,
            person.user_id,
            PostPurpose::Announcement.as_str(),
            notice.subject,
            token,
        )
        .await
    {
        warn!(error = %e, notice = notice.label, user_id = %person.user_id, "Platform notice: giving the claim back failed");
    }
    warn!(notice = notice.label, user_id = %person.user_id, "Platform notice: nothing could be said; the claim was given back");
}
