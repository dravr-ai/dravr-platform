// ABOUTME: The unusual-break routine on the engine: nothing read without the grant, one message per break, written with no model
// ABOUTME: Pins the reading before the gates, the rolling quiet run, standing by under a human coach, and a declared pause keeping it quiet

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793 slice 7: the self-coached athlete's unusual-break routine.
//!
//! The routine is turned on the way its card turns it on
//! (`break_nudge::turn_on`), then the engine is driven wake by wake
//! (`routine_harness`). Training days are cached rides on the fixture's own
//! calendar; the message's words are registered here, so a test reads which
//! figures were written whatever the catalogue says.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::civil_clock::resolve_zone;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_BASELINE_NUDGE_CLOSE, KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS,
    KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS_ONE, KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE,
    KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE_NO_BREAK, KEY_PLATFORM_POST_BASELINE_NUDGE_RATE,
    KEY_PLATFORM_POST_BASELINE_NUDGE_RATE_ONE,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    CheckInAnswer, CheckInAnswerKind, CheckInDetail, CheckInPause, ConnectionType, Energy, Legs,
    MessageRecord, PainLevel, PostPurpose, Routine, RoutineKind, RoutineState, RunOutcome,
    TenantId, BREAK_BASELINE_PURPOSE, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    ConsentEventKind, NewCheckInAnswer, Withdrawal, Withdrawn, CONSENT_SOURCE_CARD,
    CONSENT_SOURCE_SETTINGS,
};
use pierre_mcp_server::services::platform_post::PostSurface;
use pierre_mcp_server::services::routine_engine::{HoldReason, WakeOutcome, ATHLETE_DAILY_CAP};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_services::break_nudge::{self, ConfirmedCard};
use pierre_services::coach_sharing::self_coached;
use pierre_services::personal_thread::find_personal_thread;
use pierre_services::user_routines::{self, ChangeOrigin, Owner, Removed, RoutineScheduler};
use uuid::Uuid;

use crate::check_in_post_test::{asked_for, at, athlete, fixture, whatsapp_dm, Fixture};
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, get, group_agent, join_at, person, ride, ride_started, router, row,
    seed_activities,
};
use crate::helpers::notify_capture::capture_notify;
use crate::recording_post::RecordingPost;
use crate::routine_engine_test::wrote;

/// The card text a grant records, as the tests confirm it.
const CARD: &str = "Routine to confirm: Unusual breaks (as shown)";

/// The message's words, registered whatever the pinned catalogue says.
const WORDS: [(&str, &str); 7] = [
    (
        KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE,
        "break={0} weeks={1} longest={2} last={3}",
    ),
    (
        KEY_PLATFORM_POST_BASELINE_NUDGE_MESSAGE_NO_BREAK,
        "break={0} weeks={1} never last={2}",
    ),
    (KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS, "{0} days"),
    (KEY_PLATFORM_POST_BASELINE_NUDGE_DAYS_ONE, "1 day"),
    (KEY_PLATFORM_POST_BASELINE_NUDGE_RATE, "rate={0}"),
    (KEY_PLATFORM_POST_BASELINE_NUDGE_RATE_ONE, "rate=1"),
    (
        KEY_PLATFORM_POST_BASELINE_NUDGE_CLOSE,
        "count, not a judgement",
    ),
];

/// The engine's fixture with the message's words in every language. Its post
/// is the recording fake: the routine must never reach it.
async fn desk() -> Fixture {
    let fx = fixture(RecordingPost::posting(true)).await;
    for locale in SUPPORTED_LOCALES {
        for (key, text) in WORDS {
            fx.resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                text.to_owned(),
                String::new(),
            );
        }
    }
    fx
}

/// A session every other day from eight weeks before the fixture's day 0
/// through `last` days before it (`last` even, negative or zero).
fn every_other_day_until(last: i64) -> Vec<i64> {
    (-56..=last).step_by(2).collect()
}

/// Training that stopped six days before day 0: on day 0 the break is five
/// whole days, against a longest earlier break of one.
fn broken_off() -> Vec<i64> {
    every_other_day_until(-6)
}

/// Cache a ride for `user_id` on each of `days` of the fixture's calendar.
async fn trained(fx: &Fixture, user_id: Uuid, tenant_id: TenantId, days: &[i64]) {
    let repos = &fx.resources.common.repos;
    repos
        .provider_connections
        .register_connection(user_id, tenant_id, "strava", &ConnectionType::OAuth, None)
        .await
        .unwrap();
    let rides: Vec<_> = days
        .iter()
        .map(|day| ride_started(&format!("ride-{user_id}-{day}"), at(*day, 10, 0), 3_600))
        .collect();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", &rides)
        .await
        .unwrap();
}

/// Turn the routine on for `user_id` at `now`, as a Turn on on its card
/// does: checked self-coached, written with its receipt, its first wake
/// queued on the engine.
async fn turned_on(fx: &Fixture, user_id: Uuid, tenant_id: TenantId, now: Timestamp) -> Routine {
    let repos = &fx.resources.common.repos;
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    let alone = self_coached(repos, user_id)
        .await
        .unwrap()
        .expect("test setup bug: the athlete shares with a human coach");
    let card = ConfirmedCard {
        hour: 9,
        surface: "web_chat",
        locale: "en",
        wording: CARD,
    };
    let scheduler: &dyn RoutineScheduler = &fx.engine;
    let routine = break_nudge::turn_on(repos, Some(scheduler), owner, &alone, &card, now)
        .await
        .unwrap()
        .expect("bug: a self-coached athlete could not turn the routine on");
    assert_eq!(
        routine.tenant_id, tenant_id,
        "test setup bug: the routine lives in another tenant than the athlete's rides"
    );
    routine
}

/// A self-coached athlete with `days` of training who turned the routine on
/// the day before day 0.
async fn consenting(fx: &Fixture, days: &[i64]) -> (Uuid, TenantId, Routine) {
    let (user_id, tenant_id) = athlete(fx, None, None).await;
    trained(fx, user_id, tenant_id, days).await;
    let routine = turned_on(fx, user_id, tenant_id, at(-1, 12, 0)).await;
    (user_id, tenant_id, routine)
}

fn outcomes(delivered: &[(Wake, WakeOutcome)]) -> Vec<WakeOutcome> {
    delivered.iter().map(|(_, outcome)| *outcome).collect()
}

/// What Dravr wrote into the athlete's own app thread, oldest first.
async fn told(fx: &Fixture, user_id: Uuid, tenant_id: TenantId) -> Vec<MessageRecord> {
    let repos = &fx.resources.common.repos;
    let user = user_id.to_string();
    let Some(thread) = find_personal_thread(repos, &user, tenant_id).await.unwrap() else {
        return Vec::new();
    };
    repos
        .chat
        .get_recent_messages(
            &thread.id,
            &user,
            tenant_id,
            50,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap()
        .into_iter()
        .filter(|message| message.role == "assistant")
        .collect()
}

/// The outcome the routine's latest run recorded.
async fn last_outcome(fx: &Fixture, routine: &Routine) -> Option<RunOutcome> {
    fx.resources
        .common
        .repos
        .routine_runs
        .last_run(routine.tenant_id, routine.id)
        .await
        .unwrap()
        .map(|run| run.outcome)
}

/// How many rows a statement counting by one text id finds. The stores
/// answer only "the latest" of these, and the tests need "how many".
async fn count(fx: &Fixture, sql: &'static str, id: &str) -> i64 {
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap(),
    }
}

/// How many runs the routine has on record.
async fn runs(fx: &Fixture, routine: &Routine) -> i64 {
    const SQL: &str = "SELECT COUNT(*) FROM routine_runs WHERE CAST(routine_id AS TEXT) = $1";
    count(fx, SQL, &routine.id.to_string()).await
}

/// How many breaks the routine holds a claim on, told or being told.
async fn break_claims(fx: &Fixture, routine: &Routine) -> i64 {
    const SQL: &str = "SELECT COUNT(*) FROM platform_post_claims \
                       WHERE purpose = 'routine' AND subject LIKE $1 || ':break:%'";
    count(fx, SQL, &routine.id.to_string()).await
}

/// The athlete's receipts, as (event, source) pairs, oldest first.
async fn receipts(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Vec<(ConsentEventKind, String)> {
    fx.resources
        .common
        .repos
        .routine_consents
        .consent_events(tenant_id, user_id, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap()
        .into_iter()
        .map(|event| (event.event, event.source))
        .collect()
}

/// Date the athlete's cached rides as synced at `synced_at`: the cache
/// stamps "now" on every write, and a stale cache has to be tested too.
///
/// Their connections are removed with it. The refresh a stale morning asks
/// for is real and detached: with a connection it would reach for a provider
/// no test serves, and flag the source as one to reconnect while the firing
/// waits. With none it has nothing to fetch, and the cached rides stay.
async fn synced(fx: &Fixture, user_id: Uuid, tenant_id: TenantId, synced_at: Timestamp) {
    const SQL: &str = "UPDATE cached_activities SET synced_at = $1 WHERE user_id = $2";
    for provider in ["strava", "whoop"] {
        fx.resources
            .common
            .repos
            .provider_connections
            .remove_connection(user_id, tenant_id, provider)
            .await
            .unwrap();
    }
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(SQL)
                .bind(synced_at.to_rfc3339())
                .bind(user_id.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(SQL)
                .bind(synced_at)
                .bind(user_id.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// The athlete answers the check-in of the fixture's `day` with `answer`.
async fn checked_in(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    day: i64,
    answer: &CheckInAnswer,
) {
    let when = at(day, 8, 0);
    fx.resources
        .common
        .repos
        .check_in_answers
        .insert_answer(&NewCheckInAnswer {
            tenant_id,
            user_id,
            date: resolve_zone(None).date_at(when),
            answer,
            at: when,
        })
        .await
        .unwrap()
        .expect("test setup bug: the day already has an answer");
}

fn pause(reason: CheckInPause) -> CheckInAnswer {
    CheckInAnswer::try_new(
        CheckInAnswerKind::Detailed,
        Some(CheckInDetail {
            legs: Legs::Normal,
            energy: Energy::Normal,
            pain: PainLevel::None,
            note: None,
            pause: Some(reason),
        }),
    )
    .unwrap()
}

/// Nothing of an athlete's breaks is read before they turn the routine on:
/// no row is made for them, a reconcile queues nothing, and a wake that
/// names a routine they do not have does nothing.
#[tokio::test]
async fn nothing_is_read_before_the_grant_exists() {
    let fx = desk().await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    trained(&fx, user_id, tenant_id, &broken_off()).await;

    let delivered = fx.run(at(0, 0, 0), at(0, 23, 0)).await;
    assert!(
        delivered.is_empty(),
        "bug: an athlete who never turned the routine on had a firing: {delivered:?}"
    );
    let forged = Wake::routine(tenant_id.as_uuid(), Uuid::new_v4(), at(0, 9, 0));
    assert_eq!(
        fx.engine.handle(forged, at(0, 9, 0)).await.unwrap(),
        WakeOutcome::Stale,
        "bug: a wake naming a routine nobody has did something"
    );

    let repos = &fx.resources.common.repos;
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    assert_eq!(
        break_nudge::nudge_of(repos, owner).await.unwrap(),
        None,
        "bug: the routine was created with no card confirmed"
    );
    assert!(
        receipts(&fx, user_id, tenant_id).await.is_empty(),
        "bug: a grant is on record that nobody gave"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty() && asked_for(&fx, user_id).is_empty(),
        "bug: an athlete who never consented was told about their break"
    );
    let landed = repos
        .platform_post_claims
        .platform_posts_landed_since(tenant_id, user_id, at(-1, 0, 0))
        .await
        .unwrap();
    assert_eq!(
        landed, 0,
        "bug: a post was claimed for an athlete with no routine"
    );
}

/// The message is the server's own: no turn is asked of any model, the row
/// names no model, and it carries cageux's counts and the last training day.
#[tokio::test]
async fn the_message_is_written_without_a_model() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;

    let delivered = fx.run_to(at(0, 10, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: an unusual break was not told once in the athlete's app thread"
    );
    assert!(
        asked_for(&fx, user_id).is_empty(),
        "bug: the unusual-break message was asked of a model"
    );
    let messages = told(&fx, user_id, tenant_id).await;
    assert_eq!(
        messages.len(),
        1,
        "bug: one finding wrote other than one message"
    );
    let message = &messages[0];
    assert_eq!(
        message.model, None,
        "bug: a message the platform wrote is attributed to a model"
    );
    // Five whole days without a session, against a longest earlier break of
    // one; a session every other day rounds to four days a week.
    // The last training day is written as the platform writes every civil
    // day, its weekday in the athlete's language after it.
    assert!(
        message
            .content
            .starts_with("break=5 days weeks=8 longest=1 day last=2026-10-06 ")
            && message
                .content
                .ends_with("\nrate=4\ncount, not a judgement")
            && message.content.lines().count() == 3,
        "bug: the message does not carry the reading's counts and last training day: {}",
        message.content
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Posted),
        "bug: a message that landed did not record a posted run"
    );
    assert_eq!(
        break_claims(&fx, &routine).await,
        1,
        "bug: the break told holds other than one claim"
    );
}

/// carnet#1948: a message the platform wrote about the athlete alone pushes
/// as itself, its first line under Dravr's name, and the push goes no
/// further than the stored message may.
#[cfg(feature = "client-notifications")]
#[tokio::test]
async fn the_push_reads_as_the_message_the_platform_wrote() {
    use pierre_notifications::events::notification_policy;
    use pierre_notifications::TenantId as NoticeTenantId;

    let fx = desk().await;
    let (user_id, tenant_id, _) = consenting(&fx, &broken_off()).await;

    let delivered = fx.run_to(at(0, 10, 0)).await;
    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "premise: the break is told in the athlete's app thread"
    );
    let messages = told(&fx, user_id, tenant_id).await;
    assert_eq!(messages.len(), 1, "premise: one message: {messages:?}");
    let (rows, _, _) = fx
        .resources
        .common
        .notification_service
        .as_ref()
        .expect("bug: the test server booted without its notification service")
        .list_notifications(
            user_id,
            NoticeTenantId(tenant_id.as_uuid()),
            10,
            0,
            None,
            false,
        )
        .await
        .unwrap();
    let pushed: Vec<_> = rows
        .iter()
        .filter(|row| row.notification_type == "coach_message")
        .collect();
    assert_eq!(pushed.len(), 1, "bug: the message did not push once");
    // The message is three short lines of plain text: one line, it fits.
    let line: String = messages[0]
        .content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        (pushed[0].title.as_str(), pushed[0].body.as_str()),
        ("Dravr", line.as_str()),
        "bug: the push does not read as the message under Dravr's name"
    );
    assert_eq!(
        notification_policy(pushed[0].transport_policy),
        messages[0].transport_policy,
        "bug: the push travels further than the message it quotes"
    );
}

/// One message per break. The same break is never told twice, and a new
/// one is told only once a session ended the first and the new break is
/// itself longer than any before it.
#[tokio::test]
async fn an_unusual_break_is_told_once_and_again_only_after_a_session_ends_it() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;

    let first = fx.run_to(at(1, 10, 0)).await;
    assert_eq!(
        outcomes(&first),
        [WakeOutcome::Posted(PostSurface::InApp), WakeOutcome::Empty],
        "bug: the break told on Monday was told again on Tuesday, or not told at all"
    );

    // A ride on day 1 ends the break. The one before it lasted six days, so
    // the next is unusual only from its seventh: day 9.
    trained(&fx, user_id, tenant_id, &[1]).await;
    let later = fx.run_to(at(9, 10, 0)).await;
    let mut expected = vec![WakeOutcome::Empty; 7];
    expected.push(WakeOutcome::Posted(PostSurface::InApp));
    assert_eq!(
        outcomes(&later),
        expected,
        "bug: a new break was told before it passed the longest one, or not told once it did"
    );
    assert_eq!(
        told(&fx, user_id, tenant_id).await.len(),
        2,
        "bug: two breaks wrote other than two messages"
    );
    assert_eq!(
        break_claims(&fx, &routine).await,
        2,
        "bug: each break told does not hold its own claim"
    );
}

/// A usual morning says nothing and leaves one quiet run, however many
/// mornings pass: one rolling row, not one a day.
#[tokio::test]
async fn a_usual_break_runs_and_reports_nothing() {
    let fx = desk().await;
    // Rode the day before day 0: over three mornings the break grows to two
    // days, under the shortest break that can be unusual.
    let (user_id, tenant_id, routine) = consenting(&fx, &every_other_day_until(-2)).await;
    trained(&fx, user_id, tenant_id, &[-1]).await;

    let delivered = fx.run_to(at(2, 10, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Empty, WakeOutcome::Empty, WakeOutcome::Empty],
        "bug: three usual mornings did other than run and report nothing"
    );
    assert_eq!(
        (runs(&fx, &routine).await, last_outcome(&fx, &routine).await),
        (1, Some(RunOutcome::Empty)),
        "bug: quiet mornings left other than one rolling quiet run"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: a usual break wrote a message"
    );
    assert_eq!(
        break_claims(&fx, &routine).await,
        0,
        "bug: a usual morning claimed a break"
    );
}

/// With under four weeks of training there is no pattern to compare with:
/// the morning is skipped and nothing is said, however long the break.
#[tokio::test]
async fn under_four_weeks_of_history_nothing_is_said() {
    let fx = desk().await;
    let recent: Vec<i64> = (-20..=-8).step_by(2).collect();
    let (user_id, tenant_id, routine) = consenting(&fx, &recent).await;

    let delivered = fx.run_to(at(0, 10, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Skipped],
        "bug: under four weeks of history gave a reading"
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Skipped),
        "bug: a morning with nothing to work from is not recorded as skipped"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: an athlete with too little history was told about a break"
    );
}

/// The reading comes before the gates: a morning with nothing to say is
/// never deferred by a conversation, nor recorded as held.
#[tokio::test]
async fn a_usual_morning_is_never_deferred_by_a_conversation() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &every_other_day_until(-2)).await;
    wrote(&fx, user_id, tenant_id, at(0, 8, 50)).await;

    let delivered = fx.run_to(at(0, 12, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Empty],
        "bug: a morning with nothing to say waited for a conversation to end"
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Empty),
        "bug: a usual morning during a conversation was recorded as held"
    );
    let next: Vec<_> = fx
        .wakes
        .pending()
        .into_iter()
        .filter_map(Wake::fire_at)
        .collect();
    assert_eq!(
        next,
        [at(1, 9, 0)],
        "bug: a half-hour wake was queued for a morning with nothing to say"
    );
}

/// A finding waits for a quiet moment like any scheduled routine, and gives
/// its break's claim back while it waits: the retry tells the break.
#[tokio::test]
async fn a_finding_waits_for_a_quiet_moment_and_releases_its_claim() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    wrote(&fx, user_id, tenant_id, at(0, 8, 50)).await;

    let waited = fx.run_to(at(0, 9, 0)).await;
    assert_eq!(
        outcomes(&waited),
        [WakeOutcome::Deferred(at(0, 9, 30))],
        "bug: a finding interrupted a conversation, or was dropped at its first try"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: a deferred finding wrote its message"
    );
    assert_eq!(
        break_claims(&fx, &routine).await,
        0,
        "bug: a deferred finding kept its break's claim, so the retry could not tell it"
    );

    let retried = fx.run_to(at(0, 10, 0)).await;
    assert_eq!(
        outcomes(&retried),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the retry, forty minutes after the athlete last wrote, did not tell the break"
    );
}

/// A finding counts toward the day's cap of unprompted posts and is held by
/// it; the break is still unusual the next morning, and is told then.
#[tokio::test]
async fn a_finding_past_the_daily_cap_is_held_and_goes_the_next_morning() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    let claims = &fx.resources.common.repos.platform_post_claims;
    for n in 0..ATHLETE_DAILY_CAP {
        let subject = format!("strava:{n}");
        let landed = at(0, 6, 0) + Elapsed::minutes(i64::from(n));
        let purpose = PostPurpose::ActivityLanded.as_str();
        let lease = claims
            .claim_platform_post_once(tenant_id, user_id, purpose, &subject, landed, landed)
            .await
            .unwrap()
            .expect("test setup bug: a fresh claim was refused");
        claims
            .mark_platform_post_posted(tenant_id, user_id, purpose, &subject, &lease, landed)
            .await
            .unwrap();
    }

    let held = fx.run_to(at(0, 10, 0)).await;
    assert_eq!(
        outcomes(&held),
        [WakeOutcome::Held(HoldReason::DailyCap)],
        "bug: a finding past the athlete's daily cap was not held"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: a held finding wrote its message"
    );
    assert_eq!(
        (
            last_outcome(&fx, &routine).await,
            break_claims(&fx, &routine).await
        ),
        (Some(RunOutcome::Held), 0),
        "bug: a held finding is not recorded as held, or kept its break's claim"
    );

    let next_morning = fx.run_to(at(1, 10, 0)).await;
    assert_eq!(
        outcomes(&next_morning),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the break held yesterday was not told this morning"
    );
}

/// It never speaks on stale data: with no sync since the athlete's local
/// midnight the firing asks for a refresh and waits, three times, and the
/// morning then ends held as `data_not_fresh`.
#[tokio::test]
async fn a_stale_cache_asks_for_a_refresh_and_waits() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    synced(&fx, user_id, tenant_id, at(-1, 20, 0)).await;

    let delivered = fx.run_to(at(0, 12, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [
            WakeOutcome::Deferred(at(0, 9, 30)),
            WakeOutcome::Deferred(at(0, 10, 0)),
            WakeOutcome::Deferred(at(0, 10, 30)),
            WakeOutcome::Held(HoldReason::DataNotFresh),
        ],
        "bug: a break read from a stale cache did other than wait three times, then hold"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: a break that may be sessions still to arrive was told"
    );
    assert_eq!(
        (
            last_outcome(&fx, &routine).await,
            break_claims(&fx, &routine).await
        ),
        (Some(RunOutcome::Held), 0),
        "bug: a morning held for stale data kept a claim, or is not recorded as held"
    );
}

/// Once a sync covers the athlete's local midnight the break is believed,
/// and the waiting firing tells it.
#[tokio::test]
async fn a_break_is_believed_once_a_sync_covers_midnight() {
    let fx = desk().await;
    let (user_id, tenant_id, _) = consenting(&fx, &broken_off()).await;
    synced(&fx, user_id, tenant_id, at(-1, 20, 0)).await;
    assert_eq!(
        outcomes(&fx.run_to(at(0, 9, 0)).await),
        [WakeOutcome::Deferred(at(0, 9, 30))],
        "bug: a stale cache did not make the firing wait"
    );

    // The refresh found nothing new and said so: an honest empty fetch.
    fx.resources
        .common
        .repos
        .activity_cache
        .record_activity_fetch(user_id, &tenant_id, "strava", at(0, 9, 10))
        .await
        .unwrap();

    assert_eq!(
        outcomes(&fx.run_to(at(0, 10, 0)).await),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: a break confirmed by a sync after midnight was not told"
    );
}

/// A source that needs reconnecting, or a read cut at its limit, gives no
/// reading: the break may be sessions that never arrived.
#[tokio::test]
async fn a_source_to_reconnect_or_a_cut_read_gives_no_nudge() {
    let fx = desk().await;
    let (disconnected, tenant, _) = consenting(&fx, &broken_off()).await;
    fx.resources
        .common
        .repos
        .provider_connections
        .mark_needs_reauth(
            disconnected,
            tenant,
            "strava",
            Some("invalid_grant"),
            Timestamp::now(),
        )
        .await
        .unwrap();

    let (flooded, flooded_tenant, _) = consenting(&fx, &broken_off()).await;
    // Eight hundred more rides in the window: the read stops at its limit,
    // so its oldest days may be missing.
    let repos = &fx.resources.common.repos;
    let many: Vec<_> = (0..800)
        .map(|n| {
            ride_started(
                &format!("flood-{n}"),
                at(-30, 0, 0) + Elapsed::minutes(n),
                60,
            )
        })
        .collect();
    repos
        .activity_cache
        .upsert_activities(flooded, &flooded_tenant, "strava", &many)
        .await
        .unwrap();

    let delivered = fx.run_to(at(0, 10, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Skipped, WakeOutcome::Skipped],
        "bug: a dead source or a cut read gave a reading"
    );
    for (who, where_) in [(disconnected, tenant), (flooded, flooded_tenant)] {
        assert!(
            told(&fx, who, where_).await.is_empty(),
            "bug: an athlete whose data could not be read in full was told about a break"
        );
    }
}

/// While the athlete shares their training with a human coach the routine
/// stands by: the row and the grant stay, nothing is said, and it resumes by
/// itself when the sharing ends.
#[tokio::test]
async fn an_athlete_sharing_with_a_coach_gets_no_nudge_and_it_resumes_when_the_sharing_ends() {
    let fx = desk().await;
    let res = &fx.resources;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    let casey = coach(res, &format!("casey-{user_id}@nudge.test"), "Casey Coach").await;
    let agent = group_agent(res, &casey).await;
    let group = coached_group(res, casey.tenant, casey.id, &agent, "Squad").await;
    join_at(res, group, user_id, tenant_id, true, at(-1, 13, 0)).await;

    let standing_by = fx.run_to(at(0, 10, 0)).await;
    assert_eq!(
        outcomes(&standing_by),
        [WakeOutcome::Skipped],
        "bug: the routine did not stand by for an athlete sharing with a human coach"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: Dravr wrote to a coach's athlete about their break on its own"
    );
    assert_eq!(
        break_claims(&fx, &routine).await,
        0,
        "bug: a break was claimed, so read, while the athlete shares with a human coach"
    );
    let repos = &res.common.repos;
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    let kept = break_nudge::nudge_of(repos, owner).await.unwrap();
    assert_eq!(
        kept.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: sharing with a coach paused or removed the routine the athlete chose"
    );
    assert_eq!(
        receipts(&fx, user_id, tenant_id).await,
        [(ConsentEventKind::Granted, CONSENT_SOURCE_CARD.to_owned())],
        "bug: standing by recorded a withdrawal the athlete never made"
    );

    repos
        .groups
        .update_coach_sharing_consent(&group.to_string(), user_id, false)
        .await
        .unwrap();
    let resumed = fx.run_to(at(1, 10, 0)).await;
    assert_eq!(
        outcomes(&resumed),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the routine did not resume once the sharing ended"
    );
}

/// A member of a coached group who does not share with its coach is
/// self-coached here: nobody else would tell them.
#[tokio::test]
async fn a_member_who_does_not_share_keeps_theirs() {
    let fx = desk().await;
    let res = &fx.resources;
    let (user_id, tenant_id, _) = consenting(&fx, &broken_off()).await;
    let casey = coach(res, &format!("casey-{user_id}@nudge.test"), "Casey Coach").await;
    let agent = group_agent(res, &casey).await;
    let group = coached_group(res, casey.tenant, casey.id, &agent, "Squad").await;
    join_at(res, group, user_id, tenant_id, false, at(-1, 13, 0)).await;

    assert_eq!(
        outcomes(&fx.run_to(at(0, 10, 0)).await),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: a member who shares nothing with the coach lost their own routine"
    );
}

/// The athlete's own grant tells the athlete, and only them. A coach they
/// later share with still needs the athlete's separate routine-detection
/// grant: without it the roster raises no unusual break.
#[tokio::test]
async fn the_self_grant_is_never_read_as_a_grant_to_a_coach() {
    let fx = desk().await;
    let res = &fx.resources;
    let lea = person(res, &format!("lea-{}@nudge.test", Uuid::new_v4()), "Lea").await;
    // Every other day from six weeks ago, then nothing for the last week.
    let rides: Vec<_> = (8..=42)
        .step_by(2)
        .map(|days| ride(&format!("lea-{days}"), days))
        .collect();
    seed_activities(res, &lea, "strava", &rides).await;
    turned_on(&fx, lea.id, lea.tenant, Timestamp::now()).await;
    let casey = coach(res, &format!("casey-{}@nudge.test", lea.id), "Casey Coach").await;
    let agent = group_agent(res, &casey).await;
    let group = coached_group(res, casey.tenant, casey.id, &agent, "Squad").await;
    let joined = Timestamp::now() - Elapsed::days(90);
    join_at(res, group, lea.id, lea.tenant, true, joined).await;

    let (status, page) = get(&router(res), "/api/coach/roster?limit=100", &casey.auth).await;
    assert_eq!(
        status, 200,
        "bug: the coach cannot read their roster: {page:#}"
    );
    let attention = row(&page, lea.id).expect("the athlete is on the roster")["attention"]
        .as_array()
        .expect("every row carries attention")
        .clone();
    assert!(
        attention
            .iter()
            .all(|reason| reason["kind"] != "unusual_break"),
        "bug: the athlete's own grant told their coach about an unusual break: {attention:?}"
    );
}

/// Pausing withdraws the consent: the withdrawal is recorded, and a wake
/// queued before it finds nothing to fire and reads nothing.
#[tokio::test]
async fn pausing_withdraws_and_a_wake_already_queued_reads_nothing() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    let repos = &fx.resources.common.repos;
    let from = (CONSENT_SOURCE_SETTINGS, None);

    let paused = break_nudge::turn_off(repos, &routine, Withdrawal::Pause, from, at(-1, 18, 0))
        .await
        .unwrap();
    assert_eq!(
        paused,
        Withdrawn::Done,
        "bug: an active routine could not be paused"
    );
    assert_eq!(
        receipts(&fx, user_id, tenant_id).await,
        [
            (ConsentEventKind::Granted, CONSENT_SOURCE_CARD.to_owned()),
            (
                ConsentEventKind::Withdrawn,
                CONSENT_SOURCE_SETTINGS.to_owned()
            ),
        ],
        "bug: a pause did not record the withdrawal beside the grant"
    );
    let again = break_nudge::turn_off(repos, &routine, Withdrawal::Pause, from, at(-1, 19, 0))
        .await
        .unwrap();
    assert_eq!(
        again,
        Withdrawn::AlreadyOff,
        "bug: a second pause withdrew a second time"
    );
    assert_eq!(
        receipts(&fx, user_id, tenant_id).await.len(),
        2,
        "bug: a second pause wrote a second withdrawal"
    );

    let delivered = fx.run_to(at(0, 10, 0)).await;
    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Stale],
        "bug: the wake queued before the pause fired the routine"
    );
    assert_eq!(
        (runs(&fx, &routine).await, break_claims(&fx, &routine).await),
        (0, 0),
        "bug: a withdrawn routine left a run or claimed a break"
    );
    assert!(
        told(&fx, user_id, tenant_id).await.is_empty(),
        "bug: an athlete who withdrew was told about their break"
    );
    // A reconcile must not bring a paused routine back.
    assert!(
        fx.run(at(0, 11, 0), at(2, 12, 0)).await.is_empty(),
        "bug: a reconcile scheduled a routine its owner paused"
    );
}

/// Deleting withdraws too, and takes the routine's runs and the claims of
/// the breaks it told; the receipts stay.
#[tokio::test]
async fn deleting_withdraws_and_takes_its_runs_and_break_claims() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    fx.run_to(at(0, 10, 0)).await;
    assert_eq!(
        (runs(&fx, &routine).await, break_claims(&fx, &routine).await),
        (1, 1),
        "test setup bug: the routine did not tell the break before it is deleted"
    );
    let repos = &fx.resources.common.repos;
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();

    let removed = user_routines::remove(repos, owner, routine.id, ChangeOrigin::Dravr)
        .await
        .unwrap();

    assert_eq!(
        removed,
        Removed::Deleted,
        "bug: the routine was paused, not deleted"
    );
    assert_eq!(
        break_nudge::nudge_of(repos, owner).await.unwrap(),
        None,
        "bug: a deleted routine is still there"
    );
    assert_eq!(
        (runs(&fx, &routine).await, break_claims(&fx, &routine).await),
        (0, 0),
        "bug: a deleted routine left its runs or its break claims behind"
    );
    assert_eq!(
        receipts(&fx, user_id, tenant_id).await,
        [
            (ConsentEventKind::Granted, CONSENT_SOURCE_CARD.to_owned()),
            (
                ConsentEventKind::Withdrawn,
                CONSENT_SOURCE_SETTINGS.to_owned()
            ),
        ],
        "bug: the receipts did not outlive the routine, or the delete recorded no withdrawal"
    );
    assert_eq!(
        told(&fx, user_id, tenant_id).await.len(),
        1,
        "bug: deleting the routine removed the message already in the athlete's thread"
    );
    assert!(
        fx.run_to(at(3, 10, 0))
            .await
            .iter()
            .all(|(_, outcome)| *outcome == WakeOutcome::Stale),
        "bug: a deleted routine fired again"
    );
}

/// A DM the athlete last wrote from carries the message while its window is
/// open; once the window closed it lands in the app.
#[tokio::test]
async fn a_dm_whose_window_closed_gets_it_in_the_app() {
    let fx = desk().await;
    let (open, open_tenant, _) = consenting(&fx, &broken_off()).await;
    let dm = whatsapp_dm(&fx, open, open_tenant, at(0, 7, 0)).await;
    let (closed, closed_tenant, _) = consenting(&fx, &broken_off()).await;
    whatsapp_dm(&fx, closed, closed_tenant, at(-3, 7, 0)).await;

    let delivered = fx.run_to(at(0, 10, 0)).await;

    let mut surfaces = outcomes(&delivered);
    surfaces.sort_by_key(|outcome| matches!(outcome, WakeOutcome::Posted(PostSurface::InApp)));
    assert_eq!(
        surfaces,
        [
            WakeOutcome::Posted(PostSurface::Channel(ChannelType::WhatsApp)),
            WakeOutcome::Posted(PostSurface::InApp),
        ],
        "bug: an open DM did not carry the message, or a closed one did"
    );
    assert_eq!(
        fx.channel.sent.lock().unwrap().len(),
        1,
        "bug: the channel was sent other than the one message for the open DM"
    );
    assert_eq!(
        told(&fx, closed, closed_tenant).await.len(),
        1,
        "bug: the athlete whose window closed did not get the message in the app"
    );
    let in_dm = fx
        .resources
        .common
        .repos
        .chat
        .get_recent_messages(
            &dm,
            &open.to_string(),
            open_tenant,
            10,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();
    assert!(
        in_dm
            .iter()
            .any(|message| message.role == "assistant" && message.model.is_none()),
        "bug: the message sent on the DM is not in the DM's own conversation"
    );
    assert!(
        asked_for(&fx, open).is_empty() && asked_for(&fx, closed).is_empty(),
        "bug: a model was asked for a message the platform writes"
    );
}

/// An athlete who said in a check-in that they are ill, injured or away is
/// not told their break is long: the break they explained stays quiet.
#[tokio::test]
async fn a_declared_pause_keeps_it_quiet_for_that_break() {
    let fx = desk().await;
    let pain_or_ill = CheckInAnswer::try_new(CheckInAnswerKind::PainOrIll, None).unwrap();
    for (name, answer) in [
        ("illness", pause(CheckInPause::Illness)),
        ("injury", pause(CheckInPause::Injury)),
        ("travel", pause(CheckInPause::Travel)),
        ("pain or ill", pain_or_ill),
    ] {
        let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
        // Said three days into the break.
        checked_in(&fx, user_id, tenant_id, -3, &answer).await;

        let delivered = fx.run_to(at(0, 10, 0)).await;

        assert_eq!(
            outcomes(&delivered),
            [WakeOutcome::Empty],
            "bug: an athlete who declared {name} was told their break is unusually long"
        );
        assert!(
            told(&fx, user_id, tenant_id).await.is_empty(),
            "bug: a break explained by {name} wrote a message"
        );
        assert_eq!(
            break_claims(&fx, &routine).await,
            0,
            "bug: a break explained by {name} was claimed as told"
        );
    }
}

/// Only what the athlete said since their last session explains the break:
/// a pause declared before it, or tiredness, silences nothing.
#[tokio::test]
async fn an_answer_before_the_last_session_or_one_that_declares_nothing_does_not_silence_it() {
    let fx = desk().await;
    let (earlier, earlier_tenant, _) = consenting(&fx, &broken_off()).await;
    // A trip declared two weeks ago, with sessions since.
    checked_in(
        &fx,
        earlier,
        earlier_tenant,
        -14,
        &pause(CheckInPause::Travel),
    )
    .await;
    let (tired, tired_tenant, _) = consenting(&fx, &broken_off()).await;
    let fatigue = CheckInAnswer::try_new(CheckInAnswerKind::Fatigue, None).unwrap();
    checked_in(&fx, tired, tired_tenant, -3, &fatigue).await;

    let delivered = fx.run_to(at(0, 10, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [
            WakeOutcome::Posted(PostSurface::InApp),
            WakeOutcome::Posted(PostSurface::InApp),
        ],
        "bug: a pause declared before the last session, or tiredness, kept the routine quiet"
    );
}

/// A routine row of another kind is no grant, whatever its state: the engine
/// fires only the unusual-break routine through the break reader.
#[tokio::test]
async fn only_the_routine_the_athlete_turned_on_reads_their_breaks() {
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    assert_eq!(
        (routine.kind, routine.state),
        (RoutineKind::BaselineNudge, RoutineState::Active),
        "bug: turning the routine on wrote another kind, or a paused row"
    );
    let repos = &fx.resources.common.repos;
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    assert_eq!(
        user_routines::active_custom(repos, owner).await.unwrap(),
        0,
        "bug: the unusual-break routine counts toward the limit on routines built with the agent"
    );
    let events = repos
        .routine_consents
        .consent_events(tenant_id, user_id, BREAK_BASELINE_PURPOSE)
        .await
        .unwrap();
    assert_eq!(
        events.len(),
        1,
        "bug: one grant wrote other than one receipt"
    );
    assert_eq!(
        (
            events[0].wording.as_deref(),
            events[0].locale.as_deref(),
            events[0].surface.as_deref(),
            events[0].occurred_at,
        ),
        (Some(CARD), Some("en"), Some("web_chat"), at(-1, 12, 0)),
        "bug: the receipt does not hold the card text shown, its language, where and when"
    );
}

/// The card tells the athlete that only they see the result, so nothing the
/// routine reports to the notify sink may say who it is about: on a grant,
/// a firing, a quiet morning, a held one, a pause and a delete, every event
/// is one of the routine's own, with a kind and no person and no tenant.
#[tokio::test]
async fn nothing_the_routine_reports_names_the_athlete() {
    let fx = desk().await;
    let (events, _guard) = capture_notify();
    let (told_id, told_tenant, told_routine) = consenting(&fx, &broken_off()).await;
    let (quiet_id, quiet_tenant, quiet_routine) = consenting(&fx, &every_other_day_until(-2)).await;
    let (stale_id, stale_tenant, stale_routine) = consenting(&fx, &broken_off()).await;
    synced(&fx, stale_id, stale_tenant, at(-1, 20, 0)).await;

    // Day 0: one message, one usual morning, one morning held for stale data.
    fx.run_to(at(0, 12, 0)).await;
    // Then one athlete pauses and another deletes.
    let repos = &fx.resources.common.repos;
    let from = (CONSENT_SOURCE_SETTINGS, None);
    break_nudge::turn_off(repos, &quiet_routine, Withdrawal::Pause, from, at(0, 13, 0))
        .await
        .unwrap();
    let owner = Owner::resolve(repos, told_id, told_tenant).await.unwrap();
    user_routines::remove(repos, owner, told_routine.id, ChangeOrigin::Dravr)
        .await
        .unwrap();

    let about_this_routine: Vec<_> = events
        .events()
        .into_iter()
        .filter(|event| {
            event.event.starts_with("routine.")
                || event.fields.get("kind").map(String::as_str) == Some("baseline_nudge")
        })
        .collect();
    let people = [
        told_id,
        quiet_id,
        stale_id,
        told_routine.id,
        quiet_routine.id,
        stale_routine.id,
    ];
    for event in &about_this_routine {
        assert!(
            event.event.starts_with("routine.nudge_"),
            "bug: the unusual-break routine reported {}, an event that names its owner",
            event.event
        );
        assert!(
            !event.fields.contains_key("user_id") && !event.fields.contains_key("user_email"),
            "bug: {} carries the athlete's identity: {:?}",
            event.event,
            event.fields
        );
        for id in people {
            assert!(
                !event
                    .fields
                    .values()
                    .any(|value| value.contains(&id.to_string())),
                "bug: {} carries an id that leads to an athlete: {:?}",
                event.event,
                event.fields
            );
        }
        // A sign-up gets a tenant of its own, so a tenant id would lead to
        // the athlete as surely as their own: no id of any kind is carried.
        let ids: Vec<&String> = event
            .fields
            .keys()
            .filter(|key| key.ends_with("_id"))
            .collect();
        assert!(
            ids.is_empty(),
            "bug: {} carries an identifier: {ids:?}",
            event.event
        );
        for tenant in [told_tenant, quiet_tenant, stale_tenant] {
            assert!(
                !event
                    .fields
                    .values()
                    .any(|value| value.contains(&tenant.to_string())),
                "bug: {} carries the athlete's tenant: {:?}",
                event.event,
                event.fields
            );
        }
    }
    let count = |name: &str| {
        about_this_routine
            .iter()
            .filter(|event| event.event == name)
            .count()
    };
    assert_eq!(
        (
            count("routine.nudge_turned_on"),
            count("routine.nudge_told"),
            count("routine.nudge_quiet"),
            count("routine.nudge_turned_off"),
        ),
        (3, 1, 2, 2),
        "bug: three grants, one message, a usual and a held morning, a pause and a delete \
         are not each reported once"
    );
    let quiet: Vec<(&str, &str)> = about_this_routine
        .iter()
        .filter(|event| event.event == "routine.nudge_quiet")
        .map(|event| (event.field("outcome"), event.field("reason")))
        .collect();
    assert!(
        quiet.contains(&("empty", "")) && quiet.contains(&("held", "data_not_fresh")),
        "bug: a quiet morning does not say how it ended: {quiet:?}"
    );
    let off: Vec<&str> = about_this_routine
        .iter()
        .filter(|event| event.event == "routine.nudge_turned_off")
        .map(|event| event.field("how"))
        .collect();
    assert_eq!(
        off,
        ["paused", "deleted"],
        "bug: a pause and a delete are not told apart"
    );
}

/// A grant the reconcile closes because its routine is gone is a withdrawal
/// like any other: it is counted once, and names nobody.
#[tokio::test]
async fn a_grant_the_reconcile_closes_is_counted_as_a_withdrawal() {
    const GONE: &str = "DELETE FROM routines WHERE CAST(id AS TEXT) = $1";
    let fx = desk().await;
    let (user_id, tenant_id, routine) = consenting(&fx, &broken_off()).await;
    // The row goes behind the repository's back, as a binary from before
    // the receipts would wipe it.
    match fx.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(GONE)
                .bind(routine.id.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(GONE)
                .bind(routine.id.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
    let (events, _guard) = capture_notify();

    fx.engine.reconcile(at(0, 0, 0)).await.unwrap();
    fx.engine.reconcile(at(0, 1, 0)).await.unwrap();

    let off: Vec<_> = events
        .events()
        .into_iter()
        .filter(|event| event.event == "routine.nudge_turned_off")
        .collect();
    assert_eq!(
        off.len(),
        1,
        "bug: an orphaned grant closed by the reconcile is not counted once"
    );
    assert_eq!(
        (off[0].field("how"), off[0].field("source")),
        ("deleted", "reconcile"),
        "bug: the reconcile's withdrawal does not say what it is"
    );
    assert!(
        !off[0].fields.keys().any(|key| key.ends_with("_id"))
            && !off[0].fields.values().any(|value| {
                value.contains(&user_id.to_string()) || value.contains(&tenant_id.to_string())
            }),
        "bug: the reconcile's withdrawal names the athlete or their tenant: {:?}",
        off[0].fields
    );
    assert_eq!(
        receipts(&fx, user_id, tenant_id).await.len(),
        2,
        "bug: the reconcile did not close the history with one withdrawal"
    );
}
