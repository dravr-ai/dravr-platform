// ABOUTME: The offer to change a routine its recipient left unanswered: when it is due, what its card carries, what each press does
// ABOUTME: Counting is pinned against the engine with a recording post; the card and its presses run through the real pipeline

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793, slice 8: change offers.
//!
//! Two desks:
//!
//! - **The counting desk** drives the engine with a recording post. Whether
//!   the engine found an offer due is read off the request it made: a post
//!   that carries a card to end its reply on.
//! - **The card desk** drives the engine with the production post, through
//!   the real pipeline and a scripted model: what the stored post carries,
//!   and what each button then does.
//!
//! The clock is the tests' own, ten days ahead of the wall clock: a card is
//! parked until seven days after the firing that drew it, and its expiry is
//! read against the wall clock when it is pressed.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use dravr_tronc::dates::{CivilDateTime, Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::{ClosingCard, UNANSWERED_BEFORE_OFFER};
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT, KEY_PLATFORM_POST_ROUTINE_NOTHING_TO_REPORT,
    KEY_ROUTINES_CARD_GONE, KEY_ROUTINES_CARD_HEADING_CHANGE,
    KEY_ROUTINES_CHANGE_CARD_ALREADY_PAUSED, KEY_ROUTINES_CHANGE_CARD_DELETE,
    KEY_ROUTINES_CHANGE_CARD_DELETED, KEY_ROUTINES_CHANGE_CARD_EXPIRED,
    KEY_ROUTINES_CHANGE_CARD_HOW, KEY_ROUTINES_CHANGE_CARD_HOW_EVENT,
    KEY_ROUTINES_CHANGE_CARD_KEEP, KEY_ROUTINES_CHANGE_CARD_KEPT, KEY_ROUTINES_CHANGE_CARD_LEAD,
    KEY_ROUTINES_CHANGE_CARD_PAUSE, KEY_ROUTINES_CHANGE_CARD_PAUSED, KEY_ROUTINES_SILENCE_REMINDER,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    AddMessageParams, CheckInCadence, CustomDraft, CustomSettings, LeftOut, MessageRecord, Review,
    Routine, RoutineKind, RoutineScope, RoutineState, RunOutcome, Schedule, Tenant, TenantId,
    Weekdays, MAX_ACTIVE_CUSTOM_ROUTINES, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    Activation, CustomChange, NewRoutineRun, ROUTINE_CHANGE_OFFER_ACTION,
};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::platform_post::{PipelinePlatformPost, PostSurface};
use pierre_mcp_server::services::routine_engine::{RoutineEngine, WakeOutcome};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_services::locale::resolve_user_locale;
use pierre_services::personal_thread::find_personal_thread;
use pierre_services::user_routines::{
    self, About, Change, ChangeOrigin, Owner, RoutineScheduler, Written,
};
use uuid::Uuid;

use crate::check_in_post_test::{asked_for, athlete, fixture, Fixture};
use crate::helpers::notify_capture::{capture_notify, named, only};
use crate::messaging_fixtures::{seed_conversation, seed_user, CapturingChannel, FakeResolver};
use crate::recording_post::RecordingPost;
use crate::routine_card_test::{
    block, desk as card_server, let_lapse, person, press, rendered, say, teach_the_block, worded,
    Desk as CardServer, Person, Sent,
};
use crate::routine_harness::{routine_deliveries, run_until, QueuedWakes};

const WRAPPER: &str = "Run my routine now: «{0}»";
const LEGS: &str = "Ask me how my legs feel before I look at the plan.";
const HRV: &str = "Tell me how my HRV moved this week.";
const TITLE: &str = "Legs check";
/// What the scripted model asks: a question, so a question routine posts it.
const QUESTION: &str = "How do your legs feel this morning?";

/// The change card's strings, with their placeholders.
const CHANGE_STRINGS: [(&str, usize); 11] = [
    (KEY_ROUTINES_CHANGE_CARD_LEAD, 2),
    (KEY_ROUTINES_CHANGE_CARD_HOW, 0),
    (KEY_ROUTINES_CHANGE_CARD_HOW_EVENT, 0),
    (KEY_ROUTINES_CHANGE_CARD_PAUSE, 0),
    (KEY_ROUTINES_CHANGE_CARD_KEEP, 0),
    (KEY_ROUTINES_CHANGE_CARD_DELETE, 0),
    (KEY_ROUTINES_CHANGE_CARD_PAUSED, 1),
    (KEY_ROUTINES_CHANGE_CARD_DELETED, 1),
    (KEY_ROUTINES_CHANGE_CARD_KEPT, 0),
    (KEY_ROUTINES_CHANGE_CARD_ALREADY_PAUSED, 1),
    (KEY_ROUTINES_CHANGE_CARD_EXPIRED, 0),
];

/// Word the routine wrapper and the change card as their keys, whatever the
/// pinned catalogue holds.
fn word_the_card(res: &ServerContext) {
    let strings = &res.mcp.messaging_strings_registry;
    for locale in SUPPORTED_LOCALES {
        // The thread these tests read holds the routines' posts alone: the
        // reminder a silent owner gets (carnet#2020, pinned in
        // routine_custom_test) is worded as nothing here, so it is never said.
        strings.update(
            KEY_ROUTINES_SILENCE_REMINDER,
            locale,
            String::new(),
            String::new(),
        );
        strings.update(
            KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT,
            locale,
            WRAPPER.to_owned(),
            String::new(),
        );
        for (key, placeholders) in CHANGE_STRINGS {
            strings.update(key, locale, worded(key, placeholders), String::new());
        }
    }
}

/// `day` days from the tests' day zero, at `hour:00` UTC. Day zero is ten
/// days ahead of the wall clock.
fn day(day: i64, hour: i64) -> Timestamp {
    let today = Timestamp::now()
        .utc_date()
        .and_hms(0, 0, 0)
        .and_then(CivilDateTime::and_utc)
        .unwrap();
    today + Elapsed::days(10 + day) + Elapsed::hours(hour)
}

/// A daily 07:00 routine for `user_id`, created at day zero's midnight as a
/// confirmed card creates one: its first slot is day zero at 07:00.
async fn routine(
    res: &ServerContext,
    scheduler: &dyn RoutineScheduler,
    (user_id, tenant_id): (Uuid, TenantId),
    title: &str,
    asks: bool,
) -> Routine {
    let repos = &res.common.repos;
    let instruction = if asks { LEGS } else { HRV };
    let draft = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        7,
        instruction,
        Some(title),
        RoutineScope::Me,
        asks,
    )
    .expect("test setup bug: a valid routine was refused");
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    match user_routines::create(repos, Some(scheduler), owner, &draft, About::Me, day(0, 0))
        .await
        .unwrap()
    {
        Written::Done(routine) => *routine,
        other => panic!("test setup bug: the routine was not created: {other:?}"),
    }
}

/// Record a run of `routine` that ended `outcome` at `at`, as the engine
/// records one.
pub(crate) async fn ran(
    res: &ServerContext,
    routine: &Routine,
    outcome: RunOutcome,
    at: Timestamp,
) {
    res.common
        .repos
        .routine_runs
        .record_run(&NewRoutineRun {
            routine,
            slot: at,
            ran_at: at,
            outcome,
            items: &[],
            left_out: LeftOut::default(),
        })
        .await
        .unwrap();
}

/// Record that `routine` posted at 07:00 on each of the `days` before day
/// zero, the latest the day before it. Its owner last wrote a minute before
/// the first of them: they answer none, and the owner has not been silent
/// long enough (carnet#2020) for their routine to pause in the days a test
/// fires.
async fn posted_on_the_last(res: &ServerContext, routine: &Routine, days: i64) {
    wrote_at(
        res,
        routine.owner_user_id,
        routine.tenant_id,
        day(-days, 7) - Elapsed::minutes(1),
    )
    .await;
    for back in 1..=days {
        ran(res, routine, RunOutcome::Posted, day(-back, 7)).await;
    }
}

/// `user_id` writes to Dravr at `at`, in a conversation of their own in
/// `tenant_id`.
pub(crate) async fn wrote_at(
    res: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
    at: Timestamp,
) {
    const MOVE: &str = "UPDATE chat_messages SET created_at = $1 WHERE id = $2";
    let db = &res.agent.database;
    let user = user_id.to_string();
    let conversation = seed_conversation(db, &user, tenant_id).await;
    let message = res
        .common
        .repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation,
            user_id: &user,
            role: "user",
            content: "Thanks, noted.",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    match db.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(MOVE)
                .bind(at.to_rfc3339())
                .bind(&message.id)
                .execute(inner.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(MOVE)
                .bind(at)
                .bind(&message.id)
                .execute(inner.pool())
                .await
                .unwrap();
        }
    }
}

/// The routine as it is stored now.
async fn stored(res: &ServerContext, routine: &Routine) -> Option<Routine> {
    res.common
        .repos
        .routines
        .routine(routine.tenant_id, routine.id)
        .await
        .unwrap()
}

/// The review the routine carries now.
async fn review_of(res: &ServerContext, routine: &Routine) -> Review {
    stored(res, routine)
        .await
        .and_then(|routine| routine.custom)
        .expect("bug: the routine is gone")
        .review
}

/// Set the review the routine carries.
async fn set_review(res: &ServerContext, routine: &Routine, review: Review) {
    let noted = res
        .common
        .repos
        .routines
        .note_review(routine.tenant_id, routine.id, review, day(0, 0))
        .await
        .unwrap();
    assert!(noted, "test setup bug: the routine took no review");
}

/// How many change cards of `user_id`'s still wait for an answer.
pub(crate) async fn cards_waiting(
    res: &ServerContext,
    user_id: Uuid,
    tenant_id: TenantId,
) -> usize {
    res.common
        .repos
        .agent_drafts
        .pending_actions_of(
            &user_id.to_string(),
            &tenant_id.to_string(),
            ROUTINE_CHANGE_OFFER_ACTION,
        )
        .await
        .unwrap()
        .len()
}

/// Pause `routine`'s row underneath the service, as nothing a person does
/// can: the one way a card is left waiting on a paused routine.
async fn pause_underneath(res: &ServerContext, routine: &Routine) {
    let standing = stored(res, routine).await.unwrap();
    let custom = standing.custom.clone().unwrap();
    let settings = CustomSettings {
        title: custom.title.clone(),
        asks: custom.asks,
        push: custom.push,
        on: None,
        review: custom.review,
    };
    let paused = res
        .common
        .repos
        .routines
        .update_custom_routine(
            standing.tenant_id,
            standing.owner_user_id,
            standing.id,
            &CustomChange {
                trigger: standing.trigger.unwrap(),
                instruction: &custom.instruction,
                settings: &settings,
                state: RoutineState::Paused,
                next: None,
            },
            MAX_ACTIVE_CUSTOM_ROUTINES,
            day(0, 9),
        )
        .await
        .unwrap();
    assert_eq!(
        paused,
        Activation::Done(true),
        "test setup bug: the row was not paused"
    );
}

// ── The counting desk ──────────────────────────────────────────────────────

/// The engine over a recording post that stores every reply.
async fn counting() -> Fixture {
    let fx = fixture(RecordingPost::posting(true)).await;
    word_the_card(&fx.resources);
    fx
}

/// An athlete with a source connected and a question routine, on `fx`.
async fn asker(fx: &Fixture) -> ((Uuid, TenantId), Routine) {
    let who = athlete(fx, None, None).await;
    let built = routine(&fx.resources, &fx.engine, who, TITLE, true).await;
    (who, built)
}

/// Fire everything due by 08:00 of `on`, and whether each post asked for
/// `user_id` then carried a card.
async fn carried_on(fx: &Fixture, user_id: Uuid, on: i64) -> Vec<bool> {
    let before = asked_for(fx, user_id).len();
    fx.run_to(day(on, 8)).await;
    asked_for(fx, user_id)[before..]
        .iter()
        .map(|asked| asked.closing)
        .collect()
}

#[tokio::test]
async fn four_unanswered_posts_carry_none() {
    let fx = counting().await;
    let ((user_id, _), built) = asker(&fx).await;
    posted_on_the_last(&fx.resources, &built, 4).await;

    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [false],
        "bug: a routine with four unanswered posts was offered a change"
    );
    // That firing was the fifth post nobody wrote after: the next carries it.
    assert_eq!(
        carried_on(&fx, user_id, 1).await,
        [true],
        "bug: the post after five unanswered ones carries no offer"
    );
}

#[tokio::test]
async fn a_message_within_a_day_of_a_post_breaks_the_run() {
    let fx = counting().await;
    let ((user_id, tenant_id), built) = asker(&fx).await;
    posted_on_the_last(&fx.resources, &built, 6).await;
    // Twenty-three hours after the post three days back, before the next.
    wrote_at(
        &fx.resources,
        user_id,
        tenant_id,
        day(-3, 7) + Elapsed::hours(23),
    )
    .await;

    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [false],
        "bug: a person who wrote back within a day of one of the five posts was offered a change"
    );
}

/// Weekly posts, and one message two days after the third: outside its day,
/// so it answers nothing.
#[tokio::test]
async fn a_message_two_days_after_a_weekly_post_does_not_answer_it() {
    let fx = counting().await;
    let ((user_id, tenant_id), built) = asker(&fx).await;
    for week in 1..=5 {
        ran(&fx.resources, &built, RunOutcome::Posted, day(-7 * week, 7)).await;
    }
    wrote_at(
        &fx.resources,
        user_id,
        tenant_id,
        day(-21, 7) + Elapsed::days(2),
    )
    .await;
    // They wrote two days after the last post too: it answers nothing either,
    // and they are not silent long enough (carnet#2020) for the routine to
    // pause.
    wrote_at(
        &fx.resources,
        user_id,
        tenant_id,
        day(-7, 7) + Elapsed::days(2),
    )
    .await;

    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [true],
        "bug: a message two days after a post was read as answering it"
    );
    // The same message a day earlier, inside the window, answers it.
    wrote_at(
        &fx.resources,
        user_id,
        tenant_id,
        day(-21, 7) + Elapsed::hours(24),
    )
    .await;
    assert_eq!(
        carried_on(&fx, user_id, 1).await,
        [false],
        "bug: a message exactly a day after a post was not read as answering it"
    );
}

#[tokio::test]
async fn silent_withheld_held_and_skipped_firings_are_stepped_over() {
    let fx = counting().await;
    let ((user_id, _), built) = asker(&fx).await;
    let res = &fx.resources;
    let quiet = [
        RunOutcome::Withheld,
        RunOutcome::Empty,
        RunOutcome::Held,
        RunOutcome::Skipped,
    ];
    // Four posts with a firing that posted nothing after each: still four.
    for (back, outcome) in (2..=5).zip(quiet) {
        ran(res, &built, RunOutcome::Posted, day(-2 * back, 7)).await;
        ran(res, &built, outcome, day(-2 * back + 1, 7)).await;
    }
    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [false],
        "bug: firings that posted nothing were counted as unanswered posts"
    );
    // Day zero's post is the fifth; non-posts between them broke nothing.
    assert_eq!(
        carried_on(&fx, user_id, 1).await,
        [true],
        "bug: firings that posted nothing between five posts broke the run"
    );
}

#[tokio::test]
async fn five_firings_that_posted_nothing_make_no_offer() {
    let fx = counting().await;
    let ((user_id, _), built) = asker(&fx).await;
    for back in 1..=8 {
        let outcome = if back % 2 == 0 {
            RunOutcome::Empty
        } else {
            RunOutcome::Withheld
        };
        ran(&fx.resources, &built, outcome, day(-back, 7)).await;
    }
    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [false],
        "bug: a routine that posted nothing was offered a change for being unanswered"
    );
}

#[tokio::test]
async fn a_question_routine_and_a_report_routine_are_counted_alike() {
    let fx = counting().await;
    let res = &fx.resources;
    let asks = athlete(&fx, None, None).await;
    let reports = athlete(&fx, None, None).await;
    let question = routine(res, &fx.engine, asks, TITLE, true).await;
    let report = routine(res, &fx.engine, reports, "HRV week", false).await;
    posted_on_the_last(res, &question, 5).await;
    posted_on_the_last(res, &report, 5).await;

    fx.run_to(day(0, 8)).await;

    for (who, kind) in [(asks, "question"), (reports, "report")] {
        let asked = asked_for(&fx, who.0);
        assert_eq!(
            asked.iter().map(|asked| asked.closing).collect::<Vec<_>>(),
            [true],
            "bug: a {kind} routine nobody wrote back to for five posts was not offered a change"
        );
    }
}

#[tokio::test]
async fn an_edit_or_a_resume_restarts_the_count() {
    let fx = counting().await;
    let ((user_id, tenant_id), built) = asker(&fx).await;
    let res = &fx.resources;
    let repos = &res.common.repos;
    posted_on_the_last(res, &built, 5).await;
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    let scheduler: &dyn RoutineScheduler = &fx.engine;
    let apply = |change: Change, at: Timestamp| async move {
        let written = user_routines::change(
            repos,
            Some(scheduler),
            owner,
            built.id,
            &change,
            ChangeOrigin::Dravr,
            at,
        )
        .await
        .unwrap();
        assert!(
            matches!(written, Written::Done(_)),
            "test setup bug: the change was not applied: {written:?}"
        );
    };

    // An edit, a minute after day zero's midnight: the five posts before it
    // no longer count.
    let renamed = Change {
        title: Some("Morning legs".to_owned()),
        ..Change::default()
    };
    apply(renamed, day(0, 0) + Elapsed::minutes(1)).await;
    assert_eq!(
        review_of(res, &built).await.since(),
        Some(day(0, 0) + Elapsed::minutes(1)),
        "bug: an edit did not restart the count of unanswered posts"
    );
    for on in 0..5 {
        assert_eq!(
            carried_on(&fx, user_id, on).await,
            [false],
            "bug: posts from before an edit were counted after it (day {on})"
        );
    }
    assert_eq!(
        carried_on(&fx, user_id, 5).await,
        [true],
        "bug: five unanswered posts after an edit carry no offer"
    );

    // A pause and a resume, after day five's post: the count starts over.
    let pause = Change {
        paused: Some(true),
        ..Change::default()
    };
    let resume = Change {
        paused: Some(false),
        ..Change::default()
    };
    apply(pause, day(5, 9)).await;
    apply(resume, day(5, 10)).await;
    assert_eq!(
        review_of(res, &built).await.since(),
        Some(day(5, 10)),
        "bug: a resume did not restart the count"
    );
    assert_eq!(
        carried_on(&fx, user_id, 6).await,
        [false],
        "bug: posts from before a pause were counted after the resume"
    );
}

/// An offer made, then left: the next needs five posts after it, and after
/// three left unanswered there are no more.
#[tokio::test]
async fn three_offers_left_unanswered_end_the_offers() {
    let fx = counting().await;
    let ((user_id, _), built) = asker(&fx).await;
    let res = &fx.resources;
    let (events, _guard) = capture_notify();
    let offered_at = day(-10, 7);
    let left = |offers| Review {
        since_ms: Some(offered_at.epoch_millis()),
        open: true,
        offers,
        keep: false,
    };

    // Two offers left, the second ten days ago: only four posts since.
    set_review(res, &built, left(2)).await;
    posted_on_the_last(res, &built, 4).await;
    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [false],
        "bug: an offer was made with four posts since the last one"
    );
    let lapsed = only(&events, "routine.declined");
    assert_eq!(
        (
            lapsed.field("how"),
            lapsed.field("cue"),
            lapsed.field("offer")
        ),
        ("lapsed", "ignored_fires", "change"),
        "bug: a card left seven days was not reported as lapsed"
    );
    assert_eq!(
        review_of(res, &built).await,
        Review {
            open: false,
            ..left(2)
        },
        "bug: a lapsed offer still waits, or lost its count"
    );
    // Day zero's post was the fifth since: a third offer is due.
    assert_eq!(
        carried_on(&fx, user_id, 1).await,
        [true],
        "bug: five posts after a lapsed offer carry no new one"
    );
    assert_eq!(
        named(&events, "routine.declined").len(),
        1,
        "bug: one lapsed card was reported more than once"
    );

    // Three left unanswered: Dravr stops offering, and the routine fires on.
    set_review(res, &built, left(3)).await;
    let delivered = fx.run_to(day(2, 8)).await;
    assert_eq!(
        delivered
            .iter()
            .map(|(_, outcome)| *outcome)
            .collect::<Vec<_>>(),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: a routine past its three offers stopped firing"
    );
    assert!(
        !asked_for(&fx, user_id).last().unwrap().closing,
        "bug: a fourth offer was made"
    );
    let after = review_of(res, &built).await;
    assert_eq!(
        (
            after.open,
            after.offers,
            named(&events, "routine.declined").len()
        ),
        (false, 3, 2),
        "bug: the third card's lapse was not reported once, or the routine was offered out twice"
    );
    assert_eq!(
        stored(res, &built).await.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: Dravr paused a routine on its own"
    );
}

#[tokio::test]
async fn the_owner_writing_in_another_of_their_tenants_counts_as_an_answer() {
    let fx = counting().await;
    let ((user_id, _), built) = asker(&fx).await;
    let res = &fx.resources;
    let second = TenantId::generate();
    let now = Timestamp::now();
    res.common
        .repos
        .tenants
        .create(&Tenant {
            id: second,
            name: "Second home".to_owned(),
            slug: format!("second-{second}"),
            domain: None,
            plan: "professional".to_owned(),
            owner_user_id: user_id,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let theirs = res
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap();
    assert!(
        theirs.iter().any(|tenant| tenant.id == second),
        "test setup bug: the person does not belong to the second tenant"
    );
    posted_on_the_last(res, &built, 5).await;
    wrote_at(res, user_id, second, day(-2, 9)).await;

    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [false],
        "bug: a person who wrote back from another of their tenants was offered a change"
    );
}

/// Someone else's words in a conversation the owner shares are stored there
/// as `user` rows: they are not the owner writing back.
#[tokio::test]
async fn another_persons_words_in_the_owners_conversation_answer_nothing() {
    const AUTHOR: &str = "UPDATE chat_messages SET author_user_id = $1 \
                          WHERE created_at = $2 AND role = 'user'";
    let fx = counting().await;
    let ((user_id, tenant_id), built) = asker(&fx).await;
    let res = &fx.resources;
    let (guest, _) = seed_user(&res.agent.database).await;
    posted_on_the_last(res, &built, 5).await;
    wrote_at(res, user_id, tenant_id, day(-2, 9)).await;
    match res.agent.database.backend() {
        DatabaseBackend::SQLite(inner) => {
            let moved = sqlx::query(AUTHOR)
                .bind(guest.to_string())
                .bind(day(-2, 9).to_rfc3339())
                .execute(inner.pool())
                .await
                .unwrap();
            assert_eq!(
                moved.rows_affected(),
                1,
                "test setup bug: no row was re-authored"
            );
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            let moved = sqlx::query(AUTHOR)
                .bind(guest)
                .bind(day(-2, 9))
                .execute(inner.pool())
                .await
                .unwrap();
            assert_eq!(
                moved.rows_affected(),
                1,
                "test setup bug: no row was re-authored"
            );
        }
    }

    assert_eq!(
        carried_on(&fx, user_id, 0).await,
        [true],
        "bug: a participant's message in the owner's conversation was counted as the owner's answer"
    );
}

/// The built-in check-in has its own answer and its own cadence control:
/// however long it goes unanswered, its post is asked for with no card. The
/// brief, the landing reaction and the unusual-break routine are posted the
/// same way, through posts that take no card.
#[tokio::test]
async fn the_check_in_is_never_offered_a_change() {
    let fx = counting().await;
    let (user_id, tenant_id) = athlete(&fx, Some(CheckInCadence::Daily), None).await;
    let res = &fx.resources;
    let check_in = res
        .common
        .repos
        .routines
        .builtin_routine(tenant_id, user_id, RoutineKind::CheckIn)
        .await
        .unwrap()
        .expect("test setup bug: choosing a cadence made no check-in routine");
    posted_on_the_last(res, &check_in, 8).await;

    fx.run(day(0, 0), day(1, 23)).await;

    let asked = asked_for(&fx, user_id);
    assert!(
        !asked.is_empty(),
        "test setup bug: the check-in never fired, so nothing was pinned"
    );
    assert!(
        asked.iter().all(|asked| !asked.closing),
        "bug: a built-in check-in was offered a change"
    );
    assert_eq!(
        cards_waiting(res, user_id, tenant_id).await,
        0,
        "bug: a change card was parked for a built-in routine"
    );
}

/// The read behind "wrote back": after the post, up to the end of its
/// window, both ends as the rule states them.
#[tokio::test]
async fn user_wrote_between_is_bounded_at_both_ends() {
    let fx = counting().await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let (stranger, _) = seed_user(&fx.resources.agent.database).await;
    let res = &fx.resources;
    let posted = day(0, 7);
    wrote_at(res, user_id, tenant_id, posted + Elapsed::hours(3)).await;
    let chat = &res.common.repos.chat;
    let wrote = |who, after, until| async move {
        chat.user_wrote_between(tenant_id, who, after, until)
            .await
            .unwrap()
    };
    let at = posted + Elapsed::hours(3);

    assert!(
        wrote(user_id, posted, posted + Elapsed::hours(24)).await,
        "bug: a message inside the window was not read"
    );
    assert!(
        wrote(user_id, posted, at).await,
        "bug: a message at the window's end was left out: the end is included"
    );
    assert!(
        !wrote(user_id, at, posted + Elapsed::hours(24)).await,
        "bug: a message at the window's start was counted: the start is excluded"
    );
    assert!(
        !wrote(user_id, posted, at - Elapsed::minutes(1)).await,
        "bug: a message after the window was counted"
    );
    assert!(
        !wrote(stranger, posted, posted + Elapsed::hours(24)).await,
        "bug: one person's message was read as another's"
    );
}

// ── The card desk ──────────────────────────────────────────────────────────

/// The real pipeline behind the engine: a scripted model, the production
/// post, and a queue of wakes.
struct CardDesk {
    server: CardServer,
    wakes: Arc<QueuedWakes>,
    engine: RoutineEngine,
}

async fn card_desk() -> CardDesk {
    let server = card_server().await;
    word_the_card(&server.res);
    server.model.answer_with(QUESTION);
    let wakes = Arc::new(QueuedWakes::default());
    let channel = Arc::new(CapturingChannel::for_channel(ChannelType::WhatsApp));
    let engine = RoutineEngine::new(
        Arc::downgrade(&server.res),
        Arc::new(PipelinePlatformPost::new(Arc::downgrade(&server.res))),
        Arc::new(FakeResolver::new(channel)),
        Arc::<QueuedWakes>::clone(&wakes),
    );
    CardDesk {
        server,
        wakes,
        engine,
    }
}

/// One post as it was stored in its owner's thread.
struct Post {
    content: String,
    /// The postbacks of its buttons, in order.
    buttons: Vec<String>,
}

impl Post {
    fn of(row: &MessageRecord) -> Self {
        let blocks = row.content_blocks.clone().unwrap_or_default();
        let buttons = blocks
            .match_indices("rt:")
            .map(|(at, _)| blocks[at..].chars().take(38).collect())
            .collect();
        Self {
            content: row.content.clone(),
            buttons,
        }
    }

    /// The claim token of the card the post ends on; `None` with no card.
    fn token(&self) -> Option<String> {
        let first = self.buttons.first()?;
        Some(first.strip_prefix("rt:ok:")?.to_owned())
    }
}

impl CardDesk {
    fn res(&self) -> &ServerContext {
        &self.server.res
    }

    fn owner(&self) -> &Person {
        &self.server.owner
    }

    /// A question routine of `who`'s that posted on each of the five days
    /// before day zero, with nobody writing back.
    async fn unanswered(&self, who: &Person, title: &str) -> Routine {
        let built = routine(
            self.res(),
            &self.engine,
            (who.user, who.tenant),
            title,
            true,
        )
        .await;
        posted_on_the_last(self.res(), &built, 5).await;
        built
    }

    /// Deliver every wake due by 08:00 of `on`.
    async fn fire(&self, on: i64) -> Vec<WakeOutcome> {
        routine_deliveries(&run_until(&self.engine, &self.wakes, day(on, 8)).await)
            .into_iter()
            .filter(|(wake, _)| matches!(wake, Wake::Routine { .. }))
            .map(|(_, outcome)| outcome)
            .collect()
    }

    /// The posts stored in `who`'s own thread, oldest first.
    async fn posts(&self, who: &Person) -> Vec<Post> {
        let repos = &self.res().common.repos;
        let user = who.user.to_string();
        let Some(thread) = find_personal_thread(repos, &user, who.tenant)
            .await
            .unwrap()
        else {
            return Vec::new();
        };
        repos
            .chat
            .get_messages(&thread.id, &user, who.tenant)
            .await
            .unwrap()
            .iter()
            .filter(|row| row.role == "assistant")
            .map(Post::of)
            .collect()
    }

    /// Fire day zero and hand back the card its one post carries.
    async fn drawn(&self, who: &Person) -> String {
        assert_eq!(
            self.fire(0).await,
            [WakeOutcome::Posted(PostSurface::InApp)],
            "test setup bug: the routine did not post on day zero"
        );
        self.posts(who)
            .await
            .last()
            .and_then(Post::token)
            .expect("bug: the post after five unanswered ones carries no card")
    }
}

/// The paragraph the card adds, as the tests word it.
fn paragraph(title: &str) -> String {
    format!(
        "{} {}",
        rendered(
            KEY_ROUTINES_CHANGE_CARD_LEAD,
            &[title, &UNANSWERED_BEFORE_OFFER.to_string()]
        ),
        rendered(KEY_ROUTINES_CHANGE_CARD_HOW, &[]),
    )
}

/// carnet#1793's done-when line: the change offer appears after five
/// unanswered posts, and not again within a week.
#[tokio::test]
async fn the_sixth_post_carries_the_card_after_five_unanswered() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = routine(
        desk.res(),
        &desk.engine,
        (owner.user, owner.tenant),
        TITLE,
        true,
    )
    .await;
    // They last wrote as they set the routine up, before its first post.
    wrote_at(desk.res(), owner.user, owner.tenant, day(0, 0)).await;
    let (events, _guard) = capture_notify();

    for on in 0..5 {
        assert_eq!(
            desk.fire(on).await,
            [WakeOutcome::Posted(PostSurface::InApp)],
            "test setup bug: the routine did not post on day {on}"
        );
    }
    let five = desk.posts(&owner).await;
    assert_eq!(
        five.len(),
        5,
        "test setup bug: five firings stored other than five posts"
    );
    assert!(
        five.iter()
            .all(|post| post.token().is_none() && post.content == QUESTION),
        "bug: one of the first five posts carries the offer"
    );
    assert!(
        named(&events, "routine.offered").is_empty(),
        "bug: an offer was reported before the sixth post"
    );

    desk.fire(5).await;

    let posts = desk.posts(&owner).await;
    let sixth = posts.last().unwrap();
    assert_eq!(
        sixth.content,
        format!("{QUESTION}\n\n{}", paragraph(TITLE)),
        "bug: the sixth post does not end on the card's paragraph"
    );
    let token = sixth.token().expect("bug: the sixth post carries no card");
    assert_eq!(
        sixth.buttons,
        [
            format!("rt:ok:{token}"),
            format!("rt:no:{token}"),
            format!("rt:rm:{token}")
        ],
        "bug: the card's buttons are not Pause, Keep, Delete on one token"
    );
    let offered = only(&events, "routine.offered");
    assert_eq!(
        (
            offered.field("cue"),
            offered.field("offer"),
            offered.field("user_id"),
            offered.field("tenant_id"),
            offered.field("scope"),
        ),
        (
            "ignored_fires",
            "change",
            owner.user.to_string().as_str(),
            built.tenant_id.to_string().as_str(),
            "me",
        ),
        "bug: the offer is not reported with its cue and whose it is"
    );
    let review = review_of(desk.res(), &built).await;
    assert_eq!(
        (review.open, review.offers, review.since(), review.keep),
        (true, 1, Some(day(5, 7)), false),
        "bug: the offer made is not noted on its routine"
    );
    // The card used none of the day's capped posts.
    let landed = desk
        .res()
        .common
        .repos
        .platform_post_claims
        .platform_posts_landed_since(built.tenant_id, owner.user, day(5, 0))
        .await
        .unwrap();
    assert_eq!(
        landed, 1,
        "bug: the card counted as a post of its own toward the daily cap"
    );

    // Not again within the week: the seventh post is the routine's alone.
    desk.fire(6).await;
    let seventh = desk.posts(&owner).await;
    assert_eq!(
        (seventh.len(), seventh.last().unwrap().token()),
        (7, None),
        "bug: the offer was made again the next day"
    );
    assert_eq!(
        named(&events, "routine.offered").len(),
        1,
        "bug: the offer was reported again within the week"
    );
}

#[tokio::test]
async fn a_firing_that_stays_silent_gives_the_week_back() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let (events, _guard) = capture_notify();
    let locale = resolve_user_locale(desk.res().common.repos.users.as_ref(), owner.user).await;
    let nothing = desk
        .res()
        .mcp
        .messaging_strings_registry
        .get(KEY_PLATFORM_POST_ROUTINE_NOTHING_TO_REPORT, &locale);
    assert!(
        !nothing.trim().is_empty(),
        "test setup bug: the catalogue has no sentence for nothing to report"
    );
    desk.server.model.answer_with(&nothing);

    assert_eq!(
        desk.fire(0).await,
        [WakeOutcome::Empty],
        "bug: a reply that reports nothing became a post because a card was due"
    );
    assert!(
        desk.posts(&owner).await.is_empty(),
        "bug: a silent firing stored a post"
    );
    assert_eq!(
        cards_waiting(desk.res(), owner.user, built.tenant_id).await,
        0,
        "bug: the card of a firing nobody saw still waits"
    );
    assert!(
        named(&events, "routine.offered").is_empty()
            && review_of(desk.res(), &built).await.is_untouched(),
        "bug: an offer nobody was shown was reported or noted"
    );

    // The week was given back: the next post, the very next day, carries it.
    desk.server.model.answer_with(QUESTION);
    desk.fire(1).await;
    let posts = desk.posts(&owner).await;
    assert!(
        posts.len() == 1 && posts[0].token().is_some(),
        "bug: a silent firing spent the week's one offer"
    );
}

/// The card carries no question mark, so a question routine whose reply asks
/// nothing is withheld as it always was.
#[tokio::test]
async fn a_question_routine_whose_reply_asks_nothing_is_still_withheld_with_a_card_due() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, "How are the legs?").await;
    desk.server
        .model
        .answer_with("Your legs are probably fine.");

    assert_eq!(
        desk.fire(0).await,
        [WakeOutcome::Withheld(PostSurface::InApp)],
        "bug: a reply that asked nothing was admitted as a question because of the card"
    );
    assert!(
        desk.posts(&owner).await.is_empty(),
        "bug: a withheld reply was stored"
    );
    assert_eq!(
        cards_waiting(desk.res(), owner.user, built.tenant_id).await,
        0,
        "bug: the card of a withheld post still waits"
    );
    assert!(
        review_of(desk.res(), &built).await.is_untouched(),
        "bug: an offer nobody was shown was noted on its routine"
    );
}

#[tokio::test]
async fn pause_from_the_card_pauses_like_settings() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    let (events, _guard) = capture_notify();

    let line = press(&desk.server, &owner, &format!("rt:ok:{token}")).await;

    assert_eq!(line, rendered(KEY_ROUTINES_CHANGE_CARD_PAUSED, &[TITLE]));
    let paused = stored(desk.res(), &built).await.unwrap();
    assert_eq!(
        (paused.state, paused.next_fire, paused.next_slot),
        (RoutineState::Paused, None, None),
        "bug: Pause did not pause the routine and clear its next firing"
    );
    let reported = only(&events, "routine.paused");
    assert_eq!(
        (reported.field("paused"), reported.field("kind")),
        ("true", "custom")
    );
    let accepted = only(&events, "routine.accepted");
    assert_eq!(
        (
            accepted.field("choice"),
            accepted.field("cue"),
            accepted.field("offer"),
            accepted.field("user_id"),
        ),
        (
            "pause",
            "ignored_fires",
            "change",
            owner.user.to_string().as_str()
        ),
        "bug: a Pause from the card is not reported as the offer accepted"
    );
    let review = review_of(desk.res(), &built).await;
    assert!(
        !review.open && review.offers == 0,
        "bug: a pause left an offer waiting on the routine"
    );
    let posted = desk.posts(&owner).await.len();
    assert!(
        desk.fire(3)
            .await
            .iter()
            .all(|outcome| *outcome == WakeOutcome::Stale)
            && desk.posts(&owner).await.len() == posted,
        "bug: a routine paused from its card still fired"
    );
    // The card is spent.
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:rm:{token}")).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: a spent card's Delete still answered"
    );
    assert!(
        stored(desk.res(), &built).await.is_some(),
        "bug: a spent card deleted a routine"
    );
}

#[tokio::test]
async fn delete_from_the_card_removes_the_routine_and_its_runs() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    let (events, _guard) = capture_notify();

    let line = press(&desk.server, &owner, &format!("rt:rm:{token}")).await;

    assert_eq!(line, rendered(KEY_ROUTINES_CHANGE_CARD_DELETED, &[TITLE]));
    assert!(
        stored(desk.res(), &built).await.is_none(),
        "bug: Delete left the routine"
    );
    let runs = desk
        .res()
        .common
        .repos
        .routine_runs
        .recent_posts(built.tenant_id, built.id, None, 50)
        .await
        .unwrap();
    assert!(
        runs.is_empty(),
        "bug: a deleted routine's runs outlived it: {runs:?}"
    );
    assert_eq!(only(&events, "routine.deleted").field("kind"), "custom");
    let accepted = only(&events, "routine.accepted");
    assert_eq!(
        (accepted.field("choice"), accepted.field("cue")),
        ("delete", "ignored_fires"),
        "bug: a Delete from the card is not reported as the offer accepted"
    );
    let posted = desk.posts(&owner).await.len();
    assert!(
        desk.fire(3)
            .await
            .iter()
            .all(|outcome| *outcome == WakeOutcome::Stale)
            && desk.posts(&owner).await.len() == posted,
        "bug: a deleted routine fired"
    );
}

#[tokio::test]
async fn keep_is_final_for_that_routine() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let kept = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    let (events, _guard) = capture_notify();

    let line = press(&desk.server, &owner, &format!("rt:no:{token}")).await;

    assert_eq!(line, rendered(KEY_ROUTINES_CHANGE_CARD_KEPT, &[]));
    let declined = only(&events, "routine.declined");
    assert_eq!(
        (
            declined.field("how"),
            declined.field("cue"),
            declined.field("offer")
        ),
        ("keep", "ignored_fires", "change"),
        "bug: Keep is not reported as the offer declined"
    );
    let review = review_of(desk.res(), &kept).await;
    assert!(
        review.keep && !review.open,
        "bug: Keep was not remembered on the routine"
    );
    assert_eq!(
        stored(desk.res(), &kept).await.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: Keep changed the routine"
    );

    // Another routine of the same person, and an edit of the kept one: the
    // edit restarts its count and keeps the Keep.
    let other = routine(
        desk.res(),
        &desk.engine,
        (owner.user, owner.tenant),
        "Sleep",
        true,
    )
    .await;
    let repos = &desk.res().common.repos;
    let whose = Owner::resolve(repos, owner.user, owner.tenant)
        .await
        .unwrap();
    let renamed = Change {
        title: Some("Morning legs".to_owned()),
        ..Change::default()
    };
    user_routines::change(
        repos,
        None,
        whose,
        kept.id,
        &renamed,
        ChangeOrigin::Dravr,
        day(0, 12),
    )
    .await
    .unwrap();
    assert!(
        review_of(desk.res(), &kept).await.keep,
        "bug: an edit forgot a Keep"
    );

    // Both fire every day, unanswered, through the day the week's offer is
    // free again: only the other routine is ever offered.
    let before = desk.posts(&owner).await.len();
    for on in 0..=8 {
        desk.fire(on).await;
    }
    let after = desk.posts(&owner).await;
    assert!(
        after.len() - before >= 16,
        "test setup bug: the two routines did not post through the week: {}",
        after.len() - before
    );
    let cards: Vec<String> = after[before..].iter().filter_map(Post::token).collect();
    assert_eq!(
        cards.len(),
        1,
        "bug: other than one card was drawn over the next eight days"
    );
    assert!(stored(desk.res(), &other).await.is_some());
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:ok:{}", cards[0])).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_PAUSED, &["Sleep"]),
        "bug: the card drawn after a Keep is not the other routine's"
    );
    assert_eq!(
        stored(desk.res(), &kept).await.map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: the kept routine was offered a change again"
    );
}

/// Two routines of one person both due the same minute: the claim is one
/// row, so one card is drawn; the other routine's comes once the week has
/// passed.
#[tokio::test]
async fn one_offer_a_week_per_person_across_their_routines() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let first = desk.unanswered(&owner, "Legs").await;
    let second = desk.unanswered(&owner, "Sleep").await;

    assert_eq!(
        desk.fire(0).await.len(),
        2,
        "test setup bug: both routines did not fire"
    );
    let posts = desk.posts(&owner).await;
    let cards: Vec<String> = posts.iter().filter_map(Post::token).collect();
    assert_eq!(
        (posts.len(), cards.len()),
        (2, 1),
        "bug: two routines due in the same minute drew other than one card"
    );
    // Whichever routine won is kept as it is: it is never offered again.
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:no:{}", cards[0])).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_KEPT, &[])
    );
    let kept_first = review_of(desk.res(), &first).await.keep;
    let waiting = if kept_first { &second } else { &first };
    assert!(
        review_of(desk.res(), waiting).await.is_untouched(),
        "bug: the routine that lost the week's offer was marked as offered"
    );

    // Through the seventh day the person is left alone.
    for on in 1..=7 {
        desk.fire(on).await;
    }
    let quiet = desk.posts(&owner).await;
    assert_eq!(
        quiet.iter().filter_map(Post::token).count(),
        1,
        "bug: a second offer was made within seven days of the first"
    );
    // Then the other routine's own next post carries its card.
    desk.fire(8).await;
    let later = desk.posts(&owner).await;
    let second_card = later[quiet.len()..]
        .iter()
        .find_map(Post::token)
        .expect("bug: the routine that waited was not offered once the week had passed");
    let wanted = if kept_first { "Sleep" } else { "Legs" };
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:rm:{second_card}")).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_DELETED, &[wanted]),
        "bug: the second card is not about the routine that waited"
    );
    assert!(stored(desk.res(), waiting).await.is_none());
}

/// The same firing delivered to two replicas at once, for two routines: the
/// week's claim is taken by one statement, so one card exists.
#[tokio::test]
async fn two_routines_due_in_the_same_minute_draw_one_card() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    desk.unanswered(&owner, "Legs").await;
    desk.unanswered(&owner, "Sleep").await;
    let (one, other) = (
        desk.wakes.take_due(day(0, 7)).unwrap(),
        desk.wakes.take_due(day(0, 7)).unwrap(),
    );

    let (a, b) = tokio::join!(
        desk.engine.handle(one, day(0, 7)),
        desk.engine.handle(other, day(0, 7))
    );

    assert_eq!(
        (a.unwrap(), b.unwrap()),
        (
            WakeOutcome::Posted(PostSurface::InApp),
            WakeOutcome::Posted(PostSurface::InApp)
        ),
        "test setup bug: both routines did not post"
    );
    let posts = desk.posts(&owner).await;
    assert_eq!(
        posts.iter().filter_map(Post::token).count(),
        1,
        "bug: two routines firing at once each drew a card"
    );
    assert_eq!(
        cards_waiting(desk.res(), owner.user, owner.tenant).await,
        1,
        "bug: the routine that lost the claim left its card waiting"
    );
}

#[tokio::test]
async fn a_card_left_seven_days_lapses_once_and_a_late_press_says_so() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    let (events, _guard) = capture_notify();
    let_lapse(&desk.server, &token).await;

    let line = press(&desk.server, &owner, &format!("rt:ok:{token}")).await;

    assert_eq!(
        line,
        rendered(KEY_ROUTINES_CHANGE_CARD_EXPIRED, &[]),
        "bug: a press on an expired card was not answered as expired"
    );
    assert_eq!(
        stored(desk.res(), &built)
            .await
            .map(|routine| routine.state),
        Some(RoutineState::Active),
        "bug: a press on an expired card paused the routine"
    );
    assert_eq!(
        only(&events, "routine.declined").field("how"),
        "lapsed",
        "bug: a late press on an expired card did not report its lapse"
    );
    let review = review_of(desk.res(), &built).await;
    assert_eq!(
        (review.open, review.offers, review.since()),
        (false, 1, Some(day(0, 7))),
        "bug: a lapsed card still waits, or the count did not restart at the offer"
    );
    // Neither a second press nor the routine's next firings report it again.
    press(&desk.server, &owner, &format!("rt:no:{token}")).await;
    for on in 1..=4 {
        desk.fire(on).await;
    }
    assert_eq!(
        named(&events, "routine.declined").len(),
        1,
        "bug: one lapsed card was reported more than once"
    );
    assert!(
        desk.posts(&owner)
            .await
            .iter()
            .filter_map(Post::token)
            .count()
            == 1,
        "bug: a new offer was made with fewer than five posts since the last"
    );
}

#[tokio::test]
async fn a_redraft_after_the_card_carries_the_ignored_fires_cue_and_retires_it() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    teach_the_block(&desk.server);
    let (events, _guard) = capture_notify();

    let redraft = say(
        &desk.server,
        Sent::by(&owner, "That one is too early, make it six."),
        &block("ref: r1\nhour: 6"),
    )
    .await;

    assert!(
        redraft
            .content
            .contains(&rendered(KEY_ROUTINES_CARD_HEADING_CHANGE, &[TITLE])),
        "bug: telling the agent a new hour drew no change card: {}",
        redraft.content
    );
    let edited = only(&events, "routine.edited");
    assert_eq!(
        (edited.field("cue"), edited.field("offer")),
        ("ignored_fires", "change"),
        "bug: a redraft asked for after the card does not carry its cue"
    );
    assert!(
        named(&events, "routine.offered").is_empty(),
        "bug: the redraft was reported as a second offer"
    );
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:rm:{token}")).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: the change card still answers after its owner asked for a redraft"
    );
    assert!(stored(desk.res(), &built).await.is_some());
    assert!(
        !review_of(desk.res(), &built).await.open,
        "bug: the retired offer still waits"
    );

    press(&desk.server, &owner, &redraft.confirm()).await;

    let accepted = only(&events, "routine.accepted");
    assert_eq!(
        (accepted.field("cue"), accepted.field("offer")),
        ("ignored_fires", "change"),
        "bug: the confirmed redraft is not reported under the offer's cue"
    );
    let changed = stored(desk.res(), &built).await.unwrap();
    assert_eq!(
        changed.schedule().map(Schedule::hour),
        Some(6),
        "bug: the confirmed redraft did not move the routine"
    );
}

#[tokio::test]
async fn a_press_by_someone_else_or_on_a_spent_card_changes_nothing() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    let stranger = person(&desk.server.res).await;
    let gone = rendered(KEY_ROUTINES_CARD_GONE, &[]);

    for choice in ["ok", "no", "rm"] {
        assert_eq!(
            press(&desk.server, &stranger, &format!("rt:{choice}:{token}")).await,
            gone,
            "bug: someone else's press on the card was answered as theirs"
        );
    }
    let untouched = stored(desk.res(), &built).await.unwrap();
    assert_eq!(
        (untouched.state, untouched.custom.unwrap().review.keep),
        (RoutineState::Active, false),
        "bug: someone else's press changed the routine"
    );

    // Its owner's own press, from another conversation of theirs than the
    // one the post landed in: the card is bound to none.
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:ok:{token}")).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_PAUSED, &[TITLE]),
        "bug: the owner's press from another conversation was refused"
    );
    // Spent: a second press, of any button, changes nothing.
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:rm:{token}")).await,
        gone,
        "bug: Delete on a spent card was not answered as already answered"
    );
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:ok:{token}")).await,
        gone,
        "bug: Pause on a spent card was not answered as already answered"
    );
    assert_eq!(
        stored(desk.res(), &built)
            .await
            .map(|routine| routine.state),
        Some(RoutineState::Paused),
        "bug: a press on a spent card deleted or resumed the routine"
    );
}

/// Pause on a routine that is already paused: answered so, with nothing
/// written. A pause its owner makes in Settings retires the card, so the row
/// is paused underneath the service to reach this answer.
#[tokio::test]
async fn a_press_on_a_routine_already_paused_or_gone_says_so() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    pause_underneath(desk.res(), &built).await;
    let (events, _guard) = capture_notify();

    assert_eq!(
        press(&desk.server, &owner, &format!("rt:ok:{token}")).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_ALREADY_PAUSED, &[TITLE]),
        "bug: a Pause on a routine already paused was not answered so"
    );
    assert!(
        named(&events, "routine.paused").is_empty()
            && named(&events, "routine.accepted").is_empty(),
        "bug: a Pause on a paused routine was reported as one"
    );
}

/// A card that expired, pressed after a later offer was made for the same
/// routine: the press is answered as expired, and the later offer, which
/// waits on a card of its own, is neither closed nor reported as lapsed.
#[tokio::test]
async fn a_late_press_on_an_old_card_leaves_a_later_offer_waiting() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let old = desk.drawn(&owner).await;
    let_lapse(&desk.server, &old).await;
    // The routine's second offer, as a later firing makes one: its card
    // parked, and the offer noted on the routine.
    let routine = stored(desk.res(), &built)
        .await
        .expect("test setup bug: the routine is gone");
    ClosingCard::park(&desk.res().common.repos, &routine, Timestamp::now())
        .await
        .unwrap();
    let second = review_of(desk.res(), &built).await.offered(day(8, 7));
    set_review(desk.res(), &built, second).await;
    let (events, _guard) = capture_notify();

    assert_eq!(
        press(&desk.server, &owner, &format!("rt:no:{old}")).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_EXPIRED, &[]),
        "bug: a press on the expired card was not answered as expired"
    );
    assert!(
        named(&events, "routine.declined").is_empty(),
        "bug: the offer still waiting was reported as lapsed by a press on an older card"
    );
    assert_eq!(
        (
            review_of(desk.res(), &built).await,
            second.open,
            second.offers
        ),
        (second, true, 2),
        "bug: a press on an older card closed or kept the offer still waiting"
    );
    assert_eq!(
        cards_waiting(desk.res(), owner.user, built.tenant_id).await,
        1,
        "bug: the later offer's card no longer waits"
    );
}

// ── A change made in Settings while a card waits ───────────────────────────

/// What its owner does to the routine from Settings, through the service
/// the REST routes call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InSettings {
    Edit,
    Pause,
    Delete,
}

impl InSettings {
    /// The event Settings reports the change with.
    const fn event(self) -> &'static str {
        match self {
            Self::Edit => "routine.modified",
            Self::Pause => "routine.paused",
            Self::Delete => "routine.deleted",
        }
    }
}

/// Apply `change` to `routine` as its owner's Settings do.
async fn in_settings(res: &ServerContext, who: &Person, routine: &Routine, change: &Change) {
    let repos = &res.common.repos;
    let owner = Owner::resolve(repos, who.user, who.tenant).await.unwrap();
    let written = user_routines::change(
        repos,
        None,
        owner,
        routine.id,
        change,
        ChangeOrigin::Dravr,
        day(0, 9),
    )
    .await
    .unwrap();
    assert!(
        matches!(written, Written::Done(_)),
        "test setup bug: the change from Settings was not applied: {written:?}"
    );
}

/// Every button of the card `token`, pressed by `who`: each line answered.
async fn press_all(desk: &CardDesk, who: &Person, token: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for choice in ["ok", "no", "rm"] {
        lines.push(press(&desk.server, who, &format!("rt:{choice}:{token}")).await);
    }
    lines
}

/// Phil's ruling of 2026-12-01: a change made in Settings while a change
/// card waits retires that card, as a redraft through the agent does. The
/// card then answers that it was already answered, Delete included, and the
/// change is reported once, by Settings.
#[tokio::test]
async fn a_settings_edit_pause_or_delete_retires_the_waiting_card() {
    for change in [InSettings::Edit, InSettings::Pause, InSettings::Delete] {
        let desk = card_desk().await;
        let owner = desk.owner().clone();
        let built = desk.unanswered(&owner, TITLE).await;
        let token = desk.drawn(&owner).await;
        let res = desk.res();
        let (events, _guard) = capture_notify();

        match change {
            InSettings::Edit => {
                let renamed = Change {
                    title: Some("Morning legs".to_owned()),
                    ..Change::default()
                };
                in_settings(res, &owner, &built, &renamed).await;
            }
            InSettings::Pause => {
                let paused = Change {
                    paused: Some(true),
                    ..Change::default()
                };
                in_settings(res, &owner, &built, &paused).await;
            }
            InSettings::Delete => {
                let repos = &res.common.repos;
                let whose = Owner::resolve(repos, owner.user, owner.tenant)
                    .await
                    .unwrap();
                let removed = user_routines::remove(repos, whose, built.id, ChangeOrigin::Dravr)
                    .await
                    .unwrap();
                assert_eq!(removed, user_routines::Removed::Deleted);
            }
        }

        assert_eq!(
            cards_waiting(res, owner.user, built.tenant_id).await,
            0,
            "bug: the change card still waits after {change:?} in Settings"
        );
        let as_settings_left_it = stored(res, &built).await;
        let gone = rendered(KEY_ROUTINES_CARD_GONE, &[]);
        assert_eq!(
            press_all(&desk, &owner, &token).await,
            [gone.clone(), gone.clone(), gone],
            "bug: the card still answers after {change:?} in Settings"
        );
        assert_eq!(
            stored(res, &built).await,
            as_settings_left_it,
            "bug: a press on the retired card changed the routine after {change:?} in Settings"
        );
        match (change, &as_settings_left_it) {
            (InSettings::Delete, None) => {}
            (InSettings::Edit, Some(routine)) => {
                let custom = routine.custom.as_ref().unwrap();
                assert_eq!(
                    (routine.state, custom.title.as_str(), custom.review.keep),
                    (RoutineState::Active, "Morning legs", false),
                    "bug: the retired card's Pause, Keep or Delete acted on the edited routine"
                );
                assert!(!custom.review.open, "bug: the retired offer still waits");
            }
            (InSettings::Pause, Some(routine)) => {
                assert_eq!(routine.state, RoutineState::Paused);
            }
            other => panic!("bug: the routine is not as Settings left it: {other:?}"),
        }
        // The offer's outcome is counted once, by the event Settings emits:
        // the retirement and the dead presses report nothing of their own.
        assert_eq!(
            named(&events, change.event()).len(),
            1,
            "bug: {change:?} in Settings was not reported exactly once"
        );
        for offer_event in ["routine.accepted", "routine.declined", "routine.edited"] {
            assert!(
                named(&events, offer_event).is_empty(),
                "bug: retiring the card on {change:?} in Settings also emitted {offer_event}"
            );
        }
    }
}

/// A card can wait on a routine that is paused only if something paused it
/// without telling the card: here the row is paused underneath the service.
/// Resuming it from Settings retires the card like any other change.
#[tokio::test]
async fn a_settings_resume_retires_the_waiting_card() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let built = desk.unanswered(&owner, TITLE).await;
    let token = desk.drawn(&owner).await;
    let res = desk.res();
    pause_underneath(res, &built).await;
    assert_eq!(
        cards_waiting(res, owner.user, built.tenant_id).await,
        1,
        "test setup bug: pausing the row underneath the service retired the card"
    );

    let resume = Change {
        paused: Some(false),
        ..Change::default()
    };
    in_settings(res, &owner, &built, &resume).await;

    let gone = rendered(KEY_ROUTINES_CARD_GONE, &[]);
    assert_eq!(
        press_all(&desk, &owner, &token).await,
        [gone.clone(), gone.clone(), gone],
        "bug: the card still answers after a resume in Settings"
    );
    let after = stored(res, &built)
        .await
        .expect("bug: a retired card deleted the routine");
    assert_eq!(
        (after.state, after.custom.unwrap().review.keep),
        (RoutineState::Active, false),
        "bug: a press on the retired card paused or kept the resumed routine"
    );
}

/// Retiring the card gives nothing back: it was shown, so the week's one
/// offer stays spent, and another routine of the same person waits its week.
#[tokio::test]
async fn a_card_retired_from_settings_keeps_the_week_spent() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let first = desk.unanswered(&owner, "Legs").await;
    let second = desk.unanswered(&owner, "Sleep").await;
    assert_eq!(
        desk.fire(0).await.len(),
        2,
        "test setup bug: both routines did not fire"
    );
    let res = desk.res();
    let offered_first = review_of(res, &first).await.open;
    let (offered, other) = if offered_first {
        (&first, &second)
    } else {
        (&second, &first)
    };
    assert!(
        review_of(res, offered).await.open && review_of(res, other).await.is_untouched(),
        "test setup bug: day zero did not offer exactly one of the two routines"
    );

    let paused = Change {
        paused: Some(true),
        ..Change::default()
    };
    in_settings(res, &owner, offered, &paused).await;
    assert_eq!(cards_waiting(res, owner.user, owner.tenant).await, 0);

    // The other routine is due an offer every day; none comes within the week.
    let before = desk.posts(&owner).await.len();
    for on in 1..=7 {
        desk.fire(on).await;
    }
    let week = desk.posts(&owner).await;
    assert!(
        week.len() - before >= 7,
        "test setup bug: the other routine did not post through the week"
    );
    assert_eq!(
        week[before..].iter().filter_map(Post::token).count(),
        0,
        "bug: retiring a card from Settings gave the week's offer back"
    );
    desk.fire(8).await;
    assert!(
        desk.posts(&owner).await[week.len()..]
            .iter()
            .any(|post| post.token().is_some()),
        "test setup bug: the other routine was never due, so the week proved nothing"
    );
}

/// Two cards wait for one person, about two routines. A change in Settings
/// to one routine retires its card alone.
#[tokio::test]
async fn a_settings_change_leaves_another_routines_card_waiting() {
    let desk = card_desk().await;
    let owner = desk.owner().clone();
    let first = desk.unanswered(&owner, "Legs").await;
    let second = desk.unanswered(&owner, "Sleep").await;
    desk.fire(0).await;
    let res = desk.res();
    let (early, late) = if review_of(res, &first).await.open {
        (&first, &second)
    } else {
        (&second, &first)
    };
    let early_card = desk
        .posts(&owner)
        .await
        .iter()
        .find_map(Post::token)
        .expect("test setup bug: day zero drew no card");
    // The first routine is offered out, so the next free week goes to the
    // other; its day-zero card stays parked, for the wall clock's seven days.
    let offered_out = Review {
        offers: 3,
        ..review_of(res, early).await
    };
    set_review(res, early, offered_out).await;
    let before = desk.posts(&owner).await.len();
    for on in 1..=8 {
        desk.fire(on).await;
    }
    let late_card = desk.posts(&owner).await[before..]
        .iter()
        .find_map(Post::token)
        .expect("test setup bug: the second routine was never offered");
    assert_eq!(
        cards_waiting(res, owner.user, owner.tenant).await,
        2,
        "test setup bug: two cards do not wait"
    );

    let renamed = Change {
        title: Some("Renamed".to_owned()),
        ..Change::default()
    };
    in_settings(res, &owner, late, &renamed).await;

    assert_eq!(
        cards_waiting(res, owner.user, owner.tenant).await,
        1,
        "bug: a change to one routine did not retire exactly its own card"
    );
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:rm:{late_card}")).await,
        rendered(KEY_ROUTINES_CARD_GONE, &[]),
        "bug: the changed routine's card still deletes"
    );
    assert!(
        stored(res, late).await.is_some(),
        "bug: a retired card deleted its routine"
    );
    let early_title = if early.id == first.id {
        "Legs"
    } else {
        "Sleep"
    };
    assert_eq!(
        press(&desk.server, &owner, &format!("rt:rm:{early_card}")).await,
        rendered(KEY_ROUTINES_CHANGE_CARD_DELETED, &[early_title]),
        "bug: a change to one routine retired the card of another"
    );
    assert!(stored(res, early).await.is_none());
}

// ── A change made over MCP while a card waits (carnet#1794) ────────────────

/// A pause and a delete made by an AI tool the owner connected go through the
/// service Settings calls, so they retire a waiting change card the same way:
/// its buttons then answer that it was already answered, and the change is
/// reported once, naming where it came from.
#[cfg(feature = "tools-groups")]
#[tokio::test]
async fn a_pause_or_a_delete_over_mcp_retires_the_waiting_card() {
    use pierre_core::transport::Transport;
    use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
    use serde_json::json;

    use crate::common::delegated_test_token_for_tenant;
    use crate::routine_mcp_test::call;

    for (tool, state, event) in [
        ("set_routine_state", Some("paused"), "routine.paused"),
        ("delete_routine", None, "routine.deleted"),
    ] {
        let desk = card_desk().await;
        let owner = desk.owner().clone();
        let built = desk.unanswered(&owner, TITLE).await;
        let token = desk.drawn(&owner).await;
        let res = &desk.server.res;
        assert_eq!(
            cards_waiting(res, owner.user, built.tenant_id).await,
            1,
            "test setup bug: no change card waits"
        );
        let app = ProviderToolRouter::build_http_app(res);
        let grant = format!(
            "Bearer {}",
            delegated_test_token_for_tenant(res, owner.user, Some(owner.tenant.to_string()))
        );
        let (events, _guard) = capture_notify();

        let mut arguments = json!({ "routine_id": built.id });
        if let Some(state) = state {
            arguments["state"] = json!(state);
        }
        let answered = call(&app, &grant, tool, arguments).await;
        assert_eq!(
            answered["result"]["isError"], false,
            "test setup bug: {tool} was refused: {answered}"
        );

        assert_eq!(
            cards_waiting(res, owner.user, built.tenant_id).await,
            0,
            "bug: the change card still waits after {tool} over MCP"
        );
        let as_the_tool_left_it = stored(res, &built).await;
        let gone = rendered(KEY_ROUTINES_CARD_GONE, &[]);
        assert_eq!(
            press_all(&desk, &owner, &token).await,
            [gone.clone(), gone.clone(), gone],
            "bug: the card still answers after {tool} over MCP"
        );
        assert_eq!(
            stored(res, &built).await,
            as_the_tool_left_it,
            "bug: a press on the retired card changed the routine after {tool} over MCP"
        );
        assert_eq!(
            as_the_tool_left_it.map(|routine| routine.state),
            state.map(|_| RoutineState::Paused),
            "bug: {tool} over MCP did not leave the routine paused, or gone"
        );
        let reported = named(&events, event);
        assert_eq!(
            reported
                .iter()
                .map(|reported| reported.field("via").to_owned())
                .collect::<Vec<_>>(),
            [Transport::McpHttp.as_str()],
            "bug: {tool} over MCP was not reported exactly once, naming MCP"
        );
        for offer_event in ["routine.accepted", "routine.declined", "routine.edited"] {
            assert!(
                named(&events, offer_event).is_empty(),
                "bug: retiring the card on {tool} over MCP also emitted {offer_event}"
            );
        }
    }
}
