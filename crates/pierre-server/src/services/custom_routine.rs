// ABOUTME: One firing of a routine its owner built with the agent: the stored instruction, run as a read-only turn
// ABOUTME: Claims the day once, posts to the owner's DM or app thread; a question always posts, a detector may stay silent

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A routine built with the agent fires (carnet#1793, ADR-036).
//!
//! The routine engine decides *when*: quiet hours, the conversation rule and
//! the daily cap all ran before [`run_custom_routine`] is called. Here the
//! routine's stored instruction is wrapped in a first-person prompt and run
//! as one turn for its owner, on the DM they last wrote from or in their app
//! thread. A scheduled routine runs inside
//! [`KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT`]; one an activity fired runs
//! inside [`KEY_PLATFORM_POST_ROUTINE_EVENT_PROMPT`], which names the workout
//! that landed (its local start, its id and its provider, never its name).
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
//! - Any other routine posts only a reply grounded in its owner's data, so a
//!   scheduled one is not run for an owner with nothing to read. One an
//!   activity fired has that activity to read.
//! - The wrapper teaches every routine one canonical sentence for "there is
//!   nothing to say" (`platform_post.routine.nothing_to_report`); a reply
//!   that is that sentence is withheld and the firing ends
//!   [`CustomRun::Silent`], so "warn me if my HRV drops" does not post "all
//!   fine" every morning.
//!
//! ## Whom it is about
//!
//! Its owner, here. A routine a human coach built about one athlete or about
//! their roster is run by [`crate::services::coach_routine`], which reads
//! those athletes under what each shares at that moment, on its schedule or
//! when an activity of an athlete's fires it. One that reached here would
//! read its owner's own data in place of an athlete's, so it reads nobody.
//!
//! ## Once a day, or once per activity
//!
//! The firing is claimed before any model call
//! ([`crate::services::routine_claim`]): a scheduled routine claims its day,
//! so a wake delivered twice runs one turn; a routine an activity fired
//! claims that activity, so a ride that lands twice runs one turn and two
//! rides in a day run two. The engine takes that claim before its gates run
//! and hands it here ([`LandedFiring`]). Only a firing nothing could be
//! attempted for releases its claim.

use dravr_tronc::dates::civil_clock::LOCAL_MINUTE;
use dravr_tronc::dates::{Timestamp, Zone};
use pierre_chat_pipeline::hooks::{ClosingCard, ReplyAdmission, StoredAs, ToolOffer};
use pierre_chat_pipeline::stages::platform_markers::defang_athlete_text;
use pierre_contremaitre::messaging_strings::{
    format_template, KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT,
    KEY_PLATFORM_POST_ROUTINE_EVENT_PROMPT,
};
use pierre_core::models::{CustomRoutine, PostPurpose, Routine, RoutineScope};
use pierre_services::live_activities::LandedSession;
use tracing::{debug, warn};

use crate::mcp::resources::ServerContext;
use crate::services::check_in_post::{has_data, RoutinePoster};
use crate::services::platform_post::{PostAccess, PostSurface};
use crate::services::post_delivery::{
    post_to_one, Destination, LandedPush, PostAthlete, PostEnd, PostIntent,
};
use crate::services::routine_claim::{ClaimRefusal, RoutineClaim};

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
    /// This day's firing, or this activity's, was already claimed: posted,
    /// withheld or running.
    AlreadyClaimed,
    /// Nothing could be attempted: no instruction in its owner's language,
    /// no thread, or no claim. The claim, if taken, was released.
    Unattempted,
    /// Nobody it is about could be read. No turn ran. One outcome for
    /// every cause: an athlete who does not share, who left, whom the gate
    /// refused or whose data is not there all end here.
    NothingReadable,
}

/// The activity that fired a routine, and the routine's claim on it.
///
/// The engine takes the claim before its gates run, so a second landing of
/// the same activity is recognised whatever the gates would say by then.
pub(crate) struct LandedFiring<'a> {
    /// The landing.
    pub session: &'a LandedSession,
    /// The routine's claim on that activity, already taken.
    pub claim: RoutineClaim<'a>,
}

/// What a routine built with the agent tells its owner when its post lands
/// in the app. The owner's own switch: such a routine can be told to land
/// without a push. Its post is about its owner, so the push shows its first
/// line under the routine's name (carnet#1948).
fn landed_push(custom: &CustomRoutine) -> LandedPush<'_> {
    if custom.push {
        LandedPush::Preview {
            title: Some(custom.title.as_str()),
        }
    } else {
        LandedPush::Silent
    }
}

/// Fire `routine` at `now` on its owner's clock `zone`: claim the firing, run
/// its instruction as a read-only turn, and mark the claim posted when the
/// reply was stored.
///
/// `landed` is the activity that fired it and the claim already taken on it,
/// for a routine an activity fires; `None` for a scheduled one, which claims
/// its day here. `closing` is the card its post ends on, when the engine
/// found one due.
pub(crate) async fn run_custom_routine<'a>(
    resources: &'a ServerContext,
    poster: RoutinePoster<'_>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
    landed: Option<LandedFiring<'a>>,
    closing: Option<&ClosingCard>,
) -> CustomRun {
    let (Some(custom), RoutineScope::Me) = (routine.custom.as_ref(), routine.scope) else {
        // A routine about someone else is fired through `coach_routine`.
        // Reaching here it would read its owner's own data in place of an
        // athlete's, so it reads nobody.
        warn!(
            routine_id = %routine.id,
            scope = routine.scope.as_str(),
            "Custom routine: only a routine about its owner, with an instruction, is run here"
        );
        if let Some(landed) = landed {
            landed.claim.release().await;
        }
        return if routine.custom.is_some() {
            CustomRun::NothingReadable
        } else {
            CustomRun::Unattempted
        };
    };
    let owner = PostAthlete {
        user_id: routine.owner_user_id,
        tenant_id: routine.tenant_id,
    };
    // A landing is itself data to read.
    let reads_nothing = landed.is_none()
        && !custom.asks
        && !has_data(resources, owner.user_id, owner.tenant_id, now).await;
    if reads_nothing {
        debug!(routine_id = %routine.id, "Custom routine skipped: no data to read yet");
        return CustomRun::NoData;
    }
    let (claim, session) = match landed {
        Some(landed) => (landed.claim, Some(landed.session)),
        None => match RoutineClaim::day(resources, routine, zone, now).await {
            Ok(claim) => (claim, None),
            Err(ClaimRefusal::AlreadyClaimed) => return CustomRun::AlreadyClaimed,
            Err(ClaimRefusal::Failed) => return CustomRun::Unattempted,
        },
    };
    let workout = session.map(|session| Workout {
        start: zone.format_with(session.start, &LOCAL_MINUTE),
        session,
    });
    let prompt = |locale: &str| custom_prompt(resources, custom, workout.as_ref(), locale);
    let destination = Destination::resolve(resources, owner, now).await;
    let intent = PostIntent {
        purpose: PostPurpose::Routine,
        access: PostAccess::SuggestOnly,
        findings: None,
        push: landed_push(custom),
        admission: if custom.asks {
            ReplyAdmission::OwnersQuestion
        } else {
            ReplyAdmission::Grounded
        },
        tools: ToolOffer::Offered,
        stored_as: StoredAs::Turn,
        closing,
    };
    let outcome = post_to_one(
        resources,
        poster.post,
        poster.resolver,
        owner,
        destination,
        &prompt,
        intent,
    )
    .await;
    settle(claim, outcome, now).await
}

/// What a firing came to once its turn ended as `outcome`: the claim is
/// marked posted when the reply was stored, released when nothing could be
/// attempted, and kept otherwise, so a turn that ran is not run again.
pub(crate) async fn settle(
    claim: RoutineClaim<'_>,
    outcome: Option<(PostSurface, PostEnd)>,
    now: Timestamp,
) -> CustomRun {
    match outcome {
        None => {
            claim.release().await;
            CustomRun::Unattempted
        }
        Some((surface, PostEnd::Stored)) => {
            claim.mark_posted(now).await;
            CustomRun::Posted(surface)
        }
        Some((surface, PostEnd::Withheld)) => CustomRun::Withheld(surface),
        Some((_, PostEnd::Silent)) => CustomRun::Silent,
    }
}

/// The workout that fired a routine, as its prompt names it.
struct Workout<'a> {
    /// Its start on its owner's clock, to the minute.
    start: String,
    /// The landing.
    session: &'a LandedSession,
}

/// The prompt `custom` runs on in `locale`: its instruction inside the
/// platform's wrapper.
///
/// The wrapper is the one that names `workout` when an activity fired the
/// routine. `None` (logged) when the catalogue carries no such wrapper in
/// that language.
///
/// The instruction is its owner's text as a model drafted it, so it is
/// defanged like anything a person typed: it cannot imitate a block the
/// platform writes. The workout is named by its start, its id and its
/// provider, never by its title, which is athlete text.
fn custom_prompt(
    resources: &ServerContext,
    custom: &CustomRoutine,
    workout: Option<&Workout<'_>>,
    locale: &str,
) -> Option<String> {
    let strings = &resources.mcp.messaging_strings_registry;
    let key = if workout.is_some() {
        KEY_PLATFORM_POST_ROUTINE_EVENT_PROMPT
    } else {
        KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT
    };
    let wrapper = strings.get(key, locale);
    if wrapper.trim().is_empty() {
        warn!(
            locale,
            key, "Custom routine: the catalogue carries no instruction wrapper; nothing posted"
        );
        return None;
    }
    let instruction = defang_athlete_text(&custom.instruction);
    Some(workout.map_or_else(
        || format_template(&wrapper, &[instruction.as_ref()]),
        |workout| {
            format_template(
                &wrapper,
                &[
                    instruction.as_ref(),
                    &workout.start,
                    &workout.session.activity_id,
                    &workout.session.provider,
                ],
            )
        },
    ))
}
