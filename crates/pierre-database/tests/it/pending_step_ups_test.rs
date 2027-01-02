// ABOUTME: carnet#1833 — an in-app step-up ask is one row per parent and kind, its owner's alone, and gone with its expiry or its parent
// ABOUTME: Runs on whichever backend DATABASE_URL names: a re-record unions streams, a revoked parent hides the ask, a deleted one cascades

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::{
    GrantActor, GrantApproval, OAuth2Client, OAuthClientGrant, PendingClientLimits,
    PendingClientStore, PendingStepUpKind, PENDING_STEP_UP_TTL_SECS,
};
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::NewPendingStepUp;
use pierre_database::RepositoryRegistry;
use pierre_test_support::db::create_test_db;
use uuid::Uuid;

const SCOPE: &str = "fitness:read";
const TOOL: &str = "get_health_records";

/// Run `$body` with `$pool` bound to the test database's pool, whichever
/// engine it is.
macro_rules! on_pool {
    ($db:expr, |$pool:ident| $body:expr) => {
        match $db.backend() {
            DatabaseBackend::SQLite(sqlite) => {
                let $pool = sqlite.pool();
                $body
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(postgres) => {
                let $pool = postgres.pool();
                $body
            }
        }
    };
}

/// An instant with whole seconds, so it reads back exactly on both engines.
fn now() -> Timestamp {
    Timestamp::now().trunc_subsecs(0)
}

fn streams(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// One athlete in one tenant, and the app they connected.
struct Fixture {
    user: String,
    tenant: String,
    client: String,
}

impl Fixture {
    async fn new(repos: &RepositoryRegistry) -> Self {
        let client = OAuth2Client {
            id: Uuid::new_v4().to_string(),
            client_id: format!("client-{}", Uuid::new_v4()),
            client_secret_hash: "argon2-hash-placeholder".to_owned(),
            redirect_uris: vec!["https://app.example/callback".to_owned()],
            grant_types: vec!["authorization_code".to_owned(), "refresh_token".to_owned()],
            response_types: vec!["code".to_owned()],
            client_name: Some("Step-up Ask Client".to_owned()),
            client_uri: None,
            scope: Some("read".to_owned()),
            created_at: Timestamp::now(),
            expires_at: None,
        };
        assert!(
            repos
                .oauth2_server
                .store_pending_client(&client, &PendingClientLimits::ceiling(u64::MAX))
                .await
                .unwrap()
                == PendingClientStore::Stored { evicted: 0 },
            "premise: an unbounded ceiling stores the client"
        );
        Self {
            user: Uuid::new_v4().to_string(),
            tenant: format!("tenant-{}", Uuid::new_v4()),
            client: client.client_id,
        }
    }

    /// The athlete's live read grant to the app: the parent an ask names.
    async fn parent(&self, repos: &RepositoryRegistry) -> String {
        repos
            .oauth2_server
            .store_client_grant(
                &OAuthClientGrant {
                    id: Uuid::new_v4().to_string(),
                    user_id: self.user.clone(),
                    tenant_id: self.tenant.clone(),
                    client_id: self.client.clone(),
                    scope: SCOPE.to_owned(),
                    granted_at: Timestamp::now(),
                    revoked_at: None,
                    consent_version: None,
                    consent_locale: None,
                    authorization_details: Some("{}".to_owned()),
                    expires_at: None,
                },
                &GrantApproval::by_user(),
            )
            .await
            .unwrap()
    }

    fn ask<'ask>(
        &'ask self,
        parent: &'ask str,
        kind: PendingStepUpKind,
        named: &'ask [String],
        tool_name: &'ask str,
    ) -> NewPendingStepUp<'ask> {
        NewPendingStepUp {
            tenant_id: &self.tenant,
            user_id: &self.user,
            client_id: &self.client,
            parent_grant_id: parent,
            kind,
            streams: named,
            tool_name,
        }
    }
}

/// How many `pending_step_ups` rows name `parent`, live or not.
async fn stored_asks(db: &Database, parent: &str) -> i64 {
    const SQL: &str = "SELECT COUNT(*) FROM pending_step_ups WHERE parent_grant_id = $1";
    on_pool!(db, |pool| sqlx::query_scalar::<_, i64>(SQL)
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap())
}

/// A refused retry, and a refused call on another stream, record into the
/// one ask: it keeps its id and first record, unions the streams in the
/// order they were named, takes the last tool, and moves its refusal and
/// expiry. Each kind is its own ask.
#[tokio::test]
async fn a_re_record_unions_the_streams_and_moves_the_expiry() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let app = Fixture::new(repos).await;
    let parent = app.parent(repos).await;
    let first = now();
    let later = first + Elapsed::minutes(5);

    let labs = streams(&["labs"]);
    let id = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, "get_labs"),
            first,
        )
        .await
        .unwrap()
        .expect("bug: an ask under a live parent was not recorded");

    let wider = streams(&["vital_signs", "labs"]);
    let again = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &wider, TOOL),
            later,
        )
        .await
        .unwrap();
    assert_eq!(
        again.as_deref(),
        Some(id.as_str()),
        "bug: a re-record made a second ask"
    );

    let listed = repos
        .pending_step_ups
        .list_live_pending_step_ups(&app.user, &app.tenant, later)
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        1,
        "bug: one parent and kind listed {listed:?}"
    );
    let ask = &listed[0];
    assert_eq!(ask.id, id, "bug: the listed ask is not the recorded one");
    assert_eq!(ask.tenant_id, app.tenant, "bug: tenant");
    assert_eq!(ask.user_id, app.user, "bug: user");
    assert_eq!(ask.client_id, app.client, "bug: client");
    assert_eq!(ask.parent_grant_id, parent, "bug: parent");
    assert_eq!(ask.kind, PendingStepUpKind::OneOffRead, "bug: kind");
    assert_eq!(
        ask.streams,
        streams(&["labs", "vital_signs"]),
        "bug: the streams were not unioned in the order named"
    );
    assert_eq!(
        ask.tool_name, TOOL,
        "bug: the last refused tool was not kept"
    );
    assert_eq!(ask.created_at, first, "bug: the first record moved");
    assert_eq!(ask.refused_at, later, "bug: the refusal did not move");
    assert_eq!(
        ask.expires_at,
        later + Elapsed::seconds(PENDING_STEP_UP_TTL_SECS),
        "bug: the expiry did not move with the refusal"
    );

    let write = streams(&["body_weight"]);
    let write_id = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(
                &parent,
                PendingStepUpKind::AgentWrite,
                &write,
                "propose_health_records",
            ),
            later,
        )
        .await
        .unwrap()
        .expect("bug: a write ask under a live parent was not recorded");
    assert_ne!(write_id, id, "bug: a write ask joined the read ask");
    let kinds: Vec<PendingStepUpKind> = repos
        .pending_step_ups
        .list_live_pending_step_ups(&app.user, &app.tenant, later)
        .await
        .unwrap()
        .iter()
        .map(|ask| ask.kind)
        .collect();
    assert_eq!(kinds.len(), 2, "bug: each kind is its own ask: {kinds:?}");
    assert!(
        kinds.contains(&PendingStepUpKind::OneOffRead)
            && kinds.contains(&PendingStepUpKind::AgentWrite),
        "bug: a kind is missing: {kinds:?}"
    );
}

/// An ask is read and deleted only by its athlete in its tenant: another
/// tenant of the same athlete, and another athlete, list, get and delete
/// nothing. Its athlete gets it, declines it once, and deletes a client's
/// asks of one kind.
#[tokio::test]
async fn an_ask_is_its_athletes_alone_in_its_tenant() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let app = Fixture::new(repos).await;
    let parent = app.parent(repos).await;
    let t = now();
    let labs = streams(&["labs"]);
    let id = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL),
            t,
        )
        .await
        .unwrap()
        .unwrap();

    let other_tenant = format!("tenant-{}", Uuid::new_v4());
    let stranger = Uuid::new_v4().to_string();
    for (user, tenant) in [(&app.user, &other_tenant), (&stranger, &app.tenant)] {
        assert!(
            repos
                .pending_step_ups
                .list_live_pending_step_ups(user, tenant, t)
                .await
                .unwrap()
                .is_empty(),
            "bug: {user} in {tenant} listed another's ask"
        );
        assert_eq!(
            repos
                .pending_step_ups
                .get_pending_step_up(&id, user, tenant, t)
                .await
                .unwrap(),
            None,
            "bug: {user} in {tenant} read another's ask"
        );
        assert!(
            !repos
                .pending_step_ups
                .delete_pending_step_up(&id, user, tenant)
                .await
                .unwrap(),
            "bug: {user} in {tenant} deleted another's ask"
        );
        assert_eq!(
            repos
                .pending_step_ups
                .delete_pending_step_ups_for_client(
                    user,
                    tenant,
                    &app.client,
                    PendingStepUpKind::OneOffRead,
                )
                .await
                .unwrap(),
            0,
            "bug: {user} in {tenant} cleared another's asks"
        );
    }

    let ask = repos
        .pending_step_ups
        .get_pending_step_up(&id, &app.user, &app.tenant, t)
        .await
        .unwrap()
        .expect("bug: the athlete cannot read their own ask");
    assert_eq!(ask.streams, labs, "bug: the read ask's streams");

    // Recording under another athlete's parent, or naming another client,
    // records nothing.
    let foreign = NewPendingStepUp {
        user_id: &stranger,
        ..app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL)
    };
    assert_eq!(
        repos
            .pending_step_ups
            .record_pending_step_up(&foreign, t)
            .await
            .unwrap(),
        None,
        "bug: an ask was recorded under another athlete's parent"
    );
    let other_client = NewPendingStepUp {
        client_id: "another-client",
        ..app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL)
    };
    assert_eq!(
        repos
            .pending_step_ups
            .record_pending_step_up(&other_client, t)
            .await
            .unwrap(),
        None,
        "bug: an ask was recorded naming a client the parent is not"
    );

    assert!(
        repos
            .pending_step_ups
            .delete_pending_step_up(&id, &app.user, &app.tenant)
            .await
            .unwrap(),
        "bug: the athlete could not decline their own ask"
    );
    assert!(
        !repos
            .pending_step_ups
            .delete_pending_step_up(&id, &app.user, &app.tenant)
            .await
            .unwrap(),
        "bug: an ask was deleted twice"
    );

    let write = streams(&["body_weight"]);
    for kind in [PendingStepUpKind::OneOffRead, PendingStepUpKind::AgentWrite] {
        repos
            .pending_step_ups
            .record_pending_step_up(&app.ask(&parent, kind, &write, TOOL), t)
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        repos
            .pending_step_ups
            .delete_pending_step_ups_for_client(
                &app.user,
                &app.tenant,
                &app.client,
                PendingStepUpKind::AgentWrite,
            )
            .await
            .unwrap(),
        1,
        "bug: the client's write ask was not the one cleared"
    );
    let left = repos
        .pending_step_ups
        .list_live_pending_step_ups(&app.user, &app.tenant, t)
        .await
        .unwrap();
    assert_eq!(left.len(), 1, "bug: {left:?}");
    assert_eq!(
        left[0].kind,
        PendingStepUpKind::OneOffRead,
        "bug: clearing the write ask took the read ask"
    );
}

/// An ask expired at the list's instant is not offered and is deleted by
/// that list; one recorded again after it expired starts afresh rather than
/// widening the stale streams.
#[tokio::test]
async fn an_expired_ask_is_gone_after_a_list() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let app = Fixture::new(repos).await;
    let parent = app.parent(repos).await;
    let t = now();
    let refused = t - Elapsed::seconds(PENDING_STEP_UP_TTL_SECS + 60);

    let labs = streams(&["labs"]);
    let stale = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL),
            refused,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_asks(&db, &parent).await, 1, "premise: recorded");
    assert_eq!(
        repos
            .pending_step_ups
            .get_pending_step_up(&stale, &app.user, &app.tenant, t)
            .await
            .unwrap(),
        None,
        "bug: an expired ask was read"
    );
    assert!(
        repos
            .pending_step_ups
            .list_live_pending_step_ups(&app.user, &app.tenant, t)
            .await
            .unwrap()
            .is_empty(),
        "bug: an expired ask was listed"
    );
    assert_eq!(
        stored_asks(&db, &parent).await,
        0,
        "bug: the list left the expired ask stored"
    );

    let first = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL),
            refused,
        )
        .await
        .unwrap()
        .unwrap();
    let vitals = streams(&["vital_signs"]);
    let fresh = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &vitals, TOOL),
            t,
        )
        .await
        .unwrap()
        .unwrap();
    assert_ne!(
        fresh, first,
        "bug: an expired ask was widened, not replaced"
    );
    let listed = repos
        .pending_step_ups
        .list_live_pending_step_ups(&app.user, &app.tenant, t)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1, "bug: {listed:?}");
    assert_eq!(
        listed[0].streams, vitals,
        "bug: the expired ask's streams were carried over"
    );
    assert_eq!(
        listed[0].created_at, t,
        "bug: the fresh ask kept the old record"
    );
}

/// A revoked parent hides its ask from the list and the read, and nothing
/// more is recorded under it.
#[tokio::test]
async fn a_revoked_parent_hides_the_ask() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let app = Fixture::new(repos).await;
    let parent = app.parent(repos).await;
    let t = now();
    let labs = streams(&["labs"]);
    let id = repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL),
            t,
        )
        .await
        .unwrap()
        .unwrap();

    assert!(
        repos
            .oauth2_server
            .revoke_client_grant(&parent, &app.user, &app.tenant, GrantActor::User)
            .await
            .unwrap(),
        "premise: the athlete revoked the parent"
    );

    assert!(
        repos
            .pending_step_ups
            .list_live_pending_step_ups(&app.user, &app.tenant, t)
            .await
            .unwrap()
            .is_empty(),
        "bug: an ask under a revoked parent was listed"
    );
    assert_eq!(
        repos
            .pending_step_ups
            .get_pending_step_up(&id, &app.user, &app.tenant, t)
            .await
            .unwrap(),
        None,
        "bug: an ask under a revoked parent was read"
    );
    assert_eq!(
        repos
            .pending_step_ups
            .record_pending_step_up(
                &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL),
                t,
            )
            .await
            .unwrap(),
        None,
        "bug: an ask was recorded under a revoked parent"
    );
}

/// Deleting the client deletes its grants, and the parent's foreign key
/// takes the ask with it.
#[tokio::test]
async fn deleting_the_parent_grant_deletes_the_ask() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let app = Fixture::new(repos).await;
    let parent = app.parent(repos).await;
    let t = now();
    let labs = streams(&["labs"]);
    repos
        .pending_step_ups
        .record_pending_step_up(
            &app.ask(&parent, PendingStepUpKind::OneOffRead, &labs, TOOL),
            t,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_asks(&db, &parent).await, 1, "premise: recorded");

    assert!(
        repos
            .oauth2_server
            .delete_client(&app.client)
            .await
            .unwrap(),
        "premise: the client was deleted"
    );

    assert_eq!(
        stored_asks(&db, &parent).await,
        0,
        "bug: the ask outlived its deleted parent grant"
    );
}
