// ABOUTME: Integration tests for the user-status gate shared by HTTP middleware and messaging ingress
// ABOUTME: Validates Pending / Suspended messaging users get translated denial replies instead of LLM dispatch
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

#[cfg(feature = "client-messaging")]
mod messaging_user_status_gate_tests {
    use crate::common::create_test_server_resources;
    use crate::helpers::axum_test::AxumTestRequest;
    use axum::http::StatusCode;
    use dravr_tronc::dates::Timestamp;
    use hmac::{Hmac, Mac};
    use pierre_auth::rate_limiting::{calculate_jwt_rate_limit, RequestBudget};
    use pierre_auth::user_status::enforce_user_status;
    use pierre_contremaitre::messaging_strings::{
        MessagingStringsRegistry, KEY_ACCOUNT_PENDING, KEY_ACCOUNT_SUSPENDED,
    };
    use pierre_core::errors::ErrorCode;
    use pierre_core::models::usage::JwtUsage;
    use pierre_core::models::ConnectionType;
    use pierre_core::models::{MonthlyLimitOverride, Tenant, TenantId, User, UserStatus};
    use pierre_core::usage_log;
    use pierre_database::backends::{
        CreateChannelLinkParams, MessagingRepository, UpsertChannelConfigParams,
    };
    use pierre_database::repositories::analytics::next_utc_month_start;
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_services::admin_ops;
    use pierre_services::user_status_gate::messaging_key_for_status;
    use pierre_test_support::account::accept_current_terms;
    use pierre_test_support::log_capture::{capture_target, drain};
    use serde_json::json;
    use sha2::Sha256;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::task::spawn_blocking;
    use tokio::time::sleep;
    use uuid::Uuid;

    // ════════════════════════════════════════════════════════════════
    // Helpers (mirror messaging_otp_linking_test scaffolding)
    // ════════════════════════════════════════════════════════════════

    fn hmac_sha256_hex(secret: &str, data: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(data);
        hex::encode(mac.finalize().into_bytes())
    }

    fn compute_whatsapp_sig(secret: &str, body: &[u8]) -> String {
        format!("sha256={}", hmac_sha256_hex(secret, body))
    }

    /// Create a test user with the requested status and a tenant they own,
    /// with the current Terms accepted so the status is what gates the link.
    async fn create_user_with_status(
        resources: &ServerContext,
        email: &str,
        password: &str,
        status: UserStatus,
    ) -> (Uuid, TenantId) {
        let password_owned = password.to_owned();
        let password_hash =
            spawn_blocking(move || bcrypt::hash(&password_owned, bcrypt::DEFAULT_COST).unwrap())
                .await
                .unwrap();

        let mut user = User::new(
            email.to_owned(),
            password_hash,
            Some("Status User".to_owned()),
        );
        user.user_status = status;
        if status == UserStatus::Active {
            user.approved_by = Some(user.id);
            user.approved_at = Some(Timestamp::now());
        }

        let user_id = user.id;
        resources.common.repos.users.create(&user).await.unwrap();
        accept_current_terms(&resources.common.repos, user_id)
            .await
            .unwrap();

        let tenant_id = TenantId::generate();
        let tenant = Tenant {
            id: tenant_id,
            name: format!("Status Tenant {email}"),
            slug: format!("status-tenant-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user_id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };
        resources
            .common
            .repos
            .tenants
            .create(&tenant)
            .await
            .unwrap();

        // Register a synthetic provider for Active users so the
        // inbound chat dispatch gets past the onboarding gate
        // (c3afc87e). Pending/Suspended users are stopped earlier at
        // the status gate so they don't need a provider connection;
        // adding one for them too is harmless but unnecessary.
        if status == UserStatus::Active {
            resources
                .common
                .repos
                .provider_connections
                .register_connection(
                    user_id,
                    tenant_id,
                    "synthetic",
                    &ConnectionType::Synthetic,
                    None,
                )
                .await
                .unwrap();
        }

        (user_id, tenant_id)
    }

    async fn setup_whatsapp_config(
        db: &dyn MessagingRepository,
        tenant_id: TenantId,
        secret: &str,
    ) {
        let config_id = Uuid::new_v4().to_string();
        db.upsert_channel_config(&UpsertChannelConfigParams {
            id: &config_id,
            tenant_id,
            channel_type: "whatsapp",
            api_key: Some("wa_status_test_token"),
            api_secret: None,
            webhook_secret: Some(secret),
            verify_token: None,
            account_id: Some("wa_status_test_business_id"),
            phone_number: Some("15550000001"),
            bot_token: None,
            is_active: true,
        })
        .await
        .unwrap();
    }

    async fn link_channel(
        db: &dyn MessagingRepository,
        tenant_id: TenantId,
        user_id: Uuid,
        sender_id: &str,
    ) {
        let link_id = Uuid::new_v4().to_string();
        let user_id_str = user_id.to_string();
        db.create_channel_link(&CreateChannelLinkParams {
            id: &link_id,
            tenant_id,
            user_id: &user_id_str,
            channel_type: "whatsapp",
            channel_user_id: sender_id,
            display_name: Some("Linked User"),
        })
        .await
        .unwrap();
    }

    fn whatsapp_text_payload(sender_id: &str, msg_id: &str, text: &str) -> serde_json::Value {
        json!({
            "object": "whatsapp_business_account",
            "entry": [{
                "id": "wa_status_test_business_id",
                "changes": [{
                    "value": {
                        "messaging_product": "whatsapp",
                        "metadata": {
                            "display_phone_number": "+15550000001",
                            "phone_number_id": "15550000001"
                        },
                        "messages": [{
                            "from": sender_id,
                            "id": msg_id,
                            "timestamp": "1234567890",
                            "type": "text",
                            "text": { "body": text }
                        }]
                    },
                    "field": "messages"
                }]
            }]
        })
    }

    async fn send_whatsapp_webhook(
        resources: &Arc<ServerContext>,
        secret: &str,
        payload: &serde_json::Value,
    ) -> StatusCode {
        let body_bytes = serde_json::to_vec(payload).unwrap();
        let sig = compute_whatsapp_sig(secret, &body_bytes);
        let router = MessagingRoutes::routes(Arc::clone(resources));

        AxumTestRequest::post("/api/messaging/webhook/whatsapp")
            .header("content-type", "application/json")
            .header("x-hub-signature-256", &sig)
            .json(payload)
            .send(router)
            .await
            .status_code()
    }

    /// Count inbound `messaging_messages` stored for the `(tenant, channel, sender)` tuple.
    ///
    /// `store_inbound_message` writes synchronously to `messaging_messages` only
    /// after the user-status gate passes, so a Pending or Suspended user's
    /// traffic produces zero rows while an Active user's first message produces
    /// at least one (the inbound audit row, before LLM dispatch fires).
    async fn count_session_messages(
        db: &dyn MessagingRepository,
        tenant_id: TenantId,
        channel: &str,
        sender_id: &str,
    ) -> usize {
        let Ok(Some(session)) = db
            .get_session_by_channel_identity(tenant_id, channel, sender_id, None)
            .await
        else {
            return 0;
        };
        let Some(session_id) = session["id"].as_str() else {
            return 0;
        };
        db.get_session_messages(session_id, tenant_id, 100, 0)
            .await
            .map_or(0, |m| m.len())
    }

    // ════════════════════════════════════════════════════════════════
    // Unified path: McpAuthMiddleware::authenticate_channel returns an
    // AuthResult identical in shape to the JWT path
    // ════════════════════════════════════════════════════════════════

    /// The cutover assertion: messaging now walks the same `McpAuthMiddleware`
    /// entry point as web/mobile. An active linked user produces an
    /// [`AuthResult`] with `AuthMethod::ChannelLink` carrying the channel
    /// and sender id, plus a resolved `active_tenant_id` and a rate-limit
    /// computed from the user's tier — exactly like `authenticate_jwt_token`.
    #[tokio::test]
    async fn authenticate_channel_returns_channel_link_auth_result_for_active_user() {
        use pierre_auth::auth::AuthMethod;

        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "channel_auth@example.com",
            "ChannelAuth123!",
            UserStatus::Active,
        )
        .await;

        let sender_id = "15550008001";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let auth_result = resources
            .auth
            .auth_middleware
            .authenticate_channel(tenant_id, "whatsapp", sender_id)
            .await
            .expect("active linked user should authenticate");

        assert_eq!(auth_result.user_id, user_id);
        match &auth_result.auth_method {
            AuthMethod::ChannelLink {
                channel,
                channel_user_id,
                tier,
            } => {
                assert_eq!(channel, "whatsapp");
                assert_eq!(channel_user_id, sender_id);
                assert!(!tier.is_empty(), "tier must be populated for rate limiting");
            }
            other => panic!("expected AuthMethod::ChannelLink, got {other:?}"),
        }
        assert!(
            auth_result.active_tenant_id.is_some(),
            "active_tenant_id must be resolved on the messaging path same as JWT path"
        );
        // The gate the channel path ran: the user's own tier budget, read
        // from the same jwt_usage counter the JWT path writes.
        let user = resources
            .common
            .repos
            .users
            .get_global(user_id)
            .await
            .unwrap()
            .unwrap();
        let usage = resources
            .common
            .repos
            .usage
            .get_jwt_current_usage(user_id)
            .await
            .unwrap();
        assert_eq!(usage.monthly_override, MonthlyLimitOverride::NotSet);
        let now = Timestamp::now();
        let budget = calculate_jwt_rate_limit(&user, usage, now);
        assert_eq!(
            budget,
            RequestBudget::Metered {
                limit: 10_000,
                used: usage.used,
                resets_at: next_utc_month_start(now),
            },
            "a Starter user's channel turns are metered by the tier's monthly budget"
        );
        assert!(
            !budget.is_exceeded(),
            "fresh user should not be rate-limited"
        );
    }

    /// An admin's monthly override is the channel path's limit too: a
    /// Starter user lowered to 2 is refused on the third turn of the month
    /// with the override's numbers, far below the tier's 10 000, and
    /// clearing the override admits the turn again.
    #[tokio::test]
    async fn authenticate_channel_refuses_at_the_admin_monthly_override() {
        let resources = create_test_server_resources().await.unwrap();
        let repos = &resources.common.repos;
        let db: &dyn MessagingRepository = &*repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "channel_override@example.com",
            "ChannelOverride123!",
            UserStatus::Active,
        )
        .await;
        let sender_id = "15550008010";
        link_channel(db, tenant_id, user_id, sender_id).await;

        admin_ops::set_user_rate_limit_override(
            repos,
            user_id,
            Some(2),
            Some("channel abuse review".to_owned()),
            None,
        )
        .await
        .unwrap();
        let authenticate = || {
            resources
                .auth
                .auth_middleware
                .authenticate_channel(tenant_id, "whatsapp", sender_id)
        };

        // One turn counted: the second of two is admitted
        record_turn(&resources, user_id).await;
        authenticate()
            .await
            .expect("one turn counted against an override of 2 is admitted");

        // Two counted: the third is past the override
        record_turn(&resources, user_id).await;
        let (usage_lines, usage_guard) = capture_target(usage_log::TARGET);
        let refusal = authenticate()
            .await
            .expect_err("the third turn of the month is past the override");
        drop(usage_guard);
        assert_eq!(refusal.code, ErrorCode::RateLimitExceeded);
        let details = refusal.details.as_deref().unwrap();
        assert_eq!(details["limit"], 2);
        assert_eq!(details["current"], 2);
        // The refused turn is logged as the athlete's usage limit, with the
        // override's numbers (carnet#1630).
        let lines = drain(&usage_lines);
        assert_eq!(lines.len(), 1, "one usage line per refused turn: {lines:?}");
        let line = &lines[0];
        assert_eq!(
            line.get("user_id").map(String::as_str),
            Some(user_id.to_string().as_str()),
            "the line names the linked athlete: {line:?}"
        );
        assert_eq!(
            line.get("limit_type").map(String::as_str),
            Some("monthly_requests"),
            "the line names the monthly budget: {line:?}"
        );
        assert_eq!(
            line.get("current").map(String::as_str),
            Some("2"),
            "two turns were counted this month: {line:?}"
        );
        assert_eq!(
            line.get("limit").map(String::as_str),
            Some("2"),
            "the override is the limit: {line:?}"
        );
        assert_eq!(
            line.get("surface").map(String::as_str),
            Some("messaging"),
            "the turn was refused on a messaging channel: {line:?}"
        );

        assert!(admin_ops::clear_user_rate_limit_override(repos, user_id)
            .await
            .unwrap());
        authenticate()
            .await
            .expect("cleared: the tier's 10 000 applies again");
    }

    /// One `jwt_usage` row for `user_id`, as a counted channel turn writes.
    async fn record_turn(resources: &ServerContext, user_id: Uuid) {
        resources
            .common
            .repos
            .usage
            .record_jwt_usage(&JwtUsage {
                id: None,
                user_id,
                timestamp: Timestamp::now(),
                endpoint: "messaging:whatsapp".to_owned(),
                method: "AUTH".to_owned(),
                status_code: 200,
                response_time_ms: None,
                request_size_bytes: None,
                response_size_bytes: None,
                ip_address: None,
                user_agent: None,
                client_grant_id: None,
            })
            .await
            .unwrap();
    }

    /// Unlinked sender → `AppError::auth_invalid` with `ErrorCode::AuthInvalid`,
    /// which `resolve_or_prompt` interprets as "send the link prompt".
    #[tokio::test]
    async fn authenticate_channel_returns_auth_invalid_for_unlinked_sender() {
        let resources = create_test_server_resources().await.unwrap();
        let (_, tenant_id) = create_user_with_status(
            &resources,
            "unlinked_owner@example.com",
            "UnlinkedOwner123!",
            UserStatus::Active,
        )
        .await;

        let err = resources
            .auth
            .auth_middleware
            .authenticate_channel(tenant_id, "whatsapp", "15550008999")
            .await
            .expect_err("no channel link should fail authentication");
        assert_eq!(err.code, ErrorCode::AuthInvalid);
    }

    /// Pending user → `AppError::account_pending`. Same code returned by
    /// the JWT middleware, so frontend/mobile and Telegram surface the same
    /// policy from the same function.
    #[tokio::test]
    async fn authenticate_channel_returns_account_pending_for_pending_user() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "pending_auth@example.com",
            "PendingAuth123!",
            UserStatus::Pending,
        )
        .await;

        let sender_id = "15550008002";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let err = resources
            .auth
            .auth_middleware
            .authenticate_channel(tenant_id, "whatsapp", sender_id)
            .await
            .expect_err("pending user should be denied at the auth boundary");
        assert_eq!(err.code, ErrorCode::AccountPending);
    }

    /// Symmetric `Suspended` test. Same policy as Pending, different code.
    /// Asserts the auth boundary handles every non-Active variant uniformly.
    #[tokio::test]
    async fn authenticate_channel_returns_account_suspended_for_suspended_user() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "suspended_auth@example.com",
            "SuspendedAuth123!",
            UserStatus::Suspended,
        )
        .await;

        let sender_id = "15550008003";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let err = resources
            .auth
            .auth_middleware
            .authenticate_channel(tenant_id, "whatsapp", sender_id)
            .await
            .expect_err("suspended user should be denied at the auth boundary");
        assert_eq!(err.code, ErrorCode::AccountSuspended);
    }

    /// Channel turns must increment the **same** `jwt_usage` counter the
    /// JWT path increments, so `calculate_jwt_rate_limit`
    /// has fresh numbers for both transports. Pre-Phase-3-followup the
    /// counter stayed at zero for every user because nothing in
    /// pierre-server called `record_jwt_usage`. Asserts that after a
    /// channel-authenticated turn, `get_jwt_current_usage` reflects the
    /// write — same invariant a future JWT-side test should assert.
    #[tokio::test]
    async fn channel_auth_increments_jwt_usage_counter() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "channel_usage@example.com",
            "ChannelUsage123!",
            UserStatus::Active,
        )
        .await;

        let wa_secret = "wa_channel_usage_secret";
        setup_whatsapp_config(db, tenant_id, wa_secret).await;

        let sender_id = "15550008005";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let before = resources
            .common
            .repos
            .usage
            .get_jwt_current_usage(user_id)
            .await
            .unwrap()
            .used;

        let payload = whatsapp_text_payload(sender_id, "wamid.usage_001", "ping");
        let status = send_whatsapp_webhook(&resources, wa_secret, &payload).await;
        assert_eq!(status, StatusCode::OK);

        let after = resources
            .common
            .repos
            .usage
            .get_jwt_current_usage(user_id)
            .await
            .unwrap()
            .used;
        assert!(
            after > before,
            "channel turn must increment jwt_usage counter (before={before}, after={after})"
        );
    }

    /// `update_last_active` mirrors the JWT/MCP tool-handler behavior: every
    /// authenticated channel turn refreshes the user's last-active timestamp
    /// so admin "last seen" views show messaging-only users as live. The
    /// dispatch path is best-effort (logs warning, doesn't fail) but the
    /// success path must call it.
    #[tokio::test]
    async fn channel_auth_refreshes_last_active_for_active_user() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "last_active_chat@example.com",
            "LastActive123!",
            UserStatus::Active,
        )
        .await;

        let wa_secret = "wa_last_active_secret";
        setup_whatsapp_config(db, tenant_id, wa_secret).await;

        let sender_id = "15550008004";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let before = resources
            .common
            .repos
            .users
            .get_global(user_id)
            .await
            .unwrap()
            .unwrap()
            .last_active;

        // `users.last_active` is stored via SQL `CURRENT_TIMESTAMP` (second
        // precision) while `User::new` records `Timestamp::now()` (microsecond
        // precision). Sleep past the next-second boundary so the truncated
        // post-update timestamp can be strictly greater than the
        // creation-time timestamp.
        sleep(Duration::from_millis(1_100)).await;

        let payload = whatsapp_text_payload(sender_id, "wamid.last_active_001", "ping");
        let status = send_whatsapp_webhook(&resources, wa_secret, &payload).await;
        assert_eq!(status, StatusCode::OK);

        let after = resources
            .common
            .repos
            .users
            .get_global(user_id)
            .await
            .unwrap()
            .unwrap()
            .last_active;
        assert!(
            after > before,
            "last_active must advance after a channel turn (before={before:?}, after={after:?})"
        );
    }

    // ════════════════════════════════════════════════════════════════
    // Helper-level: enforce_user_status + messaging_key_for_status
    // ════════════════════════════════════════════════════════════════

    #[test]
    fn enforce_user_status_active_passes() {
        assert!(enforce_user_status(UserStatus::Active).is_ok());
    }

    #[test]
    fn enforce_user_status_pending_returns_account_pending_code() {
        let err = enforce_user_status(UserStatus::Pending).unwrap_err();
        assert_eq!(err.code, ErrorCode::AccountPending);
    }

    #[test]
    fn enforce_user_status_suspended_returns_account_suspended_code() {
        let err = enforce_user_status(UserStatus::Suspended).unwrap_err();
        assert_eq!(err.code, ErrorCode::AccountSuspended);
    }

    #[test]
    fn messaging_key_for_status_maps_pending_and_suspended() {
        assert_eq!(
            messaging_key_for_status(ErrorCode::AccountPending),
            Some(KEY_ACCOUNT_PENDING),
        );
        assert_eq!(
            messaging_key_for_status(ErrorCode::AccountSuspended),
            Some(KEY_ACCOUNT_SUSPENDED),
        );
        assert_eq!(messaging_key_for_status(ErrorCode::InvalidInput), None);
    }

    // ════════════════════════════════════════════════════════════════
    // Registry: pending / suspended translations are wired for every locale
    // ════════════════════════════════════════════════════════════════

    #[test]
    fn registry_has_pending_and_suspended_for_every_compiled_locale() {
        let reg = MessagingStringsRegistry::new();
        for locale in ["fr", "en", "es", "de", "pt"] {
            let pending = reg.get(KEY_ACCOUNT_PENDING, locale);
            let suspended = reg.get(KEY_ACCOUNT_SUSPENDED, locale);
            assert!(
                !pending.trim().is_empty(),
                "registry missing pending copy for {locale}"
            );
            assert!(
                !suspended.trim().is_empty(),
                "registry missing suspended copy for {locale}"
            );
        }
    }

    #[test]
    fn registry_pending_copy_mentions_approval_in_fr_and_en() {
        let reg = MessagingStringsRegistry::new();
        let fr = reg.get(KEY_ACCOUNT_PENDING, "fr").to_lowercase();
        let en = reg.get(KEY_ACCOUNT_PENDING, "en").to_lowercase();
        assert!(
            fr.contains("approbation") || fr.contains("approuv"),
            "FR pending copy should reference approval: {fr}"
        );
        assert!(
            en.contains("approval") || en.contains("approved"),
            "EN pending copy should reference approval: {en}"
        );
    }

    // ════════════════════════════════════════════════════════════════
    // End-to-end gate: Pending linked user does not get stored / dispatched
    // ════════════════════════════════════════════════════════════════

    #[tokio::test]
    async fn pending_user_inbound_chat_is_gated_and_not_stored() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "pending_chat@example.com",
            "PendingChat123!",
            UserStatus::Pending,
        )
        .await;

        let wa_secret = "wa_pending_chat_secret";
        setup_whatsapp_config(db, tenant_id, wa_secret).await;

        let sender_id = "15550009001";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let payload =
            whatsapp_text_payload(sender_id, "wamid.pending_chat_001", "Can I connect Strava?");
        let status = send_whatsapp_webhook(&resources, wa_secret, &payload).await;
        assert_eq!(status, StatusCode::OK);

        // The gate fires before store_inbound_message and before any LLM dispatch,
        // so no chat_messages row should exist for this user.
        let stored = count_session_messages(db, tenant_id, "whatsapp", sender_id).await;
        assert_eq!(
            stored, 0,
            "Pending user message must not reach chat storage / LLM dispatch"
        );
    }

    #[tokio::test]
    async fn suspended_user_inbound_chat_is_gated_and_not_stored() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "suspended_chat@example.com",
            "SuspendedChat123!",
            UserStatus::Suspended,
        )
        .await;

        let wa_secret = "wa_suspended_chat_secret";
        setup_whatsapp_config(db, tenant_id, wa_secret).await;

        let sender_id = "15550009002";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let payload =
            whatsapp_text_payload(sender_id, "wamid.suspended_chat_001", "How's my training?");
        let status = send_whatsapp_webhook(&resources, wa_secret, &payload).await;
        assert_eq!(status, StatusCode::OK);

        let stored = count_session_messages(db, tenant_id, "whatsapp", sender_id).await;
        assert_eq!(
            stored, 0,
            "Suspended user message must not reach chat storage / LLM dispatch"
        );
    }

    /// Once admin flips status from Pending → Active, the same channel link
    /// starts dispatching without any re-linking. Models the recovery path.
    #[tokio::test]
    async fn active_user_inbound_chat_persists_a_message() {
        let resources = create_test_server_resources().await.unwrap();
        let db: &dyn MessagingRepository = &*resources.common.repos.messaging;

        let (user_id, tenant_id) = create_user_with_status(
            &resources,
            "active_chat@example.com",
            "ActiveChat123!",
            UserStatus::Active,
        )
        .await;

        let wa_secret = "wa_active_chat_secret";
        setup_whatsapp_config(db, tenant_id, wa_secret).await;

        let sender_id = "15550009003";
        link_channel(db, tenant_id, user_id, sender_id).await;

        let payload = whatsapp_text_payload(sender_id, "wamid.active_chat_001", "Hello Dravr");
        let status = send_whatsapp_webhook(&resources, wa_secret, &payload).await;
        assert_eq!(status, StatusCode::OK);

        let stored = count_session_messages(db, tenant_id, "whatsapp", sender_id).await;
        assert!(
            stored >= 1,
            "Active user message must reach chat storage (got {stored})"
        );
    }
}
