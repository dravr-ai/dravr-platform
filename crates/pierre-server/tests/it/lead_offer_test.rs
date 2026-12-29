// ABOUTME: A new athlete whose activities show one sport is offered, once, that sport's agent as their lead
// ABOUTME: Pins when the offer is made, held or settled, its two buttons, and what each tap does (carnet#2207)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#2207.
//!
//! Each test lands a workout on the routine engine, as a live write does, and
//! reads what the platform stored in the athlete's own thread. The landing's
//! own reaction is faked ([`RecordingPost`]) and stores nothing, so every
//! assistant row in the thread is the offer. Taps go through the app's chat
//! route.

use std::slice;
use std::sync::Arc;

use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    KEY_AGENTS_LEAD_OFFER_ASK, KEY_AGENTS_LEAD_OFFER_KEEP, KEY_AGENTS_LEAD_OFFER_KEPT,
    KEY_AGENTS_LEAD_OFFER_SWITCH,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{
    ActivityBuilder, MessageRecord, PostPurpose, SportType, TenantId, SUPPORTED_LOCALES,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::{ChatRoutes, TurnResponse};
use pierre_mcp_server::routes::onboarding::OnboardingRoutes;
use pierre_mcp_server::services::routine_engine::RoutineEngine;
use pierre_services::live_activities::LandedSession;
use pierre_services::personal_thread::find_personal_thread;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{
    create_test_server_resources_with_chat_provider, create_test_user_with_plan,
    generate_test_token,
};
use crate::helpers::agent_fixtures::{
    install_catalogue_agent, publish_catalogue_agent, select_own_agent,
};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::recording_llm::RecordingProvider;
use crate::messaging_fixtures::{CapturingChannel, FakeResolver};
use crate::recording_post::RecordingPost;
use crate::routine_harness::QueuedWakes;

const SWITCH: &str = "lo:yes:road-running-agent";
const KEEP: &str = "lo:no:road-running-agent";

struct Fixture {
    resources: Arc<ServerContext>,
    provider: Arc<RecordingProvider>,
    engine: RoutineEngine,
    user_id: Uuid,
    tenant_id: TenantId,
    auth: String,
    mobility: Uuid,
    road: Uuid,
}

/// An athlete who just answered the team step and is led by the Mobility
/// agent, on a catalogue that also publishes the road-running one.
async fn setup() -> Fixture {
    let provider = Arc::new(RecordingProvider::answering("Model reply."));
    let resources = create_test_server_resources_with_chat_provider(provider.clone())
        .await
        .unwrap();
    let strings = &resources.mcp.messaging_strings_registry;
    for locale in SUPPORTED_LOCALES {
        for (key, words) in [
            (KEY_AGENTS_LEAD_OFFER_ASK, "Mostly {0}. {1} instead of {2}?"),
            (KEY_AGENTS_LEAD_OFFER_SWITCH, "Yes, switch"),
            (KEY_AGENTS_LEAD_OFFER_KEEP, "Keep {0}"),
            (KEY_AGENTS_LEAD_OFFER_KEPT, "{0} stays."),
        ] {
            strings.update(key, locale, words.to_owned(), String::new());
        }
    }
    let db = &resources.agent.database;
    let author = format!("lead-offer-author-{}@example.com", Uuid::new_v4());
    let (author_id, _, author_tenant) = create_test_user_with_plan(db, &author, "professional")
        .await
        .unwrap();
    let email = format!("lead-offer-{}@example.com", Uuid::new_v4());
    let (user_id, user, tenant_id) = create_test_user_with_plan(db, &email, "professional")
        .await
        .unwrap();
    let repos = db.repositories();
    let publish =
        |title| publish_catalogue_agent(repos, author_id, author_tenant, title, "Prompt.");
    let mobility = publish("Mobility Agent").await;
    let road = publish("Road Running Agent").await;
    trains(db, road, &["Run"]).await;
    let strength = publish("Strength Agent").await;
    trains(db, strength, &["Run", "Ride", "Swim"]).await;
    repos
        .tenants
        .set_selected_agent(tenant_id, user_id, Some(&mobility.to_string()))
        .await
        .unwrap();
    repos
        .user_onboarding
        .set_onboarding_step(
            &user_id.to_string(),
            "coach_proposal",
            "complete",
            None,
            Some(&tenant_id.to_string()),
        )
        .await
        .unwrap();
    let auth = format!("Bearer {}", generate_test_token(&resources, &user).await);
    let engine = RoutineEngine::new(
        Arc::downgrade(&resources),
        Arc::new(RecordingPost::posting(true)),
        Arc::new(FakeResolver::new(Arc::new(CapturingChannel::for_channel(
            ChannelType::WhatsApp,
        )))),
        Arc::new(QueuedWakes::default()),
    );
    Fixture {
        resources,
        provider,
        engine,
        user_id,
        tenant_id,
        auth,
        mobility,
        road,
    }
}

/// Make `agent` one for `sport`, as the seeder does from its definition.
async fn trains(db: &Database, agent: Uuid, sports: &[&str]) {
    const SQL: &str = "UPDATE agents SET prerequisites = $1 WHERE id = $2";
    let prerequisites =
        json!({ "providers": [], "min_activities": 5, "activity_types": sports }).to_string();
    match db.backend() {
        DatabaseBackend::SQLite(inner) => {
            sqlx::query(SQL)
                .bind(prerequisites)
                .bind(agent.to_string())
                .execute(inner.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(inner) => {
            sqlx::query(SQL)
                .bind(prerequisites)
                .bind(agent.to_string())
                .execute(inner.pool())
                .await
                .unwrap();
        }
    }
}

impl Fixture {
    /// Store `count` workouts of `sport`, one a day, ending `ago` days ago.
    async fn trained(&self, sport: SportType, count: i64, ago: i64) {
        for day in ago..ago + count {
            let workout = ActivityBuilder::new(
                format!("{sport:?}-{day}"),
                "Workout",
                sport.clone(),
                Timestamp::now() - Elapsed::days(day),
                3_600,
                "strava",
            )
            .distance_meters(10_000.0)
            .build();
            self.resources
                .common
                .repos
                .activity_cache
                .upsert_activities(
                    self.user_id,
                    &self.tenant_id,
                    "strava",
                    slice::from_ref(&workout),
                )
                .await
                .unwrap();
        }
    }

    /// Land a workout found at `now`, in a store that already held data.
    async fn land_at(&self, id: &str, now: Timestamp) {
        let start = now - Elapsed::hours(2);
        let session = LandedSession {
            provider: "strava".to_owned(),
            activity_id: id.to_owned(),
            start,
            sport: SportType::Run,
            lasted: Elapsed::hours(1),
            first_in_store: false,
            found: now,
        };
        self.engine
            .land(self.user_id, self.tenant_id, session, now)
            .await;
    }

    async fn land(&self, id: &str) {
        self.land_at(id, Timestamp::now()).await;
    }

    async fn thread(&self) -> Option<String> {
        find_personal_thread(
            &self.resources.common.repos,
            &self.user_id.to_string(),
            self.tenant_id,
        )
        .await
        .unwrap()
        .map(|thread| thread.id)
    }

    /// The offers stored in the athlete's own thread.
    async fn offers(&self) -> Vec<MessageRecord> {
        let Some(thread) = self.thread().await else {
            return Vec::new();
        };
        self.resources
            .common
            .repos
            .chat
            .get_recent_messages(
                &thread,
                &self.user_id.to_string(),
                self.tenant_id,
                50,
                TransportPolicy::FirstPartyOnly,
            )
            .await
            .unwrap()
            .into_iter()
            .filter(|message| message.role == "assistant" && message.content.contains("Mostly"))
            .collect()
    }

    async fn select(&self, agent: Uuid) {
        self.resources
            .common
            .repos
            .tenants
            .set_selected_agent(self.tenant_id, self.user_id, Some(&agent.to_string()))
            .await
            .unwrap();
    }

    async fn lead(&self) -> Option<String> {
        self.resources
            .common
            .repos
            .tenants
            .get_selected_agent(self.tenant_id, self.user_id)
            .await
            .unwrap()
    }

    /// Give the athlete a personal thread before any landing forges one.
    async fn own_thread(&self) {
        let user = self.user_id.to_string();
        let chat = &self.resources.common.repos.chat;
        let thread = chat
            .create_conversation(&user, self.tenant_id, "Mine", "mock-model", None, None)
            .await
            .unwrap()
            .id;
        chat.designate_personal_conversation(&thread, &user, self.tenant_id)
            .await
            .unwrap();
    }

    /// The team step as answered long ago.
    async fn onboarded_long_ago(&self) {
        const SQL: &str = "UPDATE user_onboarding SET updated_at = '2026-01-01 00:00:00'";
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(inner) => {
                sqlx::query(SQL).execute(inner.pool()).await.unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(inner) => {
                sqlx::query(SQL).execute(inner.pool()).await.unwrap();
            }
        }
    }

    /// Record the first post about their data as made now.
    async fn first_post_made(&self) {
        let claims = &self.resources.common.repos.platform_post_claims;
        let (tenant, user, now) = (self.tenant_id, self.user_id, Timestamp::now());
        let purpose = PostPurpose::FirstSync.as_str();
        let lease = claims
            .claim_platform_post_once(
                tenant,
                user,
                purpose,
                PostPurpose::NO_SUBJECT,
                now - PostPurpose::CLAIM_LEASE,
                now,
            )
            .await
            .unwrap()
            .expect("the first post's claim");
        claims
            .mark_platform_post_posted(tenant, user, purpose, PostPurpose::NO_SUBJECT, &lease, now)
            .await
            .unwrap();
    }

    /// Pick the Mobility agent, on the team already, as a typed command does.
    async fn pick_mobility_by_hand(&self) {
        let repos = &self.resources.common.repos;
        install_catalogue_agent(repos, self.mobility, self.user_id, self.tenant_id).await;
        let answer = self.say("/agent add @mobility-agent").await;
        assert!(
            answer.contains("Mobility Agent"),
            "bug: not picked: {answer}"
        );
    }

    /// Send `content` in the athlete's own thread, typed or tapped, and
    /// return what answered it.
    async fn say(&self, content: &str) -> String {
        let thread = self.thread().await.expect("the personal thread");
        let response = AxumTestRequest::post(&format!("/api/chat/conversations/{thread}/messages"))
            .header("authorization", &self.auth)
            .json(&json!({ "content": content }))
            .send(ChatRoutes::routes(Arc::clone(&self.resources)))
            .await;
        assert_eq!(response.status_code(), StatusCode::OK, "{content}");
        let turn: TurnResponse = response.json();
        turn.assistant.message.content
    }
}

#[tokio::test]
async fn a_runner_led_by_another_agent_is_asked_once_with_two_buttons() {
    let fx = setup().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.trained(SportType::Ride, 2, 10).await;

    fx.land("r1").await;

    let offers = fx.offers().await;
    assert_eq!(offers.len(), 1, "bug: the runner was not asked");
    assert!(
        offers[0]
            .content
            .ends_with("Road Running Agent instead of Mobility Agent?"),
        "bug: the offer names the wrong agents: {}",
        offers[0].content
    );
    let blocks: Value =
        serde_json::from_str(offers[0].content_blocks.as_deref().expect("buttons")).unwrap();
    let buttons: Vec<(&str, &str)> = blocks[0]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["label"].as_str().unwrap(), b["value"].as_str().unwrap()))
        .collect();
    assert_eq!(
        buttons,
        [("Yes, switch", SWITCH), ("Keep Mobility Agent", KEEP)]
    );

    fx.land("r2").await;
    assert_eq!(
        fx.offers().await.len(),
        1,
        "bug: the athlete was asked twice"
    );
    assert_eq!(
        fx.lead().await,
        Some(fx.mobility.to_string()),
        "bug: an offer nobody answered changed the lead"
    );
}

#[tokio::test]
async fn nothing_is_offered_until_one_sport_is_clearly_theirs() {
    let fx = setup().await;
    fx.trained(SportType::Run, 3, 1).await;
    fx.trained(SportType::Ride, 3, 10).await;
    fx.land("even").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: an even split was offered an agent"
    );

    fx.trained(SportType::Run, 5, 20).await;
    fx.land("runner").await;
    assert_eq!(
        fx.offers().await.len(),
        1,
        "bug: the look that found no sport settled the offer"
    );
}

#[tokio::test]
async fn a_lead_that_fits_settles_the_offer_for_good() {
    let fx = setup().await;
    fx.select(fx.road).await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.land("r1").await;
    assert!(fx.offers().await.is_empty());

    // Later they pick another lead themselves: that is their choice.
    fx.select(fx.mobility).await;
    fx.land("r2").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: a lead changed by hand was questioned"
    );
}

#[tokio::test]
async fn an_agent_the_athlete_made_is_never_questioned() {
    let fx = setup().await;
    select_own_agent(&fx.resources.common.repos, fx.user_id, fx.tenant_id).await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.land("r1").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: the athlete's own agent was questioned"
    );
}

#[tokio::test]
async fn an_athlete_past_their_first_month_is_not_asked() {
    let fx = setup().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.land_at("late", Timestamp::now() + Elapsed::days(31))
        .await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: a settled athlete was asked to change their lead"
    );
}

#[tokio::test]
async fn an_athlete_writing_in_the_thread_is_asked_at_a_later_landing() {
    let fx = setup().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.own_thread().await;
    fx.say("How was my week?").await;

    fx.land("during").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: the offer cut into the athlete's conversation"
    );
    fx.land_at("after", Timestamp::now() + Elapsed::hours(1))
        .await;
    assert_eq!(
        fx.offers().await.len(),
        1,
        "bug: a held offer was never made"
    );
}

#[tokio::test]
async fn yes_puts_the_agent_on_the_team_and_makes_it_lead() {
    let fx = setup().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.land("r1").await;
    let before = fx.provider.calls_so_far();

    let answer = fx.say(SWITCH).await;

    assert!(
        answer.contains("Road Running Agent"),
        "bug: the switch is not confirmed by name: {answer}"
    );
    assert_eq!(fx.provider.calls_so_far(), before, "bug: a model ran");
    let road = fx.road.to_string();
    assert_eq!(fx.lead().await.as_deref(), Some(road.as_str()));
    let repos = &fx.resources.common.repos;
    assert!(
        repos
            .store_listings
            .holds_install(&road, fx.user_id, fx.tenant_id)
            .await
            .unwrap(),
        "bug: the new lead is not on the team"
    );
    let thread = fx.thread().await.unwrap();
    let bound = repos
        .chat
        .get_conversation(&thread, &fx.user_id.to_string(), fx.tenant_id)
        .await
        .unwrap()
        .unwrap()
        .agent_id;
    assert_eq!(
        bound,
        Some(road),
        "bug: the thread is still answered by the old lead"
    );
}

#[tokio::test]
async fn keep_changes_nothing_and_says_who_stays() {
    let fx = setup().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.land("r1").await;
    let before = fx.provider.calls_so_far();

    assert_eq!(fx.say(KEEP).await, "Mobility Agent stays.");

    assert_eq!(fx.provider.calls_so_far(), before, "bug: a model ran");
    assert_eq!(fx.lead().await, Some(fx.mobility.to_string()));
}

#[tokio::test]
async fn a_lead_picked_against_a_known_sport_is_never_questioned() {
    let fx = setup().await;
    fx.trained(SportType::Run, 6, 1).await;
    let response = AxumTestRequest::put("/api/me/onboarding/steps/coach_proposal")
        .header("authorization", &fx.auth)
        .json(&json!({ "status": "complete", "agent_id": fx.mobility.to_string() }))
        .send(OnboardingRoutes::routes(Arc::clone(&fx.resources)))
        .await;
    assert_eq!(response.status_code(), StatusCode::NO_CONTENT);

    fx.land("r1").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: a runner who picked Mobility knowingly was asked to change"
    );
}

#[tokio::test]
async fn a_lead_picked_by_hand_once_activities_are_in_is_never_questioned() {
    let fx = setup().await;
    fx.own_thread().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.pick_mobility_by_hand().await;

    fx.land_at("r1", Timestamp::now() + Elapsed::hours(1)).await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: a lead picked by hand after the runs were in was questioned"
    );
}

#[tokio::test]
async fn a_lead_picked_by_hand_before_any_activity_is_still_asked_about() {
    let fx = setup().await;
    fx.own_thread().await;
    fx.pick_mobility_by_hand().await;
    fx.trained(SportType::Run, 6, 1).await;

    fx.land_at("r1", Timestamp::now() + Elapsed::hours(1)).await;
    assert_eq!(
        fx.offers().await.len(),
        1,
        "bug: a pick made with no sport to go by settled the offer"
    );
}

#[tokio::test]
async fn an_athlete_who_connected_late_is_new_once_their_data_lands() {
    let fx = setup().await;
    fx.onboarded_long_ago().await;
    fx.trained(SportType::Run, 6, 1).await;
    fx.land("before").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: an athlete long past onboarding was asked"
    );

    fx.first_post_made().await;
    fx.land("after").await;
    assert_eq!(
        fx.offers().await.len(),
        1,
        "bug: a late connector is never asked"
    );
}

/// An agent that lists the sport among others is not made for it: a swimmer
/// is not asked to put the strength agent in front.
#[tokio::test]
async fn a_sport_with_no_agent_of_its_own_asks_nothing() {
    let fx = setup().await;
    fx.trained(SportType::Swim, 6, 1).await;
    fx.land("s1").await;
    assert!(
        fx.offers().await.is_empty(),
        "bug: a swimmer was offered an agent that only lists swimming among others"
    );
}
