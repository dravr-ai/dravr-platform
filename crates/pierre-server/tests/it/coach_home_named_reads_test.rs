// ABOUTME: A coach's own turn in Home, in the app or their direct messages, reads a coached athlete they name
// ABOUTME: Under the athlete's coach consents as a thread reads them, saying whose data it is, never past a revoke

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#2068, split out of carnet#2048 (Phil, 2026-12-11: "ok for 2068").
//! A coach who asks in Home "how did Alex sleep?" is answered from Alex's
//! data: Home's training and wellness reads take `athlete` on a turn the
//! coach sent, in the app and in their direct messages, which are Home. The
//! name is matched among the coach's members as Dravr's own surfaces match
//! it, then gated by id as a thread's athlete is, on every call.
//!
//! The suite drives the dispatch chokepoint with the binding a Home turn's
//! executor carries: the transport and the caller's role, on the subject's
//! own seat. The listing and a whole turn are in
//! `coach_tools_chat_surfaces_test`.

use pierre_core::transport::Transport;
use pierre_test_support::delegation::add_group_member;
use serde_json::json;

use crate::coach_athlete_reads_test::{
    fixture, mentions, ok, person, refused_reason, ATHLETE_NAME, COACH_RIDE,
};
use crate::coach_athlete_wellness_reads_test::{
    carries, naming_mira, world, ATHLETE_WELLNESS, COACH_WELLNESS,
};

/// The surfaces a coach's Home turn is served on.
const HOME: [Transport; 3] = [
    Transport::WebApp,
    Transport::MobileApp,
    Transport::Messaging,
];

/// A member of the coach's group whose name shares "Mira" with the athlete's,
/// and who does not share their training with the coach.
const QUIET_NAME: &str = "Mirabel Quiet";

/// In Home, in the app and in the coach's direct messages, a read naming the
/// athlete reads her and none of the coach, and says whose data it is: Home
/// names no athlete, as a thread does.
#[tokio::test]
async fn the_coachs_home_turn_reads_a_named_athlete_and_says_whose_it_is() {
    let f = fixture().await;
    for transport in HOME {
        let read = ok(
            f.call(
                &f.home_executor(transport).await,
                f.coach,
                "get_activities",
                json!({ "athlete": "Mira", "limit": 50 }),
            )
            .await,
            "get_activities naming the athlete in Home",
        );
        assert!(
            mentions(&read, "athlete-run-") && !mentions(&read, COACH_RIDE),
            "bug: {transport:?}: the named athlete is read, never the coach: {read}"
        );
        assert_eq!(
            read["coached_member"], ATHLETE_NAME,
            "bug: {transport:?}: the result does not say whose data it is: {read}"
        );
    }
}

/// Sharing is read on every call: once the athlete stops sharing, the next
/// read by name in Home is refused, and nothing of hers is read.
#[tokio::test]
async fn a_home_read_by_name_reads_nothing_once_the_athlete_stops_sharing() {
    let f = fixture().await;
    let home = f.home_executor(Transport::WebApp).await;
    let named = json!({ "athlete": "Mira", "limit": 50 });
    ok(
        f.call(&home, f.coach, "get_activities", named.clone())
            .await,
        "shared",
    );
    assert!(
        f.repos()
            .groups
            .update_coach_sharing_consent(&f.group.to_string(), f.athlete.id, false)
            .await
            .unwrap(),
        "test setup bug: the athlete's row takes the revoked coach sharing"
    );
    let refused = f.call(&home, f.coach, "get_activities", named).await;
    assert_eq!(
        refused_reason(&refused),
        "coach_sharing_revoked",
        "bug: a revoke is enforced from the next read by name"
    );
    assert!(
        !mentions(refused.result.as_ref().unwrap(), "athlete-run-"),
        "bug: something of the athlete's was read after she stopped sharing"
    );
}

/// A wellness read by name in Home takes the athlete's wellness grant, as in
/// the thread: refused without it, before anything is read; under it, her
/// wellness, never the coach's.
#[tokio::test]
async fn a_home_wellness_read_by_name_needs_the_athletes_wellness_grant() {
    let f = world().await;
    let home = f.home_executor(Transport::Messaging).await;
    let refused = f
        .call(&home, f.coach, "get_sleep_sessions", naming_mira(json!({})))
        .await;
    assert_eq!(
        refused_reason(&refused),
        "wellness_grant_needed",
        "bug: Home read the athlete's wellness without her grant"
    );
    assert!(
        !carries(refused.result.as_ref().unwrap(), ATHLETE_WELLNESS),
        "bug: something of the athlete's wellness was read before the refusal"
    );

    f.share_wellness(true).await;
    let read = ok(
        f.call(&home, f.coach, "get_sleep_sessions", naming_mira(json!({})))
            .await,
        "get_sleep_sessions naming the athlete in Home",
    );
    assert!(
        carries(&read, ATHLETE_WELLNESS) && !carries(&read, COACH_WELLNESS),
        "bug: Home's read by name reads the athlete's wellness and not the coach's: {read}"
    );
    assert_eq!(
        read["coached_member"], ATHLETE_NAME,
        "bug: the wellness result does not say whose data it is: {read}"
    );
}

/// The coach in Dravr sees every member of their group, so a name two members
/// share is ambiguous in Home, naming both, and a member who stopped sharing
/// is refused by name, where an outside assistant is told only that no one
/// matched (EFVP 9.4c, `coach_outside_assistant_names_test`). Neither reads
/// anyone.
#[tokio::test]
async fn home_matches_a_name_among_every_member_the_coach_sees() {
    let f = fixture().await;
    let quiet = person(&f.res, "quiet", QUIET_NAME).await;
    add_group_member(f.repos(), f.group, quiet.id, quiet.tenant)
        .await
        .unwrap();
    assert!(
        f.repos()
            .groups
            .update_coach_sharing_consent(&f.group.to_string(), quiet.id, false)
            .await
            .unwrap(),
        "test setup bug: the member's row takes the revoked coach sharing"
    );
    let home = f.home_executor(Transport::WebApp).await;

    let ambiguous = f
        .call(
            &home,
            f.coach,
            "get_activities",
            json!({ "athlete": "Mira" }),
        )
        .await;
    assert_eq!(
        refused_reason(&ambiguous),
        "ambiguous",
        "bug: a name two members share read one of them"
    );
    let message = ambiguous.error.clone().unwrap_or_default();
    assert!(
        message.contains(ATHLETE_NAME) && message.contains(QUIET_NAME),
        "the coach is shown both members the name matches: {message}"
    );

    let not_sharing = f
        .call(
            &home,
            f.coach,
            "get_activities",
            json!({ "athlete": "Mirabel" }),
        )
        .await;
    assert_eq!(
        refused_reason(&not_sharing),
        "coach_sharing_revoked",
        "the coach is told the member they named does not share with them"
    );
    for refused in [&ambiguous, &not_sharing] {
        assert!(
            !mentions(refused.result.as_ref().unwrap(), "athlete-run-"),
            "bug: a refused name read someone: {:?}",
            refused.result
        );
    }
}
