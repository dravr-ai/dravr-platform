// ABOUTME: Covers the reply ledger against whichever backend DATABASE_URL names (carnet#1062)
// ABOUTME: Pins the reply and its count landing together, the limit under two racing turns, the pool, the voids and the erase

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `reply_ledger` is what a monthly allowance is counted from, so each rule
//! here is money or a refusal: a reply never lands uncounted, two turns never
//! share the last reply, and one that never arrived stops counting.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{AddMessageParams, CarriedReads, Tenant, TenantId, User, UserTier};
use pierre_core::transport::TransportPolicy;
use pierre_database::repositories::{
    CountedReply, CreateSessionParams, EnqueueOutboundParams, InsertMessageParams, ReplyCount,
    ReplyFence, ReplyKind, ReplyMetering, ReplyVoid, ResumableTurnRow, StoredReply, TurnClaim,
    TurnLease, VoidOutcome,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::account::delete_account;
use pierre_test_support::db::{create_concurrent_test_db, create_test_db};
use serde_json::Value;
use uuid::Uuid;

/// The payer period every count here falls in, unless a test says otherwise.
pub(crate) fn january() -> Timestamp {
    "2027-01-14T15:30:00Z".parse().unwrap()
}

/// An athlete with a thread of their own to be answered in.
pub(crate) struct Athlete {
    pub(crate) id: Uuid,
    pub(crate) tenant: TenantId,
    pub(crate) conversation: String,
}

pub(crate) async fn athlete(repos: &RepositoryRegistry) -> Athlete {
    let user = User::new(
        format!("reply-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Reply Tester".to_owned()),
    );
    let id = repos.users.create(&user).await.unwrap();
    let tenant = Tenant::new(
        "Reply Tenant".to_owned(),
        format!("reply-tenant-{}", Uuid::new_v4()),
        None,
        "starter".to_owned(),
        id,
    );
    repos.tenants.create(&tenant).await.unwrap();
    let conversation = repos
        .chat
        .create_conversation(&id.to_string(), tenant.id, "t", "mock-model", None, None)
        .await
        .unwrap();
    Athlete {
        id,
        tenant: tenant.id,
        conversation: conversation.id,
    }
}

/// One turn of `asker`'s, paid by `payer`.
fn count(asker: &Athlete, payer: Uuid, metering: ReplyMetering) -> ReplyCount {
    ReplyCount {
        turn_id: Uuid::new_v4(),
        asker: asker.id,
        payer,
        tier: UserTier::Starter,
        period_start: january(),
        metering,
        extras: None,
    }
}

async fn store_about(
    repos: &RepositoryRegistry,
    asker: &Athlete,
    count: &ReplyCount,
    carried: &CarriedReads,
    fence: Option<&ReplyFence<'_>>,
) -> AppResult<Option<StoredReply>> {
    let user_id = asker.id.to_string();
    repos
        .reply_ledger
        .store_counted_reply(
            &AddMessageParams {
                tenant_id: asker.tenant,
                conversation_id: &asker.conversation,
                user_id: &user_id,
                role: "assistant",
                content: "212 W on average.",
                token_count: None,
                finish_reason: Some("stop"),
                prompt_tokens: None,
                model: Some("mock-model"),
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: Some("web"),
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            },
            carried,
            fence,
            count,
        )
        .await
}

/// Store a reply and return how it was counted.
pub(crate) async fn store(
    repos: &RepositoryRegistry,
    asker: &Athlete,
    count: &ReplyCount,
) -> CountedReply {
    store_about(repos, asker, count, &CarriedReads::default(), None)
        .await
        .unwrap()
        .expect("an unfenced reply is stored")
        .counted
        .expect("a counted write says how it counted")
}

async fn used(repos: &RepositoryRegistry, payer: Uuid) -> i64 {
    repos
        .reply_ledger
        .counted_replies(payer, january())
        .await
        .unwrap()
}

async fn replies_in(repos: &RepositoryRegistry, asker: &Athlete) -> usize {
    repos
        .chat
        .get_messages(&asker.conversation, &asker.id.to_string(), asker.tenant)
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn a_lifted_reply_is_recorded_and_never_counted() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;

    let counted = store(repos, &ana, &count(&ana, ana.id, ReplyMetering::Lifted)).await;

    assert_eq!(
        counted,
        CountedReply {
            kind: ReplyKind::Lifted,
            used: None,
            due_at: None
        },
        "a payer nothing limits is recorded as lifted"
    );
    assert_eq!(
        used(repos, ana.id).await,
        0,
        "a lifted reply draws on nothing"
    );
    assert_eq!(
        replies_in(repos, &ana).await,
        1,
        "the reply itself is stored"
    );
}

#[tokio::test]
async fn an_unlimited_plan_is_counted_against_no_limit() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;

    let counted = store(repos, &ana, &count(&ana, ana.id, ReplyMetering::Unlimited)).await;

    assert_eq!(counted.kind, ReplyKind::Included, "the reply is counted");
    assert_eq!(used(repos, ana.id).await, 1, "its use stays readable");
}

#[tokio::test]
async fn replies_count_up_to_the_limit_and_the_next_is_given_away() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let two = ReplyMetering::UpTo(2);

    for n in 1..=2 {
        assert_eq!(
            store(repos, &ana, &count(&ana, ana.id, two)).await,
            CountedReply {
                kind: ReplyKind::Included,
                used: Some(n),
                due_at: None
            },
            "reply {n} of 2 is included"
        );
    }
    assert_eq!(
        store(repos, &ana, &count(&ana, ana.id, two)).await,
        CountedReply {
            kind: ReplyKind::OverLimit,
            used: Some(2),
            due_at: None
        },
        "a third is stored past the limit, and does not count"
    );
    assert_eq!(used(repos, ana.id).await, 2, "the count stays at the limit");
    assert_eq!(
        repos
            .reply_ledger
            .counted_replies(ana.id, "2027-02-14T15:30:00Z".parse().unwrap())
            .await
            .unwrap(),
        0,
        "the next period starts at zero"
    );
}

/// Each racer answers in a thread of its own: two replies in one thread wait
/// on the conversation's row whatever the count does. Several rounds, since
/// nothing but the payer's lock orders the racers and one round could be
/// lucky without it.
#[tokio::test]
async fn turns_racing_for_the_last_reply_count_one() {
    let db = create_concurrent_test_db().await.unwrap();
    let repos = db.repositories();
    let (ana, ben, cam) = (
        athlete(repos).await,
        athlete(repos).await,
        athlete(repos).await,
    );
    let one = ReplyMetering::UpTo(1);

    for round in 1..=8 {
        let coach = athlete(repos).await.id;
        let turns = [&ana, &ben, &cam].map(|asker| count(asker, coach, one));
        let replies = tokio::join!(
            store(repos, &ana, &turns[0]),
            store(repos, &ben, &turns[1]),
            store(repos, &cam, &turns[2]),
        );

        let mut kinds = <[CountedReply; 3]>::from(replies).map(|counted| counted.kind.as_str());
        kinds.sort_unstable();
        assert_eq!(
            kinds,
            ["included", "over_limit", "over_limit"],
            "round {round}: exactly one of the racing turns takes the last reply"
        );
        assert_eq!(
            used(repos, coach).await,
            1,
            "round {round}: the limit is never passed"
        );
    }
}

#[tokio::test]
async fn two_athletes_of_one_coach_share_a_pool_and_two_coaches_never_do() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (coach, other_coach) = (athlete(repos).await, athlete(repos).await);
    let (ana, ben) = (athlete(repos).await, athlete(repos).await);
    let pool = ReplyMetering::UpTo(640);

    store(repos, &ana, &count(&ana, coach.id, pool)).await;
    let second = store(repos, &ben, &count(&ben, coach.id, pool)).await;
    store(repos, &ben, &count(&ben, other_coach.id, pool)).await;

    assert_eq!(second.used, Some(2), "both athletes draw on one pool");
    assert_eq!(used(repos, coach.id).await, 2, "the first coach's pool");
    assert_eq!(
        used(repos, other_coach.id).await,
        1,
        "the second's is apart"
    );
    assert_eq!(
        used(repos, ana.id).await,
        0,
        "the athlete's own is untouched"
    );
}

#[tokio::test]
async fn a_turn_that_runs_twice_counts_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let turn = count(&ana, ana.id, ReplyMetering::UpTo(10));

    let counted = || repos.reply_ledger.turn_is_counted(turn.turn_id);
    assert!(!counted().await.unwrap(), "a turn that never ran");
    store(repos, &ana, &turn).await;
    let again = store_about(repos, &ana, &turn, &CarriedReads::default(), None)
        .await
        .unwrap()
        .expect("an unfenced reply is stored");

    assert_eq!(
        again.counted, None,
        "the second run adds nothing, so it has no count to report"
    );
    assert_eq!(used(repos, ana.id).await, 1, "one turn is one reply");
    assert!(counted().await.unwrap(), "the turn is on the ledger");
}

/// The run that holds a recorded turn here.
const HOLDER: &str = "instance-a";

/// A recorded turn of `of`'s, held by [`HOLDER`]: the row a reply's fence
/// renews.
async fn recorded_turn(repos: &RepositoryRegistry, of: &Athlete) -> String {
    let id = Uuid::new_v4().to_string();
    let tenant = of.tenant.to_string();
    let now_ms = Timestamp::now().epoch_millis();
    let row = ResumableTurnRow {
        id: id.clone(),
        tenant_id: tenant.clone(),
        channel_tenant_id: tenant.clone(),
        user_tenant_id: tenant,
        session_id: "session-1".to_owned(),
        conversation: of.conversation.clone(),
        user_id: of.id.to_string(),
        channel: "telegram".to_owned(),
        sender_id: "tg-sender".to_owned(),
        conversation_id: None,
        channel_message_id: id.clone(),
        thread_id: None,
        text_content: "How did my week go?".to_owned(),
        is_group_chat: false,
        locale: "en".to_owned(),
        turn_id: Uuid::new_v4().to_string(),
        placeholder_message_id: None,
        attempts: 0,
        enqueue_seq: 0,
        created_at_ms: now_ms,
        surface: None,
        input_source: None,
        question_message_id: None,
        quote_entry_id: None,
        write_dispatched_at_ms: None,
    };
    let turns = &repos.resumable_turns;
    assert!(
        turns.record_resumable_turn(&row).await.unwrap(),
        "test setup: the turn is recorded"
    );
    let claimed = turns
        .claim_resumable_turn(
            of.tenant,
            &id,
            &TurnLease {
                leased_by: HOLDER,
                now_ms,
                lease_until_ms: now_ms + 60_000,
                max_attempts: 3,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(claimed, TurnClaim::Claimed(_)),
        "test setup: the run holds the turn"
    );
    id
}

#[tokio::test]
async fn a_run_that_lost_its_turn_stores_and_counts_nothing() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let row_id = recorded_turn(repos, &ana).await;
    let turn = count(&ana, ana.id, ReplyMetering::UpTo(10));
    let reply_id = Uuid::new_v4().to_string();
    let behind = |leased_by| ReplyFence {
        tenant_id: ana.tenant,
        row_id: &row_id,
        leased_by,
        lease_until_ms: Timestamp::now().epoch_millis() + 60_000,
        reply_id: Some(&reply_id),
    };
    let carried = CarriedReads::default();

    let superseded = store_about(repos, &ana, &turn, &carried, Some(&behind("instance-b")))
        .await
        .unwrap();
    assert!(superseded.is_none(), "another run holds the turn");
    assert_eq!(
        (replies_in(repos, &ana).await, used(repos, ana.id).await),
        (0, 0),
        "nothing stored, nothing counted"
    );

    let held = store_about(repos, &ana, &turn, &carried, Some(&behind(HOLDER)))
        .await
        .unwrap()
        .expect("the run that holds the turn stores its reply");
    assert_eq!(
        held.counted.expect("a first reply is counted").used,
        Some(1),
        "the first of the period"
    );

    // The turn taken over again: its reply already stands under its id.
    let again = store_about(repos, &ana, &turn, &carried, Some(&behind(HOLDER)))
        .await
        .unwrap()
        .expect("the stored reply is handed back");
    assert_eq!(again.message.id, held.message.id, "the same reply");
    assert_eq!(again.counted, None, "and not a second count");
    assert_eq!(
        (replies_in(repos, &ana).await, used(repos, ana.id).await),
        (1, 1),
        "one reply, one count"
    );
}

#[tokio::test]
async fn a_reply_that_cannot_be_stored_is_not_counted_either() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let elsewhere = Athlete {
        conversation: Uuid::new_v4().to_string(),
        ..athlete(repos).await
    };

    let refused = store_about(
        repos,
        &elsewhere,
        &count(&elsewhere, ana.id, ReplyMetering::UpTo(10)),
        &CarriedReads::default(),
        None,
    )
    .await;

    assert!(
        refused.is_err(),
        "there is no such conversation to write in"
    );
    assert_eq!(
        used(repos, ana.id).await,
        0,
        "nothing stored, nothing counted"
    );
}

#[tokio::test]
async fn a_reply_whose_count_fails_is_not_stored_either() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    // No such account: the ledger row's foreign key refuses it.
    let nobody = Uuid::new_v4();

    let refused = store_about(
        repos,
        &ana,
        &count(&ana, nobody, ReplyMetering::Lifted),
        &CarriedReads::default(),
        None,
    )
    .await;

    assert!(refused.is_err(), "the count's failure fails the write");
    assert_eq!(
        replies_in(repos, &ana).await,
        0,
        "the reply rolled back with its count"
    );
}

#[tokio::test]
async fn a_voided_reply_stops_counting_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let only = ReplyMetering::UpTo(1);
    let turn = count(&ana, ana.id, only);
    store(repos, &ana, &turn).await;

    let void = || {
        repos
            .reply_ledger
            .void_reply(turn.turn_id, ReplyVoid::NotHandedOver, Timestamp::now())
    };
    assert_eq!(
        void().await.unwrap(),
        VoidOutcome::GivenBack,
        "the counted turn is voided"
    );
    assert_eq!(
        used(repos, ana.id).await,
        0,
        "a voided reply counts nothing"
    );
    assert_eq!(
        void().await.unwrap(),
        VoidOutcome::NotCounted,
        "a second void finds nothing to void"
    );
    assert_eq!(
        repos
            .reply_ledger
            .void_reply(Uuid::new_v4(), ReplyVoid::NotHandedOver, Timestamp::now())
            .await
            .unwrap(),
        VoidOutcome::NotCounted,
        "a turn that counted nothing has nothing to void"
    );
    assert_eq!(
        store(repos, &ana, &count(&ana, ana.id, only)).await,
        CountedReply {
            kind: ReplyKind::Included,
            used: Some(1),
            due_at: None
        },
        "the voided reply gives its place to the next one"
    );
}

/// Send one message of `turn` on Telegram: landed under `channel_id`, or
/// queued for retry when `queued`. Returns the queue entry's id.
async fn send(
    repos: &RepositoryRegistry,
    to: &Athlete,
    session: &str,
    turn: Uuid,
    channel_id: &str,
    queued: bool,
) -> Option<String> {
    let row = Uuid::new_v4().to_string();
    let correlation = turn.to_string();
    assert!(
        repos
            .messaging
            .insert_message(&InsertMessageParams {
                id: &row,
                tenant_id: to.tenant,
                session_id: session,
                direction: "outbound",
                channel_type: "telegram",
                channel_message_id: channel_id,
                sender_id: "pierre",
                content_type: "text",
                content_body: Some("212 W on average."),
                correlation_id: &correlation,
                raw_payload: None,
                chat_message_id: None,
                proactive_purpose: None,
            })
            .await
            .unwrap(),
        "the outbound row is stored"
    );
    if !queued {
        return None;
    }
    let entry = Uuid::new_v4().to_string();
    repos
        .messaging
        .enqueue_outbound(&EnqueueOutboundParams {
            id: &entry,
            message_id: Some(&row),
            tenant_id: to.tenant,
            user_id: None,
            channel_type: "telegram",
            payload: "{}",
            expires_at: None,
            reauth: None,
        })
        .await
        .unwrap();
    Some(entry)
}

/// Claim what is due, as one pass of the retry worker does.
async fn due(repos: &RepositoryRegistry) -> Vec<Value> {
    repos
        .messaging
        .claim_due_outbound(100, 60_000)
        .await
        .unwrap()
}

/// Give `entry` up, under the claim `due` holds it by.
async fn dead_letter(repos: &RepositoryRegistry, due: &[Value], entry: &str) {
    let claimed = due
        .iter()
        .find(|row| row["id"].as_str() == Some(entry))
        .expect("the entry is due");
    let lease = claimed["lease_token"].as_str().unwrap();
    assert!(
        repos
            .messaging
            .update_outbound_status(entry, lease, "dlq", 6, None)
            .await
            .unwrap(),
        "the entry is dead-lettered"
    );
}

async fn telegram_session(repos: &RepositoryRegistry, of: &Athlete) -> String {
    let session = Uuid::new_v4().to_string();
    repos
        .messaging
        .create_session(&CreateSessionParams {
            id: &session,
            user_id: &of.id.to_string(),
            tenant_id: of.tenant,
            channel_type: "telegram",
            channel_user_id: &of.id.to_string(),
            channel_conversation_id: None,
            pierre_conversation_id: Some(&of.conversation),
        })
        .await
        .unwrap();
    session
}

#[tokio::test]
async fn a_reply_is_voided_only_once_every_message_of_it_is_dead_lettered() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let session = telegram_session(repos, &ana).await;
    let turn = count(&ana, ana.id, ReplyMetering::UpTo(10));
    store(repos, &ana, &turn).await;
    let void = || {
        repos
            .reply_ledger
            .void_dead_lettered_reply(turn.turn_id, Timestamp::now())
    };

    assert_eq!(
        void().await.unwrap(),
        VoidOutcome::NotCounted,
        "a reply no chat message carried is not a failed delivery"
    );

    // Two chunks, neither landed: the `failed-` transcript row beside the
    // first is the same failure, not a delivery.
    let first = send(repos, &ana, &session, turn.turn_id, "retry-1", true).await;
    send(repos, &ana, &session, turn.turn_id, "failed-1", false).await;
    let second = send(repos, &ana, &session, turn.turn_id, "retry-2", true).await;
    let due = due(repos).await;
    assert_eq!(due.len(), 2, "both failed sends are due");
    for entry in &due {
        assert_eq!(
            entry["turn_id"],
            Value::from(turn.turn_id.to_string()),
            "a claimed entry names the turn it would void"
        );
    }
    dead_letter(repos, &due, &first.unwrap()).await;
    assert_eq!(
        void().await.unwrap(),
        VoidOutcome::NotCounted,
        "one chunk may still arrive, so the reply still counts"
    );
    assert_eq!(used(repos, ana.id).await, 1, "still counted");

    dead_letter(repos, &due, &second.unwrap()).await;
    assert_eq!(
        void().await.unwrap(),
        VoidOutcome::GivenBack,
        "nothing arrived and nothing will"
    );
    assert_eq!(used(repos, ana.id).await, 0, "the reply is given back");
}

#[tokio::test]
async fn a_chunk_that_landed_keeps_the_reply_counted() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let ana = athlete(repos).await;
    let session = telegram_session(repos, &ana).await;
    let turn = count(&ana, ana.id, ReplyMetering::UpTo(10));
    store(repos, &ana, &turn).await;

    send(repos, &ana, &session, turn.turn_id, "4711", false).await;
    let lost = send(repos, &ana, &session, turn.turn_id, "retry-3", true).await;
    dead_letter(repos, &due(repos).await, &lost.unwrap()).await;

    assert_eq!(
        repos
            .reply_ledger
            .void_dead_lettered_reply(turn.turn_id, Timestamp::now())
            .await
            .unwrap(),
        VoidOutcome::NotCounted,
        "part of the reply was read, so it counts"
    );
    assert_eq!(used(repos, ana.id).await, 1, "still counted");
}

#[tokio::test]
async fn erasing_an_athlete_keeps_their_coachs_count_and_drops_their_own() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (coach, ana) = (athlete(repos).await, athlete(repos).await);
    let pool = ReplyMetering::UpTo(640);
    store(repos, &ana, &count(&ana, coach.id, pool)).await;
    store(repos, &ana, &count(&ana, ana.id, pool)).await;

    delete_account(repos, ana.id, None).await.unwrap();

    assert_eq!(
        used(repos, coach.id).await,
        1,
        "the coach's pool still counts the reply it paid for"
    );
    assert_eq!(
        used(repos, ana.id).await,
        0,
        "the athlete's own rows are gone"
    );
}
