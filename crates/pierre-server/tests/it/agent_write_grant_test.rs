// ABOUTME: Agent-write grants (owl PDPP §4.5, §7.3) end to end: the consent screen's write section, both bindings, the token they mint
// ABOUTME: A DPoP-bound profile grant and the MCP package's write child each keep their own lifecycle beside the client's read grant

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! carnet#1544 slice 4c, plan revision 21 §21.4 and §21.5. The catalogue is
//! worded by each test (the pinned one lacks the section's lines until the
//! strings land), the athlete signs in on the hosted page, confirms the
//! approval with a passkey on the consent screen (carnet#1849), and the
//! approval records the grant its binding asks for:
//! - `dpop` alone, bound to the agent-write resource: a profile grant of
//!   scope `pdpp:agent_write` whose code redeems only with its proof;
//! - `none` alone: a write child of the client's live read grant;
//! - `none` beside a read request: the read grant and its write child.

use crate::common;
use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
use crate::helpers::consent_form::hidden_field;
use crate::oauth2_grant_details_test::{
    access_detail, app, approve_with, challenge, code_of, exchange, fresh_state, live_grants,
    mcp_resource, passkey_world, passkey_world_with, refresh, register, request_query, tokens,
    Client, World, REDIRECT, VERIFIER,
};
use crate::oauth2_step_up_test::{
    children, events as step_up_events, hosted_sign_in, param, step_up_again, stepped_up_in,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use dravr_tronc::dates::Timestamp;
use jsonwebtoken::dangerous::insecure_decode;
use pierre_auth::auth::{Claims, DelegatedGrant};
use pierre_auth::oauth2_server::client_registration::ClientRegistrationManager;
use pierre_contremaitre::consent_strings::{
    health_field_keys, AGENT_WRITE_SCREEN_KEYS, HEALTH_FIELD_PREFIX, KEY_AGENT_WRITE_TITLE,
};
use pierre_contremaitre::MessagingStringsRegistry;
use pierre_core::models::{
    GrantActor, GrantApproval, GrantEvent, OAuthClientGrant, WriteChildGrant, AGENT_WRITE_SCOPE,
};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_test_support::dpop::{Key, A};
use serde_json::{json, Value};
use sqlx::Row as _;
use uuid::Uuid;

const AGENT_WRITE: &str = "https://dravr.ai/pdpp/health-profile/v0/agent-write";

/// Word the write section in the athlete's language, each line marked so a
/// test can find it on the page.
pub(crate) fn word_agent_write(world: &World) {
    word_agent_write_in(
        &world.resources.mcp.messaging_strings_registry,
        &["en", world.user.locale.as_str()],
    );
}

/// Word the write section in each of `locales` of `strings`, each line
/// marked so a test can find it on the page.
pub(crate) fn word_agent_write_in(strings: &MessagingStringsRegistry, locales: &[&str]) {
    for key in AGENT_WRITE_SCREEN_KEYS {
        let line = if key == KEY_AGENT_WRITE_TITLE {
            "{0} asks to propose records (test wording)".to_owned()
        } else {
            format!("{key} {{0}} (test wording)")
        };
        for locale in locales {
            strings.update(key, locale, line.clone(), "test".to_owned());
        }
    }
    for key in health_field_keys() {
        let line = format!("{key} (test label)");
        for locale in locales {
            strings.update(&key, locale, line.clone(), "test".to_owned());
        }
    }
}

/// The agent-write resource this server binds a profile grant to.
pub(crate) fn write_resource(world: &World) -> String {
    world
        .resources
        .common
        .config
        .oauth2_server
        .agent_write_resource_url()
}

/// The authorization server's own URL for `path`: a proof's `htu`.
pub(crate) fn issuer_url(world: &World, path: &str) -> String {
    format!(
        "{}{path}",
        world
            .resources
            .common
            .config
            .oauth2_server
            .issuer_url
            .trim_end_matches('/')
    )
}

/// An agent-write detail for daily recovery, bound by `binding`.
pub(crate) fn write_detail(binding: &str) -> Value {
    json!({
        "type": AGENT_WRITE,
        "critical": true,
        "token_kind": "agent_write",
        "targets": [{
            "stream": "health.vault.recovery.daily.summary",
            "fields": ["local_date", "soreness", "fatigue"],
        }],
        "max_tier": "T1",
        "rate": {"records_per_day": 5},
        "lifetime": "P30D",
        "review": "owner_confirm",
        "sender_constraint": binding,
    })
}

/// The parameters of a binding A request: the detail alone, bound to the
/// agent-write resource and to `key`.
pub(crate) fn profile_request(world: &World, key: Option<Key>) -> Vec<(String, String)> {
    let mut extra = vec![
        (
            "authorization_details".to_owned(),
            json!([write_detail("dpop")]).to_string(),
        ),
        ("resource".to_owned(), write_resource(world)),
    ];
    if let Some(key) = key {
        extra.push(("dpop_jkt".to_owned(), key.thumbprint().unwrap()));
    }
    extra
}

/// The parameters of a binding B request: `details` beside the write
/// detail, bound to the MCP resource.
pub(crate) fn package_request(world: &World, details: &[Value]) -> Vec<(String, String)> {
    let mut all = details.to_vec();
    all.push(write_detail("none"));
    vec![
        (
            "authorization_details".to_owned(),
            Value::Array(all).to_string(),
        ),
        ("resource".to_owned(), mcp_resource(world)),
    ]
}

pub(crate) fn borrowed(extra: &[(String, String)]) -> Vec<(&str, &str)> {
    extra
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

/// `GET /oauth2/authorize` for `extra` under `cookie`.
async fn authorize(
    world: &World,
    client: &Client,
    cookie: &str,
    extra: &[(String, String)],
) -> AxumTestResponse {
    let query = request_query(client, &fresh_state(), &borrowed(extra));
    AxumTestRequest::get(&format!("/oauth2/authorize?{query}"))
        .header("cookie", cookie)
        .send(app(&world.resources))
        .await
}

/// The consent screen for `extra` under a hosted sign-in: its page.
pub(crate) async fn screen(world: &World, client: &Client, extra: &[(String, String)]) -> String {
    let screen = authorize(world, client, &hosted_sign_in(world), extra).await;
    assert_eq!(screen.status(), 200, "{}", screen.body_text());
    screen.body_text()
}

/// Approve the screen `page` showed for `extra`, under `cookie`, confirming
/// with the athlete's passkey bound to the write section's digest.
pub(crate) async fn approve(
    world: &World,
    client: &Client,
    cookie: &str,
    page: &str,
    extra: &[(String, String)],
) -> AxumTestResponse {
    let proof = match hidden_field(page, "agent_write_digest") {
        Some(digest) => world.passkey_fields(cookie, (&digest, &client.id)).await,
        None => Vec::new(),
    };
    approve_proved(world, client, cookie, page, extra, &proof).await
}

/// [`approve`], the form carrying `proof` as its passkey confirmation
/// (none: the fields left out).
pub(crate) async fn approve_proved(
    world: &World,
    client: &Client,
    cookie: &str,
    page: &str,
    extra: &[(String, String)],
    proof: &[(&'static str, String)],
) -> AxumTestResponse {
    let csrf = world
        .resources
        .auth
        .csrf_manager
        .generate_token(world.user.id)
        .unwrap();
    let challenge = challenge();
    let state = fresh_state();
    let mut form: Vec<(String, String)> = vec![
        ("response_type".to_owned(), "code".to_owned()),
        ("client_id".to_owned(), client.id.clone()),
        ("redirect_uri".to_owned(), REDIRECT.to_owned()),
        ("state".to_owned(), state),
        ("code_challenge".to_owned(), challenge),
        ("code_challenge_method".to_owned(), "S256".to_owned()),
        ("decision".to_owned(), "approve".to_owned()),
        ("csrf_token".to_owned(), csrf),
    ];
    for field in ["agent_write_digest", "review_digest"] {
        if let Some(digest) = hidden_field(page, field) {
            form.push((field.to_owned(), digest));
        }
    }
    form.extend_from_slice(extra);
    form.extend(
        proof
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone())),
    );
    AxumTestRequest::post("/oauth2/consent")
        .header("cookie", cookie)
        .form(&borrowed(&form))
        .send(app(&world.resources))
        .await
}

/// The athlete's read grant to `client`, approved on the picker.
pub(crate) async fn read_parent(world: &World, client: &Client) -> String {
    let approved = approve_with(world, client, &[], Some("training_coach")).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    code_of(&approved);
    live_grants(world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id)
        .expect("the read grant is live")
        .id
}

/// Redeem `code` with a proof by `key` (none: a Bearer exchange).
pub(crate) async fn redeem(
    world: &World,
    client: &Client,
    code: &str,
    key: Option<Key>,
) -> AxumTestResponse {
    let mut request = AxumTestRequest::post("/oauth2/token").form(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", REDIRECT),
        ("client_id", client.id.as_str()),
        ("client_secret", client.secret.as_str()),
        ("code_verifier", VERIFIER),
    ]);
    if let Some(key) = key {
        let proof = key
            .proof("POST", &issuer_url(world, "/oauth2/token"), None)
            .unwrap();
        request = request.header("dpop", &proof);
    }
    request.send(app(&world.resources)).await
}

/// The MCP resource's origin, as a client dials it.
pub(crate) fn mcp_origin(world: &World) -> String {
    url::Url::parse(&mcp_resource(world))
        .unwrap()
        .origin()
        .ascii_serialization()
}

/// `POST /mcp` `tools/list` under `authorization`, with `proof` as its
/// `DPoP` header, dialed at the MCP resource's host.
async fn mcp_list(world: &World, authorization: &str, proof: Option<&str>) -> AxumTestResponse {
    let origin = url::Url::parse(&mcp_resource(world)).unwrap();
    let host = origin.port().map_or_else(
        || origin.host_str().unwrap().to_owned(),
        |port| format!("{}:{port}", origin.host_str().unwrap()),
    );
    let mut request = AxumTestRequest::post("/mcp")
        .header("host", &host)
        .header("x-forwarded-proto", origin.scheme())
        .header("authorization", authorization)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}));
    if let Some(proof) = proof {
        request = request.header("dpop", proof);
    }
    request.send(app(&world.resources)).await
}

/// Every grant row of the athlete, children and revoked ones included:
/// id, scope, parent and whether it is live.
pub(crate) async fn rows(world: &World) -> Vec<(String, String, Option<String>, bool)> {
    const SELECT: &str = "SELECT id, scope, parent_grant_id, revoked_at IS NULL \
         FROM oauth_client_grants WHERE user_id = $1";
    let user = world.user.id.to_string();
    macro_rules! rows {
        ($pool:expr) => {
            sqlx::query(SELECT)
                .bind(&user)
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect()
        };
    }
    match world.resources.agent.database.backend() {
        DatabaseBackend::SQLite(db) => rows!(db.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(db) => rows!(db.pool()),
    }
}

/// The live write child under `parent`, if any.
pub(crate) async fn write_child_of(world: &World, parent: &str) -> Option<String> {
    rows(world)
        .await
        .into_iter()
        .find(|(_, scope, of, live)| {
            *live && scope == AGENT_WRITE_SCOPE && of.as_deref() == Some(parent)
        })
        .map(|(id, ..)| id)
}

/// The events of grant `id`, oldest first.
async fn events(world: &World, id: &str) -> Vec<GrantEvent> {
    step_up_events(world, id).await
}

/// A profile grant row for `client`, stored straight through the repository.
async fn store_profile_grant(world: &World, client: &Client) -> String {
    let grant = OAuthClientGrant {
        id: Uuid::new_v4().to_string(),
        user_id: world.user.id.to_string(),
        tenant_id: world.tenant_id.clone(),
        client_id: client.id.clone(),
        scope: AGENT_WRITE_SCOPE.to_owned(),
        granted_at: Timestamp::now(),
        revoked_at: None,
        consent_version: Some("digest".to_owned()),
        consent_locale: Some("en".to_owned()),
        authorization_details: Some(json!([write_detail("dpop")]).to_string()),
        expires_at: None,
    };
    world
        .resources
        .common
        .repos
        .oauth2_server
        .store_client_grant(&grant, &GrantApproval::by_user())
        .await
        .unwrap()
}

// ============================================================================
// The repository: each kind keeps its own lifecycle
// ============================================================================

/// Revoking the client's agent-write profile grant leaves its read grant's
/// refresh tokens working, and revoking the read grant leaves the profile
/// grant live: neither ends the other (plan revision 21 §21.4).
#[tokio::test]
async fn revoking_one_kind_of_grant_never_ends_the_others_tokens() {
    let world = passkey_world().await;
    let client = register(&world).await;
    let parent = read_parent(&world, &client).await;
    let code = {
        let approved = approve_with(&world, &client, &[], Some("training_coach")).await;
        code_of(&approved)
    };
    let (_, refresh_token) = tokens(&exchange(&world, &client, &code).await);
    let profile = store_profile_grant(&world, &client).await;
    let repo = &world.resources.common.repos.oauth2_server;
    assert!(
        repo.revoke_client_grant(
            &profile,
            &world.user.id.to_string(),
            &world.tenant_id,
            GrantActor::User
        )
        .await
        .unwrap(),
        "the profile grant is revoked"
    );
    let refreshed = refresh(&world, &client, &refresh_token).await;
    assert_eq!(
        refreshed.status(),
        200,
        "bug: revoking the agent-write grant ended the read grant's refresh: {}",
        refreshed.body_text()
    );
    let profile = store_profile_grant(&world, &client).await;
    repo.revoke_client_grant(
        &parent,
        &world.user.id.to_string(),
        &world.tenant_id,
        GrantActor::User,
    )
    .await
    .unwrap();
    assert!(
        rows(&world)
            .await
            .iter()
            .any(|(id, _, _, live)| *id == profile && *live),
        "bug: revoking the read grant ended the agent-write grant"
    );
}

/// An agent-write child revoked by its id ends alone, with its receipt, and
/// so does one ended with its client: neither is read as a step-up child.
#[tokio::test]
async fn a_write_child_revoked_by_id_or_with_its_client_ends_with_a_receipt() {
    let world = passkey_world().await;
    let client = register(&world).await;
    let parent = read_parent(&world, &client).await;
    let repo = &world.resources.common.repos.oauth2_server;
    let child = |id: &str| WriteChildGrant {
        grant: OAuthClientGrant {
            id: id.to_owned(),
            user_id: world.user.id.to_string(),
            tenant_id: world.tenant_id.clone(),
            client_id: client.id.clone(),
            scope: AGENT_WRITE_SCOPE.to_owned(),
            granted_at: Timestamp::now(),
            revoked_at: None,
            consent_version: Some("digest".to_owned()),
            consent_locale: Some("en".to_owned()),
            authorization_details: Some(json!([write_detail("none")]).to_string()),
            expires_at: None,
        },
        parent_grant_id: parent.clone(),
    };
    let first = Uuid::new_v4().to_string();
    let stored = repo
        .store_write_child_grant(&child(&first), &GrantApproval::by_user())
        .await
        .unwrap();
    assert_eq!(
        stored.as_deref(),
        Some(first.as_str()),
        "bug: the stored child is not the one sent"
    );
    assert!(
        repo.revoke_client_grant(
            &first,
            &world.user.id.to_string(),
            &world.tenant_id,
            GrantActor::User
        )
        .await
        .unwrap(),
        "bug: an agent-write child could not be revoked by its id"
    );
    assert_eq!(
        events(&world, &first).await,
        vec![GrantEvent::Issue, GrantEvent::Revoke],
        "bug: the child's receipts are not its issue then its revoke"
    );
    assert!(
        rows(&world)
            .await
            .iter()
            .any(|(id, _, _, live)| *id == parent && *live),
        "bug: revoking the write child ended its parent"
    );
    let second = Uuid::new_v4().to_string();
    repo.store_write_child_grant(&child(&second), &GrantApproval::by_user())
        .await
        .unwrap()
        .expect("stored under the live parent");
    repo.delete_client(&client.id).await.unwrap();
    assert_eq!(
        events(&world, &second).await.last(),
        Some(&GrantEvent::Revoke),
        "bug: a write child ended with its client has no ending receipt"
    );
}

/// A write child is never stored under an agent-write profile grant, which
/// is a package of nothing to read.
#[tokio::test]
async fn a_write_child_never_sits_under_a_profile_grant() {
    let world = passkey_world().await;
    let client = register(&world).await;
    let profile = store_profile_grant(&world, &client).await;
    let child = WriteChildGrant {
        grant: OAuthClientGrant {
            id: Uuid::new_v4().to_string(),
            user_id: world.user.id.to_string(),
            tenant_id: world.tenant_id.clone(),
            client_id: client.id.clone(),
            scope: AGENT_WRITE_SCOPE.to_owned(),
            granted_at: Timestamp::now(),
            revoked_at: None,
            consent_version: None,
            consent_locale: None,
            authorization_details: None,
            expires_at: None,
        },
        parent_grant_id: profile,
    };
    let stored = world
        .resources
        .common
        .repos
        .oauth2_server
        .store_write_child_grant(&child, &GrantApproval::by_user())
        .await
        .unwrap();
    assert_eq!(stored, None, "bug: a write child sat under a profile grant");
}

/// A profile grant stored while the client holds a live write child ends
/// the child first: the child shares its key on the old live-grant index,
/// so the profile grant must not land on (PostgreSQL) or collide with
/// (SQLite) the child's row.
#[tokio::test]
async fn a_profile_grant_stored_over_a_live_write_child_ends_it_first() {
    let world = passkey_world().await;
    let client = register(&world).await;
    let parent = read_parent(&world, &client).await;
    let repo = &world.resources.common.repos.oauth2_server;
    let child = Uuid::new_v4().to_string();
    repo.store_write_child_grant(
        &WriteChildGrant {
            grant: OAuthClientGrant {
                id: child.clone(),
                user_id: world.user.id.to_string(),
                tenant_id: world.tenant_id.clone(),
                client_id: client.id.clone(),
                scope: AGENT_WRITE_SCOPE.to_owned(),
                granted_at: Timestamp::now(),
                revoked_at: None,
                consent_version: Some("digest".to_owned()),
                consent_locale: Some("en".to_owned()),
                authorization_details: Some(json!([write_detail("none")]).to_string()),
                expires_at: None,
            },
            parent_grant_id: parent.clone(),
        },
        &GrantApproval::by_user(),
    )
    .await
    .unwrap()
    .expect("stored under the live parent");
    // Panics on the old order under SQLite (UNIQUE constraint failed).
    let profile = store_profile_grant(&world, &client).await;
    assert_ne!(
        profile, child,
        "bug: the profile grant's upsert landed on the write child"
    );
    let all = rows(&world).await;
    let live = |wanted: &str| {
        all.iter()
            .find(|(id, ..)| id == wanted)
            .is_some_and(|(.., is_live)| *is_live)
    };
    assert!(
        live(&profile),
        "bug: the approved profile grant is not live"
    );
    assert!(
        !live(&child),
        "bug: the write child outlived the profile grant"
    );
    assert!(live(&parent), "bug: the profile grant ended the read grant");
    assert_eq!(
        events(&world, &child).await,
        vec![GrantEvent::Issue, GrantEvent::Revoke],
        "bug: the replaced write child's receipts are not its issue then its revoke"
    );
    assert_eq!(
        events(&world, &profile).await,
        vec![GrantEvent::Issue],
        "bug: the profile grant's receipts are not its one issue"
    );
}

// ============================================================================
// Binding A: a DPoP-bound profile grant
// ============================================================================

/// A browser posts every hidden field the screen renders, its `scope`
/// included. The authorization server puts `pdpp:agent_write` on the
/// request itself and refuses it from a client, so the screen does not echo
/// it: an Allow posting the screen's own scope is approved, not
/// `invalid_scope`.
#[tokio::test]
async fn an_agent_write_allow_posting_the_screens_own_scope_is_approved() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    read_parent(&world, &client).await;
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    let echoed = hidden_field(&page, "scope").unwrap_or_default();
    assert!(
        !echoed
            .split_whitespace()
            .any(|scope| scope == AGENT_WRITE_SCOPE),
        "bug: the screen echoes the scope the server refuses from a client: {echoed:?}"
    );
    let mut posted = extra.clone();
    posted.retain(|(name, _)| name != "scope");
    posted.push(("scope".to_owned(), echoed));
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &posted).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    assert!(
        param(&approved, "error").is_empty(),
        "bug: a browser's Allow, posting the screen's own scope, was refused: {:?}",
        approved.header("location")
    );
    assert!(
        live_grants(&world)
            .await
            .iter()
            .any(|grant| grant.scope == AGENT_WRITE_SCOPE),
        "bug: no agent-write grant was stored"
    );
}

/// The consent screen's "use another account" link starts the same request
/// over on the sign-in page, so it must not carry `pdpp:agent_write` either:
/// the sign-in page echoes the link's scope and the next authorize refuses
/// that scope from a client.
#[tokio::test]
async fn an_agent_write_screens_switch_account_link_carries_no_server_set_scope() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    read_parent(&world, &client).await;
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    let link = page
        .split("href=\"/oauth2/login?")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the screen links to signing in as another account");
    assert!(
        !link.contains("pdpp%3Aagent_write") && !link.contains("pdpp:agent_write"),
        "bug: the switch-account link carries the scope the server refuses from a client: {link}"
    );
}

/// Deny posted as a browser posts it, the screen's own fields included, is
/// answered `access_denied`, never `invalid_scope`.
#[tokio::test]
async fn an_agent_write_deny_posting_the_screens_own_scope_is_access_denied() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    read_parent(&world, &client).await;
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    let csrf = world
        .resources
        .auth
        .csrf_manager
        .generate_token(world.user.id)
        .unwrap();
    let challenge = challenge();
    let state = fresh_state();
    let mut form: Vec<(String, String)> = vec![
        ("response_type".to_owned(), "code".to_owned()),
        ("client_id".to_owned(), client.id.clone()),
        ("redirect_uri".to_owned(), REDIRECT.to_owned()),
        ("state".to_owned(), state),
        ("code_challenge".to_owned(), challenge),
        ("code_challenge_method".to_owned(), "S256".to_owned()),
        ("decision".to_owned(), "deny".to_owned()),
        ("csrf_token".to_owned(), csrf),
        (
            "scope".to_owned(),
            hidden_field(&page, "scope").unwrap_or_default(),
        ),
    ];
    for field in ["agent_write_digest", "review_digest"] {
        if let Some(digest) = hidden_field(&page, field) {
            form.push((field.to_owned(), digest));
        }
    }
    form.extend(extra.iter().filter(|(name, _)| name != "scope").cloned());
    let denied = AxumTestRequest::post("/oauth2/consent")
        .header("cookie", &hosted_sign_in(&world))
        .form(&borrowed(&form))
        .send(app(&world.resources))
        .await;
    assert_eq!(denied.status(), 303, "{}", denied.body_text());
    assert_eq!(
        param(&denied, "error"),
        "access_denied",
        "bug: a browser's Deny was refused for something else: {:?}",
        denied.header("location")
    );
}

/// The athlete approves a DPoP-bound request confirming with a passkey:
/// a profile grant of scope `pdpp:agent_write` beside the read grant, whose
/// code redeems only with its key's proof for an `agent_write` token bound
/// to the agent-write resource, and refreshes keeping that scope.
#[tokio::test]
async fn binding_a_mints_an_agent_write_token_bound_to_its_key() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let parent = read_parent(&world, &client).await;
    // The client's read token, minted while its read grant is its only one.
    let read_code = code_of(&approve_with(&world, &client, &[], Some("training_coach")).await);
    let (read_token, _) = tokens(&exchange(&world, &client, &read_code).await);
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    assert!(
        page.contains("asks to propose records (test wording)"),
        "bug: the write section is not shown: {page}"
    );
    assert!(
        !page.contains("(profile:read)") && !page.contains("(fitness:read)"),
        "bug: a write-only screen lists scopes it does not grant: {page}"
    );
    assert!(
        !page.contains("standing_policy") && !page.contains("admin_access"),
        "bug: an agent-write screen offered a policy or Admin access: {page}"
    );
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    assert_eq!(approved.status(), 303, "{}", approved.body_text());
    assert!(
        param(&approved, "error").is_empty(),
        "{:?}",
        approved.header("location")
    );
    let code = code_of(&approved);
    let grants = live_grants(&world).await;
    let profile = grants
        .iter()
        .find(|grant| grant.scope == AGENT_WRITE_SCOPE)
        .expect("bug: no profile grant was stored");
    assert!(
        grants.iter().any(|grant| grant.id == parent),
        "bug: the profile grant replaced the read grant"
    );
    assert!(
        profile
            .authorization_details
            .as_deref()
            .is_some_and(|document| document.contains("\"step_up_result\"")),
        "bug: the profile grant records no sign-in: {profile:?}"
    );
    assert!(
        profile.expires_at.is_some(),
        "bug: the profile grant never ends"
    );
    let unproven = redeem(&world, &client, &code, None).await;
    assert_ne!(
        unproven.status(),
        200,
        "bug: a DPoP-bound code redeemed without its proof"
    );

    // A second approval replaces the first: its own sign-in, its own end.
    let page = screen(&world, &client, &extra).await;
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    let code = code_of(&approved);
    let issued = redeem(&world, &client, &code, Some(A)).await;
    assert_eq!(issued.status(), 200, "{}", issued.body_text());
    let body: Value = serde_json::from_str(&issued.body_text()).unwrap();
    assert_eq!(body["token_type"], "DPoP", "{body}");
    let claims = insecure_decode::<Claims>(body["access_token"].as_str().unwrap())
        .unwrap()
        .claims;
    assert_eq!(claims.scope, AGENT_WRITE_SCOPE, "bug: the token's scope");
    assert_eq!(
        claims.pdpp_token_kind(),
        Some("agent_write"),
        "bug: the token's kind"
    );
    let live: Vec<_> = live_grants(&world)
        .await
        .into_iter()
        .filter(|grant| grant.scope == AGENT_WRITE_SCOPE)
        .collect();
    assert_eq!(
        live.len(),
        1,
        "bug: the second approval did not replace the first"
    );
    assert_ne!(
        live[0].id, profile.id,
        "bug: the second approval renewed the first in place"
    );
    assert_eq!(
        claims.client_grant_id.as_deref(),
        Some(live[0].id.as_str()),
        "bug: the token does not name the profile grant"
    );
    let rotated = AxumTestRequest::post("/oauth2/token")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", body["refresh_token"].as_str().unwrap()),
            ("client_id", client.id.as_str()),
            ("client_secret", client.secret.as_str()),
        ])
        .header(
            "dpop",
            &A.proof("POST", &issuer_url(&world, "/oauth2/token"), None)
                .unwrap(),
        )
        .send(app(&world.resources))
        .await;
    assert_eq!(rotated.status(), 200, "{}", rotated.body_text());
    let rotated: Value = serde_json::from_str(&rotated.body_text()).unwrap();
    let claims = insecure_decode::<Claims>(rotated["access_token"].as_str().unwrap())
        .unwrap()
        .claims;
    assert_eq!(
        claims.scope, AGENT_WRITE_SCOPE,
        "bug: a refresh dropped the scope"
    );

    // The token reads nothing: refused at /mcp and at the REST routes.
    let token = body["access_token"].as_str().unwrap();
    // The same request with the client's read token is served: the
    // refusal is the token's kind, not the request's shape.
    let served = mcp_list(&world, &format!("Bearer {read_token}"), None).await;
    assert_eq!(
        served.status(),
        200,
        "the read token is served: {}",
        served.body_text()
    );
    let proof = A
        .proof("POST", &format!("{}/mcp", mcp_origin(&world)), Some(token))
        .unwrap();
    let mcp = mcp_list(&world, &format!("DPoP {token}"), Some(&proof)).await;
    assert!(
        matches!(mcp.status(), 401 | 403),
        "bug: an agent_write token was admitted at /mcp: {} {}",
        mcp.status(),
        mcp.body_text()
    );
    // Unbound, so no proof can be what refuses it: still refused.
    let scopes = vec![AGENT_WRITE_SCOPE.to_owned()];
    let resource = write_resource(&world);
    let unbound = world
        .resources
        .auth
        .auth_manager
        .generate_oauth_access_token(
            &world.resources.auth.jwks_manager,
            &DelegatedGrant {
                client_id: &client.id,
                scopes: &scopes,
                audience: Some(&resource),
            },
            &world.user.id,
            Some(world.tenant_id.clone()),
        )
        .unwrap();
    let mcp = mcp_list(&world, &format!("Bearer {unbound}"), None).await;
    assert!(
        matches!(mcp.status(), 401 | 403),
        "bug: an unbound agent_write token was admitted at /mcp: {} {}",
        mcp.status(),
        mcp.body_text()
    );
    let rest = AxumTestRequest::get("/api/me/access-feed")
        .header("authorization", &format!("Bearer {token}"))
        .send(app(&world.resources))
        .await;
    assert!(
        matches!(rest.status(), 401 | 403),
        "bug: an agent_write token was admitted at /api: {} {}",
        rest.status(),
        rest.body_text()
    );
    let session = AxumTestRequest::get("/api/me/access-feed")
        .header("cookie", &world.cookie)
        .send(app(&world.resources))
        .await;
    assert_eq!(
        session.status(),
        200,
        "the route is served: {}",
        session.body_text()
    );
}

/// Introspection names the third kind, its key and the detail.
#[tokio::test]
async fn introspection_echoes_an_agent_write_token() {
    let introspector = format!("resource-server-{}", Uuid::new_v4().simple());
    let mut config = common::test_server_config();
    config.oauth2_server.introspection_clients = vec![introspector.clone()];
    let world = passkey_world_with(config).await;
    let secret = ClientRegistrationManager::new(world.resources.common.repos.oauth2_server.clone())
        .register_client_credentials_client(&introspector, "Resource server")
        .await
        .unwrap();
    word_agent_write(&world);
    let client = register(&world).await;
    let extra = profile_request(&world, Some(A));
    let page = screen(&world, &client, &extra).await;
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    let issued = redeem(&world, &client, &code_of(&approved), Some(A)).await;
    let body: Value = serde_json::from_str(&issued.body_text()).unwrap();
    let basic = STANDARD.encode(format!("{introspector}:{secret}"));
    let answer = AxumTestRequest::post("/oauth2/introspect")
        .header("authorization", &format!("Basic {basic}"))
        .form(&[("token", body["access_token"].as_str().unwrap())])
        .send(app(&world.resources))
        .await;
    assert_eq!(answer.status(), 200, "{}", answer.body_text());
    let answer: Value = serde_json::from_str(&answer.body_text()).unwrap();
    assert_eq!(answer["active"], true, "{answer}");
    assert_eq!(answer["pdpp_token_kind"], "agent_write", "{answer}");
    assert_eq!(answer["cnf"]["jkt"], A.thumbprint().unwrap(), "{answer}");
    assert_eq!(answer["scope"], AGENT_WRITE_SCOPE, "{answer}");
    assert!(
        answer["authorization_details"]
            .as_array()
            .is_some_and(|details| details.iter().any(|detail| detail["type"] == AGENT_WRITE)),
        "bug: introspection does not echo the agent-write detail: {answer}"
    );
}

/// A DPoP-bound request without `dpop_jkt` is refused before the screen.
#[tokio::test]
async fn binding_a_without_dpop_jkt_is_refused() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let refused = authorize(
        &world,
        &client,
        &hosted_sign_in(&world),
        &profile_request(&world, None),
    )
    .await;
    assert_eq!(
        param(&refused, "error"),
        "invalid_authorization_details",
        "{:?}",
        refused.header("location")
    );
}

/// An approval posted without a passkey confirmation stores nothing, under
/// either binding, whatever session posts it.
#[tokio::test]
async fn an_agent_write_approval_needs_a_passkey() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    read_parent(&world, &client).await;
    for extra in [
        profile_request(&world, Some(A)),
        package_request(&world, &[]),
    ] {
        let page = screen(&world, &client, &extra).await;
        let before = rows(&world).await.len();
        for cookie in [world.cookie.clone(), hosted_sign_in(&world)] {
            let approved = approve_proved(&world, &client, &cookie, &page, &extra, &[]).await;
            assert_eq!(
                param(&approved, "error"),
                "access_denied",
                "{:?}",
                approved.header("location")
            );
            assert!(
                param(&approved, "error_description").starts_with("passkey_required:"),
                "{:?}",
                approved.header("location")
            );
            assert_eq!(
                rows(&world).await.len(),
                before,
                "bug: an approval without a passkey stored a grant"
            );
        }
    }
}

/// Requests whose binding does not fit their resource are refused: a
/// combined request bound by `DPoP`, and `none` bound to the agent-write
/// resource.
#[tokio::test]
async fn a_binding_that_does_not_fit_its_resource_is_refused() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let combined = vec![
        (
            "authorization_details".to_owned(),
            json!([access_detail(&world, &Value::Null), write_detail("dpop")]).to_string(),
        ),
        ("resource".to_owned(), write_resource(&world)),
        ("dpop_jkt".to_owned(), A.thumbprint().unwrap()),
    ];
    let refused = authorize(&world, &client, &hosted_sign_in(&world), &combined).await;
    assert!(
        !param(&refused, "error").is_empty(),
        "bug: a combined DPoP request was accepted: {:?}",
        refused.header("location")
    );
    let none_to_write = vec![
        (
            "authorization_details".to_owned(),
            json!([write_detail("none")]).to_string(),
        ),
        ("resource".to_owned(), write_resource(&world)),
    ];
    let refused = authorize(&world, &client, &hosted_sign_in(&world), &none_to_write).await;
    assert_eq!(
        param(&refused, "error"),
        "invalid_target",
        "{:?}",
        refused.header("location")
    );
}

/// While the catalogue lacks the section's lines, an agent-write request is
/// refused before sign-in.
#[tokio::test]
async fn an_agent_write_request_is_refused_while_the_section_is_dark() {
    let world = passkey_world().await;
    let strings = &world.resources.mcp.messaging_strings_registry;
    for key in AGENT_WRITE_SCREEN_KEYS {
        strings.update(key, "en", String::new(), String::new());
    }
    let client = register(&world).await;
    let refused = authorize(
        &world,
        &client,
        &world.cookie,
        &profile_request(&world, Some(A)),
    )
    .await;
    assert_eq!(
        param(&refused, "error"),
        "invalid_authorization_details",
        "{:?}",
        refused.header("location")
    );
}

/// A section with one field unlabelled is dark too: the athlete never reads
/// a field by its wire name (plan §21.14).
#[tokio::test]
async fn an_agent_write_request_is_refused_while_a_field_has_no_label() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let strings = &world.resources.mcp.messaging_strings_registry;
    let unlabelled = format!("{HEALTH_FIELD_PREFIX}soreness");
    assert!(
        health_field_keys().contains(&unlabelled),
        "fixture: soreness is proposable"
    );
    strings.update(&unlabelled, "en", String::new(), String::new());
    let client = register(&world).await;
    let refused = authorize(
        &world,
        &client,
        &world.cookie,
        &profile_request(&world, Some(A)),
    )
    .await;
    assert_eq!(
        param(&refused, "error"),
        "invalid_authorization_details",
        "bug: a section was offered with a field unlabelled: {:?}",
        refused.header("location")
    );
}

/// Each field reads by its label on the screen, never by its wire name.
#[tokio::test]
async fn the_write_section_names_each_field_by_its_label() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let page = screen(&world, &client, &profile_request(&world, Some(A))).await;
    assert!(
        page.contains("healthFields.soreness (test label)"),
        "bug: soreness is not read by its label: {page}"
    );
}

// ============================================================================
// Binding B: a write child inside the MCP package
// ============================================================================

/// `none` alone needs a live read grant: refused with none, a child under
/// it otherwise, the code naming the parent.
#[tokio::test]
async fn binding_b2_is_a_write_child_of_the_live_read_grant() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let extra = package_request(&world, &[]);
    let page = screen(&world, &client, &extra).await;
    let refused = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    assert_eq!(
        param(&refused, "error"),
        "invalid_authorization_details",
        "bug: a write child with no package: {:?}",
        refused.header("location")
    );
    let parent = read_parent(&world, &client).await;
    let page = screen(&world, &client, &extra).await;
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    let code = code_of(&approved);
    let named = world
        .resources
        .common
        .repos
        .oauth2_server
        .peek_auth_code(&code, &client.id, REDIRECT, Timestamp::now())
        .await
        .unwrap()
        .expect("a live code")
        .client_grant_id;
    assert_eq!(
        named.as_deref(),
        Some(parent.as_str()),
        "bug: the code does not name the parent"
    );
    let child = write_child_of(&world, &parent)
        .await
        .expect("bug: no write child");
    assert_eq!(
        events(&world, &child).await,
        vec![GrantEvent::Issue],
        "bug: the write child has no issue receipt alone"
    );
    let (access, _) = tokens(&redeem(&world, &client, &code, None).await);
    let claims = insecure_decode::<Claims>(&access).unwrap().claims;
    assert_eq!(
        claims.pdpp_token_kind(),
        Some("client"),
        "bug: binding B minted a new kind"
    );
}

/// A combined request stores the read grant and its write child in one
/// approval, each with its `issue` receipt; a step-up approved after it
/// keeps the write child.
#[tokio::test]
async fn binding_b1_stores_the_package_and_a_step_up_keeps_its_write_child() {
    let world = passkey_world().await;
    word_agent_write(&world);
    let client = register(&world).await;
    let extra = package_request(&world, &[access_detail(&world, &Value::Null)]);
    let page = screen(&world, &client, &extra).await;
    assert!(
        page.contains("asks to propose records (test wording)") && page.contains("review_digest"),
        "bug: the combined screen lacks a section: {page}"
    );
    let approved = approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await;
    assert!(
        param(&approved, "error").is_empty(),
        "{:?}",
        approved.header("location")
    );
    code_of(&approved);
    let parent = live_grants(&world)
        .await
        .into_iter()
        .find(|grant| grant.client_id == client.id && grant.scope != AGENT_WRITE_SCOPE)
        .expect("bug: no read grant")
        .id;
    let child = write_child_of(&world, &parent)
        .await
        .expect("bug: no write child");
    assert_eq!(
        events(&world, &parent).await,
        vec![GrantEvent::Issue],
        "bug: the parent's receipts are not its issue alone"
    );
    assert_eq!(
        events(&world, &child).await,
        vec![GrantEvent::Issue],
        "bug: the write child's receipts are not its issue alone"
    );

    // A second write child replaces the first and leaves the parent.
    let extra = package_request(&world, &[]);
    let page = screen(&world, &client, &extra).await;
    code_of(&approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await);
    let second = write_child_of(&world, &parent)
        .await
        .expect("a write child");
    assert_ne!(
        second, child,
        "bug: the new write child did not replace the old"
    );
    assert_eq!(
        events(&world, &child).await.last(),
        Some(&GrantEvent::Revoke),
        "bug: the replaced write child has no revoke receipt"
    );
}

/// A write child and a step-up child live side by side under one parent:
/// approving either never ends the other, and a newer agent-write profile
/// grant is never taken for the parent a step-up sits under. A client holds
/// one agent-write grant of either binding: the write child ends its
/// profile grant.
#[tokio::test]
async fn a_step_up_and_a_write_child_never_end_each_other() {
    let (world, client, parent, _, _) = stepped_up_in(passkey_world().await, &Value::Null).await;
    word_agent_write(&world);
    // A newer profile grant of the same client: a step-up still finds the
    // read grant.
    let profile = store_profile_grant(&world, &client).await;
    let again = step_up_again(&world, &client).await;
    assert!(
        param(&again, "error").is_empty(),
        "bug: a step-up took the profile grant for its parent: {:?}",
        again.header("location")
    );
    let step_up = children(&world)
        .await
        .into_iter()
        .find(|child| child.terms.parent_grant_id == parent)
        .expect("bug: the step-up is not under the read grant")
        .grant
        .id;
    let extra = package_request(&world, &[]);
    let page = screen(&world, &client, &extra).await;
    code_of(&approve(&world, &client, &hosted_sign_in(&world), &page, &extra).await);
    let write = write_child_of(&world, &parent)
        .await
        .expect("bug: no write child");
    assert!(
        children(&world)
            .await
            .iter()
            .any(|child| child.grant.id == step_up),
        "bug: approving a write child ended the step-up child"
    );
    assert!(
        rows(&world)
            .await
            .iter()
            .any(|(id, _, _, live)| *id == profile && !*live),
        "bug: the write child left the client a second agent-write grant"
    );
    let again = step_up_again(&world, &client).await;
    assert!(
        param(&again, "error").is_empty(),
        "{:?}",
        again.header("location")
    );
    assert_eq!(
        write_child_of(&world, &parent).await.as_deref(),
        Some(write.as_str()),
        "bug: approving a step-up ended the write child"
    );
}
