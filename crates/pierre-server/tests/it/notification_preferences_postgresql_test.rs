// ABOUTME: PostgreSQL-lane tests for the notification tables — the category CHECK and the service round trip
// ABOUTME: Every notification table, apns_devices included, is written and read back through dravr-commere on the engine prod runs

//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `PostgreSQL` notification table tests.
//
// This `//!` must precede the crate-level `#![cfg]`: when the feature is off the
// cfg empties the crate (dropping any inner `#![allow(missing_docs)]`), so without
// a surviving crate doc the command-line `-D warnings` trips `missing_docs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgresql")]

use dravr_tronc::dates::{CivilTime, Timestamp};
use dravr_tronc::notifications::apns::ApnsEnvironment;
use pierre_notifications::models::TransportPolicy as PushTransportPolicy;
use pierre_notifications::models::{
    CreateNotificationParams, CreateScheduledNotificationParams, NotificationCategory,
    RegisterApnsDevice, UpsertNotificationPreferenceParams,
};
use pierre_notifications::{NotificationService, TenantId};
use pierre_test_support::db::create_test_db;
use serde_json::json;
use uuid::Uuid;

/// The name 20260311000007's inline column CHECK received from `PostgreSQL`,
/// which 20260826000007 re-created under the same name.
const CATEGORY_CHECK_CONSTRAINT: &str = "notification_preferences_category_check";

/// The shipped statements, so this replays what a deploy runs on `PostgreSQL`.
const DELETE_AI_AND_REMINDERS_ROWS_MIGRATION_SQL: &str = include_str!(
    "../../../../migrations_pg/20261106140000_delete_ai_and_reminders_notification_rows.sql"
);

async fn insert_preference(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    tenant_id: Uuid,
    category: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO notification_preferences (id, user_id, tenant_id, category, enabled) \
         VALUES ($1, $2, $3, $4, FALSE)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(user_id.to_string())
    .bind(tenant_id.to_string())
    .bind(category)
    .execute(pool)
    .await
    .map(|_| ())
}

// carnet#1436: the retired categories go from both tables and every other
// category's rows stay. Nothing can create or manage a schedule any more, so every
// schedule goes, whatever its type.
#[tokio::test]
async fn test_pg_migration_deletes_the_retired_rows_and_schedules_and_nothing_else() {
    let db = create_test_db().await.unwrap();
    let pool = db.postgres_pool().expect("PG lane");
    let user_id = Uuid::new_v4();
    let tenant_id = Uuid::new_v4();
    for category in ["ai", "reminders", "training"] {
        insert_preference(pool, user_id, tenant_id, category)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO notifications \
                (id, user_id, tenant_id, category, notification_type, title, body) \
             VALUES ($1, $2, $3, $4, 'event', 'title', 'body')",
        )
        .bind(Uuid::new_v4())
        .bind(user_id.to_string())
        .bind(tenant_id.to_string())
        .bind(category)
        .execute(pool)
        .await
        .unwrap();
    }
    for notification_type in [
        "weekly_training_summary",
        "workout_reminder",
        "weekly_digest",
        "some_other_type",
    ] {
        sqlx::query(
            "INSERT INTO scheduled_notifications \
                (id, user_id, tenant_id, notification_type, schedule_cron) \
             VALUES ($1, $2, $3, $4, '0 8 * * 1')",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user_id.to_string())
        .bind(tenant_id.to_string())
        .bind(notification_type)
        .execute(pool)
        .await
        .unwrap();
    }

    sqlx::raw_sql(DELETE_AI_AND_REMINDERS_ROWS_MIGRATION_SQL)
        .execute(pool)
        .await
        .unwrap();

    for (sql, expected) in [
        (
            "SELECT category FROM notification_preferences WHERE tenant_id = $1",
            vec!["training"],
        ),
        (
            "SELECT category FROM notifications WHERE tenant_id = $1",
            vec!["training"],
        ),
        (
            "SELECT notification_type FROM scheduled_notifications WHERE tenant_id = $1",
            Vec::new(),
        ),
    ] {
        let remaining: Vec<String> = sqlx::query_scalar(sql)
            .bind(tenant_id.to_string())
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(remaining, expected, "{sql}");
    }
}

#[tokio::test]
async fn test_pg_category_check_matches_the_enum() {
    let db = create_test_db().await.unwrap();
    let pool = db.postgres_pool().expect("PG lane");
    let user_id = Uuid::new_v4();
    let tenant_id = Uuid::new_v4();

    // The migration replaced the constraint under its original name, so the
    // table carries exactly one category CHECK and it is the rebuilt one.
    let definitions: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(c.oid) FROM pg_constraint c \
         JOIN pg_class t ON t.oid = c.conrelid \
         WHERE t.relname = 'notification_preferences' AND c.contype = 'c'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        definitions.len(),
        1,
        "one CHECK expected, got {definitions:?}"
    );
    let definition = &definitions[0];
    for category in NotificationCategory::all() {
        assert!(
            definition.contains(&format!("'{}'", category.as_str())),
            "{definition} must admit {category}"
        );
    }
    for retired in ["'social'", "'group'"] {
        assert!(
            !definition.contains(retired),
            "{definition} must not admit {retired}"
        );
    }

    for retired in ["social", "group"] {
        let err = insert_preference(pool, user_id, tenant_id, retired)
            .await
            .expect_err("a retired category must violate the CHECK");
        assert!(
            err.to_string().contains(CATEGORY_CHECK_CONSTRAINT),
            "expected {CATEGORY_CHECK_CONSTRAINT} violation for {retired}, got: {err}"
        );
    }
    for category in NotificationCategory::all() {
        insert_preference(pool, user_id, tenant_id, category.as_str())
            .await
            .unwrap();
    }

    // The dispatcher reads every stored category back as the enum it came from.
    let service = NotificationService::from_postgres(pool.clone());
    let prefs = service
        .get_notification_preferences(user_id, TenantId(tenant_id))
        .await
        .unwrap();
    let mut stored: Vec<NotificationCategory> = prefs.iter().map(|p| p.category).collect();
    let mut expected = NotificationCategory::all().to_vec();
    stored.sort_by_key(NotificationCategory::as_str);
    expected.sort_by_key(NotificationCategory::as_str);
    assert_eq!(stored, expected);
    assert!(prefs.iter().all(|p| !p.enabled));
}

// On PostgreSQL notification_preferences and scheduled_notifications store
// their id as TEXT holding a UUID string while notifications.id alone is a
// native UUID (20260401000002), and the preference JSON and quiet hours are
// TEXT on every table. dravr-commere's PostgreSQL repository followed none of
// that until 0.3.3 — ids bound and decoded as the wrong type, the preference
// columns read back as None — and nothing in the SQLite-only suite could
// tell. Each table is written and read back here through the service, on
// PostgreSQL, field by field; apns_devices (20261208150000) with them.
#[tokio::test]
async fn test_pg_notification_service_round_trips_every_table() {
    let db = create_test_db().await.unwrap();
    let pool = db.postgres_pool().expect("PG lane");
    let service = NotificationService::from_postgres(pool.clone());
    let user_id = Uuid::new_v4();
    let tenant_id = TenantId(Uuid::new_v4());

    // apns_devices: registered, read back and deactivated through the
    // service, every column the registration fills checked.
    let device = service
        .register_apns_device(&RegisterApnsDevice {
            user_id,
            tenant_id,
            installation_id: "6F9619FF-8B86-D011-B42D-00C04FC964FF".to_owned(),
            token: "AB".repeat(32),
            environment: ApnsEnvironment::Production,
            alerts_allowed: true,
            grant_id: "pg-lane-family".to_owned(),
        })
        .await
        .unwrap();
    let devices = service
        .active_apns_devices(user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(devices.len(), 1, "bug: the device is not listed");
    assert_eq!(
        devices[0].id, device.id,
        "bug: the listed device is not the one registered"
    );
    assert_eq!(
        devices[0].token,
        "ab".repeat(32),
        "the token is stored lowercase"
    );
    assert_eq!(
        devices[0].environment,
        ApnsEnvironment::Production,
        "bug: the device lost its token's environment"
    );
    assert_eq!(
        devices[0].grant_id, "pg-lane-family",
        "bug: the device lost the sign-in it registered under"
    );
    assert!(
        devices[0].alerts_allowed && devices[0].active,
        "bug: a registered device allowing alerts is not active"
    );
    assert!(
        service
            .deactivate_apns_device(user_id, tenant_id, "6F9619FF-8B86-D011-B42D-00C04FC964FF")
            .await
            .unwrap(),
        "bug: deactivating the active device reported nothing deactivated"
    );
    assert!(
        service
            .active_apns_devices(user_id, tenant_id)
            .await
            .unwrap()
            .is_empty(),
        "bug: a deactivated device is still listed for a push"
    );

    // notification_preferences
    service
        .upsert_notification_preference(&UpsertNotificationPreferenceParams {
            user_id,
            tenant_id,
            category: "coach".to_owned(),
            enabled: false,
            sub_preferences: Some(json!({"coach_message": false})),
            quiet_hours_start: Some("22:00".to_owned()),
            quiet_hours_end: Some("07:00".to_owned()),
            timezone: Some("America/Montreal".to_owned()),
            max_per_day: Some(3),
        })
        .await
        .unwrap();
    let prefs = service
        .get_notification_preferences(user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(prefs.len(), 1);
    assert_eq!(prefs[0].category, NotificationCategory::Coach);
    assert!(!prefs[0].enabled);
    assert_eq!(
        prefs[0].sub_preferences,
        Some(json!({"coach_message": false}))
    );
    assert_eq!(
        prefs[0].quiet_hours_start,
        CivilTime::from_hms(22, 0, 0).ok()
    );
    assert_eq!(prefs[0].quiet_hours_end, CivilTime::from_hms(7, 0, 0).ok());
    assert_eq!(prefs[0].timezone.as_deref(), Some("America/Montreal"));
    assert_eq!(prefs[0].max_per_day, Some(3));

    // notifications
    let created = service
        .create_notification(&CreateNotificationParams {
            user_id,
            tenant_id,
            category: NotificationCategory::Coach,
            notification_type: "coach_message".to_owned(),
            title: "Tempo".to_owned(),
            body: "Ready for tomorrow?".to_owned(),
            data: Some(json!({"screen": "coach"})),
            image_url: None,
            actions: None,
            transport_policy: PushTransportPolicy::AnyTransport,
        })
        .await
        .unwrap();
    let (listed, total, unread) = service
        .list_notifications(user_id, tenant_id, 10, 0, None, false)
        .await
        .unwrap();
    assert_eq!((listed.len(), total, unread), (1, 1, 1));
    assert_eq!(listed[0].id, created.id);
    assert_eq!(listed[0].category, NotificationCategory::Coach);
    assert_eq!(listed[0].title, "Tempo");
    assert_eq!(listed[0].data, Some(json!({"screen": "coach"})));
    assert!(service
        .mark_notification_read(user_id, tenant_id, created.id)
        .await
        .unwrap());
    assert_eq!(
        service.get_unread_count(user_id, tenant_id).await.unwrap(),
        0
    );

    // scheduled_notifications
    let schedule = service
        .create_scheduled_notification(&CreateScheduledNotificationParams {
            user_id,
            tenant_id,
            notification_type: "weekly_training_summary".to_owned(),
            schedule_cron: "0 8 * * 1".to_owned(),
            timezone: "America/Montreal".to_owned(),
            next_fire_at: Timestamp::now(),
        })
        .await
        .unwrap();
    let schedules = service
        .list_scheduled_notifications(user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].id, schedule.id);
    assert_eq!(schedules[0].schedule_cron, "0 8 * * 1");
    assert_eq!(schedules[0].timezone, "America/Montreal");
    assert!(service
        .delete_scheduled_notification(schedule.id, user_id, tenant_id)
        .await
        .unwrap());
    assert!(service
        .list_scheduled_notifications(user_id, tenant_id)
        .await
        .unwrap()
        .is_empty());
}

// A phone whose owner refuses alerts keeps its row, and is never listed for
// a push: an APNs 200 to it would count as reaching someone who sees nothing
// (carnet#1857). Registering the install again with alerts allowed lists it.
#[tokio::test]
async fn test_pg_a_device_that_refuses_alerts_is_never_listed_for_push() {
    let db = create_test_db().await.unwrap();
    let pool = db.postgres_pool().expect("PG lane");
    let service = NotificationService::from_postgres(pool.clone());
    let user_id = Uuid::new_v4();
    let tenant_id = TenantId(Uuid::new_v4());
    let register = |alerts_allowed| RegisterApnsDevice {
        user_id,
        tenant_id,
        installation_id: "pg-install".to_owned(),
        token: "cd".repeat(32),
        environment: ApnsEnvironment::Sandbox,
        alerts_allowed,
        grant_id: "pg-family".to_owned(),
    };

    service
        .register_apns_device(&register(false))
        .await
        .unwrap();
    assert!(
        service
            .active_apns_devices(user_id, tenant_id)
            .await
            .unwrap()
            .is_empty(),
        "bug: a device that refuses alerts was listed for a push"
    );

    service.register_apns_device(&register(true)).await.unwrap();
    let devices = service
        .active_apns_devices(user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(devices.len(), 1, "one install holds one row");
    assert!(
        devices[0].alerts_allowed,
        "bug: registering again with alerts allowed did not update the row"
    );
}
