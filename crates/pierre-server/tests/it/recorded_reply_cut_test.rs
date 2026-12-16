// ABOUTME: A recorded group turn cut once its reply is stored: the reply still reaches the room and the chat, once each
// ABOUTME: Resumes each prefix a dead run can leave, cuts live turns while the post is held, and checks what stays in the app
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The reply of a turn cut on its way through storing it (carnet#2140).
//!
//! A recorded turn in a connected group's room stores its reply in three
//! steps: the chat row, its room entry, and the post into the group's chat.
//! Whoever takes a cut turn over finds the reply under the id the turn gives
//! it and makes the copies that are missing, under the rules the first run
//! made them by. A run that died between the entry and the post leaves the
//! chat without the reply, since one posted twice is worse than one kept in
//! the app.

#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use axum::http::StatusCode;
use dravr_tronc::dates::Timestamp;
use pierre_chat_pipeline::stages::deterministic_reply::DETERMINISTIC_FINISH_REASON;
use pierre_core::models::groups::{
    CoachConsents, GroupMember, GroupRole, NewGroupTranscriptEntry, RoomEntryBody,
    TranscriptOrigin, TranscriptSpeaker,
};
use pierre_core::models::{
    AddMessageParams, CarriedRead, CarriedReads, ConversationTurnId, MessageRecord,
};
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{ReplyFence, ResumableTurnRow};
use uuid::Uuid;

use crate::common::create_test_user_with_plan;
use crate::connected_room::{
    answered, drained, Holds, Instance, Lease, Tally, ANSWER, DEAD_RUN, ONCE,
};
use crate::helpers::room_reads::room_page;

/// Everything once but the answer's post: it stayed in the app.
const KEPT_IN_THE_APP: Tally = Tally {
    answer_posts: 0,
    ..ONCE
};

/// Symptoms the platform answers itself, with no model asked.
const RED_FLAG: &str = "I have chest pain and I feel dizzy during my runs, should I push through?";

/// What the dead run's reply was drawn from, as its row says it.
struct Drawn {
    reads: Vec<CarriedRead>,
    sources: Vec<String>,
    policy: TransportPolicy,
    /// `None` for a model's reply; what the platform's own are stamped with.
    finish_reason: Option<&'static str>,
}

impl Drawn {
    /// From nothing anyone else's, nor kept to Dravr's members.
    const fn from_nothing() -> Self {
        Self {
            reads: Vec::new(),
            sources: Vec::new(),
            policy: TransportPolicy::AnyTransport,
            finish_reason: None,
        }
    }
}

impl Instance {
    /// A turn whose first run stored its question and its reply, then died.
    async fn answered_by_a_dead_run(&self, drawn: &Drawn) -> (ResumableTurnRow, MessageRecord) {
        let row = self.recorded().await;
        self.claimed_by_a_dead_run(&row).await;
        self.store_the_question(&row.turn_id).await;
        assert!(
            self.claim_the_question(&row).await,
            "test setup bug: the dead run never took the question's post"
        );
        let reply_id = turn_of(&row).reply_id();
        let fence = ReplyFence {
            tenant_id: self.tenant,
            row_id: &row.id,
            leased_by: DEAD_RUN,
            lease_until_ms: Timestamp::now().epoch_millis() - 10_000,
            reply_id: Some(&reply_id),
        };
        let user = self.athlete.to_string();
        let reply = self
            .repos()
            .chat
            .add_fenced_message_about(
                &self.answer(&user, drawn),
                &CarriedReads::made_here(drawn.reads.clone()),
                &fence,
            )
            .await
            .unwrap()
            .expect("test setup bug: the dead run lost the turn before it replied");
        assert_eq!(
            reply.id, reply_id,
            "bug: the reply is not stored under the id a later run looks for"
        );
        (row, reply)
    }

    /// The agent's answer, as a row of the athlete's thread.
    fn answer<'a>(&'a self, user: &'a str, drawn: &'a Drawn) -> AddMessageParams<'a> {
        AddMessageParams {
            tenant_id: self.tenant,
            conversation_id: &self.conversation_id,
            user_id: user,
            role: "assistant",
            content: ANSWER,
            token_count: None,
            finish_reason: drawn.finish_reason,
            prompt_tokens: None,
            model: Some("mock-model"),
            content_blocks: None,
            transport_policy: drawn.policy,
            channel_type: Some("web"),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &drawn.sources,
        }
    }

    /// A member of the group besides its owner, sharing with it or not.
    async fn joined_by(&self, shares: bool) -> Uuid {
        let email = format!("room-member-{}@example.com", Uuid::new_v4());
        let (member, _, tenant) =
            create_test_user_with_plan(&self.resources.agent.database, &email, "professional")
                .await
                .unwrap();
        let now = Timestamp::now();
        self.repos()
            .groups
            .add_member(&GroupMember {
                id: Uuid::new_v4(),
                group_id: self.group,
                user_id: member,
                tenant_id: tenant.to_string(),
                role: GroupRole::Member,
                peer_sharing_consent: shares,
                coach_sharing_consent: true,
                coach_sharing_consent_at: None,
                coach_consents: CoachConsents::default(),
                consent_given_at: now,
                joined_at: now,
                left_at: None,
                display_name: None,
            })
            .await
            .unwrap();
        member
    }

    /// Whether `viewer` reads the answer in the group's room.
    async fn reads_the_answer(&self, viewer: Uuid) -> bool {
        room_page(self.repos(), &self.group.to_string(), viewer, None, 50)
            .await
            .unwrap()
            .iter()
            .any(|entry| match &entry.body {
                RoomEntryBody::Shared(shared) => shared.content == ANSWER,
                RoomEntryBody::Withheld => false,
            })
    }

    /// Make every write of a room entry fail, as a database refusing it does.
    async fn refuse_room_entries(&self) {
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => {
                sqlx::query(
                    "CREATE TRIGGER refuse_entry BEFORE INSERT ON group_transcript_entries \
                     BEGIN SELECT RAISE(ABORT, 'room entry refused by the test'); END",
                )
                .execute(db.pool())
                .await
                .unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                for statement in [
                    "CREATE FUNCTION refuse_entry() RETURNS trigger AS $$ BEGIN \
                     RAISE EXCEPTION 'room entry refused by the test'; END $$ LANGUAGE plpgsql",
                    "CREATE TRIGGER refuse_entry BEFORE INSERT ON group_transcript_entries \
                     FOR EACH ROW EXECUTE FUNCTION refuse_entry()",
                ] {
                    sqlx::query(statement).execute(db.pool()).await.unwrap();
                }
            }
        }
    }

    /// Let room entries be written again.
    async fn accept_room_entries(&self) {
        match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => {
                sqlx::query("DROP TRIGGER refuse_entry")
                    .execute(db.pool())
                    .await
                    .unwrap();
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                sqlx::query("DROP TRIGGER refuse_entry ON group_transcript_entries")
                    .execute(db.pool())
                    .await
                    .unwrap();
            }
        }
    }

    /// Assert no turn of the thread was closed with the interrupted notice.
    async fn has_no_interrupted_notice(&self) {
        let notices = self
            .messages()
            .await
            .iter()
            .filter(|m| m.finish_reason.as_deref() == Some("interrupted"))
            .count();
        assert_eq!(
            notices, 0,
            "bug: an answered turn left an interrupted notice under the next question"
        );
    }

    /// Deliver `row`, its dead run's lease lapsed, to its end, and count.
    async fn tally_once_delivered(&self, row: &ResumableTurnRow) -> Tally {
        self.let_go(row, Lease::Lapsed).await;
        self.finishes(&row.id, &self.delivery_body()).await;
        self.settled().await;
        self.tally().await
    }
}

fn turn_of(row: &ResumableTurnRow) -> ConversationTurnId {
    ConversationTurnId::from_uuid(Uuid::parse_str(&row.turn_id).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_its_reply_still_reaches_the_room_and_the_chat() {
    for lease in [Lease::Released, Lease::Lapsed] {
        let instance = Instance::boot(Holds::Nothing).await;
        let (row, _) = instance
            .answered_by_a_dead_run(&Drawn::from_nothing())
            .await;
        // The dead run's own question was claimed, so nobody posts it now.
        let expected = Tally { posts: 0, ..ONCE };
        instance.let_go(&row, lease).await;

        instance.finishes(&row.id, &instance.delivery_body()).await;

        assert_eq!(
            instance.tally().await,
            expected,
            "bug: a stored reply, its run's lease {lease:?}, is not carried to its room and chat once"
        );
    }
}

/// The one gap left open on purpose, as for the question: the run that wrote
/// the room entry died before its post.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_died_after_the_room_entry_never_has_its_reply_posted_twice() {
    let instance = Instance::boot(Holds::Nothing).await;
    let (row, reply) = instance
        .answered_by_a_dead_run(&Drawn::from_nothing())
        .await;
    let group = instance.group.to_string();
    let tenant = instance.tenant.to_string();
    let written = instance
        .repos()
        .groups
        .append_transcript_entry(&NewGroupTranscriptEntry {
            group_id: &group,
            tenant_id: &tenant,
            author_user_id: instance.athlete,
            speaker: TranscriptSpeaker::Coach,
            content: &reply.content,
            source_conversation_id: Some(&instance.conversation_id),
            source_message_id: Some(&reply.id),
            origin: TranscriptOrigin::of_thread_channel("web"),
            transport_policy: TransportPolicy::AnyTransport,
            carried: &[],
        })
        .await
        .unwrap();
    assert!(written, "test setup bug: the entry was already there");

    assert_eq!(
        instance.tally_once_delivered(&row).await,
        Tally {
            posts: 0,
            ..KEPT_IN_THE_APP
        },
        "bug: a reply already in the room is copied or posted again"
    );
}

/// A run that sent a write is never run again, and its stored reply is still
/// owed its copies: the turn is closed on the reply, not on a notice.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_wrote_before_it_died_has_its_reply_carried_too() {
    let instance = Instance::boot(Holds::Nothing).await;
    let (row, _) = instance
        .answered_by_a_dead_run(&Drawn::from_nothing())
        .await;
    let marked = instance
        .repos()
        .resumable_turns
        .mark_resumable_turn_wrote(
            instance.tenant,
            &row.turn_id,
            Timestamp::now().epoch_millis(),
        )
        .await
        .unwrap();
    assert!(marked, "test setup bug: the turn is not marked as written");

    assert_eq!(
        instance.tally_once_delivered(&row).await,
        Tally { posts: 0, ..ONCE },
        "bug: the stored reply of a turn that wrote never reaches its room and chat"
    );
    assert_eq!(
        instance.messages().await.len(),
        2,
        "bug: an answered turn is closed with a notice as well"
    );
}

/// The room refuses the copy on the turn's last run: the turn is handed back,
/// neither answered again nor given up on, and the delivery that closes it
/// makes the copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_the_last_run_could_not_make_is_made_by_the_one_that_closes_the_turn() {
    let instance = Instance::boot(Holds::Nothing).await;
    let (row, _) = instance
        .answered_by_a_dead_run(&Drawn::from_nothing())
        .await;
    instance.refuse_room_entries().await;
    instance.let_go(&row, Lease::Lapsed).await;

    let (status, answer) = answered(instance.deliver(&row.id, &instance.delivery_body())).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "bug: a turn whose reply never reached its room is finished: {answer}"
    );
    instance.accept_room_entries().await;
    instance.finishes(&row.id, &instance.delivery_body()).await;

    assert_eq!(
        instance.tally().await,
        Tally { posts: 0, ..ONCE },
        "bug: a copy that failed once is lost, or its turn answered again"
    );
}

/// A reply drawn from data kept to Dravr's members reaches the room, whose
/// readers are members, and never the chat: whether its row names the source,
/// or only says it is kept to Dravr's own apps.
#[tokio::test(flavor = "multi_thread")]
async fn a_carried_reply_kept_to_members_stays_out_of_the_chat() {
    for drawn in [
        Drawn {
            sources: vec!["garmin".to_owned()],
            ..Drawn::from_nothing()
        },
        Drawn {
            policy: TransportPolicy::FirstPartyOnly,
            ..Drawn::from_nothing()
        },
    ] {
        let instance = Instance::boot(Holds::Nothing).await;
        let (row, _) = instance.answered_by_a_dead_run(&drawn).await;
        assert_eq!(
            instance.tally_once_delivered(&row).await,
            Tally {
                posts: 0,
                ..KEPT_IN_THE_APP
            },
            "bug: a resumed run posts a reply drawn from {:?} ({:?}) into the chat",
            drawn.sources,
            drawn.policy
        );
    }
}

/// A reply drawn on a member who does not share stays out of the chat, and
/// its room entry says whom it drew on: that member and the asker read it, the
/// others do not.
#[tokio::test(flavor = "multi_thread")]
async fn a_carried_reply_is_held_to_the_members_it_drew_on() {
    let instance = Instance::boot(Holds::Nothing).await;
    let private = instance.joined_by(false).await;
    let other = instance.joined_by(true).await;
    let drawn = Drawn {
        reads: vec![CarriedRead::peer(private, Some(instance.group))],
        ..Drawn::from_nothing()
    };
    let (row, _) = instance.answered_by_a_dead_run(&drawn).await;

    assert_eq!(
        instance.tally_once_delivered(&row).await,
        Tally {
            posts: 0,
            ..KEPT_IN_THE_APP
        },
        "bug: a resumed run posts a reply drawn on a member who does not share"
    );
    assert!(
        instance.reads_the_answer(private).await,
        "the member it drew on reads it"
    );
    assert!(
        !instance.reads_the_answer(other).await,
        "bug: the carried entry lost whom the reply drew on, so everyone reads it"
    );
}

/// A reply the platform wrote itself, its run dead before the room entry: the
/// next run writes the entry, and the chat never gets it, as it never gets
/// one from a run that lived (carnet#2141).
#[tokio::test(flavor = "multi_thread")]
async fn a_platform_reply_is_carried_to_its_room_and_never_to_the_chat() {
    let instance = Instance::boot(Holds::Nothing).await;
    let drawn = Drawn {
        finish_reason: Some(DETERMINISTIC_FINISH_REASON),
        ..Drawn::from_nothing()
    };
    let (row, _) = instance.answered_by_a_dead_run(&drawn).await;

    assert_eq!(
        instance.tally_once_delivered(&row).await,
        Tally {
            posts: 0,
            ..KEPT_IN_THE_APP
        },
        "bug: a platform reply cut before its room entry is lost to the room, or posted to the chat"
    );
}

/// The platform answers a recorded turn itself: its reply is stored under the
/// id a later run looks for, in the room once, and never in the chat.
#[tokio::test(flavor = "multi_thread")]
async fn a_platform_reply_is_stored_where_a_later_run_finds_it() {
    let instance = Instance::boot(Holds::Nothing).await;
    let row = instance.recorded_asking(RED_FLAG).await;

    instance.finishes(&row.id, &instance.delivery_body()).await;
    instance.settled().await;

    let messages = instance.messages().await;
    let reply = messages
        .iter()
        .find(|m| m.finish_reason.as_deref() == Some(DETERMINISTIC_FINISH_REASON))
        .expect("test setup bug: the platform did not answer the turn itself");
    assert_eq!(
        reply.id,
        turn_of(&row).reply_id(),
        "bug: a run settling this turn after a cut would not find its reply"
    );
    let room = room_page(
        instance.repos(),
        &instance.group.to_string(),
        instance.athlete,
        None,
        50,
    )
    .await
    .unwrap();
    let copies = room
        .iter()
        .filter(|entry| match &entry.body {
            RoomEntryBody::Shared(shared) => shared.content == reply.content,
            RoomEntryBody::Withheld => false,
        })
        .count();
    assert_eq!(
        copies, 1,
        "bug: the platform's reply is not in its room once"
    );
    assert!(
        !instance
            .poster
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|text| text.contains(&reply.content)),
        "bug: the platform's reply was posted into the group's chat"
    );
}

/// The thread's latest row is a reply, but not this turn's: a post the
/// platform made on its own. The turn reads as answered, as it always has,
/// and that post is nobody's to copy into the room.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_that_is_not_the_turns_own_is_never_carried() {
    let instance = Instance::boot(Holds::Nothing).await;
    let row = instance.recorded().await;
    instance.claimed_by_a_dead_run(&row).await;
    instance.store_the_question(&row.turn_id).await;
    assert!(
        instance.claim_the_question(&row).await,
        "test setup bug: the dead run never took the question's post"
    );
    let user = instance.athlete.to_string();
    instance
        .repos()
        .chat
        .add_message(&instance.answer(&user, &Drawn::from_nothing()))
        .await
        .unwrap();

    assert_eq!(
        instance.tally_once_delivered(&row).await,
        Tally {
            posts: 0,
            answer_entries: 0,
            ..KEPT_IN_THE_APP
        },
        "bug: a post that answers nobody is copied into the group's room or chat"
    );
}

/// A live turn the drain cuts while the chat holds its reply: the drain waits
/// for the post, and the next instance finds the reply and copies nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_while_a_live_turn_posts_its_reply_posts_it_once() {
    let instance = Instance::boot(Holds::Answer).await;
    let stream = instance.ask().await;
    instance.poster.is_holding().await;

    let drain = instance.drain();
    let hand_off = instance.task("-e1").await;
    assert_eq!(
        instance.poster.answers(),
        0,
        "test setup bug: the turn was cut after its post, not during it"
    );
    assert!(
        !drain.is_finished(),
        "bug: the drain let the instance go while the reply was being posted"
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
        "bug: a drain during the reply's post lost or repeated it"
    );
}

/// The same drain, under a turn Cloud Tasks delivered.
#[tokio::test(flavor = "multi_thread")]
async fn a_drain_while_a_delivered_turn_posts_its_reply_posts_it_once() {
    let instance = Instance::boot(Holds::Answer).await;
    let row = instance.recorded().await;
    let delivery = instance.deliver(&row.id, &instance.delivery_body());
    instance.poster.is_holding().await;

    let drain = instance.drain();
    let (_, answer) = answered(delivery).await;
    assert_eq!(answer["status"], "drained", "{answer}");
    assert!(
        !drain.is_finished(),
        "bug: the drain let the instance go while the reply was being posted"
    );
    instance.poster.release();
    let report = drained(drain).await;
    assert_eq!(report.abandoned, 0, "bug: the post was lost: {report:?}");

    let next = instance.sibling().await;
    next.finishes(&row.id, &next.delivery_body()).await;
    assert_eq!(
        next.tally().await,
        ONCE,
        "bug: a drain during a delivered turn's reply lost or repeated it"
    );
}

/// The drain cuts a turn's last run while the chat holds its reply, and the
/// athlete's next question is already in the thread: the turn is closed on its
/// reply, not on a notice after that question, even when the room refuses the
/// closing run's look at its copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_last_run_cut_after_its_reply_leaves_no_notice_behind_a_newer_question() {
    for room_refuses in [false, true] {
        let instance = Instance::boot(Holds::Answer).await;
        let row = instance.recorded().await;
        instance.claimed_by_a_dead_run(&row).await;
        let delivery = instance.deliver(&row.id, &instance.delivery_body());
        instance.poster.is_holding().await;
        instance
            .store_the_question(&Uuid::new_v4().to_string())
            .await;
        if room_refuses {
            instance.refuse_room_entries().await;
        }

        let drain = instance.drain();
        let (status, answer) = answered(delivery).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["status"], "finished", "{answer}");
        instance.poster.release();
        let report = drained(drain).await;
        assert_eq!(report.abandoned, 0, "bug: the post was lost: {report:?}");

        assert_eq!(
            instance.tally().await,
            Tally {
                questions: 2,
                entries: 2,
                ..ONCE
            },
            "bug: the cut turn's reply is lost or repeated (room refuses: {room_refuses})"
        );
        instance.has_no_interrupted_notice().await;
    }
}

/// The room still refuses the copy on the run that closes the turn, and the
/// athlete's next question is already in the thread: the turn is closed on
/// its stored reply, not on a notice after that question.
#[tokio::test(flavor = "multi_thread")]
async fn a_closing_run_that_cannot_copy_the_reply_leaves_no_notice() {
    let instance = Instance::boot(Holds::Nothing).await;
    let (row, _) = instance
        .answered_by_a_dead_run(&Drawn::from_nothing())
        .await;
    instance
        .store_the_question(&Uuid::new_v4().to_string())
        .await;
    instance.refuse_room_entries().await;
    instance.let_go(&row, Lease::Lapsed).await;

    let (status, answer) = answered(instance.deliver(&row.id, &instance.delivery_body())).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    instance.finishes(&row.id, &instance.delivery_body()).await;

    instance.has_no_interrupted_notice().await;
}
