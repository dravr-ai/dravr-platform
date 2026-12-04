// ABOUTME: GET /api/coach/unread end to end: athletes whose own words in their one-athlete room the coach has not read
// ABOUTME: Pins what counts (member words the coach may read, past the coach's marker) and that reading the room clears it (carnet#1988)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The « Mes athlètes » badge (carnet#1988).
//!
//! The coach reads the count the server serves; these tests write room
//! entries the way every surface's fan-out does, then read the count, open
//! the room and mark it read up to an entry, as a room thread does.
#![cfg(feature = "tools-groups")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use pierre_core::models::groups::{NewGroupTranscriptEntry, TranscriptSpeaker};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_mcp_server::routes::coach_unread::CoachUnreadRoutes;
use serde_json::{json, Value};
use tokio::time::sleep;
use uuid::Uuid;

use crate::common::{create_test_server_resources, issue_test_api_key};
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, get, group_agent, join, person, post, Person,
};
use crate::helpers::room_reads::room_page;

/// A coach, the agent their rooms answer with, and the routes a coach's
/// client reads the badge and its rooms through.
struct Desk {
    res: Arc<ServerContext>,
    router: Router,
    coach: Person,
    agent: String,
}

async fn desk(tag: &str) -> Desk {
    let res = create_test_server_resources().await.unwrap();
    let coach = coach(&res, &format!("casey@{tag}.test"), "Casey Coach").await;
    let agent = group_agent(&res, &coach).await;
    let router =
        CoachUnreadRoutes::routes(Arc::clone(&res)).merge(ChatRoutes::routes(Arc::clone(&res)));
    Desk {
        res,
        router,
        coach,
        agent,
    }
}

impl Desk {
    /// A room the coach coaches, holding `athletes`, sharing with the coach.
    async fn room(&self, athletes: &[&Person]) -> Uuid {
        let group = coached_group(
            &self.res,
            self.coach.tenant,
            self.coach.id,
            &self.agent,
            "Room",
        )
        .await;
        for athlete in athletes {
            join(&self.res, group, athlete.id, athlete.tenant, true).await;
        }
        group
    }

    async fn athlete(&self, name: &str) -> Person {
        let email = format!("{}@{}.test", name.to_lowercase(), self.coach.id.simple());
        person(&self.res, &email, name).await
    }

    /// One entry in `group`'s room attributed to `author`, and its id.
    async fn entry(&self, group: Uuid, author: &Person, speaker: TranscriptSpeaker) -> Uuid {
        let repos = &self.res.common.repos;
        let group_id = group.to_string();
        repos
            .groups
            .append_transcript_entry(&NewGroupTranscriptEntry {
                group_id: &group_id,
                tenant_id: &author.tenant.to_string(),
                author_user_id: author.id,
                speaker,
                content: "séance faite, jambes lourdes",
                source_conversation_id: None,
                source_message_id: None,
                origin: None,
                transport_policy: TransportPolicy::AnyTransport,
                carried: &[],
            })
            .await
            .unwrap();
        // Written one after another, each entry lands at its own instant.
        sleep(Duration::from_millis(5)).await;
        room_page(repos, &group_id, author.id, None, 1)
            .await
            .unwrap()
            .first()
            .expect("the entry just written")
            .id
    }

    /// `GET /api/coach/unread` as the coach.
    async fn unread(&self) -> Value {
        let (status, body) = get(&self.router, "/api/coach/unread", &self.coach.auth).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            body["unread_athletes"].as_u64().unwrap(),
            u64::try_from(body["athletes"].as_array().unwrap().len()).unwrap(),
            "the count is the athletes listed"
        );
        body
    }

    /// The coach's own copy of `group`'s room, opened as a client opens it.
    async fn open_room(&self, group: Uuid) -> String {
        let (status, body) = post(
            &self.router,
            &format!("/api/chat/groups/{group}/room"),
            &self.coach.auth,
            &json!({}),
        )
        .await;
        assert!(status == 200 || status == 201, "{status}: {body}");
        body["id"].as_str().unwrap().to_owned()
    }

    /// Mark the coach's copy read up to room entry `entry`.
    async fn read_up_to(&self, conversation: &str, entry: Uuid) {
        let (status, body) = post(
            &self.router,
            &format!("/api/chat/conversations/{conversation}/read"),
            &self.coach.auth,
            &json!({ "up_to_entry_id": entry.to_string() }),
        )
        .await;
        assert_eq!(status, 204, "{body}");
    }
}

fn listed(body: &Value) -> Vec<(String, String)> {
    body["athletes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["user_id"].as_str().unwrap().to_owned(),
                a["group_id"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// An athlete who wrote in their room counts — even before the coach ever
/// opened it, naming the room to open — until the coach reads the room up to
/// their words, and counts again when they write again.
#[tokio::test]
async fn an_athlete_counts_until_the_coach_reads_their_room_up_to_their_words() {
    let desk = desk("unread-read").await;
    let lea = desk.athlete("Lea").await;
    let group = desk.room(&[&lea]).await;
    assert_eq!(desk.unread().await["unread_athletes"], 0, "nothing written");

    let first = desk.entry(group, &lea, TranscriptSpeaker::Member).await;
    let body = desk.unread().await;
    assert_eq!(body["unread_athletes"], 1, "a room never opened is unread");
    assert_eq!(
        listed(&body),
        vec![(lea.id.to_string(), group.to_string())],
        "the room to open is named"
    );

    let room = desk.open_room(group).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        1,
        "opening the room is not reading it"
    );

    desk.read_up_to(&room, first).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        0,
        "reading up to the athlete's words clears them"
    );

    desk.entry(group, &lea, TranscriptSpeaker::Member).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        1,
        "new words past the marker"
    );
}

/// The agent's replies to the athlete and the coach's own words are not the
/// athlete writing, and do not count.
#[tokio::test]
async fn agent_replies_and_the_coachs_own_words_do_not_count() {
    let desk = desk("unread-speakers").await;
    let lea = desk.athlete("Lea").await;
    let group = desk.room(&[&lea]).await;

    desk.entry(group, &lea, TranscriptSpeaker::Coach).await;
    desk.entry(group, &desk.coach, TranscriptSpeaker::Member)
        .await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        0,
        "the agent's replies and the coach's own words never count"
    );
}

/// A room with several athletes is no athlete's room with the coach.
#[tokio::test]
async fn a_room_with_several_athletes_does_not_count() {
    let desk = desk("unread-several").await;
    let (lea, max) = (desk.athlete("Lea").await, desk.athlete("Max").await);
    let group = desk.room(&[&lea, &max]).await;

    desk.entry(group, &lea, TranscriptSpeaker::Member).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        0,
        "a room with several athletes never counts"
    );
}

/// An athlete with words unread in two of the coach's rooms counts once,
/// named with the room holding the newest words.
#[tokio::test]
async fn an_athlete_in_two_of_the_coachs_rooms_counts_once() {
    let desk = desk("unread-twice").await;
    let lea = desk.athlete("Lea").await;
    let max = desk.athlete("Max").await;
    let (older, newer, other) = (
        desk.room(&[&lea]).await,
        desk.room(&[&lea]).await,
        desk.room(&[&max]).await,
    );

    desk.entry(older, &lea, TranscriptSpeaker::Member).await;
    desk.entry(other, &max, TranscriptSpeaker::Member).await;
    desk.entry(newer, &lea, TranscriptSpeaker::Member).await;
    let body = desk.unread().await;
    assert_eq!(body["unread_athletes"], 2, "{body}");
    assert_eq!(
        listed(&body),
        vec![
            (lea.id.to_string(), newer.to_string()),
            (max.id.to_string(), other.to_string()),
        ],
        "each athlete once, the newest words first"
    );
}

/// Words the room's consent rule keeps from the coach never count: an entry
/// with no audience record reaches its author alone, and an athlete who does
/// not share with the coach (and not with the room) is not read by them.
#[tokio::test]
async fn words_the_coach_may_not_read_do_not_count() {
    let desk = desk("unread-withheld").await;
    let lea = desk.athlete("Lea").await;
    let group = desk.room(&[&lea]).await;
    let entry = desk.entry(group, &lea, TranscriptSpeaker::Member).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        1,
        "words the coach may read count"
    );

    forget_audience(&desk.res, entry).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        0,
        "an entry written before records existed reaches its author alone"
    );

    let max = desk.athlete("Max").await;
    let quiet = coached_group(
        &desk.res,
        desk.coach.tenant,
        desk.coach.id,
        &desk.agent,
        "Quiet",
    )
    .await;
    join(&desk.res, quiet, max.id, max.tenant, false).await;
    desk.entry(quiet, &max, TranscriptSpeaker::Member).await;
    assert_eq!(
        desk.unread().await["unread_athletes"],
        0,
        "an athlete who does not share with the coach is not read by them"
    );
}

/// An outside client acting for the coach is refused as the morning digest
/// refuses it, and a caller who coaches no room may not read a roster.
#[tokio::test]
async fn an_outside_client_and_a_caller_who_coaches_no_room_are_refused() {
    let desk = desk("unread-refused").await;
    let lea = desk.athlete("Lea").await;
    let group = desk.room(&[&lea]).await;
    desk.entry(group, &lea, TranscriptSpeaker::Member).await;

    let api_key = issue_test_api_key(&desk.res.agent.database, desk.coach.id, "coach script")
        .await
        .unwrap();
    let (status, body) = get(&desk.router, "/api/coach/unread", &api_key).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(body["details"]["reason"], "external_transport", "{body}");

    let (status, _) = get(&desk.router, "/api/coach/unread", &lea.auth).await;
    assert_eq!(status, 403, "an athlete coaches no room");
}

/// Mark `entry` as written before audience records existed.
async fn forget_audience(res: &Arc<ServerContext>, entry: Uuid) {
    const FORGET_SQL: &str =
        "UPDATE group_transcript_entries SET audience_recorded = FALSE WHERE id = $1";
    match res.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(FORGET_SQL)
                .bind(entry.to_string())
                .execute(db.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            sqlx::query(FORGET_SQL)
                .bind(entry)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
}
