// ABOUTME: carnet#1391 — every admin write through the console or pierre-cli is one row of the audit trail
// ABOUTME: Actor, route, target and outcome recorded; refusals too; reads write nothing; a deletion leaves no trace

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! On 2026-11-04 an admin removed three pre-approved emails from the
//! console and believed he had deleted users. Nothing the server kept could
//! say which: its log lines named neither the admin nor the address, and the
//! `audit_events` table had no writer. These tests drive the app the
//! composition root serves (`ProviderToolRouter::build_http_app`), so the
//! recorder is exercised where it is mounted, and assert on the rows it wrote.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use axum::extract::connect_info::MockConnectInfo;
use pierre_core::admin::models::{
    AdminPermission, CreateAdminTokenRequest, DEVICE_CLI_SERVICE_PREFIX,
};
use pierre_core::models::{Tenant, TenantId, User, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    subject_hash, AuditEventFilter, AuditEventRecord, AuditOutcome,
};
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use secrecy::ExposeSecret;
use serde_json::{json, Value};
use serial_test::serial;
use uuid::Uuid;

use crate::common::{create_test_server_resources, generate_test_token};
use crate::helpers::admin_step_up::{confirmed, server_with_passkeys};
use crate::helpers::axum_test::AxumTestRequest;
use dravr_tronc::dates::Timestamp;
use pierre_test_support::account::accept_current_terms;

/// A signed-in admin: the bearer header and the account id.
struct Admin {
    auth: String,
    user_id: Uuid,
}

/// An active account with `role`, owning a tenant, signed in.
async fn admin(resources: &Arc<ServerContext>, email: &str, role: UserRole) -> Result<Admin> {
    let mut user = User::new(
        email.to_owned(),
        bcrypt::hash("password123", 4)?,
        Some("Audit Admin".to_owned()),
    );
    user.role = role;
    user.user_status = UserStatus::Active;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await?;
    accept_current_terms(&resources.common.repos, user.id).await?;
    let tenant_id = TenantId::generate();
    resources
        .common
        .repos
        .tenants
        .create(&Tenant {
            id: tenant_id,
            name: format!("Tenant for {email}"),
            slug: format!("tenant-{tenant_id}"),
            domain: None,
            plan: "starter".to_owned(),
            owner_user_id: user_id,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        })
        .await?;
    resources
        .common
        .repos
        .users
        .update_tenant_id(user_id, tenant_id)
        .await?;
    let token = generate_test_token(resources, &user).await;
    Ok(Admin {
        auth: format!("Bearer {token}"),
        user_id,
    })
}

/// A plain active athlete with no tenant.
async fn athlete(resources: &Arc<ServerContext>, email: &str) -> Result<Uuid> {
    let mut user = User::new(email.to_owned(), bcrypt::hash("password123", 4)?, None);
    user.user_status = UserStatus::Active;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await?;
    accept_current_terms(&resources.common.repos, user.id).await?;
    Ok(user_id)
}

/// An admin `pierre-cli` device-login token acting as `admin`.
async fn cli_token(resources: &Arc<ServerContext>, admin: &Admin) -> Result<String> {
    let generated = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: format!("{DEVICE_CLI_SERVICE_PREFIX}ops@example.com"),
                service_description: None,
                permissions: None,
                expires_in_days: Some(1),
                is_super_admin: true,
                tenant_id: None,
                operator_user_id: Some(admin.user_id),
            },
            resources.auth.admin_jwt_secret.as_ref(),
            &resources.auth.jwks_manager,
        )
        .await?;
    Ok(format!("Bearer {}", generated.jwt_token.expose_secret()))
}

/// A service token carrying `ManageUsers` but not the super-admin flag,
/// bound to `tenant` when one is given: the scope a machine credential keeps.
async fn scoped_token(
    resources: &Arc<ServerContext>,
    service: &str,
    tenant: Option<TenantId>,
) -> Result<String> {
    let generated = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: service.to_owned(),
                service_description: None,
                permissions: Some(vec![AdminPermission::ManageUsers]),
                expires_in_days: Some(1),
                is_super_admin: false,
                tenant_id: tenant.map(|t| t.to_string()),
                operator_user_id: None,
            },
            resources.auth.admin_jwt_secret.as_ref(),
            &resources.auth.jwks_manager,
        )
        .await?;
    Ok(format!("Bearer {}", generated.jwt_token.expose_secret()))
}

/// The tenant `user_id` owns.
async fn tenant_of(resources: &Arc<ServerContext>, user_id: Uuid) -> Result<TenantId> {
    Ok(resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await?
        .first()
        .expect("the fixture owns a tenant")
        .id)
}

/// Every row of the trail, newest first.
async fn trail(resources: &Arc<ServerContext>) -> Result<Vec<AuditEventRecord>> {
    Ok(resources
        .common
        .repos
        .admin_audit
        .list(&AuditEventFilter::default(), 200)
        .await?)
}

#[tokio::test]
#[serial]
async fn a_console_write_is_recorded_with_its_actor_route_and_target() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = admin(&resources, "audit-console@example.com", UserRole::Admin).await?;
    let target = "invited-athlete@example.com";

    let allowed = AxumTestRequest::post("/api/admin/pre-approved-emails")
        .header("Authorization", &admin.auth)
        .json(&json!({ "email": target }))
        .send(app.clone())
        .await;
    assert_eq!(allowed.status(), 200);
    let listed = AxumTestRequest::get("/api/admin/pre-approved-emails")
        .header("Authorization", &admin.auth)
        .send(app.clone())
        .await;
    assert_eq!(listed.status(), 200);
    let removed = AxumTestRequest::delete(&format!(
        "/api/admin/pre-approved-emails/{}",
        urlencoding::encode(target)
    ))
    .header("Authorization", &admin.auth)
    .send(app.clone())
    .await;
    assert_eq!(removed.status(), 200);

    let rows = trail(&resources).await?;
    assert_eq!(
        rows.len(),
        2,
        "two writes, two rows; the read wrote none: {rows:?}"
    );
    let removal = &rows[0];
    assert_eq!(removal.action, "pre_approval.remove");
    assert_eq!(
        removal.metadata["route"], "/api/admin/pre-approved-emails/{email}",
        "the route template, never the raw URL"
    );
    assert!(
        removal.summary.contains("no account deleted"),
        "the trail says what the action did not do: {}",
        removal.summary
    );
    assert_eq!(removal.outcome, "success");
    assert_eq!(removal.source, "console");
    assert_eq!(
        removal.actor_user_id.as_deref(),
        Some(admin.user_id.to_string().as_str())
    );
    assert_eq!(
        removal.actor_email.as_deref(),
        Some("audit-console@example.com")
    );
    assert_eq!(removal.metadata["params"]["email"], target, "{removal:?}");
    assert_eq!(removal.metadata["status"], 200);
    assert!(
        removal.metadata.get("token_id").is_none(),
        "a console session's token id is the actor's own id, already on the row"
    );
    assert_eq!(rows[1].action, "pre_approval.allow");
    assert_eq!(
        rows[1].metadata["target"]["email"], target,
        "the body's address is named"
    );

    // An action key holding `_` filters by its own text, not as a wildcard.
    let filtered = AxumTestRequest::get("/api/admin/audit-events?action=pre_approval.")
        .header("Authorization", &admin.auth)
        .send(app.clone())
        .await;
    assert_eq!(filtered.status(), 200, "{}", filtered.body_text());
    let body: Value = filtered.json();
    let actions: Vec<&str> = body["data"]["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert_eq!(
        actions,
        ["pre_approval.remove", "pre_approval.allow"],
        "the prefix `pre_approval.` selects both pre-approval rows: {body}"
    );
    Ok(())
}

/// The client address stored on the newest row, which the trail's readers are
/// not served.
async fn last_recorded_address(resources: &Arc<ServerContext>) -> Result<Option<String>> {
    const LAST: &str = "SELECT ip_address FROM audit_events \
                        WHERE event_type = 'pre_approval.allow' \
                        ORDER BY timestamp DESC LIMIT 1";
    Ok(match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar(LAST).fetch_one(db.pool()).await?,
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(LAST).fetch_one(db.pool()).await?,
    })
}

/// The trail records the client the trusted proxies report, never an entry
/// the caller wrote: behind the deployed proxy the entry it appended, and
/// from an untrusted peer the peer itself (carnet#2198).
#[tokio::test]
#[serial]
async fn the_trail_records_the_address_the_proxy_reports() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let admin = admin(&resources, "audit-address@example.com", UserRole::Admin).await?;
    for (peer, forwarded, recorded) in [
        ([10, 0, 0, 7], "192.0.2.66, 203.0.113.9", "203.0.113.9"),
        ([198, 51, 100, 20], "192.0.2.66", "198.51.100.20"),
    ] {
        let app = ProviderToolRouter::build_http_app(&resources)
            .layer(MockConnectInfo(SocketAddr::from((peer, 44_300))));
        let written = AxumTestRequest::post("/api/admin/pre-approved-emails")
            .header("Authorization", &admin.auth)
            .header("x-forwarded-for", forwarded)
            .json(&json!({ "email": "invited-athlete@example.com" }))
            .send(app)
            .await;
        assert_eq!(
            written.status(),
            200,
            "test setup bug: the audited write was refused"
        );
        assert_eq!(
            last_recorded_address(&resources).await?.as_deref(),
            Some(recorded),
            "bug: the row names an address other than the client's"
        );
    }
    Ok(())
}

/// A token minted or rotated from the console names no admin and keeps
/// working after the one who made it is demoted (carnet#1574). The trail is
/// what ties it to its maker: the row's actor is the admin behind the
/// request and its target the token's id, never the token.
#[tokio::test]
#[serial]
async fn a_minted_and_a_rotated_token_are_on_the_trail_with_their_maker() -> Result<()> {
    let resources = server_with_passkeys().await;
    let app = ProviderToolRouter::build_http_app(&resources);
    let maker = admin(&resources, "token-maker@example.com", UserRole::Admin).await?;

    let mint = confirmed(
        &resources,
        &maker.auth,
        &json!({ "action": "create_token", "service_name": "nightly-export" }),
        json!({ "service_name": "nightly-export", "is_super_admin": true }),
    )
    .await;
    let minted = AxumTestRequest::post("/api/admin/tokens")
        .header("Authorization", &maker.auth)
        .json(&mint)
        .send(app.clone())
        .await;
    assert_eq!(minted.status(), 201);
    let minted: Value = minted.json();
    let token_id = minted["data"]["token_id"].as_str().expect("token id");
    let secret = minted["data"]["jwt_token"].as_str().expect("the token");

    let rotate = confirmed(
        &resources,
        &maker.auth,
        &json!({ "action": "rotate_token", "token_id": token_id }),
        json!({}),
    )
    .await;
    let rotated = AxumTestRequest::post(&format!("/api/admin/tokens/{token_id}/rotate"))
        .header("Authorization", &maker.auth)
        .json(&rotate)
        .send(app.clone())
        .await;
    assert_eq!(rotated.status(), 200);
    let rotated: Value = rotated.json();
    let new_token_id = rotated["data"]["token_id"].as_str().expect("new token id");

    let rows = trail(&resources).await?;
    let row = |action: &str| {
        rows.iter()
            .find(|row| row.action == action)
            .unwrap_or_else(|| panic!("{action} is on the trail: {rows:?}"))
    };
    let created = row("admin_token.create");
    assert_eq!(
        created.actor_user_id.as_deref(),
        Some(maker.user_id.to_string().as_str())
    );
    assert_eq!(created.metadata["target"]["token_id"], token_id);
    assert_eq!(created.metadata["target"]["service_name"], "nightly-export");
    assert_eq!(created.metadata["target"]["is_super_admin"], true);

    let replaced = row("admin_token.rotate");
    assert_eq!(
        replaced.actor_user_id.as_deref(),
        Some(maker.user_id.to_string().as_str())
    );
    assert_eq!(replaced.metadata["target"]["old_token_id"], token_id);
    assert_eq!(replaced.metadata["target"]["token_id"], new_token_id);

    for kept in &rows {
        assert!(
            !kept.metadata.to_string().contains(secret),
            "the trail never holds a token: {kept:?}"
        );
    }
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_sign_up_settings_change_records_what_it_was_and_what_it_became() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = admin(&resources, "audit-settings@example.com", UserRole::Admin).await?;

    let response = AxumTestRequest::put("/api/admin/settings/signup")
        .header("Authorization", &admin.auth)
        .json(&json!({ "daily_limit": 1000 }))
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 200);

    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.action, "settings.signup.update");
    assert_eq!(row.metadata["after"]["daily_limit"], 1000);
    assert_ne!(
        row.metadata["before"]["daily_limit"], row.metadata["after"]["daily_limit"],
        "the row must say what the limit was: {row:?}"
    );
    assert!(
        row.summary.contains("daily limit") && row.summary.contains("1000"),
        "the sentence names the change: {}",
        row.summary
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_refused_write_is_recorded_and_a_stranger_writes_nothing() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let coach = athlete(&resources, "audit-coach@example.com").await?;

    // A roster grant needs the super-admin flag: a token that holds
    // `ManageUsers` without it is a real credential, refused by the handler.
    let scoped = scoped_token(&resources, "audit-scoped", None).await?;
    let refused = AxumTestRequest::post(&format!("/admin/users/{coach}/manages-roster"))
        .header("Authorization", &scoped)
        .json(&json!({ "manages_roster": true }))
        .send(app.clone())
        .await;
    assert_eq!(refused.status(), 403);

    // No credential at all is not an admin's action.
    let stranger = AxumTestRequest::post(&format!("/api/admin/suspend-user/{coach}"))
        .json(&json!({ "reason": "probe" }))
        .send(app.clone())
        .await;
    assert_eq!(stranger.status(), 401);

    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 1, "only the refusal: {rows:?}");
    assert_eq!(rows[0].outcome, "refused");
    assert_eq!(rows[0].metadata["status"], 403);
    assert_eq!(rows[0].metadata["params"]["user_id"], coach.to_string());

    let refused_only = resources
        .common
        .repos
        .admin_audit
        .list(
            &AuditEventFilter {
                outcome: Some(AuditOutcome::Success),
                ..AuditEventFilter::default()
            },
            50,
        )
        .await?;
    assert!(refused_only.is_empty(), "the outcome filter narrows");
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_deleted_account_leaves_no_trace_in_the_trail() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = admin(&resources, "audit-super@example.com", UserRole::Admin).await?;
    let email = "leaving-athlete@example.com";
    let leaving = athlete(&resources, email).await?;

    // An earlier action that names the account, by id and by email.
    let suspended = AxumTestRequest::post(&format!("/api/admin/suspend-user/{leaving}"))
        .header("Authorization", &admin.auth)
        .json(&json!({ "reason": "asked to leave" }))
        .send(app.clone())
        .await;
    assert_eq!(suspended.status(), 200);
    let allowed = AxumTestRequest::post("/api/admin/pre-approved-emails")
        .header("Authorization", &admin.auth)
        .json(&json!({ "email": email }))
        .send(app.clone())
        .await;
    assert_eq!(allowed.status(), 200);
    // Another address that contains the leaving one: its row is not about
    // the deleted account and must survive the deletion.
    let bystander = "also-leaving-athlete@example.com";
    let allowed = AxumTestRequest::post("/api/admin/pre-approved-emails")
        .header("Authorization", &admin.auth)
        .json(&json!({ "email": bystander }))
        .send(app.clone())
        .await;
    assert_eq!(allowed.status(), 200);
    assert_eq!(trail(&resources).await?.len(), 3);

    let deleted = AxumTestRequest::delete(&format!("/admin/users/{leaving}"))
        .header("Authorization", &cli_token(&resources, &admin).await?)
        .json(&json!({ "reason": "account closure" }))
        .send(app.clone())
        .await;
    assert_eq!(deleted.status(), 200, "{:?}", deleted.json::<Value>());

    let rows = trail(&resources).await?;
    assert_eq!(
        rows.len(),
        2,
        "the deletion's own row and the bystander's are left: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(row.action, "user.delete");
    assert_eq!(row.source, "cli");
    assert_eq!(row.outcome, "success");
    assert!(row.metadata["target"]["receipt_id"].is_string(), "{row:?}");
    assert_eq!(
        row.metadata["target"]["subject_hash"],
        subject_hash(leaving),
        "the row carries the subject hash the tombstones carry: {row:?}"
    );
    assert_eq!(
        rows[1].metadata["target"]["email"], bystander,
        "a row about another address survives: {rows:?}"
    );
    let text = serde_json::to_string(row)?;
    assert!(
        !text.contains(&leaving.to_string()) && !text.contains(email),
        "the deletion's row may not name the deleted account: {text}"
    );
    let text = serde_json::to_string(&rows)?;
    assert!(
        !text.contains(&leaving.to_string()) && !text.contains(&format!("\"{email}\"")),
        "nothing in the trail may name the deleted account: {text}"
    );
    Ok(())
}

/// An admin reads every tenant's rows. A token bound to one tenant reads that
/// tenant's rows alone, and an account that is not an admin reads none.
#[tokio::test]
#[serial]
async fn a_scoped_token_reads_only_its_own_tenant_and_an_admin_reads_all() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let writer = admin(&resources, "audit-tenant-a@example.com", UserRole::Admin).await?;
    let other = admin(&resources, "audit-tenant-b@example.com", UserRole::User).await?;
    let platform = admin(&resources, "audit-platform@example.com", UserRole::Admin).await?;
    let own_tenant = scoped_token(
        &resources,
        "audit-tenant-a-token",
        Some(tenant_of(&resources, writer.user_id).await?),
    )
    .await?;
    let other_tenant = scoped_token(
        &resources,
        "audit-tenant-b-token",
        Some(tenant_of(&resources, other.user_id).await?),
    )
    .await?;

    let allowed = AxumTestRequest::post("/api/admin/pre-approved-emails")
        .header("Authorization", &writer.auth)
        .json(&json!({ "email": "tenant-a-invite@example.com" }))
        .send(app.clone())
        .await;
    assert_eq!(allowed.status(), 200);

    let read = |path: &'static str, auth: String| {
        let app = app.clone();
        async move {
            let response = AxumTestRequest::get(path)
                .header("Authorization", &auth)
                .send(app)
                .await;
            assert_eq!(response.status(), 200, "{}", response.body_text());
            let body: Value = response.json();
            body["data"]["events"].as_array().expect("events").len()
        }
    };
    assert_eq!(
        read("/admin/audit-events", own_tenant).await,
        1,
        "a token bound to the writer's tenant sees its row"
    );
    assert_eq!(
        read("/admin/audit-events", other_tenant).await,
        0,
        "a token bound to another tenant must not read this tenant's trail"
    );
    assert_eq!(
        read("/api/admin/audit-events", platform.auth.clone()).await,
        1,
        "an admin reads every tenant's rows"
    );

    let refused = AxumTestRequest::get("/api/admin/audit-events")
        .header("Authorization", &other.auth)
        .send(app.clone())
        .await;
    assert_eq!(
        refused.status(),
        403,
        "the owner of another tenant, who is not an admin, reads no trail"
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn the_console_reads_the_trail_newest_first() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = admin(&resources, "audit-reader@example.com", UserRole::Admin).await?;
    for email in ["first@example.com", "second@example.com"] {
        let response = AxumTestRequest::post("/api/admin/pre-approved-emails")
            .header("Authorization", &admin.auth)
            .json(&json!({ "email": email }))
            .send(app.clone())
            .await;
        assert_eq!(response.status(), 200);
    }

    let response = AxumTestRequest::get("/api/admin/audit-events?limit=1")
        .header("Authorization", &admin.auth)
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 200);
    let body: Value = response.json();
    let events = body["data"]["events"].as_array().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["actor_email"], "audit-reader@example.com");
    let next = body["data"]["next_before"]
        .as_str()
        .expect("a full page has a cursor");

    let older = AxumTestRequest::get(&format!(
        "/api/admin/audit-events?limit=5&before={}",
        urlencoding::encode(next)
    ))
    .header("Authorization", &admin.auth)
    .send(app.clone())
    .await;
    let body: Value = older.json();
    let events = body["data"]["events"].as_array().expect("events");
    assert_eq!(
        events.len(),
        1,
        "the cursor pages past the first row: {body}"
    );
    assert!(body["data"]["next_before"].is_null());
    Ok(())
}

/// `pierre-cli config` validates its admin token inside the config handler,
/// not in a layer: the recorder resolves that token itself.
#[tokio::test]
#[serial]
async fn a_cli_config_write_is_recorded_as_its_admin() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = admin(&resources, "audit-config@example.com", UserRole::Admin).await?;
    let athlete_id = athlete(&resources, "config-target@example.com").await?;

    let response = AxumTestRequest::put(&format!("/api/admin/config?user_id={athlete_id}"))
        .header("authorization", &cli_token(&resources, &admin).await?)
        .json(&json!({
            "parameters": { "usage_quotas.max_active_conversations": 0 },
            "reason": "admin_audit_trail_test",
        }))
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 200, "{}", response.body_text());

    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].action, "PUT /api/admin/config");
    assert_eq!(rows[0].source, "cli");
    assert_eq!(
        rows[0].actor_user_id.as_deref(),
        Some(admin.user_id.to_string().as_str())
    );
    Ok(())
}

/// `admin_config_audit` rows name an account and block its deletion, so nothing about
/// a Guardian write may land there.
async fn config_audit_row_count(resources: &Arc<ServerContext>) -> Result<i64> {
    const COUNT: &str = "SELECT COUNT(*) FROM admin_config_audit";
    Ok(match resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => sqlx::query_scalar(COUNT).fetch_one(db.pool()).await?,
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => sqlx::query_scalar(COUNT).fetch_one(db.pool()).await?,
    })
}

/// A service token: super-admin, so it reaches every tenant as the global
/// Guardian policy asks, with every permission the Guardian routes ask, and no
/// admin behind it.
async fn service_token(resources: &Arc<ServerContext>) -> Result<String> {
    let generated = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: "guardian-canary".to_owned(),
                service_description: None,
                permissions: Some(vec![
                    AdminPermission::ViewConfiguration,
                    AdminPermission::ManageConfiguration,
                ]),
                expires_in_days: Some(1),
                is_super_admin: true,
                tenant_id: None,
                operator_user_id: None,
            },
            resources.auth.admin_jwt_secret.as_ref(),
            &resources.auth.jwks_manager,
        )
        .await?;
    Ok(format!("Bearer {}", generated.jwt_token.expose_secret()))
}

/// carnet#1400, carnet#1414: `audit_events` is the one trail of a Guardian save.
#[tokio::test]
#[serial]
async fn a_guardian_save_and_its_refusal_are_each_one_row_of_the_one_trail() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = admin(&resources, "audit-guardian@example.com", UserRole::Admin).await?;
    let device_login = cli_token(&resources, &admin).await?;

    let saved = AxumTestRequest::put("/admin/settings/guardian")
        .header("Authorization", &device_login)
        .json(&json!({ "max_writes_per_turn": 12, "expected_updated_at": null }))
        .send(app.clone())
        .await;
    assert_eq!(saved.status(), 200, "{}", saved.body_text());
    let saved: Value = saved.json();

    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 1, "exactly one row: {rows:?}");
    assert_eq!(rows[0].action, "guardian.config.update");
    assert_eq!(rows[0].outcome, "success");
    assert_eq!(
        rows[0].actor_user_id.as_deref(),
        Some(admin.user_id.to_string().as_str())
    );
    assert_eq!(rows[0].metadata["before"], Value::Null);
    assert_eq!(rows[0].metadata["after"]["max_writes_per_turn"], 12);

    let moved = AxumTestRequest::put("/admin/settings/guardian")
        .header("Authorization", &device_login)
        .json(&json!({ "max_writes_per_turn": 13, "expected_updated_at": saved["updated_at"] }))
        .send(app.clone())
        .await;
    assert_eq!(moved.status(), 200, "{}", moved.body_text());
    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].metadata["before"]["max_writes_per_turn"], 12);
    assert_eq!(rows[0].metadata["after"]["max_writes_per_turn"], 13);
    assert!(
        rows[0].summary.contains("max_writes_per_turn: 12 → 13"),
        "the sentence names the change: {}",
        rows[0].summary
    );

    // The base it names is the first save's, which the second replaced.
    let stale = AxumTestRequest::put("/admin/settings/guardian")
        .header("Authorization", &device_login)
        .json(&json!({ "max_writes_per_turn": 14, "expected_updated_at": saved["updated_at"] }))
        .send(app.clone())
        .await;
    assert_eq!(stale.status(), 409);
    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].action, "guardian.config.update");
    assert_eq!(rows[0].outcome, "refused");
    assert_eq!(rows[0].metadata["status"], 409);
    assert!(rows[0].metadata.get("after").is_none(), "nothing landed");

    // A document the validator refuses is on the same trail, not under the route.
    let invalid = AxumTestRequest::put("/admin/settings/guardian")
        .header("Authorization", &device_login)
        .json(&json!({ "max_writes_per_turn": 0, "expected_updated_at": saved["updated_at"] }))
        .send(app.clone())
        .await;
    assert_eq!(invalid.status(), 400, "{}", invalid.body_text());
    assert!(
        invalid.body_text().contains("max_writes_per_turn"),
        "the validator's reason reaches the client: {}",
        invalid.body_text()
    );
    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[0].action, "guardian.config.update");
    assert_eq!(rows[0].outcome, "refused");
    assert_eq!(rows[0].metadata["status"], 400);
    assert!(rows[0].metadata.get("after").is_none(), "nothing landed");

    assert_eq!(
        config_audit_row_count(&resources).await?,
        0,
        "the second trail is gone"
    );

    // Both clients read it here, with the prefix each one filters on.
    let read = AxumTestRequest::get("/api/admin/audit-events?action=guardian.config&limit=3")
        .header("Authorization", &admin.auth)
        .send(app.clone())
        .await;
    assert_eq!(read.status(), 200);
    let read: Value = read.json();
    assert_eq!(read["data"]["events"][0]["outcome"], "refused");
    assert_eq!(read["data"]["events"][0]["metadata"]["status"], 400);
    assert_eq!(read["data"]["events"][1]["metadata"]["status"], 409);
    assert_eq!(
        read["data"]["events"][2]["metadata"]["after"]["max_writes_per_turn"],
        13
    );
    Ok(())
}

/// A token with no admin acts again, and its row says which token it was.
#[tokio::test]
#[serial]
async fn a_service_token_guardian_write_names_the_token() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let service = service_token(&resources).await?;

    let saved = AxumTestRequest::put("/admin/settings/guardian")
        .header("Authorization", &service)
        .json(&json!({ "max_writes_per_turn": 12, "expected_updated_at": null }))
        .send(app.clone())
        .await;
    assert_eq!(saved.status(), 200, "{}", saved.body_text());

    let rows = trail(&resources).await?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].action, "guardian.config.update");
    assert_eq!(rows[0].source, "service");
    assert_eq!(rows[0].actor_user_id, None);
    assert_eq!(rows[0].metadata["service"], "guardian-canary");
    assert!(rows[0].metadata["token_id"].is_string());
    Ok(())
}
