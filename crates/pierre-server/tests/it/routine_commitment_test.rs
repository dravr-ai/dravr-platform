// ABOUTME: The commitment verdict on the routine engine: 09:00 on the athlete's clock, one a day, nothing on a day with nothing due
// ABOUTME: Pins the routine kept in step with commitments, the wait for fresh data, the gates, the day's claim and the route

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! ADR-036, carnet#1795.
//!
//! The engine decides when an athlete's commitments are counted and their
//! verdict sent; what is counted and said is the sweep's and the reporter's
//! own suites (`commitment_sweep_integration_test`,
//! `commitment_reporter_test`). These tests drive the engine over queued
//! wakes, with the real sweep, reporter and refresher behind it.
#![cfg(all(feature = "client-messaging", feature = "client-notifications"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    ActivityBuilder, PostPurpose, Routine, RoutineKind, RoutineState, Schedule, SportType,
    TenantId, Weekdays, COMMITMENT_VERDICT_HOUR,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::services::platform_post::PostSurface;
use pierre_mcp_server::services::routine_engine::{HoldReason, WakeOutcome, ATHLETE_DAILY_CAP};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_memory::commitments::{Commitment, CommitmentOutcome, CommitmentStatus};
use pierre_notifications::models::UpsertNotificationPreferenceParams;
use pierre_notifications::TenantId as CommTenantId;
use uuid::Uuid;

use crate::check_in_post_test::{at, fixture, Fixture};
use crate::messaging_fixtures::{seed_channel_link, seed_conversation, seed_session, seed_user};
use crate::recording_post::RecordingPost;
use crate::routine_engine_test::wrote;

/// An athlete living in `zone` (`None`: no zone on file, read as UTC).
async fn athlete(fx: &Fixture, zone: Option<&str>) -> (Uuid, TenantId) {
    let (user, tenant) = seed_user(&fx.resources.agent.database).await;
    if let Some(zone) = zone {
        fx.resources
            .common
            .repos
            .users
            .set_timezone(user, zone)
            .await
            .unwrap();
    }
    (user, tenant)
}

/// "`target` runs" promised by `user`, whose window closes at `window_end`,
/// made in `conversation` when given.
async fn commit(
    fx: &Fixture,
    (user, tenant): (Uuid, TenantId),
    target: u32,
    window_end: Timestamp,
    conversation: Option<&str>,
) -> Commitment {
    let made = window_end - Elapsed::days(7);
    let commitment = Commitment {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant.to_string(),
        user_id: user.to_string(),
        agent_id: Some("marathon-coach".to_owned()),
        conversation_id: conversation.map(str::to_owned),
        statement: "easy runs this week".to_owned(),
        sport: Some("run".to_owned()),
        target_sessions: target,
        window_start: made,
        window_end,
        status: CommitmentStatus::Open,
        outcome: None,
        completed_sessions: None,
        swept_at: None,
        reported_at: None,
        created_at: made,
        updated_at: made,
        transport_policy: TransportPolicy::AnyTransport,
        ai_consent_sources: Vec::new(),
    };
    assert!(
        fx.resources
            .common
            .repos
            .commitments
            .insert_commitment(&commitment)
            .await
            .unwrap(),
        "a first commitment is recorded"
    );
    commitment
}

/// `count` runs `user` recorded in the week before `window_end`. Writing
/// them stamps a sync, so the freshness rule reads the window as covered.
async fn ran(fx: &Fixture, (user, tenant): (Uuid, TenantId), count: u32, window_end: Timestamp) {
    let runs: Vec<_> = (0..count)
        .map(|day| {
            let start = window_end - Elapsed::days(i64::from(day) + 1);
            ActivityBuilder::new(
                format!("run-{}", Uuid::new_v4()),
                "Easy run",
                SportType::Run,
                start,
                3_600,
                "strava".to_owned(),
            )
            .distance_meters(10_000.0)
            .build()
        })
        .collect();
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_activities(user, &tenant, "strava", &runs)
        .await
        .unwrap();
}

/// The athlete's verdict routine, whatever its state.
async fn routine_of(fx: &Fixture, (user, tenant): (Uuid, TenantId)) -> Option<Routine> {
    fx.resources
        .common
        .repos
        .routines
        .builtin_routine(tenant, user, RoutineKind::CommitmentVerdict)
        .await
        .unwrap()
}

/// The commitment as it now stands.
async fn reread(
    fx: &Fixture,
    commitment: &Commitment,
) -> (CommitmentStatus, Option<CommitmentOutcome>) {
    const SQL: &str = "SELECT status, outcome FROM athlete_commitments WHERE id = $1";
    let (status, outcome): (String, Option<String>) = match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(inner) => sqlx::query_as(SQL)
            .bind(&commitment.id)
            .fetch_one(inner.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => sqlx::query_as(SQL)
            .bind(&commitment.id)
            .fetch_one(inner.pool())
            .await
            .unwrap(),
    };
    (
        CommitmentStatus::parse(&status).unwrap(),
        outcome.as_deref().and_then(CommitmentOutcome::parse),
    )
}

/// How many verdicts reached `user` in the app: each lands there as a
/// routine's post does, with the push that it did.
async fn pushes(fx: &Fixture, (user, tenant): (Uuid, TenantId)) -> usize {
    let (rows, _, _) = fx
        .resources
        .common
        .notification_service
        .as_ref()
        .expect("the test server wires notifications")
        .list_notifications(user, CommTenantId(tenant.as_uuid()), 20, 0, None, false)
        .await
        .unwrap();
    rows.iter()
        .filter(|row| row.notification_type == "coach_message")
        .count()
}

/// A Telegram chat the athlete made their promise in: the Pierre
/// conversation a commitment names, bound to `chat` (a group's chat) or to
/// their DM, and recorded as one or the other as the ingress records it.
async fn telegram_thread(
    fx: &Fixture,
    (user, tenant): (Uuid, TenantId),
    chat: Option<&str>,
) -> String {
    let db = &fx.resources.agent.database;
    let conversation = seed_conversation(db, &user.to_string(), tenant).await;
    let native = format!("tg-{user}");
    let session = seed_session(
        db,
        &user.to_string(),
        tenant,
        "telegram",
        &native,
        chat,
        &conversation,
    )
    .await;
    fx.resources
        .common
        .repos
        .messaging
        .record_session_chat(tenant, &session, chat.is_none())
        .await
        .unwrap();
    seed_channel_link(db, &user.to_string(), tenant, "telegram", &native).await;
    conversation
}

/// Who each message captured on the channel was addressed to.
fn sent_to(fx: &Fixture) -> Vec<String> {
    fx.channel
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|message| message.recipient_id.clone())
        .collect()
}

fn outcomes(delivered: &[(Wake, WakeOutcome)]) -> Vec<WakeOutcome> {
    delivered.iter().map(|(_, outcome)| *outcome).collect()
}

/// Making a commitment gives the athlete their verdict routine, in the same
/// write: every day at 09:00 on their own clock. The morning after the window
/// closes it counts and tells them, with no model turn, and one wake sends
/// one message.
#[tokio::test]
async fn making_a_commitment_gives_the_athlete_a_verdict_routine_at_nine_their_time() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, Some("America/Toronto")).await;
    assert!(
        routine_of(&fx, who).await.is_none(),
        "no routine before any commitment"
    );
    // The window closes Sunday 23:59 in Montreal: Monday 03:59 UTC.
    let window_end = at(0, 3, 59);
    let promise = commit(&fx, who, 3, window_end, None).await;
    ran(&fx, who, 3, window_end).await;

    let routine = routine_of(&fx, who).await.expect("its routine");
    assert_eq!(
        (routine.state, routine.schedule()),
        (
            RoutineState::Active,
            Schedule::try_new(Weekdays::EVERY_DAY, COMMITMENT_VERDICT_HOUR)
        ),
        "bug: the verdict routine is not active every day at 09:00"
    );

    // Monday 09:00 in Montreal is 13:00 UTC in October.
    let before = fx.run(at(0, 4, 0), at(0, 12, 59)).await;
    assert!(
        before.is_empty(),
        "bug: a verdict went out before 09:00 the athlete's time: {before:?}"
    );
    let delivered = fx.run_to(at(0, 13, 0)).await;
    assert_eq!(
        outcomes(&delivered),
        vec![WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the 09:00 wake did not send the verdict in the app"
    );
    assert_eq!(
        reread(&fx, &promise).await,
        (CommitmentStatus::Reported, Some(CommitmentOutcome::Met)),
        "bug: three runs of three promised were not counted as met and told"
    );
    assert_eq!(pushes(&fx, who).await, 1, "bug: one wake, one message");
    assert!(
        fx.post.asked().is_empty(),
        "bug: a verdict ran a model turn; it is written by the platform"
    );
}

/// An athlete with nothing left open or labeled has their routine rested:
/// paused, with no wake. A new commitment resumes it.
#[tokio::test]
async fn an_athlete_with_nothing_left_open_has_the_routine_paused_and_no_wake() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let window_end = at(-1, 23, 59);
    commit(&fx, who, 1, window_end, None).await;
    ran(&fx, who, 1, window_end).await;

    let delivered = fx.run(at(0, 0, 0), at(0, 9, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "{delivered:?}"
    );
    let rested = routine_of(&fx, who).await.unwrap();
    assert_eq!(
        (rested.state, rested.next_fire),
        (RoutineState::Paused, None),
        "bug: nothing is left to count or say and the routine still fires"
    );
    let week = fx.run(at(0, 12, 0), at(7, 12, 0)).await;
    assert!(
        week.is_empty(),
        "bug: a rested routine costs a wake: {week:?}"
    );
    assert_eq!(pushes(&fx, who).await, 1);

    // A new promise wakes it.
    commit(&fx, who, 1, at(8, 23, 59), None).await;
    assert_eq!(
        routine_of(&fx, who).await.unwrap().state,
        RoutineState::Active,
        "bug: a new commitment did not resume the routine"
    );
}

/// The pause is one guarded statement: a commitment still open when the last
/// verdict is told keeps the routine running, and it then sleeps until that
/// window closes. Nothing fires on a day with no commitment due.
#[tokio::test]
async fn a_routine_with_nothing_due_sleeps_until_the_window_closes() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let first_end = at(-1, 23, 59);
    let first = commit(&fx, who, 1, first_end, None).await;
    // Closes Thursday night.
    let second_end = at(3, 23, 59);
    let second = commit(&fx, who, 2, second_end, None).await;
    ran(&fx, who, 1, first_end).await;

    let monday = fx.run(at(0, 0, 0), at(0, 9, 0)).await;
    assert!(
        matches!(outcomes(&monday)[..], [WakeOutcome::Posted(_)]),
        "{monday:?}"
    );
    assert_eq!(reread(&fx, &first).await.0, CommitmentStatus::Reported);
    let routine = routine_of(&fx, who).await.unwrap();
    assert_eq!(
        (routine.state, routine.next_slot),
        (RoutineState::Active, Some(at(1, 9, 0))),
        "bug: a commitment still open did not keep the routine running"
    );

    // Tuesday: nothing is due. No gate is asked, nothing is said, and the
    // routine sleeps until the morning after the open window closes.
    wrote(&fx, who.0, who.1, at(1, 8, 55)).await;
    let tuesday = fx.run_to(at(1, 9, 0)).await;
    assert_eq!(
        outcomes(&tuesday),
        vec![WakeOutcome::Skipped],
        "bug: a morning with nothing due waited for a conversation, or spoke"
    );
    assert_eq!(
        routine_of(&fx, who).await.unwrap().next_slot,
        Some(at(4, 9, 0)),
        "bug: the routine does not sleep until the morning after the window closes"
    );
    let quiet = fx.run(at(1, 12, 0), at(4, 8, 59)).await;
    assert!(
        quiet.is_empty() && pushes(&fx, who).await == 1,
        "bug: something fired on a day with no commitment due: {quiet:?}"
    );

    // Friday morning the second one is counted: one run of the two.
    let friday = fx.run_to(at(4, 9, 0)).await;
    assert!(
        matches!(outcomes(&friday)[..], [WakeOutcome::Posted(_)]),
        "{friday:?}"
    );
    assert_eq!(
        reread(&fx, &second).await,
        (CommitmentStatus::Reported, Some(CommitmentOutcome::Partial))
    );
}

/// A commitment whose window closes before the morning the routine sleeps to
/// unschedules it, so it is not counted days late.
#[tokio::test]
async fn a_commitment_due_sooner_than_the_routine_sleeps_to_is_not_counted_late() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    commit(&fx, who, 1, at(5, 23, 59), None).await;
    let first = fx.run(at(0, 0, 0), at(0, 9, 0)).await;
    assert_eq!(outcomes(&first), vec![WakeOutcome::Skipped]);
    assert_eq!(
        routine_of(&fx, who).await.unwrap().next_slot,
        Some(at(6, 9, 0)),
        "asleep until Sunday"
    );

    // A second promise, closing Tuesday night.
    let sooner_end = at(1, 23, 59);
    let sooner = commit(&fx, who, 1, sooner_end, None).await;
    ran(&fx, who, 1, sooner_end).await;
    assert_eq!(
        routine_of(&fx, who).await.unwrap().next_slot,
        None,
        "bug: a commitment due sooner left the routine asleep past its window"
    );
    let delivered = fx.run(at(0, 12, 0), at(2, 9, 0)).await;
    assert!(
        matches!(
            outcomes(&delivered)[..],
            [
                WakeOutcome::Stale,
                WakeOutcome::Skipped,
                WakeOutcome::Posted(_)
            ] | [WakeOutcome::Skipped, WakeOutcome::Posted(_)]
        ),
        "bug: Wednesday morning did not tell the verdict due since Tuesday night: {delivered:?}"
    );
    assert_eq!(reread(&fx, &sooner).await.0, CommitmentStatus::Reported);
}

/// A miss is never said before a sync covers the window: a cold cache waits
/// half an hour three times, is held as `data_not_fresh`, and the next
/// morning reads again.
#[tokio::test]
async fn a_cold_cache_waits_half_an_hour_three_times_then_tries_tomorrow() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let promise = commit(&fx, who, 2, at(-1, 23, 59), None).await;

    let monday = fx.run(at(0, 0, 0), at(0, 12, 0)).await;
    assert_eq!(
        outcomes(&monday),
        vec![
            WakeOutcome::Deferred(at(0, 9, 30)),
            WakeOutcome::Deferred(at(0, 10, 0)),
            WakeOutcome::Deferred(at(0, 10, 30)),
            WakeOutcome::Held(HoldReason::DataNotFresh),
        ],
        "bug: a cold cache did not wait three half hours, then hold the day"
    );
    assert_eq!(
        reread(&fx, &promise).await,
        (CommitmentStatus::Open, None),
        "bug: a miss was said, or labeled, before any sync covered the window"
    );
    assert_eq!(pushes(&fx, who).await, 0);

    // A sync that found nothing: the shortfall is now believable.
    fx.resources
        .common
        .repos
        .activity_cache
        .record_activity_fetch(who.0, &who.1, "strava", Timestamp::now())
        .await
        .unwrap();
    let tuesday = fx.run_to(at(1, 9, 0)).await;
    assert!(
        matches!(outcomes(&tuesday)[..], [WakeOutcome::Posted(_)]),
        "bug: the next morning did not read again: {tuesday:?}"
    );
    assert_eq!(
        reread(&fx, &promise).await,
        (CommitmentStatus::Reported, Some(CommitmentOutcome::Missed))
    );
}

/// Quiet hours and a conversation the athlete is in hold a verdict bound for
/// a chat, as they hold any scheduled routine; it goes out once they end.
#[tokio::test]
async fn quiet_hours_hold_a_verdict_bound_for_a_chat() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let thread = telegram_thread(&fx, who, None).await;
    let window_end = at(-1, 23, 59);
    commit(&fx, who, 1, window_end, Some(&thread)).await;
    ran(&fx, who, 1, window_end).await;
    fx.resources
        .common
        .notification_service
        .as_ref()
        .expect("the test server wires notifications")
        .upsert_notification_preference(&UpsertNotificationPreferenceParams {
            user_id: who.0,
            tenant_id: CommTenantId(who.1.as_uuid()),
            category: "coach".to_owned(),
            enabled: true,
            sub_preferences: None,
            quiet_hours_start: Some("22:00".to_owned()),
            quiet_hours_end: Some("09:45".to_owned()),
            timezone: Some("UTC".to_owned()),
            max_per_day: None,
        })
        .await
        .unwrap();
    // Writing at 09:50: the 10:00 try finds them mid-conversation.
    wrote(&fx, who.0, who.1, at(0, 9, 50)).await;

    let delivered = fx.run(at(0, 0, 0), at(0, 12, 0)).await;
    assert_eq!(
        outcomes(&delivered),
        vec![
            WakeOutcome::Deferred(at(0, 9, 30)),
            WakeOutcome::Deferred(at(0, 10, 0)),
            WakeOutcome::Deferred(at(0, 10, 30)),
            WakeOutcome::Posted(PostSurface::Channel(ChannelType::Telegram)),
        ],
        "bug: quiet hours, then a conversation, did not hold the verdict until both ended"
    );
    assert_eq!(
        sent_to(&fx),
        [format!("tg-{}", who.0)],
        "bug: the verdict did not reach the DM the promise was made in, once"
    );
}

/// The athlete asked to be held to it: the daily cap never holds a verdict,
/// and the verdict counts as one of the day's unprompted posts.
#[tokio::test]
async fn a_verdict_goes_out_past_the_daily_cap_and_counts_toward_it() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let window_end = at(-1, 23, 59);
    commit(&fx, who, 1, window_end, None).await;
    ran(&fx, who, 1, window_end).await;
    let claims = &fx.resources.common.repos.platform_post_claims;
    let purpose = PostPurpose::ActivityLanded.as_str();
    for post in 0..ATHLETE_DAILY_CAP {
        let subject = format!("strava:{post}");
        let landed = at(0, 6, 0) + Elapsed::minutes(i64::from(post));
        let lease = claims
            .claim_platform_post_once(who.1, who.0, purpose, &subject, landed, landed)
            .await
            .unwrap()
            .expect("a fresh claim");
        claims
            .mark_platform_post_posted(who.1, who.0, purpose, &subject, &lease, landed)
            .await
            .unwrap();
    }

    let delivered = fx.run(at(0, 0, 0), at(0, 9, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: the daily cap held a commitment verdict: {delivered:?}"
    );
    assert_eq!(
        claims
            .platform_posts_landed_since(who.1, who.0, at(0, 0, 0))
            .await
            .unwrap(),
        ATHLETE_DAILY_CAP + 1,
        "bug: a verdict did not count as one of the day's unprompted posts"
    );
}

/// One verdict per local day: two promises that closed together reach the
/// athlete on two mornings.
#[tokio::test]
async fn two_verdicts_reach_one_athlete_on_two_mornings() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let window_end = at(-1, 23, 59);
    let runs = commit(&fx, who, 1, window_end, None).await;
    let more = commit(&fx, who, 2, window_end, None).await;
    ran(&fx, who, 1, window_end).await;

    let monday = fx.run(at(0, 0, 0), at(0, 12, 0)).await;
    assert!(
        matches!(outcomes(&monday)[..], [WakeOutcome::Posted(_)]),
        "{monday:?}"
    );
    assert_eq!(
        pushes(&fx, who).await,
        1,
        "bug: two verdicts reached the athlete the same morning"
    );
    let told = [reread(&fx, &runs).await.0, reread(&fx, &more).await.0]
        .into_iter()
        .filter(|status| *status == CommitmentStatus::Reported)
        .count();
    assert_eq!(told, 1, "one told, one waiting for tomorrow");

    let tuesday = fx.run_to(at(1, 9, 0)).await;
    assert!(
        matches!(outcomes(&tuesday)[..], [WakeOutcome::Posted(_)]),
        "{tuesday:?}"
    );
    assert_eq!(pushes(&fx, who).await, 2);
    assert_eq!(
        routine_of(&fx, who).await.unwrap().state,
        RoutineState::Paused,
        "both told: the routine rests"
    );
}

/// Cloud Tasks delivers at least once: one wake handled by two replicas at
/// once sends one message.
#[tokio::test]
async fn a_verdict_wake_delivered_twice_sends_one_message() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let thread = telegram_thread(&fx, who, None).await;
    let window_end = at(-1, 23, 59);
    commit(&fx, who, 1, window_end, Some(&thread)).await;
    ran(&fx, who, 1, window_end).await;
    fx.engine.reconcile(at(0, 0, 0)).await.unwrap();
    let wake = fx
        .wakes
        .pending()
        .into_iter()
        .find(|wake| matches!(wake, Wake::Routine { .. }))
        .expect("the verdict's wake");
    let replica = fx.replica();

    let (first, second) = tokio::join!(
        fx.engine.handle(wake, at(0, 9, 0)),
        replica.handle(wake, at(0, 9, 0))
    );
    let posted = [first.unwrap(), second.unwrap()]
        .into_iter()
        .filter(|outcome| matches!(outcome, WakeOutcome::Posted(_)))
        .count();
    assert_eq!(
        posted, 1,
        "bug: both deliveries, or neither, told the verdict"
    );
    assert_eq!(
        sent_to(&fx).len(),
        1,
        "bug: a wake delivered twice sent the verdict twice"
    );
}

/// The verdict answers where the promise was made: a group's chat, not the
/// athlete's DM.
#[tokio::test]
async fn the_verdict_answers_in_the_group_chat_the_promise_was_made_in() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let thread = telegram_thread(&fx, who, Some("-1007770001")).await;
    let window_end = at(-1, 23, 59);
    commit(&fx, who, 1, window_end, Some(&thread)).await;
    ran(&fx, who, 1, window_end).await;

    let delivered = fx.run(at(0, 0, 0), at(0, 9, 0)).await;
    assert!(
        matches!(
            outcomes(&delivered)[..],
            [WakeOutcome::Posted(PostSurface::Channel(_))]
        ),
        "{delivered:?}"
    );
    assert_eq!(
        sent_to(&fx),
        ["-1007770001"],
        "bug: the verdict did not go to the group chat the promise was made in"
    );
    assert_eq!(pushes(&fx, who).await, 0, "and not to the app as well");
}

/// Commitments made before the routine existed get it at the first
/// reconcile, and a morning already open that day still fires.
#[tokio::test]
async fn existing_commitments_get_their_routine_at_the_first_reconcile() {
    const SQL: &str = "DELETE FROM routines WHERE kind = 'commitment_verdict'";
    let fx = fixture(RecordingPost::posting(true)).await;
    let who = athlete(&fx, None).await;
    let window_end = at(-1, 23, 59);
    commit(&fx, who, 1, window_end, None).await;
    ran(&fx, who, 1, window_end).await;
    // As a database from before this routine holds it: no row.
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(SQL).execute(inner.pool()).await.unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(SQL).execute(inner.pool()).await.unwrap();
        }
    }
    assert!(routine_of(&fx, who).await.is_none());

    // The deploy lands at 10:00: the 09:00 slot is still open.
    let delivered = fx.run(at(0, 10, 0), at(0, 10, 0)).await;
    assert!(
        matches!(outcomes(&delivered)[..], [WakeOutcome::Posted(_)]),
        "bug: an existing commitment got no routine, or missed the morning still open: {delivered:?}"
    );
    assert_eq!(pushes(&fx, who).await, 1);
}
