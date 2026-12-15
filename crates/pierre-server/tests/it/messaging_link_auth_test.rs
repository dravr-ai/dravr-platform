// ABOUTME: HTTP-level integration tests for webhook-initiated channel link auth flow
// ABOUTME: Tests GET /messaging/link/:code and POST /messaging/link/auth endpoints
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]
#![allow(
    clippy::wildcard_in_or_patterns,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::module_name_repetitions,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::uninlined_format_args,
    clippy::redundant_closure_for_method_calls
)]

use crate::common;
use crate::helpers;
use crate::legal_acceptance_test::{current_receipt, receipts};

use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::axum_test::AxumTestRequest;
use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
use pierre_core::constants::oauth_rate_limiting::PASSWORD_LOGIN_ACCOUNT_RPM;
use pierre_core::models::{
    LegalAcceptanceSource, LegalAcceptanceSurface, Tenant, TenantId, User, UserStatus,
};
use pierre_database::backends::{CreateLinkStateParams, MessagingRepository};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::messaging::MessagingRoutes;
use pierre_test_support::account::accept_current_terms;
use tokio::task::spawn_blocking;
use uuid::Uuid;

/// Seed a tenant by creating an owner user and the tenant record. Returns the
/// `(owner_user_id, tenant_id)`. The tenant must exist before any `messaging_*`
/// row referencing its id is inserted (FK constraint).
async fn seed_tenant_with_owner(resources: &ServerContext) -> (Uuid, TenantId) {
    let email = format!("owner-{}@test.local", Uuid::new_v4());
    let user = User::new(email, "hash".to_owned(), Some("Tenant Owner".to_owned()));
    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: "Link Auth Test Tenant".to_owned(),
        slug: format!("link-auth-test-{tenant_id}"),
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
    (user_id, tenant_id)
}

/// Create a webhook-initiated link state (no `user_id`) and return the code
pub(crate) async fn create_channel_initiated_link_state(
    db: &dyn MessagingRepository,
    tenant_id: TenantId,
    channel_type: &str,
    channel_user_id: &str,
    sender_name: Option<&str>,
    expired: bool,
) -> String {
    let code = Uuid::new_v4().to_string();
    let expires_at = if expired {
        (Timestamp::now() - Elapsed::minutes(1)).to_rfc3339()
    } else {
        (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339()
    };

    let params = CreateLinkStateParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id,
        user_id: None,
        channel_type,
        code: &code,
        method: "channel_initiated",
        channel_user_id: Some(channel_user_id),
        sender_name,
        expires_at: &expires_at,
    };
    db.create_link_state(&params).await.unwrap();
    code
}

/// Assign an already-created user to an existing tenant by updating the
/// user's `tenant_id` column. The tenant must already exist (see
/// `seed_tenant_with_owner`).
async fn add_user_to_tenant(resources: &ServerContext, user_id: Uuid, tenant_id: TenantId) {
    resources
        .common
        .repos
        .users
        .update_tenant_id(user_id, tenant_id)
        .await
        .unwrap();
}

/// Create a test user with bcrypt-hashed password who accepted the current
/// Terms and Privacy Policy, and return the `user_id`
async fn create_test_user_with_password(
    resources: &ServerContext,
    email: &str,
    password: &str,
) -> Uuid {
    let user_id = create_owing_user_with_password(resources, email, password).await;
    accept_current_terms(&resources.common.repos, user_id)
        .await
        .unwrap();
    user_id
}

/// Create an active test user with bcrypt-hashed password who never accepted
/// the Terms (carnet#1081), and return the `user_id`
async fn create_owing_user_with_password(
    resources: &ServerContext,
    email: &str,
    password: &str,
) -> Uuid {
    let password_owned = password.to_owned();
    let password_hash =
        spawn_blocking(move || bcrypt::hash(&password_owned, bcrypt::DEFAULT_COST).unwrap())
            .await
            .unwrap();

    let user = User::new(
        email.to_owned(),
        password_hash,
        Some("Test User".to_owned()),
    );
    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    user_id
}

// ════════════════════════════════════════════════════════════════
// GET /messaging/link/:code — Link Page Rendering
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_page_renders_for_valid_code() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "telegram",
        "tg-user-99",
        Some("Alice"),
        false,
    )
    .await;

    let app = MessagingRoutes::routes(resources);
    let resp = AxumTestRequest::get(&format!("/messaging/link/{code}"))
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("telegram"),
        "Page should mention channel type"
    );
    assert!(body.contains("Alice"), "Page should greet the sender");
    // The sign-up's legal box, its links to the documents in force, and no
    // placeholder left unfilled (carnet#1081).
    assert!(body.contains("name=\"legal_accept\""), "{body}");
    assert!(body.contains("https://dravr.ai/terms"), "{body}");
    assert!(body.contains("https://dravr.ai/privacy"), "{body}");
    assert!(!body.contains("{{LEGAL_LABEL}}"), "{body}");
    assert!(
        body.contains(&code),
        "Page should include the code in a hidden field"
    );
    // The link page draws with the shared Boreal sheet in both schemes.
    let dark_at = body
        .find("@media (prefers-color-scheme: dark)")
        .expect("the link page carries the dark scheme");
    assert!(body[..dark_at].contains("--color-primary: 37 95 77;"));
    assert!(body[dark_at..].contains("--color-primary: 163 208 190;"));
    assert!(body.contains(r#"class="btn btn-primary btn-block" id="submitBtn">Log In</button>"#));
    assert!(!body.contains("{{"), "no placeholder survives the render");
}

#[tokio::test]
async fn test_link_page_expired_code() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "telegram",
        "tg-user-expired",
        None,
        true, // expired
    )
    .await;

    let app = MessagingRoutes::routes(resources);
    let resp = AxumTestRequest::get(&format!("/messaging/link/{code}"))
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("expired") || body.contains("invalid"),
        "Page should show error for expired code"
    );
}

#[tokio::test]
async fn test_link_page_nonexistent_code() {
    let resources = common::create_test_server_resources().await.unwrap();
    let app = MessagingRoutes::routes(resources);

    let resp = AxumTestRequest::get("/messaging/link/nonexistent-code-12345")
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("expired") || body.contains("invalid"),
        "Page should show error for nonexistent code"
    );
}

// ════════════════════════════════════════════════════════════════
// POST /messaging/link/auth — Login Flow
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_auth_login_success() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "whatsapp",
        "wa-user-1",
        Some("Bob"),
        false,
    )
    .await;

    // Create a user and add them to the link state's tenant
    let user_id =
        create_test_user_with_password(&resources, "bob@example.com", "SecurePass123!").await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;

    let app = MessagingRoutes::routes(resources);
    let form_data = [
        ("code", code.as_str()),
        ("email", "bob@example.com"),
        ("password", "SecurePass123!"),
        ("action", "login"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("<h1>Account Linked!</h1>"),
        "Should show success page, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

#[tokio::test]
async fn test_link_auth_wrong_password() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "telegram",
        "tg-user-wrong-pw",
        None,
        false,
    )
    .await;

    // Create a user with known password
    create_test_user_with_password(&resources, "wrongpw@example.com", "CorrectPassword123!").await;

    let app = MessagingRoutes::routes(resources);
    let form_data = [
        ("code", code.as_str()),
        ("email", "wrongpw@example.com"),
        ("password", "WrongPassword999!"),
        ("action", "login"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("Invalid email or password"),
        "Should show login error, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

/// The link page is a password sign-in too, so its refused passwords count in
/// the sign-in windows (carnet#804): past the account's, even the right
/// password is refused before it is checked, and no link is made.
#[tokio::test]
async fn test_link_auth_guesses_past_the_window_are_refused() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-guesser", None, false)
            .await;
    let user_id =
        create_test_user_with_password(&resources, "guessed@example.com", "CorrectPassword123!")
            .await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;

    let app = MessagingRoutes::routes(resources);
    let sign_in = |password: String| {
        let form_data = [
            ("code", code.clone()),
            ("email", "guessed@example.com".to_owned()),
            ("password", password),
            ("action", "login".to_owned()),
        ];
        AxumTestRequest::post("/messaging/link/auth")
            .form(&form_data)
            .send(app.clone())
    };

    for attempt in 0..PASSWORD_LOGIN_ACCOUNT_RPM {
        let body = sign_in(format!("guess-{attempt}")).await.text();
        assert!(
            body.contains("Invalid email or password"),
            "guess {attempt} is checked"
        );
    }

    let body = sign_in("CorrectPassword123!".to_owned()).await.text();
    assert!(
        body.contains("Too many sign-in attempts"),
        "the right password is refused past the window, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
    assert!(!body.contains("<h1>Account Linked!</h1>"));
}

// ════════════════════════════════════════════════════════════════
// POST /messaging/link/auth — Registration Flow
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_auth_register_success() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "discord",
        "discord-user-1",
        Some("Charlie"),
        false,
    )
    .await;

    let app = MessagingRoutes::routes(resources);
    let form_data = [
        ("code", code.as_str()),
        ("email", "charlie@example.com"),
        ("password", "NewUser123!"),
        ("action", "register"),
        ("legal_accept", "yes"),
        ("terms_version", TERMS_ACCEPTANCE_VERSION),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
        ("display_name", "Charlie"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("<h1>Account Linked!</h1>"),
        "Should show success page after registration, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

// ════════════════════════════════════════════════════════════════
// POST /messaging/link/auth — Error Cases
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_auth_expired_code() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "telegram",
        "tg-expired-auth",
        None,
        true, // expired
    )
    .await;

    // Create a user to try logging in as
    create_test_user_with_password(&resources, "expired@example.com", "Pass123!").await;

    let app = MessagingRoutes::routes(resources);
    let form_data = [
        ("code", code.as_str()),
        ("email", "expired@example.com"),
        ("password", "Pass123!"),
        ("action", "login"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("expired") || body.contains("invalid"),
        "Should show error for expired code, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

#[tokio::test]
async fn test_link_auth_double_submit() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code = create_channel_initiated_link_state(
        db,
        tenant_id,
        "slack",
        "slack-user-double",
        None,
        false,
    )
    .await;

    // Create a user and add them to the link state's tenant
    let user_id =
        create_test_user_with_password(&resources, "double@example.com", "Pass123!").await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;

    // First submission should succeed
    let app = MessagingRoutes::routes(resources.clone());
    let form_data = [
        ("code", code.as_str()),
        ("email", "double@example.com"),
        ("password", "Pass123!"),
        ("action", "login"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("<h1>Account Linked!</h1>"),
        "First submit should succeed, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );

    // Second submission with same code should fail gracefully
    let app2 = MessagingRoutes::routes(resources);
    let form_data2 = [
        ("code", code.as_str()),
        ("email", "double@example.com"),
        ("password", "Pass123!"),
        ("action", "login"),
    ];

    let resp2 = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data2)
        .send(app2)
        .await;
    assert_eq!(resp2.status(), 200);
    let body2 = resp2.text();
    assert!(
        body2.contains("expired")
            || body2.contains("invalid")
            || body2.contains("already been used"),
        "Second submit should show error, got: {}",
        &body2[..body2.len().min(500)]
    );
}

#[tokio::test]
async fn test_link_auth_register_duplicate_email() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-dup-email", None, false)
            .await;

    // Create existing user
    create_test_user_with_password(&resources, "existing@example.com", "Pass123!").await;

    let app = MessagingRoutes::routes(resources);
    let form_data = [
        ("code", code.as_str()),
        ("email", "existing@example.com"),
        ("password", "DifferentPass123!"),
        ("action", "register"),
        ("legal_accept", "yes"),
        ("terms_version", TERMS_ACCEPTANCE_VERSION),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
        ("display_name", "Duplicate"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("already exists"),
        "Should show duplicate email error, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

// ════════════════════════════════════════════════════════════════
// POST /messaging/link/auth — Cross-Tenant Isolation
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_auth_cross_tenant_rejected() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_a, tenant_a) = seed_tenant_with_owner(&resources).await;
    let (_owner_b, tenant_b) = seed_tenant_with_owner(&resources).await;

    // Link state belongs to tenant A
    let code = create_channel_initiated_link_state(
        db,
        tenant_a,
        "telegram",
        "tg-cross-tenant",
        Some("CrossTest"),
        false,
    )
    .await;

    // Create user who belongs to tenant B (not tenant A)
    let user_id =
        create_test_user_with_password(&resources, "tenant_b_user@example.com", "Pass123!").await;
    add_user_to_tenant(&resources, user_id, tenant_b).await;

    let app = MessagingRoutes::routes(resources);
    let form_data = [
        ("code", code.as_str()),
        ("email", "tenant_b_user@example.com"),
        ("password", "Pass123!"),
        ("action", "login"),
    ];

    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;

    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("does not belong to this organization"),
        "Should reject cross-tenant link, got: {}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

// ════════════════════════════════════════════════════════════════
// GET /api/messaging/link/callback/:channel — Channel Mismatch
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_callback_channel_mismatch_rejected() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let owner_id_str = owner_id.to_string();

    // Create a link state for "slack"
    let code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    let params = CreateLinkStateParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id,
        user_id: Some(&owner_id_str),
        channel_type: "slack",
        code: &code,
        method: "deep_link",
        channel_user_id: None,
        sender_name: None,
        expires_at: &expires_at,
    };
    db.create_link_state(&params).await.unwrap();

    // Call callback with "telegram" channel — should reject due to mismatch,
    // before any provider exchange is attempted
    let app = MessagingRoutes::routes(resources);
    let uri = format!(
        "/api/messaging/link/callback/telegram?state={}&code=provider-auth-code",
        code
    );
    let resp = AxumTestRequest::get(&uri).send(app).await;

    assert_eq!(resp.status(), 400, "channel mismatch is bad input");
    let body = resp.text();
    assert!(
        body.contains("Channel mismatch"),
        "the refusal must be the mismatch, not a later exchange failure: {body}"
    );
}

/// The link code proves which Dravr account is linking, never which channel
/// identity. A `channel_user_id` in the query once linked any Slack id its
/// holder named to their own account, so the victim's later DMs ran as the
/// holder's account (carnet#1577). Only the provider's code exchange may name
/// the identity now: a callback without one links nothing and leaves the code
/// unspent.
#[tokio::test]
async fn link_callback_never_links_a_channel_id_named_in_the_query() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let owner_id_str = owner_id.to_string();

    let code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    let params = CreateLinkStateParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id,
        user_id: Some(&owner_id_str),
        channel_type: "slack",
        code: &code,
        method: "oauth",
        channel_user_id: None,
        sender_name: None,
        expires_at: &expires_at,
    };
    db.create_link_state(&params).await.unwrap();

    let app = MessagingRoutes::routes(resources.clone());
    let uri = format!("/api/messaging/link/callback/slack?state={code}&channel_user_id=UVICTIM01");
    let resp = AxumTestRequest::get(&uri).send(app).await;

    assert_eq!(resp.status(), 400, "no provider code, no identity");
    let body = resp.text();
    assert!(
        body.contains("no OAuth code"),
        "the refusal must name the missing provider code: {body}"
    );
    assert!(
        db.get_channel_link(tenant_id, "slack", "UVICTIM01")
            .await
            .unwrap()
            .is_none(),
        "a Slack id named in the query must never be linked"
    );
    assert!(
        db.get_link_state(&code).await.unwrap().is_some(),
        "the refused callback leaves the link code unspent"
    );
}

// ════════════════════════════════════════════════════════════════
// GET /api/messaging/link/callback/:channel — OAuth code vs link code
// ════════════════════════════════════════════════════════════════

/// An OAuth callback carries two codes that are not interchangeable, and the
/// exchange must resolve the tenant from ours.
///
/// `state` is the link code *we* issued and the key the link-state row is
/// stored under. `code` is the provider's authorization code, meaningful only
/// to the provider. Looking the link state up by the provider's code cannot
/// match — it is not a key we ever issued — so that swap rejects every OAuth
/// link as "invalid or expired" no matter how the channel is configured.
///
/// This shipped, and no unit test caught it: the exchange's own tests drive the
/// HTTP round trip directly, so they never crossed the handler-to-exchange seam
/// where the two codes get threaded. Only a live Slack link surfaced it.
///
/// The request carries no session and the channel is deliberately left
/// unconfigured, which keeps the test offline: a correct implementation
/// resolves the link state, then refuses the caller who did not start the link
/// (carnet#1580; `messaging_link_binding_test` covers the starter's own
/// session, which fails next at the config lookup). What it must never do is
/// reject the link code we just created.
#[tokio::test]
async fn callback_resolves_the_link_state_by_state_not_by_the_provider_code() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let owner_id_str = owner_id.to_string();

    let link_code = Uuid::new_v4().to_string();
    let expires_at = (Timestamp::now() + Elapsed::minutes(10)).to_rfc3339();
    let params = CreateLinkStateParams {
        id: &Uuid::new_v4().to_string(),
        tenant_id,
        user_id: Some(&owner_id_str),
        channel_type: "slack",
        code: &link_code,
        method: "oauth",
        channel_user_id: None,
        sender_name: None,
        expires_at: &expires_at,
    };
    db.create_link_state(&params).await.unwrap();

    // A provider code that is deliberately NOT a link code we issued. With the
    // arguments swapped this is what gets looked up, and nothing matches it.
    let app = MessagingRoutes::routes(resources);
    let uri =
        format!("/api/messaging/link/callback/slack?code=provider-auth-code-xyz&state={link_code}");
    let resp = AxumTestRequest::get(&uri).send(app).await;
    let status = resp.status();
    let body = resp.text();

    assert!(
        !body.contains("invalid or expired"),
        "the link code was created seconds ago, unused and unexpired — reporting it \
         invalid means the tenant was resolved from the provider's code instead of \
         `state`. status={status}, body={}",
        body.split("</head>").last().unwrap_or(&body)
    );
    assert_ne!(
        status,
        400,
        "a valid link code must not be rejected as bad input; the callback should get \
         past state resolution and fail later, at the session binding. body={}",
        body.split("</head>").last().unwrap_or(&body)
    );
}

// ════════════════════════════════════════════════════════════════
// POST /messaging/link/auth — The Account Behind The Link
// ════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_link_auth_register_follows_the_signup_rules() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-signup", None, false)
            .await;

    let app = MessagingRoutes::routes(resources.clone());
    let form_data = [
        ("code", code.as_str()),
        ("email", "signup@example.com"),
        ("password", "NewUser123!"),
        ("action", "register"),
        ("legal_accept", "yes"),
        ("terms_version", TERMS_ACCEPTANCE_VERSION),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
        ("display_name", "Signup"),
    ];
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();

    // The account came out of the one signup path: it has the personal tenant
    // every registration gets, and a status the approval rules decided.
    let user = resources
        .common
        .repos
        .users
        .get_by_email("signup@example.com")
        .await
        .unwrap()
        .expect("registration through the link page creates the account");
    let own_tenants = resources
        .common
        .repos
        .tenants
        .list_for_user(user.id)
        .await
        .unwrap();
    assert_eq!(
        own_tenants.len(),
        1,
        "the signup path gives the new account its personal tenant"
    );
    assert_ne!(
        own_tenants[0].id, tenant_id,
        "that tenant is the athlete's own, not the bot's"
    );

    // The page tells the athlete what their status lets them do next.
    assert!(body.contains("<h1>Account Linked!</h1>"), "got: {body}");
    match user.user_status {
        UserStatus::Pending => assert!(
            body.contains("waiting for an administrator&#x27;s approval")
                || body.contains("waiting for an administrator's approval"),
            "a pending account is told it waits for approval, got: {body}"
        ),
        UserStatus::Active => assert!(
            body.contains("send a message to get started"),
            "an approved account is told to start chatting, got: {body}"
        ),
        UserStatus::Suspended => panic!("a fresh signup is never suspended"),
    }

    // And the channel is linked to that account under the bot's tenant.
    let link = db
        .get_channel_link(tenant_id, "telegram", "tg-signup")
        .await
        .unwrap()
        .expect("the link is made");
    assert_eq!(link["user_id"], user.id.to_string());

    // The page's ticked box is the account's acceptance (carnet#1081).
    assert_eq!(
        receipts(&resources, user.id).await,
        vec![current_receipt(
            LegalAcceptanceSource::LinkPage,
            LegalAcceptanceSurface::Messaging,
            Some("en"),
        )],
        "bug: the link page's box is recorded from link_page in messaging"
    );
}

#[tokio::test]
async fn test_link_auth_register_refuses_without_the_legal_box() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-no-box", None, false)
            .await;

    let app = MessagingRoutes::routes(resources.clone());
    let form_data = [
        ("code", code.as_str()),
        ("email", "no-box@example.com"),
        ("password", "NewUser123!"),
        ("action", "register"),
    ];
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;
    let body = resp.text();
    assert!(
        body.contains("16 or older"),
        "bug: the page says the box is required, got: {body}"
    );
    assert!(
        resources
            .common
            .repos
            .users
            .get_by_email("no-box@example.com")
            .await
            .unwrap()
            .is_none(),
        "bug: an unticked box must create no account"
    );
}

#[tokio::test]
async fn test_link_auth_register_refuses_a_page_showing_stale_versions() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-stale", None, false)
            .await;

    let app = MessagingRoutes::routes(resources.clone());
    let form_data = [
        ("code", code.as_str()),
        ("email", "stale-terms@example.com"),
        ("password", "NewUser123!"),
        ("action", "register"),
        ("legal_accept", "yes"),
        ("terms_version", "2000-01-01"),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
    ];
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("The Terms or the Privacy Policy changed."),
        "bug: a page showing old versions is refused and told why, got: {body}"
    );
    assert!(
        body.contains(&format!(
            "name=\"terms_version\" value=\"{TERMS_ACCEPTANCE_VERSION}\""
        )),
        "bug: the page shown again names the current version, got: {body}"
    );
    assert!(
        resources
            .common
            .repos
            .users
            .get_by_email("stale-terms@example.com")
            .await
            .unwrap()
            .is_none(),
        "bug: a stale page must create no account"
    );
}

#[tokio::test]
async fn test_link_auth_register_refuses_a_weak_password() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-weak", None, false)
            .await;

    let app = MessagingRoutes::routes(resources.clone());
    let form_data = [
        ("code", code.as_str()),
        ("email", "weak@example.com"),
        ("password", "short"),
        ("action", "register"),
        ("legal_accept", "yes"),
        ("terms_version", TERMS_ACCEPTANCE_VERSION),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
    ];
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("Password must be at least 8 characters."),
        "the signup rule's reason reaches the page, got: {body}"
    );
    assert!(
        resources
            .common
            .repos
            .users
            .get_by_email("weak@example.com")
            .await
            .unwrap()
            .is_none(),
        "no account is created for a refused signup"
    );
    assert!(
        db.get_channel_link(tenant_id, "telegram", "tg-weak")
            .await
            .unwrap()
            .is_none(),
        "no link is made for a refused signup"
    );
}

#[tokio::test]
async fn test_link_auth_suspended_account_is_linked_and_told() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;

    let code =
        create_channel_initiated_link_state(db, tenant_id, "whatsapp", "wa-suspended", None, false)
            .await;

    let password_hash = spawn_blocking(|| bcrypt::hash("SecurePass123!", 4).unwrap())
        .await
        .unwrap();
    let mut user = User::new(
        "suspended@example.com".to_owned(),
        password_hash,
        Some("Suspended".to_owned()),
    );
    user.user_status = UserStatus::Suspended;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();
    add_user_to_tenant(&resources, user_id, tenant_id).await;

    let app = MessagingRoutes::routes(resources.clone());
    let form_data = [
        ("code", code.as_str()),
        ("email", "suspended@example.com"),
        ("password", "SecurePass123!"),
        ("action", "login"),
    ];
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&form_data)
        .send(app)
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("Your Dravr account is suspended"),
        "a suspended account is told the agent will not answer, got: {body}"
    );
    assert!(
        !body.contains("send a message to get started"),
        "a suspended account is not told to start chatting, got: {body}"
    );
    let link = db
        .get_channel_link(tenant_id, "whatsapp", "wa-suspended")
        .await
        .unwrap()
        .expect("the link is made, as the in-chat flow makes it");
    assert_eq!(link["user_id"], user_id.to_string());
}

// ════════════════════════════════════════════════════════════════
// POST /messaging/link/auth — Sign-in of an account owing the Terms
// ════════════════════════════════════════════════════════════════

/// The sign-in form of a link page, ticked or not, naming the versions the
/// page showed.
fn sign_in_form<'a>(code: &'a str, email: &'a str, ticked: bool) -> Vec<(&'a str, &'a str)> {
    let mut form = vec![
        ("code", code),
        ("email", email),
        ("password", "SecurePass123!"),
        ("action", "login"),
        ("terms_version", TERMS_ACCEPTANCE_VERSION),
        ("privacy_version", PRIVACY_ACCEPTANCE_VERSION),
    ];
    if ticked {
        form.push(("legal_accept", "yes"));
    }
    form
}

/// An active account that owes the Terms links only once its sign-in ticks
/// the box, which is recorded from the link page in messaging (carnet#1081):
/// a link made without it would carry a chat whose every turn is refused.
#[tokio::test]
async fn test_link_auth_sign_in_owing_the_terms_requires_the_box() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let code =
        create_channel_initiated_link_state(db, tenant_id, "telegram", "tg-owing", None, false)
            .await;
    let user_id =
        create_owing_user_with_password(&resources, "owing@example.com", "SecurePass123!").await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;

    // Unticked: asked for the box, not linked, nothing recorded.
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&sign_in_form(&code, "owing@example.com", false))
        .send(MessagingRoutes::routes(resources.clone()))
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("Tick the box to agree") && body.contains(r#"name="legal_accept""#),
        "bug: an owing sign-in is asked for the box, got: {body}"
    );
    assert!(
        !body.contains("<h1>Account Linked!</h1>"),
        "bug: an owing sign-in without the box was linked, got: {body}"
    );
    assert!(
        db.get_channel_link(tenant_id, "telegram", "tg-owing")
            .await
            .unwrap()
            .is_none(),
        "bug: an owing sign-in without the box made a link"
    );
    assert!(
        receipts(&resources, user_id).await.is_empty(),
        "bug: an unticked box recorded a receipt"
    );

    // Ticked, on the same link: recorded from link_page in messaging, then linked.
    let resp = AxumTestRequest::post("/messaging/link/auth")
        .form(&sign_in_form(&code, "owing@example.com", true))
        .send(MessagingRoutes::routes(resources.clone()))
        .await;
    assert_eq!(resp.status(), 200);
    let body = resp.text();
    assert!(
        body.contains("<h1>Account Linked!</h1>"),
        "bug: an owing sign-in that ticks the box is linked, got: {body}"
    );
    let link = db
        .get_channel_link(tenant_id, "telegram", "tg-owing")
        .await
        .unwrap()
        .expect("bug: the ticked sign-in made the link");
    assert_eq!(link["user_id"], user_id.to_string());
    assert_eq!(
        receipts(&resources, user_id).await,
        vec![current_receipt(
            LegalAcceptanceSource::LinkPage,
            LegalAcceptanceSurface::Messaging,
            Some("en"),
        )],
        "bug: the sign-in's box is recorded from link_page in messaging"
    );
}

/// An account that owes nothing signs in as before: no box required, and a
/// ticked one records nothing more.
#[tokio::test]
async fn test_link_auth_sign_in_owing_nothing_needs_no_box() {
    let resources = common::create_test_server_resources().await.unwrap();
    let db: &dyn MessagingRepository = &*resources.common.repos.messaging;
    let (_owner_id, tenant_id) = seed_tenant_with_owner(&resources).await;
    let user_id =
        create_test_user_with_password(&resources, "accepted@example.com", "SecurePass123!").await;
    add_user_to_tenant(&resources, user_id, tenant_id).await;
    let seeded = receipts(&resources, user_id).await;

    for (channel_user_id, ticked) in [("tg-accepted-plain", false), ("tg-accepted-ticked", true)] {
        let code = create_channel_initiated_link_state(
            db,
            tenant_id,
            "telegram",
            channel_user_id,
            None,
            false,
        )
        .await;
        let resp = AxumTestRequest::post("/messaging/link/auth")
            .form(&sign_in_form(&code, "accepted@example.com", ticked))
            .send(MessagingRoutes::routes(resources.clone()))
            .await;
        assert_eq!(resp.status(), 200);
        let body = resp.text();
        assert!(
            body.contains("<h1>Account Linked!</h1>"),
            "bug: an account owing nothing is linked (box ticked: {ticked}), got: {body}"
        );
    }
    assert_eq!(
        receipts(&resources, user_id).await,
        seeded,
        "bug: a sign-in owing nothing recorded an acceptance"
    );
}
