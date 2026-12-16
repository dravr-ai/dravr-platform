// ABOUTME: A recorded group turn cut while storing its question: one row, one room entry, one post, one answer
// ABOUTME: Resumes each prefix a dead run can leave, and cuts live and delivered turns while the post is parked
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The question of a turn cut on its way through storing it (carnet#2136).
//!
//! A recorded turn in a connected group's room stores its question in four
//! steps: the chat row, its room entry, the claim on the turn's row, and the
//! post into the group's chat. A run can die, or be cut by a drain, a hang-up
//! or a stop, between any two of them, and another run then takes the turn
//! over. This suite leaves each prefix a dead run can leave and delivers the
//! turn, then cuts running turns while their post is held in the chat's API,
//! and counts what the athlete, the room and the chat end up with: one of
//! each. A run that died between the claim and the post leaves the chat
//! without it, since a question posted twice is worse than one kept in the
//! app.

#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use axum::body::to_bytes;
use axum::http::StatusCode;
use pierre_chat_pipeline::turn_stop::question_blocks;
use pierre_core::models::{AddMessageParams, CarriedReads, STOPPED_TURN_FINISH_REASON};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::ResumableTurnRow;
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::connected_room::{
    answered, drained, Holds, Instance, Lease, Tally, ONCE, QUESTION, WAIT,
};
use crate::helpers::axum_test::AxumTestRequest;

/// How far a run that died got with its question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Died {
    BeforeTheRow,
    AfterTheRow,
    AfterTheRoomEntry,
    AfterTheClaim,
}

impl Instance {
    /// Take `row` as a run that then died: its lease as `lease` leaves it,
    /// its question as far as `died` says.
    async fn leave(&self, row: &ResumableTurnRow, died: Died, lease: Lease) {
        self.claimed_by_a_dead_run(row).await;
        if died == Died::AfterTheRow {
            self.store_the_row(&row.turn_id).await;
        }
        if died >= Died::AfterTheRoomEntry {
            self.store_the_question(&row.turn_id).await;
        }
        if died == Died::AfterTheClaim {
            let first = self.claim_the_question(row).await;
            assert!(first, "test setup bug: the dead run never took the post");
        }
        self.let_go(row, lease).await;
    }

    /// Store the question's row alone, as a turn stores it.
    async fn store_the_row(&self, turn_id: &str) {
        let user = self.athlete.to_string();
        let blocks = question_blocks(&user, None);
        let params = AddMessageParams {
            tenant_id: self.tenant,
            conversation_id: &self.conversation_id,
            user_id: &user,
            role: "user",
            content: QUESTION,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: blocks.as_deref(),
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web"),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        };
        self.repos()
            .chat
            .add_question(turn_id, &params, &CarriedReads::default())
            .await
            .unwrap();
    }
}

/// Deliver a turn whose first run died at `died` and expect `expected`,
/// however that run's lease ended.
async fn assert_resumed(died: Died, expected: &Tally) {
    for lease in [Lease::Released, Lease::Lapsed] {
        let instance = Instance::boot(Holds::Nothing).await;
        let row = instance.recorded().await;
        instance.leave(&row, died, lease).await;

        instance.finishes(&row.id, &instance.delivery_body()).await;

        assert_eq!(
            &instance.tally().await,
            expected,
            "bug: a turn whose first run died {died:?}, its lease {lease:?}, is resumed wrong"
        );
    }
}

/// The fixture, with nothing cut: what every other test here is read against.
#[tokio::test(flavor = "multi_thread")]
async fn an_uncut_turn_stores_posts_and_answers_once() {
    let instance = Instance::boot(Holds::Nothing).await;
    let stream = instance.ask().await;
    let body = timeout(WAIT, to_bytes(stream.into_body(), usize::MAX))
        .await
        .expect("the stream never ended")
        .unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("event: done"),
        "test setup bug: the turn is not served: {body}"
    );
    instance.settled().await;
    assert_eq!(
        instance.tally().await,
        ONCE,
        "test setup bug: an uncut turn does not store, post and answer once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_before_its_question_is_resumed_whole() {
    assert_resumed(Died::BeforeTheRow, &ONCE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_row_still_reaches_the_room_and_the_chat() {
    assert_resumed(Died::AfterTheRow, &ONCE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_room_entry_still_reaches_the_chat() {
    assert_resumed(Died::AfterTheRoomEntry, &ONCE).await;
}

/// The one gap left open on purpose: the run that took the post died before
/// making it, and nothing tells a later run it was never made.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_claim_is_answered_and_never_posted_twice() {
    let kept_in_the_app = Tally { posts: 0, ..ONCE };
    assert_resumed(Died::AfterTheClaim, &kept_in_the_app).await;
}

/// Two runs of one turn store its question at once: the one that finds it
/// already recorded leaves the post to the other, and still answers. The
/// trigger is the other run, recording the question as soon as it is stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_finds_the_question_already_recorded_does_not_post_it() {
    let instance = Instance::boot(Holds::Nothing).await;
    let row = instance.recorded().await;
    match instance.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => {
            sqlx::query(
                "CREATE TRIGGER other_run_records AFTER INSERT ON chat_messages \
                 WHEN NEW.role = 'user' BEGIN \
                 UPDATE messaging_resumable_turns SET question_message_id = NEW.id \
                 WHERE turn_id = NEW.id; END",
            )
            .execute(db.pool())
            .await
            .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => {
            for statement in [
                "CREATE FUNCTION other_run_records() RETURNS trigger AS $$ BEGIN \
                 UPDATE messaging_resumable_turns SET question_message_id = NEW.id \
                 WHERE turn_id = NEW.id; RETURN NEW; END $$ LANGUAGE plpgsql",
                "CREATE TRIGGER other_run_records AFTER INSERT ON chat_messages \
                 FOR EACH ROW WHEN (NEW.role = 'user') EXECUTE FUNCTION other_run_records()",
            ] {
                sqlx::query(statement).execute(db.pool()).await.unwrap();
            }
        }
    }

    instance.finishes(&row.id, &instance.delivery_body()).await;

    assert_eq!(
        instance.tally().await,
        Tally { posts: 0, ..ONCE },
        "bug: a run posted a question another run had already recorded"
    );
}

/// A live turn the drain cuts while the chat holds its question is handed off
/// at once, the drain waits for the post, and the next instance answers the
/// question without posting it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_while_a_live_turn_posts_its_question_posts_it_once() {
    let instance = Instance::boot(Holds::Question).await;
    let stream = instance.ask().await;
    instance.poster.is_holding().await;

    let drain = instance.drain();
    let hand_off = instance.task("-e1").await;
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    assert!(
        !drain.is_finished(),
        "bug: the drain let the instance go while the post was running"
    );
    instance.poster.release();
    let report = drained(drain).await;
    assert_eq!(report.abandoned, 0, "bug: the post was lost: {report:?}");
    drop(stream);

    let next = instance.sibling().await;
    next.finishes(&hand_off.turn_id(), &hand_off.delivery_body())
        .await;
    assert_eq!(
        next.tally().await,
        ONCE,
        "bug: a drain during the post lost or repeated the question"
    );
}

/// The same drain, under a turn Cloud Tasks delivered: its request answers
/// `drained` while the post runs on.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_while_a_delivered_turn_posts_its_question_posts_it_once() {
    let instance = Instance::boot(Holds::Question).await;
    let row = instance.recorded().await;
    let delivery = instance.deliver(&row.id, &instance.delivery_body());
    instance.poster.is_holding().await;

    let drain = instance.drain();
    let (status, answer) = answered(delivery).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["status"], "drained", "{answer}");
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    assert!(
        !drain.is_finished(),
        "bug: the drain let the instance go while the post was running"
    );
    instance.poster.release();
    let report = drained(drain).await;
    assert_eq!(report.abandoned, 0, "bug: the post was lost: {report:?}");

    let next = instance.sibling().await;
    next.finishes(&row.id, &next.delivery_body()).await;
    assert_eq!(
        next.tally().await,
        ONCE,
        "bug: a drain during a delivered turn's post lost or repeated the question"
    );
}

/// The athlete closes the app while the chat holds their question: the turn
/// is handed off, the post goes through, and the delivery answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_hang_up_while_the_question_is_posted_posts_it_once() {
    let instance = Instance::boot(Holds::Question).await;
    let stream = instance.ask().await;
    instance.poster.is_holding().await;

    drop(stream);
    let hand_off = instance.task("-e1").await;
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    instance.poster.release();
    instance.settled().await;

    instance
        .finishes(&hand_off.turn_id(), &hand_off.delivery_body())
        .await;
    assert_eq!(
        instance.tally().await,
        ONCE,
        "bug: a hang-up during the post lost or repeated the question"
    );
}

/// The athlete stops the turn while the chat holds their question: the stream
/// ends on the stop without waiting for the chat, the question they sent still
/// reaches it once, and nothing answers it, not even the turn's own watch.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_the_question_is_posted_posts_it_once_and_answers_nothing() {
    let instance = Instance::boot(Holds::Question).await;
    let stream = instance.ask().await;
    instance.poster.is_holding().await;

    let stopped = AxumTestRequest::post(&format!(
        "/api/chat/conversations/{}/stop",
        instance.conversation_id
    ))
    .header("authorization", &format!("Bearer {}", instance.token))
    .send(instance.chat.clone())
    .await;
    assert_eq!(stopped.status_code(), StatusCode::OK, "the stop is taken");
    let stopped: Value = stopped.json();
    assert_eq!(stopped, json!({ "stopped": true }), "the turn is stopped");
    let body = timeout(WAIT, to_bytes(stream.into_body(), usize::MAX))
        .await
        .expect("bug: a stopped turn waits for the chat before its stream ends")
        .unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("event: done"),
        "bug: a stopped turn's stream does not end as served: {body}"
    );
    assert_eq!(
        instance.poster.questions(),
        0,
        "test setup bug: the turn was stopped after its post, not during it"
    );
    instance.poster.release();
    instance.settled().await;

    let unanswered = Tally {
        answers: 0,
        answer_entries: 0,
        answer_posts: 0,
        ..ONCE
    };
    assert_eq!(
        instance.tally().await,
        unanswered,
        "bug: a stop during the post lost, repeated or answered the question"
    );
    let watch = instance.task("-w").await;
    instance
        .finishes(&watch.turn_id(), &watch.delivery_body())
        .await;
    assert_eq!(
        instance.tally().await,
        unanswered,
        "bug: the watch ran a turn its athlete had stopped"
    );
    let notices = instance
        .messages()
        .await
        .iter()
        .filter(|m| m.finish_reason.as_deref() == Some(STOPPED_TURN_FINISH_REASON))
        .count();
    assert_eq!(notices, 1, "the question is closed by one stopped notice");
}
