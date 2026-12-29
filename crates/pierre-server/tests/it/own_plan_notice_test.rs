// ABOUTME: A coach is told an athlete changed their own plan — one notice once the athlete has stopped, naming the days that differ
// ABOUTME: Pins the grouping, the undone change that tells no one, who is told, a wake delivered twice, and a wake that was lost

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2216. An athlete's change to their own plan applies at once; their
//! human coach reads one notice when nothing has changed for a quarter of an
//! hour. Each test changes the plan through the routes the app calls, with
//! the server's own routine engine over an in-memory queue, delivers the
//! wakes that queue holds, and reads the coach's stored notices.

#![cfg(all(feature = "client-notifications", feature = "client-messaging"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use pierre_core::models::messaging::ChannelType;
use pierre_mcp_server::services::routine_engine::{RoutineEngine, WakeOutcome};
use pierre_mcp_server::services::routine_waker::{SystemJob, Wake};
use pierre_notifications::models::Notification;
use pierre_notifications::NotificationEvent;
use pierre_services::data_access_requests::written_day;
use pierre_services::own_plan_notice::QUIET_MINUTES;
use serde_json::{json, Value};
use tokio::time;

use crate::coach_session_editor_route_test::{athletes_session, monday, ymd, Fixture, Person};
use crate::helpers::axum_test::AxumTestRequest;
use crate::messaging_fixtures::{CapturingChannel, FakeResolver};
use crate::own_plan_routes_test::{self, expect, live_week, on};
use crate::recording_post::RecordingPost;
use crate::routine_harness::{run_until, QueuedWakes};

/// A coached athlete with a live season, on a server whose engine queues its
/// wakes in memory.
struct Coached {
    fx: Fixture,
    wakes: Arc<QueuedWakes>,
}

impl Coached {
    async fn new() -> Self {
        let fx = Fixture::new(true).await;
        let wakes = Arc::new(QueuedWakes::default());
        let engine = RoutineEngine::new(
            Arc::downgrade(&fx.res),
            Arc::new(RecordingPost::posting(true)),
            Arc::new(FakeResolver::new(Arc::new(CapturingChannel::for_channel(
                ChannelType::WhatsApp,
            )))),
            Arc::<QueuedWakes>::clone(&wakes),
        );
        assert!(
            fx.res.mcp.routines.set(Arc::new(engine)).is_ok(),
            "fixture: the server had an engine already"
        );
        Self { fx, wakes }
    }

    fn engine(&self) -> &RoutineEngine {
        self.fx.res.mcp.routines.get().unwrap()
    }

    /// The athlete writes `workout` over the session `was` on `date`.
    async fn rewrites(&self, date: CivilDate, was: &str, workout: &str) {
        self.writes(
            AxumTestRequest::put(&format!("/api/me/plan/days/{}/0/session", ymd(date))).json(
                &json!({
                    "expect": { "sport": "run", "workout": was },
                    "day": {
                        "rest": false, "sport": "run", "workout": workout,
                        "duration_min": 30, "intensity": "Z1",
                    },
                }),
            ),
        )
        .await;
    }

    /// The athlete puts the session `now` on `date` back as it was.
    async fn restores(&self, date: CivilDate, now: &str) {
        self.writes(
            AxumTestRequest::post(&format!("/api/me/plan/days/{}/0/restore", ymd(date)))
                .json(&json!({ "expect": { "sport": "run", "workout": now } })),
        )
        .await;
    }

    /// The athlete moves the session at `n` on `from`, the one their season
    /// was laid with, to `to`.
    async fn moves(&self, from: &str, n: u32, to: &str) {
        self.writes(
            AxumTestRequest::post(&format!("/api/me/plan/days/{from}/{n}/move"))
                .json(&json!({ "to_date": to, "expect": athletes_session() })),
        )
        .await;
    }

    async fn writes(&self, request: AxumTestRequest) {
        let (status, body) = self.fx.request(request, &self.fx.subject.auth).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "fixture: the athlete's change lands: {body}"
        );
    }

    /// Deliver every wake due once the athlete has left the plan alone.
    async fn quiet(&self) -> Vec<(Wake, WakeOutcome)> {
        run_until(self.engine(), &self.wakes, after_quiet()).await
    }

    /// What `who` was told of athletes' own plan changes, newest first.
    async fn told(&self, who: &Person) -> Vec<Notification> {
        let service = self.fx.res.common.notification_service.as_ref().unwrap();
        let mut told = Vec::new();
        for tenant in [self.fx.owner.tenant, who.tenant] {
            let (rows, _, _) = service
                .list_notifications(
                    who.id,
                    pierre_notifications::TenantId(tenant.as_uuid()),
                    50,
                    0,
                    None,
                    false,
                )
                .await
                .unwrap();
            told.extend(rows.into_iter().filter(|row| {
                row.notification_type == NotificationEvent::OwnPlanChangedCoach.wire()
            }));
        }
        told
    }

    /// The one notice the coach was told.
    async fn one_notice(&self) -> Notification {
        let mut told = self.told(&self.fx.coach).await;
        assert_eq!(
            told.len(),
            1,
            "bug: the coach is told once, whatever was changed: {told:?}"
        );
        told.remove(0)
    }
}

/// A moment past the quiet time of any change made so far.
fn after_quiet() -> Timestamp {
    Timestamp::now() + Elapsed::minutes(QUIET_MINUTES) + Elapsed::seconds(1)
}

/// The dates a notice stored.
fn dates(notice: &Notification) -> Value {
    notice.data.as_ref().unwrap()["params"]["dates"].clone()
}

/// The weekday `offset` of next week, every date of which is in the
/// athlete's future on whatever day the suite runs.
fn next(offset: i64) -> CivilDate {
    monday(1) + Elapsed::days(offset)
}

/// Two days changed, one of them twice, are one notice to the coach: it names
/// the athlete and both days in the coach's language, opens the athlete, and
/// says nothing of what is planned. Nobody else is told.
#[tokio::test]
async fn a_run_of_changes_is_one_notice_naming_the_days_that_differ() {
    let coached = Coached::new().await;
    coached
        .rewrites(next(5), "athlete run", "Secret hills")
        .await;
    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    coached.rewrites(next(3), "Easy 30", "Easy 20").await;
    assert!(
        coached.told(&coached.fx.coach).await.is_empty(),
        "bug: the coach was told before the athlete stopped"
    );

    coached.quiet().await;

    let notice = coached.one_notice().await;
    assert_eq!(
        dates(&notice),
        json!([ymd(next(3)), ymd(next(5))]),
        "bug: the notice does not name the two days that differ"
    );
    assert!(
        notice.title.contains("Nadia Subject"),
        "bug: the title does not name the athlete: {}",
        notice.title
    );
    for day in [next(3), next(5)] {
        assert!(
            ["fr", "en"]
                .iter()
                .any(|locale| notice.body.contains(&written_day(day, locale))),
            "bug: the body does not name {day} as a person writes it: {}",
            notice.body
        );
    }
    let stored = serde_json::to_string(&notice).unwrap();
    assert!(
        !stored.contains("Secret hills") && !stored.contains("Easy 20"),
        "bug: the notice carries what is planned: {stored}"
    );
    assert!(
        stored.contains(&coached.fx.subject.id.to_string()),
        "bug: the notice does not open the athlete: {stored}"
    );
    for other in [&coached.fx.subject, &coached.fx.owner] {
        assert!(
            coached.told(other).await.is_empty(),
            "bug: someone other than the coach was told"
        );
    }
}

/// A wake whose athlete changed something since tells no one: the later
/// change queued its own, and that one tells of both.
#[tokio::test]
async fn a_wake_before_the_athlete_has_stopped_tells_no_one() {
    let coached = Coached::new().await;
    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    let first = coached.wakes.pending()[0];
    // A wake is named by its second: far enough apart to be two wakes.
    time::sleep(Duration::from_millis(1_100)).await;
    coached.rewrites(next(4), "athlete run", "Easy 30").await;

    let early = coached
        .engine()
        .handle(first, first.fire_at().unwrap())
        .await
        .unwrap();
    assert_eq!(
        early,
        WakeOutcome::Stale,
        "bug: a wake ran while a later change stood"
    );
    assert!(
        coached.told(&coached.fx.coach).await.is_empty(),
        "bug: the first change's wake told while a later one stood"
    );

    coached.quiet().await;
    assert_eq!(
        dates(&coached.one_notice().await),
        json!([ymd(next(3)), ymd(next(4))]),
        "bug: the later wake does not tell of both changes"
    );
}

/// A change put back tells no one; beside one that stands, only the one that
/// stands is named.
#[tokio::test]
async fn an_undone_change_is_not_told() {
    let coached = Coached::new().await;
    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    coached.restores(next(3), "Easy 30").await;
    coached.quiet().await;
    assert!(
        coached.told(&coached.fx.coach).await.is_empty(),
        "bug: a change the athlete put back was told"
    );

    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    coached.rewrites(next(4), "athlete run", "Easy 30").await;
    coached.restores(next(3), "Easy 30").await;
    coached.quiet().await;
    assert_eq!(
        dates(&coached.one_notice().await),
        json!([ymd(next(4))]),
        "bug: a day put back is named beside the one that changed"
    );
}

/// On a day of two sessions, one moved to another day and back is undone,
/// though it comes back after the other: no one is told.
#[tokio::test]
async fn a_session_moved_away_and_back_is_not_told() {
    let coached = Coached::new().await;
    let (day, other) = (ymd(next(3)), ymd(next(5)));
    coached
        .writes(
            AxumTestRequest::post(&format!("/api/me/plan/days/{day}/sessions")).json(&json!({
                "day": {
                    "rest": false, "sport": "run", "workout": "Evening jog",
                    "duration_min": 20, "intensity": "Z1",
                },
            })),
        )
        .await;
    coached.quiet().await;
    assert_eq!(
        coached.told(&coached.fx.coach).await.len(),
        1,
        "fixture: the added session is told"
    );

    coached.moves(&day, 0, &other).await;
    coached.moves(&other, 1, &day).await;
    coached.quiet().await;
    assert_eq!(
        coached.told(&coached.fx.coach).await.len(),
        1,
        "bug: a session moved away and back was told"
    );
}

/// A first plan is no change of one: nothing waits to be told of the season
/// the fixture's athlete saved.
#[tokio::test]
async fn a_first_plan_is_not_told() {
    let fx = Fixture::new(true).await;
    let waiting = fx
        .res
        .common
        .repos
        .own_plan_changes
        .list_settled(after_quiet())
        .await
        .unwrap();
    assert!(
        waiting.is_empty(),
        "bug: a first plan waits to be told as a change: {waiting:?}"
    );
}

/// A session kept as the athlete's own choice changes no training: no coach
/// is told, and no wake is queued.
#[tokio::test]
async fn a_mark_that_changes_no_training_is_not_told() {
    let coached = Coached::new().await;
    coached
        .writes(
            AxumTestRequest::put(&format!("/api/me/plan/days/{}/0/call", ymd(next(3))))
                .json(&json!({ "on": true, "expect": athletes_session() })),
        )
        .await;
    assert!(
        coached.wakes.queued().is_empty(),
        "bug: a mark queued a notice: {:?}",
        coached.wakes.queued()
    );
    coached.quiet().await;
    assert!(
        coached.told(&coached.fx.coach).await.is_empty(),
        "bug: a mark that changes no training was told"
    );
}

/// The same wake delivered twice, as Cloud Tasks may, tells once; the hourly
/// sweep after it finds nothing left.
#[tokio::test]
async fn a_wake_delivered_twice_tells_once() {
    let coached = Coached::new().await;
    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    let wake = coached.wakes.pending()[0];
    let at = wake.fire_at().unwrap();
    assert_eq!(
        coached.engine().handle(wake, at).await.unwrap(),
        WakeOutcome::Ran,
        "bug: the wake told no one"
    );
    assert_eq!(
        coached.engine().handle(wake, at).await.unwrap(),
        WakeOutcome::Stale,
        "bug: the wake delivered again told again"
    );
    let sweep = after_quiet();
    coached
        .engine()
        .handle(Wake::system(SystemJob::OwnPlanChanges, sweep), sweep)
        .await
        .unwrap();
    coached.one_notice().await;
}

/// A wake the queue refused is not a lost notice: the hourly sweep tells the
/// coach, once the athlete has stopped and not before.
#[tokio::test]
async fn a_lost_wake_is_told_by_the_hourly_sweep() {
    let coached = Coached::new().await;
    coached.wakes.refuse_next(1);
    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    assert!(
        coached.wakes.pending().is_empty(),
        "fixture: the wake is lost"
    );

    let too_soon = Timestamp::now();
    coached
        .engine()
        .handle(Wake::system(SystemJob::OwnPlanChanges, too_soon), too_soon)
        .await
        .unwrap();
    assert!(
        coached.told(&coached.fx.coach).await.is_empty(),
        "bug: the sweep told before the athlete stopped"
    );

    let sweep = after_quiet();
    coached
        .engine()
        .handle(Wake::system(SystemJob::OwnPlanChanges, sweep), sweep)
        .await
        .unwrap();
    assert_eq!(
        dates(&coached.one_notice().await),
        json!([ymd(next(3))]),
        "bug: the sweep does not name the day changed"
    );
}

/// Who is told is read when the notice goes out: a coach the athlete stopped
/// sharing with while they were still changing their plan is not told.
#[tokio::test]
async fn a_coach_no_longer_shared_with_is_not_told() {
    let coached = Coached::new().await;
    coached.rewrites(next(3), "athlete run", "Easy 30").await;
    let repos = &coached.fx.res.common.repos;
    for group in repos
        .groups
        .list_groups_for_user(coached.fx.subject.id)
        .await
        .unwrap()
    {
        repos
            .groups
            .update_coach_sharing_consent(&group.id.to_string(), coached.fx.subject.id, false)
            .await
            .unwrap();
    }
    coached.quiet().await;
    assert!(
        coached.told(&coached.fx.coach).await.is_empty(),
        "bug: a coach the athlete no longer shares with was told"
    );
}

/// An athlete no human coach receives records nothing: there is no one to
/// tell, today or if a coach comes along later.
#[tokio::test]
async fn an_athlete_with_no_coach_records_nothing() {
    let fx = own_plan_routes_test::Fixture::new().await;
    fx.lay_season(&live_week()).await;
    let (status, body) = fx
        .hand(
            &on(2),
            0,
            json!({ "expect": expect("Easy 45"), "day": {
                "rest": false, "sport": "run", "workout": "Easy 30", "duration_min": 30,
                "intensity": "Z1",
            } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "fixture: the change lands: {body}");
    let waiting = fx
        .repos()
        .own_plan_changes
        .list_settled(after_quiet())
        .await
        .unwrap();
    assert!(
        waiting.is_empty(),
        "bug: a self-coached athlete's change waits for a coach: {waiting:?}"
    );
}

/// A day is written as each language writes it, with its weekday.
#[test]
fn a_day_reads_as_each_language_writes_it() {
    let thursday = CivilDate::from_ymd(2027, 1, 7).unwrap();
    for (locale, written) in [
        ("en", "Thursday, January 7"),
        ("fr", "jeudi 7 janvier"),
        ("es", "jueves 7 de enero"),
        ("de", "Donnerstag, 7. Januar"),
        ("pt", "quinta-feira, 7 de janeiro"),
    ] {
        assert_eq!(
            written_day(thursday, locale),
            written,
            "bug: the day is miswritten in {locale}"
        );
    }
}
