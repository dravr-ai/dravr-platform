// ABOUTME: Integration tests for the notification dispatch service and trigger pipeline
// ABOUTME: Tests preference checking, quiet hours, frequency caps, and awaited triggers
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    missing_docs,
    clippy::wildcard_in_or_patterns,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::module_name_repetitions,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::uninlined_format_args
)]

#[cfg(feature = "client-notifications")]
mod dispatch_tests {
    use crate::common::{create_test_server_resources, create_test_tenant};
    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::factory::DatabaseBackend;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_notifications::models::TransportPolicy as PushTransportPolicy;
    use pierre_notifications::models::{
        CreateNotificationParams, Notification, NotificationCategory,
        UpsertNotificationPreferenceParams,
    };
    use pierre_notifications::{
        triggers as notification_triggers, DispatchOutcome, DispatchRequest, NotificationService,
        PushTier, SuppressionReason, TenantId,
    };
    use pierre_services::notification_localizer::UserLocaleNotificationLocalizer;
    use pierre_tool_runtime::context::{scoped_conversation_id, CONVERSATION_ID};
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tokio::time::{sleep, Duration};
    use uuid::Uuid;

    // ════════════════════════════════════════════════════════════════
    // Setup helpers
    // ════════════════════════════════════════════════════════════════

    /// The notification service the server boots: the upstream pipeline on
    /// whichever backend the test database is, plus the localizer that renders
    /// each event in the recipient's language. Without the localizer a row
    /// would carry the catalogue keys, which is not what any deployment does.
    fn notification_service(resources: &ServerContext) -> NotificationService {
        let service = match resources.agent.database.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                NotificationService::from_sqlite(sqlite.pool().clone())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                NotificationService::from_postgres(pg.pool().clone())
            }
        };
        service.with_localizer(Arc::new(UserLocaleNotificationLocalizer::new(
            Arc::clone(&resources.common.repos),
            Arc::clone(&resources.mcp.messaging_strings_registry),
        )))
    }

    /// A string the stored row's `data` carries under `key`, or `None` when the
    /// row carries no such key — a missing key, never a null one.
    fn data_str<'a>(notification: &'a Notification, key: &str) -> Option<&'a str> {
        notification
            .data
            .as_ref()
            .and_then(|data| data.get(key))
            .and_then(Value::as_str)
    }

    /// Whether the stored row's `data` carries `key` at all.
    fn data_has(notification: &Notification, key: &str) -> bool {
        notification
            .data
            .as_ref()
            .is_some_and(|data| data.get(key).is_some())
    }

    async fn setup_service() -> (Arc<NotificationService>, Uuid, TenantId) {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "dispatch_test@example.com")
            .await
            .unwrap();

        // Get tenant ID from user's tenants
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        // Use the notification service from resources if available, else create a new one
        let service = resources
            .common
            .notification_service
            .clone()
            .unwrap_or_else(|| Arc::new(notification_service(&resources)));

        (service, user.id, tenant_id)
    }

    fn make_test_request(
        user_id: Uuid,
        tenant_id: TenantId,
        category: NotificationCategory,
    ) -> DispatchRequest {
        DispatchRequest {
            user_id,
            tenant_id,
            category,
            notification_type: "test_notification".to_owned(),
            title: "Test Notification".to_owned(),
            body: "This is a test notification".to_owned(),
            data: Some(json!({ "screen": "test" })),
            image_url: None,
            actions: None,
            bypass_frequency_cap: false,
            transport_policy: PushTransportPolicy::AnyTransport,
        }
    }

    /// A quiet-hours window guaranteed to contain the moment the test runs.
    ///
    /// The evaluator is `dravr-commere`'s `is_quiet_hours` (src/dispatch.rs),
    /// not anything in this workspace, which is why grepping `crates/` for it
    /// finds only the `SuppressionReason::QuietHours` variant. It branches on
    /// `start <= end`:
    ///
    ///   same-day  `now >= start && now < end`
    ///   overnight `now >= start || now < end`
    ///
    /// The overnight branch always leaves `[end, start)` uncovered, so NO fixed
    /// window is "always quiet". `23:00 → 22:59` leaves exactly the minute
    /// 22:59:00–22:59:59, and a real `PostgreSQL` run landed in it at 22:59:24 and
    /// failed — 0.07% of runs, which is why main never caught it. `start == end`
    /// is worse: it takes the same-day branch, where `now >= X && now < X` is
    /// never true, so quiet hours would never apply at all.
    ///
    /// Anchoring on the current time puts `now` a full hour inside the window on
    /// whichever branch it lands, so there is no gap to fall into.
    ///
    /// The timezone is returned WITH the window rather than written separately at
    /// the call site, because the evaluator resolves "now" in the preference's own
    /// timezone (`dispatch.rs:260`, `Timestamp::now().with_timezone(&tz)`). A window
    /// computed in one zone and stored beside another is wrong by that offset —
    /// whole hours, which the one-hour margin cannot absorb. Returning the three
    /// together makes that desync unrepresentable instead of merely discouraged.
    fn quiet_window_around_now() -> (String, String, String) {
        let now = Timestamp::now();
        let start = (now - Elapsed::hours(1)).format("%H:%M").unwrap();
        let end = (now + Elapsed::hours(1)).format("%H:%M").unwrap();
        (start, end, "UTC".to_owned())
    }

    // ════════════════════════════════════════════════════════════════
    // Dispatch basic tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_dispatch_persists_notification_no_devices() {
        let (service, user_id, tenant_id) = setup_service().await;

        let request = make_test_request(user_id, tenant_id, NotificationCategory::Training);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        // No device is ever pushed: the notification is persisted for the feed
        match outcome {
            DispatchOutcome::PersistedNoDevices { notification_id } => {
                assert!(!notification_id.is_nil(), "Notification ID should be valid");
            }
            DispatchOutcome::Suppressed(reason) => {
                panic!("Expected PersistedNoDevices, got Suppressed({reason:?})")
            }
        }
    }

    #[tokio::test]
    async fn test_dispatch_creates_notification_record() {
        let (service, user_id, tenant_id) = setup_service().await;

        let request = make_test_request(user_id, tenant_id, NotificationCategory::Recovery);
        service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        // Verify the notification was persisted via the same service
        let (notifications, total, _unread) = service
            .list_notifications(user_id, tenant_id, 10, 0, None, false)
            .await
            .unwrap();

        assert!(total >= 1, "Dispatch should persist a notification record");
        assert!(!notifications.is_empty());
    }

    // ════════════════════════════════════════════════════════════════
    // Preference checking tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_dispatch_suppressed_when_category_disabled() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "suppressed@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Disable the training category
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "training".to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();

        let request = make_test_request(user.id, tenant_id, NotificationCategory::Training);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        match outcome {
            DispatchOutcome::Suppressed(reason) => {
                assert_eq!(reason, SuppressionReason::CategoryDisabled);
            }
            DispatchOutcome::PersistedNoDevices { notification_id } => {
                panic!("Expected Suppressed(CategoryDisabled), got PersistedNoDevices({notification_id})")
            }
        }
    }

    #[tokio::test]
    async fn test_dispatch_allowed_when_different_category_disabled() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "diff_cat@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Disable RECOVERY category
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "recovery".to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();

        // Send a TRAINING notification — should NOT be suppressed
        let request = make_test_request(user.id, tenant_id, NotificationCategory::Training);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        match outcome {
            DispatchOutcome::PersistedNoDevices { .. } => {
                // Expected: training is not disabled, so the row is persisted
            }
            DispatchOutcome::Suppressed(reason) => {
                panic!("Training should not be suppressed, got {reason:?}");
            }
        }
    }

    #[tokio::test]
    async fn test_dispatch_suppressed_when_frequency_cap_exceeded() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "freq_cap@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Set max_per_day = 2 for training
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "training".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: Some(2),
            })
            .await
            .unwrap();

        // Create 2 notifications to exhaust the cap
        for i in 0..2 {
            service
                .create_notification(&CreateNotificationParams {
                    user_id: user.id,
                    tenant_id,
                    category: NotificationCategory::Training,
                    notification_type: format!("test_{i}"),
                    title: format!("Test {i}"),
                    body: format!("Body {i}"),
                    data: None,
                    image_url: None,
                    actions: None,
                    transport_policy: PushTransportPolicy::AnyTransport,
                })
                .await
                .unwrap();
        }

        // Third dispatch should be suppressed by frequency cap
        let request = make_test_request(user.id, tenant_id, NotificationCategory::Training);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        match outcome {
            DispatchOutcome::Suppressed(reason) => {
                assert_eq!(reason, SuppressionReason::FrequencyCapExceeded);
            }
            DispatchOutcome::PersistedNoDevices { notification_id } => {
                panic!("Expected Suppressed(FrequencyCapExceeded), got PersistedNoDevices({notification_id})")
            }
        }
    }

    #[tokio::test]
    async fn test_dispatch_no_preference_defaults_to_enabled() {
        let (service, user_id, tenant_id) = setup_service().await;

        // No preferences set — defaults should allow delivery
        let request = make_test_request(user_id, tenant_id, NotificationCategory::Achievement);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        // Should be persisted (no devices, but not suppressed)
        assert!(
            !matches!(outcome, DispatchOutcome::Suppressed(_)),
            "Notification should not be suppressed when no preference is set"
        );
    }

    // ════════════════════════════════════════════════════════════════
    // Quiet hours tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_dispatch_suppressed_during_quiet_hours() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "quiet@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // A window anchored on the current time, so the run cannot land in the
        // gap every fixed window leaves — see quiet_window_around_now.
        let (quiet_start, quiet_end, quiet_tz) = quiet_window_around_now();
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "training".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: Some(quiet_start),
                quiet_hours_end: Some(quiet_end),
                timezone: Some(quiet_tz),
                max_per_day: None,
            })
            .await
            .unwrap();

        let request = make_test_request(user.id, tenant_id, NotificationCategory::Training);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();

        match outcome {
            DispatchOutcome::Suppressed(reason) => {
                assert_eq!(reason, SuppressionReason::QuietHours);
            }
            DispatchOutcome::PersistedNoDevices { notification_id } => {
                panic!("Expected Suppressed(QuietHours), got PersistedNoDevices({notification_id})")
            }
        }
    }

    // ════════════════════════════════════════════════════════════════
    // count_notifications_since tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_count_notifications_since() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "count_test@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Create 3 training notifications
        for i in 0..3 {
            service
                .create_notification(&CreateNotificationParams {
                    user_id: user.id,
                    tenant_id,
                    category: NotificationCategory::Training,
                    notification_type: format!("training_{i}"),
                    title: format!("Training {i}"),
                    body: format!("Body {i}"),
                    data: None,
                    image_url: None,
                    actions: None,
                    transport_policy: PushTransportPolicy::AnyTransport,
                })
                .await
                .unwrap();
        }

        // Create 1 recovery notification
        service
            .create_notification(&CreateNotificationParams {
                user_id: user.id,
                tenant_id,
                category: NotificationCategory::Recovery,
                notification_type: "recovery_0".to_owned(),
                title: "Recovery".to_owned(),
                body: "Body".to_owned(),
                data: None,
                image_url: None,
                actions: None,
                transport_policy: PushTransportPolicy::AnyTransport,
            })
            .await
            .unwrap();

        let since = Timestamp::now() - Elapsed::hours(1);

        // Count training notifications
        let training_count = service
            .count_notifications_since(user.id, tenant_id, "training", since)
            .await
            .unwrap();
        assert_eq!(training_count, 3, "Should count 3 training notifications");

        // Count recovery notifications
        let recovery_count = service
            .count_notifications_since(user.id, tenant_id, "recovery", since)
            .await
            .unwrap();
        assert_eq!(recovery_count, 1, "Should count 1 recovery notification");

        // Count with a future timestamp (should be 0)
        let future_since = Timestamp::now() + Elapsed::hours(1);
        let future_count = service
            .count_notifications_since(user.id, tenant_id, "training", future_since)
            .await
            .unwrap();
        assert_eq!(future_count, 0, "Future timestamp should return 0");
    }

    // ════════════════════════════════════════════════════════════════
    // Trigger function tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_trigger_training_load_alert() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "load_alert@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_training_load_alert(
            &service,
            user.id,
            tenant_id,
            85.0,
            Some("conv-load-1"),
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("training"), false)
            .await
            .unwrap();

        assert!(!notifications.is_empty());
        assert_eq!(notifications[0].notification_type, "training_load_alert");
        assert!(notifications[0].body.contains("85"));
        // The alert opens the conversation the load was computed in.
        assert_eq!(data_str(&notifications[0], "screen"), Some("coach"));
        assert_eq!(data_str(&notifications[0], "id"), Some("conv-load-1"));
    }

    #[tokio::test]
    async fn test_trigger_low_recovery_score() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "recovery_low@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_low_recovery_score(&service, user.id, tenant_id, 32.0, None)
            .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("recovery"), false)
            .await
            .unwrap();

        assert!(!notifications.is_empty());
        assert_eq!(notifications[0].notification_type, "low_recovery_score");
        assert!(notifications[0].body.contains("32"));
        // Computed outside any conversation (an MCP or A2A client calling the
        // tool): there is no thread to open, so the row names no destination.
        assert!(
            !data_has(&notifications[0], "screen"),
            "no screen key at all: {:?}",
            notifications[0].data
        );
        assert!(!data_has(&notifications[0], "id"));
    }

    #[tokio::test]
    async fn test_trigger_overtraining_warning() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "overtrain@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_overtraining_warning(
            &service,
            user.id,
            tenant_id,
            Some("conv-fatigue-1"),
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("recovery"), false)
            .await
            .unwrap();

        assert!(!notifications.is_empty());
        assert_eq!(notifications[0].notification_type, "overtraining_warning");
        assert_eq!(data_str(&notifications[0], "screen"), Some("coach"));
        assert_eq!(data_str(&notifications[0], "id"), Some("conv-fatigue-1"));
    }

    #[tokio::test]
    async fn test_trigger_personal_record() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "pr_detect@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_personal_record(
            &service,
            user.id,
            tenant_id,
            "activity_456",
            "10k",
            "44:14",
            TransportPolicy::AnyTransport,
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("achievement"), false)
            .await
            .unwrap();

        assert!(!notifications.is_empty());
        assert_eq!(notifications[0].notification_type, "personal_record");
        assert_eq!(
            notifications[0].body, "Nouveau record sur 10 km : 44:14",
            "the distance code is named in the athlete's language"
        );
        assert_eq!(data_str(&notifications[0], "screen"), Some("activity"));
        assert_eq!(data_str(&notifications[0], "id"), Some("activity_456"));
    }

    #[tokio::test]
    async fn test_trigger_fitness_improvement() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "fitness_impr@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_fitness_improvement(
            &service,
            user.id,
            tenant_id,
            "FTP",
            "265W",
            Some("conv-fitness-1"),
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("achievement"), false)
            .await
            .unwrap();

        assert!(!notifications.is_empty());
        assert_eq!(notifications[0].notification_type, "fitness_improvement");
        assert!(notifications[0].body.contains("FTP"));
        assert!(notifications[0].body.contains("265W"));
        // The improvement opens the thread where the agent computed the score.
        assert_eq!(data_str(&notifications[0], "screen"), Some("coach"));
        assert_eq!(data_str(&notifications[0], "id"), Some("conv-fitness-1"));
    }

    /// What the analytics tools do: the executor scopes the turn's
    /// conversation around the tool body, and the trigger the body fires reads
    /// it through `scoped_conversation_id`, so the stored row opens that thread.
    #[tokio::test]
    async fn an_insight_fired_inside_a_conversation_scope_opens_that_thread() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "fitness_scoped@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());
        let service = Arc::new(notification_service(&resources));

        assert_eq!(
            scoped_conversation_id(),
            None,
            "no conversation outside a tool body"
        );
        CONVERSATION_ID
            .scope(Some("conv-scoped-1".to_owned()), async {
                notification_triggers::trigger_fitness_improvement(
                    &service,
                    user.id,
                    tenant_id,
                    "Fitness Score",
                    "48",
                    scoped_conversation_id().as_deref(),
                )
                .await;
            })
            .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("achievement"), false)
            .await
            .unwrap();
        assert_eq!(notifications.len(), 1);
        assert_eq!(data_str(&notifications[0], "screen"), Some("coach"));
        assert_eq!(data_str(&notifications[0], "id"), Some("conv-scoped-1"));
    }

    // ════════════════════════════════════════════════════════════════
    // Multi-tenant isolation
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_dispatch_tenant_isolation() {
        let resources = create_test_server_resources().await.unwrap();
        let (user_a, _token_a) = create_test_tenant(&resources, "tenant_a_dispatch@example.com")
            .await
            .unwrap();
        let (user_b, _token_b) = create_test_tenant(&resources, "tenant_b_dispatch@example.com")
            .await
            .unwrap();

        let tenants_a = resources
            .common
            .repos
            .tenants
            .list_for_user(user_a.id)
            .await
            .unwrap();
        let tenant_id_a = TenantId(tenants_a[0].id.as_uuid());
        let tenants_b = resources
            .common
            .repos
            .tenants
            .list_for_user(user_b.id)
            .await
            .unwrap();
        let tenant_id_b = TenantId(tenants_b[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        // Dispatch to user A
        notification_triggers::trigger_training_load_alert(
            &service,
            user_a.id,
            tenant_id_a,
            90.0,
            None,
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        // User A should have the notification
        let (notifs_a, _total_a, _unread_a) = service
            .list_notifications(user_a.id, tenant_id_a, 10, 0, None, false)
            .await
            .unwrap();
        assert_eq!(notifs_a.len(), 1, "User A should have 1 notification");

        // User B should NOT have any notifications
        let (notifs_b, _total_b, _unread_b) = service
            .list_notifications(user_b.id, tenant_id_b, 10, 0, None, false)
            .await
            .unwrap();
        assert_eq!(
            notifs_b.len(),
            0,
            "User B should have 0 notifications — tenant isolation"
        );
    }

    // ════════════════════════════════════════════════════════════════
    // Suppressed trigger does NOT create notification
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_suppressed_dispatch_does_not_persist() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "no_persist@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Disable achievement category
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "achievement".to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();

        let request = make_test_request(user.id, tenant_id, NotificationCategory::Achievement);
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            DispatchOutcome::Suppressed(SuppressionReason::CategoryDisabled)
        ));

        // Verify no notification was created
        let (notifications, total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("achievement"), false)
            .await
            .unwrap();
        assert_eq!(total, 0, "Suppressed notifications should not be persisted");
        assert!(notifications.is_empty());
    }

    // ════════════════════════════════════════════════════════════════
    // Agent trigger tests (Phase 3)
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_trigger_routine_post_stores_the_agent_message() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "coach_msg@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        notification_triggers::trigger_routine_post(
            &service,
            user.id,
            tenant_id,
            "conv-001",
            "Running Coach",
            None,
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user.id, tenant_id, 10, 0, Some("coach"), false)
            .await
            .unwrap();

        assert!(
            !notifications.is_empty(),
            "Coach message trigger should create notification"
        );
        assert_eq!(notifications[0].notification_type, "coach_message");
        assert_eq!(notifications[0].title, "Message de ton agent");
        assert!(notifications[0].body.contains("Running Coach"));
        assert_eq!(data_str(&notifications[0], "screen"), Some("coach"));
        assert_eq!(data_str(&notifications[0], "id"), Some("conv-001"));
    }

    /// The recipient's tenant, and a notification service over the test database.
    async fn agent_admin_setup(email: &str) -> (Arc<NotificationService>, Uuid, TenantId) {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, email).await.unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());
        (
            Arc::new(notification_service(&resources)),
            user.id,
            tenant_id,
        )
    }

    /// An administrator editing a system agent tells its athletes that, in
    /// those words: no plan changed, so none is claimed.
    #[tokio::test]
    async fn test_trigger_agent_updated() {
        let (service, user_id, tenant_id) = agent_admin_setup("agent_updated@example.com").await;

        notification_triggers::trigger_agent_updated(
            &service,
            user_id,
            tenant_id,
            "Endurance Agent",
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user_id, tenant_id, 10, 0, Some("coach"), false)
            .await
            .unwrap();

        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].notification_type, "agent_updated");
        assert_eq!(notifications[0].title, "Agent mis à jour");
        assert_eq!(
            notifications[0].body,
            "Un administrateur a mis à jour Endurance Agent."
        );
        // No screen shows an agent's definition, so it opens nothing.
        assert!(!data_has(&notifications[0], "screen"));
    }

    /// An administrator assigning a system agent tells the athlete it was
    /// added to their agents.
    #[tokio::test]
    async fn test_trigger_agent_assigned() {
        let (service, user_id, tenant_id) = agent_admin_setup("agent_assigned@example.com").await;

        notification_triggers::trigger_agent_assigned(
            &service,
            user_id,
            tenant_id,
            "Recovery Agent",
        )
        .await;

        sleep(Duration::from_millis(200)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user_id, tenant_id, 10, 0, Some("coach"), false)
            .await
            .unwrap();

        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].notification_type, "agent_assigned");
        assert_eq!(notifications[0].title, "Nouvel agent");
        assert_eq!(
            notifications[0].body,
            "Un administrateur a ajouté Recovery Agent à tes agents."
        );
        // No thread with the agent exists yet, so it opens nothing.
        assert!(!data_has(&notifications[0], "screen"));
    }

    /// A human coach publishing or pushing an athlete's plan is one person's
    /// act addressed to another: both notices land in category `coach` even
    /// once the athlete's daily cap for it is spent, the published one
    /// opening Home and the pushed one the calendar's connection.
    #[tokio::test]
    async fn test_coach_plan_notices_pass_an_exhausted_daily_cap() {
        let (service, user_id, tenant_id) = agent_admin_setup("coach_plan_cap@example.com").await;
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id,
                tenant_id,
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: Some(1),
            })
            .await
            .unwrap();
        service
            .create_notification(&CreateNotificationParams {
                user_id,
                tenant_id,
                category: NotificationCategory::Coach,
                notification_type: "coach_existing".to_owned(),
                title: "Existing".to_owned(),
                body: "Existing notification".to_owned(),
                data: None,
                image_url: None,
                actions: None,
                transport_policy: PushTransportPolicy::AnyTransport,
            })
            .await
            .unwrap();

        notification_triggers::trigger_coach_plan_published(
            &service,
            user_id,
            tenant_id,
            "Casey Coach",
            Some("Big Red"),
            TransportPolicy::AnyTransport,
        )
        .await;
        notification_triggers::trigger_coach_plan_pushed(
            &service,
            user_id,
            tenant_id,
            "Casey Coach",
            notification_triggers::LinkPlatform {
                provider: "intervals_icu",
                name: "Intervals.icu",
            },
        )
        .await;
        sleep(Duration::from_millis(300)).await;

        let (notifications, _total, _unread) = service
            .list_notifications(user_id, tenant_id, 10, 0, Some("coach"), false)
            .await
            .unwrap();
        let of = |wire: &str| {
            notifications
                .iter()
                .find(|n| n.notification_type == wire)
                .unwrap_or_else(|| panic!("{wire} passed the spent cap: {notifications:?}"))
        };
        let published = of("coach_plan_published");
        assert_eq!(data_str(published, "screen"), Some("activities"));
        let pushed = of("coach_plan_pushed");
        assert_eq!(data_str(pushed, "screen"), Some("connections"));
        assert_eq!(data_str(pushed, "provider"), Some("intervals_icu"));
        assert_eq!(notifications.len(), 3, "{notifications:?}");
    }

    // ════════════════════════════════════════════════════════════════
    // Frequency cap bypass tests (Phase 3)
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_bypass_frequency_cap_delivers_when_cap_exceeded() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "bypass_cap@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Set max_per_day = 1 for agent category
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: Some(1),
            })
            .await
            .unwrap();

        // Create 1 notification to exhaust the cap
        service
            .create_notification(&CreateNotificationParams {
                user_id: user.id,
                tenant_id,
                category: NotificationCategory::Coach,
                notification_type: "coach_existing".to_owned(),
                title: "Existing".to_owned(),
                body: "Existing notification".to_owned(),
                data: None,
                image_url: None,
                actions: None,
                transport_policy: PushTransportPolicy::AnyTransport,
            })
            .await
            .unwrap();

        // Regular request (no bypass) should be suppressed
        let regular_request = DispatchRequest {
            user_id: user.id,
            tenant_id,
            category: NotificationCategory::Coach,
            notification_type: "test_regular".to_owned(),
            title: "Regular".to_owned(),
            body: "Regular notification".to_owned(),
            data: None,
            image_url: None,
            actions: None,
            bypass_frequency_cap: false,
            transport_policy: PushTransportPolicy::AnyTransport,
        };
        let regular_outcome = service
            .dispatch_with_tier(&regular_request, PushTier::P1)
            .await
            .unwrap();
        assert!(
            matches!(
                regular_outcome,
                DispatchOutcome::Suppressed(SuppressionReason::FrequencyCapExceeded)
            ),
            "Regular request should be suppressed by frequency cap"
        );

        // Bypass request should deliver despite exceeded cap
        let bypass_request = DispatchRequest {
            user_id: user.id,
            tenant_id,
            category: NotificationCategory::Coach,
            notification_type: "test_bypass".to_owned(),
            title: "Bypass".to_owned(),
            body: "Bypass notification".to_owned(),
            data: None,
            image_url: None,
            actions: None,
            bypass_frequency_cap: true,
            transport_policy: PushTransportPolicy::AnyTransport,
        };
        let bypass_outcome = service
            .dispatch_with_tier(&bypass_request, PushTier::P1)
            .await
            .unwrap();
        assert!(
            !matches!(
                bypass_outcome,
                DispatchOutcome::Suppressed(SuppressionReason::FrequencyCapExceeded)
            ),
            "Bypass request should NOT be suppressed by frequency cap"
        );
    }

    #[tokio::test]
    async fn test_bypass_frequency_cap_still_respects_quiet_hours() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "bypass_quiet@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // A window anchored on the current time, so the run cannot land in the
        // gap every fixed window leaves — see quiet_window_around_now.
        let (quiet_start, quiet_end, quiet_tz) = quiet_window_around_now();
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: Some(quiet_start),
                quiet_hours_end: Some(quiet_end),
                timezone: Some(quiet_tz),
                max_per_day: None,
            })
            .await
            .unwrap();

        // Even with bypass_frequency_cap, quiet hours should still suppress
        let request = DispatchRequest {
            user_id: user.id,
            tenant_id,
            category: NotificationCategory::Coach,
            notification_type: "test_bypass_quiet".to_owned(),
            title: "Bypass Quiet".to_owned(),
            body: "Should be suppressed by quiet hours".to_owned(),
            data: None,
            image_url: None,
            actions: None,
            bypass_frequency_cap: true,
            transport_policy: PushTransportPolicy::AnyTransport,
        };
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                DispatchOutcome::Suppressed(SuppressionReason::QuietHours)
            ),
            "Bypass should still respect quiet hours"
        );
    }

    #[tokio::test]
    async fn test_bypass_frequency_cap_still_respects_category_disabled() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "bypass_disabled@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = notification_service(&resources);

        // Disable the agent category
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "coach".to_owned(),
                enabled: false,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: None,
            })
            .await
            .unwrap();

        // Even with bypass_frequency_cap, category disabled should still suppress
        let request = DispatchRequest {
            user_id: user.id,
            tenant_id,
            category: NotificationCategory::Coach,
            notification_type: "test_bypass_disabled".to_owned(),
            title: "Bypass Disabled".to_owned(),
            body: "Should be suppressed by disabled category".to_owned(),
            data: None,
            image_url: None,
            actions: None,
            bypass_frequency_cap: true,
            transport_policy: PushTransportPolicy::AnyTransport,
        };
        let outcome = service
            .dispatch_with_tier(&request, PushTier::P1)
            .await
            .unwrap();
        assert!(
            matches!(
                outcome,
                DispatchOutcome::Suppressed(SuppressionReason::CategoryDisabled)
            ),
            "Bypass should still respect category disabled"
        );
    }

    #[tokio::test]
    async fn test_agent_trigger_uses_bypass_flag() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, _token) = create_test_tenant(&resources, "coach_bypass@example.com")
            .await
            .unwrap();
        let tenants = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap();
        let tenant_id = TenantId(tenants[0].id.as_uuid());

        let service = Arc::new(notification_service(&resources));

        // Set max_per_day = 1 for agent
        service
            .upsert_notification_preference(&UpsertNotificationPreferenceParams {
                user_id: user.id,
                tenant_id,
                category: "coach".to_owned(),
                enabled: true,
                sub_preferences: None,
                quiet_hours_start: None,
                quiet_hours_end: None,
                timezone: None,
                max_per_day: Some(1),
            })
            .await
            .unwrap();

        // Create 1 notification to exhaust the cap
        service
            .create_notification(&CreateNotificationParams {
                user_id: user.id,
                tenant_id,
                category: NotificationCategory::Coach,
                notification_type: "coach_fill".to_owned(),
                title: "Fill".to_owned(),
                body: "Fill cap".to_owned(),
                data: None,
                image_url: None,
                actions: None,
                transport_policy: PushTransportPolicy::AnyTransport,
            })
            .await
            .unwrap();

        // Agent triggers use bypass_frequency_cap: true, so should deliver despite cap
        notification_triggers::trigger_routine_post(
            &service,
            user.id,
            tenant_id,
            "conv-bypass",
            "Test Coach",
            None,
        )
        .await;

        // The trigger delivers on a detached task whose latency depends on the
        // database backend, so the test polls for its row for up to 5 s.
        let mut attempts = 0;
        let (notifications, total, _unread) = loop {
            let listed = service
                .list_notifications(user.id, tenant_id, 10, 0, Some("coach"), false)
                .await
                .unwrap();
            attempts += 1;
            if listed.1 >= 2 || attempts == 50 {
                break listed;
            }
            sleep(Duration::from_millis(100)).await;
        };

        // Should have 2 notifications total (fill + agent trigger)

        assert_eq!(
            total, 2,
            "Coach trigger should bypass frequency cap and deliver"
        );
        let coach_msg = notifications
            .iter()
            .find(|n| n.notification_type == "coach_message");
        assert!(
            coach_msg.is_some(),
            "Coach message notification should exist despite cap"
        );
    }

    // ════════════════════════════════════════════════════════════════
    // The retired Social category
    // ════════════════════════════════════════════════════════════════

    /// The name 20260826000007 gives the category CHECK, so a violation
    /// reports it.
    const CATEGORY_CHECK_CONSTRAINT: &str = "notification_preferences_category_check";

    async fn insert_preference(
        pool: &sqlx::SqlitePool,
        user_id: Uuid,
        tenant_id: Uuid,
        category: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO notification_preferences (id, user_id, tenant_id, category, enabled)
             VALUES (?, ?, ?, ?, 0)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user_id.to_string())
        .bind(tenant_id.to_string())
        .bind(category)
        .execute(pool)
        .await
        .map(|_| ())
    }

    /// The constraint refuses the retired strings by name and admits every
    /// category the enum has, and the dispatcher reads each stored category
    /// back as the enum it came from. The embedded live schema is asserted
    /// here; `notification_migration_cutover_sqlite_test.rs` runs the same
    /// contract against the schema the shipped cutover migrations rebuild.
    async fn assert_category_check_matches_the_enum(pool: &sqlx::SqlitePool) {
        let user_id = Uuid::new_v4();
        let tenant_id = Uuid::new_v4();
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

        let service = NotificationService::from_sqlite(pool.clone());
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

    /// [`assert_category_check_matches_the_enum`] for a `PostgreSQL` database
    /// carrying the migrated schema: `migrations_pg/20260826000007` rebuilds
    /// the constraint under the same name, so the same violation is expected.
    #[cfg(feature = "postgresql")]
    async fn assert_postgres_category_check_matches_the_enum(pool: &sqlx::PgPool) {
        async fn insert(
            pool: &sqlx::PgPool,
            user_id: Uuid,
            tenant_id: Uuid,
            category: &str,
        ) -> Result<(), sqlx::Error> {
            sqlx::query(
                "INSERT INTO notification_preferences (id, user_id, tenant_id, category, enabled)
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

        let user_id = Uuid::new_v4();
        let tenant_id = Uuid::new_v4();
        for retired in ["social", "group"] {
            let err = insert(pool, user_id, tenant_id, retired)
                .await
                .expect_err("a retired category must violate the CHECK");
            assert!(
                err.to_string().contains(CATEGORY_CHECK_CONSTRAINT),
                "expected {CATEGORY_CHECK_CONSTRAINT} violation for {retired}, got: {err}"
            );
        }
        for category in NotificationCategory::all() {
            insert(pool, user_id, tenant_id, category.as_str())
                .await
                .unwrap();
        }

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

    /// The wire spelling of every category dravr-commere's enum parses, in its
    /// own order, all six offered by the clients (`NOTIFICATION_CATEGORIES` in
    /// `@pierre/shared-constants`, asserted by `categories.test.ts` on web and on
    /// mobile). `ai` and `reminders` left commere in 0.8.0 (carnet#1436), after
    /// migration 20261106140000 deleted every row that named them;
    /// `product_updates`, What's New's notice, arrived in 0.14.1 (carnet#2016).
    const CATEGORY_WIRE_STRINGS: [&str; 6] = [
        "training",
        "recovery",
        "coach",
        "achievement",
        "system",
        "product_updates",
    ];

    // Every category serializes to its snake_case wire string and comes back
    // from it — through serde and through `from_str_opt` alike — while the
    // strings migrations retired ('social', 'ai', 'reminders') and the one
    // nothing ever produced ('group') are refused on both paths, so no stored
    // row can resurrect them.
    #[test]
    fn test_category_wire_representation_round_trips() {
        let wire: Vec<&str> = NotificationCategory::all()
            .iter()
            .map(NotificationCategory::as_str)
            .collect();
        assert_eq!(wire, CATEGORY_WIRE_STRINGS);

        for category in NotificationCategory::all() {
            let json = serde_json::to_string(category).unwrap();
            assert_eq!(json, format!("\"{}\"", category.as_str()));
            let parsed: NotificationCategory = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, *category);
            assert_eq!(
                NotificationCategory::from_str_opt(category.as_str()),
                Some(*category)
            );
            assert_eq!(category.to_string(), category.as_str());
        }

        for retired in ["social", "ai", "reminders", "group"] {
            assert_eq!(NotificationCategory::from_str_opt(retired), None);
            assert!(
                serde_json::from_str::<NotificationCategory>(&format!("\"{retired}\"")).is_err()
            );
        }
    }

    // The embedded migration set — the one every boot applies — ends with the
    // rebuilt constraint, so a fresh database refuses the retired strings and
    // stores the enum. This is the guard against a migration file that exists
    // on disk but never made it into the set the binary carries.
    #[tokio::test]
    async fn test_live_schema_carries_the_rebuilt_category_check() {
        let resources = create_test_server_resources().await.unwrap();
        match resources.agent.database.backend() {
            DatabaseBackend::SQLite(db) => assert_category_check_matches_the_enum(db.pool()).await,
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                assert_postgres_category_check_matches_the_enum(db.pool()).await;
            }
        }
    }
}
