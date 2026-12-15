// ABOUTME: Whose data a read reads when a call names a coached athlete with `athlete=`, and which calls may
// ABOUTME: Taken only where the caller alone reads the reply, then matched and gated as every coached read is

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # A coached athlete named with `athlete=`
//!
//! MCP, A2A and the chat turns served outside Dravr's own app may name a
//! coached athlete (carnet#1511, Q16), and so may the coach's own turn in
//! Dravr's app outside a thread about one athlete: Home, and their direct
//! messages, which are Home (carnet#2068). [`names_matched_for`] says which
//! calls take a name, for the dispatch chokepoint and the turn's listing
//! alike. The name is matched among the caller's members, then gated by id
//! as a thread's athlete is. Before either, the room rule: a name is taken
//! only where the caller alone reads the reply (carnet#1422).

use pierre_core::errors::AppResult;
use pierre_core::transport::Transport;
use pierre_services::coached_athlete::CoachedAthleteRefusal;

use super::{
    coached_read, match_coached_member, refusal, CoachedReadRefusal, MatchAudience, MemberMiss,
    ReadSubject, ReadSubjectRequest, SubjectSource,
};
use crate::coach_seat::TurnSeat;
use crate::implementations::call_room::{turn_room, TurnAudience};
use crate::protocol::types::UniversalResponse;

/// What [`names_matched_for`] reads of a call, or of the turn a listing is
/// built for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NamingCall {
    /// The transport the call is served over, `None` when it declared none.
    pub transport: Option<Transport>,
    /// The turn's seat.
    pub seat: TurnSeat,
    /// The call is made on a chat turn.
    pub chat_turn: bool,
    /// The caller writes its own reply: an MCP client or an A2A agent.
    pub writes_own_reply: bool,
    /// The turn runs in an admin's support session.
    pub support_session: bool,
    /// The call runs in a clean room, or the turn is one.
    pub clean_room: bool,
}

/// Whom a name sent with `athlete` on a training or wellness read is matched
/// for, or `None` where the call takes no name.
///
/// - Never in a coach's thread about one athlete: the thread names its
///   athlete, and a name for anyone else would be silently ignored
///   (carnet#1387, carnet#1511 Q16). Nor in a clean room, on any transport:
///   it reads its person and its write's target alone (carnet#2041,
///   carnet#2071).
/// - Outside Dravr's own app, an outside assistant: an MCP client or an A2A
///   agent, or a chat turn served over an API key or the A2A text turn.
/// - In the app, the coach on their own chat turn in a seat that is theirs:
///   Home, and their direct messages (carnet#2068). Not a turn the platform
///   composed, whose post would announce an athlete's consent change on the
///   platform's clock (carnet#1886); not an admin's support session, since
///   the athlete shares with their coach and no one else.
///
/// Where it is `Some`, the room rule still refuses a name in a conversation
/// the caller does not read alone.
#[must_use]
pub(crate) fn names_matched_for(call: NamingCall) -> Option<MatchAudience> {
    if call.seat == TurnSeat::AthleteThread || call.clean_room {
        return None;
    }
    match call.transport {
        Some(Transport::WebApp | Transport::MobileApp | Transport::Messaging) => {
            (call.chat_turn && call.seat == TurnSeat::Subject && !call.support_session)
                .then_some(MatchAudience::Coach)
        }
        Some(first_party) if first_party.is_first_party() => None,
        _ => (call.chat_turn || call.writes_own_reply).then_some(MatchAudience::OutsideAssistant),
    }
}

/// Whom `request`'s name is matched for: as [`names_matched_for`] decided for
/// the call, and never in a coach's thread about one athlete, which names its
/// athlete, whatever the request was built with.
pub(super) fn taken_for(request: &ReadSubjectRequest<'_>) -> Option<MatchAudience> {
    request
        .named_for
        .filter(|_| request.seat != TurnSeat::AthleteThread)
}

/// The subject a call named with `athlete=`, matched for `audience`: the one
/// coached member the name matches, once the coaching gates let the caller
/// read them.
pub(super) async fn named_subject(
    request: &ReadSubjectRequest<'_>,
    name: &str,
    audience: MatchAudience,
) -> AppResult<Result<Option<ReadSubject>, UniversalResponse>> {
    const YOURSELF: &str = "omit `athlete` to read your own data.";
    let repos = request.resources.repos();
    // An outside assistant is never told of a member who does not share with
    // the coach; the coach in Dravr's app already sees their roster.
    let (unmatched, source) = match audience {
        MatchAudience::OutsideAssistant => {
            (MemberMiss::NoSharingMatch, SubjectSource::ExternalArgument)
        }
        MatchAudience::Coach => (MemberMiss::NoMatch, SubjectSource::AppArgument),
    };
    let no_match = || unmatched.message(name, YOURSELF);
    let Some(requester_tenant) = request.requester_tenant else {
        return Ok(Err(refusal("no_match", no_match())));
    };
    if let Some(refused) = room_refusal(request).await? {
        return Ok(Err(refused));
    }
    let found = match match_coached_member(repos, request.requester, name, None, audience).await? {
        Ok(found) => found,
        Err(miss) => return Ok(Err(refusal(miss.reason(), miss.message(name, YOURSELF)))),
    };
    // Gates 2 to 4, by id. The match prefers a group where the athlete shares
    // with the coach, so a consent refusal names the most permissive row; a
    // membership that changed since the match reads as no match.
    match coached_read(
        repos,
        request.requester,
        found.user_id,
        found.group.id,
        request.class,
    )
    .await?
    {
        Ok(access) => Ok(Ok(Some(ReadSubject::new(
            request,
            requester_tenant,
            access,
            source,
        )))),
        // Sharing turned off since the match, or the athlete owes the Terms:
        // said to an outside assistant as no match, so the member is not
        // named to it.
        Err(CoachedReadRefusal::Coaching(
            CoachedAthleteRefusal::CoachSharingRevoked { .. }
            | CoachedAthleteRefusal::AthleteOwesTerms { .. },
        )) if audience == MatchAudience::OutsideAssistant => {
            Ok(Err(refusal("no_match", no_match())))
        }
        Err(refused) => Ok(Err(refused.response(request.tool_name, |_| no_match()))),
    }
}

/// The refusal for a name sent where others may read the reply, if it was:
/// the room rule `plan_scope`'s gate 1 and `coach_scope::room_refusal`
/// apply, asked of the one classifier ([`turn_room`], carnet#1422). A chat
/// turn served over an API key may run in a group's room, and its reply is
/// fanned out to everyone in it, so a name is taken only where the caller
/// alone reads the reply: no conversation (MCP, A2A), or one confirmed
/// private. In the room of a group the caller coaches the coach seat already
/// refuses a data read and points at the group tools, which pin the room.
async fn room_refusal(request: &ReadSubjectRequest<'_>) -> AppResult<Option<UniversalResponse>> {
    let room = turn_room(
        request.resources.repos(),
        TurnAudience {
            caller: request.requester,
            conversation_id: request.conversation_id,
            conversation_tenant: request.conversation_tenant,
            caller_tenant: request.requester_tenant,
            direct_message: request.direct_message,
        },
    )
    .await?;
    Ok((!room.is_private()).then(|| {
        refusal(
            "group_room",
            "An athlete is not named here — a room is read by everyone in it, and this \
             conversation is not confirmed as private to you. Call `answer_privately` when it is \
             offered, so the asker is answered privately."
                .to_owned(),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The coach's own chat turn in Home, in the app.
    const HOME: NamingCall = NamingCall {
        transport: Some(Transport::WebApp),
        seat: TurnSeat::Subject,
        chat_turn: true,
        writes_own_reply: false,
        support_session: false,
        clean_room: false,
    };

    #[test]
    fn a_name_is_matched_for_the_coach_on_their_own_turn_in_home_alone() {
        for transport in [
            Transport::WebApp,
            Transport::MobileApp,
            Transport::Messaging,
        ] {
            assert_eq!(
                names_matched_for(NamingCall {
                    transport: Some(transport),
                    ..HOME
                }),
                Some(MatchAudience::Coach),
                "{transport:?}: the coach's Home turn takes a name (carnet#2068)"
            );
        }
        let refused = [
            (
                "a thread about one athlete",
                NamingCall {
                    seat: TurnSeat::AthleteThread,
                    ..HOME
                },
            ),
            (
                "a thread whose athlete is no longer reached",
                NamingCall {
                    seat: TurnSeat::UnreachedThread,
                    ..HOME
                },
            ),
            (
                "the coach's seat in a group's room",
                NamingCall {
                    seat: TurnSeat::Coach,
                    ..HOME
                },
            ),
            (
                "a call from the app that is no chat turn",
                NamingCall {
                    chat_turn: false,
                    ..HOME
                },
            ),
            (
                "a turn the platform composed",
                NamingCall {
                    transport: Some(Transport::PlatformJob),
                    ..HOME
                },
            ),
            (
                "an admin's support session",
                NamingCall {
                    support_session: true,
                    ..HOME
                },
            ),
            (
                "a clean room",
                NamingCall {
                    clean_room: true,
                    ..HOME
                },
            ),
        ];
        for (case, call) in refused {
            assert_eq!(names_matched_for(call), None, "bug: {case} takes a name");
        }
    }

    #[test]
    fn outside_the_app_a_name_is_matched_for_an_outside_assistant() {
        let outside = |transport, chat_turn, writes_own_reply| NamingCall {
            transport,
            chat_turn,
            writes_own_reply,
            ..HOME
        };
        for (case, call) in [
            (
                "an MCP client",
                outside(Some(Transport::McpHttp), false, true),
            ),
            (
                "an API key's chat turn",
                outside(Some(Transport::ApiKey), true, false),
            ),
            (
                "a call that declared no transport",
                outside(None, true, false),
            ),
        ] {
            assert_eq!(
                names_matched_for(call),
                Some(MatchAudience::OutsideAssistant),
                "{case} names a coached athlete (carnet#1511, Q16)"
            );
        }
        for (case, call) in [
            (
                "a thread about one athlete",
                NamingCall {
                    seat: TurnSeat::AthleteThread,
                    ..outside(Some(Transport::ApiKey), true, false)
                },
            ),
            (
                "a clean room over an API key",
                NamingCall {
                    clean_room: true,
                    ..outside(Some(Transport::ApiKey), true, false)
                },
            ),
            (
                "a clean room over A2A",
                NamingCall {
                    clean_room: true,
                    ..outside(Some(Transport::A2a), true, false)
                },
            ),
            (
                "a call that neither writes its reply nor is a turn",
                outside(Some(Transport::ApiKey), false, false),
            ),
        ] {
            assert_eq!(names_matched_for(call), None, "bug: {case} takes a name");
        }
    }
}
