// ABOUTME: One firing of a routine its owner built with the agent: the stored instruction, run as a read-only turn
// ABOUTME: Claims the day once, posts to the owner's DM or app thread; a question always posts, a detector may stay silent

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A routine built with the agent fires (carnet#1793, ADR-036).
//!
//! The routine engine decides *when*: quiet hours, mid-conversation deferral
//! and the daily cap all ran before [`run_custom_routine`] is called. Here
//! the routine's stored instruction is wrapped in a first-person prompt
//! ([`KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT`]) and run as one turn for its
//! owner, on the DM they last wrote from or in their app thread.
//!
//! ## What the turn may do
//!
//! Suggest, never act ([`PostAccess::SuggestOnly`]): the instruction was
//! drafted by a model and nobody is typing, so the turn reads its owner's
//! data and writes nothing.
//!
//! ## What is posted
//!
//! - A routine built to ask its owner a question (`asks`) posts a reply that
//!   asks one, whether or not the turn read anything
//!   ([`ReplyAdmission::OwnersQuestion`]). It runs for an owner with no data
//!   at all: "how did you sleep?" needs none.
//! - Any other routine posts only a reply grounded in its owner's data, so it
//!   is not run for an owner with nothing to read.
//! - The wrapper teaches every routine one canonical sentence for "there is
//!   nothing to say" (`platform_post.routine.nothing_to_report`); a reply
//!   that is that sentence is withheld and the firing ends
//!   [`CustomRun::Silent`], so "warn me if my HRV drops" does not post "all
//!   fine" every morning.
//!
//! ## Once a day
//!
//! The day is claimed before any model call
//! ([`crate::services::routine_day_claim`]), so a wake delivered twice runs
//! one turn. Only a firing nothing could be attempted for releases it.

use dravr_tronc::dates::{Timestamp, Zone};
use pierre_chat_pipeline::hooks::ReplyAdmission;
use pierre_chat_pipeline::stages::platform_markers::defang_athlete_text;
use pierre_contremaitre::messaging_strings::{
    format_template, KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT,
};
use pierre_core::models::{CustomRoutine, PostPurpose, Routine, RoutineScope};
use tracing::{debug, warn};

use crate::mcp::resources::ServerContext;
use crate::services::check_in_post::{has_data, RoutinePoster};
use crate::services::platform_post::{PostAccess, PostSurface};
use crate::services::post_delivery::{linked_dms, post_to_one, PostAthlete, PostEnd, PostIntent};
use crate::services::routine_day_claim::{ClaimRefusal, DayClaim};

/// What one firing of a routine built with the agent did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CustomRun {
    /// The reply was stored on that surface.
    Posted(PostSurface),
    /// The turn ran on that surface and its reply was withheld.
    Withheld(PostSurface),
    /// The turn ran and answered that there is nothing to report: nothing
    /// was posted.
    Silent,
    /// Its owner has no data for it to read, and it is not built to ask a
    /// question.
    NoData,
    /// This day's firing was already claimed: posted, withheld or running.
    AlreadyClaimed,
    /// Nothing could be attempted: no instruction in its owner's language,
    /// no thread, or no claim. The day's claim, if taken, was released.
    Unattempted,
    /// It is about someone other than its owner, or carries no instruction:
    /// nothing runs it.
    ScopeNotRun,
}

/// Fire `routine` at `now` on its owner's clock `zone`: claim the day, run
/// its instruction as a read-only turn, and mark the day posted when the
/// reply was stored.
pub(crate) async fn run_custom_routine(
    resources: &ServerContext,
    poster: RoutinePoster<'_>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
) -> CustomRun {
    let (Some(custom), RoutineScope::Me) = (routine.custom.as_ref(), routine.scope) else {
        warn!(
            routine_id = %routine.id,
            scope = routine.scope.as_str(),
            "Custom routine: only a routine about its owner, with an instruction, is run"
        );
        // LIMITATION(registre#1886): a routine about one athlete or the roster is modelled but never run; coach routines (slice 6 of the Routines build) add the reads and delete this.
        return CustomRun::ScopeNotRun;
    };
    let owner = PostAthlete {
        user_id: routine.owner_user_id,
        tenant_id: routine.tenant_id,
    };
    if !custom.asks && !has_data(resources, owner.user_id, owner.tenant_id, now).await {
        debug!(routine_id = %routine.id, "Custom routine skipped: no data to read yet");
        return CustomRun::NoData;
    }
    let day = match DayClaim::take(resources, routine, zone, now).await {
        Ok(day) => day,
        Err(ClaimRefusal::AlreadyClaimed) => return CustomRun::AlreadyClaimed,
        Err(ClaimRefusal::Failed) => return CustomRun::Unattempted,
    };
    let prompt = |locale: &str| custom_prompt(resources, custom, locale);
    let dms = linked_dms(resources, owner, now).await;
    let intent = PostIntent {
        purpose: PostPurpose::Routine,
        access: PostAccess::SuggestOnly,
        findings: None,
        push: custom.push,
        admission: if custom.asks {
            ReplyAdmission::OwnersQuestion
        } else {
            ReplyAdmission::Grounded
        },
    };
    let outcome = post_to_one(
        resources,
        poster.post,
        poster.resolver,
        owner,
        dms,
        &prompt,
        intent,
    )
    .await;
    match outcome {
        None => {
            day.release().await;
            CustomRun::Unattempted
        }
        Some((surface, PostEnd::Stored)) => {
            day.mark_posted(now).await;
            CustomRun::Posted(surface)
        }
        Some((surface, PostEnd::Withheld)) => CustomRun::Withheld(surface),
        Some((_, PostEnd::Silent)) => CustomRun::Silent,
    }
}

/// The prompt `custom` runs on in `locale`: its instruction inside the
/// platform's wrapper, or `None` (logged) when the catalogue carries no
/// wrapper in that language.
///
/// The instruction is its owner's text as a model drafted it, so it is
/// defanged like anything a person typed: it cannot imitate a block the
/// platform writes.
fn custom_prompt(
    resources: &ServerContext,
    custom: &CustomRoutine,
    locale: &str,
) -> Option<String> {
    let strings = &resources.mcp.messaging_strings_registry;
    let wrapper = strings.get(KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT, locale);
    if wrapper.trim().is_empty() {
        warn!(
            locale,
            "Custom routine: the catalogue carries no instruction wrapper; nothing posted"
        );
        return None;
    }
    let instruction = defang_athlete_text(&custom.instruction);
    Some(format_template(&wrapper, &[instruction.as_ref()]))
}
