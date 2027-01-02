// ABOUTME: The places the hourly sign-up ceiling counts: taken, given back, counted from an instant, dropped once expired
// ABOUTME: Runs on whichever backend the test database factory opens

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_test_support::db::create_test_db;

#[tokio::test]
async fn a_place_counts_from_its_instant_until_it_is_given_back() {
    let db = create_test_db().await.unwrap();
    let repo = &db.repositories().self_serve_signups;
    let now = Timestamp::now();
    let day_ago = now - Elapsed::hours(24);

    repo.take_place(now - Elapsed::hours(2), day_ago)
        .await
        .unwrap();
    let recent = repo.take_place(now, day_ago).await.unwrap();

    let hour_ago = now - Elapsed::hours(1);
    assert_eq!(
        repo.count_places_since(hour_ago).await.unwrap(),
        1,
        "only the place taken inside the window counts"
    );
    assert_eq!(
        repo.count_places_since(day_ago).await.unwrap(),
        2,
        "a wider window counts both"
    );

    repo.give_back_place(recent).await.unwrap();
    assert_eq!(
        repo.count_places_since(hour_ago).await.unwrap(),
        0,
        "a place given back is no longer counted"
    );
}

#[tokio::test]
async fn taking_a_place_drops_the_expired_ones() {
    let db = create_test_db().await.unwrap();
    let repo = &db.repositories().self_serve_signups;
    let now = Timestamp::now();
    let day_ago = now - Elapsed::hours(24);
    let long_ago = now - Elapsed::hours(48);

    repo.take_place(long_ago, long_ago).await.unwrap();
    repo.take_place(now, day_ago).await.unwrap();

    assert_eq!(
        repo.count_places_since(long_ago).await.unwrap(),
        1,
        "the row no window can count is gone"
    );
}
