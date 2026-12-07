// ABOUTME: Covers the calendar sources an athlete lets Dravr read, against whichever backend DATABASE_URL names
// ABOUTME: Credentials round-trip sealed, reconnects keep the row, several accounts coexist, a token swap names its revision (carnet#2035)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `calendar_sources` holds the Google and Outlook accounts (and later the
//! subscription links) an athlete connects so Dravr can read their calendars
//! when it plans. The body is written once and emitted for both backends;
//! `create_test_db` opens whichever `DATABASE_URL` names, so the same
//! assertions cover `SQLite` and `PostgreSQL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{TenantId, User};
use pierre_database::repositories::{
    CalendarCredentials, CalendarSourceKind, CalendarSourceStatus, NewCalendarSource,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

/// A distinct user per call; the table's foreign key needs the row.
async fn fresh_user(repos: &RepositoryRegistry) -> Uuid {
    let user = User::new(
        format!("calendar-{}@example.com", Uuid::new_v4()),
        "argon2-hash-placeholder".to_owned(),
        Some("Calendar Tester".to_owned()),
    );
    repos.users.create(&user).await.unwrap()
}

fn tokens(access: &str, refresh: Option<&str>) -> CalendarCredentials {
    CalendarCredentials {
        access_token: Some(SecretString::from(access.to_owned())),
        access_expires_at: Some(Timestamp::now() + Elapsed::hours(1)),
        refresh_token: refresh.map(|r| SecretString::from(r.to_owned())),
        link_url: None,
    }
}

fn google<'a>(
    account_id: &'a str,
    credentials: &'a CalendarCredentials,
    selected: &'a [String],
) -> NewCalendarSource<'a> {
    NewCalendarSource {
        kind: CalendarSourceKind::Google,
        account_id,
        account_hint: "athlete@example.com",
        credentials,
        selected_calendars: selected,
    }
}

fn secret(value: Option<&SecretString>) -> Option<&str> {
    value.map(ExposeSecret::expose_secret)
}

#[tokio::test]
async fn a_connected_account_reads_back_opened_in_its_tenant_only() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sources = &repos.calendar_sources;
    let user_id = fresh_user(repos).await;
    let (tenant, other_tenant) = (TenantId::generate(), TenantId::generate());

    let credentials = tokens("access-1", Some("refresh-1"));
    let selected = vec!["primary".to_owned()];
    let id = sources
        .connect_calendar_source(
            tenant,
            user_id,
            &google("google-sub-1", &credentials, &selected),
            Timestamp::now(),
        )
        .await
        .unwrap();

    let listed = sources
        .list_calendar_sources(tenant, user_id)
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        1,
        "bug: the connected account is not listed once"
    );
    let source = &listed[0];
    assert_eq!(
        source.id, id,
        "bug: the listed source is not the one the connect returned"
    );
    assert_eq!(
        source.kind,
        CalendarSourceKind::Google,
        "bug: the source's kind does not read back"
    );
    assert_eq!(
        source.account_hint, "athlete@example.com",
        "bug: the source's hint does not read back"
    );
    assert_eq!(
        source.status,
        CalendarSourceStatus::Active,
        "bug: a new source is not active"
    );
    assert_eq!(
        source.selected_calendars, selected,
        "bug: the calendar choice does not read back"
    );
    assert_eq!(
        secret(source.credentials.access_token.as_ref()),
        Some("access-1"),
        "bug: the access token does not open to what was stored"
    );
    assert_eq!(
        secret(source.credentials.refresh_token.as_ref()),
        Some("refresh-1"),
        "bug: the refresh token does not open to what was stored"
    );
    assert!(
        !format!("{source:?}").contains("access-1"),
        "a source's Debug never prints a credential"
    );

    assert!(
        sources
            .list_calendar_sources(other_tenant, user_id)
            .await
            .unwrap()
            .is_empty(),
        "a source connected under one tenant is not read under another"
    );
    assert!(
        sources
            .get_calendar_source(other_tenant, user_id, &id)
            .await
            .unwrap()
            .is_none(),
        "nor fetched by id under another"
    );
}

#[tokio::test]
async fn reconnecting_an_account_keeps_its_row_and_choice_and_reactivates_it() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sources = &repos.calendar_sources;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();

    let first = tokens("access-1", Some("refresh-1"));
    let id = sources
        .connect_calendar_source(
            tenant,
            user_id,
            &google("google-sub-1", &first, &["primary".to_owned()]),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let chosen = vec!["primary".to_owned(), "family".to_owned()];
    assert!(
        sources
            .set_calendar_selection(tenant, user_id, &id, &chosen, Timestamp::now())
            .await
            .unwrap(),
        "bug: the selection of a stored source was not recorded"
    );
    assert!(
        sources
            .set_calendar_source_status(
                tenant,
                user_id,
                &id,
                CalendarSourceStatus::NeedsReauth,
                Some("invalid_grant"),
                Timestamp::now(),
            )
            .await
            .unwrap(),
        "test setup: the refusal did not move the source to needs_reauth"
    );

    let second = tokens("access-2", Some("refresh-2"));
    let again = sources
        .connect_calendar_source(
            tenant,
            user_id,
            &google("google-sub-1", &second, &["primary".to_owned()]),
            Timestamp::now(),
        )
        .await
        .unwrap();
    assert_eq!(again, id, "the same account is the same source");

    let source = sources
        .get_calendar_source(tenant, user_id, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        source.status,
        CalendarSourceStatus::Active,
        "bug: a reconnect does not make the source active again"
    );
    assert_eq!(
        source.last_error, None,
        "bug: a reconnect keeps the last error"
    );
    assert_eq!(
        source.selected_calendars, chosen,
        "the athlete's choice is kept"
    );
    assert_eq!(
        secret(source.credentials.access_token.as_ref()),
        Some("access-2"),
        "bug: a reconnect does not store the new access token"
    );
    assert_eq!(
        secret(source.credentials.refresh_token.as_ref()),
        Some("refresh-2"),
        "bug: a reconnect does not store the new refresh token"
    );
}

#[tokio::test]
async fn two_accounts_of_one_kind_are_two_sources() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sources = &repos.calendar_sources;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let (personal, work) = (tokens("a", Some("r")), tokens("b", Some("s")));

    for (account, credentials) in [("personal-sub", &personal), ("work-sub", &work)] {
        sources
            .connect_calendar_source(
                tenant,
                user_id,
                &google(account, credentials, &[]),
                Timestamp::now(),
            )
            .await
            .unwrap();
    }
    let listed = sources
        .list_calendar_sources(tenant, user_id)
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        2,
        "bug: two accounts of one kind are not two sources"
    );
    assert_ne!(
        listed[0].id, listed[1].id,
        "bug: two accounts share one source id"
    );
}

#[tokio::test]
async fn a_token_swap_lands_only_over_the_revision_it_read() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sources = &repos.calendar_sources;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();

    let first = tokens("access-1", Some("refresh-1"));
    let id = sources
        .connect_calendar_source(
            tenant,
            user_id,
            &google("sub", &first, &[]),
            Timestamp::now(),
        )
        .await
        .unwrap();
    let read = sources
        .get_calendar_source(tenant, user_id, &id)
        .await
        .unwrap()
        .unwrap();

    let refreshed = tokens("access-2", None);
    assert!(
        sources
            .swap_calendar_tokens(
                tenant,
                user_id,
                &id,
                read.revision,
                &refreshed,
                Timestamp::now()
            )
            .await
            .unwrap(),
        "bug: a swap over the revision it read did not land"
    );
    let stale = tokens("access-stale", Some("refresh-stale"));
    assert!(
        !sources
            .swap_calendar_tokens(
                tenant,
                user_id,
                &id,
                read.revision,
                &stale,
                Timestamp::now()
            )
            .await
            .unwrap(),
        "a second refresh that read the same revision loses"
    );

    let now = sources
        .get_calendar_source(tenant, user_id, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        secret(now.credentials.access_token.as_ref()),
        Some("access-2"),
        "bug: the losing swap overwrote the winner's access token"
    );
    assert_eq!(
        secret(now.credentials.refresh_token.as_ref()),
        Some("refresh-1"),
        "a refresh that returned no refresh token keeps the stored one"
    );
    assert!(
        now.revision > read.revision,
        "bug: a swap does not raise the revision"
    );
}

#[tokio::test]
async fn a_status_change_is_reported_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sources = &repos.calendar_sources;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let credentials = tokens("a", Some("r"));
    let id = sources
        .connect_calendar_source(
            tenant,
            user_id,
            &google("sub", &credentials, &[]),
            Timestamp::now(),
        )
        .await
        .unwrap();

    let mark = || {
        sources.set_calendar_source_status(
            tenant,
            user_id,
            &id,
            CalendarSourceStatus::NeedsReauth,
            Some("invalid_grant"),
            Timestamp::now(),
        )
    };
    assert!(mark().await.unwrap(), "the first refusal is a transition");
    assert!(!mark().await.unwrap(), "a repeat is not");
}

#[tokio::test]
async fn a_deleted_source_is_gone() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let sources = &repos.calendar_sources;
    let user_id = fresh_user(repos).await;
    let tenant = TenantId::generate();
    let credentials = tokens("a", Some("r"));
    let id = sources
        .connect_calendar_source(
            tenant,
            user_id,
            &google("sub", &credentials, &[]),
            Timestamp::now(),
        )
        .await
        .unwrap();

    assert!(
        sources
            .delete_calendar_source(tenant, user_id, &id)
            .await
            .unwrap(),
        "bug: deleting a stored source reports none"
    );
    assert!(
        !sources
            .delete_calendar_source(tenant, user_id, &id)
            .await
            .unwrap(),
        "bug: deleting a source a second time reports one"
    );
    assert!(
        sources
            .list_calendar_sources(tenant, user_id)
            .await
            .unwrap()
            .is_empty(),
        "bug: a deleted source is still listed"
    );
}
