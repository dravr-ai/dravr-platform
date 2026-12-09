// ABOUTME: The walk directive's lines for a request made mid-walk: a plan may stop the walk once the athlete agrees
// ABOUTME: Anything else is kept for the walk's end; the turn after a plan-save ask is told what to do with the answer
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::OnboardingState;

use super::quoted_requests;
use crate::stages::parked_requests;

/// The directive lines for a request the athlete makes mid-walk: a training
/// plan may stop the walk once they agree (carnet#2041), anything else is
/// deferred to the walk's end (carnet#1938).
///
/// The interview keeps the turn (carnet#1008): it does not run an analysis
/// while it runs. Before the deferral, nothing told the agent what to do with
/// a request it could not serve, so it said "yes, let's do it", asked the next
/// question, and the request was never seen again. Now it says it will come
/// back to it and names it in a fence the platform lifts and keeps
/// ([`parked_requests`]), which is what makes that promise true: the wrap-up
/// offers it back and the release directive tells the next turn it is owed.
///
/// A plan is the one request the walk yields to, because the athlete should
/// not have to finish an interview to get the plan they asked for. The agent
/// calls `save_training_plan`; while the walk runs, the call is refused with
/// the question to put to the athlete, and only their agreement in their next
/// message lets the call stop the walk and save. That refusal stays the guard
/// against a plan nobody asked for (the 2026-07-24 derail). The turn that
/// answers the question is told what to do with the answer
/// ([`save_confirmation_line`]).
///
/// What the walk already keeps is listed, so a request repeated on a later
/// turn is reassured rather than fenced again. Each one is the agent's own
/// capped line, defanged like any text an athlete's message shaped.
pub(super) fn parking_line(state: &OnboardingState) -> String {
    let info = parked_requests::FENCE_INFO;
    let asked = save_confirmation_line(state);
    let kept = if state.parked.is_empty() {
        String::new()
    } else {
        let listed = quoted_requests(&state.parked);
        format!(" Already kept for the end: {listed}. Do not write those again.")
    };
    format!(
        "{asked}If they ask you to build, change or save a training plan, the interview can stop \
         for it once they agree: call save_training_plan with the plan, and do what its reply \
         tells you. If they asked you to do something else this interview does not do — analyse \
         a session, anything more than a brief answer — or would rather finish the interview \
         before their plan, do not start it on this turn. Tell them in one sentence that you will \
         come back to it as soon as the interview is done, then ask this turn's question. End the \
         reply with their request in a few words, in their language, alone in a fenced block:\n\
         ```{info}\n\
         a look at Saturday's ride\n\
         ```\n\
         The platform keeps it, removes the block before the athlete sees the reply, and offers \
         the request back when the interview ends. Write the block only for a request their \
         latest message makes or puts off.{kept}\n"
    )
}

/// The line for the turn after the walk refused a plan save and had the
/// agent ask whether to stop the walk for it (carnet#2041): the athlete's
/// message is their answer. Empty while no such question is outstanding.
///
/// The refusal that told the agent to ask is stamped as a refusal of the
/// conversation's state and never replays, so without this line the turn
/// answering it reads only the agent's own question, never what to do with
/// the answer.
const fn save_confirmation_line(state: &OnboardingState) -> &'static str {
    if state.save_confirmation_asked_on.is_none() {
        return "";
    }
    "The athlete was asked whether to stop this interview, their profile walk, so their \
     training plan can be saved now. If their latest message agrees, call save_training_plan \
     again with the plan they asked for and end_walk: true. Otherwise, carry on with the \
     interview.\n"
}
