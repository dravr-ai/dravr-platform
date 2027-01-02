// ABOUTME: Unit tests for database a2a functionality
// ABOUTME: Validates database a2a behavior, edge cases, and error handling
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use secrecy::ExposeSecret;
use std::time::Duration;

use dravr_tronc::dates::Timestamp;
use dravr_tronc::dates::{CivilDate, CivilTime, Elapsed};
use futures_util::future::join_all;
use pierre_auth::rate_limiting::a2a_client_window_start;
use pierre_core::models::a2a::{
    A2APushNotificationConfig, A2AUsage, TaskIssuer, MAX_PUSH_CONFIGS_PER_TASK,
};
use pierre_core::models::{CoachingPersona, WindowUsage};
use pierre_core::models::{User, UserStatus, UserTier};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::TaskListing;
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::a2a::{client::A2ASession, models::a2a::A2AClient, protocol::TaskStatus};
use pierre_test_support::db::create_test_db;
use tokio::time::sleep;
use uuid::Uuid;

async fn create_test_client(repos: &RepositoryRegistry) -> (A2AClient, Uuid) {
    let (client, user_id) = create_test_client_with_window(repos, 3600).await;
    (client, user_id)
}

/// A user, an API key and an A2A client owned by that user, with the
/// client's rate-limit window set to `rate_limit_window_seconds`. Returns the
/// client as it was handed to the repository, the owner, and the API key id
/// the client was registered against.
async fn create_test_client_with_window(
    repos: &RepositoryRegistry,
    rate_limit_window_seconds: u32,
) -> (A2AClient, Uuid) {
    let unique_id = Uuid::new_v4();

    // First create a test user
    let test_user_id = Uuid::new_v4();
    let user = User {
        id: test_user_id,
        email: format!("test_{unique_id}@example.com"),
        display_name: Some(format!("Test User {unique_id}")),
        password_hash: format!("test_hash_{unique_id}"),
        tier: UserTier::Professional,
        is_active: true,
        user_status: UserStatus::Active,
        role: UserRole::User,
        approved_by: None,
        approved_at: Some(Timestamp::now()),
        created_at: Timestamp::now(),
        last_active: Timestamp::now(),
        firebase_uid: None,
        auth_provider: String::new(),
        analytics_consent: false,
        analytics_consent_at: None,
        locale: "fr".to_owned(),
        coaching_persona: CoachingPersona::Casual,
        manages_roster: false,
        timezone: None,
        theme: None,
    };
    repos
        .users
        .create(&user)
        .await
        .expect("Failed to create test user");

    let client = A2AClient {
        id: format!("test_client_{unique_id}"),
        name: format!("Test Client {unique_id}"),
        description: format!("Test A2A client {unique_id}"),
        user_id: test_user_id,
        capabilities: vec!["fitness-data-analysis".into()],
        redirect_uris: vec!["https://test.example.com".into()],
        // Typed with stray case and whitespace: the repository stores the
        // normalized form, which every read must hand back.
        contact_email: Some("  Ops.Team@Example.COM ".into()),
        rate_limit_requests: 1000,
        rate_limit_window_seconds,
        is_active: true,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };

    repos
        .a2a
        .create_client(&client)
        .await
        .expect("Failed to create A2A client");
    (client, test_user_id)
}

/// The client the repository hands back is the one it was given: the public
/// key the API serves, the rate limit and window the rate-limit route
/// reports, the capability and redirect lists, the contact email in its
/// normalized form; it is reachable through the
/// API key it was registered against, which is how API-key auth resolves a
/// caller; and the nil uuid lists every client, which is the admin listing.
#[tokio::test]
async fn test_a2a_client_round_trips_through_every_read() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, user_id) = create_test_client_with_window(repos, 3600).await;

    let by_id = repos
        .a2a
        .get_client(&client.id)
        .await
        .expect("get_client must not error")
        .expect("client must exist by id");
    let listed = repos
        .a2a
        .list_clients(&user_id)
        .await
        .expect("list_clients must not error");
    let listed_for_owner = listed
        .iter()
        .find(|c| c.id == client.id)
        .expect("client must be listed for its owner");
    let listed_for_all = repos
        .a2a
        .list_clients(&Uuid::nil())
        .await
        .expect("list_clients(nil) must not error");
    let listed_for_admin = listed_for_all
        .iter()
        .find(|c| c.id == client.id)
        .expect("the nil uuid lists every client");

    for (read, got) in [
        ("get_client", &by_id),
        ("list_clients(owner)", listed_for_owner),
        ("list_clients(nil)", listed_for_admin),
    ] {
        assert_eq!(got.id, client.id, "{read}: id");
        assert_eq!(got.user_id, user_id, "{read}: user_id");
        assert_eq!(
            got.rate_limit_requests, client.rate_limit_requests,
            "{read}: rate_limit_requests"
        );
        assert_eq!(
            got.rate_limit_window_seconds, client.rate_limit_window_seconds,
            "{read}: rate_limit_window_seconds"
        );
        assert_eq!(
            got.capabilities, client.capabilities,
            "{read}: capabilities"
        );
        assert_eq!(
            got.redirect_uris, client.redirect_uris,
            "{read}: redirect_uris"
        );
        assert_eq!(
            got.contact_email.as_deref(),
            Some("ops.team@example.com"),
            "{read}: contact_email is stored normalized"
        );
        assert!(got.is_active, "{read}: is_active");
        assert_eq!(
            got.created_at.epoch_millis(),
            client.created_at.epoch_millis(),
            "{read}: created_at"
        );
    }
}

/// The window read is bounded by the client's own rate-limit window, not by
/// a fixed hour: a request older than a 60-second window is outside it, and
/// the oldest call inside it is the instant the window's first slot frees.
#[tokio::test]
async fn test_a2a_window_usage_honours_the_client_window() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client_with_window(repos, 60).await;
    let now = Timestamp::now();
    let inside = now - Elapsed::seconds(5);

    for at in [now - Elapsed::minutes(5), inside] {
        let usage = A2AUsage {
            id: None,
            client_id: client.id.clone(),
            session_token: None,
            timestamp: at,
            tool_name: "analyze".into(),
            request_size_bytes: None,
            response_size_bytes: None,
            response_time_ms: Some(10),
            status_code: 200,
            error_message: None,
            ip_address: None,
            user_agent: None,
            protocol_version: "1.0".into(),
            client_capabilities: vec![],
            granted_scopes: vec![],
        };
        repos
            .a2a
            .record_usage(&usage)
            .await
            .expect("record_usage must succeed");
    }

    let window_start = a2a_client_window_start(&client, now);
    let window = repos
        .a2a
        .get_client_window_usage(&client.id, window_start)
        .await
        .expect("get_client_window_usage must not error");
    assert_eq!(
        window.count, 1,
        "only the request inside the client's 60 s window counts"
    );
    let oldest = window
        .oldest
        .expect("a window with a call names its oldest");
    assert!(
        (oldest - inside).num_milliseconds().abs() < 1,
        "the oldest call inside the window is {inside}, got {oldest}"
    );

    let unused = repos
        .a2a
        .get_client_window_usage("no-such-client", window_start)
        .await
        .expect("a client with no rows reads an empty window");
    assert_eq!(
        unused,
        WindowUsage {
            count: 0,
            oldest: None
        }
    );
}

#[tokio::test]
async fn test_a2a_client_management() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, user_id) = create_test_client(repos).await;

    // Get client
    let retrieved = repos
        .a2a
        .get_client(&client.id)
        .await
        .expect("Failed to get A2A client")
        .expect("Client not found");

    assert_eq!(retrieved.id, client.id);
    assert_eq!(retrieved.name, client.name);

    // List clients - check that our client is in the list
    let clients = repos
        .a2a
        .list_clients(&user_id)
        .await
        .expect("Failed to list A2A clients");

    // Find our client in the list
    let found_client = clients.iter().find(|c| c.id == client.id);
    assert!(
        found_client.is_some(),
        "Created client should be in the list"
    );
    assert_eq!(found_client.unwrap().id, client.id);
}

#[tokio::test]
async fn test_a2a_session_management() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;

    // Create session (without user_id to avoid foreign key constraint)
    let session = A2ASession {
        id: format!("session_{}", Uuid::new_v4()),
        client_id: client.id.clone(),
        user_id: None, // No user association for this test
        granted_scopes: vec!["read".into(), "write".into()],
        expires_at: Timestamp::now() + Elapsed::hours(1),
        last_activity: Timestamp::now(),
        created_at: Timestamp::now(),
        requests_count: 0,
    };

    let session_token = repos
        .a2a
        .create_session(
            &session.client_id,
            session.user_id.as_ref(),
            &session.granted_scopes,
            1,
        )
        .await
        .expect("Failed to create A2A session");

    // Get session
    let retrieved = repos
        .a2a
        .get_session(&session_token)
        .await
        .expect("Failed to get A2A session")
        .expect("Session not found");

    assert_eq!(retrieved.id, session_token);
    assert_eq!(retrieved.client_id, session.client_id);
    assert_eq!(retrieved.granted_scopes, session.granted_scopes);

    // Update session activity
    repos
        .a2a
        .update_session_activity(&session_token)
        .await
        .expect("Failed to update session activity");

    // Test getting active sessions for client
    let active_sessions = repos
        .a2a
        .get_active_sessions(&client.id)
        .await
        .expect("Failed to get active sessions");

    assert_eq!(active_sessions.len(), 1);
    assert_eq!(active_sessions[0].id, session_token);
    assert_eq!(active_sessions[0].client_id, client.id);
}

#[tokio::test]
async fn test_a2a_task_management() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;

    let session_token = repos
        .a2a
        .create_session(&client.id, None, &["read".into()], 1)
        .await
        .expect("Failed to create A2A session");

    // Create task — new tasks start in the A2A 1.0 `submitted` state and
    // carry the server-assigned contextId.
    let input_data = serde_json::json!({"data": "test"});
    let task_id = repos
        .a2a
        .create_task(
            &client.id,
            Some(&session_token),
            "analysis",
            &input_data,
            Some("ctx-test-1"),
            None,
        )
        .await
        .expect("Failed to create A2A task");

    // Get task
    let retrieved = repos
        .a2a
        .get_task(&task_id)
        .await
        .expect("Failed to get A2A task")
        .expect("Task not found");

    assert_eq!(retrieved.id, task_id);
    assert_eq!(retrieved.status, TaskStatus::Submitted);
    assert_eq!(retrieved.context_id.as_deref(), Some("ctx-test-1"));
    assert_eq!(retrieved.input_data, input_data);

    // Persist wire history/artifacts JSON.
    let history = serde_json::json!([{
        "messageId": "m-1",
        "role": "ROLE_USER",
        "parts": [{ "text": "run analysis" }]
    }]);
    let artifacts = serde_json::json!([{
        "artifactId": "a-1",
        "parts": [{ "data": { "ok": true } }]
    }]);
    repos
        .a2a
        .update_task_wire_state(&task_id, Some(&history), Some(&artifacts))
        .await
        .expect("Failed to update task wire state");

    // Update task status with a result and a status message.
    let result = serde_json::json!({"result": "success"});
    let status_message = serde_json::json!({
        "messageId": "m-2",
        "role": "ROLE_AGENT",
        "parts": [{ "text": "done" }]
    });
    repos
        .a2a
        .update_task_status(
            &task_id,
            &TaskStatus::Completed,
            Some(&result),
            Some(&status_message),
        )
        .await
        .expect("Failed to update task status");

    // Verify update
    let updated = repos
        .a2a
        .get_task(&task_id)
        .await
        .expect("Failed to get updated task")
        .expect("Task not found");

    assert_eq!(updated.status, TaskStatus::Completed);
    assert!(updated.status.is_terminal());
    assert_eq!(updated.result, Some(result));
    assert_eq!(updated.status_message, Some(status_message));
    assert_eq!(updated.history, Some(history));
    assert_eq!(updated.artifacts, Some(artifacts));

    // ListTasks filters: context + status, ordered by status timestamp.
    let listed = repos
        .a2a
        .list_tasks(&TaskListing {
            client_id: Some(&session_token),
            status: Some(&TaskStatus::Completed),
            context_id: Some("ctx-test-1"),
            limit: Some(10),
            ..TaskListing::default()
        })
        .await
        .expect("Failed to list A2A tasks");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, task_id);

    let none_listed = repos
        .a2a
        .list_tasks(&TaskListing {
            client_id: Some(&session_token),
            status: Some(&TaskStatus::Working),
            limit: Some(10),
            ..TaskListing::default()
        })
        .await
        .expect("Failed to list A2A tasks");
    assert!(none_listed.is_empty());
}

#[tokio::test]
async fn test_a2a_push_notification_config_crud() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;
    let session_token = repos
        .a2a
        .create_session(&client.id, None, &["read".into()], 1)
        .await
        .expect("Failed to create A2A session");
    let task_id = repos
        .a2a
        .create_task(
            &client.id,
            Some(&session_token),
            "message",
            &serde_json::json!({}),
            None,
            None,
        )
        .await
        .expect("Failed to create A2A task");

    let config = A2APushNotificationConfig {
        config_id: "cfg-1".into(),
        task_id: task_id.clone(),
        url: "https://webhooks.example.com/a2a".into(),
        token: Some("client-token".into()),
        auth_scheme: Some("Bearer".into()),
        auth_credentials: Some("secret".into()),
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };

    repos
        .a2a
        .create_push_config(&config)
        .await
        .expect("Failed to create push config");

    let fetched = repos
        .a2a
        .get_push_config(&task_id, "cfg-1")
        .await
        .expect("Failed to get push config")
        .expect("Push config not found");
    assert_eq!(fetched.url, config.url);
    assert_eq!(
        fetched.token.as_ref().map(ExposeSecret::expose_secret),
        config.token.as_ref().map(ExposeSecret::expose_secret)
    );
    assert_eq!(fetched.auth_scheme, config.auth_scheme);
    assert_eq!(
        fetched.auth_credentials, config.auth_credentials,
        "the auth credentials read back opened"
    );

    // At rest both credentials are sealed, never the values (carnet#1371).
    let at_rest: Vec<(Option<String>, Option<String>)> = match db.backend() {
        DatabaseBackend::SQLite(sqlite) => sqlx::query_as(
            "SELECT token, auth_credentials FROM a2a_push_notification_configs \
             WHERE task_id = $1",
        )
        .bind(&task_id)
        .fetch_all(sqlite.pool())
        .await
        .expect("Failed to read the stored push config"),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query_as(
            "SELECT token, auth_credentials FROM a2a_push_notification_configs \
             WHERE task_id = $1",
        )
        .bind(&task_id)
        .fetch_all(pg.pool())
        .await
        .expect("Failed to read the stored push config"),
    };
    for (column, value, secret) in [
        ("token", &at_rest[0].0, "client-token"),
        ("auth_credentials", &at_rest[0].1, "secret"),
    ] {
        let value = value.as_deref().expect("the credential is stored");
        assert!(
            value.starts_with("v1:") && value != secret,
            "{column} is stored sealed: {value}"
        );
    }

    // A credential written before it was sealed reads back as it is.
    let raw_token = "UPDATE a2a_push_notification_configs SET token = $1 WHERE task_id = $2";
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(raw_token)
                .bind("legacy-token")
                .bind(&task_id)
                .execute(sqlite.pool())
                .await
                .expect("Failed to store a raw push token");
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::query(raw_token)
                .bind("legacy-token")
                .bind(&task_id)
                .execute(pg.pool())
                .await
                .expect("Failed to store a raw push token");
        }
    }
    let legacy = repos
        .a2a
        .get_push_config(&task_id, "cfg-1")
        .await
        .expect("Failed to get push config")
        .expect("Push config not found");
    assert_eq!(
        legacy.token.as_ref().map(ExposeSecret::expose_secret),
        Some("legacy-token"),
        "a raw push token reads back as it is"
    );
    assert_eq!(
        legacy.auth_credentials, config.auth_credentials,
        "the sealed credentials beside it still open"
    );

    // Upsert: same (task_id, config_id) replaces the registration.
    let mut updated = config.clone();
    updated.url = "https://webhooks.example.com/a2a/v2".into();
    repos
        .a2a
        .create_push_config(&updated)
        .await
        .expect("Failed to upsert push config");

    let listed = repos
        .a2a
        .list_push_configs(&task_id)
        .await
        .expect("Failed to list push configs");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].url, updated.url);

    // Delete reports whether a row existed.
    assert!(repos
        .a2a
        .delete_push_config(&task_id, "cfg-1")
        .await
        .expect("Failed to delete push config"));
    assert!(!repos
        .a2a
        .delete_push_config(&task_id, "cfg-1")
        .await
        .expect("Failed to delete push config twice"));
    assert!(repos
        .a2a
        .get_push_config(&task_id, "cfg-1")
        .await
        .expect("Failed to get push config")
        .is_none());
}

/// Registrations sent at once stop at the most one task may hold, an id the
/// task already holds can still be replaced there, and another task keeps its
/// own count.
#[tokio::test]
async fn a_task_holds_a_bounded_number_of_push_configs() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (client, _user_id) = create_test_client(repos).await;
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let task = repos
            .a2a
            .create_task(
                &client.id,
                None,
                "message",
                &serde_json::json!({}),
                None,
                None,
            )
            .await
            .unwrap();
        tasks.push(task);
    }
    let config = |task: &str, id: usize| A2APushNotificationConfig {
        config_id: format!("cfg-{id}"),
        task_id: task.to_owned(),
        url: "https://webhooks.example.com/a2a".into(),
        token: None,
        auth_scheme: None,
        auth_credentials: None,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    let most = usize::from(MAX_PUSH_CONFIGS_PER_TASK);

    let registrations = (0..most + 5).map(|id| {
        let config = config(&tasks[0], id);
        async move { repos.a2a.create_push_config(&config).await.unwrap() }
    });
    let stored = join_all(registrations)
        .await
        .into_iter()
        .filter(|stored| *stored)
        .count();
    assert_eq!(
        stored, most,
        "bug: registrations sent at once passed the most a task may hold, or stopped short of it"
    );
    let held = repos.a2a.list_push_configs(&tasks[0]).await.unwrap();
    assert_eq!(
        held.len(),
        most,
        "bug: a registration reported as stored is not, or a refused one is"
    );

    let mut replaced = held[0].clone();
    replaced.url = "https://webhooks.example.com/a2a/v2".into();
    assert!(
        repos.a2a.create_push_config(&replaced).await.unwrap(),
        "bug: a full task refuses to replace a config it holds"
    );
    assert_eq!(
        repos
            .a2a
            .get_push_config(&tasks[0], &replaced.config_id)
            .await
            .unwrap()
            .map(|config| config.url),
        Some(replaced.url),
        "bug: the replacement was not stored"
    );
    assert!(
        repos
            .a2a
            .create_push_config(&config(&tasks[1], 0))
            .await
            .unwrap(),
        "bug: one task's configs count against another's"
    );
}

#[tokio::test]
async fn test_a2a_usage_tracking() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;

    // Record usage
    let usage = A2AUsage {
        id: None,
        client_id: client.id.clone(),
        session_token: None, // No session for this test
        timestamp: Timestamp::now(),
        tool_name: "analyze".into(),
        request_size_bytes: Some(256),
        response_size_bytes: Some(512),
        response_time_ms: Some(100),
        status_code: 200,
        error_message: None,
        ip_address: Some("127.0.0.1".to_owned()),
        user_agent: Some("test-agent".into()),
        protocol_version: "1.0".into(),
        client_capabilities: vec!["analysis".into()],
        granted_scopes: vec!["read".into()],
    };

    repos
        .a2a
        .record_usage(&usage)
        .await
        .expect("Failed to record A2A usage");

    // The call counts inside the client's rate-limit window
    let window = repos
        .a2a
        .get_client_window_usage(
            &client.id,
            a2a_client_window_start(&client, Timestamp::now()),
        )
        .await
        .expect("Failed to read the client's window");
    assert_eq!(window.count, 1);
    assert!(window.oldest.is_some());

    // Get usage stats
    let stats = repos
        .a2a
        .get_usage_stats(
            &client.id,
            Timestamp::now() - Elapsed::hours(1),
            Timestamp::now() + Elapsed::hours(1),
        )
        .await
        .expect("Failed to get usage stats");

    assert_eq!(stats.total_requests, 1);
    assert_eq!(stats.successful_requests, 1);
    assert_eq!(stats.failed_requests, 0);
}

#[tokio::test]
async fn test_a2a_schema_no_duplicate_columns() {
    let db = create_test_db().await.expect("Failed to create database");

    // Each backend has its own catalogue; both list the migrated columns.
    let columns: Vec<(String,)> = match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query_as("SELECT name FROM pragma_table_info('a2a_clients') ORDER BY name")
                .fetch_all(sqlite.pool())
                .await
                .expect("Failed to query table info")
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => sqlx::query_as(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'a2a_clients' \
             ORDER BY column_name",
        )
        .fetch_all(pg.pool())
        .await
        .expect("Failed to query table info"),
    };

    let column_names: Vec<String> = columns.into_iter().map(|(name,)| name).collect();

    assert!(
        column_names.contains(&"capabilities".to_owned()),
        "capabilities column should exist in a2a_clients table"
    );
    assert!(
        column_names.contains(&"redirect_uris".to_owned()),
        "redirect_uris column should exist in a2a_clients table"
    );

    let capabilities_count = column_names.iter().filter(|n| *n == "capabilities").count();
    let redirect_uris_count = column_names
        .iter()
        .filter(|n| *n == "redirect_uris")
        .count();

    assert_eq!(
        capabilities_count, 1,
        "capabilities column should appear exactly once (found {capabilities_count} occurrences)"
    );
    assert_eq!(
        redirect_uris_count, 1,
        "redirect_uris column should appear exactly once (found {redirect_uris_count} occurrences)"
    );
}

/// A session past its expiry is not live, whatever the clock's text form:
/// the expiry is compared as an instant, not as two strings that happen to
/// spell the same day differently.
#[tokio::test]
async fn test_a2a_expired_session_is_not_live() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;

    let expired = repos
        .a2a
        .create_session(&client.id, None, &["read".to_owned()], -1)
        .await
        .expect("create_session must succeed");
    let live = repos
        .a2a
        .create_session(&client.id, None, &["read".to_owned()], 1)
        .await
        .expect("create_session must succeed");

    assert!(
        repos
            .a2a
            .get_session(&expired)
            .await
            .expect("get_session must not error")
            .is_none(),
        "a session that expired an hour ago is not returned"
    );
    let active = repos
        .a2a
        .get_active_sessions(&client.id)
        .await
        .expect("get_active_sessions must not error");
    assert_eq!(
        active.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec![live.as_str()],
        "only the live session is active"
    );

    repos
        .a2a
        .invalidate_client_sessions(&client.id)
        .await
        .expect("invalidate_client_sessions must succeed");
    assert!(
        repos
            .a2a
            .get_session(&live)
            .await
            .expect("get_session must not error")
            .is_none(),
        "an invalidated session is not live either"
    );
}

/// `updated_after` sees a task whose status moved after the cutoff, and the
/// listing puts it first: a status update stamps `updated_at` in the same
/// form every other write and read uses.
#[tokio::test]
async fn test_a2a_list_tasks_updated_after_sees_the_updated_task() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;

    let untouched = repos
        .a2a
        .create_task(
            &client.id,
            None,
            "analyze",
            &serde_json::json!({}),
            None,
            None,
        )
        .await
        .expect("create_task must succeed");
    let moved = repos
        .a2a
        .create_task(
            &client.id,
            None,
            "analyze",
            &serde_json::json!({}),
            None,
            None,
        )
        .await
        .expect("create_task must succeed");
    let cutoff = repos
        .a2a
        .get_task(&moved)
        .await
        .expect("get_task must not error")
        .expect("task must exist")
        .updated_at;

    sleep(Duration::from_millis(20)).await;
    repos
        .a2a
        .update_task_status(&moved, &TaskStatus::Working, None, None)
        .await
        .expect("update_task_status must succeed");

    let after = repos
        .a2a
        .list_tasks(&TaskListing {
            client_id: Some(&client.id),
            updated_after: Some(cutoff),
            ..TaskListing::default()
        })
        .await
        .expect("list_tasks must not error");
    assert_eq!(
        after.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec![moved.as_str()],
        "the task updated after the cutoff is the one returned"
    );

    let all = repos
        .a2a
        .list_tasks(&TaskListing {
            client_id: Some(&client.id),
            ..TaskListing::default()
        })
        .await
        .expect("list_tasks must not error");
    assert_eq!(
        all.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec![moved.as_str(), untouched.as_str()],
        "most recently updated first"
    );
    let moved_task = repos
        .a2a
        .get_task(&moved)
        .await
        .expect("get_task must not error")
        .expect("task must exist");
    assert!(
        moved_task.updated_at > cutoff,
        "the status update advanced updated_at past its creation stamp"
    );
    assert_eq!(moved_task.status, TaskStatus::Working);
}

fn usage_at(client_id: &str, at: Timestamp, status_code: u16) -> A2AUsage {
    A2AUsage {
        id: None,
        client_id: client_id.to_owned(),
        session_token: None,
        timestamp: at,
        tool_name: "analyze".into(),
        request_size_bytes: Some(256),
        response_size_bytes: Some(512),
        response_time_ms: Some(100),
        status_code,
        error_message: None,
        ip_address: None,
        user_agent: None,
        protocol_version: "1.0".into(),
        client_capabilities: vec!["analysis".into()],
        granted_scopes: vec!["read".into()],
    }
}

/// Usage history is one row per UTC calendar day at or after `since`, newest
/// day first — the daily breakdown `A2AClientManager::get_client_usage`
/// serves — with a 2xx/3xx counted as a success and a 4xx/5xx as an error.
/// A call before `since` is not counted.
#[tokio::test]
async fn test_a2a_usage_history_is_per_day_newest_first() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;
    let now = Timestamp::now();
    let yesterday = now - Elapsed::days(1);
    let last_week = now - Elapsed::days(8);
    for (at, code) in [
        (last_week, 200),
        (yesterday, 200),
        (now, 200),
        (now, 302),
        (now, 500),
    ] {
        repos
            .a2a
            .record_usage(&usage_at(&client.id, at, code))
            .await
            .expect("record_usage must succeed");
    }

    let history = repos
        .a2a
        .get_client_usage_history(&client.id, now - Elapsed::days(7))
        .await
        .expect("get_client_usage_history must not error");
    let days: Vec<(CivilDate, u32, u32)> = history
        .iter()
        .map(|(day, ok, err)| (day.utc_date(), *ok, *err))
        .collect();
    assert_eq!(
        days,
        vec![(now.utc_date(), 2, 1), (yesterday.utc_date(), 1, 0)],
        "two calendar days, today first, with today's 200 and 302 as successes and its 500 as an error; the call before `since` is left out"
    );
    assert_eq!(
        history[0].0.utc_time(),
        CivilTime::MIDNIGHT,
        "a day is reported at its midnight"
    );
}

/// Usage stats partition every request into successful (< 400) and failed
/// (>= 400), so the two sum to the total; a redirect is not an error.
#[tokio::test]
async fn test_a2a_usage_stats_partition_on_the_400_boundary() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();

    let (client, _user_id) = create_test_client(repos).await;
    let now = Timestamp::now();
    for code in [200, 302, 404, 500] {
        repos
            .a2a
            .record_usage(&usage_at(&client.id, now, code))
            .await
            .expect("record_usage must succeed");
    }

    let stats = repos
        .a2a
        .get_usage_stats(&client.id, now - Elapsed::hours(1), now + Elapsed::hours(1))
        .await
        .expect("get_usage_stats must not error");
    assert_eq!(stats.total_requests, 4);
    assert_eq!(stats.successful_requests, 2, "200 and 302 succeeded");
    assert_eq!(stats.failed_requests, 2, "404 and 500 failed");
    assert_eq!(
        stats.successful_requests + stats.failed_requests,
        stats.total_requests,
        "every request is counted exactly once"
    );
    assert_eq!(stats.avg_response_time_ms, Some(100));
    assert_eq!(stats.total_request_bytes, Some(4 * 256));
    assert_eq!(stats.total_response_bytes, Some(4 * 512));
    assert_eq!(
        stats.last_request_at.map(Timestamp::epoch_seconds),
        Some(now.epoch_seconds()),
        "the latest request in the window"
    );
}

/// A task keeps the client and the consent grant it was made with, and a
/// listing by client matches those rows alone: one recording no client is in
/// the unfiltered listing only.
#[tokio::test]
async fn test_a2a_task_issuer_round_trips_and_filters_the_listing() {
    let db = create_test_db()
        .await
        .expect("Failed to create test database");
    let repos = db.repositories();
    let (client, _user_id) = create_test_client(repos).await;
    let input = serde_json::json!({});
    let issuer = TaskIssuer {
        client_id: "app-one",
        grant_id: Some("grant-one"),
    };

    let stamped = repos
        .a2a
        .create_task(&client.id, None, "message", &input, None, Some(&issuer))
        .await
        .expect("create_task must succeed");
    let unstamped = repos
        .a2a
        .create_task(&client.id, None, "message", &input, None, None)
        .await
        .expect("create_task must succeed");

    for (id, client_id, grant_id) in [
        (&stamped, Some("app-one"), Some("grant-one")),
        (&unstamped, None, None),
    ] {
        let task = repos
            .a2a
            .get_task(id)
            .await
            .expect("get_task must not error")
            .expect("task must exist");
        assert_eq!(
            task.issuer_client_id.as_deref(),
            client_id,
            "bug: the stored issuer client is not the one given"
        );
        assert_eq!(
            task.issuer_grant_id.as_deref(),
            grant_id,
            "bug: the stored issuer grant is not the one given"
        );
    }

    for (issuer_client_id, status, expected) in [
        (Some("app-one"), None, 1),
        (Some("app-one"), Some(&TaskStatus::Submitted), 1),
        (Some("app-one"), Some(&TaskStatus::Working), 0),
        (Some("app-two"), None, 0),
        (None, None, 2),
    ] {
        let listed = repos
            .a2a
            .list_tasks(&TaskListing {
                client_id: Some(&client.id),
                issuer_client_id,
                status,
                ..TaskListing::default()
            })
            .await
            .expect("list_tasks must not error");
        assert_eq!(listed.len(), expected, "{issuer_client_id:?} {status:?}");
    }
}
