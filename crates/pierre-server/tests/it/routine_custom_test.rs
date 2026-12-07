// ABOUTME: A routine built with the agent on the engine: its stored instruction run read-only, once a day, under the gates
// ABOUTME: Pins the question exemption's flag, the silent run recorded as empty, the first slot, and push on or off

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1793: the engine runs a routine its owner built.
//!
//! Routines are created the way a confirmed card creates them, through
//! `user_routines::create`, then the engine is driven wake by wake
//! (`routine_harness`). The post itself is the recording fake: whether a real
//! reply is stored is the pipeline's rule, pinned beside it.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::ReplyAdmission;
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT, KEY_ROUTINES_SILENCE_REMINDER,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    CustomDraft, PostPurpose, Routine, RoutineScope, RunOutcome, TenantId, Weekdays,
    SUPPORTED_LOCALES,
};
use pierre_mcp_server::services::platform_post::{PostAccess, PostSurface};
use pierre_mcp_server::services::routine_engine::{HoldReason, WakeOutcome, ATHLETE_DAILY_CAP};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_services::user_routines::{self, About, Owner, RoutineScheduler, Written};
use uuid::Uuid;

use crate::check_in_post_test::{
    asked_for, at, athlete, channel_dm, choose_the_app_door, fixture, Fixture, TELEGRAM_DM,
};
use crate::messaging_fixtures::seed_user;
use crate::recording_post::RecordingPost;
use crate::routine_engine_test::wrote;

/// The wrapper a routine's instruction runs inside, registered whatever the
/// pinned catalogue words it as.
const WRAPPER: &str = "Run my routine now: «{0}»";

const LEGS: &str = "Ask me how my legs feel before I look at the plan.";
const HRV: &str = "Warn me if my HRV dropped this week.";

/// The engine's fixture, with the routine wrapper in every language.
async fn desk(post: RecordingPost) -> Fixture {
    let fx = fixture(post).await;
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_ROUTINE_CUSTOM_PROMPT,
            locale,
            WRAPPER.to_owned(),
            String::new(),
        );
    }
    fx
}

/// What a routine is asked to be.
struct Asked<'a> {
    hour: u32,
    instruction: &'a str,
    asks: bool,
    push: bool,
}

/// A daily routine at `hour` running `instruction`, pushing its owner.
const fn daily(hour: u32, instruction: &str) -> Asked<'_> {
    Asked {
        hour,
        instruction,
        asks: false,
        push: true,
    }
}

/// Confirm a routine for `user_id` at `now`, as its card does: created
/// through the service, its first wake queued on the engine.
async fn confirm(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    asked: Asked<'_>,
    now: Timestamp,
) -> Routine {
    let repos = &fx.resources.common.repos;
    let draft = CustomDraft::try_new(
        Weekdays::EVERY_DAY,
        asked.hour,
        asked.instruction,
        Some("My routine"),
        RoutineScope::Me,
        asked.asks,
    )
    .expect("bug: a valid routine was refused")
    .pushing(asked.push);
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    let scheduler: &dyn RoutineScheduler = &fx.engine;
    match user_routines::create(repos, Some(scheduler), owner, &draft, About::Me, now)
        .await
        .unwrap()
    {
        Written::Done(routine) => *routine,
        other => panic!("bug: a routine under the limit was not created: {other:?}"),
    }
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

fn outcomes(delivered: &[(Wake, WakeOutcome)]) -> Vec<WakeOutcome> {
    delivered.iter().map(|(_, outcome)| *outcome).collect()
}

/// The plan's proof that a routine's turn cannot act: it runs on the
/// read-only grant, on the instruction its owner agreed, inside the wrapper.
#[tokio::test]
async fn a_custom_routine_runs_its_stored_instruction_on_a_read_only_turn() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let routine = confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;

    let delivered = fx.run_to(at(0, 8, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the routine did not post once in its owner's app thread"
    );
    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "bug: one firing ran other than one turn");
    assert_eq!(
        asked[0].access,
        PostAccess::SuggestOnly,
        "bug: a routine's turn ran with a grant that can write"
    );
    assert_eq!(
        asked[0].prompt,
        WRAPPER.replace("{0}", HRV),
        "bug: the turn did not run the stored instruction inside the wrapper"
    );
    assert_eq!(
        asked[0].admission,
        ReplyAdmission::Grounded,
        "bug: a routine that asks nothing was admitted as a question"
    );
    assert_eq!(
        asked[0].tenant_id, routine.tenant_id,
        "bug: the turn ran outside the routine's own tenant"
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Posted),
        "bug: the firing's run was not recorded as posted"
    );
}

/// A routine built to ask a question reads nothing to ask it: it runs for an
/// owner with no data, admitted as their question. One that asks nothing is
/// not run for them at all.
#[tokio::test]
async fn a_question_routine_runs_with_no_data_and_any_other_does_not() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = seed_user(&fx.resources.agent.database).await;
    let question = Asked {
        asks: true,
        ..daily(7, LEGS)
    };
    confirm(&fx, user_id, tenant_id, question, at(0, 0, 0)).await;
    let detector = confirm(&fx, user_id, tenant_id, daily(9, HRV), at(0, 0, 0)).await;

    let delivered = fx.run_to(at(0, 10, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [
            WakeOutcome::Posted(PostSurface::InApp),
            WakeOutcome::Skipped
        ],
        "bug: the question did not post, or the detector ran with nothing to read"
    );
    let asked = asked_for(&fx, user_id);
    assert_eq!(
        asked.len(),
        1,
        "bug: a model call was spent on a routine that could not ground"
    );
    assert_eq!(
        asked[0].admission,
        ReplyAdmission::OwnersQuestion,
        "bug: a routine built to ask a question was held to the grounding rule alone"
    );
    assert_eq!(
        last_outcome(&fx, &detector).await,
        Some(RunOutcome::Skipped),
        "bug: the routine with nothing to read recorded no skipped run"
    );
}

#[tokio::test]
async fn a_custom_routine_posts_once_a_local_day_however_many_wakes_arrive() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;
    let replica = fx.replica();
    let wake = fx
        .wakes
        .take_due(at(0, 7, 0))
        .expect("bug: confirming the routine queued no wake");

    let (first, second) = tokio::join!(
        fx.engine.handle(wake, at(0, 7, 0)),
        replica.handle(wake, at(0, 7, 0))
    );
    first.unwrap();
    second.unwrap();
    let again = fx.engine.handle(wake, at(0, 7, 20)).await.unwrap();

    assert_eq!(
        again,
        WakeOutcome::Stale,
        "bug: a wake delivered again after the routine moved on ran something"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: one slot ran more than one turn across deliveries and replicas"
    );
    fx.run_to(at(1, 8, 0)).await;
    assert_eq!(
        asked_for(&fx, user_id).len(),
        2,
        "bug: the next day's firing is not owed"
    );
}

#[tokio::test]
async fn a_withheld_custom_routine_records_a_run_the_list_can_show() {
    let fx = desk(RecordingPost::posting(false)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let routine = confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;

    let delivered = fx.run_to(at(0, 9, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Withheld(PostSurface::InApp)],
        "bug: a withheld reply was retried or reported as something else"
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Withheld),
        "bug: a withheld firing left no run for the list to show"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: a withheld firing cost more than one model call that day"
    );
}

/// "Warn me if my HRV drops" on a morning it did not: the turn answers the
/// canonical sentence, nothing is posted, and the run says it ran and found
/// nothing, without using one of the day's capped posts.
#[tokio::test]
async fn a_routine_with_nothing_to_report_stays_silent_and_records_an_empty_run() {
    let fx = desk(RecordingPost::silent()).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let routine = confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;

    let delivered = fx.run_to(at(0, 9, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Empty],
        "bug: a routine with nothing to report did not end its slot as empty"
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Empty),
        "bug: a silent firing was not recorded as having found nothing"
    );
    let midnight = at(0, 0, 0);
    let landed = fx
        .resources
        .common
        .repos
        .platform_post_claims
        .platform_posts_landed_since(tenant_id, user_id, midnight)
        .await
        .unwrap();
    assert_eq!(
        landed, 0,
        "bug: a silent firing counted toward the day's cap of unprompted posts"
    );
}

#[tokio::test]
async fn a_custom_routine_over_the_daily_cap_is_held_without_a_model_call() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let routine = confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;
    let claims = &fx.resources.common.repos.platform_post_claims;
    for ride in 0..ATHLETE_DAILY_CAP {
        let subject = format!("strava:{ride}");
        let landed = at(0, 6, 0) + Elapsed::minutes(i64::from(ride));
        let purpose = PostPurpose::ActivityLanded.as_str();
        let lease = claims
            .claim_platform_post_once(tenant_id, user_id, purpose, &subject, landed, landed)
            .await
            .unwrap()
            .expect("bug: a fresh claim was refused");
        claims
            .mark_platform_post_posted(tenant_id, user_id, purpose, &subject, &lease, landed)
            .await
            .unwrap();
    }

    let delivered = fx.run_to(at(0, 9, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Held(HoldReason::DailyCap)],
        "bug: a routine past its owner's daily cap was not held"
    );
    assert!(
        asked_for(&fx, user_id).is_empty(),
        "bug: a held routine still ran a turn"
    );
    assert_eq!(
        last_outcome(&fx, &routine).await,
        Some(RunOutcome::Held),
        "bug: a held firing left no run for the list to show"
    );
}

/// carnet#2020: a routine its owner asked for goes on through their second
/// silent week, the first post of it preceded by the reminder that it will
/// pause, said once; after two silent weeks it is held. Their next word ends
/// the spell, and the next spell is reminded in its own second week.
#[tokio::test]
async fn a_silent_owners_routine_reminds_them_once_then_pauses_after_two_weeks() {
    const REMINDER: &str = "Your routines pause in a week unless you reply.";
    let fx = desk(RecordingPost::posting(true)).await;
    for locale in SUPPORTED_LOCALES {
        fx.resources.mcp.messaging_strings_registry.update(
            KEY_ROUTINES_SILENCE_REMINDER,
            locale,
            REMINDER.to_owned(),
            String::new(),
        );
    }
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;
    // They last wrote Monday 06:00: day 7's 07:00 post is the first of the
    // second silent week, and day 14's is past two.
    wrote(&fx, user_id, tenant_id, at(0, 6, 0)).await;

    let delivered = fx.run_to(at(14, 8, 0)).await;

    assert_eq!(
        asked_for(&fx, user_id).len(),
        14,
        "bug: a routine its owner asked for stopped inside their second silent week: {delivered:?}"
    );
    assert_eq!(
        outcomes(&delivered).last(),
        Some(&WakeOutcome::Held(HoldReason::SilentTwoWeeks)),
        "bug: a routine went on after two silent weeks"
    );
    let reminded = fx
        .resources
        .common
        .repos
        .platform_post_claims
        .platform_post_posted_at(tenant_id, user_id, PostPurpose::SilenceReminder.as_str())
        .await
        .unwrap();
    assert_eq!(
        reminded,
        Some(at(7, 7, 0)),
        "bug: the reminder was not said with the second week's first post, or was said again later"
    );

    // They write again on day 15 at 06:00: day 22's 07:00 post is the first
    // of the new spell's second silent week.
    wrote(&fx, user_id, tenant_id, at(15, 6, 0)).await;
    fx.run_to(at(22, 8, 0)).await;
    let reminded_again = fx
        .resources
        .common
        .repos
        .platform_post_claims
        .platform_post_posted_at(tenant_id, user_id, PostPurpose::SilenceReminder.as_str())
        .await
        .unwrap();
    assert_eq!(
        reminded_again,
        Some(at(22, 7, 0)),
        "bug: a silent spell begun after the owner wrote again was not reminded in its second week"
    );
}

/// "Every day at 07:00", confirmed at 07:30: the first slot is the first one
/// strictly after the confirmation, never that same morning's.
#[tokio::test]
async fn a_routine_confirmed_after_its_hour_first_fires_the_next_day() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let routine = confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 7, 30)).await;

    assert_eq!(
        (routine.next_slot, routine.next_fire),
        (Some(at(1, 7, 0)), Some(at(1, 7, 0))),
        "bug: a routine confirmed after its hour is not scheduled for the next morning"
    );
    let queued = fx.wakes.queued();
    assert_eq!(
        queued,
        [Wake::routine(tenant_id.as_uuid(), routine.id, at(1, 7, 0))],
        "bug: confirming a routine did not queue exactly its first wake"
    );
    assert!(
        fx.run_to(at(0, 23, 59)).await.is_empty(),
        "bug: the routine fired on the day it was confirmed, after its hour"
    );
    let next_morning = fx.run_to(at(1, 8, 0)).await;
    assert_eq!(
        outcomes(&next_morning),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the routine did not fire the morning after it was confirmed"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: the routine's first firing ran other than once"
    );
}

/// carnet#1947: a routine built with the agent goes to the DM its owner can
/// be written on, as every routine's post does.
#[tokio::test]
async fn a_custom_routine_goes_to_the_open_dm() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let dm = channel_dm(&fx, user_id, tenant_id, TELEGRAM_DM, at(0, 5, 0)).await;
    confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;

    let delivered = fx.run_to(at(0, 8, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Posted(PostSurface::Channel(
            ChannelType::Telegram
        ))],
        "bug: the routine did not post on its owner's open DM"
    );
    let asked = asked_for(&fx, user_id);
    assert_eq!(asked[0].conversation_id, dm, "the DM's own thread");
}

/// carnet#1947: the door decides for every routine, not only the check-in:
/// an owner whose door is the app gets a routine built with the agent there,
/// though a DM is open.
#[tokio::test]
async fn the_app_door_keeps_a_custom_routine_off_an_open_dm() {
    let fx = desk(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = athlete(&fx, None, None).await;
    let dm = channel_dm(&fx, user_id, tenant_id, TELEGRAM_DM, at(0, 5, 0)).await;
    choose_the_app_door(&fx, user_id, tenant_id).await;
    confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;

    let delivered = fx.run_to(at(0, 8, 0)).await;

    assert_eq!(
        outcomes(&delivered),
        [WakeOutcome::Posted(PostSurface::InApp)],
        "bug: the app door let a routine's post onto the chat"
    );
    let asked = asked_for(&fx, user_id);
    assert_ne!(asked[0].conversation_id, dm, "never the DM's thread");
    assert!(
        fx.channel.sent.lock().unwrap().is_empty(),
        "nothing goes out on the chat"
    );
}

/// The push half of delivery: compiled only where notifications are.
#[cfg(feature = "client-notifications")]
mod push {
    use std::time::Duration;

    use pierre_notifications::TenantId as NoticeTenantId;
    use tokio::time;

    use super::*;
    use crate::recording_post::REPLY;

    /// The notification type an agent's message raises: a persisted value,
    /// stored on every notification row.
    const AGENT_MESSAGE: &str = "coach_message";

    /// carnet#1948: a routine about its owner pushes what it says, its
    /// first line under the routine's own name, and not only that the agent
    /// wrote.
    #[tokio::test]
    async fn the_push_reads_as_the_post_under_the_routines_name() {
        let fx = desk(RecordingPost::posting(true)).await;
        let (user_id, tenant_id) = athlete(&fx, None, None).await;
        confirm(&fx, user_id, tenant_id, daily(7, HRV), at(0, 0, 0)).await;

        let delivered = fx.run_to(at(0, 8, 0)).await;
        assert_eq!(
            outcomes(&delivered),
            [WakeOutcome::Posted(PostSurface::InApp)],
            "bug: the routine did not land in the app"
        );
        let service = fx
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("bug: the test server booted without its notification service");
        let mut pushed = Vec::new();
        for _ in 0..40 {
            let (rows, _, _) = service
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
            pushed = rows
                .into_iter()
                .filter(|row| row.notification_type == AGENT_MESSAGE)
                .collect();
            if !pushed.is_empty() {
                break;
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(pushed.len(), 1, "bug: the routine did not push once");
        assert_eq!(
            (pushed[0].title.as_str(), pushed[0].body.as_str()),
            ("My routine", REPLY),
            "bug: the push does not read as the post under the routine's name"
        );
    }

    /// Two routines land in the app the same morning, the first with its
    /// push off: only the second pushes its owner's phone.
    #[tokio::test]
    async fn push_off_lands_in_the_app_without_a_push() {
        let fx = desk(RecordingPost::posting(true)).await;
        let (user_id, tenant_id) = athlete(&fx, None, None).await;
        let quiet = Asked {
            push: false,
            ..daily(7, HRV)
        };
        confirm(&fx, user_id, tenant_id, quiet, at(0, 0, 0)).await;
        confirm(&fx, user_id, tenant_id, daily(9, LEGS), at(0, 0, 0)).await;

        let delivered = fx.run_to(at(0, 10, 0)).await;
        assert_eq!(
            outcomes(&delivered),
            [
                WakeOutcome::Posted(PostSurface::InApp),
                WakeOutcome::Posted(PostSurface::InApp)
            ],
            "bug: both routines did not land in the app"
        );

        let service = fx
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("bug: the test server booted without its notification service");
        let mut pushed = 0;
        for _ in 0..40 {
            let (rows, _, _) = service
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
            pushed = rows
                .iter()
                .filter(|row| row.notification_type == AGENT_MESSAGE)
                .count();
            if pushed > 0 {
                // The first routine landed two hours of test clock earlier: a
                // push of its own would already be stored beside this one.
                time::sleep(Duration::from_millis(200)).await;
                let (rows, _, _) = service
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
                pushed = rows
                    .iter()
                    .filter(|row| row.notification_type == AGENT_MESSAGE)
                    .count();
                break;
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            pushed, 1,
            "bug: the routine with its push on did not push once, or the one with it off pushed"
        );
    }
}
