// ABOUTME: The turn after an athlete stops a guided walk to save a plan is released as stopped, never as wrapped up
// ABOUTME: Wording and slot choice only — the stored marker itself is pinned on a real save in pierre-server

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An athlete who stops their walk so a plan can be saved (carnet#2041) ends
//! it through `save_training_plan`, which writes the retired marker with
//! [`WalkEnd::StoppedForPlanSave`]. The next turn is released from the walk's
//! rules through the same slot as a walk that ran out of questions, and the
//! completed walk's release tells the agent the platform's wrap-up replaced
//! its reply and the athlete's last message is still owed. After a stop that
//! message was the plan request, already saved, so that release would invite a
//! second save.
//!
//! What a real save writes to the column is asserted in
//! `crates/pierre-server/tests/it/training_plan_tools_test.rs`
//! (`end_walk_on_the_athletes_next_message_retires_the_walk_and_saves`); here
//! the column is built the way `walk_end::end_walk` builds it, and the slot is
//! chosen the way prompt assembly chooses it: no walk owns the turn, and the
//! marker retired within the release window.

use dravr_tronc::dates::Timestamp;
use pierre_chat_pipeline::stages::onboarding::{just_completed_interview, release_directive};
use pierre_core::models::{GuidedFlow, OnboardingState, WalkEnd};

/// The completed walk's paragraph that says the athlete's last message is
/// still owed after the platform's wrap-up.
const WRAP_UP_REPLACED: &str =
    "The interview's wrap-up was written by the platform in place of your reply";

/// The heading the stopped walk's release opens with.
const STOPPED_HEADING: &str = "# Profile walk stopped";

/// What a calibration walk that parked `parked` stores once it ends as `end`
/// says, stamped now.
fn retired_now(parked: &[&str], end: WalkEnd) -> String {
    let now = Timestamp::now().to_rfc3339();
    parked
        .iter()
        .fold(
            OnboardingState::start(now.clone(), GuidedFlow::Calibration),
            |state, request| state.with_parked_request(request),
        )
        .completed(now)
        .with_end(end)
        .to_column()
        .unwrap()
}

/// The directive slot's arm for a turn whose conversation stores `column`,
/// chosen as prompt assembly chooses it: an active walk owns the slot, a
/// just-retired interview releases it, anything else is an ordinary turn.
fn slot_for(column: &str) -> Option<String> {
    let column = Some(column);
    if OnboardingState::from_column(column).is_some() {
        return None;
    }
    just_completed_interview(column, Timestamp::now()).then(|| release_directive(column))
}

#[test]
fn the_turn_after_a_stopped_walk_carries_the_stopped_release() {
    let slot = slot_for(&retired_now(&[], WalkEnd::StoppedForPlanSave))
        .expect("the turn after a stopped walk is released from the walk's rules");

    assert!(
        slot.contains(STOPPED_HEADING),
        "bug: the turn after a stopped walk is not told the athlete stopped it: {slot}"
    );
    assert!(
        !slot.contains(WRAP_UP_REPLACED),
        "bug: the turn after a stopped walk is told the wrap-up replaced its reply, and that \
         the plan request is still owed: {slot}"
    );
    assert!(
        slot.contains("do not call save_training_plan to save it again"),
        "bug: the stopped release does not hold the saved plan: {slot}"
    );
}

#[test]
fn the_turn_after_a_stopped_walk_still_serves_what_it_parked() {
    let request = "a look at Saturday's ride";
    let slot = slot_for(&retired_now(&[request], WalkEnd::StoppedForPlanSave))
        .expect("the turn after a stopped walk is released from the walk's rules");

    assert!(
        slot.contains(&format!("\"{request}\"")),
        "bug: stopping the walk for a plan dropped the request it parked: {slot}"
    );
    assert!(
        !slot.contains("wrap-up"),
        "bug: the stopped release points at a wrap-up the walk never wrote: {slot}"
    );
}

#[test]
fn the_turn_after_a_walk_out_of_questions_keeps_the_wrap_up_release() {
    let slot = slot_for(&retired_now(&[], WalkEnd::Completed))
        .expect("the turn after a completed walk is released from the walk's rules");

    assert!(
        slot.contains(WRAP_UP_REPLACED) && !slot.contains(STOPPED_HEADING),
        "bug: a walk that ran out of questions lost its wrap-up release: {slot}"
    );
}
