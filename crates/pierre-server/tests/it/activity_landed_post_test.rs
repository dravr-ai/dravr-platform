// ABOUTME: The coach reacts once when a live sync lands a new workout, per day or per ride as configured
// ABOUTME: Pins the landing trigger, the post's gates, both claim modes, per-athlete config and the digest choice

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1486.
//!
//! A live write that lands a workout newer than everything the athlete held,
//! and no copy of one, has the coach post a short reaction. The landing runs
//! on the routine engine (carnet#1795), as production installs it on the
//! landing sink; each test reads what the built-in reaction did. The post
//! itself is faked: whether a real reply is posted is the pipeline's rule, pinned in
//! `platform_post_test`, so these tests say exactly who was posted to, where,
//! and how often. `activity_landed.frequency` and `.digest` are written
//! through the service `pierre-cli config set` calls, at the scope each case
//! names (JF, 2026-11-18: "make the mechanism configurable").
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;

use std::collections::HashMap;
use std::slice;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::ToolOffer;
use pierre_config::activity_landed::{LandingDigest, CATEGORY, DIGEST_KEY, FREQUENCY_KEY};
use pierre_config::admin_types::{ConfigScope, ResetConfigRequest, UpdateConfigRequest};
use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_ACTIVITY_LANDED_LIGHT_PROMPT;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    Activity, ActivityBuilder, AddMessageParams, CheckInCadence, ReactionChoice, SportType,
    TenantId, User, UserPhysiologicalProfile, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_mcp_server::config::admin::UpdateConfigContext;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::services::activity_landed_post::{Landed, SkipReason};
use pierre_mcp_server::services::platform_post::PostSurface;
use pierre_mcp_server::services::routine_engine::RoutineEngine;
use pierre_providers::core::ActivityQueryParams;
use pierre_services::live_activities::{LandedSession, WriteOrigin};
use pierre_tool_runtime::activity_fetch::write_through::write_through_served_window;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::{json, Value};
use tokio::time::sleep;
use uuid::Uuid;

use crate::helpers::garmin_consent::give_garmin_ai_consent;
use crate::messaging_fixtures;
use messaging_fixtures::{
    backdate_session, seed_channel_link, seed_conversation, seed_session, seed_user,
    CapturingChannel, FakeResolver,
};

use crate::recording_post;
use crate::routine_harness::QueuedWakes;
use recording_post::{Asked, RecordingPost};

/// The light landing instruction, as the copy reads once it lands in
/// contremaitre: `{1}` is what Dravr read of the workout (carnet#2022).
const INSTRUCTION: &str = "My workout from {0} just synced. What Dravr read from it: {1}.";

struct Fixture {
    resources: Arc<ServerContext>,
    post: Arc<RecordingPost>,
    channel: Arc<CapturingChannel>,
    engine: Arc<RoutineEngine>,
}

impl Fixture {
    /// Land `session` for `user_id` at `now`, and what the built-in reaction
    /// did. The workout is stored first, as the live write that lands it
    /// stores it.
    async fn land(
        &self,
        user_id: Uuid,
        tenant_id: TenantId,
        session: LandedSession,
        now: Timestamp,
    ) -> Landed {
        let repos = &self.resources.common.repos;
        let workout = ActivityBuilder::new(
            &session.activity_id,
            "Ride",
            session.sport.clone(),
            session.start,
            u64::try_from(session.lasted.num_seconds()).unwrap_or(3_600),
            &session.provider,
        )
        .distance_meters(30_000.0)
        .build();
        repos
            .activity_cache
            .upsert_activities(
                user_id,
                &tenant_id,
                &session.provider,
                slice::from_ref(&workout),
            )
            .await
            .unwrap();
        self.engine
            .land(user_id, tenant_id, session, now)
            .await
            .reaction
    }
}

/// A server whose catalogue carries the landing instruction, with the
/// routine engine layered on its sink, posting through `post`.
async fn fixture(post: RecordingPost) -> Fixture {
    let resources = common::create_test_server_resources().await.unwrap();
    set_instruction(&resources, INSTRUCTION);
    let post = Arc::new(post);
    let channel = Arc::new(CapturingChannel::for_channel(ChannelType::WhatsApp));
    let resolver = Arc::new(FakeResolver::new(Arc::<CapturingChannel>::clone(&channel)));
    let engine = Arc::new(RoutineEngine::new(
        Arc::downgrade(&resources),
        Arc::<RecordingPost>::clone(&post),
        resolver,
        Arc::new(QueuedWakes::default()),
    ));
    assert!(
        resources.mcp.session_landed.install(Arc::clone(&engine)),
        "bug: the routine engine must install on the landing sink once"
    );
    Fixture {
        resources,
        post,
        channel,
        engine,
    }
}

fn set_instruction(resources: &ServerContext, text: &str) {
    for locale in SUPPORTED_LOCALES {
        resources.mcp.messaging_strings_registry.update(
            KEY_PLATFORM_POST_ACTIVITY_LANDED_LIGHT_PROMPT,
            locale,
            text.to_owned(),
            String::new(),
        );
    }
}

/// An athlete in their own tenant with an in-app thread, the coach thread a
/// landing post lands in. Returns the athlete and the thread's id. They
/// asked for a reaction to every workout: these tests pin the reaction's own
/// rules, not which workouts are key (carnet#2022).
async fn athlete(fx: &Fixture) -> (Uuid, TenantId, String) {
    let (user_id, tenant_id) = seed_user(&fx.resources.agent.database).await;
    fx.resources
        .common
        .repos
        .reaction_preferences
        .set_reactions(user_id, ReactionChoice::Every)
        .await
        .unwrap();
    let thread = seed_conversation(
        &fx.resources.agent.database,
        &user_id.to_string(),
        tenant_id,
    )
    .await;
    (user_id, tenant_id, thread)
}

fn ride(id: &str, provider: &str, start: Timestamp) -> Activity {
    ActivityBuilder::new(id, "Ride", SportType::Ride, start, 3_600, provider)
        .distance_meters(30_000.0)
        .build()
}

/// A landing of `id` under `provider` that started at `start`, in a store
/// that already held the athlete's data, found as the hour's ride ended.
fn landed(id: &str, provider: &str, start: Timestamp) -> LandedSession {
    LandedSession {
        provider: provider.to_owned(),
        activity_id: id.to_owned(),
        start,
        sport: SportType::Ride,
        lasted: Elapsed::hours(1),
        first_in_store: false,
        found: start + Elapsed::hours(1),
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

/// The posts asked for `user_id`.
fn asked_for(fx: &Fixture, user_id: Uuid) -> Vec<Asked> {
    fx.post
        .asked()
        .into_iter()
        .filter(|asked| asked.user_id == user_id)
        .collect()
}

/// Wait until `count` posts were asked for `user_id` — a write announces its
/// landing off its own path — then a beat more, so a second post that should
/// not come would have.
async fn settled_asks(fx: &Fixture, user_id: Uuid, count: usize) -> Vec<Asked> {
    for _ in 0..100 {
        if asked_for(fx, user_id).len() >= count {
            break;
        }
        sleep(StdDuration::from_millis(50)).await;
    }
    sleep(StdDuration::from_millis(300)).await;
    asked_for(fx, user_id)
}

/// Serve `rides` of `provider` through `get_activities`' live read.
async fn serve(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    provider: &str,
    rides: &[Activity],
) {
    let runtime: Arc<dyn ToolRuntime> = fx.resources.clone();
    write_through_served_window(
        &runtime,
        user_id,
        &tenant_id,
        provider,
        &ActivityQueryParams::default(),
        rides,
    )
    .await;
}

/// Write `parameters` for `scope` through the service `pierre-cli config set`
/// calls.
pub(crate) async fn configure(
    resources: &ServerContext,
    scope: ConfigScope<'_>,
    parameters: &[(&str, Value)],
) {
    let admin = admin(resources).await;
    let response = resources
        .agent
        .admin_config
        .as_ref()
        .unwrap()
        .update_config(
            &UpdateConfigRequest {
                parameters: parameters
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), value.clone()))
                    .collect::<HashMap<_, _>>(),
                reason: Some("carnet#1486 test".to_owned()),
            },
            UpdateConfigContext {
                admin_user_id: &admin,
                admin_email: "landing-admin@example.com",
                scope,
                ip_address: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
    assert!(
        response.success,
        "bug: the landing keys must accept their options: {:?}",
        response.validation_errors
    );
}

async fn admin(resources: &ServerContext) -> String {
    let admin = User::new(
        format!("landing-admin-{}@example.com", Uuid::new_v4()),
        "hash".to_owned(),
        None,
    );
    resources.common.repos.users.create(&admin).await.unwrap();
    admin.id.to_string()
}

/// The landing a live write of today's ride announces posts once in the
/// coach thread; the same rides served again land nothing, and neither does
/// a second source's copy of the ride.
#[tokio::test]
async fn a_served_window_landing_posts_once_in_the_coach_thread() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, thread) = athlete(&fx).await;
    let now = Timestamp::now();
    let older = ride("s-old", "strava", now - Elapsed::hours(30));
    serve(&fx, user_id, tenant_id, "strava", slice::from_ref(&older)).await;
    assert!(
        settled_asks(&fx, user_id, 1).await.is_empty(),
        "bug: the athlete's first data is the first-sync post's, not a landing post"
    );

    let today = ride("s-today", "strava", now - Elapsed::hours(1));
    serve(
        &fx,
        user_id,
        tenant_id,
        "strava",
        &[today.clone(), older.clone()],
    )
    .await;
    let asked = settled_asks(&fx, user_id, 1).await;
    assert_eq!(asked.len(), 1, "bug: a new ride must post once: {asked:?}");
    assert_eq!(
        asked[0].conversation_id, thread,
        "bug: the post must land in the coach thread"
    );
    assert_eq!(
        asked[0].surface,
        PostSurface::InApp,
        "bug: the post must be made for the app"
    );
    assert!(
        asked[0].prompt.contains("duration 1:00:00") && asked[0].prompt.contains("distance 30"),
        "bug: the instruction must carry the landed workout's figures: {}",
        asked[0].prompt
    );
    assert_eq!(
        asked[0].tools,
        ToolOffer::None,
        "bug: the light reaction offered its turn a tool"
    );
    assert!(
        asked[0]
            .appendix
            .as_deref()
            .is_some_and(|line| line.contains("1 h 00")),
        "bug: the post does not end on the workout's data line: {:?}",
        asked[0].appendix
    );

    serve(&fx, user_id, tenant_id, "strava", &[today.clone(), older]).await;
    let garmin_copy = ride(
        "g-today",
        "garmin",
        today.start_date() + Elapsed::minutes(3),
    );
    serve(
        &fx,
        user_id,
        tenant_id,
        "garmin",
        slice::from_ref(&garmin_copy),
    )
    .await;
    assert_eq!(
        settled_asks(&fx, user_id, 2).await.len(),
        1,
        "bug: the same ride served again, or another source's copy of it, must not post"
    );
}

/// Under `per_day`, the default, two different rides landing at the same
/// moment post once: both claim the day's one row. The next local day is
/// owed again.
#[tokio::test]
async fn per_day_posts_once_a_day_however_the_landings_race() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, _) = athlete(&fx).await;
    // The reaction reads a Garmin ride only under the athlete's Garmin AI
    // consent (carnet#2022): given, both landings race for the day's claim.
    give_garmin_ai_consent(&fx.resources.common.repos, user_id, tenant_id).await;
    // Noon on the athlete's (UTC) clock, so the day's later landing stays
    // inside the same local day whenever the test runs.
    let now = noon_today();
    let first = landed("s1", "strava", now - Elapsed::hours(2));
    let second = landed("g2", "garmin", now - Elapsed::hours(1));

    let (a, b) = tokio::join!(
        fx.land(user_id, tenant_id, first, now),
        fx.land(user_id, tenant_id, second, now)
    );
    let posted = [a, b]
        .iter()
        .filter(|landed| matches!(landed, Landed::Posted(..)))
        .count();
    assert_eq!(
        posted, 1,
        "bug: two racing landings must post once: {a:?} {b:?}"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: one model call for the racing landings"
    );

    let later = landed("s3", "strava", now + Elapsed::hours(1));
    assert_eq!(
        fx.land(user_id, tenant_id, later, now + Elapsed::hours(2))
            .await,
        Landed::Skipped(SkipReason::Claimed),
        "bug: the day's second workout must not post under per_day"
    );

    let tomorrow = now + Elapsed::days(1);
    let next_day = landed("s4", "strava", tomorrow - Elapsed::hours(1));
    assert!(
        matches!(
            fx.land(user_id, tenant_id, next_day, tomorrow).await,
            Landed::Posted(..)
        ),
        "bug: the next local day must be owed again"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        2,
        "bug: the next day's post is the second"
    );
}

/// Under `per_ride`, set for one athlete, each ride posts once; the same ride
/// landing again posts nothing.
#[tokio::test]
async fn per_ride_posts_each_ride_once() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, _) = athlete(&fx).await;
    let user = user_id.to_string();
    configure(
        &fx.resources,
        ConfigScope::User(&user),
        &[(FREQUENCY_KEY, json!("per_ride"))],
    )
    .await;
    let now = Timestamp::now();
    let morning = landed("s1", "strava", now - Elapsed::hours(5));
    let evening = landed("s2", "strava", now - Elapsed::hours(1));

    for session in [morning.clone(), evening] {
        assert!(
            matches!(
                fx.land(user_id, tenant_id, session, now).await,
                Landed::Posted(..)
            ),
            "bug: each ride must post under per_ride"
        );
    }
    assert_eq!(
        fx.land(user_id, tenant_id, morning, now).await,
        Landed::Skipped(SkipReason::Claimed),
        "bug: the same ride must never post twice"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        2,
        "bug: two rides, two posts"
    );
}

/// The mode resolves per athlete: a user override wins over the system-wide
/// value for that athlete only, and resetting it returns them to once a day
/// from the next landing — at most one more post that day.
#[tokio::test]
async fn the_mode_resolves_per_athlete_and_a_reset_returns_the_default() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (a, a_tenant, _) = athlete(&fx).await;
    let (b, b_tenant, _) = athlete(&fx).await;
    let a_id = a.to_string();
    configure(
        &fx.resources,
        ConfigScope::Global,
        &[(FREQUENCY_KEY, json!("per_day"))],
    )
    .await;
    configure(
        &fx.resources,
        ConfigScope::User(&a_id),
        &[(FREQUENCY_KEY, json!("per_ride"))],
    )
    .await;
    let now = Timestamp::now();
    for (id, hours) in [("r1", 5), ("r2", 3)] {
        let start = now - Elapsed::hours(hours);
        fx.land(a, a_tenant, landed(id, "strava", start), now).await;
        fx.land(b, b_tenant, landed(id, "strava", start), now).await;
    }
    assert_eq!(
        asked_for(&fx, a).len(),
        2,
        "bug: the athlete set to per_ride must get both rides"
    );
    assert_eq!(
        asked_for(&fx, b).len(),
        1,
        "bug: the athlete on the system-wide per_day must get one"
    );

    let admin = admin(&fx.resources).await;
    fx.resources
        .agent
        .admin_config
        .as_ref()
        .unwrap()
        .reset_config(
            &ResetConfigRequest {
                category: Some(CATEGORY.to_owned()),
                keys: Some(vec![FREQUENCY_KEY.to_owned()]),
                reason: Some("carnet#1486 test".to_owned()),
            },
            UpdateConfigContext {
                admin_user_id: &admin,
                admin_email: "landing-admin@example.com",
                scope: ConfigScope::User(&a_id),
                ip_address: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
    for (id, hours) in [("r3", 2), ("r4", 1)] {
        fx.land(
            a,
            a_tenant,
            landed(id, "strava", now - Elapsed::hours(hours)),
            now,
        )
        .await;
    }
    assert_eq!(
        asked_for(&fx, a).len(),
        3,
        "bug: after the reset the athlete is back on per_day: one more post that day, not two"
    );
}

/// Only a live write lands: the same new ride written as a walk or an import
/// reports no landing, and a live write reports it.
#[tokio::test]
async fn only_a_live_write_reports_a_landing() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, _) = athlete(&fx).await;
    let live = &fx.resources.common.live_activities;
    let now = Timestamp::now();
    live.ingest(
        user_id,
        tenant_id,
        "strava",
        &[ride("held", "strava", now - Elapsed::days(3))],
        now,
        WriteOrigin::Import,
    )
    .await
    .unwrap();

    for (id, hours, origin) in [
        ("walked", 5, WriteOrigin::Walk),
        ("imported", 3, WriteOrigin::Import),
    ] {
        let written = live
            .ingest(
                user_id,
                tenant_id,
                "strava",
                &[ride(id, "strava", now - Elapsed::hours(hours))],
                now,
                origin,
            )
            .await
            .unwrap();
        assert_eq!(
            written.landed, None,
            "bug: a {origin:?} write must never land"
        );
    }
    let written = live
        .ingest(
            user_id,
            tenant_id,
            "strava",
            &[ride("synced", "strava", now - Elapsed::minutes(30))],
            now,
            WriteOrigin::Live,
        )
        .await
        .unwrap();
    let session = written
        .landed
        .expect("bug: a live write of a new ride must land it, seeing its own rows");
    assert_eq!(
        session.activity_id, "synced",
        "bug: the live write's own ride must land"
    );
    assert!(
        !session.first_in_store,
        "bug: the store held the athlete's data"
    );
    assert!(
        settled_asks(&fx, user_id, 1).await.is_empty(),
        "bug: a direct store write announces nothing by itself"
    );
}

/// The first data is the first-sync post's, and a workout that started more
/// than 48 hours before it landed is not reacted to; both still reach the
/// digest.
#[tokio::test]
async fn first_data_and_a_stale_workout_post_nothing() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, _) = athlete(&fx).await;
    let now = Timestamp::now();
    let first = LandedSession {
        first_in_store: true,
        ..landed("s1", "strava", now - Elapsed::hours(1))
    };
    let first = fx.land(user_id, tenant_id, first, now).await;
    assert_eq!(
        first,
        Landed::Skipped(SkipReason::FirstData),
        "bug: the first data is the first-sync post's"
    );
    assert!(
        first.sends_digest(),
        "bug: the first data still sends the digest"
    );

    let stale = landed("s0", "strava", now - Elapsed::hours(49));
    assert_eq!(
        fx.land(user_id, tenant_id, stale, now).await,
        Landed::Skipped(SkipReason::Stale),
        "bug: a workout 49 h old must not be reacted to"
    );
    assert!(asked_for(&fx, user_id).is_empty(), "bug: neither may post");
}

/// The reactions choice alone decides (carnet#2022): an athlete whose
/// check-in cadence is off still gets the reaction they asked for, and one
/// who turned reactions off gets none whatever their cadence.
#[tokio::test]
async fn reactions_follow_their_own_choice_whatever_the_check_in_cadence() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (no_check_ins, no_check_ins_tenant, _) = athlete(&fx).await;
    let (no_reactions, no_reactions_tenant, _) = athlete(&fx).await;
    let repos = &fx.resources.common.repos;
    repos
        .check_in_preferences
        .set_check_in_cadence(
            no_check_ins_tenant,
            no_check_ins,
            CheckInCadence::Off,
            Timestamp::now(),
        )
        .await
        .unwrap();
    repos
        .reaction_preferences
        .set_reactions(no_reactions, ReactionChoice::Off)
        .await
        .unwrap();
    let now = Timestamp::now();
    let session = landed("s1", "strava", now - Elapsed::hours(1));
    assert!(
        matches!(
            fx.land(no_check_ins, no_check_ins_tenant, session.clone(), now)
                .await,
            Landed::Posted(..)
        ),
        "bug: an athlete with check-ins off lost the reactions they asked for"
    );
    assert_eq!(
        fx.land(no_reactions, no_reactions_tenant, session, now)
            .await,
        Landed::Skipped(SkipReason::ReactionsOff),
        "bug: an athlete who turned reactions off got one"
    );
}

/// An athlete who wrote to the coach ten minutes ago is mid-conversation:
/// the live reply reads the same store, so no post.
#[tokio::test]
async fn an_athlete_mid_conversation_gets_no_post() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, thread) = athlete(&fx).await;
    let user = user_id.to_string();
    fx.resources
        .common
        .repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &thread,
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
    let now = Timestamp::now() + Elapsed::minutes(10);
    assert_eq!(
        fx.land(
            user_id,
            tenant_id,
            landed("s1", "strava", now - Elapsed::hours(1)),
            now
        )
        .await,
        Landed::Skipped(SkipReason::MidConversation),
        "bug: an athlete who wrote ten minutes ago is mid-conversation"
    );
    let later = now + Elapsed::minutes(30);
    assert!(
        matches!(
            fx.land(
                user_id,
                tenant_id,
                landed("s2", "strava", later - Elapsed::hours(1)),
                later
            )
            .await,
            Landed::Posted(..)
        ),
        "bug: 40 minutes after the athlete wrote, the post goes"
    );
}

/// A `WhatsApp` DM the athlete wrote from `last_inbound`, with its own
/// conversation. Returns the DM's conversation id.
async fn whatsapp_dm(
    fx: &Fixture,
    user_id: Uuid,
    tenant_id: TenantId,
    last_inbound: Timestamp,
) -> String {
    let db = &fx.resources.agent.database;
    let user = user_id.to_string();
    let conversation = seed_conversation(db, &user, tenant_id).await;
    fx.resources
        .common
        .repos
        .chat
        .set_conversation_channel(&conversation, &user, tenant_id, "whatsapp")
        .await
        .unwrap();
    let session = seed_session(
        db,
        &user,
        tenant_id,
        "whatsapp",
        "+15550003",
        None,
        &conversation,
    )
    .await;
    seed_channel_link(db, &user, tenant_id, "whatsapp", "+15550003").await;
    backdate_session(db, &session, last_inbound).await;
    conversation
}

/// A DM athlete with no app thread is posted to on the DM while its window
/// is open: one destination, sent on the channel.
#[tokio::test]
async fn an_open_dm_gets_the_post_and_the_app_none() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = seed_user(&fx.resources.agent.database).await;
    fx.resources
        .common
        .repos
        .reaction_preferences
        .set_reactions(user_id, ReactionChoice::Every)
        .await
        .unwrap();
    let now = Timestamp::now();
    let dm = whatsapp_dm(&fx, user_id, tenant_id, now - Elapsed::hours(3)).await;

    let result = fx
        .land(
            user_id,
            tenant_id,
            landed("s1", "strava", now - Elapsed::hours(1)),
            now,
        )
        .await;
    assert_eq!(
        result,
        Landed::Posted(
            PostSurface::Channel(ChannelType::WhatsApp),
            LandingDigest::ReplaceDigest
        ),
        "bug: an open DM is the one destination"
    );
    let asked = asked_for(&fx, user_id);
    assert_eq!(
        asked.len(),
        1,
        "bug: one destination per landing: {asked:?}"
    );
    assert_eq!(
        asked[0].conversation_id, dm,
        "bug: the post goes in the DM's conversation"
    );
    assert!(
        !fx.channel.sent.lock().unwrap().is_empty(),
        "bug: the reply must go out on the DM"
    );
}

/// Outside Meta's 24-hour window the DM is held and the post lands in the
/// app instead.
#[tokio::test]
async fn a_closed_window_holds_the_dm_and_posts_in_the_app() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, thread) = athlete(&fx).await;
    let now = Timestamp::now();
    let dm = whatsapp_dm(&fx, user_id, tenant_id, now - Elapsed::hours(30)).await;

    fx.land(
        user_id,
        tenant_id,
        landed("s1", "strava", now - Elapsed::hours(1)),
        now,
    )
    .await;
    let asked = asked_for(&fx, user_id);
    assert_eq!(asked.len(), 1, "bug: one destination: {asked:?}");
    assert_eq!(
        asked[0].surface,
        PostSurface::InApp,
        "bug: a closed window posts in the app"
    );
    assert_ne!(
        asked[0].conversation_id, dm,
        "bug: never the held DM's thread"
    );
    assert!(
        [thread.as_str(), dm.as_str()].contains(&asked[0].conversation_id.as_str()),
        "bug: the post must land in one of the athlete's own threads"
    );
    assert!(
        fx.channel.sent.lock().unwrap().is_empty(),
        "bug: nothing goes out on a closed window"
    );
    // carnet#1949: held off the DM, the post is recorded to follow the
    // athlete to the chat they write on later today.
    let held = fx
        .resources
        .common
        .repos
        .platform_post_claims
        .unposted_platform_posts(tenant_id, user_id, "held_post")
        .await
        .unwrap();
    assert_eq!(
        held.len(),
        1,
        "bug: the post a closed window held was not recorded to follow: {held:?}"
    );
    assert!(
        held[0]
            .subject
            .starts_with(&format!("activity_landed:{}:", asked[0].conversation_id)),
        "bug: the record must name the post and the thread it is stored in: {held:?}"
    );
}

/// An athlete with no coach thread — no app thread, no DM — is left to the
/// per-session digest, and nothing is claimed.
#[tokio::test]
async fn no_coach_thread_goes_to_the_digest() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id) = seed_user(&fx.resources.agent.database).await;
    let now = Timestamp::now();
    let result = fx
        .land(
            user_id,
            tenant_id,
            landed("s1", "strava", now - Elapsed::hours(1)),
            now,
        )
        .await;
    assert_eq!(
        result,
        Landed::Digest,
        "bug: no coach thread is the digest's"
    );
    assert!(
        result.sends_digest(),
        "bug: no coach thread must get the digest"
    );
    assert!(
        asked_for(&fx, user_id).is_empty(),
        "bug: no thread, no post"
    );
}

/// A withheld reply keeps the day's claim — one model call at most — while a
/// landing nothing could be attempted for releases it.
#[tokio::test]
async fn a_withheld_post_keeps_its_claim_and_an_unattempted_one_releases_it() {
    let fx = fixture(RecordingPost::posting(false)).await;
    let (user_id, tenant_id, _) = athlete(&fx).await;
    let now = Timestamp::now();
    let withheld = fx
        .land(
            user_id,
            tenant_id,
            landed("s1", "strava", now - Elapsed::hours(3)),
            now,
        )
        .await;
    assert_eq!(
        withheld,
        Landed::Withheld,
        "bug: a reply that did not ground is withheld"
    );
    assert!(
        withheld.sends_digest(),
        "bug: a withheld post must leave the digest to go"
    );
    assert_eq!(
        fx.land(
            user_id,
            tenant_id,
            landed("s2", "strava", now - Elapsed::hours(2)),
            now
        )
        .await,
        Landed::Skipped(SkipReason::Claimed),
        "bug: a withheld post's claim must hold the day"
    );

    let fx = fixture(RecordingPost::posting(true)).await;
    let (user_id, tenant_id, _) = athlete(&fx).await;
    set_instruction(&fx.resources, "");
    assert_eq!(
        fx.land(
            user_id,
            tenant_id,
            landed("s1", "strava", now - Elapsed::hours(3)),
            now
        )
        .await,
        Landed::Skipped(SkipReason::NothingAttempted),
        "bug: no instruction in the athlete's language attempts nothing"
    );
    set_instruction(&fx.resources, INSTRUCTION);
    assert!(
        matches!(
            fx.land(
                user_id,
                tenant_id,
                landed("s2", "strava", now - Elapsed::hours(2)),
                now
            )
            .await,
            Landed::Posted(..)
        ),
        "bug: an unattempted landing must release the day's claim"
    );
}

/// `replace_digest`, the default, has a stored post replace the per-session
/// digest; `keep_digest`, set for one athlete, sends both.
#[tokio::test]
async fn the_digest_mode_says_whether_a_stored_post_replaces_the_digest() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let (replaced, replaced_tenant, _) = athlete(&fx).await;
    let (kept, kept_tenant, _) = athlete(&fx).await;
    let kept_id = kept.to_string();
    configure(
        &fx.resources,
        ConfigScope::User(&kept_id),
        &[(DIGEST_KEY, json!("keep_digest"))],
    )
    .await;
    let now = Timestamp::now();
    let session = landed("s1", "strava", now - Elapsed::hours(1));

    let result = fx
        .land(replaced, replaced_tenant, session.clone(), now)
        .await;
    assert_eq!(
        result,
        Landed::Posted(PostSurface::InApp, LandingDigest::ReplaceDigest),
        "bug: the default digest mode is replace_digest"
    );
    assert!(
        !result.sends_digest(),
        "bug: under replace_digest a stored post replaces the digest"
    );
    let result = fx.land(kept, kept_tenant, session, now).await;
    assert_eq!(
        result,
        Landed::Posted(PostSurface::InApp, LandingDigest::KeepDigest),
        "bug: the athlete's keep_digest override must resolve"
    );
    assert!(
        result.sends_digest(),
        "bug: under keep_digest the digest goes beside the post"
    );
}

#[cfg(feature = "client-notifications")]
mod quiet_hours {
    //! The athlete's quiet hours for coach notifications hold a landing post
    //! the way they hold a push, with no deferral.

    use pierre_notifications::models::UpsertNotificationPreferenceParams;
    use pierre_notifications::TenantId as CommTenantId;

    use super::*;

    #[tokio::test]
    async fn quiet_hours_hold_the_landing_post() {
        let fx = fixture(RecordingPost::posting(true)).await;
        let (user_id, tenant_id, _) = athlete(&fx).await;
        fx.resources
            .common
            .notification_service
            .as_ref()
            .expect("the test server wires notifications")
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id,
                tenant_id: CommTenantId(tenant_id.as_uuid()),
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: Some("00:00".to_owned()),
                quiet_hours_end: Some("23:59".to_owned()),
                timezone: Some("UTC".to_owned()),
                max_per_day: None,
            })
            .await
            .unwrap();
        let now = noon_today();
        assert_eq!(
            fx.land(
                user_id,
                tenant_id,
                landed("s1", "strava", now - Elapsed::hours(1)),
                now
            )
            .await,
            Landed::Skipped(SkipReason::QuietHours),
            "bug: quiet hours hold the landing post"
        );
        assert!(
            asked_for(&fx, user_id).is_empty(),
            "bug: nothing posted in quiet hours"
        );
    }
}

#[cfg(feature = "client-notifications")]
mod push {
    //! carnet#1947: a landing post that lands in the app pushes when it
    //! replaces the per-session digest, and stays quiet when the digest goes
    //! beside it, so the athlete is told once either way.

    use std::time::Duration;

    use pierre_notifications::TenantId as NoticeTenantId;

    use super::*;

    /// The notification type an agent's message raises: a persisted value,
    /// stored on every notification row.
    const AGENT_MESSAGE: &str = "coach_message";

    /// How many agent-message notifications `user_id` has stored now.
    async fn agent_messages(fx: &Fixture, user_id: Uuid, tenant_id: TenantId) -> usize {
        let service = fx
            .resources
            .common
            .notification_service
            .as_ref()
            .expect("bug: the test server booted without its notification service");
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
        rows.iter()
            .filter(|row| row.notification_type == AGENT_MESSAGE)
            .count()
    }

    #[tokio::test]
    async fn a_landing_post_in_the_app_pushes_only_when_it_replaces_the_digest() {
        let fx = fixture(RecordingPost::posting(true)).await;
        let (replaced, replaced_tenant, _) = athlete(&fx).await;
        let (kept, kept_tenant, _) = athlete(&fx).await;
        let kept_id = kept.to_string();
        configure(
            &fx.resources,
            ConfigScope::User(&kept_id),
            &[(DIGEST_KEY, json!("keep_digest"))],
        )
        .await;
        let now = Timestamp::now();
        let session = landed("s1", "strava", now - Elapsed::hours(1));

        assert_eq!(
            fx.land(replaced, replaced_tenant, session.clone(), now)
                .await,
            Landed::Posted(PostSurface::InApp, LandingDigest::ReplaceDigest),
            "premise: the default athlete's post lands in the app and replaces the digest"
        );
        assert_eq!(
            fx.land(kept, kept_tenant, session, now).await,
            Landed::Posted(PostSurface::InApp, LandingDigest::KeepDigest),
            "premise: the keep_digest athlete's post lands in the app beside the digest"
        );

        let mut pushed = 0;
        for _ in 0..40 {
            pushed = agent_messages(&fx, replaced, replaced_tenant).await;
            if pushed > 0 {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            pushed, 1,
            "bug: a post that replaced the digest landed in the app and nobody was told"
        );
        // Both posts were stored before the first push was seen: a push of
        // the second would be stored beside it within the same beat.
        sleep(Duration::from_millis(200)).await;
        assert_eq!(
            agent_messages(&fx, kept, kept_tenant).await,
            0,
            "bug: a post beside a kept digest pushed as well, so the athlete is told twice"
        );
    }
}

/// Store a ride of `id` on strava that started at `start` and lasted
/// `minutes`, and the landing it makes.
async fn stored_ride(
    fx: &Fixture,
    (user_id, tenant_id): (Uuid, TenantId),
    id: &str,
    start: Timestamp,
    minutes: i64,
) -> LandedSession {
    let seconds = u64::try_from(minutes * 60).unwrap();
    let workout = ActivityBuilder::new(id, "Ride", SportType::Ride, start, seconds, "strava")
        .distance_meters(30_000.0)
        .build();
    fx.resources
        .common
        .repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", slice::from_ref(&workout))
        .await
        .unwrap();
    LandedSession {
        lasted: Elapsed::minutes(minutes),
        found: start + Elapsed::minutes(minutes),
        ..landed(id, "strava", start)
    }
}

/// carnet#2022: under key sessions only, the default choice, an hour's ride
/// gets no reaction and a two-hour ride gets one; an athlete who turned
/// reactions off gets none.
#[tokio::test]
async fn only_key_sessions_get_a_reaction_unless_the_athlete_asks_otherwise() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let now = noon_today();
    let (user_id, tenant_id, _) = athlete(&fx).await;
    fx.resources
        .common
        .repos
        .reaction_preferences
        .set_reactions(user_id, ReactionChoice::Key)
        .await
        .unwrap();

    let hour = stored_ride(
        &fx,
        (user_id, tenant_id),
        "hour",
        now - Elapsed::hours(3),
        60,
    )
    .await;
    assert_eq!(
        fx.engine.land(user_id, tenant_id, hour, now).await.reaction,
        Landed::Skipped(SkipReason::NotKey),
        "bug: an hour's easy ride got a reaction under key sessions only"
    );
    let long = stored_ride(
        &fx,
        (user_id, tenant_id),
        "long",
        now - Elapsed::hours(3),
        120,
    )
    .await;
    assert!(
        matches!(
            fx.engine.land(user_id, tenant_id, long, now).await.reaction,
            Landed::Posted(..)
        ),
        "bug: a two-hour ride, a key session, got no reaction"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: other than one reaction was asked"
    );

    let (quiet, quiet_tenant, _) = athlete(&fx).await;
    fx.resources
        .common
        .repos
        .reaction_preferences
        .set_reactions(quiet, ReactionChoice::Off)
        .await
        .unwrap();
    let long = stored_ride(
        &fx,
        (quiet, quiet_tenant),
        "long",
        now - Elapsed::hours(3),
        120,
    )
    .await;
    assert_eq!(
        fx.engine
            .land(quiet, quiet_tenant, long, now)
            .await
            .reaction,
        Landed::Skipped(SkipReason::ReactionsOff),
        "bug: an athlete who turned reactions off got one"
    );
    assert!(
        asked_for(&fx, quiet).is_empty(),
        "bug: a reaction turn ran with reactions off"
    );
}

/// carnet#2117: the athlete's usual session lasts by the rule the landed one is
/// held to. Three hikes of two hours their watch had moving 50 minutes are a
/// usual two hours, so an 80-minute ride is not long against them; a usual 50
/// minutes would make it one.
#[tokio::test]
async fn a_usual_hike_lasts_its_total_time_for_the_ride_held_against_it() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let now = noon_today();
    let (user_id, tenant_id, _) = athlete(&fx).await;
    let repos = &fx.resources.common.repos;
    repos
        .reaction_preferences
        .set_reactions(user_id, ReactionChoice::Key)
        .await
        .unwrap();
    let hikes: Vec<_> = [3, 5, 7]
        .map(|days| {
            let start = now - Elapsed::days(days);
            let id = format!("hike-{days}");
            ActivityBuilder::new(id, "Hike", SportType::Hike, start, 7_200, "strava")
                .moving_time_seconds(3_000)
                .build()
        })
        .into();
    repos
        .activity_cache
        .upsert_activities(user_id, &tenant_id, "strava", &hikes)
        .await
        .unwrap();

    let ride = stored_ride(
        &fx,
        (user_id, tenant_id),
        "ride",
        now - Elapsed::hours(3),
        80,
    )
    .await;
    assert_eq!(
        fx.engine.land(user_id, tenant_id, ride, now).await.reaction,
        Landed::Skipped(SkipReason::NotKey),
        "bug: the usual session was read off the hikes' moving time"
    );
}

/// carnet#2117: a landed ride is as hard as its power is against the FTP the
/// athlete saved, the one its analysis and their training load read it
/// against, not as its provider scored it. An hour at 231 W the provider put
/// at an intensity factor of 0.70 is 0.92 against a saved 250 W: a key
/// session, and the figure the reaction quotes. Without a saved FTP it is the
/// provider's endurance ride, and no key session.
#[tokio::test]
async fn a_ride_hard_against_the_saved_ftp_is_key_whatever_its_provider_scored() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let repos = &fx.resources.common.repos;
    let now = noon_today();
    let start = now - Elapsed::hours(3);
    let workout = ActivityBuilder::new("hour", "Ride", SportType::Ride, start, 3_600, "strava")
        .normalized_power(231)
        .intensity_factor(0.70)
        .training_stress_score(49.0)
        .build();

    for (ftp_watts, key) in [(None, false), (Some(250), true)] {
        let (user_id, tenant_id, _) = athlete(&fx).await;
        repos
            .reaction_preferences
            .set_reactions(user_id, ReactionChoice::Key)
            .await
            .unwrap();
        let mut profile = UserPhysiologicalProfile::new(user_id, SportType::Ride);
        profile.ftp_watts = ftp_watts;
        repos
            .user_physiological_profile
            .upsert_user_physiological_profile(tenant_id, user_id, &profile)
            .await
            .unwrap();
        repos
            .activity_cache
            .upsert_activities(user_id, &tenant_id, "strava", slice::from_ref(&workout))
            .await
            .unwrap();

        let reaction = fx
            .engine
            .land(user_id, tenant_id, landed("hour", "strava", start), now)
            .await
            .reaction;

        let asked = asked_for(&fx, user_id);
        if key {
            assert!(
                matches!(reaction, Landed::Posted(..)),
                "bug: a ride hard against the saved FTP got no reaction: {reaction:?}"
            );
            assert!(
                asked[0].prompt.contains("key session: hard")
                    && asked[0].prompt.contains("intensity factor 0.92"),
                "bug: the reaction was not given the ride read against the saved FTP: {}",
                asked[0].prompt
            );
        } else {
            assert_eq!(
                reaction,
                Landed::Skipped(SkipReason::NotKey),
                "bug: the provider's endurance ride was a key session with no FTP saved"
            );
            assert!(asked.is_empty(), "bug: a reaction turn ran: {asked:?}");
        }
    }
}

/// carnet#2022: the light reaction reads the workout as a tool would, under
/// the athlete's AI consents. A Garmin ride they have not consented to hand
/// to AI gets no reaction and no model call; once they consent, the next one
/// does.
#[tokio::test]
async fn a_workout_the_athletes_consent_keeps_from_the_agent_gets_no_reaction() {
    let fx = fixture(RecordingPost::posting(true)).await;
    let now = noon_today();
    let (user_id, tenant_id, _) = athlete(&fx).await;

    let withheld = landed("g-withheld", "garmin", now - Elapsed::hours(3));
    assert_eq!(
        fx.land(user_id, tenant_id, withheld, now).await,
        Landed::Skipped(SkipReason::NothingAttempted),
        "bug: a Garmin ride without the athlete's Garmin AI consent was read for a reaction"
    );
    assert!(
        asked_for(&fx, user_id).is_empty(),
        "bug: a model was asked about a workout the athlete's consent keeps from it"
    );

    give_garmin_ai_consent(&fx.resources.common.repos, user_id, tenant_id).await;
    let consented = landed("g-consented", "garmin", now - Elapsed::hours(2));
    assert!(
        matches!(
            fx.land(user_id, tenant_id, consented, now).await,
            Landed::Posted(..)
        ),
        "bug: a Garmin ride under the athlete's Garmin AI consent got no reaction"
    );
    assert_eq!(
        asked_for(&fx, user_id).len(),
        1,
        "bug: other than one reaction was asked"
    );
}
