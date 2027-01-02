// ABOUTME: The browser recorded for a password, a discarded password, and the session cut-off, on whichever backend the factory opens
// ABOUTME: Each write touches one account only, and a cut-off never moves back

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pierre_core::models::User;
use pierre_test_support::db::create_test_db;

#[tokio::test]
async fn a_passwords_browser_is_recorded_and_goes_with_the_password() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let mut user = User::new("held@example.com".to_owned(), "a-hash".to_owned(), None);
    user.firebase_uid = Some("a-firebase-uid".to_owned());
    let other = User::new("other@example.com".to_owned(), "b-hash".to_owned(), None);
    for account in [&user, &other] {
        repos.users.create(account).await.unwrap();
    }
    let access = &repos.account_access;

    assert_eq!(
        access.password_browser(user.id).await.unwrap(),
        None,
        "nothing is recorded until a sign-up does"
    );
    for account in [&user, &other] {
        access
            .set_password_browser(account.id, "browser-hash")
            .await
            .unwrap();
    }
    access
        .discard_password(user.id, "marker", Some("no-browser"))
        .await
        .unwrap();
    assert_eq!(
        access.password_browser(user.id).await.unwrap().as_deref(),
        Some("no-browser"),
        "the browser that chose it is replaced in the same write"
    );
    access
        .discard_password(user.id, "marker", None)
        .await
        .unwrap();

    let stored = repos.users.get_global(user.id).await.unwrap().unwrap();
    assert_eq!(stored.password_hash, "marker", "the password is replaced");
    assert_eq!(stored.firebase_uid, None, "the Firebase link is dropped");
    assert_eq!(
        access.password_browser(user.id).await.unwrap(),
        None,
        "the browser goes with the password it chose"
    );
    assert_eq!(
        access.password_browser(other.id).await.unwrap().as_deref(),
        Some("browser-hash"),
        "another account is untouched"
    );
}

#[tokio::test]
async fn a_session_cut_off_only_moves_forward() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let user = User::new("cut-off@example.com".to_owned(), "a-hash".to_owned(), None);
    repos.users.create(&user).await.unwrap();
    let access = &repos.account_access;

    assert_eq!(
        access.sessions_end_before(user.id).await.unwrap(),
        None,
        "no session is refused by default"
    );
    access.end_sessions_before(user.id, 200).await.unwrap();
    access.end_sessions_before(user.id, 100).await.unwrap();
    assert_eq!(
        access.sessions_end_before(user.id).await.unwrap(),
        Some(200),
        "an earlier instant does not bring sessions back"
    );
}
