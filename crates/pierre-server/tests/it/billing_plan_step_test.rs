// ABOUTME: GET/PUT /api/billing/plan-step — who is asked to choose a plan, choosing the free one, and who reaches it (carnet#1062)
// ABOUTME: A pending account's own live session reads and chooses; a support session reads only; its API key, an agent grant, a personal MCP token, an expired session, a held address and a suspension are refused
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The plan step is asked of an account once billing is open to it, pending
//! or active, unless one of the skips holds; each skip is pinned here through
//! the real billing router, with the facts it reads written as the product
//! writes them. Choosing the free plan records the step once and activates
//! nothing.

#![allow(missing_docs, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::http::StatusCode;
use axum::Router;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_auth::auth::AuthManager;
use pierre_config::admin_types::ConfigScope;
use pierre_core::billing::dummy::DUMMY_PROVIDER_NAME;
use pierre_core::models::{
    SignupCodeSource, Subscription, SubscriptionStatus, TenantId, User, UserCohort,
    UserCohortGrant, UserStatus, UserTier,
};
use pierre_database::database::CreateUserMcpTokenRequest;
use pierre_database::repositories::signup_codes::NewSignupCode;
use pierre_database::repositories::UserTierOverride;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_test_support::account::delete_account;
use secrecy::ExposeSecret;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{
    create_test_server_resources, create_test_user_with_email, delegated_test_token_for_tenant,
    generate_test_token, issue_test_api_key,
};
use crate::held_group_invite_test::{athlete, bearer, held, hold_link, join_held, Coach};
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::billing_switch::set_billing_open;
use crate::helpers::impersonation::{
    assert_refusal_audited, assert_support_refused, impersonation_of,
};
use crate::helpers::notify_capture::{capture_notify, named, only};
use crate::legal_gate::owing_athlete;

const PATH: &str = "/api/billing/plan-step";

fn router(resources: &Arc<ServerContext>) -> Router {
    pierre_routes_billing::billing_routes::<ServerContext>().with_state(Arc::clone(resources))
}

/// A server billing is open to everyone on.
async fn open_server() -> Arc<ServerContext> {
    let resources = create_test_server_resources().await.unwrap();
    set_billing_open(&resources, ConfigScope::Global, true).await;
    resources
}

/// An account at `email` in `status`, its terms accepted and its own tenant
/// owned, and a session bearer for it.
async fn account(
    resources: &Arc<ServerContext>,
    email: &str,
    status: UserStatus,
) -> (User, String) {
    let (user_id, _) = create_test_user_with_email(&resources.agent.database, email)
        .await
        .unwrap();
    let repos = &resources.common.repos;
    if status != UserStatus::Active {
        repos
            .users
            .update_status(user_id, status, None)
            .await
            .unwrap();
    }
    // SECURITY: Global lookup — a test fixture reading the account it made
    let user = repos.users.get_global(user_id).await.unwrap().unwrap();
    let bearer = format!("Bearer {}", generate_test_token(resources, &user).await);
    (user, bearer)
}

/// A fresh address.
fn fresh_email() -> String {
    format!("plan-step-{}@example.com", Uuid::new_v4())
}

/// A pending sign-up with a fresh address.
async fn pending(resources: &Arc<ServerContext>) -> (User, String) {
    account(resources, &fresh_email(), UserStatus::Pending).await
}

async fn tenant_of(resources: &ServerContext, user_id: Uuid) -> TenantId {
    resources
        .common
        .repos
        .tenants
        .list_for_user(user_id)
        .await
        .unwrap()[0]
        .id
}

async fn read(resources: &Arc<ServerContext>, bearer: &str) -> AxumTestResponse {
    AxumTestRequest::get(PATH)
        .header("Authorization", bearer)
        .send(router(resources))
        .await
}

async fn choose(resources: &Arc<ServerContext>, bearer: &str, choice: &str) -> AxumTestResponse {
    AxumTestRequest::put(PATH)
        .header("Authorization", bearer)
        .json(&json!({ "choice": choice }))
        .send(router(resources))
        .await
}

/// Why the account behind `bearer` is not asked; `null` when it is.
async fn reason(resources: &Arc<ServerContext>, bearer: &str) -> Value {
    let resp = read(resources, bearer).await;
    assert_eq!(resp.status_code(), StatusCode::OK, "{}", resp.body_text());
    resp.json::<Value>()["reason"].clone()
}

/// The status of the account's `plan` step row, if it has one.
async fn plan_row(resources: &ServerContext, user_id: Uuid) -> Option<String> {
    resources
        .common
        .repos
        .user_onboarding
        .get_onboarding_steps(&user_id.to_string())
        .await
        .unwrap()
        .into_iter()
        .find(|step| step.step_id == "plan")
        .map(|step| step.status)
}

/// Seed a subscription for `user` in `status`.
async fn subscribe(resources: &ServerContext, user: &User, status: SubscriptionStatus) {
    let now = Timestamp::now();
    let row = Subscription {
        id: Uuid::new_v4(),
        tenant_id: tenant_of(resources, user.id).await,
        user_id: user.id,
        provider: DUMMY_PROVIDER_NAME.to_owned(),
        provider_customer_id: format!("cus_{}", Uuid::new_v4().simple()),
        provider_subscription_id: Some(format!("sub_{}", Uuid::new_v4().simple())),
        status,
        plan_tier: UserTier::AthletePlus,
        current_period_start: Some(now),
        current_period_end: Some(now + Elapsed::days(30)),
        cancel_at_period_end: false,
        canceled_at: None,
        trial_end: None,
        metadata: None,
        created_at: now,
        updated_at: now,
        last_event_at: Some(now),
    };
    resources
        .common
        .repos
        .subscriptions
        .upsert_subscription(&row)
        .await
        .unwrap()
        .expect("the write is applied");
}

#[tokio::test]
async fn a_pending_sign_up_is_asked_once_billing_is_open_for_it() {
    let resources = create_test_server_resources().await.unwrap();
    let (user, bearer) = pending(&resources).await;
    assert_eq!(
        reason(&resources, &bearer).await,
        "billing_closed",
        "bug: an account billing is closed to is asked to choose a plan"
    );

    let user_key = user.id.to_string();
    set_billing_open(&resources, ConfigScope::User(&user_key), true).await;
    let (events, guard) = capture_notify();
    let resp = read(&resources, &bearer).await;
    drop(guard);
    assert_eq!(resp.status_code(), StatusCode::OK, "{}", resp.body_text());
    assert_eq!(
        resp.json::<Value>(),
        json!({ "ask": true, "reason": null, "chosen": null }),
        "bug: a pending sign-up billing was opened for is not asked"
    );
    let shown = only(&events, "plan_step.shown");
    assert_eq!(
        shown.field("user_id"),
        user_key,
        "bug: plan_step.shown names another account"
    );
    assert_eq!(
        shown.field("tenant_id"),
        tenant_of(&resources, user.id).await.to_string(),
        "bug: plan_step.shown is attributed to another tenant"
    );
}

/// An account that proved its address before choosing is active, and would
/// otherwise never be asked.
#[tokio::test]
async fn an_active_account_is_asked_too() {
    let resources = open_server().await;
    let (_, bearer) = account(&resources, &fresh_email(), UserStatus::Active).await;
    assert_eq!(
        reason(&resources, &bearer).await,
        Value::Null,
        "bug: an active account is not asked its plan"
    );
}

#[tokio::test]
async fn an_admin_is_never_asked() {
    let resources = open_server().await;
    let (admin, _) = account(&resources, &fresh_email(), UserStatus::Active).await;
    resources
        .common
        .repos
        .users
        .set_admin_status(admin.id, true)
        .await
        .unwrap();
    let admin = resources
        .common
        .repos
        .users
        .get_global(admin.id)
        .await
        .unwrap()
        .unwrap();
    let bearer = format!("Bearer {}", generate_test_token(&resources, &admin).await);
    assert_eq!(
        reason(&resources, &bearer).await,
        "admin",
        "bug: an admin is asked its plan"
    );
}

/// Any cohort row skips the step, an ended alpha membership included: what
/// follows it is the founding offer, not the free plan.
#[tokio::test]
async fn a_cohort_member_is_never_asked() {
    let resources = open_server().await;
    let ended = Some(Timestamp::now() - Elapsed::days(1));
    for (cohort, until_at) in [
        (UserCohort::Alpha, ended),
        (UserCohort::Staff, None),
        (UserCohort::FoundingCoach, None),
    ] {
        let (user, bearer) = pending(&resources).await;
        resources
            .common
            .repos
            .user_cohorts
            .upsert(&UserCohortGrant {
                user_id: user.id,
                cohort,
                granted_at: Timestamp::now() - Elapsed::days(60),
                until_at,
                granted_by: None,
                note: None,
            })
            .await
            .unwrap();
        assert_eq!(
            reason(&resources, &bearer).await,
            "cohort",
            "bug: a {cohort:?} member is asked to choose a plan"
        );
    }
}

#[tokio::test]
async fn a_payer_is_not_asked_until_the_plan_is_over() {
    let resources = open_server().await;
    let (user, bearer) = pending(&resources).await;
    subscribe(&resources, &user, SubscriptionStatus::Active).await;
    assert_eq!(
        reason(&resources, &bearer).await,
        "live_subscription",
        "bug: a payer whose plan is in force is asked its plan"
    );

    let mut row = resources
        .common
        .repos
        .subscriptions
        .get_subscription_by_user(user.id)
        .await
        .unwrap()
        .unwrap();
    row.status = SubscriptionStatus::Canceled;
    row.canceled_at = Some(Timestamp::now());
    row.last_event_at = Some(Timestamp::now() + Elapsed::minutes(1));
    resources
        .common
        .repos
        .subscriptions
        .upsert_subscription(&row)
        .await
        .unwrap()
        .expect("the cancel is applied");
    assert_eq!(
        reason(&resources, &bearer).await,
        Value::Null,
        "bug: a lapsed payer who never chose the free plan is not asked again"
    );
}

#[tokio::test]
async fn an_account_an_admin_pinned_to_a_tier_is_never_asked() {
    let resources = open_server().await;
    let (user, bearer) = pending(&resources).await;
    let now = Timestamp::now();
    resources
        .common
        .repos
        .user_tier_overrides
        .upsert(&UserTierOverride {
            user_id: user.id,
            tier: UserTier::AthletePlus,
            note: None,
            set_by: None,
            set_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    assert_eq!(
        reason(&resources, &bearer).await,
        "tier_override",
        "bug: an account an admin pinned to a tier is asked its plan"
    );
}

/// An invitation, a sign-up code and a held group invite each mean somebody
/// else decided the plan or pays for it.
#[tokio::test]
async fn an_invitee_is_never_asked() {
    let resources = open_server().await;
    let repos = &resources.common.repos;

    let (invited, bearer) = pending(&resources).await;
    repos
        .user_onboarding
        .set_onboarding_step(
            &invited.id.to_string(),
            "plan",
            "not_applicable",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reason(&resources, &bearer).await, "invited", "invitation");

    let (redeemer, bearer) = pending(&resources).await;
    let code = repos
        .signup_codes
        .mint(&NewSignupCode {
            code_hash: &format!("{:064x}", Uuid::new_v4().as_u128()),
            code_hint: "PLAN",
            note: None,
            created_by: None,
            expires_at: None,
            max_uses: None,
            cohort: None,
        })
        .await
        .unwrap();
    assert!(
        repos
            .signup_codes
            .record_redemption(
                redeemer.id,
                SignupCodeSource::AdminCode(code.id),
                None,
                Timestamp::now(),
            )
            .await
            .unwrap(),
        "bug: a first admin code redemption was not recorded"
    );
    assert_eq!(reason(&resources, &bearer).await, "invited", "admin code");

    let coach = Coach::new(&resources, 10).await;
    let (coached, bearer) = pending(&resources).await;
    let code = coach.invite(&resources, None).await;
    assert!(
        repos
            .signup_codes
            .record_redemption(
                coached.id,
                SignupCodeSource::CoachInvite(code.id),
                Some(coach.id),
                Timestamp::now(),
            )
            .await
            .unwrap(),
        "bug: a first coach invite redemption was not recorded"
    );
    assert_eq!(reason(&resources, &bearer).await, "invited", "coach code");

    let (holder, bearer) = pending(&resources).await;
    let invite = coach.invite(&resources, None).await;
    repos
        .signup_codes
        .hold_group_invite(holder.id, invite.id, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(
        reason(&resources, &bearer).await,
        "invited",
        "held group invite: the coach's pool pays"
    );
}

#[tokio::test]
async fn choosing_the_free_plan_records_it_once_and_activates_nothing() {
    let resources = open_server().await;
    let (user, bearer) = pending(&resources).await;

    let (events, guard) = capture_notify();
    let first = choose(&resources, &bearer, "starter").await;
    let second = choose(&resources, &bearer, "starter").await;
    let after = read(&resources, &bearer).await;
    drop(guard);

    let chosen = json!({
        "ask": false,
        "reason": "chose_starter",
        "chosen": "starter",
        "user_status": "pending",
    });
    assert_eq!(first.status_code(), StatusCode::OK, "{}", first.body_text());
    assert_eq!(
        first.json::<Value>(),
        chosen,
        "bug: choosing the free plan does not answer the chosen step"
    );
    assert_eq!(
        second.status_code(),
        StatusCode::OK,
        "{}",
        second.body_text()
    );
    assert_eq!(
        second.json::<Value>(),
        chosen,
        "bug: a second choice is refused"
    );
    assert_eq!(
        after.json::<Value>(),
        json!({ "ask": false, "reason": "chose_starter", "chosen": "starter" }),
        "bug: the choice is not read back"
    );

    let recorded = only(&events, "plan_step.chosen");
    assert_eq!(
        recorded.field("choice"),
        "starter",
        "bug: plan_step.chosen does not name the free plan"
    );
    assert_eq!(
        recorded.field("user_id"),
        user.id.to_string(),
        "bug: plan_step.chosen names another account"
    );
    assert!(
        named(&events, "plan_step.shown").is_empty(),
        "bug: an account that chose is still shown the step"
    );

    assert_eq!(
        plan_row(&resources, user.id).await.as_deref(),
        Some("complete"),
        "bug: choosing the free plan does not record the plan step complete"
    );
    // SECURITY: Global lookup — a test fixture reading the account it made
    let stored = resources
        .common
        .repos
        .users
        .get_global(user.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.user_status,
        UserStatus::Pending,
        "bug: choosing the free plan activated the account by itself"
    );
}

#[tokio::test]
async fn a_paid_plan_is_never_chosen_here() {
    let resources = open_server().await;
    let (user, bearer) = pending(&resources).await;
    let resp = choose(&resources, &bearer, "athlete_plus").await;
    assert_eq!(
        resp.status_code(),
        StatusCode::BAD_REQUEST,
        "bug: a paid plan was recorded without a checkout: {}",
        resp.body_text()
    );
    assert_eq!(
        plan_row(&resources, user.id).await,
        None,
        "bug: a refused paid choice wrote the plan step"
    );
}

#[tokio::test]
async fn an_account_the_step_does_not_ask_is_refused_the_choice() {
    let resources = create_test_server_resources().await.unwrap();
    let (user, bearer) = pending(&resources).await;
    let resp = choose(&resources, &bearer, "starter").await;
    assert_eq!(
        resp.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a choice while billing is closed is not refused as closed"
    );
    assert_eq!(
        resp.json::<Value>()["details"]["reason"],
        "billing_closed",
        "bug: a closed switch refuses the choice unlike a checkout"
    );

    set_billing_open(&resources, ConfigScope::Global, true).await;
    subscribe(&resources, &user, SubscriptionStatus::Active).await;
    let resp = choose(&resources, &bearer, "starter").await;
    assert_eq!(
        resp.status_code(),
        StatusCode::CONFLICT,
        "bug: a choice the step does not ask is not refused with a conflict"
    );
    assert_eq!(
        resp.json::<Value>()["details"]["reason"],
        "live_subscription",
        "bug: the refusal does not say why the step does not apply"
    );
    assert_eq!(
        plan_row(&resources, user.id).await,
        None,
        "bug: a refused choice wrote the plan step"
    );
}

#[tokio::test]
async fn a_support_session_reads_the_step_and_cannot_choose() {
    let resources = open_server().await;
    let (user, bearer) = pending(&resources).await;
    let support = impersonation_of(&resources, &bearer).await;

    let (events, guard) = capture_notify();
    let seen = read(&resources, &support).await;
    let refused = choose(&resources, &support, "starter").await;
    drop(guard);

    assert_eq!(seen.status_code(), StatusCode::OK, "{}", seen.body_text());
    assert_eq!(
        seen.json::<Value>()["ask"],
        true,
        "bug: a support session does not see the step the account is asked"
    );
    assert!(
        named(&events, "plan_step.shown").is_empty(),
        "bug: an admin reading the step counts as the athlete being asked"
    );
    assert_support_refused(refused.status(), &refused.body_text(), "choose a plan");
    assert_refusal_audited(&resources, user.id, "choose a plan").await;
    assert_eq!(
        plan_row(&resources, user.id).await,
        None,
        "bug: a support session's refused choice wrote the plan step"
    );

    let auth = &resources.auth;
    let claims = auth
        .auth_manager
        .validate_token(support.trim_start_matches("Bearer "), &auth.jwks_manager)
        .unwrap();
    resources
        .common
        .repos
        .impersonation
        .end_session(claims.impersonation_session_id.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(
        read(&resources, &support).await.status_code(),
        StatusCode::UNAUTHORIZED,
        "bug: an ended support session still reads the step"
    );
}

#[tokio::test]
async fn a_pending_account_owing_the_terms_is_sent_to_accept() {
    let resources = open_server().await;
    let owing = owing_athlete(&resources, "plan-step").await;
    resources
        .common
        .repos
        .users
        .update_status(owing.user.id, UserStatus::Pending, None)
        .await
        .unwrap();
    let bearer = format!(
        "Bearer {}",
        generate_test_token(&resources, &owing.user).await
    );
    for resp in [
        read(&resources, &bearer).await,
        choose(&resources, &bearer, "starter").await,
    ] {
        assert_eq!(
            resp.status_code(),
            StatusCode::FORBIDDEN,
            "bug: a pending account owing the terms reached the plan step"
        );
        assert_eq!(
            resp.json::<Value>()["code"],
            "LegalAcceptanceRequired",
            "bug: a pending account reaches the plan step past the terms it owes"
        );
    }
}

#[tokio::test]
async fn a_held_address_is_skipped_and_refused_the_choice() {
    let resources = open_server().await;
    let email = "returning-plan@example.com";
    let (gone, _) = create_test_user_with_email(&resources.agent.database, email)
        .await
        .unwrap();
    delete_account(&resources.common.repos, gone, None)
        .await
        .unwrap();
    let (user, bearer) = account(&resources, email, UserStatus::Pending).await;

    assert_eq!(
        reason(&resources, &bearer).await,
        "email_held",
        "bug: a held address is not skipped as email_held"
    );
    let resp = choose(&resources, &bearer, "starter").await;
    assert_eq!(
        resp.status_code(),
        StatusCode::CONFLICT,
        "bug: a held address is not refused the choice with a conflict"
    );
    assert_eq!(
        resp.json::<Value>()["details"]["error"],
        "import_tombstoned",
        "bug: a held address chose a plan past its tombstone"
    );
    assert_eq!(
        plan_row(&resources, user.id).await,
        None,
        "bug: a held address's refused choice wrote the plan step"
    );
}

#[tokio::test]
async fn a_suspended_account_is_refused() {
    let resources = open_server().await;
    let (_, bearer) = account(&resources, &fresh_email(), UserStatus::Suspended).await;
    let resp = read(&resources, &bearer).await;
    assert_eq!(
        resp.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a suspended account reached the plan step"
    );
    assert_eq!(
        resp.json::<Value>()["code"],
        "AccountSuspended",
        "bug: a suspended account is refused for another reason than its suspension"
    );
}

/// Only the session of a pending account reaches the step: its API key is
/// refused as everywhere, and an active account's key reads it.
#[tokio::test]
async fn a_pending_accounts_api_key_is_refused_and_an_active_ones_is_not() {
    let resources = open_server().await;
    let database = &resources.agent.database;
    let (waiting, _) = pending(&resources).await;
    let key = issue_test_api_key(database, waiting.id, "pending key")
        .await
        .unwrap();
    let resp = read(&resources, &key).await;
    assert_eq!(
        resp.status_code(),
        StatusCode::FORBIDDEN,
        "bug: a pending account's API key reached the plan step"
    );
    assert_eq!(
        resp.json::<Value>()["code"],
        "AccountPending",
        "bug: a pending account's API key reaches the plan step"
    );

    let (active, _) = account(&resources, &fresh_email(), UserStatus::Active).await;
    let key = issue_test_api_key(database, active.id, "active key")
        .await
        .unwrap();
    assert_eq!(
        read(&resources, &key).await.status_code(),
        StatusCode::OK,
        "bug: an active account's API key is refused the plan step"
    );
}

/// A GET of `path` with `bearer`: its status, and the refusal's code.
async fn get_as(resources: &Arc<ServerContext>, path: &str, bearer: &str) -> (StatusCode, Value) {
    let resp = AxumTestRequest::get(path)
        .header("Authorization", bearer)
        .send(router(resources))
        .await;
    let status = resp.status_code();
    let code = if status == StatusCode::OK {
        Value::Null
    } else {
        resp.json::<Value>()["code"].clone()
    };
    (status, code)
}

/// The pending-access policy admits a pending account's own live session and
/// nothing else: an agent's delegated grant and a personal MCP token are
/// refused there as on every first-party path, an expired session is sent to
/// sign in again, and the billing reads the policy does not open still refuse
/// the pending session itself.
#[tokio::test]
async fn a_pending_account_reaches_billing_with_its_own_live_session_only() {
    let resources = open_server().await;
    let (waiting, session) = pending(&resources).await;
    let delegated = format!(
        "Bearer {}",
        delegated_test_token_for_tenant(&resources, waiting.id, None)
    );
    let personal = resources
        .common
        .repos
        .user_mcp_tokens
        .create_token(
            waiting.id,
            &CreateUserMcpTokenRequest {
                name: "pending client".to_owned(),
                expires_in_days: Some(30),
            },
        )
        .await
        .unwrap();
    let personal = format!("Bearer {}", personal.token_value.expose_secret());
    let expired = format!(
        "Bearer {}",
        AuthManager::new(-1)
            .generate_token(&waiting, &resources.auth.jwks_manager)
            .unwrap()
    );
    // `/api/billing/plans` is left out: it is public, and a refused credential
    // reads it as a visitor.
    let opened = [PATH, "/api/billing/subscription"];

    for path in opened {
        let (status, code) = get_as(&resources, path, &session).await;
        assert_ne!(
            status,
            StatusCode::FORBIDDEN,
            "bug: {path} refuses a pending account's own session with {code}"
        );
        for (credential, bearer) in [
            ("a delegated grant", &delegated),
            ("a personal MCP token", &personal),
        ] {
            let (status, code) = get_as(&resources, path, bearer).await;
            assert_eq!(
                (status, code),
                (StatusCode::FORBIDDEN, json!("PermissionDenied")),
                "bug: {path} admits {credential} of a pending account"
            );
        }
        let (status, _) = get_as(&resources, path, &expired).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "bug: {path} admits an expired session of a pending account"
        );
    }

    let (status, code) = get_as(&resources, "/api/billing/invoices", &session).await;
    assert_eq!(
        (status, code),
        (StatusCode::FORBIDDEN, json!("AccountPending")),
        "bug: a billing read the pending policy does not open admits a pending session"
    );
}

/// Joining the group of a held invite releases the hold, and the plan step
/// still reads the account as invited: its coach pays for it.
#[tokio::test]
async fn a_held_invite_joined_stays_invited_once_the_hold_is_gone() {
    let resources = open_server().await;
    let coach = Coach::new(&resources, 10).await;
    let invite = coach.invite(&resources, None).await;
    let (joiner, _) = athlete(&resources, "plan-step-join").await;
    let (status, body) = hold_link(&resources, &joiner, &invite.code).await;
    assert_eq!(status, 200, "bug: the group link was not held: {body}");

    let (status, body) = join_held(&resources, &joiner).await;
    assert_eq!(status, 200, "bug: the held invite was not joined: {body}");
    assert_eq!(
        body["outcome"], "joined",
        "bug: the held invite did not join: {body}"
    );
    assert!(
        held(&resources, joiner.id).await.is_none(),
        "bug: the join left its hold, so this test no longer reads the record"
    );
    assert_eq!(
        reason(&resources, &bearer(&resources, &joiner).await).await,
        "invited",
        "bug: an athlete whose coach pays is asked a plan once the hold is released"
    );
}
