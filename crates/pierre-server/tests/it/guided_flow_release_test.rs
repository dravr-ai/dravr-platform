// ABOUTME: The first turn after a guided interview must be told the interview's rules are lifted
// ABOUTME: Covers the retired-marker lifecycle (OnboardingState) and the release directive's wording
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! 2026-07-28, conversation `043fdd88`: a calibration interview ran for eight
//! turns, each one carrying the guided directive — the most forcefully worded
//! block in the prompt, closing with "do not build, propose, or save a training
//! plan on this turn". `guided interview completed` landed at 21:24:26. At
//! 21:25:14 the agent called `get_training_history` and `export_dossier`, then
//! told the athlete it could not save his plan "cette fois-ci". It never called
//! `save_training_plan`, which was in that turn's catalogue: it reported a tool
//! failure that had not happened.
//!
//! Dropping a prohibition does not retract it from the transcript it shaped, so
//! the turn after a flow ends carries a directive that retracts it explicitly.
//! These tests pin the marker lifecycle that makes that turn identifiable and
//! the wording that makes the retraction land.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::stages::onboarding::{just_completed_interview, release_directive};
use pierre_core::models::{GuidedFlow, OnboardingState, COMPLETION_RELEASE_WINDOW_MINUTES};

fn active_column(flow: GuidedFlow) -> String {
    OnboardingState::start(Timestamp::now().to_rfc3339(), flow)
        .to_column()
        .expect("serialize active state")
}

fn completed_column(flow: GuidedFlow, minutes_ago: i64) -> String {
    let at = Timestamp::now() - Elapsed::minutes(minutes_ago);
    OnboardingState::start(Timestamp::now().to_rfc3339(), flow)
        .completed(at.to_rfc3339())
        .to_column()
        .expect("serialize completed state")
}

#[test]
fn a_running_interview_is_not_a_completed_one() {
    // While the flow owns the turn the guided directive is what applies; the
    // release directive must not fire alongside it and contradict it.
    for flow in [GuidedFlow::Pillars, GuidedFlow::Calibration] {
        let column = active_column(flow);
        assert!(
            OnboardingState::from_column(Some(&column)).is_some(),
            "{flow:?}: an active flow must still resolve as active"
        );
        assert!(
            !OnboardingState::just_completed(Some(&column), Timestamp::now()),
            "{flow:?}: an active flow has not just completed"
        );
    }
}

#[test]
fn a_freshly_retired_interview_is_completed_but_no_longer_active() {
    // The incident's gap was 48 seconds. One minute stands in for it.
    let column = completed_column(GuidedFlow::Calibration, 1);
    assert!(
        OnboardingState::from_column(Some(&column)).is_none(),
        "a retired marker must not put the turn back into guided mode"
    );
    assert!(
        OnboardingState::just_completed(Some(&column), Timestamp::now()),
        "the turn right after the wrap-up must see the interview as just completed"
    );
}

#[test]
fn a_stale_marker_stops_claiming_the_interview_just_ended() {
    // Clearing the marker is best-effort, like every other write on this path.
    // The window is what stops a failed clear from telling an agent days later
    // that the interview "just" finished.
    let column = completed_column(
        GuidedFlow::Calibration,
        COMPLETION_RELEASE_WINDOW_MINUTES + 1,
    );
    assert!(
        !OnboardingState::just_completed(Some(&column), Timestamp::now()),
        "a completion older than the release window must not fire the directive"
    );
}

#[test]
fn an_absent_or_unreadable_marker_is_not_a_completion() {
    assert!(!OnboardingState::just_completed(None, Timestamp::now()));
    assert!(!OnboardingState::just_completed(
        Some("{"),
        Timestamp::now()
    ));
    // Rows written before `completed_at` existed parse fine and carry no
    // stamp; they must not be read as a completion that just happened.
    let legacy = r#"{"active":false,"started_at":"","probed":[],"flow":"calibration"}"#;
    assert!(
        !OnboardingState::just_completed(Some(legacy), Timestamp::now()),
        "an un-stamped legacy row must not fire the directive"
    );
    // ...and a row from before the field existed must still parse at all.
    let legacy_active = r#"{"active":true,"started_at":"2026-07-28T21:07:00Z"}"#;
    assert!(
        OnboardingState::from_column(Some(legacy_active)).is_some(),
        "adding completed_at must not break rows written without it"
    );
}

#[test]
fn the_release_directive_retracts_the_interviews_no_saving_rule() {
    let text = release_directive(Some(&completed_column(GuidedFlow::Calibration, 1)));

    // The guided directive is stated as an override of everything else, so the
    // release has to be stated as an override of *it*. "You may now save" would
    // simply be one more instruction competing with eight turns of "do not
    // save".
    assert!(
        text.contains("overrides the interview rules"),
        "the release must claim precedence over the block it retracts: {text}"
    );
    assert!(
        text.contains("no longer applies"),
        "the release must retract the earlier rule, not merely add permission: {text}"
    );

    // The specific prohibition being retracted, in the words the guided
    // directive used — if that wording is reworded, this pairing should be
    // re-read rather than silently drift apart.
    assert!(
        text.contains("build, propose or save a training plan"),
        "the release must name the prohibition it lifts: {text}"
    );
    assert!(
        text.contains("save_training_plan"),
        "the withheld tool must be named as callable again: {text}"
    );

    // The fabricated failure is its own defect: the agent announced a save
    // failure without ever calling the tool.
    assert!(
        text.contains("unless you called the tool on this turn"),
        "the release must forbid reporting a failure that was never attempted: {text}"
    );
}

#[test]
fn the_release_directive_does_not_instruct_the_agent_to_save() {
    // Retracting a prohibition is not the same as ordering the write. A plan
    // save is the athlete's decision, and a directive that pushed for one would
    // reintroduce the 2026-07-24 derail from the other direction — an unasked-for
    // plan, this time on the turn right after an interview.
    let text =
        release_directive(Some(&completed_column(GuidedFlow::Calibration, 1))).to_lowercase();
    for pushy in ["you must save", "save the plan now", "immediately save"] {
        assert!(
            !text.contains(pushy),
            "the release lifts a restriction; it must not prescribe the write: {pushy}"
        );
    }
}

#[test]
fn the_season_release_names_the_rule_and_forbids_the_models_own_periodization() {
    // The season wrap-up asked whether to lay the season out. The yes is
    // answered by recommend_plan_flavour — the rule over the catalogue — not
    // by whatever periodization the model would improvise, so the release
    // names the tool, what to pass it, and that the flavour is never the
    // model's to choose. Calibration's release carries none of that: its
    // follow-up offers a plan, which save_training_plan already covers.
    let season = release_directive(Some(&completed_column(GuidedFlow::Season, 1)));
    assert!(season.contains("recommend_plan_flavour"), "{season}");
    assert!(
        season.contains("Never choose a flavour yourself"),
        "{season}"
    );
    assert!(
        season.contains("hours_per_week"),
        "the tool's required inputs are named: {season}"
    );

    let calibration = release_directive(Some(&completed_column(GuidedFlow::Calibration, 1)));
    assert!(
        !calibration.contains("recommend_plan_flavour"),
        "{calibration}"
    );
    assert!(
        season.starts_with(&calibration),
        "the season release is the common release plus its own paragraph"
    );
    // A column the marker cannot be read from gets the common release: the
    // guard that appended it already established a walk just ended, and a
    // generic release beats none.
    assert_eq!(release_directive(None), calibration);
    assert_eq!(release_directive(Some("{")), calibration);
}

/// What a walk deferred, in the agent's few words (carnet#1938).
const PARKED_PLAN: &str = "a plan for next season";
const PARKED_ANALYSIS: &str = "an analysis of Sunday's ride";

/// Opens the release paragraph that names what the walk deferred.
const PARKED_LEAD: &str =
    "During the interview the athlete asked for something it would not let you do then";

/// [`completed_column`] for a walk that kept `requests` for its end.
fn completed_column_parking(flow: GuidedFlow, requests: &[&str]) -> String {
    let now = Timestamp::now();
    requests
        .iter()
        .fold(
            OnboardingState::start(now.to_rfc3339(), flow),
            |state, request| state.with_parked_request(request),
        )
        .completed((now - Elapsed::minutes(1)).to_rfc3339())
        .to_column()
        .expect("serialize completed state")
}

#[test]
fn every_release_still_owes_a_request_the_wrap_up_answered_in_its_place() {
    // The turn that ends a walk is answered by the platform's wrap-up, not by
    // the agent, so a request in that last message never reached a fence.
    // Every flow's release says it is still owed, parked requests or not.
    for flow in [
        GuidedFlow::Pillars,
        GuidedFlow::Calibration,
        GuidedFlow::Season,
        GuidedFlow::Intake,
    ] {
        let text = release_directive(Some(&completed_column(flow, 1)));
        assert!(
            text.contains(
                "The interview's wrap-up was written by the platform in place of your reply"
            ),
            "{flow:?}: {text}"
        );
        assert!(
            text.contains(
                "it is still owed: serve it now unless their newest message asks for something else"
            ),
            "{flow:?}: {text}"
        );
    }
}

#[test]
fn a_release_with_nothing_parked_names_no_deferred_request() {
    for flow in [
        GuidedFlow::Pillars,
        GuidedFlow::Calibration,
        GuidedFlow::Season,
        GuidedFlow::Intake,
    ] {
        let text = release_directive(Some(&completed_column(flow, 1)));
        assert!(
            !text.contains(PARKED_LEAD),
            "{flow:?}: a walk that deferred nothing owes nothing by name: {text}"
        );
    }
}

#[test]
fn a_release_after_a_walk_that_parked_requests_quotes_each_one() {
    // carnet#1938: the athlete asked for a plan mid-walk, was told "after the
    // interview", and the turn after the wrap-up was never told it was owed.
    for flow in [
        GuidedFlow::Pillars,
        GuidedFlow::Calibration,
        GuidedFlow::Intake,
    ] {
        let parked = release_directive(Some(&completed_column_parking(
            flow,
            &[PARKED_PLAN, PARKED_ANALYSIS],
        )));
        assert!(parked.contains(PARKED_LEAD), "{flow:?}: {parked}");
        for request in [PARKED_PLAN, PARKED_ANALYSIS] {
            assert!(
                parked.contains(&format!("\"{request}\"")),
                "{flow:?}: each deferred request is quoted: {parked}"
            );
        }
        assert!(
            parked.contains(&format!("\"{PARKED_PLAN}\"; \"{PARKED_ANALYSIS}\"")),
            "{flow:?}: oldest first, in the order the walk kept them: {parked}"
        );
        assert!(
            parked.starts_with(&release_directive(Some(&completed_column(flow, 1)))),
            "{flow:?}: the common release, then the paragraph naming what is owed"
        );
    }
}

#[test]
fn the_season_release_after_a_parked_request_keeps_the_rule_but_not_the_layout_offer() {
    // The season wrap-up that deferred a request closed on it instead of
    // offering to lay the season out, so the release must not claim that
    // offer was made. A request that is a plan is still laid out by the rule.
    let plain = release_directive(Some(&completed_column(GuidedFlow::Season, 1)));
    assert!(
        plain.contains("The wrap-up offered to lay out the athlete's season. If they accept, "),
        "{plain}"
    );
    assert!(!plain.contains(PARKED_LEAD), "{plain}");

    let parked = release_directive(Some(&completed_column_parking(
        GuidedFlow::Season,
        &[PARKED_PLAN],
    )));
    assert!(
        !parked.contains("The wrap-up offered to lay out"),
        "the wrap-up offered the deferred request instead: {parked}"
    );
    assert!(parked.contains(PARKED_LEAD), "{parked}");
    assert!(parked.contains(&format!("\"{PARKED_PLAN}\"")), "{parked}");
    assert!(
        parked.contains("If what they asked for is a plan or their season laid out, "),
        "{parked}"
    );
    assert!(parked.contains("recommend_plan_flavour"), "{parked}");
    assert!(
        parked.contains("Never choose a flavour yourself"),
        "{parked}"
    );
    assert!(
        parked.find(PARKED_LEAD) < parked.find("recommend_plan_flavour"),
        "the request is named before the rule that serves it when it is a plan: {parked}"
    );
}

#[test]
fn a_running_walks_parked_requests_are_not_yet_owed() {
    // Only a retired marker carries a release; a walk still running keeps
    // its requests for its own wrap-up.
    let running = OnboardingState::start(Timestamp::now().to_rfc3339(), GuidedFlow::Pillars)
        .with_parked_request(PARKED_PLAN)
        .to_column()
        .expect("serialize active state");
    assert!(
        OnboardingState::retired_parked(Some(&running)).is_empty(),
        "bug: a running walk's requests read as owed before its wrap-up"
    );
    assert!(
        !release_directive(Some(&running)).contains(PARKED_LEAD),
        "bug: a running walk's release names a request its wrap-up has not offered"
    );
}

#[test]
fn a_retired_fortnight_marker_never_claims_an_interview_ran() {
    // The rail clears its marker rather than retiring it, so this normally
    // cannot arise — but a clear that failed to write would leave one, and
    // the release's default arm would open with "the guided interview is
    // over" to an athlete who was never interviewed. The predicate that gates
    // the whole release slot is what stops it.
    assert!(
        !just_completed_interview(
            Some(&completed_column(GuidedFlow::Fortnight, 1)),
            Timestamp::now()
        ),
        "a fortnight has no no-writing rule to revoke, so it takes the \
         ordinary turn directive"
    );
    for interview in [
        GuidedFlow::Calibration,
        GuidedFlow::Season,
        GuidedFlow::Pillars,
        GuidedFlow::Intake,
    ] {
        assert!(
            just_completed_interview(Some(&completed_column(interview, 1)), Timestamp::now()),
            "{interview:?} still gets its revocation"
        );
    }
}

#[test]
fn a_stale_fortnight_brief_stops_claiming_the_turn() {
    // The marker is cleared the turn it fires; the window is what bounds a
    // clear that failed to write. A brief still firing an hour later would
    // hijack an unrelated turn into drafting a fortnight nobody asked for.
    assert!(!OnboardingState::just_completed(
        Some(&completed_column(GuidedFlow::Fortnight, 31)),
        Timestamp::now()
    ));
}
