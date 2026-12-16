// ABOUTME: Repository test for messaging_resumable_turns — record at ingress, claim in order, lease, release, finish, reap
// ABOUTME: Runs on whichever backend DATABASE_URL names, so the SQLite and PostgreSQL statements are both driven
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The concurrency contract behind a turn that is a row before it is a run
//! (registre#126).
//!
//! Every turn becomes one row; whichever runner claims first takes the lease
//! and the attempt bump in a single statement; nobody else can take it until
//! the lease ends; a younger turn waits behind an older one in the same
//! conversation; a finished turn leaves nothing behind. Each of those is a
//! property two instances could violate together, so each is asserted on the
//! statements themselves rather than through the dispatcher.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use anyhow::Result;
use pierre_core::models::AddMessageParams;
use pierre_core::models::CarriedReads;
use pierre_core::models::TenantId;
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::Database;
use pierre_database::database::generate_encryption_key;
use pierre_database::repositories::{
    ReplyFence, ResumableTurnClaim, ResumableTurnRow, TurnClaim, TurnLease,
};
use pierre_test_support::db::create_test_db_with_key;
use pierre_test_support::garmin::create_athlete;
use uuid::Uuid;

/// The cap the dispatcher applies; the repository takes it as a parameter so
/// the claim semantics at the boundary are what this file pins.
const MAX_ATTEMPTS: i64 = 2;
/// One lease, in the tests' millisecond clock.
const LEASE_MS: i64 = 90_000;

async fn fresh_db() -> Result<Database> {
    let key = generate_encryption_key().to_vec();
    Ok(create_test_db_with_key(key).await?)
}

fn row(
    tenant: TenantId,
    conversation: &str,
    inbound_id: &str,
    created_at_ms: i64,
) -> ResumableTurnRow {
    ResumableTurnRow {
        id: Uuid::new_v4().to_string(),
        tenant_id: tenant.to_string(),
        channel_tenant_id: tenant.to_string(),
        user_tenant_id: tenant.to_string(),
        session_id: "session-1".to_owned(),
        conversation: conversation.to_owned(),
        user_id: Uuid::new_v4().to_string(),
        channel: "telegram".to_owned(),
        sender_id: "tg-sender".to_owned(),
        conversation_id: Some("chat-42".to_owned()),
        channel_message_id: inbound_id.to_owned(),
        thread_id: None,
        text_content: "peux-tu sortir le NP de ma dernière course?".to_owned(),
        is_group_chat: false,
        locale: "fr".to_owned(),
        turn_id: Uuid::new_v4().to_string(),
        placeholder_message_id: None,
        attempts: 0,
        enqueue_seq: 0,
        created_at_ms,
        surface: None,
        input_source: None,
        question_message_id: None,
        quote_entry_id: None,
        write_dispatched_at_ms: None,
    }
}

fn lease(leased_by: &str, now_ms: i64) -> TurnLease<'_> {
    TurnLease {
        leased_by,
        now_ms,
        lease_until_ms: now_ms + LEASE_MS,
        max_attempts: MAX_ATTEMPTS,
    }
}

/// A sweep claim at `now_ms` that takes never-leased rows recorded before
/// `queued_older_than_ms`.
fn sweep(leased_by: &str, now_ms: i64, queued_older_than_ms: i64) -> ResumableTurnClaim<'_> {
    ResumableTurnClaim {
        lease: lease(leased_by, now_ms),
        queued_older_than_ms,
        limit: 10,
    }
}

#[tokio::test]
async fn a_turn_is_recorded_once_per_inbound_message() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();

    let first = row(tenant, "conv-a", "wamid.001", 1_000);
    assert!(
        repo.record_resumable_turn(&first).await?,
        "first record inserts"
    );

    // Same tenant, channel and inbound id from a webhook redelivery: the row
    // already on file wins, and the caller learns nothing new was written.
    let duplicate = row(tenant, "conv-a", "wamid.001", 2_000);
    assert!(
        !repo.record_resumable_turn(&duplicate).await?,
        "a second record of the same inbound message must not insert"
    );

    // Another tenant's message with the same channel id is a different turn.
    let other_tenant = row(TenantId::generate(), "conv-a", "wamid.001", 3_000);
    assert!(repo.record_resumable_turn(&other_tenant).await?);

    let TurnClaim::Claimed(stored) = repo
        .claim_resumable_turn(tenant, &first.id, &lease("inst-a", 10_000))
        .await?
    else {
        panic!("the recorded row is claimable by id");
    };
    assert_eq!(stored.id, first.id);
    assert_eq!(stored.created_at_ms, 1_000);
    assert_eq!(stored.text_content, first.text_content);
    assert_eq!(stored.enqueue_seq, 0);
    assert_eq!(stored.attempts, 1, "the claim is the first run's start");
    Ok(())
}

#[tokio::test]
async fn a_claim_by_id_is_refused_while_the_lease_is_live_and_free_once_it_ends() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = row(tenant, "conv-a", "wamid.lease", 1_000);
    repo.record_resumable_turn(&turn).await?;

    assert!(matches!(
        repo.claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
            .await?,
        TurnClaim::Claimed(_)
    ));
    assert_eq!(
        repo.claim_resumable_turn(tenant, &turn.id, &lease("inst-b", 10_000 + LEASE_MS - 1))
            .await?,
        TurnClaim::Blocked,
        "the lease holds until it ends"
    );

    // The holder died: past the lease end the row is free, and the next
    // claim counts as another run.
    let TurnClaim::Claimed(reclaimed) = repo
        .claim_resumable_turn(tenant, &turn.id, &lease("inst-b", 10_000 + LEASE_MS + 1))
        .await?
    else {
        panic!("an expired lease is free");
    };
    assert_eq!(reclaimed.attempts, 2);

    assert_eq!(
        repo.claim_resumable_turn(TenantId::generate(), &turn.id, &lease("inst-c", 500_000))
            .await?,
        TurnClaim::Missing,
        "another tenant cannot see the row"
    );
    Ok(())
}

#[tokio::test]
async fn a_younger_turn_waits_behind_its_older_sibling_in_the_conversation() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let older = row(tenant, "conv-a", "wamid.older", 1_000);
    let younger = row(tenant, "conv-a", "wamid.younger", 2_000);
    let elsewhere = row(tenant, "conv-b", "wamid.elsewhere", 3_000);
    for r in [&older, &younger, &elsewhere] {
        repo.record_resumable_turn(r).await?;
    }

    assert_eq!(
        repo.claim_resumable_turn(tenant, &younger.id, &lease("inst-a", 10_000))
            .await?,
        TurnClaim::Blocked,
        "the younger turn is refused while the older one is on file, even unleased"
    );
    assert!(
        matches!(
            repo.claim_resumable_turn(tenant, &elsewhere.id, &lease("inst-a", 10_000))
                .await?,
            TurnClaim::Claimed(_)
        ),
        "another conversation is not held up"
    );
    assert!(matches!(
        repo.claim_resumable_turn(tenant, &older.id, &lease("inst-a", 10_000))
            .await?,
        TurnClaim::Claimed(_)
    ));

    // Once the older turn is finished, the younger one runs.
    assert!(repo.finish_resumable_turn(tenant, &older.id).await?);
    assert!(matches!(
        repo.claim_resumable_turn(tenant, &younger.id, &lease("inst-a", 10_001))
            .await?,
        TurnClaim::Claimed(_)
    ));
    Ok(())
}

#[tokio::test]
async fn the_sweep_takes_expired_leases_and_old_unleased_rows_oldest_first() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let fresh = row(tenant, "conv-f", "wamid.fresh", 9_900); // recorded moments ago
    let old_unleased = row(tenant, "conv-o", "wamid.old", 1_000); // recorded, never started
    let expired = row(tenant, "conv-e", "wamid.expired", 5_000); // leased, holder died
    let live = row(tenant, "conv-l", "wamid.live", 2_000); // leased, holder alive
    for r in [&fresh, &old_unleased, &expired, &live] {
        repo.record_resumable_turn(r).await?;
    }
    assert!(matches!(
        repo.claim_resumable_turn(tenant, &expired.id, &lease("dead", 6_000))
            .await?,
        TurnClaim::Claimed(_)
    ));
    assert!(matches!(
        repo.claim_resumable_turn(tenant, &live.id, &lease("alive", 9_000))
            .await?,
        TurnClaim::Claimed(_)
    ));

    let now = 6_000 + LEASE_MS + 10; // the dead holder's lease has just ended
    let listed = repo
        .list_stale_resumable_turns(&sweep("reader", now, now - 90_000))
        .await?;
    assert_eq!(
        listed.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec![old_unleased.id.as_str(), expired.id.as_str()],
        "the listing sees exactly what a claim would take, and takes nothing"
    );
    assert_eq!(listed[0].attempts, 0, "a listing leaves the counts alone");

    let taken = repo
        .claim_resumable_turns(&sweep("sweeper", now, now - 90_000))
        .await?;
    let ids: Vec<&str> = taken.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![old_unleased.id.as_str(), expired.id.as_str()],
        "the old unleased row and the expired lease, oldest first; not the fresh row, not the live lease"
    );
    assert_eq!(taken[0].attempts, 1, "first run of the never-started row");
    assert_eq!(
        taken[1].attempts, 2,
        "second run of the row whose holder died"
    );

    let again = repo
        .claim_resumable_turns(&sweep("sweeper", now + 1, now - 90_000))
        .await?;
    assert!(again.is_empty(), "everything claimable is leased now");
    assert!(
        repo.list_stale_resumable_turns(&sweep("reader", now + 1, now - 90_000))
            .await?
            .is_empty(),
        "and the listing agrees"
    );
    Ok(())
}

#[tokio::test]
async fn a_row_at_the_cap_is_claimed_once_more_and_past_it_never_again() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();

    let mut at_cap = row(tenant, "conv-c", "wamid.at-cap", 1_000);
    at_cap.attempts = MAX_ATTEMPTS;
    repo.record_resumable_turn(&at_cap).await?;

    // At the cap: claimed one last time, so the runner can close the
    // athlete's placeholder with the notice instead of running the LLM.
    let TurnClaim::Claimed(last) = repo
        .claim_resumable_turn(tenant, &at_cap.id, &lease("inst-a", 10_000))
        .await?
    else {
        panic!("a row at the cap is claimable once more");
    };
    assert_eq!(last.attempts, MAX_ATTEMPTS + 1);

    // Past the cap: nothing claims it, by id or by sweep, however old.
    assert_eq!(
        repo.claim_resumable_turn(tenant, &at_cap.id, &lease("inst-b", 500_000))
            .await?,
        TurnClaim::Exhausted
    );
    assert_eq!(
        repo.claim_resumable_turns(&sweep("sweeper", 500_000, 400_000))
            .await?,
        []
    );

    // And it no longer blocks a younger sibling.
    let younger = row(tenant, "conv-c", "wamid.younger", 2_000);
    repo.record_resumable_turn(&younger).await?;
    assert!(
        matches!(
            repo.claim_resumable_turn(tenant, &younger.id, &lease("inst-b", 500_000))
                .await?,
            TurnClaim::Claimed(_)
        ),
        "an exhausted sibling holds nobody up"
    );

    // The reaper drops it once its last lease has ended.
    assert_eq!(
        repo.reap_exhausted_turns(10_000 + LEASE_MS - 1, MAX_ATTEMPTS)
            .await?,
        0
    );
    assert_eq!(
        repo.reap_exhausted_turns(10_000 + LEASE_MS + 1, MAX_ATTEMPTS)
            .await?,
        1
    );
    assert_eq!(
        repo.claim_resumable_turn(tenant, &at_cap.id, &lease("inst-b", 600_000))
            .await?,
        TurnClaim::Missing
    );
    Ok(())
}

#[tokio::test]
async fn a_lease_is_renewed_by_its_holder_only() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = row(tenant, "conv-r", "wamid.renew", 1_000);
    repo.record_resumable_turn(&turn).await?;
    assert!(matches!(
        repo.claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
            .await?,
        TurnClaim::Claimed(_)
    ));

    assert!(
        repo.renew_resumable_turn_lease(tenant, &turn.id, "inst-a", 10_000 + 3 * LEASE_MS)
            .await?,
        "the holder renews"
    );
    assert!(
        !repo
            .renew_resumable_turn_lease(tenant, &turn.id, "inst-b", 900_000)
            .await?,
        "another instance cannot extend a lease it does not hold"
    );
    assert_eq!(
        repo.claim_resumable_turn(tenant, &turn.id, &lease("inst-b", 10_000 + 2 * LEASE_MS))
            .await?,
        TurnClaim::Blocked,
        "the renewed lease holds past where the original would have ended"
    );
    Ok(())
}

#[tokio::test]
async fn a_released_row_is_claimable_at_once() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = row(tenant, "conv-x", "wamid.release", 1_000);
    repo.record_resumable_turn(&turn).await?;
    assert!(matches!(
        repo.claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
            .await?,
        TurnClaim::Claimed(_)
    ));

    // Drained with an attempt left: the holder hands the row back.
    repo.release_resumable_turn(tenant, &turn.id, 10_500)
        .await?;

    let TurnClaim::Claimed(retaken) = repo
        .claim_resumable_turn(tenant, &turn.id, &lease("inst-b", 10_501))
        .await?
    else {
        panic!("a released row does not wait for the lease to expire");
    };
    assert_eq!(retaken.attempts, 2, "the hand-back keeps the run count");

    // Released again, the sweep takes it without any grace: it has been
    // leased before, so it is not a fresh row about to be started.
    repo.release_resumable_turn(tenant, &turn.id, 10_600)
        .await?;
    let taken = repo
        .claim_resumable_turns(&sweep("sweeper", 10_601, 0))
        .await?;
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].id, turn.id);
    Ok(())
}

#[tokio::test]
async fn placeholder_and_enqueue_count_are_kept_on_the_row() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = row(tenant, "conv-p", "wamid.placeholder", 1_000);
    repo.record_resumable_turn(&turn).await?;

    repo.set_resumable_turn_placeholder(tenant, &turn.id, "4242")
        .await?;
    assert_eq!(
        repo.bump_resumable_turn_enqueue(tenant, &turn.id).await?,
        Some(1)
    );
    assert_eq!(
        repo.bump_resumable_turn_enqueue(tenant, &turn.id).await?,
        Some(2)
    );
    assert_eq!(
        repo.bump_resumable_turn_enqueue(TenantId::generate(), &turn.id)
            .await?,
        None,
        "another tenant counts nothing"
    );

    let TurnClaim::Claimed(seen) = repo
        .claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
        .await?
    else {
        panic!("claimable");
    };
    assert_eq!(seen.placeholder_message_id.as_deref(), Some("4242"));
    assert_eq!(seen.enqueue_seq, 2);
    Ok(())
}

#[tokio::test]
async fn finishing_a_turn_deletes_it_under_its_own_tenant_only() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = row(tenant, "conv-d", "wamid.finish", 1_000);
    repo.record_resumable_turn(&turn).await?;

    assert!(
        !repo
            .finish_resumable_turn(TenantId::generate(), &turn.id)
            .await?,
        "another tenant cannot finish this turn"
    );
    assert!(repo.finish_resumable_turn(tenant, &turn.id).await?);
    assert!(
        !repo.finish_resumable_turn(tenant, &turn.id).await?,
        "finishing twice reports the second as a no-op"
    );
    assert_eq!(
        repo.claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
            .await?,
        TurnClaim::Missing,
        "a finished turn can never be run again"
    );
    Ok(())
}

/// An in-app chat turn's row, as the live SSE request records it (carnet#1352):
/// the conversation stands in for the session and the turn id for the
/// inbound message id.
fn in_app_row(tenant: TenantId, conversation: &str, created_at_ms: i64) -> ResumableTurnRow {
    let turn_id = Uuid::new_v4().to_string();
    let user = Uuid::new_v4().to_string();
    ResumableTurnRow {
        session_id: conversation.to_owned(),
        user_id: user.clone(),
        channel: "mobile".to_owned(),
        sender_id: user,
        conversation_id: None,
        channel_message_id: turn_id.clone(),
        turn_id,
        surface: Some("mobile".to_owned()),
        input_source: Some("chip".to_owned()),
        quote_entry_id: Some("entry-9".to_owned()),
        ..row(tenant, conversation, "unused", created_at_ms)
    }
}

#[tokio::test]
async fn an_in_app_turn_keeps_its_surface_and_the_question_its_run_stored() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = in_app_row(tenant, "conv-app", 1_000);
    assert!(
        repo.record_resumable_turn(&turn).await?,
        "a new in-app turn is recorded"
    );
    assert!(
        !repo.record_resumable_turn(&turn).await?,
        "a turn id is recorded once"
    );

    assert!(
        !repo
            .claim_resumable_turn_question(TenantId::generate(), &turn.id, "msg-elsewhere")
            .await?,
        "another tenant records no question on this row"
    );
    assert!(
        repo.claim_resumable_turn_question(tenant, &turn.id, "msg-question")
            .await?,
        "the first run to record the question takes its post"
    );
    assert!(
        !repo
            .claim_resumable_turn_question(tenant, &turn.id, "msg-again")
            .await?,
        "bug: a second run recorded the question too, and would post it twice"
    );
    let TurnClaim::Claimed(seen) = repo
        .claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
        .await?
    else {
        panic!("an in-app turn is claimable like any other");
    };
    assert_eq!(
        seen.surface.as_deref(),
        Some("mobile"),
        "an in-app row keeps its surface"
    );
    assert_eq!(
        seen.input_source.as_deref(),
        Some("chip"),
        "an in-app row keeps its input source"
    );
    assert_eq!(
        seen.quote_entry_id.as_deref(),
        Some("entry-9"),
        "an in-app row keeps its quoted room entry"
    );
    assert_eq!(
        seen.question_message_id.as_deref(),
        Some("msg-question"),
        "the stored question is read back, and another tenant wrote none"
    );

    let messaging = row(tenant, "conv-m", "wamid.plain", 1_000);
    repo.record_resumable_turn(&messaging).await?;
    let TurnClaim::Claimed(plain) = repo
        .claim_resumable_turn(tenant, &messaging.id, &lease("inst-a", 10_000))
        .await?
    else {
        panic!("claimable");
    };
    assert_eq!(plain.surface, None, "a messaging row stays a messaging row");
    assert_eq!(
        plain.question_message_id, None,
        "a messaging row carries no stored question"
    );
    Ok(())
}

/// The dispatch gate marks an in-app turn's row before a write runs, so a
/// later run on any instance reads it off the row and never repeats the call
/// (carnet#1352). The first instant is kept, the mark is tenant-scoped, and a
/// messaging row is never marked.
#[tokio::test]
async fn a_write_sent_by_an_in_app_turn_is_kept_on_its_row() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    let turn = in_app_row(tenant, "conv-wrote", 1_000);
    repo.record_resumable_turn(&turn).await?;

    assert!(
        !repo
            .mark_resumable_turn_wrote(TenantId::generate(), &turn.turn_id, 5_000)
            .await?,
        "another tenant marks nothing"
    );
    assert!(
        repo.mark_resumable_turn_wrote(tenant, &turn.turn_id, 5_000)
            .await?,
        "the owning tenant marks the turn's first write"
    );
    assert!(
        !repo
            .mark_resumable_turn_wrote(tenant, &turn.turn_id, 6_000)
            .await?,
        "the first write's instant is kept"
    );
    let TurnClaim::Claimed(seen) = repo
        .claim_resumable_turn(tenant, &turn.id, &lease("inst-a", 10_000))
        .await?
    else {
        panic!("claimable");
    };
    assert_eq!(
        seen.write_dispatched_at_ms,
        Some(5_000),
        "the row keeps the first write's instant"
    );

    let messaging = row(tenant, "conv-wrote-m", "wamid.wrote", 1_000);
    repo.record_resumable_turn(&messaging).await?;
    assert!(
        !repo
            .mark_resumable_turn_wrote(tenant, &messaging.channel_message_id, 5_000)
            .await?,
        "a messaging row is not an in-app turn's"
    );
    Ok(())
}

#[tokio::test]
async fn in_app_and_messaging_turns_of_one_thread_answer_in_order() -> Result<()> {
    let db = fresh_db().await?;
    let repo = &db.repositories().resumable_turns;
    let tenant = TenantId::generate();
    // The athlete's personal thread, written from Telegram first, then the app.
    let messaging = row(tenant, "conv-shared", "wamid.first", 1_000);
    let in_app = in_app_row(tenant, "conv-shared", 2_000);
    repo.record_resumable_turn(&messaging).await?;
    repo.record_resumable_turn(&in_app).await?;

    assert_eq!(
        repo.claim_resumable_turn(tenant, &in_app.id, &lease("inst-b", 10_000))
            .await?,
        TurnClaim::Blocked,
        "the app's turn waits for the older messaging turn of the same thread"
    );
    assert!(
        repo.finish_resumable_turn(tenant, &messaging.id).await?,
        "the older messaging turn finishes"
    );
    assert!(
        matches!(
            repo.claim_resumable_turn(tenant, &in_app.id, &lease("inst-b", 10_001))
                .await?,
            TurnClaim::Claimed(_)
        ),
        "the app's turn is claimable once the older turn is finished"
    );

    // And the reverse: a messaging turn waits behind an older in-app turn.
    let later = row(tenant, "conv-shared", "wamid.later", 3_000);
    repo.record_resumable_turn(&later).await?;
    assert_eq!(
        repo.claim_resumable_turn(tenant, &later.id, &lease("inst-a", 10_002))
            .await?,
        TurnClaim::Blocked,
        "the messaging turn waits for the older in-app turn of the same thread"
    );
    Ok(())
}

/// A recorded turn's reply is written behind the row's lease, renewed in the
/// reply's own transaction (carnet#1352): a run stalled past its lease that
/// wakes after another run took the row over stores nothing, even once it
/// committed to its reply.
#[tokio::test]
async fn a_reply_is_written_only_while_its_run_still_holds_the_turn() -> Result<()> {
    let db = fresh_db().await?;
    let repos = db.repositories();
    let (athlete, tenant) = create_athlete(repos).await?;
    let user_id = athlete.to_string();
    let conversation = repos
        .chat
        .create_conversation(&user_id, tenant, "fenced", "mock-model", None, None)
        .await?;
    let turn = ResumableTurnRow {
        user_id: user_id.clone(),
        sender_id: user_id.clone(),
        ..in_app_row(tenant, &conversation.id, 1_000)
    };
    assert!(
        repos.resumable_turns.record_resumable_turn(&turn).await?,
        "the fenced turn row is recorded"
    );
    assert!(
        matches!(
            repos
                .resumable_turns
                .claim_resumable_turn(tenant, &turn.id, &lease("run-a", 10_000))
                .await?,
            TurnClaim::Claimed(_)
        ),
        "run A claims the turn before replying"
    );

    let reply = AddMessageParams {
        tenant_id: tenant,
        conversation_id: &conversation.id,
        user_id: &user_id,
        role: "assistant",
        content: "212 W de moyenne.",
        token_count: None,
        finish_reason: Some("stop"),
        prompt_tokens: None,
        model: Some("mock-model"),
        content_blocks: None,
        transport_policy: TransportPolicy::AnyTransport,
        channel_type: Some("mobile"),
        about_user_id: None,
        turn_attempted_write: None,
        answered_by: None,
        ai_consent_sources: &[],
    };
    let fence = |leased_by| ReplyFence {
        tenant_id: tenant,
        row_id: &turn.id,
        leased_by,
        lease_until_ms: 20_000 + LEASE_MS,
        reply_id: None,
    };
    assert!(
        repos
            .chat
            .add_fenced_message_about(&reply, &CarriedReads::default(), &fence("run-a"))
            .await?
            .is_some(),
        "the run holding the row replies"
    );
    assert_eq!(
        repos
            .resumable_turns
            .claim_resumable_turn(tenant, &turn.id, &lease("run-b", 20_000 + LEASE_MS - 1))
            .await?,
        TurnClaim::Blocked,
        "the reply's write renewed the lease it was written behind"
    );

    // Run A stalls past that lease; a delivery claims the row as run B.
    assert!(
        matches!(
            repos
                .resumable_turns
                .claim_resumable_turn(tenant, &turn.id, &lease("run-b", 20_000 + LEASE_MS + 1))
                .await?,
            TurnClaim::Claimed(_)
        ),
        "run B takes over the row once run A's lease lapsed"
    );
    assert!(
        repos
            .chat
            .add_fenced_message_about(&reply, &CarriedReads::default(), &fence("run-a"))
            .await?
            .is_none(),
        "bug: a run that lost its row stored a second reply"
    );
    let stored = repos
        .chat
        .get_messages(&conversation.id, &user_id, tenant)
        .await?;
    assert_eq!(stored.len(), 1, "the late run wrote nothing");
    Ok(())
}
