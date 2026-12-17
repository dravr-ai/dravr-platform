// ABOUTME: An LLM account's outages: one open at a time, refreshed by later refusals, closed once and kept as history
// ABOUTME: Runs on whichever backend the test database factory opens

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_core::models::llm_account::LlmAccountOutage;
use pierre_test_support::db::create_test_db;

fn spent(account: &str, at: i64) -> LlmAccountOutage {
    LlmAccountOutage {
        account: account.to_owned(),
        provider: "anthropic".to_owned(),
        reason: "spent_credit".to_owned(),
        emptied_at_ms: at,
        last_refused_at_ms: at,
        resets_at_ms: None,
        next_check_at_ms: at + 3_600_000,
    }
}

#[tokio::test]
async fn a_later_refusal_refreshes_the_open_outage_and_keeps_its_start() {
    let db = create_test_db().await.unwrap();
    let repo = &db.repositories().llm_account_outages;

    assert!(
        repo.note_llm_account_empty(&spent("a", 1_000))
            .await
            .unwrap(),
        "the first refusal opens the outage"
    );
    let later = LlmAccountOutage {
        provider: "anthropic#2".to_owned(),
        reason: "spend_limit".to_owned(),
        resets_at_ms: Some(9_000),
        ..spent("a", 5_000)
    };
    assert!(
        !repo.note_llm_account_empty(&later).await.unwrap(),
        "the account was already out"
    );

    let open = repo.open_llm_account_outages().await.unwrap();
    assert_eq!(
        open,
        [LlmAccountOutage {
            emptied_at_ms: 1_000,
            ..later
        }],
        "one open row, its start kept and the rest refreshed"
    );
}

#[tokio::test]
async fn an_outage_closes_once_and_the_account_can_run_out_again() {
    let db = create_test_db().await.unwrap();
    let repo = &db.repositories().llm_account_outages;
    repo.note_llm_account_empty(&spent("a", 1_000))
        .await
        .unwrap();
    repo.note_llm_account_empty(&spent("b", 2_000))
        .await
        .unwrap();

    let closed = repo
        .note_llm_account_recovered("a", 8_000, 7_000)
        .await
        .unwrap();
    assert_eq!(
        closed,
        Some(spent("a", 1_000)),
        "closing returns the outage that ended"
    );
    assert_eq!(
        repo.note_llm_account_recovered("a", 9_000, 9_000)
            .await
            .unwrap(),
        None,
        "another instance closing it again finds nothing"
    );
    assert_eq!(
        repo.open_llm_account_outages().await.unwrap(),
        [spent("b", 2_000)],
        "only the other account is still out"
    );

    assert!(
        repo.note_llm_account_empty(&spent("a", 10_000))
            .await
            .unwrap(),
        "a second outage of the same account is a new row"
    );
}

/// Each instance saves beside its turn, so an older refusal can land last.
#[tokio::test]
async fn a_refusal_saved_late_does_not_move_the_last_one_back() {
    let db = create_test_db().await.unwrap();
    let repo = &db.repositories().llm_account_outages;
    for refused_at in [5_000, 3_000] {
        repo.note_llm_account_empty(&spent("a", refused_at))
            .await
            .unwrap();
    }

    assert_eq!(
        repo.note_llm_account_recovered("a", 6_000, 4_000)
            .await
            .unwrap(),
        None,
        "the account refused at 5 s, after that call began"
    );
}

#[tokio::test]
async fn an_answer_to_a_call_older_than_the_last_refusal_closes_nothing() {
    let db = create_test_db().await.unwrap();
    let repo = &db.repositories().llm_account_outages;
    repo.note_llm_account_empty(&spent("a", 1_000))
        .await
        .unwrap();
    repo.note_llm_account_empty(&spent("a", 5_000))
        .await
        .unwrap();

    assert_eq!(
        repo.note_llm_account_recovered("a", 6_000, 4_999)
            .await
            .unwrap(),
        None,
        "the account refused after that call began"
    );
    let closed = repo
        .note_llm_account_recovered("a", 6_000, 5_000)
        .await
        .unwrap()
        .expect("a call begun since says the account is back");
    assert_eq!(
        (closed.emptied_at_ms, closed.last_refused_at_ms),
        (1_000, 5_000),
        "the outage spans from its first refusal to its last"
    );
}
