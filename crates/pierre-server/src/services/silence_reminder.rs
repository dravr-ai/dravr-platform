// ABOUTME: The reminder someone who asked for routines gets in their second silent week: they pause in a week unless they reply
// ABOUTME: Worded by the platform, no model turn, said once per silent spell wherever they read Dravr (carnet#2020)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The silence reminder (carnet#2020).
//!
//! A post its recipient asked for (a routine they built, a brief they set up,
//! a verdict on a commitment they made) keeps going through their second
//! silent week, then pauses until they write
//! ([`crate::services::routine_gates`]). The first such post in that week is
//! preceded by this reminder, so the pause never comes unannounced.
//!
//! It is claimed once per silent spell, under the instant the spell began
//! ([`SilentSince`]): every post that week finds the claim taken, and a new
//! spell after the recipient wrote again owes a new reminder. It is said
//! where they read Dravr, as the platform's other worded messages are
//! ([`say_to_one`]): their open DM, otherwise their thread in the app. A
//! reminder that could be said nowhere gives its claim back, so the next
//! post that week tries again.

use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_SILENCE_REMINDER,
};
use pierre_core::models::PostPurpose;
use pierre_providers::ai_scope::Provenance;
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::post_delivery::{
    say_to_one, Destination, PostAthlete, Said, POST_CLAIM_LEASE,
};
use crate::services::routine_gates::SilentSince;

/// Remind `person`, once for the silent spell `since` names, that what they
/// asked for pauses in a week unless they reply.
///
/// Best-effort: a claim that cannot be taken, a reminder that cannot be said
/// and a claim that cannot be kept are logged, and the post it precedes goes
/// out regardless.
pub(crate) async fn remind(
    resources: &ServerContext,
    resolver: &dyn AdapterResolver,
    person: PostAthlete,
    since: SilentSince,
    now: Timestamp,
) {
    let subject = spell(since);
    let Some(token) = claim(resources, person, &subject, now).await else {
        return;
    };
    let strings = &resources.mcp.messaging_strings_registry;
    let text = |locale: &str| worded(strings, locale);
    let provenance = Provenance::default();
    let said = Said {
        purpose: PostPurpose::SilenceReminder,
        provenance: &provenance,
    };
    let destination = Destination::resolve(resources, person, now).await;
    if say_to_one(resources, resolver, person, destination, &text, said)
        .await
        .is_some()
    {
        info!(user_id = %person.user_id, "Silence reminder: said");
        keep(resources, person, &subject, &token, now).await;
    } else {
        give_back(resources, person, &subject, &token).await;
    }
}

/// Take the spell's claim; `None` when it is held already (reminded this
/// spell, or being reminded now) or cannot be taken (logged).
async fn claim(
    resources: &ServerContext,
    person: PostAthlete,
    subject: &str,
    now: Timestamp,
) -> Option<String> {
    resources
        .common
        .repos
        .platform_post_claims
        .claim_platform_post_once(
            person.tenant_id,
            person.user_id,
            PostPurpose::SilenceReminder.as_str(),
            subject,
            now - POST_CLAIM_LEASE,
            now,
        )
        .await
        .inspect_err(|e| {
            warn!(error = %e, user_id = %person.user_id, "Silence reminder: the claim could not be taken");
        })
        .ok()
        .flatten()
}

/// Keep the claim on a reminder that was said, at `now`, so the spell is
/// never reminded again. A failure is logged: the lease holds the claim until
/// it expires.
async fn keep(
    resources: &ServerContext,
    person: PostAthlete,
    subject: &str,
    token: &str,
    now: Timestamp,
) {
    let marked = resources
        .common
        .repos
        .platform_post_claims
        .mark_platform_post_posted(
            person.tenant_id,
            person.user_id,
            PostPurpose::SilenceReminder.as_str(),
            subject,
            token,
            now,
        )
        .await;
    match marked {
        Ok(true) => {}
        Ok(false) => {
            warn!(user_id = %person.user_id, "Silence reminder: the claim no longer held its row");
        }
        Err(e) => {
            warn!(error = %e, user_id = %person.user_id, "Silence reminder: marking it said failed");
        }
    }
}

/// Give back the claim on a reminder that could be said nowhere, so the next
/// post of the spell tries again. A failure is logged: the lease frees it.
async fn give_back(resources: &ServerContext, person: PostAthlete, subject: &str, token: &str) {
    let released = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            person.tenant_id,
            person.user_id,
            PostPurpose::SilenceReminder.as_str(),
            subject,
            token,
        )
        .await;
    if let Err(e) = released {
        warn!(error = %e, user_id = %person.user_id, "Silence reminder: giving the claim back failed");
    }
}

/// The claim subject of the silent spell `since` names: the instant it
/// began, in milliseconds since the epoch.
fn spell(since: SilentSince) -> String {
    since.0.epoch_millis().to_string()
}

/// The reminder in `locale`, or `None` when the catalogue has no words for
/// it there.
fn worded(strings: &MessagingStringsRegistry, locale: &str) -> Option<String> {
    let text = strings.get(KEY_ROUTINES_SILENCE_REMINDER, locale);
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_silent_spell_is_its_own_claim_subject() {
        let first = SilentSince(
            Timestamp::from_epoch_millis(1_765_000_000_000).expect("an instant in range"),
        );
        let later = SilentSince(
            Timestamp::from_epoch_millis(1_765_600_000_000).expect("an instant in range"),
        );
        assert_eq!(
            spell(first),
            spell(first),
            "bug: one silent spell names two claim subjects, so it would be reminded twice"
        );
        assert_ne!(
            spell(first),
            spell(later),
            "bug: a new silent spell reuses the last one's subject, so it would never be reminded"
        );
    }
}
