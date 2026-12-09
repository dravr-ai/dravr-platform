// ABOUTME: Routines an activity fires on the engine: a person's own after-activity routine, and the built-in landing reaction
// ABOUTME: Pins once per activity, the filter, the reaction standing down, the cap, the skip that is never queued, and the read-only turn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1795, carnet#1793: the event trigger.
//!
//! A landing is driven at the instant each test chooses
//! (`RoutineEngine::land`), on an engine whose wakes are queued in memory, so
//! a test can say that nothing was queued. Routines are created the way a
//! confirmed card creates them, through `user_routines::create`.
//!
//! The post is faked with two voices: one answers a routine's turn, the
//! other the built-in reaction's, told apart by the wrapper each prompt was
//! rendered from. Whether a real reply is stored is the pipeline's rule,
//! pinned in `platform_post_test`.
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::ToolOffer;
use pierre_config::activity_landed::{LandingDigest, DIGEST_KEY};
use pierre_config::admin_types::ConfigScope;
use pierre_contremaitre::messaging_strings::{
    KEY_PLATFORM_POST_ACTIVITY_LANDED_LIGHT_PROMPT, KEY_PLATFORM_POST_ROUTINE_EVENT_PROMPT,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    ActivityBuilder, ActivityFilter, AddMessageParams, CustomDraft, PostPurpose, ReactionChoice,
    Routine, RoutineKind, RoutineScope, RoutineState, RunOutcome, SportFamily, SportType, TenantId,
    SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::activity_landed_post::{Landed, SkipReason};
use pierre_mcp_server::services::platform_post::{
    PlatformPost, PlatformPostRequest, PostAccess, PostSurface, PostedReply, Unposted,
};
use pierre_mcp_server::services::routine_engine::{
    HoldReason, LandingReport, RoutineEngine, WakeOutcome, ATHLETE_DAILY_CAP,
};
use pierre_mcp_server::services::routine_waker::Wake;
use pierre_services::live_activities::LandedSession;
use pierre_services::personal_thread::find_personal_thread;
use pierre_services::user_routines::{self, About, Owner, RoutineScheduler, Written};
use serde_json::json;
use uuid::Uuid;

use crate::activity_landed_post_test::configure;
use crate::common;
use crate::messaging_fixtures::{seed_conversation, seed_user, CapturingChannel, FakeResolver};
use crate::recording_post::{Asked, RecordingPost};
use crate::routine_harness::QueuedWakes;

/// The reaction's instruction, registered whatever the pinned catalogue
/// words it as.
const REACTION: &str = "REACTION started {0}: {1}.";

/// The wrapper a routine's instruction runs inside when an activity fired it.
const WRAPPER: &str = "ROUTINE after {2} on {3}, started {1}: «{0}»";

const FUELLING: &str = "Tell me whether I fuelled enough for this ride.";

/// Two faked posts behind one seam: a routine's turn is answered by
/// `routine`, the built-in reaction's by `reaction`.
///
/// Mocked for the reason `RecordingPost` gives; the split lets one landing
/// have a routine stay silent and the reaction post.
struct Voices {
    routine: RecordingPost,
    reaction: RecordingPost,
}

#[async_trait]
impl PlatformPost for Voices {
    async fn post(&self, request: PlatformPostRequest<'_>) -> Result<PostedReply, Unposted> {
        if request.prompt.starts_with("ROUTINE") {
            self.routine.post(request).await
        } else {
            self.reaction.post(request).await
        }
    }
}

struct Desk {
    resources: Arc<ServerContext>,
    voices: Arc<Voices>,
    wakes: Arc<QueuedWakes>,
    engine: RoutineEngine,
}

/// A server whose catalogue carries both instructions, and an engine posting
/// through the two voices, its wakes queued in memory.
async fn desk(routine: RecordingPost, reaction: RecordingPost) -> Desk {
    let resources = common::create_test_server_resources().await.unwrap();
    for locale in SUPPORTED_LOCALES {
        for (key, text) in [
            (KEY_PLATFORM_POST_ACTIVITY_LANDED_LIGHT_PROMPT, REACTION),
            (KEY_PLATFORM_POST_ROUTINE_EVENT_PROMPT, WRAPPER),
        ] {
            resources.mcp.messaging_strings_registry.update(
                key,
                locale,
                text.to_owned(),
                String::new(),
            );
        }
    }
    let voices = Arc::new(Voices { routine, reaction });
    let wakes = Arc::new(QueuedWakes::default());
    let channel = Arc::new(CapturingChannel::for_channel(ChannelType::WhatsApp));
    let engine = RoutineEngine::new(
        Arc::downgrade(&resources),
        Arc::<Voices>::clone(&voices),
        Arc::new(FakeResolver::new(channel)),
        Arc::<QueuedWakes>::clone(&wakes),
    );
    Desk {
        resources,
        voices,
        wakes,
        engine,
    }
}

/// Both voices posting.
async fn posting_desk() -> Desk {
    desk(RecordingPost::posting(true), RecordingPost::posting(true)).await
}

impl Desk {
    /// Land `session` for `user_id` at `now`. The workout is stored first,
    /// as the live write that lands it stores it.
    async fn land(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        session: LandedSession,
        now: Timestamp,
    ) -> LandingReport {
        let repos = &self.resources.common.repos;
        let workout = ActivityBuilder::new(
            &session.activity_id,
            "Workout",
            session.sport.clone(),
            session.start,
            u64::try_from(session.moving.num_seconds()).unwrap_or(3_600),
            &session.provider,
        )
        .build();
        repos
            .activity_cache
            .upsert_activities(user_id, &tenant_id, &session.provider, &[workout])
            .await
            .unwrap();
        self.engine.land(user_id, tenant_id, session, now).await
    }

    /// An athlete in their own tenant with an in-app thread, the coach
    /// thread a post lands in. The athlete, their tenant and the thread's id.
    async fn athlete(&self) -> (Uuid, TenantId, String) {
        let db = &self.resources.agent.database;
        let (user_id, tenant_id) = seed_user(db).await;
        // A reaction to every workout: these tests pin what an activity
        // fires, not which workouts are key (carnet#2022).
        self.resources
            .common
            .repos
            .reaction_preferences
            .set_reactions(user_id, ReactionChoice::Every)
            .await
            .unwrap();
        let thread = seed_conversation(db, &user_id.to_string(), tenant_id).await;
        (user_id, tenant_id, thread)
    }

    /// Confirm a routine for `user_id` that runs `instruction` after each
    /// activity of `sport` the athlete moved `min_minutes` in, as its card
    /// does.
    async fn after(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        sport: Option<SportFamily>,
        min_minutes: Option<u32>,
    ) -> Routine {
        let repos = &self.resources.common.repos;
        let filter = ActivityFilter::try_new(sport, min_minutes)
            .expect("bug: a filter in range was refused");
        let draft = CustomDraft::try_after_activity(
            filter,
            FUELLING,
            Some("Fuelling check"),
            RoutineScope::Me,
            false,
        )
        .expect("bug: a valid routine was refused");
        let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
        let scheduler: &dyn RoutineScheduler = &self.engine;
        match user_routines::create(
            repos,
            Some(scheduler),
            owner,
            &draft,
            About::Me,
            Timestamp::now(),
        )
        .await
        .unwrap()
        {
            Written::Done(routine) => *routine,
            other => panic!("bug: a routine under the limit was not created: {other:?}"),
        }
    }

    /// The turns asked of the routine voice for `user_id`.
    fn routine_turns(&self, user_id: Uuid) -> Vec<Asked> {
        asked_of(&self.voices.routine, user_id)
    }

    /// The turns asked of the reaction voice for `user_id`.
    fn reaction_turns(&self, user_id: Uuid) -> Vec<Asked> {
        asked_of(&self.voices.reaction, user_id)
    }

    /// The outcome of `routine`'s latest run.
    async fn last_outcome(&self, routine: &Routine) -> Option<RunOutcome> {
        self.resources
            .common
            .repos
            .routine_runs
            .last_run(routine.tenant_id, routine.id)
            .await
            .unwrap()
            .map(|run| run.outcome)
    }

    /// The athlete's reaction routine, once a landing created it.
    async fn reaction_routine(&self, user_id: Uuid, tenant_id: TenantId) -> Option<Routine> {
        self.resources
            .common
            .repos
            .routines
            .builtin_routine(tenant_id, user_id, RoutineKind::ActivityLanded)
            .await
            .unwrap()
    }

    /// The athlete writes in `conversation` now.
    async fn writes(&self, user_id: Uuid, tenant_id: TenantId, conversation: &str) {
        let user = user_id.to_string();
        self.resources
            .common
            .repos
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: conversation,
                user_id: &user,
                role: "user",
                content: "How was my week?",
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
    }
}

fn asked_of(voice: &RecordingPost, user_id: Uuid) -> Vec<Asked> {
    voice
        .asked()
        .into_iter()
        .filter(|asked| asked.user_id == user_id)
        .collect()
}

/// A landing of `id` on strava: a workout of `sport` the athlete moved
/// `minutes` in, started an hour before `now` and found at `now`, in a store
/// that already held their data.
fn landed(id: &str, sport: SportType, minutes: i64, now: Timestamp) -> LandedSession {
    LandedSession {
        provider: "strava".to_owned(),
        activity_id: id.to_owned(),
        start: now - Elapsed::hours(1),
        sport,
        moving: Elapsed::minutes(minutes),
        first_in_store: false,
        found: now,
    }
}

/// Today at noon UTC, the clock of an athlete with no zone on file.
fn noon_today() -> Timestamp {
    Timestamp::now()
        .utc_date()
        .and_hms(12, 0, 0)
        .expect("noon is a time")
        .and_utc()
        .unwrap()
}

/// A ride that passes the routine's filter runs it once: the same ride
/// landing again runs no second turn, and the reaction the routine replaced
/// stays replaced.
#[tokio::test]
async fn a_ride_that_matches_fires_the_routine_once_however_often_it_lands() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, thread) = desk.athlete().await;
    let routine = desk
        .after(user_id, tenant_id, Some(SportFamily::Cycling), Some(90))
        .await;
    let now = Timestamp::now();
    let ride = landed("r1", SportType::Ride, 120, now);

    let first = desk.land(user_id, tenant_id, ride.clone(), now).await;
    let again = desk.land(user_id, tenant_id, ride, now).await;

    assert_eq!(
        first.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: a two-hour ride did not fire the routine about rides of ninety minutes"
    );
    assert_eq!(
        again.routines,
        [(routine.id, WakeOutcome::Skipped)],
        "bug: the same ride landing again fired the routine a second time"
    );
    let turns = desk.routine_turns(user_id);
    assert_eq!(turns.len(), 1, "bug: one ride ran other than one turn");
    assert!(
        turns[0]
            .prompt
            .starts_with("ROUTINE after r1 on strava, started ")
            && turns[0].prompt.ends_with(&format!(": «{FUELLING}»")),
        "bug: the turn did not run the stored instruction for the workout that landed: {}",
        turns[0].prompt
    );
    assert_eq!(
        (turns[0].conversation_id.as_str(), turns[0].access),
        (thread.as_str(), PostAccess::SuggestOnly),
        "bug: the routine did not run read-only in its owner's thread"
    );
    assert_eq!(
        again.reaction,
        Landed::Skipped(SkipReason::Superseded),
        "bug: a second landing of a ride the routine already answered let the reaction post"
    );
    assert!(
        desk.reaction_turns(user_id).is_empty(),
        "bug: the built-in reaction ran for a ride the athlete's routine posted for"
    );
    assert_eq!(
        desk.last_outcome(&routine).await,
        Some(RunOutcome::Posted),
        "bug: the firing's run is not recorded as posted, or the repeat overwrote it"
    );
}

/// An activity the filter leaves out runs nothing for the routine and
/// records nothing; the built-in reaction is untouched by it.
#[tokio::test]
async fn a_run_does_not_fire_a_routine_about_rides() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk
        .after(user_id, tenant_id, Some(SportFamily::Cycling), Some(90))
        .await;
    let now = Timestamp::now();

    let run = desk
        .land(
            user_id,
            tenant_id,
            landed("run1", SportType::Run, 120, now),
            now,
        )
        .await;
    let short = desk
        .land(
            user_id,
            tenant_id,
            landed("r2", SportType::Ride, 89, now),
            now,
        )
        .await;

    assert!(
        run.routines.is_empty() && short.routines.is_empty(),
        "bug: a run, or a ride one minute short, fired a routine about rides of ninety minutes"
    );
    assert!(
        desk.routine_turns(user_id).is_empty(),
        "bug: a model call was spent on an activity the filter leaves out"
    );
    assert_eq!(
        desk.last_outcome(&routine).await,
        None,
        "bug: an activity that did not fire the routine left a run on it"
    );
    assert!(
        matches!(run.reaction, Landed::Posted(..)),
        "bug: an activity no routine is about lost its built-in reaction: {:?}",
        run.reaction
    );
}

/// The ruling: a person's own routine that posts for an activity replaces
/// the built-in reaction for that activity. One post, not two.
#[tokio::test]
async fn a_routine_that_posts_replaces_the_built_in_reaction_for_that_ride() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    let now = Timestamp::now();

    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert_eq!(
        report.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: a routine about every activity did not post for a ride"
    );
    assert_eq!(
        report.reaction,
        Landed::Skipped(SkipReason::Superseded),
        "bug: the built-in reaction did not stand down for the athlete's own routine"
    );
    assert_eq!(
        (
            desk.routine_turns(user_id).len(),
            desk.reaction_turns(user_id).len()
        ),
        (1, 0),
        "bug: one ride posted other than once"
    );
    assert!(
        !report.sends_digest(),
        "bug: the athlete's own post for the ride left the per-session digest to go beside it"
    );
}

/// A routine whose turn has nothing to report posts nothing, so the reaction
/// runs under its own rules; the routine's run is recorded as empty.
#[tokio::test]
async fn a_routine_with_nothing_to_report_leaves_the_built_in_reaction_to_post() {
    let desk = desk(RecordingPost::silent(), RecordingPost::posting(true)).await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    let now = Timestamp::now();

    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert_eq!(
        report.routines,
        [(routine.id, WakeOutcome::Empty)],
        "bug: a routine with nothing to report is not recorded as empty"
    );
    assert!(
        matches!(report.reaction, Landed::Posted(PostSurface::InApp, _)),
        "bug: a silent routine took the built-in reaction with it: {:?}",
        report.reaction
    );
    assert_eq!(
        desk.reaction_turns(user_id).len(),
        1,
        "bug: the reaction did not run once"
    );
    assert_eq!(
        desk.last_outcome(&routine).await,
        Some(RunOutcome::Empty),
        "bug: a silent firing left no empty run for the list to show"
    );
}

/// A person's routine shares the day's cap of unprompted posts; the
/// reaction, whose frequency is the admin's setting, is exempt from it.
#[tokio::test]
async fn an_event_routine_past_the_daily_cap_is_held_and_the_reaction_still_posts() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    let now = noon_today();
    let claims = &desk.resources.common.repos.platform_post_claims;
    for post in 0..ATHLETE_DAILY_CAP {
        // A day's cap of posts already landed this morning, under subjects of
        // their own.
        let subject = format!("earlier:{post}");
        let at = now - Elapsed::hours(3) + Elapsed::minutes(i64::from(post));
        let purpose = PostPurpose::Routine.as_str();
        let lease = claims
            .claim_platform_post_once(tenant_id, user_id, purpose, &subject, at, at)
            .await
            .unwrap()
            .expect("bug: a fresh claim was refused");
        claims
            .mark_platform_post_posted(tenant_id, user_id, purpose, &subject, &lease, at)
            .await
            .unwrap();
    }

    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert_eq!(
        report.routines,
        [(routine.id, WakeOutcome::Held(HoldReason::DailyCap))],
        "bug: a routine past its owner's daily cap was not held"
    );
    assert!(
        desk.routine_turns(user_id).is_empty(),
        "bug: a held routine still ran a turn"
    );
    assert!(
        matches!(report.reaction, Landed::Posted(..)),
        "bug: the daily cap held the built-in reaction, which is exempt from it: {:?}",
        report.reaction
    );
    assert_eq!(
        desk.last_outcome(&routine).await,
        Some(RunOutcome::Held),
        "bug: a held firing left no run for the list to show"
    );
}

/// A post of `purpose` claimed for the athlete at `at`, and marked posted
/// there when `posted`: one still under way otherwise.
async fn seed_post(
    desk: &Desk,
    (user_id, tenant_id): (Uuid, TenantId),
    purpose: PostPurpose,
    at: Timestamp,
    posted: bool,
) {
    let claims = &desk.resources.common.repos.platform_post_claims;
    let subject = format!("seeded:{}", at.epoch_millis());
    let lease = claims
        .claim_platform_post_once(tenant_id, user_id, purpose.as_str(), &subject, at, at)
        .await
        .unwrap()
        .expect("bug: a fresh claim was refused");
    if posted {
        assert!(
            claims
                .mark_platform_post_posted(
                    tenant_id,
                    user_id,
                    purpose.as_str(),
                    &subject,
                    &lease,
                    at
                )
                .await
                .unwrap(),
            "bug: a fresh claim could not be marked posted"
        );
    }
}

/// carnet#1998: a post whose own fetch found the workout read it already,
/// so the reaction is skipped rather than saying it again. On 2026-12-04 the
/// check-in was claimed at 08:00:00, its fetch found the run at 08:00:03 and
/// the reaction posted four seconds after the check-in. A post claimed after
/// the workout was found covers it too, and a post still under way covers it
/// just the same: the reaction can land while that turn runs.
#[tokio::test]
async fn a_post_that_read_the_workout_swallows_its_reaction() {
    let desk = posting_desk().await;
    let now = noon_today();
    // Found 21 s before the landing runs, as Cloud Tasks delivered it.
    let found = now - Elapsed::seconds(21);
    for (claimed, posted) in [
        (found - Elapsed::seconds(3), true),
        (found - Elapsed::seconds(3), false),
        (found + Elapsed::seconds(5), true),
    ] {
        let (user_id, tenant_id, _) = desk.athlete().await;
        // Started an hour ago, 45 minutes moving: it ended a quarter of an hour ago.
        let session = LandedSession {
            found,
            ..landed("covered", SportType::Run, 45, now)
        };
        seed_post(
            &desk,
            (user_id, tenant_id),
            PostPurpose::CheckIn,
            claimed,
            posted,
        )
        .await;

        let report = desk.land(user_id, tenant_id, session, now).await;

        assert_eq!(
            report.reaction,
            Landed::Skipped(SkipReason::Covered),
            "bug: a check-in that read the run did not swallow its reaction (claimed {claimed}, posted: {posted})"
        );
        assert!(
            desk.reaction_turns(user_id).is_empty(),
            "bug: the covered reaction still ran a turn (claimed {claimed}, posted: {posted})"
        );
    }
}

/// carnet#1998: a post that could not read the workout leaves its reaction.
/// One claimed minutes before the workout was found ran before it synced,
/// one claimed before it ended ran while the athlete was still out, a science
/// note rides a reply, a private answer answers a question the athlete asked
/// (carnet#2048), and another workout's reaction is about that workout.
#[tokio::test]
async fn a_post_that_could_not_read_the_workout_leaves_its_reaction() {
    let desk = posting_desk().await;
    let now = noon_today();
    // Each run started an hour ago and was found now; its moving minutes say
    // when it ended.
    for (moving, purpose, claimed, why) in [
        // Ended thirteen minutes ago; the check-in ran before the watch synced.
        (
            47,
            PostPurpose::CheckIn,
            now - Elapsed::minutes(8),
            "a check-in claimed after the run ended, but before it synced",
        ),
        // Ended five minutes ago.
        (
            55,
            PostPurpose::CheckIn,
            now - Elapsed::minutes(10),
            "a check-in claimed before the run ended",
        ),
        (
            20,
            PostPurpose::ScienceNote,
            now - Elapsed::seconds(24),
            "a science note claimed moments ago",
        ),
        (
            20,
            PostPurpose::AnswerPrivately,
            now - Elapsed::seconds(24),
            "a private answer claimed moments ago",
        ),
        (
            20,
            PostPurpose::ActivityLanded,
            now - Elapsed::seconds(24),
            "another workout's reaction claimed moments ago",
        ),
    ] {
        let (user_id, tenant_id, _) = desk.athlete().await;
        seed_post(&desk, (user_id, tenant_id), purpose, claimed, true).await;

        let report = desk
            .land(
                user_id,
                tenant_id,
                landed("late", SportType::Run, moving, now),
                now,
            )
            .await;

        assert!(
            matches!(report.reaction, Landed::Posted(..)),
            "bug: {why} swallowed the reaction: {:?}",
            report.reaction
        );
    }
}

/// An athlete who wrote where the post would land ten minutes ago gets
/// neither post, and nothing is queued for later: a landing never waits.
#[tokio::test]
async fn an_event_routine_skips_mid_conversation_and_is_never_queued() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, thread) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    desk.writes(user_id, tenant_id, &thread).await;
    let now = Timestamp::now() + Elapsed::minutes(10);

    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert_eq!(
        report.routines,
        [(routine.id, WakeOutcome::Held(HoldReason::MidConversation))],
        "bug: a routine fired into a conversation its owner was in"
    );
    assert_eq!(
        report.reaction,
        Landed::Skipped(SkipReason::MidConversation),
        "bug: the reaction fired into a conversation the athlete was in"
    );
    assert!(
        desk.routine_turns(user_id).is_empty() && desk.reaction_turns(user_id).is_empty(),
        "bug: a skipped landing still ran a turn"
    );
    assert!(
        desk.wakes.queued().is_empty(),
        "bug: a skipped landing was queued for later: {:?}",
        desk.wakes.queued()
    );
    assert_eq!(
        desk.last_outcome(&routine).await,
        Some(RunOutcome::Held),
        "bug: a skipped firing left no held run on the routine"
    );
    let reaction = desk
        .reaction_routine(user_id, tenant_id)
        .await
        .expect("bug: the landing did not create the reaction's routine");
    assert_eq!(
        desk.last_outcome(&reaction).await,
        Some(RunOutcome::Held),
        "bug: a reaction the conversation gate skipped left no held run"
    );

    // Forty minutes after they wrote, the next ride fires both paths again.
    let later = now + Elapsed::minutes(30);
    let next = desk
        .land(
            user_id,
            tenant_id,
            landed("r2", SportType::Ride, 60, later),
            later,
        )
        .await;
    assert_eq!(
        next.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: once the conversation went quiet the next ride did not fire the routine"
    );
}

/// A routine an activity fires has no slot: confirming it queues nothing,
/// and neither does a reconcile.
#[tokio::test]
async fn an_event_routine_is_never_scheduled_by_the_reconcile() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk
        .after(user_id, tenant_id, Some(SportFamily::Running), None)
        .await;
    assert_eq!(
        (routine.next_slot, routine.next_fire, routine.state),
        (None, None, RoutineState::Active),
        "bug: a routine an activity fires was created with a slot, or not active"
    );

    desk.engine.reconcile(Timestamp::now()).await.unwrap();

    let named: Vec<Wake> = desk
        .wakes
        .queued()
        .into_iter()
        .filter(
            |wake| matches!(wake, Wake::Routine { routine_id, .. } if *routine_id == routine.id),
        )
        .collect();
    assert!(
        named.is_empty(),
        "bug: a wake was queued for a routine an activity fires: {named:?}"
    );
    let stored = desk
        .resources
        .common
        .repos
        .routines
        .routine(routine.tenant_id, routine.id)
        .await
        .unwrap()
        .expect("bug: the routine is gone");
    assert_eq!(
        (stored.next_slot, stored.next_fire),
        (None, None),
        "bug: the reconcile gave a routine an activity fires a slot"
    );
}

/// The ruling: the landing reaction's turn reads and never writes.
#[tokio::test]
async fn the_landing_reaction_runs_read_only() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, thread) = desk.athlete().await;
    let now = Timestamp::now();

    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert!(
        matches!(report.reaction, Landed::Posted(PostSurface::InApp, _)),
        "bug: a ride did not get its reaction: {:?}",
        report.reaction
    );
    let turns = desk.reaction_turns(user_id);
    assert_eq!(turns.len(), 1, "bug: one ride ran other than one reaction");
    assert_eq!(
        turns[0].access,
        PostAccess::SuggestOnly,
        "bug: the reaction's turn ran with a grant that can write"
    );
    assert_eq!(
        turns[0].conversation_id, thread,
        "bug: the reaction did not land in the athlete's thread"
    );
    assert!(
        turns[0].prompt.contains("duration 1:00:00"),
        "bug: the reaction is not written from the workout that landed: {}",
        turns[0].prompt
    );
    assert_eq!(
        turns[0].tools,
        ToolOffer::None,
        "bug: the light reaction offered its turn a tool (carnet#2022)"
    );
}

/// The reaction reads only the conversations it could land in: an athlete
/// writing to another agent, in another thread, is not in its way. A
/// scheduled routine, which reads every surface, would wait.
#[tokio::test]
async fn an_athlete_writing_in_another_thread_still_gets_the_reaction() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, thread) = desk.athlete().await;
    let repos = &desk.resources.common.repos;
    let user = user_id.to_string();
    // Designate the first thread as the athlete's own before a newer one exists.
    let personal = find_personal_thread(repos, &user, tenant_id)
        .await
        .unwrap()
        .expect("bug: an athlete with a thread has no personal one");
    assert_eq!(personal.id, thread, "bug: the wrong thread was designated");
    let elsewhere = seed_conversation(&desk.resources.agent.database, &user, tenant_id).await;
    desk.writes(user_id, tenant_id, &elsewhere).await;
    let now = Timestamp::now() + Elapsed::minutes(10);
    assert!(
        repos
            .chat
            .user_wrote_since(tenant_id, user_id, now - Elapsed::minutes(30))
            .await
            .unwrap(),
        "bug: the athlete's message in the other thread is not read as written anywhere"
    );

    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert!(
        matches!(report.reaction, Landed::Posted(PostSurface::InApp, _)),
        "bug: writing in another thread held the reaction: the narrower read was lost: {:?}",
        report.reaction
    );
    assert_eq!(
        desk.reaction_turns(user_id)[0].conversation_id,
        thread,
        "bug: the reaction landed in the thread the athlete was writing in"
    );
}

/// The reaction's routine is created on the athlete's first landing, one per
/// athlete, never listed to them, and stamped when the reaction ran.
#[tokio::test]
async fn a_first_landing_creates_the_reactions_routine_and_a_second_creates_no_other() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    assert_eq!(
        desk.reaction_routine(user_id, tenant_id).await,
        None,
        "bug: an athlete nothing landed for already has a reaction routine"
    );
    let now = noon_today();

    let first = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, now),
            now,
        )
        .await;
    let created = desk
        .reaction_routine(user_id, tenant_id)
        .await
        .expect("bug: the first landing created no reaction routine");
    let second = desk
        .land(
            user_id,
            tenant_id,
            landed("r2", SportType::Ride, 60, now),
            now,
        )
        .await;

    assert!(
        matches!(first.reaction, Landed::Posted(..)),
        "bug: the first landing's reaction did not post: {:?}",
        first.reaction
    );
    assert_eq!(
        second.reaction,
        Landed::Skipped(SkipReason::Claimed),
        "bug: the day's second ride posted under the default once-a-day mode"
    );
    assert_eq!(
        (
            created.kind,
            created.scope,
            created.state,
            created.schedule()
        ),
        (
            RoutineKind::ActivityLanded,
            RoutineScope::Me,
            RoutineState::Active,
            None
        ),
        "bug: the reaction's routine is not an active, unscheduled routine about its owner"
    );
    let repos = &desk.resources.common.repos;
    let reactions: Vec<Routine> = repos
        .routines
        .routines_of(tenant_id, user_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|routine| routine.kind == RoutineKind::ActivityLanded)
        .collect();
    assert_eq!(
        reactions
            .iter()
            .map(|routine| routine.id)
            .collect::<Vec<_>>(),
        [created.id],
        "bug: a second landing created another reaction routine"
    );
    assert_eq!(
        reactions[0].last_fired_at,
        Some(now),
        "bug: the reaction that ran did not stamp its routine as fired"
    );
    assert_eq!(
        desk.last_outcome(&created).await,
        Some(RunOutcome::Posted),
        "bug: the reaction that posted left no run on its routine"
    );
    let owner = Owner::resolve(repos, user_id, tenant_id).await.unwrap();
    let listed = user_routines::listed(repos, owner).await.unwrap();
    assert!(
        listed
            .iter()
            .all(|listed| listed.routine.kind != RoutineKind::ActivityLanded),
        "bug: the reaction's routine is listed to its owner, who has no control over it"
    );
}

/// Pause `routine` in its row. No setting of the athlete's writes this state
/// on the reaction's routine (it is not listed to them); a row that carries
/// it was paused by an admin.
async fn pause_row(desk: &Desk, routine: &Routine) {
    const PAUSE: &str = "UPDATE routines SET state = 'paused' WHERE tenant_id = $1 AND id = $2";
    match desk.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(PAUSE)
                .bind(routine.tenant_id.to_string())
                .bind(routine.id.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(PAUSE)
                .bind(routine.tenant_id.as_uuid())
                .bind(routine.id)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}

/// A reaction whose routine is paused runs no turn and claims nothing, the
/// landing still reaches the per-session digest, and a routine the athlete
/// built still fires for the same ride.
#[tokio::test]
async fn a_paused_reaction_posts_nothing_and_the_athletes_routine_still_fires() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let now = Timestamp::now();
    // A run fires no routine about rides, so only the reaction is in play.
    let routine = desk
        .after(user_id, tenant_id, Some(SportFamily::Cycling), None)
        .await;
    let first = desk
        .land(
            user_id,
            tenant_id,
            landed("n1", SportType::Run, 40, now),
            now,
        )
        .await;
    assert!(
        matches!(first.reaction, Landed::Posted(..)),
        "bug: the reaction did not post before its routine was paused: {:?}",
        first.reaction
    );
    let reaction = desk
        .reaction_routine(user_id, tenant_id)
        .await
        .expect("bug: the landing did not create the reaction's routine");
    pause_row(&desk, &reaction).await;

    let paused = desk
        .land(
            user_id,
            tenant_id,
            landed("n2", SportType::Run, 40, now),
            now,
        )
        .await;
    // Paused is read before the day's claim, which the first landing holds.
    assert_eq!(
        paused.reaction,
        Landed::Skipped(SkipReason::Paused),
        "bug: a paused reaction ran, or was skipped for another reason"
    );
    assert!(
        paused.sends_digest(),
        "bug: a paused reaction held back the per-session digest"
    );
    assert_eq!(
        desk.reaction_turns(user_id).len(),
        1,
        "bug: a paused reaction ran a turn"
    );

    let ride = desk
        .land(
            user_id,
            tenant_id,
            landed("n3", SportType::Ride, 60, now),
            now,
        )
        .await;
    assert_eq!(
        ride.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: pausing the reaction stopped a routine the athlete built"
    );
    assert_eq!(
        desk.reaction_turns(user_id).len(),
        1,
        "bug: the paused reaction ran once the athlete's routine had fired"
    );
}

/// The same activity lands twice within seconds, on two replicas. The
/// routine's own first post fills the day's cap, so at the second landing the
/// cap would hold it. Its claim is read before its gates, so the second
/// landing still sees that the routine answered this ride, and the built-in
/// reaction, which the cap never holds, does not post beside it.
#[tokio::test]
async fn a_second_landing_the_cap_would_hold_still_stands_the_reaction_down() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    let now = noon_today();
    let claims = &desk.resources.common.repos.platform_post_claims;
    for post in 1..ATHLETE_DAILY_CAP {
        // One post short of the cap: the routine's own post is the last one.
        let subject = format!("earlier:{post}");
        let at = now - Elapsed::hours(3);
        let purpose = PostPurpose::Routine.as_str();
        let lease = claims
            .claim_platform_post_once(tenant_id, user_id, purpose, &subject, at, at)
            .await
            .unwrap()
            .expect("bug: a fresh claim was refused");
        claims
            .mark_platform_post_posted(tenant_id, user_id, purpose, &subject, &lease, at)
            .await
            .unwrap();
    }
    let ride = landed("r1", SportType::Ride, 60, now);

    let first = desk.land(user_id, tenant_id, ride.clone(), now).await;
    let second = desk.land(user_id, tenant_id, ride, now).await;

    assert_eq!(
        first.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: the routine did not take the day's last post"
    );
    assert_eq!(
        second.routines,
        [(routine.id, WakeOutcome::Skipped)],
        "bug: the second landing was judged by the cap, not by the routine's claim on the ride"
    );
    assert_eq!(
        second.reaction,
        Landed::Skipped(SkipReason::Superseded),
        "bug: the reaction posted beside the routine's own post for the same ride"
    );
    assert!(
        desk.reaction_turns(user_id).is_empty(),
        "bug: the built-in reaction ran a turn for a ride the routine answered"
    );
    assert_eq!(
        desk.last_outcome(&routine).await,
        Some(RunOutcome::Posted),
        "bug: the second landing recorded a run over the one that posted"
    );
}

/// A first landing a gate holds leaves no claim behind: the reaction is not
/// stood down for that ride, and the routine is owed again for it once the
/// gate is open, as it is for any other ride.
#[tokio::test]
async fn a_routine_a_gate_held_keeps_no_claim_on_that_ride() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    let now = noon_today();
    let claims = &desk.resources.common.repos.platform_post_claims;
    for post in 0..ATHLETE_DAILY_CAP {
        let subject = format!("earlier:{post}");
        let at = now - Elapsed::hours(3);
        let purpose = PostPurpose::Routine.as_str();
        let lease = claims
            .claim_platform_post_once(tenant_id, user_id, purpose, &subject, at, at)
            .await
            .unwrap()
            .expect("bug: a fresh claim was refused");
        claims
            .mark_platform_post_posted(tenant_id, user_id, purpose, &subject, &lease, at)
            .await
            .unwrap();
    }
    let ride = landed("r1", SportType::Ride, 60, now);

    let held = desk.land(user_id, tenant_id, ride.clone(), now).await;

    assert_eq!(
        held.routines,
        [(routine.id, WakeOutcome::Held(HoldReason::DailyCap))],
        "bug: a routine past the daily cap was not held"
    );
    assert!(
        matches!(held.reaction, Landed::Posted(..)),
        "bug: a routine the cap only held stood the reaction down: {:?}",
        held.reaction
    );
    // The next local day the cap is open again: the same ride, landing again
    // inside its two days, finds no claim of the held firing in its way.
    let tomorrow = now + Elapsed::days(1);
    let again = desk.land(user_id, tenant_id, ride, tomorrow).await;
    assert_eq!(
        again.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: a held firing left a claim that stopped the routine for that ride"
    );
}

/// The release is what frees the ride, not the claim's lease running out: a
/// routine held because its owner was writing fires for the same ride once
/// the conversation is quiet, minutes later, while the held firing's claim
/// would still be inside its lease.
#[tokio::test]
async fn a_held_routine_fires_for_the_same_ride_before_its_claim_would_lapse() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, thread) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    desk.writes(user_id, tenant_id, &thread).await;
    let wrote = Timestamp::now();
    let mid_conversation = wrote + Elapsed::minutes(25);
    // Past the half hour of quiet, and ten minutes after the held firing: a
    // claim it had kept would refuse this landing for five minutes more.
    let quiet = wrote + Elapsed::minutes(35);
    let ride = landed("r1", SportType::Ride, 60, mid_conversation);

    let held = desk
        .land(user_id, tenant_id, ride.clone(), mid_conversation)
        .await;
    let again = desk.land(user_id, tenant_id, ride, quiet).await;

    assert_eq!(
        held.routines,
        [(routine.id, WakeOutcome::Held(HoldReason::MidConversation))],
        "bug: a routine fired into a conversation its owner was in"
    );
    assert_eq!(
        again.routines,
        [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
        "bug: a held firing kept its claim on the ride, so the routine was refused it"
    );
    assert_eq!(
        desk.routine_turns(user_id).len(),
        1,
        "bug: the routine ran other than once for the ride it was owed"
    );
}

/// The ruling: a post the athlete's own routine stores for an activity
/// replaces the per-session digest as the reaction's post does, under the
/// same setting. `keep_digest`, set for one athlete, sends both.
#[tokio::test]
async fn a_routines_post_replaces_the_digest_unless_the_setting_keeps_it() {
    let desk = posting_desk().await;
    let (replaced, replaced_tenant, _) = desk.athlete().await;
    let (kept, kept_tenant, _) = desk.athlete().await;
    desk.after(replaced, replaced_tenant, None, None).await;
    desk.after(kept, kept_tenant, None, None).await;
    let kept_id = kept.to_string();
    configure(
        &desk.resources,
        ConfigScope::User(&kept_id),
        &[(DIGEST_KEY, json!("keep_digest"))],
    )
    .await;
    let now = Timestamp::now();
    let ride = landed("r1", SportType::Ride, 60, now);

    let report = desk
        .land(replaced, replaced_tenant, ride.clone(), now)
        .await;
    assert_eq!(
        (report.reaction, report.routine_post),
        (
            Landed::Skipped(SkipReason::Superseded),
            Some(LandingDigest::ReplaceDigest)
        ),
        "bug: the routine's post did not resolve the default digest mode, or the reaction ran"
    );
    assert!(
        !report.sends_digest(),
        "bug: under replace_digest the routine's post left the digest to go beside it"
    );

    let report = desk.land(kept, kept_tenant, ride, now).await;
    assert_eq!(
        report.routine_post,
        Some(LandingDigest::KeepDigest),
        "bug: the athlete's keep_digest override was not read for their routine's post"
    );
    assert!(
        report.sends_digest(),
        "bug: under keep_digest the digest did not go beside the routine's post"
    );
}

/// Only a stored post replaces the digest. A routine that was held, had
/// nothing to report or was withheld replaces nothing: with no reaction
/// posting either (the athlete turned reactions off), the digest goes.
#[tokio::test]
async fn a_routine_that_posts_nothing_leaves_the_digest_to_go() {
    let now = Timestamp::now();
    for (voice, expected) in [
        (RecordingPost::silent(), WakeOutcome::Empty),
        (
            RecordingPost::posting(false),
            WakeOutcome::Withheld(PostSurface::InApp),
        ),
    ] {
        let desk = desk(voice, RecordingPost::posting(true)).await;
        let (user_id, tenant_id, _) = desk.athlete().await;
        let routine = desk.after(user_id, tenant_id, None, None).await;
        desk.resources
            .common
            .repos
            .reaction_preferences
            .set_reactions(user_id, ReactionChoice::Off)
            .await
            .unwrap();
        let report = desk
            .land(
                user_id,
                tenant_id,
                landed("r1", SportType::Ride, 60, now),
                now,
            )
            .await;
        assert_eq!(
            (
                report.routines.as_slice(),
                report.reaction,
                report.routine_post
            ),
            (
                [(routine.id, expected)].as_slice(),
                Landed::Skipped(SkipReason::ReactionsOff),
                None
            ),
            "bug: a routine that stored no post is reported as having posted"
        );
        assert!(
            report.sends_digest(),
            "bug: a routine that stored no post ({expected:?}) held the digest back"
        );
    }

    let desk = posting_desk().await;
    let (user_id, tenant_id, thread) = desk.athlete().await;
    let routine = desk.after(user_id, tenant_id, None, None).await;
    desk.writes(user_id, tenant_id, &thread).await;
    let later = Timestamp::now() + Elapsed::minutes(10);
    let report = desk
        .land(
            user_id,
            tenant_id,
            landed("r1", SportType::Ride, 60, later),
            later,
        )
        .await;
    assert_eq!(
        report.routines,
        [(routine.id, WakeOutcome::Held(HoldReason::MidConversation))],
        "bug: a routine fired into a conversation its owner was in"
    );
    assert!(
        report.routine_post.is_none() && report.sends_digest(),
        "bug: a held routine held the digest back"
    );
}

/// carnet#1793, change offers: a routine an activity fires is counted as a
/// scheduled one is. Five rides it posted for with nothing written back, and
/// its post for the sixth carries the offer.
#[tokio::test]
async fn an_activity_fired_routine_is_offered_on_its_sixth_post() {
    let desk = posting_desk().await;
    let (user_id, tenant_id, _thread) = desk.athlete().await;
    let routine = desk
        .after(user_id, tenant_id, Some(SportFamily::Cycling), None)
        .await;
    let now = Timestamp::now();

    for back in (0..=5).rev() {
        let at = now - Elapsed::days(back);
        let ride = landed(&format!("ride-{back}"), SportType::Ride, 60, at);
        let report = desk.land(user_id, tenant_id, ride, at).await;
        assert_eq!(
            report.routines,
            [(routine.id, WakeOutcome::Posted(PostSurface::InApp))],
            "test setup bug: the ride {back} days back did not fire the routine"
        );
    }

    let carried: Vec<bool> = desk
        .routine_turns(user_id)
        .iter()
        .map(|turn| turn.closing)
        .collect();
    assert_eq!(
        carried,
        [false, false, false, false, false, true],
        "bug: an activity-fired routine is not offered a change on its sixth unanswered post"
    );
}
