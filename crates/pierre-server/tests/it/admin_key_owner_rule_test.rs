// ABOUTME: Whose API key an admin token issues and revokes, over the admin-token mount
// ABOUTME: Pins the rank rule and the tenant rule on both routes, the unbound provisioning token, and the lifetime of a device login's keys

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A key acts as the account that holds it, so issuing one and revoking one
//! take that account as every other admin write does: an admin account takes
//! a super-admin token, and a token bound to one tenant acts on the accounts
//! held entirely within it, any other answering as a missing one.
//!
//! What sets the two routes apart from the writes of
//! `admin_rank_rule_table_test` is the token bound to no tenant: it names the
//! one account it acts on and is served for an ordinary one, which is what a
//! key-provisioning service token does.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::admin_token_routes_test::{bearer, mint, mint_bound, token_api};
use crate::admin_user_removal_test::{promote, seed_user};
use crate::common;
use crate::helpers;

use std::sync::Arc;

use common::{create_and_store_test_api_key, create_test_server_resources};
use dravr_tronc::dates::{Elapsed, Timestamp};
use helpers::axum_test::AxumTestRequest;
use pierre_core::admin::models::{AdminPermission, AdminPermissions, GeneratedAdminToken};
use pierre_core::models::{TenantId, User, UserStatus};
use pierre_core::permissions::UserRole;
use pierre_mcp_server::mcp::resources::ServerContext;
use serde_json::{json, Value};
use uuid::Uuid;

/// What a caller without the rank is answered on an admin account.
const RANK_REFUSAL: &str = "Acting on an admin account requires a super-admin token";

/// How the refusal of a token acting outside its tenant starts.
const TENANT_REFUSAL: &str = "Token is scoped to tenant";

/// What stands where an answer carried the issued key.
const KEY_NOT_QUOTED: &str = "[an API key, not quoted]";

/// An account of the desk: its id and its address.
struct Account {
    id: Uuid,
    email: String,
}

/// The server under test and who asks: three tokens that may issue and revoke
/// keys, apart in what they reach.
struct Desk {
    resources: Arc<ServerContext>,
    /// The tenant `bound` is bound to.
    tenant: TenantId,
    bound: GeneratedAdminToken,
    unbound: GeneratedAdminToken,
    root: GeneratedAdminToken,
}

impl Desk {
    async fn open() -> Self {
        let resources = create_test_server_resources().await.unwrap();
        let (_, tenant, _) = seed_user(&resources.common.repos, "desk").await;
        let keys = || vec![AdminPermission::ProvisionKeys, AdminPermission::RevokeKeys];
        let bound = mint_bound(&resources, "club-keys", keys(), tenant)
            .await
            .unwrap();
        let unbound = mint(&resources, "key-provisioning", keys(), false)
            .await
            .unwrap();
        let every_permission = AdminPermissions::super_admin().to_vec();
        let root = mint(&resources, "platform-ops", every_permission, true)
            .await
            .unwrap();
        Self {
            resources,
            tenant,
            bound,
            unbound,
            root,
        }
    }

    /// An account with `role`, owning a tenant of its own: outside the desk's.
    async fn outside(&self, role: UserRole) -> Account {
        let repos = &self.resources.common.repos;
        let (id, _, email) = seed_user(repos, "outside").await;
        promote(repos, id, role).await;
        Account { id, email }
    }

    /// An account with `role`, a member of the desk's tenant and of no other.
    async fn inside(&self, role: UserRole) -> Account {
        let email = format!("inside-{}@example.com", Uuid::new_v4());
        let mut user = User::new(email, "hash".to_owned(), None);
        user.role = role;
        user.user_status = UserStatus::Active;
        let users = &self.resources.common.repos.users;
        users.create(&user).await.unwrap();
        users.update_tenant_id(user.id, self.tenant).await.unwrap();
        Account {
            id: user.id,
            email: user.email,
        }
    }

    /// `POST {path}` with `body` as `caller`: the status and the answer, fit to
    /// quote in a failed assertion.
    async fn post(&self, caller: &GeneratedAdminToken, path: &str, body: &Value) -> (u16, Value) {
        let response = AxumTestRequest::post(path)
            .header("authorization", &bearer(caller))
            .json(body)
            .send(token_api(&self.resources))
            .await;
        let status = response.status();
        let mut answer: Value = response.json();
        if let Some(key) = answer.pointer_mut("/data/api_key") {
            *key = json!(KEY_NOT_QUOTED);
        }
        (status, answer)
    }

    /// Issue a key to the account `email` names.
    async fn issue(&self, caller: &GeneratedAdminToken, email: &str) -> (u16, Value) {
        let body = json!({ "user_email": email, "tier": "starter" });
        self.post(caller, "/admin/provision", &body).await
    }

    /// Revoke the key `id`.
    async fn revoke(&self, caller: &GeneratedAdminToken, id: &str) -> (u16, Value) {
        let body = json!({ "api_key_id": id, "reason": "key owner rule" });
        self.post(caller, "/admin/revoke", &body).await
    }

    /// How many keys `account` holds.
    async fn keys_of(&self, account: &Account) -> usize {
        let api_keys = &self.resources.common.repos.api_keys;
        api_keys.get_for_user(account.id).await.unwrap().len()
    }

    /// A live key of `account`.
    async fn key_of(&self, account: &Account) -> String {
        create_and_store_test_api_key(&self.resources.agent.database, account.id, "live key")
            .await
            .unwrap()
            .id
    }

    /// Whether the key `id` is live.
    async fn is_live(&self, id: &str) -> bool {
        let api_keys = &self.resources.common.repos.api_keys;
        let stored = api_keys.get_by_id(id, None).await.unwrap();
        stored.expect("the key exists").is_active
    }

    /// How long the key `answer` issued has left, as stored.
    async fn lifetime_of(&self, answer: &Value) -> Option<Elapsed> {
        let id = answer["data"]["api_key_id"].as_str().unwrap();
        let api_keys = &self.resources.common.repos.api_keys;
        let stored = api_keys.get_by_id(id, None).await.unwrap();
        let expires_at = stored.expect("the key exists").expires_at;
        expires_at.map(|at| at - Timestamp::now())
    }

    /// Ask both routes about `account` as `caller`, and check that each
    /// answers `status` in a sentence starting with `sentence` and writes
    /// nothing.
    async fn refuses_both(
        &self,
        caller: &GeneratedAdminToken,
        account: &Account,
        status: u16,
        sentence: &str,
    ) {
        let who = &caller.service_name;
        let (issued, answer) = self.issue(caller, &account.email).await;
        assert_eq!(issued, status, "issue, {who}: {answer}");
        assert!(message(&answer).starts_with(sentence), "{who}: {answer}");
        assert_eq!(self.keys_of(account).await, 0, "{who}: no key was issued");

        let key = self.key_of(account).await;
        let (revoked, answer) = self.revoke(caller, &key).await;
        assert_eq!(revoked, status, "revoke, {who}: {answer}");
        assert!(message(&answer).starts_with(sentence), "{who}: {answer}");
        assert!(self.is_live(&key).await, "{who}: the key is still live");
    }

    /// Ask both routes about `account` as `caller`, and check that a key is
    /// issued to it and then revoked.
    async fn serves_both(&self, caller: &GeneratedAdminToken, account: &Account) {
        let who = &caller.service_name;
        let (status, answer) = self.issue(caller, &account.email).await;
        assert_eq!(status, 201, "issue, {who}: {answer}");
        assert_eq!(answer["data"]["user_id"], account.id.to_string(), "{who}");
        assert_eq!(self.keys_of(account).await, 1, "{who}: the key is stored");

        let key = answer["data"]["api_key_id"].as_str().unwrap();
        assert!(self.is_live(key).await, "{who}: the key is live");
        let (status, answer) = self.revoke(caller, key).await;
        assert_eq!(status, 200, "revoke, {who}: {answer}");
        assert!(!self.is_live(key).await, "{who}: the key is revoked");
    }
}

/// A key a device login's token provisions always expires: the request names
/// 1 to 365 days, and any other lifetime, none included, is refused with the
/// limit, whatever the tier. A service token's key is issued without one.
#[tokio::test]
async fn a_device_logins_key_always_expires() {
    let desk = Desk::open().await;
    let every_permission = AdminPermissions::super_admin().to_vec();
    let login = mint(
        &desk.resources,
        "device-cli:service",
        every_permission,
        true,
    )
    .await
    .unwrap();
    let account = desk.outside(UserRole::User).await;
    let body = |tier: &str, days: Option<u32>| {
        let email = &account.email;
        json!({ "user_email": email, "tier": tier, "expires_in_days": days })
    };

    for tier in ["starter", "trial"] {
        for days in [None, Some(0), Some(366), Some(u32::MAX)] {
            let (status, answer) = desk
                .post(&login, "/admin/provision", &body(tier, days))
                .await;
            assert_eq!(status, 400, "{tier}, {days:?}: {answer}");
            assert!(
                message(&answer).contains("between 1 and 365"),
                "the refusal states the limit: {answer}"
            );
        }
    }
    assert_eq!(desk.keys_of(&account).await, 0, "no key was issued");

    for days in [1, 365] {
        let (status, answer) = desk
            .post(&login, "/admin/provision", &body("starter", Some(days)))
            .await;
        assert_eq!(status, 201, "{days} days: {answer}");
        let left = desk.lifetime_of(&answer).await.expect("the key expires");
        assert!(
            (i64::from(days) - 1..=i64::from(days)).contains(&left.num_days()),
            "{days} days asked: {left}"
        );
    }

    let (status, answer) = desk.issue(&desk.root, &account.email).await;
    assert_eq!(status, 201, "a service token names no lifetime: {answer}");
    assert!(
        desk.lifetime_of(&answer).await.is_none(),
        "its key does not expire"
    );
}

/// The sentence an answer carries.
fn message(answer: &Value) -> &str {
    answer["message"].as_str().unwrap_or_default()
}

/// An admin account's key takes a super-admin token: a token below it, bound
/// to the tenant the admin is held in or to none, issues it no key and revokes
/// none of its keys.
#[tokio::test]
async fn an_admin_accounts_key_takes_a_super_admin_token() {
    let desk = Desk::open().await;

    let admin = desk.outside(UserRole::Admin).await;
    desk.refuses_both(&desk.unbound, &admin, 403, RANK_REFUSAL)
        .await;
    let admin = desk.inside(UserRole::Admin).await;
    desk.refuses_both(&desk.bound, &admin, 403, RANK_REFUSAL)
        .await;

    let admin = desk.outside(UserRole::Admin).await;
    desk.serves_both(&desk.root, &admin).await;
}

/// An ordinary account's key is issued and revoked by each token that reaches
/// the account: one bound to no tenant, which names it, one bound to the
/// tenant it is held in, and a super-admin one.
#[tokio::test]
async fn an_ordinary_accounts_key_is_served_to_every_token_that_reaches_it() {
    let desk = Desk::open().await;

    for caller in [&desk.unbound, &desk.root] {
        let account = desk.outside(UserRole::User).await;
        desk.serves_both(caller, &account).await;
    }
    let account = desk.inside(UserRole::User).await;
    desk.serves_both(&desk.bound, &account).await;
}

/// A token bound to one tenant finds no account outside it, an admin's or
/// not: both routes answer what they answer for an address no account has and
/// for a key that does not exist. An account held in its tenant and in another
/// too is answered by the tenant rule.
#[tokio::test]
async fn a_bound_token_acts_only_on_accounts_held_in_its_tenant() {
    let desk = Desk::open().await;

    for role in [UserRole::User, UserRole::Admin] {
        let outside = desk.outside(role).await;
        let nobody = format!("nobody-{}@example.com", Uuid::new_v4());
        let (status, missing) = desk.issue(&desk.bound, &nobody).await;
        assert_eq!(status, 404, "no such account: {missing}");
        let (status, answer) = desk.issue(&desk.bound, &outside.email).await;
        assert_eq!(status, 404, "outside: {answer}");
        assert_eq!(
            answer.to_string().replace(&outside.email, &nobody),
            missing.to_string(),
            "an account outside answers as a missing one"
        );
        assert_eq!(desk.keys_of(&outside).await, 0, "no key was issued");

        let key = desk.key_of(&outside).await;
        let no_key = Uuid::new_v4().to_string();
        let (status, missing) = desk.revoke(&desk.bound, &no_key).await;
        assert_eq!(status, 404, "no such key: {missing}");
        let (status, answer) = desk.revoke(&desk.bound, &key).await;
        assert_eq!(status, 404, "a key outside: {answer}");
        assert_eq!(
            answer.to_string().replace(&key, &no_key),
            missing.to_string(),
            "a key outside answers as a missing one"
        );
        assert!(desk.is_live(&key).await, "the key is still live");
    }

    let straddling = desk.inside(UserRole::User).await;
    let repos = &desk.resources.common.repos;
    let (_, elsewhere, _) = seed_user(repos, "elsewhere").await;
    let users = &repos.users;
    users
        .update_tenant_id(straddling.id, elsewhere)
        .await
        .unwrap();
    desk.refuses_both(&desk.bound, &straddling, 403, TENANT_REFUSAL)
        .await;
}
