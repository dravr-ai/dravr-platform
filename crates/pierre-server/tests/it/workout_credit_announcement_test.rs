// ABOUTME: The workout credit announcement sweep: who is told, told once however often it runs, and who may start it
// ABOUTME: Drives POST /admin/announcements/workout-credit through the admin-token middleware and reads each person's app thread

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2019: before the " · Dravr" credit on workout names is armed,
//! every athlete with an intervals.icu calendar connected and every user who
//! holds coach access is told once, with a fixed message and no model turn.
//!
//! The message's words are registered here, so a test reads which message
//! landed whatever the pinned catalogue says. Nobody in these tests has a
//! linked DM, so every message lands in the person's app thread.
#![cfg(all(feature = "client-messaging", feature = "client-admin-api"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT, KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT,
};
use pierre_core::constants::oauth::providers as oauth_providers;
use pierre_core::models::{
    ConnectionType, MessageRecord, PostPurpose, TenantId, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::announcements::admin_routes;
use pierre_routes_admin::auth::service::AdminAuthService;
use pierre_services::personal_thread::find_personal_thread;
use serde_json::Value;
use uuid::Uuid;

use crate::admin_config_device_token_test::admin_token;
use crate::common::create_test_server_resources;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::coach_roster_fixtures::{coach, person, Person};

const PATH: &str = "/admin/announcements/workout-credit";

/// The athlete's message, as these tests register it.
const ATHLETE_WORDS: &str =
    "Workouts Dravr writes to your intervals.icu calendar now end in · Dravr.";

/// The coach's message, as these tests register it.
const COACH_WORDS: &str = "Workouts Dravr writes to your athletes' calendars now end in · Dravr.";

/// A server whose catalogue carries both messages in every language.
async fn server() -> Arc<ServerContext> {
    let resources = create_test_server_resources().await.unwrap();
    for locale in SUPPORTED_LOCALES {
        for (key, words) in [
            (KEY_PLATFORM_POST_ANNOUNCEMENT_WORKOUT_CREDIT, ATHLETE_WORDS),
            (KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT, COACH_WORDS),
        ] {
            resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                words.to_owned(),
                String::new(),
            );
        }
    }
    resources
}

/// The announcement routes as the server mounts them, behind the admin-token
/// middleware.
fn router(resources: &Arc<ServerContext>) -> Router {
    let auth = AdminAuthService::new(
        Arc::clone(&resources.common.repos.admin),
        Arc::clone(&resources.common.repos.users),
        Arc::clone(&resources.auth.jwks_manager),
    );
    admin_routes(Arc::clone(resources), auth)
}

/// A super-admin admin token's `Bearer` header.
async fn super_admin(resources: &Arc<ServerContext>) -> String {
    admin_token(resources, "announcement-test", true, None).await
}

/// Run the sweep as `auth`.
async fn sweep_as(resources: &Arc<ServerContext>, auth: &str) -> AxumTestResponse {
    AxumTestRequest::post(PATH)
        .header("authorization", auth)
        .send(router(resources))
        .await
}

/// Run the sweep as a super admin and read its report.
async fn sweep(resources: &Arc<ServerContext>) -> Value {
    let auth = super_admin(resources).await;
    let response = sweep_as(resources, &auth).await;
    assert_eq!(
        response.status(),
        200,
        "the super admin's sweep must run: {}",
        response.body_text()
    );
    response.json()
}

/// A report's count under `field`.
fn count(report: &Value, field: &str) -> u64 {
    report[field]
        .as_u64()
        .unwrap_or_else(|| panic!("bug: the report carries no `{field}`: {report}"))
}

/// Connect `provider` for `who`, in their own tenant.
async fn connect(resources: &Arc<ServerContext>, who: &Person, provider: &str) {
    resources
        .common
        .repos
        .provider_connections
        .register_connection(who.id, who.tenant, provider, &ConnectionType::OAuth, None)
        .await
        .unwrap();
}

/// An athlete with an intervals.icu calendar connected.
async fn intervals_athlete(resources: &Arc<ServerContext>, name: &str) -> Person {
    let athlete = person(
        resources,
        &format!("{name}-{}@test.local", Uuid::new_v4()),
        name,
    )
    .await;
    connect(resources, &athlete, oauth_providers::INTERVALS_ICU).await;
    athlete
}

/// What Dravr wrote into `who`'s own app thread, oldest first.
async fn told(resources: &Arc<ServerContext>, who: &Person) -> Vec<MessageRecord> {
    let repos = &resources.common.repos;
    let user = who.id.to_string();
    let Some(thread) = find_personal_thread(repos, &user, who.tenant)
        .await
        .unwrap()
    else {
        return Vec::new();
    };
    repos
        .chat
        .get_recent_messages(
            &thread.id,
            &user,
            who.tenant,
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|message| message.role == "assistant")
        .collect()
}

/// The words of every message Dravr wrote to `who`.
async fn words_told(resources: &Arc<ServerContext>, who: &Person) -> Vec<String> {
    told(resources, who)
        .await
        .into_iter()
        .map(|message| message.content)
        .collect()
}

/// When an announcement last landed for `user_id` in `tenant_id`.
async fn announced_at(
    resources: &Arc<ServerContext>,
    tenant_id: TenantId,
    user_id: Uuid,
) -> Option<Timestamp> {
    resources
        .common
        .repos
        .platform_post_claims
        .platform_post_posted_at(tenant_id, user_id, PostPurpose::Announcement.as_str())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_athlete_with_intervals_is_told_once_however_often_the_sweep_runs() {
    let resources = server().await;
    let athlete = intervals_athlete(&resources, "ines").await;

    let first = sweep(&resources).await;
    assert_eq!(
        count(&first, "athletes_sent"),
        1,
        "the intervals.icu athlete is told on the first sweep: {first}"
    );
    assert_eq!(
        count(&first, "coaches_sent"),
        0,
        "nobody here coaches: {first}"
    );
    assert_eq!(count(&first, "failed"), 0, "{first}");
    assert_eq!(first["completed"], true, "{first}");
    assert_eq!(
        words_told(&resources, &athlete).await,
        [ATHLETE_WORDS],
        "bug: the athlete did not read the athlete's message exactly once"
    );
    assert!(
        announced_at(&resources, athlete.tenant, athlete.id)
            .await
            .is_some(),
        "bug: the message landed but its claim was not kept"
    );

    let second = sweep(&resources).await;
    assert_eq!(
        (
            count(&second, "athletes_sent"),
            count(&second, "already_sent")
        ),
        (0, 1),
        "bug: the second sweep told the athlete again: {second}"
    );
    assert_eq!(
        words_told(&resources, &athlete).await,
        [ATHLETE_WORDS],
        "bug: a second sweep wrote to the athlete again"
    );
}

#[tokio::test]
async fn an_athlete_without_intervals_is_told_nothing() {
    let resources = server().await;
    let rider = person(
        &resources,
        &format!("rider-{}@test.local", Uuid::new_v4()),
        "Rider",
    )
    .await;
    connect(&resources, &rider, oauth_providers::STRAVA).await;
    let unconnected = person(
        &resources,
        &format!("bare-{}@test.local", Uuid::new_v4()),
        "Bare",
    )
    .await;

    let report = sweep(&resources).await;
    assert_eq!(
        (
            count(&report, "athletes_sent"),
            count(&report, "coaches_sent"),
            count(&report, "skipped"),
        ),
        (0, 0, 2),
        "bug: an athlete without intervals.icu was told, or not counted as passed over: {report}"
    );
    for who in [&rider, &unconnected] {
        assert!(
            told(&resources, who).await.is_empty(),
            "bug: an athlete without intervals.icu read the announcement"
        );
        assert_eq!(
            announced_at(&resources, who.tenant, who.id).await,
            None,
            "bug: an athlete the announcement does not concern holds its claim"
        );
    }
}

#[tokio::test]
async fn a_coach_is_told_the_coachs_message_once() {
    let resources = server().await;
    let carla = coach(
        &resources,
        &format!("carla-{}@test.local", Uuid::new_v4()),
        "Carla",
    )
    .await;

    let first = sweep(&resources).await;
    assert_eq!(
        (
            count(&first, "coaches_sent"),
            count(&first, "athletes_sent")
        ),
        (1, 0),
        "the coach, with no intervals.icu of her own, is told the coach's message: {first}"
    );
    assert_eq!(
        words_told(&resources, &carla).await,
        [COACH_WORDS],
        "bug: the coach did not read the coach's message exactly once"
    );

    let second = sweep(&resources).await;
    assert_eq!(
        (
            count(&second, "coaches_sent"),
            count(&second, "already_sent")
        ),
        (0, 1),
        "bug: the second sweep told the coach again: {second}"
    );
    assert_eq!(
        words_told(&resources, &carla).await,
        [COACH_WORDS],
        "bug: a second sweep wrote to the coach again"
    );
}

#[tokio::test]
async fn a_coach_with_intervals_of_their_own_is_told_both_messages() {
    let resources = server().await;
    let carla = coach(
        &resources,
        &format!("carla-{}@test.local", Uuid::new_v4()),
        "Carla",
    )
    .await;
    connect(&resources, &carla, oauth_providers::INTERVALS_ICU).await;

    let report = sweep(&resources).await;
    assert_eq!(
        (
            count(&report, "athletes_sent"),
            count(&report, "coaches_sent")
        ),
        (1, 1),
        "{report}"
    );
    let mut words = words_told(&resources, &carla).await;
    words.sort();
    let mut expected = vec![ATHLETE_WORDS.to_owned(), COACH_WORDS.to_owned()];
    expected.sort();
    assert_eq!(
        words, expected,
        "a coach who rides on intervals.icu reads one message about each calendar"
    );
}

#[tokio::test]
async fn callers_without_a_super_admin_token_are_refused() {
    let resources = server().await;
    let athlete = intervals_athlete(&resources, "ines").await;

    let as_athlete = sweep_as(&resources, &athlete.auth).await;
    assert!(
        matches!(as_athlete.status(), 401 | 403),
        "bug: an athlete's session started the sweep: {} {}",
        as_athlete.status(),
        as_athlete.body_text()
    );

    let scoped = admin_token(&resources, "announcement-test-scoped", false, None).await;
    let as_admin = sweep_as(&resources, &scoped).await;
    assert_eq!(
        as_admin.status(),
        403,
        "bug: an admin token without the super-admin flag started the sweep: {}",
        as_admin.body_text()
    );
    assert!(
        as_admin.body_text().contains("super-admin"),
        "the refusal names what it takes: {}",
        as_admin.body_text()
    );

    assert!(
        told(&resources, &athlete).await.is_empty(),
        "bug: a refused caller's request wrote to an athlete"
    );
    assert_eq!(
        announced_at(&resources, athlete.tenant, athlete.id).await,
        None,
        "bug: a refused caller's request claimed a message"
    );
}

#[tokio::test]
async fn the_announcement_takes_no_slot_of_a_routines_daily_cap() {
    let resources = server().await;
    let athlete = intervals_athlete(&resources, "ines").await;
    let since = Timestamp::now() - Elapsed::hours(1);

    let report = sweep(&resources).await;
    assert_eq!(count(&report, "athletes_sent"), 1, "premise: {report}");
    let claims = &resources.common.repos.platform_post_claims;
    assert_eq!(
        claims
            .platform_posts_landed_since(athlete.tenant, athlete.id, since)
            .await
            .unwrap(),
        0,
        "bug: the announcement counts toward the routine engine's daily cap"
    );

    // A routine's post the same day is counted, so the count above is the
    // cap's own and not one that reads nothing.
    let now = Timestamp::now();
    let token = claims
        .claim_platform_post_once(
            athlete.tenant,
            athlete.id,
            PostPurpose::Routine.as_str(),
            "routine:test",
            now - Elapsed::minutes(15),
            now,
        )
        .await
        .unwrap()
        .expect("premise: the routine's claim is free");
    assert!(
        claims
            .mark_platform_post_posted(
                athlete.tenant,
                athlete.id,
                PostPurpose::Routine.as_str(),
                "routine:test",
                &token,
                now,
            )
            .await
            .unwrap(),
        "premise: the routine's post landed"
    );
    assert_eq!(
        claims
            .platform_posts_landed_since(athlete.tenant, athlete.id, since)
            .await
            .unwrap(),
        1,
        "the routine's post alone is counted"
    );
}

#[tokio::test]
async fn no_words_in_the_catalogue_refuses_the_sweep_before_anything_is_claimed() {
    let resources = server().await;
    for locale in SUPPORTED_LOCALES {
        resources.mcp.messaging_strings_registry.update(
            KEY_HUMAN_COACH_ANNOUNCEMENT_WORKOUT_CREDIT,
            locale,
            String::new(),
            String::new(),
        );
    }
    let athlete = intervals_athlete(&resources, "ines").await;

    let auth = super_admin(&resources).await;
    let response = sweep_as(&resources, &auth).await;
    assert_eq!(
        response.status(),
        503,
        "bug: a sweep ran with no words for the coach's message: {}",
        response.body_text()
    );
    assert!(
        told(&resources, &athlete).await.is_empty(),
        "bug: a refused sweep wrote to an athlete"
    );
    assert_eq!(
        announced_at(&resources, athlete.tenant, athlete.id).await,
        None,
        "bug: a refused sweep claimed a message"
    );
}

#[cfg(feature = "client-notifications")]
mod quiet_hours {
    //! A person inside their quiet hours for coach notifications is passed
    //! over with nothing claimed, and the next sweep tells them.

    use dravr_tronc::dates::Zone;
    use pierre_notifications::models::UpsertNotificationPreferenceParams;
    use pierre_notifications::TenantId as CommTenantId;

    use super::*;

    /// Set `who`'s coach quiet hours, on UTC, to `window` (`None`: none).
    async fn quiet(resources: &Arc<ServerContext>, who: &Person, window: Option<(u32, u32)>) {
        let hour = |h: u32| format!("{h:02}:00");
        resources
            .common
            .notification_service
            .as_ref()
            .expect("the test server wires notifications")
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: who.id,
                tenant_id: CommTenantId(who.tenant.as_uuid()),
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: window.map(|(start, _)| hour(start)),
                quiet_hours_end: window.map(|(_, end)| hour(end)),
                timezone: Some("UTC".to_owned()),
                max_per_day: None,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn quiet_hours_hold_the_message_for_the_next_sweep() {
        let resources = server().await;
        let athlete = intervals_athlete(&resources, "ines").await;
        // A window from an hour ago to two hours from now covers this sweep.
        let now = Zone::utc().civil_at(Timestamp::now()).time().hour();
        quiet(
            &resources,
            &athlete,
            Some(((now + 23) % 24, (now + 2) % 24)),
        )
        .await;

        let held = sweep(&resources).await;
        assert_eq!(
            (count(&held, "athletes_sent"), count(&held, "deferred")),
            (0, 1),
            "bug: a message was sent inside the athlete's quiet hours: {held}"
        );
        assert!(
            told(&resources, &athlete).await.is_empty(),
            "bug: a held message was written to the athlete"
        );
        assert_eq!(
            announced_at(&resources, athlete.tenant, athlete.id).await,
            None,
            "bug: a held message kept its claim, so no later sweep would tell it"
        );

        quiet(&resources, &athlete, None).await;
        let after = sweep(&resources).await;
        assert_eq!(
            count(&after, "athletes_sent"),
            1,
            "the next sweep after the quiet hours tells the athlete: {after}"
        );
        assert_eq!(
            words_told(&resources, &athlete).await,
            [ATHLETE_WORDS],
            "bug: the athlete did not read the message exactly once after the quiet hours"
        );
    }
}
