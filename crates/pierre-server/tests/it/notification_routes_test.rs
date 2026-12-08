// ABOUTME: Integration tests for notification route handlers
// ABOUTME: Tests preferences, the notification feed, multi-tenant isolation, and the iOS app's APNs device routes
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
mod notification_routes_tests {
    use crate::common::{create_test_server_resources, create_test_tenant};
    use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
    use crate::helpers::first_party_sign_in::{FirstPartyClient, SignIn};
    use axum::http::StatusCode;
    use dravr_tronc::notifications::apns::ApnsEnvironment;
    use pierre_auth::oauth2_server::first_party::MOBILE_BUNDLE_ID;
    use pierre_database::backends::factory::{Database, DatabaseBackend};
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_notifications::models::TransportPolicy as PushTransportPolicy;
    use pierre_notifications::models::{CreateNotificationParams, NotificationCategory};
    use pierre_notifications::NotificationService;
    use pierre_notifications::TenantId as CommereTenantId;
    use pierre_routes_groups::NotificationRoutes;
    use serde_json::json;
    use std::sync::Arc;

    // ════════════════════════════════════════════════════════════════
    // Setup helpers
    // ════════════════════════════════════════════════════════════════

    async fn setup_notification_router() -> (axum::Router, String, uuid::Uuid) {
        let resources = create_test_server_resources().await.unwrap();
        let (user, token) = create_test_tenant(&resources, "notif_test@example.com")
            .await
            .unwrap();
        let router = NotificationRoutes::routes(Arc::clone(&resources));
        (router, format!("Bearer {token}"), user.id)
    }

    async fn setup_two_tenant_router() -> (axum::Router, String, String) {
        let resources = create_test_server_resources().await.unwrap();

        let (_user_a, token_a) = create_test_tenant(&resources, "notif_a@example.com")
            .await
            .unwrap();
        let (_user_b, token_b) = create_test_tenant(&resources, "notif_b@example.com")
            .await
            .unwrap();

        let router = NotificationRoutes::routes(Arc::clone(&resources));
        (
            router,
            format!("Bearer {token_a}"),
            format!("Bearer {token_b}"),
        )
    }

    // ════════════════════════════════════════════════════════════════
    // Device routes (none served) and the service helper
    // ════════════════════════════════════════════════════════════════

    /// The notification service on whichever backend the test database is —
    /// the same mapping the server performs at boot.
    fn notification_service(db: &Database) -> NotificationService {
        match db.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                NotificationService::from_sqlite(sqlite.pool().clone())
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => {
                NotificationService::from_postgres(pg.pool().clone())
            }
        }
    }

    /// The Expo-era device routes stay gone: the app registers its APNs
    /// device by installation, never by an Expo token.
    #[tokio::test]
    async fn test_expo_device_routes_stay_gone() {
        let (router, token, _user_id) = setup_notification_router().await;

        let register = AxumTestRequest::post("/api/notifications/device")
            .header("authorization", &token)
            .json(&json!({ "expo_push_token": "ExponentPushToken[test123]", "platform": "ios" }))
            .send(router.clone())
            .await;
        let list = AxumTestRequest::get("/api/notifications/device")
            .header("authorization", &token)
            .send(router.clone())
            .await;
        let revoke = AxumTestRequest::delete(&format!(
            "/api/notifications/device/{}",
            uuid::Uuid::new_v4()
        ))
        .header("authorization", &token)
        .send(router)
        .await;

        // `/api/notifications/device` reads as the feed's `{id}` route,
        // which deletes only; `/api/notifications/device/{id}` matches nothing.
        for (what, response, status) in [
            ("register", register, StatusCode::METHOD_NOT_ALLOWED),
            ("list", list, StatusCode::METHOD_NOT_ALLOWED),
            ("revoke", revoke, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(response.status_code(), status, "{what}");
        }
    }

    /// The installation id the tests register: an `identifierForVendor`.
    const INSTALLATION: &str = "6F9619FF-8B86-D011-B42D-00C04FC964FF";

    /// A 64-hex-digit APNs token, uppercase as a client may send it.
    fn apns_token() -> String {
        "A1".repeat(32)
    }

    /// The registration body the app sends.
    fn device_body() -> serde_json::Value {
        json!({
            "token": apns_token(),
            "environment": "sandbox",
            "bundle_id": MOBILE_BUNDLE_ID,
            "alerts_allowed": true,
        })
    }

    /// A user who signed in on the iOS app, with a refresh token when
    /// `offline`: the resources, the bearer, the user and the session claims'
    /// refresh family.
    async fn signed_in_on_the_app(
        offline: bool,
    ) -> (Arc<ServerContext>, String, uuid::Uuid, Option<String>) {
        let resources = create_test_server_resources().await.unwrap();
        let email = format!("phone-{}@example.com", uuid::Uuid::new_v4());
        let (user, _web_token) = create_test_tenant(&resources, &email).await.unwrap();
        let sign_in = SignIn::new(&email, "password123").client(FirstPartyClient::Mobile);
        let sign_in = if offline {
            sign_in.offline_access()
        } else {
            sign_in
        };
        let body = sign_in.run(&resources).await.signed_in();
        let access = body["access_token"]
            .as_str()
            .expect("the sign-in answers a session")
            .to_owned();
        let claims = resources
            .auth
            .auth_manager
            .validate_token(&access, &resources.auth.jwks_manager)
            .expect("the session validates");
        (
            resources,
            format!("Bearer {access}"),
            user.id,
            claims.session_family,
        )
    }

    async fn put_device(
        resources: &Arc<ServerContext>,
        bearer: &str,
        body: &serde_json::Value,
    ) -> AxumTestResponse {
        AxumTestRequest::put(&format!("/api/notifications/devices/{INSTALLATION}"))
            .header("authorization", bearer)
            .json(body)
            .send(NotificationRoutes::routes(Arc::clone(resources)))
            .await
    }

    async fn delete_device(resources: &Arc<ServerContext>, bearer: &str) -> AxumTestResponse {
        AxumTestRequest::delete(&format!("/api/notifications/devices/{INSTALLATION}"))
            .header("authorization", bearer)
            .send(NotificationRoutes::routes(Arc::clone(resources)))
            .await
    }

    fn reason_of(response: &AxumTestResponse) -> String {
        let body: serde_json::Value =
            serde_json::from_str(&response.body_text()).expect("the refusal is JSON");
        body["details"]["reason"]
            .as_str()
            .unwrap_or_else(|| panic!("the refusal names a reason: {body}"))
            .to_owned()
    }

    /// Only Dravr's iOS app holds an APNs device: a web session is refused
    /// both routes, and nothing is stored.
    #[tokio::test]
    async fn test_only_the_ios_app_registers_a_device() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, token) = create_test_tenant(&resources, "web-device@example.com")
            .await
            .unwrap();
        let bearer = format!("Bearer {token}");

        let put = put_device(&resources, &bearer, &device_body()).await;
        assert_eq!(
            put.status_code(),
            StatusCode::FORBIDDEN,
            "{}",
            put.body_text()
        );
        assert_eq!(
            reason_of(&put),
            "not_the_app",
            "bug: the refusal does not tell the client it is not the app"
        );
        let delete = delete_device(&resources, &bearer).await;
        assert_eq!(
            delete.status_code(),
            StatusCode::FORBIDDEN,
            "bug: a web session deleted an app device"
        );
        assert_eq!(
            reason_of(&delete),
            "not_the_app",
            "bug: the refusal does not tell the client it is not the app"
        );

        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()[0]
            .id;
        let devices = notification_service(&resources.agent.database)
            .active_apns_devices(user.id, CommereTenantId(tenant.as_uuid()))
            .await
            .unwrap();
        assert!(devices.is_empty(), "bug: a web session stored a device");
    }

    /// The app's device is stored under the sign-in its session names (its
    /// refresh family), the token lowercase; a phone that stops allowing
    /// alerts keeps its row and is no longer listed for a push; signing out
    /// deletes it, twice the same.
    #[tokio::test]
    async fn test_the_app_registers_its_device_under_its_sign_in() {
        let (resources, bearer, user_id, family) = signed_in_on_the_app(true).await;
        let family = family.expect("an offline sign-in names its refresh family");
        let tenant = resources
            .common
            .repos
            .tenants
            .list_for_user(user_id)
            .await
            .unwrap()[0]
            .id;
        let tenant = CommereTenantId(tenant.as_uuid());
        let service = notification_service(&resources.agent.database);

        let put = put_device(&resources, &bearer, &device_body()).await;
        assert_eq!(
            put.status_code(),
            StatusCode::NO_CONTENT,
            "{}",
            put.body_text()
        );
        let devices = service.active_apns_devices(user_id, tenant).await.unwrap();
        assert_eq!(devices.len(), 1, "bug: the registration stored no device");
        assert_eq!(
            devices[0].installation_id, INSTALLATION,
            "bug: the device is not keyed by its installation"
        );
        assert_eq!(
            devices[0].token,
            apns_token().to_ascii_lowercase(),
            "bug: the token is not stored in lowercase hex"
        );
        assert_eq!(
            devices[0].environment,
            ApnsEnvironment::Sandbox,
            "bug: the device lost the environment its token was issued in"
        );
        assert_eq!(
            devices[0].grant_id, family,
            "bug: the device is not bound to the sign-in that registered it"
        );

        let mut refusing = device_body();
        refusing["alerts_allowed"] = json!(false);
        let put = put_device(&resources, &bearer, &refusing).await;
        assert_eq!(
            put.status_code(),
            StatusCode::NO_CONTENT,
            "bug: a phone that stops allowing alerts was refused: {}",
            put.body_text()
        );
        assert!(
            service
                .active_apns_devices(user_id, tenant)
                .await
                .unwrap()
                .is_empty(),
            "bug: a phone that refuses alerts is still listed for a push"
        );

        let put = put_device(&resources, &bearer, &device_body()).await;
        assert_eq!(
            put.status_code(),
            StatusCode::NO_CONTENT,
            "bug: a phone allowing alerts again was refused: {}",
            put.body_text()
        );
        for attempt in ["first", "second"] {
            let delete = delete_device(&resources, &bearer).await;
            assert_eq!(delete.status_code(), StatusCode::NO_CONTENT, "{attempt}");
        }
        assert!(
            service
                .active_apns_devices(user_id, tenant)
                .await
                .unwrap()
                .is_empty(),
            "bug: a signed-out device is still listed for a push"
        );
    }

    /// A device the server could never push is refused 422, naming the
    /// field: a token that is not hex, an unknown environment, another app.
    #[tokio::test]
    async fn test_a_device_the_server_cannot_push_is_refused() {
        let (resources, bearer, _user_id, _family) = signed_in_on_the_app(true).await;
        for (field, value) in [
            ("token", json!("not-hex")),
            ("environment", json!("development")),
            ("bundle_id", json!("com.example.other")),
        ] {
            let mut body = device_body();
            body[field] = value;
            let put = put_device(&resources, &bearer, &body).await;
            assert_eq!(
                put.status_code(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{field}: {}",
                put.body_text()
            );
            assert_eq!(reason_of(&put), "invalid_device", "{field}");
            assert!(
                put.body_text().contains(field),
                "{field}: {}",
                put.body_text()
            );
        }
    }

    /// A session that names no refresh family (one minted before sessions
    /// named theirs, or one with no refresh token) cannot bind a device:
    /// the app is told to refresh and register again.
    #[tokio::test]
    async fn test_a_session_with_no_sign_in_family_is_told_to_refresh() {
        let (resources, bearer, _user_id, family) = signed_in_on_the_app(false).await;
        assert_eq!(
            family, None,
            "a sign-in without a refresh token names no family"
        );
        let put = put_device(&resources, &bearer, &device_body()).await;
        assert_eq!(
            put.status_code(),
            StatusCode::CONFLICT,
            "{}",
            put.body_text()
        );
        assert_eq!(
            reason_of(&put),
            "refresh_session",
            "bug: a session with no sign-in family is not told to refresh"
        );
    }

    // ════════════════════════════════════════════════════════════════
    // Preferences tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_get_preferences_empty() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications/preferences")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        let found = body["preferences"].as_array().unwrap();
        assert!(found.is_empty(), "expected empty, got {found:?}");
    }

    #[tokio::test]
    async fn test_update_and_get_preferences() {
        let (router, token, _user_id) = setup_notification_router().await;

        // Update training preference
        let response = AxumTestRequest::put("/api/notifications/preferences")
            .header("authorization", &token)
            .json(&json!({
                "category": "training",
                "enabled": true,
                "quiet_hours_start": "22:00",
                "quiet_hours_end": "07:00",
                "timezone": "America/New_York",
                "max_per_day": 10
            }))
            .send(router.clone())
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        assert_eq!(body["category"], "training");
        assert_eq!(body["enabled"], true);
        assert_eq!(body["quiet_hours_start"], "22:00");
        assert_eq!(body["max_per_day"], 10);

        // Get all preferences
        let list_response = AxumTestRequest::get("/api/notifications/preferences")
            .header("authorization", &token)
            .send(router)
            .await;

        let list_body: serde_json::Value = list_response.json();
        assert_eq!(list_body["preferences"].as_array().unwrap().len(), 1);
    }

    // `social` left the category set with dravr-commere 0.2.0. The request
    // type carries the enum, so the string is refused at the door and no row
    // reaches the table, whose CHECK constraint would still admit it.
    #[tokio::test]
    async fn test_update_preferences_refuses_the_retired_social_category() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::put("/api/notifications/preferences")
            .header("authorization", &token)
            .json(&json!({ "category": "social", "enabled": false }))
            .send(router.clone())
            .await;
        assert!(
            response.status_code().is_client_error(),
            "expected a 4xx for the retired category, got {}",
            response.status_code()
        );

        let list_response = AxumTestRequest::get("/api/notifications/preferences")
            .header("authorization", &token)
            .send(router)
            .await;
        assert_eq!(list_response.status_code(), StatusCode::OK);
        let list_body: serde_json::Value = list_response.json();
        let found = list_body["preferences"].as_array().unwrap();
        assert!(found.is_empty(), "expected empty, got {found:?}");
    }

    // ════════════════════════════════════════════════════════════════
    // Notification feed tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_list_notifications_empty() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        let found = body["data"].as_array().unwrap();
        assert!(found.is_empty(), "expected empty, got {found:?}");
        assert_eq!(body["total"], 0);
        assert_eq!(body["unread_count"], 0);
    }

    #[tokio::test]
    async fn test_unread_count() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications/unread-count")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        assert_eq!(body["unread_count"], 0);
    }

    #[tokio::test]
    async fn test_mark_all_read() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::post("/api/notifications/read-all")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        assert_eq!(body["updated_count"], 0);
    }

    // ════════════════════════════════════════════════════════════════
    // Authentication tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_unauthenticated_request() {
        let (router, _token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications")
            .send(router)
            .await;

        // Should get 401 or 403 without auth
        assert!(
            response.status_code() == StatusCode::UNAUTHORIZED
                || response.status_code() == StatusCode::FORBIDDEN
        );
    }

    // ════════════════════════════════════════════════════════════════
    // Multi-tenant isolation tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_tenant_isolation_notifications() {
        let (router, token_a, token_b) = setup_two_tenant_router().await;

        // Both users check notification feed - should be empty and isolated
        let response_a = AxumTestRequest::get("/api/notifications")
            .header("authorization", &token_a)
            .send(router.clone())
            .await;

        let response_b = AxumTestRequest::get("/api/notifications")
            .header("authorization", &token_b)
            .send(router)
            .await;

        assert_eq!(response_a.status_code(), StatusCode::OK);
        assert_eq!(response_b.status_code(), StatusCode::OK);

        let body_a: serde_json::Value = response_a.json();
        let body_b: serde_json::Value = response_b.json();

        assert_eq!(body_a["total"], 0);
        assert_eq!(body_b["total"], 0);
    }

    // ════════════════════════════════════════════════════════════════
    // Notification CRUD via feed tests
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_notification_category_filter_invalid() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications?category=invalid_category")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_notification_category_filter_valid() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications?category=training")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        assert_eq!(body["total"], 0);
    }

    #[tokio::test]
    async fn test_notification_pagination() {
        let (router, token, _user_id) = setup_notification_router().await;

        let response = AxumTestRequest::get("/api/notifications?limit=5&offset=0")
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_delete_nonexistent_notification() {
        let (router, token, _user_id) = setup_notification_router().await;

        let fake_id = uuid::Uuid::new_v4();
        let response = AxumTestRequest::delete(&format!("/api/notifications/{fake_id}"))
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_mark_nonexistent_notification_read() {
        let (router, token, _user_id) = setup_notification_router().await;

        let fake_id = uuid::Uuid::new_v4();
        let response = AxumTestRequest::post(&format!("/api/notifications/{fake_id}/read"))
            .header("authorization", &token)
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::NOT_FOUND);
    }

    // ════════════════════════════════════════════════════════════════
    // Unread count (the app icon badge reads it)
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn test_unread_count_counts_each_unread_notification() {
        let resources = create_test_server_resources().await.unwrap();
        let (user, token) = create_test_tenant(&resources, "unread_count@example.com")
            .await
            .unwrap();

        let tenant_id = resources
            .common
            .repos
            .tenants
            .list_for_user(user.id)
            .await
            .unwrap()[0]
            .id;

        let service = notification_service(&resources.agent.database);

        // Create 2 unread notifications
        for i in 0..2 {
            service
                .create_notification(&CreateNotificationParams {
                    user_id: user.id,
                    tenant_id: CommereTenantId(tenant_id.as_uuid()),
                    category: NotificationCategory::Training,
                    notification_type: format!("unread_test_{i}"),
                    title: format!("Unread test {i}"),
                    body: format!("Body {i}"),
                    data: None,
                    image_url: None,
                    actions: None,
                    transport_policy: PushTransportPolicy::AnyTransport,
                })
                .await
                .unwrap();
        }

        let router = NotificationRoutes::routes(Arc::clone(&resources));

        let response = AxumTestRequest::get("/api/notifications/unread-count")
            .header("authorization", &format!("Bearer {token}"))
            .send(router)
            .await;

        assert_eq!(response.status_code(), StatusCode::OK);
        let body: serde_json::Value = response.json();
        assert_eq!(body["unread_count"], 2, "both notifications are unread");
    }
}
