// ABOUTME: Covers per-user cohort membership against whichever backend DATABASE_URL names (carnet#2026)
// ABOUTME: Pins the active window, the preserved granted_at, delete's true/false, the ending scan and a re-runnable backfill

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `user_cohorts` decides who is an alpha tester and until when: the quota
//! check, checkout and the reminder job all read it. Its statements are
//! written once and emitted for both backends, differing only in how a uuid
//! reaches `user_id` and `granted_by`, so these run on `SQLite` and on
//! `PostgreSQL` through `create_test_db`.
//!
//! A shared Postgres database can hold other tests' rows, so every by-cohort
//! read is narrowed to the users this test created before it is asserted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::models::{until_from_date, User, UserCohort, UserCohortGrant};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

/// A distinct user per call, so one test's rows cannot satisfy another's
/// assertions; the table's foreign key needs the row to exist.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("cohort-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Cohort Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

/// The instant a membership ending on that day stops: whole seconds, so a
/// value written and read back compares equal on both backends.
fn end_of(year: i32, month: u32, day: u32) -> Timestamp {
    until_from_date(CivilDate::from_ymd(year, month, day).unwrap()).unwrap()
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn grant(user_id: Uuid, until_at: Option<Timestamp>) -> UserCohortGrant {
    UserCohortGrant {
        user_id,
        cohort: UserCohort::Alpha,
        granted_at: at("2026-12-12T15:00:00Z"),
        until_at,
        granted_by: None,
        note: None,
    }
}

async fn is_active(repos: &RepositoryRegistry, user_id: Uuid, now: Timestamp) -> bool {
    repos
        .user_cohorts
        .get_active(user_id, UserCohort::Alpha, now)
        .await
        .unwrap()
        .is_some()
}

fn only<'a>(rows: &'a [UserCohortGrant], users: &[Uuid]) -> Vec<&'a UserCohortGrant> {
    let wanted: HashSet<Uuid> = users.iter().copied().collect();
    rows.iter()
        .filter(|r| wanted.contains(&r.user_id))
        .collect()
}

#[tokio::test]
async fn upsert_then_read_round_trips_every_column() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let admin_id = fresh_user(repos).await;
    let until = end_of(2027, 1, 31);

    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            granted_by: Some(admin_id),
            note: Some("alpha list, December".to_owned()),
            ..grant(user_id, Some(until))
        })
        .await
        .unwrap();

    let rows = repos.user_cohorts.list_for_user(user_id).await.unwrap();
    assert_eq!(
        rows,
        vec![UserCohortGrant {
            user_id,
            cohort: UserCohort::Alpha,
            granted_at: at("2026-12-12T15:00:00Z"),
            until_at: Some(until),
            granted_by: Some(admin_id),
            note: Some("alpha list, December".to_owned()),
        }],
        "every column reads back as written"
    );
}

#[tokio::test]
async fn a_membership_is_active_before_its_end_and_not_at_or_after_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let until = end_of(2027, 1, 31);
    repos
        .user_cohorts
        .upsert(&grant(user_id, Some(until)))
        .await
        .unwrap();

    assert!(
        is_active(repos, user_id, at("2027-01-31T23:59:59-05:00")).await,
        "the last second of the end date in Montreal is still inside"
    );
    assert!(
        !is_active(repos, user_id, until).await,
        "the stored end is the first instant outside"
    );
    assert!(!is_active(repos, user_id, at("2027-03-01T00:00:00Z")).await);
}

#[tokio::test]
async fn a_membership_without_an_end_is_always_active() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    repos
        .user_cohorts
        .upsert(&grant(user_id, None))
        .await
        .unwrap();

    let found = repos
        .user_cohorts
        .get_active(user_id, UserCohort::Alpha, at("2099-01-01T00:00:00Z"))
        .await
        .unwrap()
        .expect("no end date never lapses");
    assert_eq!(found.until_at, None);
}

#[tokio::test]
async fn an_account_outside_the_cohort_is_never_active() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    assert!(repos
        .user_cohorts
        .get_active(user_id, UserCohort::Alpha, Timestamp::now())
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        repos.user_cohorts.list_for_user(user_id).await.unwrap(),
        Vec::<UserCohortGrant>::new()
    );
}

#[tokio::test]
async fn a_second_upsert_keeps_granted_at_and_replaces_the_rest() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let admin_id = fresh_user(repos).await;

    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            granted_by: Some(admin_id),
            note: Some("first".to_owned()),
            ..grant(user_id, Some(end_of(2027, 1, 31)))
        })
        .await
        .unwrap();
    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            granted_at: at("2027-01-15T12:00:00Z"),
            ..grant(user_id, Some(end_of(2027, 3, 31)))
        })
        .await
        .unwrap();

    let rows = repos.user_cohorts.list_for_user(user_id).await.unwrap();
    assert_eq!(rows.len(), 1, "one row per account and cohort");
    let row = &rows[0];
    assert_eq!(
        row.granted_at,
        at("2026-12-12T15:00:00Z"),
        "granted_at is the first grant and survives the conflict path"
    );
    assert_eq!(row.until_at, Some(end_of(2027, 3, 31)), "the end moves");
    assert_eq!(row.granted_by, None, "a NULL granter replaces the old one");
    assert_eq!(row.note, None, "a NULL note replaces the old one");
}

#[tokio::test]
async fn re_dating_a_lapsed_membership_makes_it_active_again() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;
    let now = at("2027-02-10T12:00:00Z");

    repos
        .user_cohorts
        .upsert(&grant(user_id, Some(end_of(2027, 1, 31))))
        .await
        .unwrap();
    assert!(repos
        .user_cohorts
        .get_active(user_id, UserCohort::Alpha, now)
        .await
        .unwrap()
        .is_none());

    repos
        .user_cohorts
        .upsert(&grant(user_id, Some(end_of(2027, 3, 31))))
        .await
        .unwrap();
    assert!(repos
        .user_cohorts
        .get_active(user_id, UserCohort::Alpha, now)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn delete_reports_whether_the_account_was_in_the_cohort() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user_id = fresh_user(repos).await;

    assert!(
        !repos
            .user_cohorts
            .delete(user_id, UserCohort::Alpha)
            .await
            .unwrap(),
        "removing an account that was never in the cohort reports false"
    );

    repos
        .user_cohorts
        .upsert(&grant(user_id, None))
        .await
        .unwrap();
    assert!(
        repos
            .user_cohorts
            .delete(user_id, UserCohort::Alpha)
            .await
            .unwrap(),
        "removing a member reports true"
    );
    assert_eq!(
        repos.user_cohorts.list_for_user(user_id).await.unwrap(),
        Vec::<UserCohortGrant>::new()
    );
    assert!(
        !repos
            .user_cohorts
            .delete(user_id, UserCohort::Alpha)
            .await
            .unwrap(),
        "a second removal reports false"
    );
}

#[tokio::test]
async fn list_by_cohort_returns_every_member_ended_ones_included() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let current = fresh_user(repos).await;
    let lapsed = fresh_user(repos).await;
    let outsider = fresh_user(repos).await;

    repos
        .user_cohorts
        .upsert(&grant(current, Some(end_of(2099, 1, 31))))
        .await
        .unwrap();
    repos
        .user_cohorts
        .upsert(&grant(lapsed, Some(end_of(2026, 1, 31))))
        .await
        .unwrap();

    let rows = repos
        .user_cohorts
        .list_by_cohort(UserCohort::Alpha)
        .await
        .unwrap();
    let mine: HashSet<Uuid> = only(&rows, &[current, lapsed, outsider])
        .into_iter()
        .map(|r| r.user_id)
        .collect();
    assert_eq!(mine, HashSet::from([current, lapsed]));
}

#[tokio::test]
async fn list_ending_between_takes_the_window_start_and_not_its_end() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let at_start = fresh_user(repos).await;
    let inside = fresh_user(repos).await;
    let at_end = fresh_user(repos).await;
    let open_ended = fresh_user(repos).await;
    let before = fresh_user(repos).await;

    let from = end_of(2031, 1, 17);
    let to = end_of(2031, 1, 31);
    for (user, until) in [
        (at_start, Some(from)),
        (inside, Some(end_of(2031, 1, 24))),
        (at_end, Some(to)),
        (open_ended, None),
        (before, Some(end_of(2031, 1, 16))),
    ] {
        repos
            .user_cohorts
            .upsert(&grant(user, until))
            .await
            .unwrap();
    }

    let rows = repos
        .user_cohorts
        .list_ending_between(UserCohort::Alpha, from, to)
        .await
        .unwrap();
    let mine: Vec<Uuid> = only(&rows, &[at_start, inside, at_end, open_ended, before])
        .into_iter()
        .map(|r| r.user_id)
        .collect();
    assert_eq!(
        mine,
        vec![at_start, inside],
        "the window is [from, to), soonest end first, and a row with no end is never ending"
    );
}

#[tokio::test]
async fn backfill_inserts_the_missing_and_leaves_existing_members_alone() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let admin_id = fresh_user(repos).await;
    let existing = fresh_user(repos).await;
    let first = fresh_user(repos).await;
    let second = fresh_user(repos).await;

    repos
        .user_cohorts
        .upsert(&UserCohortGrant {
            note: Some("granted by hand".to_owned()),
            ..grant(existing, None)
        })
        .await
        .unwrap();

    let until = end_of(2027, 1, 31);
    let inserted = repos
        .user_cohorts
        .backfill(
            UserCohort::Alpha,
            Some(until),
            Some(admin_id),
            Some("launch-day backfill"),
            &[existing, first, second],
        )
        .await
        .unwrap();
    assert_eq!(inserted, 2, "the existing member is not counted");

    let kept = repos.user_cohorts.list_for_user(existing).await.unwrap();
    assert_eq!(kept[0].until_at, None, "an existing end is not overwritten");
    assert_eq!(kept[0].note.as_deref(), Some("granted by hand"));

    for user in [first, second] {
        let rows = repos.user_cohorts.list_for_user(user).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].until_at, Some(until));
        assert_eq!(rows[0].granted_by, Some(admin_id));
        assert_eq!(rows[0].note.as_deref(), Some("launch-day backfill"));
    }

    let again = repos
        .user_cohorts
        .backfill(
            UserCohort::Alpha,
            Some(until),
            Some(admin_id),
            None,
            &[existing, first, second],
        )
        .await
        .unwrap();
    assert_eq!(again, 0, "a re-run inserts nothing");
}
