// ABOUTME: carnet#2026 — cohort membership over the admin API the composition root serves: set, unset, list, backfill, audit
// ABOUTME: The end comes from the admin, "none", or cohort.alpha.default_until in admin config; only a super-admin writes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! An admin designates alpha testers with `pierre-cli user cohort set` (and,
//! later, the console), which reach `POST /admin/users/{id}/cohorts/{cohort}`.
//! These tests drive the app `ProviderToolRouter::build_http_app` serves, so
//! the routes are exercised on both mounts with the admin configuration and
//! the audit recorder the composition root wires, and they assert on the rows
//! each call wrote.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_config::admin_types::{ConfigScope, UpdateConfigRequest, UpdateConfigResponse};
use pierre_config::cohorts::ALPHA_DEFAULT_UNTIL_KEY;
use pierre_core::admin::models::{
    AdminPermission, CreateAdminTokenRequest, DEVICE_CLI_SERVICE_PREFIX,
};
use pierre_core::models::{until_from_date, User, UserCohort, UserCohortGrant, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_database::repositories::AuditEventFilter;
use pierre_mcp_server::config::admin::UpdateConfigContext;
use pierre_mcp_server::mcp::multitenant::ProviderToolRouter;
use pierre_mcp_server::mcp::resources::ServerContext;
use secrecy::ExposeSecret;
use serde_json::{json, Value};
use serial_test::serial;
use uuid::Uuid;

use crate::admin_token_routes_test::session;
use crate::common::create_test_server_resources;
use crate::helpers::axum_test::AxumTestRequest;

/// An active account with `role`.
async fn account(resources: &Arc<ServerContext>, email: &str, role: UserRole) -> Result<Uuid> {
    let mut user = User::new(email.to_owned(), bcrypt::hash("password123", 4)?, None);
    user.role = role;
    user.user_status = UserStatus::Active;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await?;
    Ok(user_id)
}

/// A plain active account to put in a cohort.
async fn athlete(resources: &Arc<ServerContext>, email: &str) -> Result<Uuid> {
    account(resources, email, UserRole::User).await
}

/// The active admin account a device-login token acts as: the token is
/// refused once its admin is no longer one.
async fn admin_account(resources: &Arc<ServerContext>, email: &str) -> Result<Uuid> {
    account(resources, email, UserRole::Admin).await
}

/// A super-admin `pierre-cli` device-login token acting as the account
/// `admin_id`: what `pierre-cli user cohort` sends.
async fn cli_token(resources: &Arc<ServerContext>, admin_id: Uuid) -> Result<String> {
    let generated = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: format!("{DEVICE_CLI_SERVICE_PREFIX}cohort-ops@example.com"),
                service_description: None,
                permissions: None,
                expires_in_days: Some(1),
                is_super_admin: true,
                tenant_id: None,
                operator_user_id: Some(admin_id),
            },
            resources.auth.admin_jwt_secret.as_ref(),
            &resources.auth.jwks_manager,
        )
        .await?;
    Ok(format!("Bearer {}", generated.jwt_token.expose_secret()))
}

/// A service token holding `ManageUsers` but not the super-admin flag.
async fn scoped_token(resources: &Arc<ServerContext>) -> Result<String> {
    let generated = resources
        .common
        .repos
        .admin
        .create_token(
            &CreateAdminTokenRequest {
                service_name: "cohort-scoped".to_owned(),
                service_description: None,
                permissions: Some(vec![AdminPermission::ManageUsers]),
                expires_in_days: Some(1),
                is_super_admin: false,
                tenant_id: None,
                operator_user_id: None,
            },
            resources.auth.admin_jwt_secret.as_ref(),
            &resources.auth.jwks_manager,
        )
        .await?;
    Ok(format!("Bearer {}", generated.jwt_token.expose_secret()))
}

/// An account created and last seen at the two instants, in `status`: the
/// segment a backfill reads is `users.last_active` and `users.created_at`.
async fn aged_account(
    resources: &Arc<ServerContext>,
    email: &str,
    created_at: &str,
    last_active: &str,
    status: UserStatus,
) -> Result<Uuid> {
    let mut user = User::new(email.to_owned(), bcrypt::hash("password123", 4)?, None);
    user.user_status = status;
    user.created_at = created_at.parse()?;
    user.last_active = last_active.parse()?;
    let user_id = user.id;
    resources.common.repos.users.create(&user).await?;
    Ok(user_id)
}

/// `POST /admin/cohorts/alpha/backfill` with `body` as `auth`; the status
/// and the body.
async fn backfill_alpha(app: &axum::Router, auth: &str, body: Value) -> (u16, Value) {
    let response = AxumTestRequest::post("/admin/cohorts/alpha/backfill")
        .header("Authorization", auth)
        .json(&body)
        .send(app.clone())
        .await;
    let status = response.status();
    let body = serde_json::from_str(&response.body_text())
        .unwrap_or_else(|_| Value::String(response.body_text()));
    (status, body)
}

/// The account's alpha membership as stored, ended or not.
async fn alpha_row(
    resources: &Arc<ServerContext>,
    user_id: Uuid,
) -> Result<Option<UserCohortGrant>> {
    Ok(resources
        .common
        .repos
        .user_cohorts
        .list_for_user(user_id)
        .await?
        .into_iter()
        .find(|grant| grant.cohort == UserCohort::Alpha))
}

/// The stored end of a membership whose last day is `year-month-day`.
fn end_of(year: i32, month: u32, day: u32) -> Timestamp {
    until_from_date(CivilDate::from_ymd(year, month, day).unwrap()).unwrap()
}

/// Write `cohort.alpha.default_until` system-wide through the service
/// `pierre-cli config set` reaches.
async fn set_default_until(
    resources: &Arc<ServerContext>,
    admin_id: Uuid,
    value: &str,
) -> Result<UpdateConfigResponse> {
    let parameters: HashMap<String, Value> =
        HashMap::from([(ALPHA_DEFAULT_UNTIL_KEY.to_owned(), json!(value))]);
    let admin_id = admin_id.to_string();
    Ok(resources
        .agent
        .admin_config
        .as_ref()
        .expect("the test server wires admin config")
        .update_config(
            &UpdateConfigRequest {
                parameters,
                reason: Some("carnet#2026 test".to_owned()),
            },
            UpdateConfigContext {
                admin_user_id: &admin_id,
                admin_email: "cohort-admin@example.com",
                scope: ConfigScope::Global,
                ip_address: None,
                user_agent: None,
            },
        )
        .await?)
}

/// `POST …/cohorts/alpha` with `body` as `auth`; the status and the body.
async fn set_alpha(app: &axum::Router, auth: &str, user_id: Uuid, body: Value) -> (u16, Value) {
    let response = AxumTestRequest::post(&format!("/admin/users/{user_id}/cohorts/alpha"))
        .header("Authorization", auth)
        .json(&body)
        .send(app.clone())
        .await;
    let status = response.status();
    // A refusal's body is read as text, so a non-JSON one still reports.
    let body = serde_json::from_str(&response.body_text())
        .unwrap_or_else(|_| Value::String(response.body_text()));
    (status, body)
}

#[tokio::test]
#[serial]
async fn a_super_admin_sets_lists_and_unsets_an_alpha_membership() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-admin@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let member = athlete(&resources, "alpha-tester@example.com").await?;

    let (status, body) = set_alpha(
        &app,
        &auth,
        member,
        json!({ "until": "2099-12-31", "note": "beta list" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["until"], "2099-12-31", "{body}");
    assert_eq!(body["data"]["active"], true, "{body}");
    assert_eq!(body["data"]["email"], "alpha-tester@example.com", "{body}");

    let row = alpha_row(&resources, member)
        .await?
        .expect("the membership is stored");
    assert_eq!(
        row.until_at,
        Some(end_of(2099, 12, 31)),
        "2099-12-31 holds through the whole day in Montreal"
    );
    assert_eq!(row.granted_by, Some(admin_id), "the admin behind the token");
    assert_eq!(row.note.as_deref(), Some("beta list"));

    let listed = AxumTestRequest::get("/admin/cohorts/alpha")
        .header("Authorization", &auth)
        .send(app.clone())
        .await;
    assert_eq!(listed.status(), 200);
    let listed: Value = listed.json();
    assert_eq!(listed["data"]["total"], 1, "{listed}");
    assert_eq!(listed["data"]["active"], 1, "{listed}");
    assert_eq!(
        listed["data"]["members"][0]["user_id"],
        member.to_string(),
        "{listed}"
    );
    assert_eq!(listed["data"]["members"][0]["until"], "2099-12-31");

    let removed = AxumTestRequest::delete(&format!("/admin/users/{member}/cohorts/alpha"))
        .header("Authorization", &auth)
        .send(app.clone())
        .await;
    assert_eq!(removed.status(), 200);
    let removed: Value = removed.json();
    assert_eq!(removed["data"]["removed"], true, "{removed}");
    assert!(alpha_row(&resources, member).await?.is_none());

    let again = AxumTestRequest::delete(&format!("/admin/users/{member}/cohorts/alpha"))
        .header("Authorization", &auth)
        .send(app.clone())
        .await;
    assert_eq!(
        again.status(),
        200,
        "removing an absent membership is no error"
    );
    let again: Value = again.json();
    assert_eq!(again["data"]["removed"], false, "{again}");
    Ok(())
}

#[tokio::test]
#[serial]
async fn no_until_takes_the_configured_default_and_none_means_no_end() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-config-admin@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let member = athlete(&resources, "alpha-default@example.com").await?;

    // Unset, the parameter is the end of the alpha window.
    let (status, body) = set_alpha(&app, &auth, member, json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        alpha_row(&resources, member).await?.unwrap().until_at,
        Some(end_of(2027, 1, 31)),
        "no until and no override: the compiled default, 2027-01-31"
    );

    // An admin moves the default; the next grant naming no end takes it.
    let response = set_default_until(&resources, admin_id, "2027-03-15").await?;
    assert!(response.success, "{:?}", response.validation_errors);
    let (status, body) = set_alpha(&app, &auth, member, json!({ "until": null })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["until"], "2027-03-15", "{body}");
    assert_eq!(
        alpha_row(&resources, member).await?.unwrap().until_at,
        Some(end_of(2027, 3, 15))
    );

    // `none` is a membership with no end.
    let (status, body) = set_alpha(&app, &auth, member, json!({ "until": "none" })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["until"], Value::Null, "{body}");
    assert_eq!(alpha_row(&resources, member).await?.unwrap().until_at, None);

    // The default itself may be `none`, and refuses text that is neither.
    let response = set_default_until(&resources, admin_id, "none").await?;
    assert!(response.success, "{:?}", response.validation_errors);
    let (status, _) = set_alpha(&app, &auth, member, json!({ "until": "2027-02-01" })).await;
    assert_eq!(status, 200);
    let (status, _) = set_alpha(&app, &auth, member, json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(
        alpha_row(&resources, member).await?.unwrap().until_at,
        None,
        "a default of none gives no end"
    );
    let response = set_default_until(&resources, admin_id, "end of January").await?;
    assert!(
        !response.success,
        "a default that is neither a date nor none must be refused"
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_second_grant_moves_the_end_and_keeps_the_first_grant_time() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-regrant-admin@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let member = athlete(&resources, "alpha-regrant@example.com").await?;

    let (status, _) = set_alpha(&app, &auth, member, json!({ "until": "2027-01-31" })).await;
    assert_eq!(status, 200);
    let first = alpha_row(&resources, member).await?.unwrap();

    let (status, _) = set_alpha(
        &app,
        &auth,
        member,
        json!({ "until": "2027-02-14", "note": "extended" }),
    )
    .await;
    assert_eq!(status, 200);
    let second = alpha_row(&resources, member).await?.unwrap();
    assert_eq!(
        second.granted_at, first.granted_at,
        "the first grant's time stays"
    );
    assert_eq!(second.until_at, Some(end_of(2027, 2, 14)));
    assert_eq!(second.note.as_deref(), Some("extended"));
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_token_without_the_super_admin_flag_is_refused_and_writes_nothing() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let member = athlete(&resources, "alpha-refused@example.com").await?;
    let scoped = scoped_token(&resources).await?;

    let (status, body) = set_alpha(&app, &scoped, member, json!({})).await;
    assert_eq!(status, 403, "ManageUsers is not enough: {body}");
    assert!(
        alpha_row(&resources, member).await?.is_none(),
        "nothing written"
    );

    let response = AxumTestRequest::delete(&format!("/admin/users/{member}/cohorts/alpha"))
        .header("Authorization", &scoped)
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 403);
    let response = AxumTestRequest::get("/admin/cohorts/alpha")
        .header("Authorization", &scoped)
        .send(app.clone())
        .await;
    assert_eq!(
        response.status(),
        403,
        "the member list is super-admin only too"
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn an_unknown_cohort_a_bad_date_or_a_missing_account_is_refused() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-refusal-admin@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let member = athlete(&resources, "alpha-bad-input@example.com").await?;

    let response = AxumTestRequest::post(&format!("/admin/users/{member}/cohorts/beta"))
        .header("Authorization", &auth)
        .json(&json!({}))
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 400, "no cohort is named beta");

    let (status, body) = set_alpha(&app, &auth, member, json!({ "until": "31/01/2027" })).await;
    assert_eq!(status, 400, "{body}");
    assert!(
        alpha_row(&resources, member).await?.is_none(),
        "nothing written"
    );

    let (status, body) = set_alpha(&app, &auth, Uuid::new_v4(), json!({})).await;
    assert_eq!(status, 404, "no such account: {body}");
    Ok(())
}

#[tokio::test]
#[serial]
async fn the_console_mount_serves_the_same_routes_to_an_admin_session() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin = session(&resources, "cohort-console@example.com", UserRole::Admin).await?;
    let member = athlete(&resources, "alpha-console@example.com").await?;

    let response = AxumTestRequest::post(&format!("/api/admin/users/{member}/cohorts/alpha"))
        .header("Authorization", &admin)
        .json(&json!({ "until": "2027-01-15" }))
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        alpha_row(&resources, member).await?.unwrap().until_at,
        Some(end_of(2027, 1, 15))
    );

    let listed = AxumTestRequest::get("/api/admin/cohorts/alpha")
        .header("Authorization", &admin)
        .send(app.clone())
        .await;
    assert_eq!(listed.status(), 200);
    let listed: Value = listed.json();
    assert_eq!(listed["data"]["total"], 1, "{listed}");

    let removed = AxumTestRequest::delete(&format!("/api/admin/users/{member}/cohorts/alpha"))
        .header("Authorization", &admin)
        .send(app.clone())
        .await;
    assert_eq!(removed.status(), 200);
    assert!(alpha_row(&resources, member).await?.is_none());
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_grant_and_a_removal_are_each_one_row_of_the_audit_trail() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-audit-admin@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let member = athlete(&resources, "alpha-audited@example.com").await?;

    let (status, _) = set_alpha(&app, &auth, member, json!({ "until": "2027-01-31" })).await;
    assert_eq!(status, 200);
    let response = AxumTestRequest::delete(&format!("/admin/users/{member}/cohorts/alpha"))
        .header("Authorization", &auth)
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 200);

    let rows = resources
        .common
        .repos
        .admin_audit
        .list(
            &AuditEventFilter {
                action_prefix: Some("user.cohort.".to_owned()),
                ..AuditEventFilter::default()
            },
            50,
        )
        .await?;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let set = rows
        .iter()
        .find(|row| row.action == "user.cohort.set")
        .expect("the grant is on the trail");
    assert!(
        set.summary.contains("alpha-audited@example.com") && set.summary.contains("2027-01-31"),
        "the sentence names the account and the end: {}",
        set.summary
    );
    assert_eq!(set.metadata["before"], Value::Null, "{set:?}");
    assert_eq!(set.metadata["after"]["until"], "2027-01-31", "{set:?}");
    assert_eq!(
        set.actor_user_id.as_deref(),
        Some(admin_id.to_string().as_str())
    );
    assert!(
        rows.iter().any(|row| row.action == "user.cohort.unset"),
        "the removal is on the trail: {rows:?}"
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_backfill_dry_run_counts_the_segment_then_the_run_writes_it_once() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-admin@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;

    let seen = "2026-10-01T12:00:00Z";
    let old = "2026-03-01T12:00:00Z";
    let fresh = aged_account(
        &resources,
        "bf-fresh@example.com",
        old,
        seen,
        UserStatus::Active,
    )
    .await?;
    let stale = aged_account(
        &resources,
        "bf-stale@example.com",
        old,
        "2026-08-01T12:00:00Z",
        UserStatus::Active,
    )
    .await?;
    let suspended = aged_account(
        &resources,
        "bf-suspended@example.com",
        old,
        seen,
        UserStatus::Suspended,
    )
    .await?;
    let late = aged_account(
        &resources,
        "bf-late@example.com",
        "2026-11-20T12:00:00Z",
        "2026-11-21T12:00:00Z",
        UserStatus::Active,
    )
    .await?;
    let member = aged_account(
        &resources,
        "bf-member@example.com",
        old,
        seen,
        UserStatus::Active,
    )
    .await?;
    let (status, body) = set_alpha(
        &app,
        &auth,
        member,
        json!({ "until": "2099-12-31", "note": "hand-picked" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let segment = json!({
        "until": "2027-01-31",
        "active_since": "2026-09-01",
        "created_before": "2026-11-15",
        "dry_run": true,
    });
    let (status, body) = backfill_alpha(&app, &auth, segment.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"]["eligible"], 2,
        "fresh and the existing member; not stale, suspended or late: {body}"
    );
    assert_eq!(body["data"]["already_members"], 1, "{body}");
    assert_eq!(body["data"]["would_grant"], 1, "{body}");
    assert_eq!(body["data"]["granted"], Value::Null, "{body}");
    assert_eq!(body["data"]["pending"], 0, "Active accounts only: {body}");
    assert!(
        alpha_row(&resources, fresh).await?.is_none(),
        "a dry run writes nothing"
    );

    let mut run = segment;
    run["dry_run"] = json!(false);
    let (status, body) = backfill_alpha(&app, &auth, run.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["granted"], 1, "{body}");
    assert_eq!(body["data"]["until"], "2027-01-31", "{body}");

    let granted = alpha_row(&resources, fresh)
        .await?
        .expect("the active account is backfilled");
    assert_eq!(granted.until_at, Some(end_of(2027, 1, 31)));
    assert_eq!(
        granted.granted_by,
        Some(admin_id),
        "the admin behind the token"
    );
    assert_eq!(
        granted.note.as_deref(),
        Some("backfill: active since 2026-09-01, created before 2026-11-15")
    );
    for (who, id) in [("stale", stale), ("suspended", suspended), ("late", late)] {
        assert!(
            alpha_row(&resources, id).await?.is_none(),
            "the {who} account is outside the segment"
        );
    }
    let kept = alpha_row(&resources, member).await?.unwrap();
    assert_eq!(
        kept.until_at,
        Some(end_of(2099, 12, 31)),
        "a backfill never moves an end an admin set"
    );
    assert_eq!(kept.note.as_deref(), Some("hand-picked"));

    let (status, body) = backfill_alpha(&app, &auth, run).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"]["granted"], 0,
        "a re-run writes nothing: {body}"
    );
    assert_eq!(body["data"]["already_members"], 2, "{body}");

    let rows = resources
        .common
        .repos
        .admin_audit
        .list(
            &AuditEventFilter {
                action_prefix: Some("user.cohort.backfill".to_owned()),
                ..AuditEventFilter::default()
            },
            50,
        )
        .await?;
    assert_eq!(
        rows.iter()
            .filter(|row| row.action == "user.cohort.backfill")
            .count(),
        2,
        "each real run is on the trail: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.action == "user.cohort.backfill.dry_run"),
        "the dry run is on the trail as one: {rows:?}"
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_backfill_without_created_before_takes_every_recently_active_account() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-open@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let recent = aged_account(
        &resources,
        "bf-recent@example.com",
        "2026-11-20T12:00:00Z",
        "2026-11-21T12:00:00Z",
        UserStatus::Active,
    )
    .await?;
    let pending = aged_account(
        &resources,
        "bf-pending@example.com",
        "2026-11-20T12:00:00Z",
        "2026-11-21T12:00:00Z",
        UserStatus::Pending,
    )
    .await?;

    let (status, body) = backfill_alpha(
        &app,
        &auth,
        json!({ "until": "none", "active_since": "2026-09-01" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let row = alpha_row(&resources, recent)
        .await?
        .expect("no created_before: a recent account is in the segment");
    assert_eq!(row.until_at, None, "until none: no end");
    assert_eq!(
        row.note.as_deref(),
        Some("backfill: active since 2026-09-01")
    );
    assert!(
        alpha_row(&resources, pending).await?.is_none(),
        "an account never let in is not an alpha tester"
    );
    Ok(())
}

/// The accounts a pending-included backfill reads: the segment is active
/// since 2026-09-01 and created before 2026-11-15, so `active` and `pending`
/// are in it; `late` (a Pending account created after the day), `stale` (a
/// Pending account last seen before the day) and `suspended` are not.
struct PendingSegment {
    active: Uuid,
    pending: Uuid,
    late: Uuid,
    stale: Uuid,
    suspended: Uuid,
}

/// Seed the accounts of [`PendingSegment`], each address prefixed by `tag`.
async fn pending_segment(resources: &Arc<ServerContext>, tag: &str) -> Result<PendingSegment> {
    let seen = "2026-10-01T12:00:00Z";
    let old = "2026-03-01T12:00:00Z";
    Ok(PendingSegment {
        active: aged_account(
            resources,
            &format!("{tag}-active@example.com"),
            old,
            seen,
            UserStatus::Active,
        )
        .await?,
        pending: aged_account(
            resources,
            &format!("{tag}-pending@example.com"),
            old,
            seen,
            UserStatus::Pending,
        )
        .await?,
        late: aged_account(
            resources,
            &format!("{tag}-late@example.com"),
            "2026-11-20T12:00:00Z",
            "2026-11-21T12:00:00Z",
            UserStatus::Pending,
        )
        .await?,
        stale: aged_account(
            resources,
            &format!("{tag}-stale@example.com"),
            old,
            "2026-08-01T12:00:00Z",
            UserStatus::Pending,
        )
        .await?,
        suspended: aged_account(
            resources,
            &format!("{tag}-suspended@example.com"),
            old,
            seen,
            UserStatus::Suspended,
        )
        .await?,
    })
}

#[tokio::test]
#[serial]
async fn a_backfill_with_pending_included_grants_pending_accounts_and_never_suspended_ones(
) -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-pending@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let accounts = pending_segment(&resources, "bfp").await?;

    let segment = json!({
        "until": "2027-01-31",
        "active_since": "2026-09-01",
        "created_before": "2026-11-15",
        "include_pending": true,
        "dry_run": true,
    });
    let (status, body) = backfill_alpha(&app, &auth, segment.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"]["eligible"], 2,
        "the active and the pending account; not late, stale or suspended: {body}"
    );
    assert_eq!(body["data"]["pending"], 1, "{body}");
    assert_eq!(body["data"]["include_pending"], true, "{body}");
    assert_eq!(body["data"]["would_grant"], 2, "{body}");
    assert_eq!(body["data"]["granted"], Value::Null, "{body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("pending included")),
        "the sentence says pending accounts were included: {body}"
    );
    assert!(
        alpha_row(&resources, accounts.pending).await?.is_none(),
        "a dry run writes nothing"
    );

    let mut run = segment;
    run["dry_run"] = json!(false);
    let (status, body) = backfill_alpha(&app, &auth, run.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["granted"], 2, "{body}");
    assert_eq!(body["data"]["pending"], 1, "{body}");
    assert_eq!(body["data"]["include_pending"], true, "{body}");
    for (who, id) in [("active", accounts.active), ("pending", accounts.pending)] {
        let row = alpha_row(&resources, id)
            .await?
            .unwrap_or_else(|| panic!("the {who} account is backfilled"));
        assert_eq!(row.until_at, Some(end_of(2027, 1, 31)), "{who}");
        assert_eq!(
            row.note.as_deref(),
            Some("backfill: active since 2026-09-01, created before 2026-11-15, pending included"),
            "{who}"
        );
    }
    for (who, id) in [
        ("late", accounts.late),
        ("stale", accounts.stale),
        ("suspended", accounts.suspended),
    ] {
        assert!(
            alpha_row(&resources, id).await?.is_none(),
            "the {who} account is outside the segment"
        );
    }

    let (status, body) = backfill_alpha(&app, &auth, run).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"]["granted"], 0,
        "a re-run writes nothing: {body}"
    );
    assert_eq!(body["data"]["already_members"], 2, "{body}");
    assert_eq!(body["data"]["pending"], 1, "{body}");
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_backfill_without_include_pending_leaves_pending_accounts_out() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-no-pending@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let accounts = pending_segment(&resources, "bfn").await?;

    // An older pierre-cli sends no include_pending; a newer one sends false.
    for body in [
        json!({
            "until": "2027-01-31",
            "active_since": "2026-09-01",
            "created_before": "2026-11-15",
            "dry_run": true,
        }),
        json!({
            "until": "2027-01-31",
            "active_since": "2026-09-01",
            "created_before": "2026-11-15",
            "include_pending": false,
            "dry_run": true,
        }),
    ] {
        let (status, answer) = backfill_alpha(&app, &auth, body).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(
            answer["data"]["eligible"], 1,
            "the active account only: {answer}"
        );
        assert_eq!(answer["data"]["pending"], 0, "{answer}");
        assert_eq!(answer["data"]["include_pending"], false, "{answer}");
    }

    let (status, body) = backfill_alpha(
        &app,
        &auth,
        json!({
            "until": "2027-01-31",
            "active_since": "2026-09-01",
            "created_before": "2026-11-15",
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["granted"], 1, "{body}");
    let row = alpha_row(&resources, accounts.active)
        .await?
        .expect("the active account is backfilled");
    assert_eq!(
        row.note.as_deref(),
        Some("backfill: active since 2026-09-01, created before 2026-11-15"),
        "a backfill of Active accounts says nothing of pending ones"
    );
    assert!(
        alpha_row(&resources, accounts.pending).await?.is_none(),
        "without include_pending a Pending account stays out"
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn include_pending_without_created_before_is_refused_and_writes_nothing() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-pending-open@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let accounts = pending_segment(&resources, "bfo").await?;

    for dry_run in [true, false] {
        let (status, body) = backfill_alpha(
            &app,
            &auth,
            json!({
                "until": "2027-01-31",
                "active_since": "2026-09-01",
                "include_pending": true,
                "dry_run": dry_run,
            }),
        )
        .await;
        assert_eq!(
            status, 400,
            "a Pending account signing up after billing opens must meet the plan step: {body}"
        );
        assert!(
            body.to_string().contains("created-before"),
            "the refusal names what is missing: {body}"
        );
    }
    for id in [
        accounts.active,
        accounts.pending,
        accounts.late,
        accounts.stale,
        accounts.suspended,
        admin_id,
    ] {
        assert!(
            resources
                .common
                .repos
                .user_cohorts
                .list_for_user(id)
                .await?
                .is_empty(),
            "a refused backfill writes no membership"
        );
    }
    Ok(())
}

#[tokio::test]
#[serial]
async fn the_backfill_audit_row_records_include_pending() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-pending-audit@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    pending_segment(&resources, "bfa").await?;

    let (status, body) = backfill_alpha(
        &app,
        &auth,
        json!({
            "until": "2027-01-31",
            "active_since": "2026-09-01",
            "created_before": "2026-11-15",
            "include_pending": true,
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let rows = resources
        .common
        .repos
        .admin_audit
        .list(
            &AuditEventFilter {
                action_prefix: Some("user.cohort.backfill".to_owned()),
                ..AuditEventFilter::default()
            },
            50,
        )
        .await?;
    let row = rows
        .iter()
        .find(|row| row.action == "user.cohort.backfill")
        .expect("the real run is on the trail");
    assert_eq!(row.metadata["target"]["include_pending"], true, "{row:?}");
    assert_eq!(row.metadata["target"]["pending"], 1, "{row:?}");
    assert_eq!(row.metadata["target"]["granted"], 2, "{row:?}");
    assert!(
        row.summary.contains("pending included"),
        "the sentence says pending accounts were included: {}",
        row.summary
    );
    Ok(())
}

#[tokio::test]
#[serial]
async fn a_backfill_refuses_a_scoped_token_bad_dates_an_unknown_cohort_and_staff() -> Result<()> {
    let resources = create_test_server_resources().await?;
    let app = ProviderToolRouter::build_http_app(&resources);
    let admin_id = admin_account(&resources, "cohort-backfill-refusal@example.com").await?;
    let auth = cli_token(&resources, admin_id).await?;
    let scoped = scoped_token(&resources).await?;
    let candidate = aged_account(
        &resources,
        "bf-refused@example.com",
        "2026-03-01T12:00:00Z",
        "2026-10-01T12:00:00Z",
        UserStatus::Active,
    )
    .await?;
    let segment = json!({ "until": "2027-01-31", "active_since": "2026-09-01" });

    let (status, body) = backfill_alpha(&app, &scoped, segment.clone()).await;
    assert_eq!(status, 403, "ManageUsers is not enough: {body}");

    for (field, value) in [
        ("active_since", "September"),
        ("created_before", "15/11/2026"),
        ("until", "end of January"),
    ] {
        let mut bad = segment.clone();
        bad[field] = json!(value);
        let (status, body) = backfill_alpha(&app, &auth, bad).await;
        assert_eq!(status, 400, "{field} {value}: {body}");
    }

    let response = AxumTestRequest::post("/admin/cohorts/beta/backfill")
        .header("Authorization", &auth)
        .json(&segment)
        .send(app.clone())
        .await;
    assert_eq!(response.status(), 400, "no cohort is named beta");

    // Staff lifts every cap with no ceiling: only an admin naming the account
    // grants it, never a segment of every recently active account.
    let response = AxumTestRequest::post("/admin/cohorts/staff/backfill")
        .header("Authorization", &auth)
        .json(&segment)
        .send(app.clone())
        .await;
    assert_eq!(
        response.status(),
        400,
        "bug: a backfill granted the staff cohort"
    );

    assert!(
        resources
            .common
            .repos
            .user_cohorts
            .list_for_user(candidate)
            .await?
            .is_empty(),
        "no refused request writes a membership"
    );
    Ok(())
}
