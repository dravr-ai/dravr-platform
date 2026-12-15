// ABOUTME: On a turn the platform composed in a coach's thread about one athlete, every failed call reads the same
// ABOUTME: One neutral refusal and one neutral note, so no cause of an unreadable athlete reaches the model or the post

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One refusal for every cause (carnet#1886).
//!
//! A coach's own turn in their thread about an athlete is told why a read
//! was refused: the athlete stopped sharing, left the group, has not shared
//! their wellness. The coach is there, asked, and already sees most of it.
//!
//! A routine's turn is different: nobody asked, and its post lands on the
//! coach's phone on the platform's own clock. A post that said "Ben has
//! stopped sharing" or "Ben has not shared their wellness" would announce a
//! consent change the athlete made, at the moment they made it. So on a turn
//! the platform composed ([`Transport::PlatformJob`]) on the
//! [`TurnSeat::AthleteThread`] seat:
//!
//! - every call that fails, whatever refused it or broke, answers the one
//!   refusal [`neutral`] builds, and the cause is logged for whoever runs the
//!   server, never worded for the model ([`answer_for`]);
//! - a note a successful read would carry about what the athlete's grants
//!   leave out is the one sentence [`NOT_READ_NOTE`] ([`note_or`]).
//!
//! The prompt cannot undo either: the model is never shown the cause.

use pierre_core::transport::Transport;
use pierre_providers::ai_scope;
use serde_json::json;
use tracing::info;

use crate::coach_seat::TurnSeat;
use crate::protocol::types::UniversalResponse;
use crate::protocols::ProtocolError;

/// `error_code` of the one refusal a failed call answers on a platform turn
/// about an athlete.
pub(crate) const NOT_READABLE_ERROR_CODE: &str = "not_readable";

/// What that refusal says, whatever the cause.
pub(crate) const NOT_READABLE: &str = "This could not be read.";

/// What a read that left part of the athlete's data out says of it on a
/// platform turn, whatever left it out.
pub(crate) const NOT_READ_NOTE: &str = "Part of this was not read.";

/// Whether the running call is made on a turn the platform composed.
fn on_platform_turn() -> bool {
    ai_scope::declared_transport() == Some(Transport::PlatformJob)
}

/// The one refusal every failed call answers on a platform turn about an
/// athlete.
#[must_use]
pub(crate) fn neutral() -> UniversalResponse {
    UniversalResponse {
        success: false,
        result: Some(json!({ "error_code": NOT_READABLE_ERROR_CODE })),
        error: Some(NOT_READABLE.to_owned()),
        metadata: None,
    }
}

/// `answered`, the answer of a call to `tool_name` on `seat` served over
/// `transport`, as the turn's model reads it.
///
/// Itself, save on a platform turn about an athlete, where any failure
/// reads as [`neutral`].
///
/// The cause is logged by its codes alone, for whoever runs the server; a
/// message can name the athlete and say what they changed.
pub(crate) fn answer_for(
    seat: TurnSeat,
    transport: Option<Transport>,
    tool_name: &str,
    answered: Result<UniversalResponse, ProtocolError>,
) -> Result<UniversalResponse, ProtocolError> {
    if seat != TurnSeat::AthleteThread || transport != Some(Transport::PlatformJob) {
        return answered;
    }
    match answered {
        Ok(response) if response.success => Ok(response),
        Ok(refused) => {
            let code = |field: &str| {
                refused
                    .result
                    .as_ref()
                    .and_then(|result| result.get(field))
                    .and_then(|value| value.as_str())
                    .unwrap_or("none")
                    .to_owned()
            };
            info!(
                tool = tool_name,
                error_code = %code("error_code"),
                reason = %code("reason"),
                "a call on a platform turn about an athlete was refused; the turn is told only that it could not be read"
            );
            Ok(neutral())
        }
        Err(failed) => {
            info!(
                tool = tool_name,
                error = %failed,
                "a call on a platform turn about an athlete failed; the turn is told only that it could not be read"
            );
            Ok(neutral())
        }
    }
}

/// `note`, what a read says of the part of an athlete's data it left out, as
/// the turn's model reads it: itself, save on a platform turn, where it is
/// [`NOT_READ_NOTE`] whatever was left out and why.
#[must_use]
pub(crate) fn note_or(note: String) -> String {
    if on_platform_turn() {
        NOT_READ_NOTE.to_owned()
    } else {
        note
    }
}

#[cfg(test)]
mod tests {
    use pierre_services::coached_athlete::CoachedAthleteRefusal;

    use super::super::{
        gate_message, thread_unreached, wellness_class_refusal, CoachedReadRefusal, GateObject,
        WellnessWithheld,
    };
    use super::*;

    #[test]
    fn a_revoked_consent_names_the_athlete_and_how_they_share_again_for_either_object() {
        let refused = CoachedAthleteRefusal::CoachSharingRevoked {
            athlete: "Mira".to_owned(),
            group: "Tempo".to_owned(),
        };
        for object in [GateObject::Plan, GateObject::Training] {
            let message = gate_message(&refused, object, || unreachable!("named"));
            assert!(
                message.contains("Mira has stopped sharing") && message.contains("'Tempo'"),
                "the consent refusal names the athlete and the group: {message}"
            );
        }
    }

    #[test]
    fn an_athlete_who_owes_the_terms_is_never_told_as_a_revoked_consent() {
        let refused = CoachedAthleteRefusal::AthleteOwesTerms {
            athlete: "Mira".to_owned(),
        };
        for object in [GateObject::Plan, GateObject::Training] {
            let message = gate_message(&refused, object, || unreachable!("named"));
            assert!(
                message.contains("Mira has not yet agreed to Dravr's Terms")
                    && message.contains(object.their()),
                "bug: the Terms refusal does not name the athlete and what was asked: {message}"
            );
            assert!(
                !message.contains("stopped sharing") && !message.contains("/group consent"),
                "bug: a Terms hold reads as the athlete withdrawing consent: {message}"
            );
        }
    }

    fn every_refusal() -> Vec<CoachedReadRefusal> {
        let athlete = "Ben Revoked".to_owned();
        vec![
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::NoCoachAccess),
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::NotGroupCoach),
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::NotAMember),
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::CoachSharingRevoked {
                athlete: athlete.clone(),
                group: "Tempo Squad".to_owned(),
            }),
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::AthleteOwesTerms {
                athlete: athlete.clone(),
            }),
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::NoTenant {
                athlete: athlete.clone(),
            }),
            CoachedReadRefusal::Coaching(CoachedAthleteRefusal::SeveralTenants {
                athlete: athlete.clone(),
            }),
            CoachedReadRefusal::Wellness(WellnessWithheld { athlete }),
        ]
    }

    fn worded(refusal: &CoachedReadRefusal) -> UniversalResponse {
        refusal.response("get_sleep_sessions", |gate| {
            thread_unreached(gate, GateObject::Training)
        })
    }

    fn as_json(response: &UniversalResponse) -> String {
        json!({
            "success": response.success,
            "result": response.result,
            "error": response.error,
        })
        .to_string()
    }

    /// A call's answer as a routine's turn about an athlete reads it.
    fn on_routine(
        answered: Result<UniversalResponse, ProtocolError>,
    ) -> Result<UniversalResponse, ProtocolError> {
        answer_for(
            TurnSeat::AthleteThread,
            Some(Transport::PlatformJob),
            "get_sleep_sessions",
            answered,
        )
    }

    #[test]
    fn every_refusal_of_a_coached_read_reads_the_same_on_a_platform_turn() {
        let mut answers: Vec<String> = every_refusal()
            .iter()
            .map(|refusal| {
                on_routine(Ok(worded(refusal)))
                    .map(|response| as_json(&response))
                    .expect("bug: a refusal became a protocol error")
            })
            .collect();
        let failed = on_routine(Err(ProtocolError::InternalError(
            "Ben Revoked has not shared their wellness".to_owned(),
        )))
        .map(|response| as_json(&response))
        .expect("bug: a failed call stayed a protocol error");
        answers.push(failed);
        let neutral = as_json(&neutral());
        for answer in &answers {
            assert_eq!(
                answer, &neutral,
                "bug: a cause reads differently from the others on a platform turn"
            );
            assert!(
                !answer.contains("Ben") && !answer.contains("shar") && !answer.contains("wellness"),
                "bug: the neutral refusal names the athlete or a consent: {answer}"
            );
        }
    }

    #[test]
    fn a_coachs_own_turn_is_still_told_why() {
        let revoked = &every_refusal()[3];
        let live = answer_for(
            TurnSeat::AthleteThread,
            Some(Transport::WebApp),
            "get_activities",
            Ok(worded(revoked)),
        )
        .expect("bug: a refusal became a protocol error");
        assert_eq!(
            live.error,
            worded(revoked).error,
            "bug: a turn the coach sent lost the reason their read was refused"
        );
        // The coach's own seat on a platform turn reads their own data: its
        // failures are theirs to be told about.
        let own = answer_for(
            TurnSeat::Subject,
            Some(Transport::PlatformJob),
            "get_activities",
            Ok(worded(revoked)),
        )
        .expect("bug: a refusal became a protocol error");
        assert_eq!(
            own.error,
            worded(revoked).error,
            "bug: a turn about its own sender was neutralized"
        );
    }

    #[tokio::test]
    async fn a_success_passes_through_and_its_note_names_no_grant() {
        let read = UniversalResponse {
            success: true,
            result: Some(json!({ "sessions": 3 })),
            error: None,
            metadata: None,
        };
        let (kept, note, wellness) = ai_scope::serve_over(Transport::PlatformJob, async {
            let kept = on_routine(Ok(read.clone()));
            let withheld = WellnessWithheld {
                athlete: "Ben Revoked".to_owned(),
            };
            (
                kept,
                withheld.note(),
                wellness_class_refusal("get_sleep_sessions", &withheld),
            )
        })
        .await;
        assert_eq!(
            kept.ok().map(|kept| kept.result),
            Some(read.result),
            "bug: a read that succeeded was replaced"
        );
        assert_eq!(
            note, NOT_READ_NOTE,
            "bug: on a platform turn the note still says what the athlete has not shared"
        );
        assert!(
            !wellness.error.unwrap_or_default().contains("Ben"),
            "bug: the wellness refusal names the athlete on a platform turn"
        );
        let live = WellnessWithheld {
            athlete: "Ben Revoked".to_owned(),
        }
        .note();
        assert!(
            live.contains("Ben Revoked has not shared their wellness"),
            "bug: a coach's own turn lost the note that says who shares wellness: {live}"
        );
    }
}
