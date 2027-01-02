// ABOUTME: Covers the OAuth 2.0 server repository against whichever backend DATABASE_URL names
// ABOUTME: Clients, single-use auth codes, rotated refresh tokens, single-use CSRF states, grants and device codes
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The OAuth 2.0 server's persistence is where the RFC 6749 single-use
//! guarantees live: an authorization code is exchanged once and only for the
//! client and redirect it was minted for (§4.1.2, §10.5), a refresh token
//! rotates once for its client, and a CSRF state is redeemed once (§10.12).
//! Every one of those is a single `UPDATE … RETURNING` statement, and both
//! backends must agree on every column that comes back.
//!
//! These run on `SQLite` and on `PostgreSQL`: `create_test_db` opens whichever
//! `DATABASE_URL` names, so the same assertions cover both.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    DeviceAuthorization, GrantActor, GrantApproval, OAuth2AuthCode, OAuth2Client,
    OAuth2RefreshToken, OAuth2State, OAuthClientGrant, PendingClientLimits, PendingClientStore,
};
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

/// Register a distinct client; the code, token and state tables all reference it.
async fn fresh_client(repos: &RepositoryRegistry) -> OAuth2Client {
    let client = OAuth2Client {
        id: Uuid::new_v4().to_string(),
        client_id: format!("client-{}", Uuid::new_v4()),
        client_secret_hash: "argon2-hash-placeholder".to_owned(),
        redirect_uris: vec![
            "https://app.example/callback".to_owned(),
            "http://localhost:3000/callback".to_owned(),
        ],
        grant_types: vec!["authorization_code".to_owned(), "refresh_token".to_owned()],
        response_types: vec!["code".to_owned()],
        client_name: Some("Repository Test Client".to_owned()),
        client_uri: None,
        scope: Some("read write".to_owned()),
        created_at: Timestamp::now(),
        expires_at: None,
    };
    let stored = repos
        .oauth2_server
        .store_pending_client(&client, &PendingClientLimits::ceiling(u64::MAX))
        .await
        .unwrap();
    assert_eq!(
        stored,
        PendingClientStore::Stored { evicted: 0 },
        "no ceiling can refuse a client under u64::MAX"
    );
    client
}

#[tokio::test]
async fn a_registered_client_reads_back_with_its_lists() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let client = fresh_client(repos).await;

    let stored = repos
        .oauth2_server
        .get_client(&client.client_id)
        .await
        .unwrap()
        .expect("the client just registered must read back");
    assert_eq!(stored.id, client.id);
    assert_eq!(stored.client_secret_hash, "argon2-hash-placeholder");
    assert_eq!(stored.redirect_uris, client.redirect_uris);
    assert_eq!(stored.grant_types, client.grant_types);
    assert_eq!(stored.response_types, vec!["code".to_owned()]);
    assert_eq!(
        stored.client_name.as_deref(),
        Some("Repository Test Client")
    );
    assert_eq!(stored.client_uri, None);
    assert_eq!(stored.scope.as_deref(), Some("read write"));
    assert_eq!(stored.expires_at, None);

    assert!(
        repos
            .oauth2_server
            .get_client("no-such-client")
            .await
            .unwrap()
            .is_none(),
        "an unknown client_id is None, not an error"
    );
}

#[tokio::test]
async fn an_auth_code_is_exchanged_once_and_only_by_its_client_and_redirect() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let client = fresh_client(repos).await;
    let user_id = Uuid::new_v4();
    let code = OAuth2AuthCode {
        code: format!("code-{}", Uuid::new_v4()),
        client_id: client.client_id.clone(),
        user_id,
        tenant_id: "tenant-a".to_owned(),
        redirect_uri: "https://app.example/callback".to_owned(),
        scope: Some("read".to_owned()),
        expires_at: Timestamp::now() + Elapsed::minutes(10),
        used: false,
        state: Some("xyz".to_owned()),
        code_challenge: Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_owned()),
        code_challenge_method: Some("S256".to_owned()),
        resource: Some("https://mcp.example".to_owned()),
        client_grant_id: None,
        dpop_jkt: None,
    };
    repos.oauth2_server.store_auth_code(&code).await.unwrap();

    assert!(
        repos
            .oauth2_server
            .consume_auth_code(
                &code.code,
                &client.client_id,
                "https://elsewhere.example/callback",
                Timestamp::now()
            )
            .await
            .unwrap()
            .is_none(),
        "a redirect_uri other than the one the code was issued for matches nothing"
    );
    assert!(
        repos
            .oauth2_server
            .consume_auth_code(
                &code.code,
                "another-client",
                &code.redirect_uri,
                Timestamp::now()
            )
            .await
            .unwrap()
            .is_none(),
        "another client cannot exchange the code"
    );

    let consumed = repos
        .oauth2_server
        .consume_auth_code(
            &code.code,
            &client.client_id,
            &code.redirect_uri,
            Timestamp::now(),
        )
        .await
        .unwrap()
        .expect("the right client with the right redirect exchanges the code");
    assert_eq!(consumed.user_id, user_id);
    assert_eq!(consumed.tenant_id, "tenant-a");
    assert_eq!(consumed.scope.as_deref(), Some("read"));
    assert_eq!(consumed.state.as_deref(), Some("xyz"));
    assert_eq!(
        consumed.code_challenge.as_deref(),
        Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
    );
    assert_eq!(consumed.code_challenge_method.as_deref(), Some("S256"));
    assert_eq!(
        consumed.resource.as_deref(),
        Some("https://mcp.example"),
        "the RFC 8707 resource the code was bound to reaches the token endpoint"
    );
    assert!(consumed.used, "the returned row is the row after the flip");
    assert_eq!(
        consumed.expires_at.epoch_seconds(),
        code.expires_at.epoch_seconds(),
        "expires_at round-trips to the second"
    );

    assert!(
        repos
            .oauth2_server
            .consume_auth_code(
                &code.code,
                &client.client_id,
                &code.redirect_uri,
                Timestamp::now()
            )
            .await
            .unwrap()
            .is_none(),
        "a second exchange of the same code matches nothing"
    );

    let expired = OAuth2AuthCode {
        code: format!("code-{}", Uuid::new_v4()),
        expires_at: Timestamp::now() - Elapsed::seconds(1),
        ..code
    };
    repos.oauth2_server.store_auth_code(&expired).await.unwrap();
    assert!(
        repos
            .oauth2_server
            .consume_auth_code(
                &expired.code,
                &client.client_id,
                &expired.redirect_uri,
                Timestamp::now()
            )
            .await
            .unwrap()
            .is_none(),
        "an expired code is never exchanged"
    );
}

#[tokio::test]
async fn a_refresh_token_rotates_once_for_its_client_and_is_stored_hashed() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let client = fresh_client(repos).await;
    let user_id = Uuid::new_v4();
    let raw = format!("rt-{}", Uuid::new_v4());
    let token = OAuth2RefreshToken {
        token: SecretString::from(raw.clone()),
        client_id: client.client_id.clone(),
        user_id,
        tenant_id: "tenant-b".to_owned(),
        scope: Some("read write".to_owned()),
        expires_at: Timestamp::now() + Elapsed::days(30),
        created_at: Timestamp::now(),
        revoked: false,
        family_id: "test-family".to_owned(),
        family_created_at: None,
        resource: Some("https://mcp.example".to_owned()),
        client_grant_id: None,
        dpop_jkt: None,
    };
    repos
        .oauth2_server
        .store_refresh_token(&token)
        .await
        .unwrap();

    let stored = repos
        .oauth2_server
        .get_refresh_token_by_value(&raw)
        .await
        .unwrap()
        .expect("the token reads back by its raw value");
    assert_ne!(
        stored.token.expose_secret(),
        raw,
        "only the HMAC of the token is stored"
    );
    assert_eq!(stored.user_id, user_id);
    assert_eq!(stored.tenant_id, "tenant-b");
    assert_eq!(stored.scope.as_deref(), Some("read write"));
    assert_eq!(stored.resource.as_deref(), Some("https://mcp.example"));
    assert!(!stored.revoked);

    assert!(
        repos
            .oauth2_server
            .consume_refresh_token(&raw, "another-client", Timestamp::now())
            .await
            .unwrap()
            .is_none(),
        "another client cannot rotate the token"
    );

    let rotated = repos
        .oauth2_server
        .consume_refresh_token(&raw, &client.client_id, Timestamp::now())
        .await
        .unwrap()
        .expect("the owning client rotates the token");
    assert!(
        rotated.revoked,
        "the returned row is the row after the flip"
    );
    assert_eq!(rotated.user_id, user_id);
    assert_eq!(rotated.client_id, client.client_id);
    assert_eq!(
        rotated.resource.as_deref(),
        Some("https://mcp.example"),
        "rotation reads the grant's resource binding back"
    );

    assert!(
        repos
            .oauth2_server
            .consume_refresh_token(&raw, &client.client_id, Timestamp::now())
            .await
            .unwrap()
            .is_none(),
        "a replayed refresh token matches nothing"
    );
    assert!(
        repos
            .oauth2_server
            .get_refresh_token_by_value(&raw)
            .await
            .unwrap()
            .expect("a revoked token still reads back")
            .revoked
    );
}

#[tokio::test]
async fn a_csrf_state_is_redeemed_once_for_its_client_with_its_pkce_pair() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let client = fresh_client(repos).await;
    let user_id = Uuid::new_v4();
    let state = OAuth2State {
        state: format!("state-{}", Uuid::new_v4()),
        client_id: client.client_id.clone(),
        user_id: Some(user_id),
        tenant_id: Some("tenant-c".to_owned()),
        redirect_uri: "https://app.example/callback".to_owned(),
        scope: Some("read".to_owned()),
        code_challenge: Some("challenge".to_owned()),
        code_challenge_method: Some("S256".to_owned()),
        created_at: Timestamp::now(),
        expires_at: Timestamp::now() + Elapsed::minutes(10),
        used: false,
    };
    repos.oauth2_server.store_state(&state).await.unwrap();

    assert!(
        repos
            .oauth2_server
            .consume_state(&state.state, "another-client", Timestamp::now())
            .await
            .unwrap()
            .is_none(),
        "a state is bound to the client it was minted for"
    );

    let consumed = repos
        .oauth2_server
        .consume_state(&state.state, &client.client_id, Timestamp::now())
        .await
        .unwrap()
        .expect("the owning client redeems the state");
    assert_eq!(consumed.user_id, Some(user_id));
    assert_eq!(consumed.tenant_id.as_deref(), Some("tenant-c"));
    assert_eq!(consumed.redirect_uri, "https://app.example/callback");
    assert_eq!(consumed.code_challenge.as_deref(), Some("challenge"));
    assert_eq!(consumed.code_challenge_method.as_deref(), Some("S256"));
    assert!(consumed.used);

    assert!(
        repos
            .oauth2_server
            .consume_state(&state.state, &client.client_id, Timestamp::now())
            .await
            .unwrap()
            .is_none(),
        "a replayed state matches nothing"
    );

    let anonymous = OAuth2State {
        state: format!("state-{}", Uuid::new_v4()),
        user_id: None,
        tenant_id: None,
        ..state
    };
    repos.oauth2_server.store_state(&anonymous).await.unwrap();
    let consumed = repos
        .oauth2_server
        .consume_state(&anonymous.state, &client.client_id, Timestamp::now())
        .await
        .unwrap()
        .expect("a state minted before the user is known still redeems");
    assert_eq!(consumed.user_id, None);
    assert_eq!(consumed.tenant_id, None);
}

#[tokio::test]
async fn a_client_grant_is_idempotent_and_revocable_by_its_owner_only() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let client = fresh_client(repos).await;
    let user_id = Uuid::new_v4().to_string();
    let grant = OAuthClientGrant {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.clone(),
        tenant_id: "tenant-d".to_owned(),
        client_id: client.client_id.clone(),
        scope: "read".to_owned(),
        granted_at: Timestamp::now(),
        revoked_at: None,
        consent_version: Some("text-v1".to_owned()),
        consent_locale: Some("fr".to_owned()),
        authorization_details: None,
        expires_at: None,
    };
    let stored = repos
        .oauth2_server
        .store_client_grant(&grant, &GrantApproval::by_user())
        .await
        .unwrap();
    assert_eq!(stored, grant.id, "a new grant is stored under its own id");
    // Approved again under a newer consent text, read in English.
    let again = OAuthClientGrant {
        id: Uuid::new_v4().to_string(),
        consent_version: Some("text-v2".to_owned()),
        consent_locale: Some("en".to_owned()),
        ..grant.clone()
    };
    let restored = repos
        .oauth2_server
        .store_client_grant(&again, &GrantApproval::by_user())
        .await
        .unwrap();
    assert_eq!(
        restored, grant.id,
        "a re-consent reports the row that holds the grant, not the id it offered"
    );

    let listed = repos
        .oauth2_server
        .list_client_grants(&user_id, "tenant-d")
        .await
        .unwrap();
    assert_eq!(listed.len(), 1, "re-consent is not a second grant");
    assert_eq!(listed[0].id, grant.id, "the first grant is the one kept");
    assert_eq!(
        (
            listed[0].consent_version.as_deref(),
            listed[0].consent_locale.as_deref()
        ),
        (Some("text-v2"), Some("en")),
        "bug: the kept grant records the consent text it was last approved under"
    );
    assert_eq!(listed[0].client_id, client.client_id);
    assert_eq!(listed[0].scope, "read");
    assert_eq!(listed[0].revoked_at, None);
    assert!(
        (listed[0].granted_at - Timestamp::now())
            .num_seconds()
            .abs()
            < 60,
        "granted_at is stamped by the database, got {}",
        listed[0].granted_at
    );

    let found = repos
        .oauth2_server
        .find_active_client_grant(&user_id, "tenant-d", &client.client_id, "read")
        .await
        .unwrap()
        .expect("the active grant is found by its four-part key");
    assert_eq!(found.id, grant.id);
    assert!(
        repos
            .oauth2_server
            .find_active_client_grant(&user_id, "tenant-d", &client.client_id, "write")
            .await
            .unwrap()
            .is_none(),
        "a different scope is a different grant"
    );

    assert!(
        !repos
            .oauth2_server
            .revoke_client_grant(&grant.id, "someone-else", "tenant-d", GrantActor::User)
            .await
            .unwrap(),
        "another user cannot revoke the grant"
    );
    assert!(
        repos
            .oauth2_server
            .revoke_client_grant(&grant.id, &user_id, "tenant-d", GrantActor::User)
            .await
            .unwrap(),
        "the owner revokes it"
    );
    assert!(
        !repos
            .oauth2_server
            .revoke_client_grant(&grant.id, &user_id, "tenant-d", GrantActor::User)
            .await
            .unwrap(),
        "revoking twice changes nothing"
    );
    assert!(repos
        .oauth2_server
        .find_active_client_grant(&user_id, "tenant-d", &client.client_id, "read")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_device_authorization_is_approved_once_and_consumed_once() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let now = Timestamp::now().epoch_seconds();
    let da = DeviceAuthorization {
        device_code_hash: format!("hash-{}", Uuid::new_v4()),
        user_code: format!("UC-{}", &Uuid::new_v4().to_string()[..8]),
        status: "pending".to_owned(),
        approved_by: None,
        created_at: now,
        expires_at: now + 600,
        client_address: Some("203.0.113.7".to_owned()),
        client_agent: Some("pierre-cli on macOS".to_owned()),
    };
    repos
        .oauth2_server
        .create_device_authorization(&da)
        .await
        .unwrap();

    let pending = repos
        .oauth2_server
        .get_device_authorization_by_code_hash(&da.device_code_hash)
        .await
        .unwrap()
        .expect("the authorization reads back by its device code hash");
    assert_eq!(pending.user_code, da.user_code);
    assert_eq!(pending.status, "pending");
    assert_eq!(pending.approved_by, None);
    assert_eq!(pending.created_at, now);
    assert_eq!(pending.expires_at, now + 600);
    assert_eq!(
        (
            pending.client_address.as_deref(),
            pending.client_agent.as_deref()
        ),
        (Some("203.0.113.7"), Some("pierre-cli on macOS")),
        "who started the login reads back"
    );

    assert!(repos
        .oauth2_server
        .approve_device_authorization(&da.user_code, "admin@example.com")
        .await
        .unwrap());
    assert!(
        !repos
            .oauth2_server
            .approve_device_authorization(&da.user_code, "someone@example.com")
            .await
            .unwrap(),
        "an approved authorization is no longer pending"
    );
    assert!(
        !repos
            .oauth2_server
            .deny_device_authorization(&da.user_code)
            .await
            .unwrap(),
        "nor can it be denied afterwards"
    );

    let approved = repos
        .oauth2_server
        .get_device_authorization_by_user_code(&da.user_code)
        .await
        .unwrap()
        .expect("the authorization reads back by its user code");
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.approved_by.as_deref(), Some("admin@example.com"));
    assert_eq!(approved.device_code_hash, da.device_code_hash);

    assert!(repos
        .oauth2_server
        .delete_device_authorization(&da.device_code_hash)
        .await
        .unwrap());
    assert!(
        !repos
            .oauth2_server
            .delete_device_authorization(&da.device_code_hash)
            .await
            .unwrap(),
        "a second poll cannot consume it again"
    );
    assert!(repos
        .oauth2_server
        .get_device_authorization_by_user_code(&da.user_code)
        .await
        .unwrap()
        .is_none());
}

/// A device authorization with `user_code`, opened at `created_at` and
/// expiring at `expires_at` (epoch seconds).
fn device_authorization(user_code: &str, created_at: i64, expires_at: i64) -> DeviceAuthorization {
    DeviceAuthorization {
        device_code_hash: format!("hash-{}", Uuid::new_v4()),
        user_code: user_code.to_owned(),
        status: "pending".to_owned(),
        approved_by: None,
        created_at,
        expires_at,
        client_address: None,
        client_agent: None,
    }
}

/// Nothing consumes a login its device stopped polling for, so opening a new
/// one deletes every authorization already past its expiry (carnet#1589):
/// the abandoned one, the approved one nobody collected, and the one
/// expiring this very second, which the token endpoint refuses too. A login
/// still inside its window stays, whatever its state, and so does the new
/// one.
#[tokio::test]
async fn opening_a_device_authorization_sweeps_the_expired_ones_and_no_live_one() {
    let db = create_test_db().await.unwrap();
    let store = &db.repositories().oauth2_server;
    let now = Timestamp::now().epoch_seconds();
    // All five were opened before any of them expired, so opening one
    // swept none of the others.
    let opened_at = now - 1200;
    let abandoned = device_authorization("UC-ABANDONED", opened_at, now - 600);
    let uncollected = device_authorization("UC-UNCOLLECTED", opened_at, now - 1);
    let on_the_second = device_authorization("UC-ON-THE-SECOND", opened_at, now);
    let live = device_authorization("UC-LIVE", opened_at, now + 300);
    let live_approved = device_authorization("UC-LIVE-APPROVED", opened_at, now + 1);
    for da in [
        &abandoned,
        &uncollected,
        &on_the_second,
        &live,
        &live_approved,
    ] {
        store.create_device_authorization(da).await.unwrap();
    }
    for approved in [&uncollected, &live_approved] {
        assert!(store
            .approve_device_authorization(&approved.user_code, "an-admin-id")
            .await
            .unwrap());
    }
    for da in [
        &abandoned,
        &uncollected,
        &on_the_second,
        &live,
        &live_approved,
    ] {
        assert!(
            store
                .get_device_authorization_by_user_code(&da.user_code)
                .await
                .unwrap()
                .is_some(),
            "{} is stored before the next login opens",
            da.user_code
        );
    }

    let opened = device_authorization("UC-OPENED", now, now + 600);
    store.create_device_authorization(&opened).await.unwrap();

    for swept in [&abandoned, &uncollected, &on_the_second] {
        assert!(
            store
                .get_device_authorization_by_code_hash(&swept.device_code_hash)
                .await
                .unwrap()
                .is_none(),
            "{} expired and is gone",
            swept.user_code
        );
    }
    for kept in [&live, &live_approved, &opened] {
        assert!(
            store
                .get_device_authorization_by_code_hash(&kept.device_code_hash)
                .await
                .unwrap()
                .is_some(),
            "{} is still inside its window",
            kept.user_code
        );
    }
    let still_approved = store
        .get_device_authorization_by_user_code(&live_approved.user_code)
        .await
        .unwrap()
        .expect("the live approved login");
    assert_eq!(still_approved.status, "approved");
}

#[tokio::test]
async fn a_client_grant_keeps_its_details_and_expiry_and_is_read_by_its_owner() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let client = fresh_client(repos).await;
    let user_id = Uuid::new_v4().to_string();
    let expires_at = Timestamp::now() + Elapsed::days(30);
    let grant = OAuthClientGrant {
        id: Uuid::new_v4().to_string(),
        user_id: user_id.clone(),
        tenant_id: "tenant-e".to_owned(),
        client_id: client.client_id.clone(),
        scope: "read".to_owned(),
        granted_at: Timestamp::now(),
        revoked_at: None,
        consent_version: Some("text-v1".to_owned()),
        consent_locale: Some("en".to_owned()),
        authorization_details: Some(r#"{"preset":"sleep_coach"}"#.to_owned()),
        expires_at: Some(expires_at),
    };
    let id = repos
        .oauth2_server
        .store_client_grant(&grant, &GrantApproval::by_user())
        .await
        .unwrap();
    // A re-consent offering other details keeps the row's own.
    repos
        .oauth2_server
        .store_client_grant(
            &OAuthClientGrant {
                id: Uuid::new_v4().to_string(),
                authorization_details: None,
                expires_at: None,
                ..grant.clone()
            },
            &GrantApproval::by_user(),
        )
        .await
        .unwrap();

    let read = repos
        .oauth2_server
        .get_client_grant(&id, &user_id, "tenant-e")
        .await
        .unwrap()
        .expect("the owner reads its grant");
    assert_eq!(
        read.authorization_details.as_deref(),
        Some(r#"{"preset":"sleep_coach"}"#),
        "bug: the grant's details did not read back"
    );
    assert_eq!(
        read.expires_at.map(Timestamp::epoch_seconds),
        Some(expires_at.epoch_seconds()),
        "bug: the grant's expiry did not read back"
    );
    for (user, tenant) in [
        (Uuid::new_v4().to_string(), "tenant-e"),
        (user_id.clone(), "tenant-other"),
    ] {
        assert!(
            repos
                .oauth2_server
                .get_client_grant(&id, &user, tenant)
                .await
                .unwrap()
                .is_none(),
            "a grant is read only by the user and tenant that hold it"
        );
    }

    let standing = repos
        .oauth2_server
        .client_grant_standing(&user_id, "tenant-e", &client.client_id)
        .await
        .unwrap();
    assert_eq!(
        standing.grants.len(),
        1,
        "bug: the standing does not list the one live grant"
    );
    assert_eq!(
        standing.grants[0].id, id,
        "bug: the standing lists another grant"
    );
    assert_eq!(
        standing.grants[0].authorization_details.as_deref(),
        Some(r#"{"preset":"sleep_coach"}"#),
        "bug: the standing lost the grant's details"
    );
}
