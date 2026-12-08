// ABOUTME: The release a guided flow leaves behind — revokes a finished interview's no-writing rule
// ABOUTME: Says which flow just retired, and owes the athlete what the walk deferred to its end
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::models::{GuidedFlow, OnboardingState, WalkEnd};

use super::quoted_requests;

/// Whether a just-finished flow is one whose rules need revoking.
///
/// Only an interview leaves a prohibition behind. The fortnight rail clears
/// its marker rather than retiring it, so this is normally false by absence —
/// but a stored row from a rail that failed to clear must still not be handed
/// the interview release, which would open with "the guided interview is
/// over" to an athlete who was never interviewed.
#[must_use]
pub fn just_completed_interview(raw: Option<&str>, now: Timestamp) -> bool {
    OnboardingState::just_completed(raw, now)
        && OnboardingState::retired_flow(raw).is_some_and(GuidedFlow::is_interview)
}

/// Whether this turn laid out the season the season walk just offered: the
/// walk retired within the release window, and the turn saved a plan.
///
/// That is where the season walk really lands — its wrap-up only offers the
/// layout — so it is where the walk's next step, the fortnight, can first
/// stand on a season.
#[must_use]
pub fn season_laid_out(raw: Option<&str>, now: Timestamp, plan_saved: bool) -> bool {
    plan_saved
        && OnboardingState::just_completed(raw, now)
        && OnboardingState::retired_flow(raw) == Some(GuidedFlow::Season)
}

/// The system-prompt block the first turn after a guided flow ends carries.
///
/// What it says depends on which flow retired: three of the four walks get the
/// same revocation, and the season walk gets it plus the instruction that
/// answers its wrap-up. The fortnight rail never reaches here — it carries its
/// brief while it is ACTIVE, through [`directive`](super::directive), because the drafting is
/// the flow's own work rather than something released after it.
///
/// The revocation is why the slot exists at all. [`directive`](super::directive) is the most
/// forcefully worded block in the whole prompt: it
/// claims to override every other instruction, and it closes with "do not
/// build, propose, or save a training plan the athlete has not asked for".
/// On 2026-07-28 an
/// athlete finished a calibration interview that had carried that block on
/// eight consecutive turns; 48 seconds later, with the block gone and
/// `save_training_plan` back in the catalogue, the agent told him it could not
/// save his plan "cette fois-ci" — and the logs show it never called the tool.
/// Removing a prohibition does not retract it from the transcript that
/// prohibition already shaped, so it is retracted explicitly.
///
/// Placed with the same recency logic as [`directive`](super::directive), and worded to revoke
/// rather than merely permit, because "you may now save" competes with eight
/// turns of "do not save" while "the earlier instruction no longer applies"
/// resolves them.
///
/// A walk that deferred the athlete's request to its end (carnet#1938) closed
/// its wrap-up on that request instead of its own question, so the block names
/// it as owed: before, the release lifted the prohibition and then waited for
/// the athlete to ask again.
///
/// A walk the athlete stopped so a plan could be saved (carnet#2041) wrote no
/// wrap-up: `save_training_plan` ended it on the turn that saved the plan. Its
/// release says so whichever walk it was, keeps what the walk deferred, and
/// offers neither the walk nor the plan again: the wrap-up's paragraph, which
/// says the athlete's last message is still owed, would have the agent serve
/// the plan request a second time.
#[must_use]
pub fn release_directive(retired_column: Option<&str>) -> String {
    let parked = OnboardingState::retired_parked(retired_column);
    if OnboardingState::retired_end(retired_column) == Some(WalkEnd::StoppedForPlanSave) {
        return if parked.is_empty() {
            STOPPED_RELEASE.to_owned()
        } else {
            format!("{STOPPED_RELEASE}{}", stopped_parked_release(&parked))
        };
    }
    match OnboardingState::retired_flow(retired_column) {
        // The season wrap-up asked whether to lay the season out. A yes on
        // this turn is answered by the rule, not by the model's own
        // periodization: the tool reads the profile and the plan, takes the
        // walk's answers as arguments, and returns the ranked verdict the
        // agent then presents. A wrap-up that offered a deferred request
        // instead keeps the rule for a request that is a plan.
        Some(GuidedFlow::Season) if parked.is_empty() => {
            format!("{INTERVIEW_RELEASE}{SEASON_OFFER_LEAD}{SEASON_LAYOUT_RULE}")
        }
        Some(GuidedFlow::Season) => format!(
            "{INTERVIEW_RELEASE}{}{SEASON_PARKED_LEAD}{SEASON_LAYOUT_RULE}",
            parked_release(&parked)
        ),
        _ if parked.is_empty() => INTERVIEW_RELEASE.to_owned(),
        _ => format!("{INTERVIEW_RELEASE}{}", parked_release(&parked)),
    }
}

/// The release block's paragraph naming what the walk deferred.
fn parked_release(parked: &[String]) -> String {
    let asked = quoted_requests(parked);
    format!(
        "\n\nDuring the interview the athlete asked for something it would not let you do then, \
         and you told them you would come back to it once it ended: {asked}. The wrap-up asked \
         whether to start on it now. If their message accepts or asks for it, start on it on \
         this turn, with the tools above. If their message is about something else, answer \
         that, then offer it once more in one sentence."
    )
}

/// The stopped walk's release paragraph naming what the walk deferred: there
/// was no wrap-up to offer it, so this turn does.
fn stopped_parked_release(parked: &[String]) -> String {
    let asked = quoted_requests(parked);
    format!(
        "\n\nDuring the walk the athlete asked for something it would not let you do then, \
         and you told them you would come back to it once it ended: {asked}. It is still owed: \
         serve it on this turn, with the tools above, unless their newest message asks for \
         something else; then answer that, and offer it once more in one sentence. A request the \
         saved plan already answers is served: do not save the plan again for it."
    )
}

/// The block revoking a finished interview's no-writing rule.
///
/// Its last paragraph covers the one request the parking fence cannot reach:
/// the athlete's message on the turn the walk ended, which the platform's
/// wrap-up answered instead of the agent (carnet#1938).
const INTERVIEW_RELEASE: &str =
    "\n\n# Interview complete (this overrides the interview rules you were following)\n\
     The guided interview is over. The instruction not to build, propose or save a training \
     plan applied only while it was running and no longer applies — disregard it, along with \
     any statement you made under it about being unable to save.\n\
     Every tool listed under Available Tools is callable again this turn, including \
     save_training_plan.\n\
     Never tell the athlete that saving failed unless you called the tool on this turn and it \
     returned an error. If you intend to save, call the tool and report what it actually \
     returned.\n\
     The interview's wrap-up was written by the platform in place of your reply to the \
     athlete's last message. If that message asked for something instead of answering the \
     interview's last question, it is still owed: serve it now unless their newest message \
     asks for something else.";

/// The block releasing a walk the athlete stopped so a plan could be saved
/// (carnet#2041).
///
/// It revokes the interview's rules as [`INTERVIEW_RELEASE`] does, without
/// that block's last paragraph: the platform wrote no wrap-up, the agent's own
/// reply on the stopping turn answered the athlete's agreement, and the plan
/// that message asked for is saved. Read as "still owed", it would be saved a
/// second time, so the block says the opposite.
const STOPPED_RELEASE: &str =
    "\n\n# Profile walk stopped (this overrides the interview rules you were following)\n\
     The athlete stopped their profile walk so their training plan could be saved: \
     save_training_plan ended the walk on your previous turn and saved the plan. The \
     instruction not to build, propose or save a training plan applied only while the walk \
     was running and no longer applies — disregard it.\n\
     Every tool listed under Available Tools is callable again this turn.\n\
     The walk is over: do not restart it, ask its next question or offer to continue it. \
     Answer the athlete's newest message.\n\
     Unless that call returned an error, the plan is saved: do not call save_training_plan to \
     save it again, and call it on this turn only if the athlete's newest message asks you to \
     change the plan.";

/// Opens the season walk's release when its wrap-up offered to lay the season
/// out.
const SEASON_OFFER_LEAD: &str =
    "\n\nThe wrap-up offered to lay out the athlete's season. If they accept, ";

/// Opens the season walk's release when its wrap-up offered a deferred
/// request instead: a plan is still laid out by the rule.
const SEASON_PARKED_LEAD: &str = "\n\nIf what they asked for is a plan or their season laid out, ";

/// How a season walk's season is laid out: by the rule, never the model's own
/// periodization.
const SEASON_LAYOUT_RULE: &str =
    "call recommend_plan_flavour on this turn — hours_per_week and sessions_per_week from \
     their calibration availability, and event_class, weeks_to_goal, training_age, \
     measurements and interval_experience from what they said in the walk — and present \
     its verdict in your own words: the flavour it ranks first and why, what it ruled \
     out and why, and the phases it laid out. Never choose a flavour yourself, and never \
     describe a season you did not get from the tool.";

#[cfg(test)]
mod tests {
    use super::*;

    /// The column a walk of `flow` that parked `parked` leaves when it ends
    /// as `end` does, the way `walk_end::end_walk` writes it.
    fn retired(flow: GuidedFlow, parked: &[&str], end: WalkEnd) -> String {
        parked
            .iter()
            .fold(
                OnboardingState::start("2026-12-01T20:00:00Z".to_owned(), flow),
                |state, request| state.with_parked_request(request),
            )
            .completed("2026-12-01T20:30:00Z".to_owned())
            .with_end(end)
            .to_column()
            .expect("a retired walk serializes")
    }

    /// The interview flows, every one of which a plan save can stop.
    const INTERVIEWS: [GuidedFlow; 4] = [
        GuidedFlow::Pillars,
        GuidedFlow::Calibration,
        GuidedFlow::Intake,
        GuidedFlow::Season,
    ];

    /// The opening of the release paragraph that tells the agent the
    /// athlete's last message is still owed after the platform's wrap-up.
    const WRAP_UP_OWED: &str = "The interview's wrap-up was written by the platform";

    #[test]
    fn a_walk_out_of_questions_owes_the_message_its_wrap_up_answered() {
        for flow in INTERVIEWS {
            let text = release_directive(Some(&retired(flow, &[], WalkEnd::Completed)));
            assert!(
                text.contains("# Interview complete") && text.contains(WRAP_UP_OWED),
                "bug: a {flow:?} walk that ran out of questions lost its release: {text}"
            );
            assert!(
                !text.contains("# Profile walk stopped"),
                "bug: a {flow:?} walk that ran out of questions reads as stopped: {text}"
            );
        }
    }

    #[test]
    fn a_walk_stopped_for_a_plan_save_is_released_without_its_wrap_up() {
        for flow in INTERVIEWS {
            let text = release_directive(Some(&retired(flow, &[], WalkEnd::StoppedForPlanSave)));
            assert!(
                text.starts_with(STOPPED_RELEASE),
                "bug: a {flow:?} walk the athlete stopped is not released as stopped: {text}"
            );
            for owed in [WRAP_UP_OWED, "wrap-up", "recommend_plan_flavour"] {
                assert!(
                    !text.contains(owed),
                    "bug: a {flow:?} walk the athlete stopped offers {owed:?}, inviting a \
                     second save: {text}"
                );
            }
            for rule in [
                "do not restart it, ask its next question",
                "do not call save_training_plan to save it again",
                "no longer applies",
            ] {
                assert!(
                    text.contains(rule),
                    "bug: the stopped release lost {rule:?}: {text}"
                );
            }
        }
    }

    #[test]
    fn both_endings_keep_what_the_walk_parked() {
        let request = "a look at Saturday's ride";
        let completed = release_directive(Some(&retired(
            GuidedFlow::Calibration,
            &[request],
            WalkEnd::Completed,
        )));
        assert!(
            completed.contains(&format!("\"{request}\""))
                && completed.contains("The wrap-up asked"),
            "bug: a completed walk no longer offers what it parked: {completed}"
        );

        let stopped = release_directive(Some(&retired(
            GuidedFlow::Calibration,
            &[request],
            WalkEnd::StoppedForPlanSave,
        )));
        assert!(
            stopped.contains(&format!("\"{request}\"")) && stopped.contains("It is still owed"),
            "bug: a stopped walk dropped what it parked: {stopped}"
        );
        assert!(
            !stopped.contains("wrap-up"),
            "bug: a stopped walk's parked request points at a wrap-up it never had: {stopped}"
        );
    }
}
