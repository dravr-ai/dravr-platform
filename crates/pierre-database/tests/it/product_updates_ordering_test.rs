// ABOUTME: carnet#2042 — a What's New choice and an unsubscribe narrowing racing each other: neither overwrites a later choice, and the receipts keep the stored order
// ABOUTME: Runs over a pool of several connections, so the engine's own locking decides, on whichever backend DATABASE_URL names

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::time::Duration;

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    ProductUpdateConsentSource, ProductUpdateEmailFrequency, ProductUpdateSurface, Tenant,
    TenantId, User,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_test_support::db::create_concurrent_test_db;
use pierre_test_support::server::create_test_user;
use sqlx::Row;
use tokio::time::sleep;
use uuid::Uuid;

/// Take the person's row in the test's own transaction, as a change of the
/// choice in flight does.
const HOLD_ROW: &str = "UPDATE product_update_preferences SET updated_at = updated_at \
                        WHERE CAST(user_id AS TEXT) = $1";

/// Copy the person's receipt as a new one, `$1` the source, `$2` the time,
/// `$3` the person.
const COPY_RECEIPT: &str = "INSERT INTO product_update_consent_events \
     (tenant_id, user_id, email_frequency, source, surface, locale, wording_version, occurred_at) \
     SELECT tenant_id, user_id, email_frequency, $1, surface, locale, wording_version, $2 \
     FROM product_update_consent_events WHERE CAST(user_id AS TEXT) = $3";

/// Date every receipt of the person `$2` at `$1`.
const DATE_RECEIPTS: &str = "UPDATE product_update_consent_events SET occurred_at = $1 \
                             WHERE CAST(user_id AS TEXT) = $2";

/// When each receipt of the person `$1` says the choice was made, oldest
/// first.
const RECEIPT_TIMES: &str = "SELECT occurred_at FROM product_update_consent_events \
                             WHERE CAST(user_id AS TEXT) = $1 ORDER BY id";

/// Run `$body` with `$pool` bound to the database's own pool, whichever
/// backend it is.
macro_rules! on_pool {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db.backend() {
            DatabaseBackend::SQLite(backend) => {
                let $pool = backend.pool();
                $body
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(backend) => {
                let $pool = backend.pool();
                $body
            }
        }
    };
}

/// A person who chose weekly five minutes ago, and the tenant they chose it
/// in.
async fn weekly_reader(db: &Database, email: &str) -> (Uuid, TenantId) {
    let repos = db.repositories();
    let user: User = create_test_user(email, None);
    repos.users.create(&user).await.unwrap();
    let tenant = TenantId::generate();
    repos
        .tenants
        .create(&Tenant {
            id: tenant,
            name: "Ordering tenant".to_owned(),
            slug: format!("ordering-{tenant}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user.id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await
        .unwrap();
    repos
        .product_updates
        .set(
            user.id,
            tenant,
            ProductUpdateEmailFrequency::Weekly,
            ProductUpdateConsentSource::Settings,
            ProductUpdateSurface::Web,
            "fr",
        )
        .await
        .unwrap();
    let chosen = Timestamp::now().checked_sub(Elapsed::minutes(5)).unwrap();
    on_pool!(db, |pool| {
        sqlx::query(DATE_RECEIPTS)
            .bind(chosen)
            .bind(user.id.to_string())
            .execute(pool)
            .await
            .unwrap();
    });
    (user.id, tenant)
}

/// When each receipt of `user_id` says the choice was made, oldest first.
async fn receipt_times(db: &Database, user_id: Uuid) -> Vec<Timestamp> {
    on_pool!(db, |pool| {
        sqlx::query(RECEIPT_TIMES)
            .bind(user_id.to_string())
            .fetch_all(pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<Timestamp, _>("occurred_at"))
            .collect()
    })
}

/// Return once another statement waits on the lock the test holds.
///
/// `PostgreSQL` reports the wait, so the test proceeds only once the racer is
/// really blocked. `SQLite` reports nothing; half a second is then the wait,
/// far longer than the racer takes to reach the lock.
async fn racer_waits(db: &Database) {
    match db.backend() {
        DatabaseBackend::SQLite(_) => sleep(Duration::from_millis(500)).await,
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(backend) => {
            const WAITING: &str = "SELECT COUNT(*) AS waiting FROM pg_stat_activity \
                                   WHERE datname = current_database() AND wait_event_type = 'Lock'";
            for _ in 0..200 {
                let waiting: i64 = sqlx::query(WAITING)
                    .fetch_one(backend.pool())
                    .await
                    .unwrap()
                    .get("waiting");
                if waiting > 0 {
                    return;
                }
                sleep(Duration::from_millis(50)).await;
            }
            panic!("the racer never waited on the row the test holds");
        }
    }
}

/// A narrowing that arrives while a choice is being saved waits for that
/// save and then sees its receipt: a later choice still being written is
/// never overwritten. On `PostgreSQL` the row lock the narrowing takes before
/// it reads the receipts is what makes it wait; without it, the narrowing
/// reads the receipts as they stood before the save committed.
#[tokio::test]
async fn a_narrowing_waits_for_a_choice_being_saved() {
    let db = create_concurrent_test_db().await.unwrap();
    let (kai, tenant) = weekly_reader(&db, "kai@ordering.test").await;
    let opted_out = Timestamp::now().checked_sub(Elapsed::seconds(200)).unwrap();
    let chosen_again = Timestamp::now().checked_sub(Elapsed::seconds(10)).unwrap();

    // A save of weekly made after the opt-out, still in flight when the
    // opt-out is processed.
    let moved = on_pool!(db, |pool| {
        let mut saving = pool.begin().await.unwrap();
        sqlx::query(HOLD_ROW)
            .bind(kai.to_string())
            .execute(&mut *saving)
            .await
            .unwrap();
        sqlx::query(COPY_RECEIPT)
            .bind("settings")
            .bind(chosen_again)
            .bind(kai.to_string())
            .execute(&mut *saving)
            .await
            .unwrap();
        let narrowing = db
            .repositories()
            .product_updates
            .narrow_from_unsubscribe_link(
                kai,
                tenant,
                ProductUpdateEmailFrequency::Weekly,
                ProductUpdateEmailFrequency::Launches,
                "fr",
                opted_out,
            );
        let commit = async {
            racer_waits(&db).await;
            saving.commit().await.unwrap();
        };
        tokio::join!(narrowing, commit).0.unwrap()
    });

    assert!(
        moved.is_none(),
        "bug: an opt-out overwrote the later choice that was being saved: {moved:?}"
    );
    assert_eq!(
        db.repositories()
            .product_updates
            .get(kai)
            .await
            .unwrap()
            .email_frequency,
        ProductUpdateEmailFrequency::Weekly,
        "bug: the later choice was narrowed"
    );
}

/// A choice saved while a narrowing is being stored waits for it and is
/// dated no earlier than it: ordered by time, the receipts end on the choice
/// that is stored, never on an opt-out it overwrote.
#[tokio::test]
async fn a_choice_saved_during_a_narrowing_is_dated_after_it() {
    let db = create_concurrent_test_db().await.unwrap();
    let (lou, tenant) = weekly_reader(&db, "lou@ordering.test").await;

    on_pool!(db, |pool| {
        let mut narrowing = pool.begin().await.unwrap();
        sqlx::query(HOLD_ROW)
            .bind(lou.to_string())
            .execute(&mut *narrowing)
            .await
            .unwrap();
        let saving = db.repositories().product_updates.set(
            lou,
            tenant,
            ProductUpdateEmailFrequency::Weekly,
            ProductUpdateConsentSource::Settings,
            ProductUpdateSurface::Web,
            "fr",
        );
        let commit = async {
            racer_waits(&db).await;
            // Dated once the save already waits: a save stamped before it
            // reached the row carries an earlier time than this.
            sqlx::query(COPY_RECEIPT)
                .bind("unsubscribe_link")
                .bind(Timestamp::now())
                .bind(lou.to_string())
                .execute(&mut *narrowing)
                .await
                .unwrap();
            narrowing.commit().await.unwrap();
        };
        tokio::join!(saving, commit).0.unwrap();
    });

    let times = receipt_times(&db, lou).await;
    assert_eq!(
        times.len(),
        3,
        "weekly, the opt-out, weekly again: {times:?}"
    );
    assert!(
        times[2] >= times[1],
        "bug: the weekly choice stored last is dated before the opt-out it overwrote: {times:?}"
    );
}
