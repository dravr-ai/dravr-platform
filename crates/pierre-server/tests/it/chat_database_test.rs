// ABOUTME: Unit tests for the chat database module
// ABOUTME: Tests conversation and message CRUD operations with multi-tenant isolation
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

// Test files: allow missing_docs (rustc lint) and unwrap (valid in tests per CLAUDE.md guidelines)
#![allow(missing_docs, clippy::unwrap_used)]

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::ErrorCode;
use pierre_core::models::agents::{AgentCategory, AgentVisibility, CreateSystemAgentRequest};
use pierre_core::models::groups::{CoachingGroup, GroupDigestMode, GroupRespondMode};
use pierre_core::models::{
    AddMessageParams, CoachingPersona, ParticipantRole, Tenant, TenantId,
    UpsertMessageFeedbackParams, User, UserStatus, UserTier,
};
use pierre_core::permissions::UserRole;
use pierre_core::transport::TransportPolicy;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::repositories::SubjectThreads;
use pierre_database::repositories::{ChatRepository, NewConversation, Reactivation, SlotClaim};
use pierre_test_support::db::{create_concurrent_test_db, create_test_db};
#[cfg(feature = "postgresql")]
use sqlx::Postgres;
use sqlx::{Sqlite, Transaction};
use std::sync::Arc;
use std::time::Duration as StdDuration;
use tokio::time::sleep;
use uuid::Uuid;

/// Deterministic tenant ID for tests (fixed bytes representing "tenant-1")
fn test_tenant_id() -> TenantId {
    TenantId::from_uuid(Uuid::from_bytes([
        0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01,
    ]))
}

/// Second deterministic tenant ID for multi-tenant isolation tests (fixed bytes representing "tenant-2")
fn test_tenant_id_2() -> TenantId {
    TenantId::from_uuid(Uuid::from_bytes([
        0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,
        0x02,
    ]))
}

/// One isolated database and the three users the tests address by role:
/// the athlete owns most threads, the member is added to them (or refused
/// from them as a stranger), and the other owner holds a thread the athlete
/// only joins. Each is a real `users` row, because `chat_conversations`,
/// `conversation_participants` and `coaching_groups` reference `users(id)`
/// on `PostgreSQL`; [`test_tenant_id`] is a real `tenants` row owned by the
/// athlete, because `agents.tenant_id` references it on `SQLite`.
struct ChatFixture {
    db: Database,
    athlete: String,
    member: String,
    other_owner: String,
}

impl ChatFixture {
    fn chat(&self) -> Arc<dyn ChatRepository> {
        Arc::clone(&self.db.repositories().chat)
    }

    fn athlete(&self) -> &str {
        &self.athlete
    }

    fn member(&self) -> &str {
        &self.member
    }

    fn other_owner(&self) -> &str {
        &self.other_owner
    }
}

/// Open an isolated database through the factory and seed the three users
/// and the tenant they share.
async fn open_fixture() -> ChatFixture {
    open_fixture_on(create_test_db().await.unwrap()).await
}

/// [`open_fixture`] over `db`.
async fn open_fixture_on(db: Database) -> ChatFixture {
    let athlete = seed_user(&db, "athlete").await;
    let member = seed_user(&db, "member").await;
    let other_owner = seed_user(&db, "other-owner").await;
    let tenant_id = test_tenant_id();
    let mut tenant = Tenant::new(
        "Chat Test Tenant".to_owned(),
        format!("chat-test-{tenant_id}"),
        None,
        "starter".to_owned(),
        uuid_of(&athlete),
    );
    tenant.id = tenant_id;
    db.repositories().tenants.create(&tenant).await.unwrap();
    ChatFixture {
        db,
        athlete,
        member,
        other_owner,
    }
}

/// Create a user row and return its id in the string form the chat API takes.
async fn seed_user(db: &Database, role: &str) -> String {
    let user_id = Uuid::new_v4();
    let user = User {
        id: user_id,
        email: format!("{role}-{user_id}@example.com"),
        display_name: Some(format!("Chat {role}")),
        password_hash: "hash_not_verified".to_owned(),
        tier: UserTier::Starter,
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
    db.repositories().users.create(&user).await.unwrap();
    user_id.to_string()
}

/// The `Uuid` behind a seeded user's string id, for the APIs that take one.
fn uuid_of(user_id: &str) -> Uuid {
    Uuid::parse_str(user_id).unwrap()
}

/// Append one row through the manager, as the pipeline does.
async fn add_row(
    manager: &dyn ChatRepository,
    conversation_id: &str,
    user_id: &str,
    tenant_id: TenantId,
    role: &str,
    content: &str,
) -> String {
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id,
            user_id,
            role,
            content,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn test_list_rows_carry_agent_group_preview_and_unread() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let repos = fx.db.repositories();

    // The list joins the agent and the group a conversation names, for the
    // row's title/handle and group name.
    let agent_id = repos
        .agents
        .create_system_agent(
            uuid_of(fx.athlete()),
            tenant_id,
            &CreateSystemAgentRequest {
                title: "Recovery Coach".to_owned(),
                description: Some("Rest and recovery".to_owned()),
                system_prompt: "You are the recovery coach.".to_owned(),
                category: AgentCategory::Recovery,
                tags: vec![],
                visibility: AgentVisibility::Tenant,
                sample_prompts: vec![],
            },
        )
        .await
        .unwrap()
        .id
        .to_string();
    let handle = repos
        .store_listings
        .assign_catalogue_handle(&agent_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(handle, "recovery-coach");
    let group_id = repos
        .groups
        .create_group(
            tenant_id,
            &CoachingGroup {
                id: Uuid::new_v4(),
                tenant_id: tenant_id.to_string(),
                name: "Marathon Squad".to_owned(),
                description: None,
                agent_id: agent_id.clone(),
                owner_id: uuid_of(fx.athlete()),
                coach_user_id: None,
                peer_data_sharing: false,
                respond_mode: GroupRespondMode::default(),
                digest_mode: GroupDigestMode::Off,
                max_members: 20,
                is_active: true,
                channel_type: None,
                channel_chat_id: None,
                chat_connection: None,
                created_at: Timestamp::now(),
                updated_at: Timestamp::now(),
            },
        )
        .await
        .unwrap()
        .id
        .to_string();

    let plain = manager
        .create_conversation(fx.athlete(), tenant_id, "Plain", "m", None, None)
        .await
        .unwrap();
    let grouped = manager
        .create_conversation(fx.athlete(), tenant_id, "Squad", "m", None, Some(&group_id))
        .await
        .unwrap();
    let coached = manager
        .create_conversation(fx.athlete(), tenant_id, "Coach", "m", Some(&agent_id), None)
        .await
        .unwrap();
    add_row(
        manager.as_ref(),
        &coached.id,
        fx.athlete(),
        tenant_id,
        "user",
        "salut",
    )
    .await;
    add_row(
        manager.as_ref(),
        &coached.id,
        fx.athlete(),
        tenant_id,
        "tool_result",
        "<tool_result/>",
    )
    .await;
    let last = add_row(
        manager.as_ref(),
        &coached.id,
        fx.athlete(),
        tenant_id,
        "assistant",
        "Repos demain.",
    )
    .await;

    let page = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap();
    assert_eq!(page.total, 3);
    let ids: Vec<&str> = page.items.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        [coached.id.as_str(), grouped.id.as_str(), plain.id.as_str()],
        "newest activity first: the coached thread just received rows"
    );

    let coached_row = &page.items[0];
    assert_eq!(coached_row.agent_handle.as_deref(), Some("recovery-coach"));
    assert_eq!(coached_row.agent_title.as_deref(), Some("Recovery Coach"));
    assert_eq!(coached_row.message_count, 2, "tool rows are not turns");
    assert_eq!(coached_row.unread_count, 2, "nothing read yet");
    let newest = coached_row.last_message.as_ref().unwrap();
    assert_eq!(newest.role, "assistant");
    assert_eq!(newest.content_head, "Repos demain.");
    assert_ne!(newest.created_at, "");

    let group_row = &page.items[1];
    assert_eq!(group_row.group_id.as_deref(), Some(group_id.as_str()));
    assert_eq!(group_row.group_name.as_deref(), Some("Marathon Squad"));
    assert_eq!(group_row.last_message, None);
    assert_eq!(group_row.unread_count, 0);
    assert_eq!(group_row.message_count, 0);

    // Reading up to the newest row clears the badge; the marker then holds.
    assert!(manager
        .mark_conversation_read(&coached.id, fx.athlete(), tenant_id, Some(&last))
        .await
        .unwrap());
    let page = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].unread_count, 0);
}

/// The unread count `user` sees on their first listed thread.
async fn unread_of(manager: &dyn ChatRepository, tenant_id: TenantId, user: &str) -> i64 {
    manager
        .list_conversations(
            user,
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items[0]
        .unread_count
}

#[tokio::test]
async fn test_read_marker_is_monotonic_and_membership_gated() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let conv = manager
        .create_conversation(fx.athlete(), tenant_id, "Marker", "m", None, None)
        .await
        .unwrap();
    // An empty thread: a participant marks nothing and is still answered.
    assert!(manager
        .mark_conversation_read(&conv.id, fx.athlete(), tenant_id, None)
        .await
        .unwrap());
    let first = add_row(
        manager.as_ref(),
        &conv.id,
        fx.athlete(),
        tenant_id,
        "user",
        "one",
    )
    .await;
    let second = add_row(
        manager.as_ref(),
        &conv.id,
        fx.athlete(),
        tenant_id,
        "assistant",
        "two",
    )
    .await;
    let third = add_row(
        manager.as_ref(),
        &conv.id,
        fx.athlete(),
        tenant_id,
        "assistant",
        "three",
    )
    .await;

    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        3
    );

    assert!(manager
        .mark_conversation_read(&conv.id, fx.athlete(), tenant_id, Some(&second))
        .await
        .unwrap());
    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        1,
        "only the row after the marker"
    );

    // Never backwards: re-marking the first row leaves the marker on the second.
    assert!(manager
        .mark_conversation_read(&conv.id, fx.athlete(), tenant_id, Some(&first))
        .await
        .unwrap());
    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        1
    );

    // `None` means the newest row.
    assert!(manager
        .mark_conversation_read(&conv.id, fx.athlete(), tenant_id, None)
        .await
        .unwrap());
    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        0
    );

    // Mark unread: every turn counts again.
    assert!(manager
        .clear_conversation_read_marker(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        3
    );
    assert!(manager
        .mark_conversation_read(&conv.id, fx.athlete(), tenant_id, Some(&third))
        .await
        .unwrap());
    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        0
    );

    // A message outside the thread, a stranger, and a stranger's clear are all refused.
    assert!(!manager
        .mark_conversation_read(&conv.id, fx.athlete(), tenant_id, Some("not-a-row"))
        .await
        .unwrap());
    assert!(!manager
        .mark_conversation_read(&conv.id, fx.member(), tenant_id, None)
        .await
        .unwrap());
    assert!(!manager
        .clear_conversation_read_marker(&conv.id, fx.member(), tenant_id)
        .await
        .unwrap());

    // A member added later keeps their own marker.
    manager
        .add_participant(&conv.id, tenant_id, fx.member(), fx.athlete())
        .await
        .unwrap();
    let member_page = manager
        .list_conversations(
            fx.member(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap();
    assert_eq!(member_page.items[0].unread_count, 3);
    assert_eq!(
        unread_of(manager.as_ref(), tenant_id, fx.athlete()).await,
        0,
        "the owner's marker is untouched"
    );
}

// ============================================================================
// Conversation Tests
// ============================================================================

#[tokio::test]
async fn test_create_conversation() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    assert_ne!(conv.id, "");
    assert_eq!(conv.user_id, fx.athlete());
    assert_eq!(conv.tenant_id, tenant_id.to_string());
    assert_eq!(conv.title, "Test Chat");
    assert_eq!(conv.model, "gemini-1.5-flash");
    assert!(conv.agent_id.is_none());
    assert_eq!(conv.total_tokens, 0);
}

#[tokio::test]
async fn test_create_conversation_with_agent_id() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    // Pass None and assert the plumbing preserves the NULL. An agent-attached
    // conversation is exercised by test_list_rows_carry_agent_group_preview_and_unread
    // and the route-level and orchestration integration tests.
    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Fitness Chat",
            "gemini-1.5-pro",
            None,
            None,
        )
        .await
        .unwrap();

    assert!(conv.agent_id.is_none());
    assert_eq!(conv.model, "gemini-1.5-pro");
}

#[tokio::test]
async fn test_get_conversation() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let created = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let fetched = manager
        .get_conversation(&created.id, fx.athlete(), tenant_id)
        .await
        .unwrap();

    assert!(fetched.is_some());
    let fetched = fetched.unwrap();
    assert_eq!(fetched.id, created.id);
    assert_eq!(fetched.title, "Test Chat");
}

#[tokio::test]
async fn test_get_conversation_tenant_isolation() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let different_tenant = test_tenant_id_2();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    // Try to access from different tenant - should return None
    let result = manager
        .get_conversation(&conv.id, fx.athlete(), different_tenant)
        .await
        .unwrap();

    assert!(result.is_none());
}

#[tokio::test]
async fn test_list_conversations() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    // Create multiple conversations
    manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Chat 1",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Chat 2",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Chat 3",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let list = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;

    assert_eq!(list.len(), 3);
}

#[tokio::test]
async fn test_list_conversations_pagination() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    // Create multiple conversations
    for i in 1..=5 {
        manager
            .create_conversation(
                fx.athlete(),
                tenant_id,
                &format!("Chat {i}"),
                "gemini-1.5-flash",
                None,
                None,
            )
            .await
            .unwrap();
    }

    // Get first 2
    let page1 = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            2,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(page1.len(), 2);

    // Get next 2
    let page2 = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            2,
            2,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(page2.len(), 2);

    // Get remaining
    let page3 = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            2,
            4,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(page3.len(), 1);
}

#[tokio::test]
async fn test_update_conversation_title() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Original Title",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let updated = manager
        .update_conversation_title(&conv.id, fx.athlete(), tenant_id, "New Title")
        .await
        .unwrap();

    assert!(updated);

    let fetched = manager
        .get_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(fetched.title, "New Title");
}

#[tokio::test]
async fn test_set_conversation_channel_surfaces_in_list() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Telegram coach",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    // Before stamping, the column holds the 'web' default.
    let before = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(
        before
            .iter()
            .find(|s| s.id == conv.id)
            .unwrap()
            .channel_type
            .as_deref(),
        Some("web"),
    );

    // Stamp the messaging channel, as messaging-ingress does when forging the
    // session conversation.
    assert!(manager
        .set_conversation_channel(&conv.id, fx.athlete(), tenant_id, "telegram")
        .await
        .unwrap());

    // The durable channel now surfaces in the list for the badge.
    let after = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(
        after
            .iter()
            .find(|s| s.id == conv.id)
            .unwrap()
            .channel_type
            .as_deref(),
        Some("telegram"),
    );
}

#[tokio::test]
async fn test_delete_conversation() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "To Delete",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let deleted = manager
        .delete_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();

    assert!(deleted);

    let fetched = manager
        .get_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();

    assert!(fetched.is_none());
}

/// The conditional delete reaches what the plain one does — the owner's
/// conversation in its tenant — and removes it only while it holds no
/// message: a written one stays, with what was written.
#[tokio::test]
async fn test_delete_conversation_if_empty_keeps_a_written_conversation() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let empty = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Empty",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    let written = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Written",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    add_row(
        manager.as_ref(),
        &written.id,
        fx.athlete(),
        tenant_id,
        "user",
        "Hello coach",
    )
    .await;
    manager
        .add_participant(&empty.id, tenant_id, fx.member(), fx.athlete())
        .await
        .unwrap();

    assert!(
        !manager
            .delete_conversation_if_empty(&empty.id, fx.member(), tenant_id)
            .await
            .unwrap(),
        "only the owner deletes a conversation, not a participant"
    );
    assert!(
        !manager
            .delete_conversation_if_empty(&empty.id, fx.athlete(), test_tenant_id_2())
            .await
            .unwrap(),
        "only in its own tenant"
    );
    assert!(
        !manager
            .delete_conversation_if_empty(&written.id, fx.athlete(), tenant_id)
            .await
            .unwrap(),
        "a conversation holding a message is kept"
    );
    let kept = manager
        .get_messages(&written.id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert_eq!(
        kept.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(),
        ["Hello coach"],
        "with the message in it"
    );
    assert!(
        manager
            .delete_conversation_if_empty(&empty.id, fx.athlete(), tenant_id)
            .await
            .unwrap(),
        "an empty conversation is deleted"
    );
    assert!(
        manager
            .get_conversation(&empty.id, fx.athlete(), tenant_id)
            .await
            .unwrap()
            .is_none(),
        "and is gone"
    );
}

/// A message insert held open in its own transaction: the row is written
/// and, on `PostgreSQL`, its foreign-key check holds a key-share lock on the
/// conversation row, but nothing is committed. Raw SQL because no repository
/// method leaves a write uncommitted, and the race needs one that is.
enum HeldInsert {
    Sqlite(Transaction<'static, Sqlite>),
    #[cfg(feature = "postgresql")]
    Postgres(Transaction<'static, Postgres>),
}

const HELD_INSERT_SQL: &str =
    "INSERT INTO chat_messages (id, conversation_id, role, content, created_at) \
     VALUES ($1, $2, 'user', $3, $4)";

impl HeldInsert {
    /// Write a `user` row holding `content` into `conversation_id`, uncommitted.
    async fn open(db: &Database, conversation_id: &str, content: &str) -> Self {
        let id = Uuid::new_v4().to_string();
        let now = Timestamp::now();
        match db.backend() {
            DatabaseBackend::SQLite(inner) => {
                let mut tx = inner.pool().begin().await.unwrap();
                sqlx::query(HELD_INSERT_SQL)
                    .bind(&id)
                    .bind(conversation_id)
                    .bind(content)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                Self::Sqlite(tx)
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(inner) => {
                let mut tx = inner.pool().begin().await.unwrap();
                sqlx::query(HELD_INSERT_SQL)
                    .bind(&id)
                    .bind(conversation_id)
                    .bind(content)
                    .bind(now)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                Self::Postgres(tx)
            }
        }
    }

    async fn commit(self) {
        match self {
            Self::Sqlite(tx) => tx.commit().await.unwrap(),
            #[cfg(feature = "postgresql")]
            Self::Postgres(tx) => tx.commit().await.unwrap(),
        }
    }
}

/// A message insert in flight when the conditional delete starts is waited
/// out, and the delete then reads it: the conversation and the message stay.
/// On `PostgreSQL` a lone `DELETE … WHERE NOT EXISTS` would read
/// `chat_messages` before the insert committed, wait only for the row lock,
/// and cascade the committed message away. On a pool of several connections,
/// so the two transactions overlap in the engine rather than queue.
#[tokio::test]
async fn test_delete_conversation_if_empty_waits_out_a_message_insert_in_flight() {
    let fx = open_fixture_on(create_concurrent_test_db().await.unwrap()).await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Racing",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let insert = HeldInsert::open(&fx.db, &conv.id, "Written while the delete waited").await;
    let delete = tokio::spawn({
        let manager = Arc::clone(&manager);
        let conversation_id = conv.id.clone();
        let athlete = fx.athlete().to_owned();
        async move {
            manager
                .delete_conversation_if_empty(&conversation_id, &athlete, tenant_id)
                .await
        }
    });
    sleep(StdDuration::from_millis(300)).await;
    assert!(
        !delete.is_finished(),
        "test bug: the delete did not wait for the open insert, so nothing raced"
    );
    insert.commit().await;

    assert!(
        !delete.await.unwrap().unwrap(),
        "a message committed while the delete waited keeps the conversation"
    );
    let messages = manager
        .get_messages(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["Written while the delete waited"],
        "and the message in it"
    );
}

// ============================================================================
// Message Tests
// ============================================================================

#[tokio::test]
async fn test_add_message() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let msg = manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "Hello, world!",
            token_count: Some(5),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    assert_ne!(msg.id, "");
    assert_eq!(msg.conversation_id, conv.id);
    assert_eq!(msg.role, "user");
    assert_eq!(msg.content, "Hello, world!");
    assert_eq!(msg.token_count, Some(5));
}

#[tokio::test]
async fn test_add_assistant_message_with_finish_reason() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let msg = manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "assistant",
            content: "I'm here to help!",
            token_count: Some(10),
            finish_reason: Some("STOP"),
            prompt_tokens: Some(20),
            model: Some("gemini-1.5-flash"),
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    assert_eq!(msg.role, "assistant");
    assert_eq!(msg.finish_reason, Some("STOP".to_owned()));
    assert_eq!(msg.prompt_tokens, Some(20));
    assert_eq!(msg.model, Some("gemini-1.5-flash".to_owned()));
}

#[tokio::test]
async fn test_get_messages() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    // Add messages
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "Hello",
            token_count: Some(2),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "assistant",
            content: "Hi there!",
            token_count: Some(3),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "How are you?",
            token_count: Some(4),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    let messages = manager
        .get_messages(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();

    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].content, "Hello");
    assert_eq!(messages[1].content, "Hi there!");
    assert_eq!(messages[2].content, "How are you?");
}

#[tokio::test]
async fn test_get_recent_messages() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    // Add 5 messages
    for i in 1..=5 {
        let content = format!("Message {i}");
        manager
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conv.id,
                user_id: fx.athlete(),
                role: "user",
                content: &content,
                token_count: Some(2),
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
    }

    // Get last 3
    let recent = manager
        .get_recent_messages(
            &conv.id,
            fx.athlete(),
            tenant_id,
            3,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();

    assert_eq!(recent.len(), 3);
    // Should be in chronological order
    assert_eq!(recent[0].content, "Message 3");
    assert_eq!(recent[1].content, "Message 4");
    assert_eq!(recent[2].content, "Message 5");
}

#[tokio::test]
async fn test_message_updates_conversation_tokens() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(conv.total_tokens, 0);

    // Add messages with token counts
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "Hello",
            token_count: Some(10),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "assistant",
            content: "Hi!",
            token_count: Some(15),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    // Check total tokens updated
    let updated = manager
        .get_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(updated.total_tokens, 25);
}

#[tokio::test]
async fn test_cascade_delete_messages() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Test Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    // Add messages
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "Hello",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "assistant",
            content: "Hi!",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    // Verify messages exist
    let count = manager
        .get_messages(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .len();
    assert_eq!(count, 2);

    // Delete conversation (should cascade delete messages)
    manager
        .delete_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();

    // Messages should be gone (foreign key cascade)
    let messages = manager
        .get_messages(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert!(messages.is_empty());
}

/// Persisting a `tool_call` row alongside its `tool_result` lets a follow-up
/// turn replay the grounded evidence the model already consumed. Without
/// these two roles the chat pipeline only stores the final assistant text,
/// and turn N+1 hits the "I don't have access to your Strava data"
/// refusal pattern even when turn N successfully called `get_activities`.
#[tokio::test]
async fn test_persist_tool_round_messages() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Tool Round",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "Give me my last 7 activities",
            token_count: Some(6),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    // The assistant emitted only a tool call this round (no preamble text).
    // The chat pipeline persists assistant_text=None here, so we exercise
    // the path where only `tool_result` lands but `tool_call` does not.
    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "tool_result",
            content: "[Tool Result for get_activities]: {\"activity_list\":\"...7 activities...\"}",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "assistant",
            content: "Here are your 7 most recent activities…",
            token_count: Some(20),
            finish_reason: Some("stop"),
            prompt_tokens: Some(150),
            model: Some("gemini-1.5-flash"),
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    let messages = manager
        .get_messages(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert_eq!(messages.len(), 3, "user → tool_result → assistant");
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[1].role, "tool_result");
    assert!(messages[1].content.contains("activity_list"));
    assert_eq!(messages[2].role, "assistant");
}

/// Multi-tool round where the assistant emits a preamble alongside the call.
/// Both roles land in history so a follow-up turn replays the exact
/// `Vec<ChatMessage>` shape the in-memory tool loop produced.
#[tokio::test]
async fn test_persist_tool_round_with_assistant_preamble() {
    let fx = open_fixture().await;
    let manager = fx.chat();

    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Preamble Round",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "user",
            content: "Recipe + stretching for my week",
            token_count: Some(5),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "tool_call",
            content: "Let me pull your last 7 activities first.",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.athlete(),
            role: "tool_result",
            content:
                "[Tool Result for get_activities]: {\"activity_list\":\"3 trails, 3 MTB, 1 hike\"}",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    let messages = manager
        .get_messages(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[1].role, "tool_call");
    assert_eq!(messages[2].role, "tool_result");
}

// ============================================================================
// Message Feedback Tests
// ============================================================================

/// Create a conversation owned by `owner` with one assistant message and
/// return `(conversation_id, message_id)` for feedback assertions.
async fn seed_conversation_with_message(
    manager: &dyn ChatRepository,
    tenant_id: TenantId,
    owner: &str,
) -> (String, String) {
    let conv = manager
        .create_conversation(
            owner,
            tenant_id,
            "Feedback Chat",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    let msg = manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: owner,
            role: "assistant",
            content: "Here is your plan.",
            token_count: Some(10),
            finish_reason: Some("stop"),
            prompt_tokens: Some(5),
            model: Some("gemini-1.5-flash"),
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    (conv.id, msg.id)
}

#[tokio::test]
async fn test_upsert_message_feedback_creates_then_updates_same_row() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let (conversation_id, message_id) =
        seed_conversation_with_message(manager.as_ref(), tenant_id, fx.athlete()).await;

    // Create: thumbs up, no comment.
    let up = manager
        .upsert_message_feedback(&UpsertMessageFeedbackParams {
            tenant_id,
            conversation_id: &conversation_id,
            message_id: &message_id,
            user_id: fx.athlete(),
            rating: "up",
            comment: None,
        })
        .await
        .unwrap();
    assert_eq!(up.rating, "up");
    assert!(up.comment.is_none());
    assert_eq!(up.message_id, message_id);
    assert_eq!(up.conversation_id, conversation_id);

    // Switch to down with a reason — same row reused, rating + comment overwritten.
    let down = manager
        .upsert_message_feedback(&UpsertMessageFeedbackParams {
            tenant_id,
            conversation_id: &conversation_id,
            message_id: &message_id,
            user_id: fx.athlete(),
            rating: "down",
            comment: Some("too vague"),
        })
        .await
        .unwrap();
    assert_eq!(
        down.id, up.id,
        "upsert must reuse the existing feedback row"
    );
    assert_eq!(down.rating, "down");
    assert_eq!(down.comment.as_deref(), Some("too vague"));
    assert_eq!(
        down.created_at, up.created_at,
        "created_at is preserved across the update"
    );
}

#[tokio::test]
async fn test_get_conversation_feedback_returns_callers_rows() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let (conversation_id, message_id) =
        seed_conversation_with_message(manager.as_ref(), tenant_id, fx.athlete()).await;

    manager
        .upsert_message_feedback(&UpsertMessageFeedbackParams {
            tenant_id,
            conversation_id: &conversation_id,
            message_id: &message_id,
            user_id: fx.athlete(),
            rating: "down",
            comment: Some("missing detail"),
        })
        .await
        .unwrap();

    let rows = manager
        .get_conversation_feedback(&conversation_id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].message_id, message_id);
    assert_eq!(rows[0].rating, "down");
    assert_eq!(rows[0].comment.as_deref(), Some("missing detail"));
}

#[tokio::test]
async fn test_delete_message_feedback_is_idempotent_toggle_off() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let (conversation_id, message_id) =
        seed_conversation_with_message(manager.as_ref(), tenant_id, fx.athlete()).await;

    manager
        .upsert_message_feedback(&UpsertMessageFeedbackParams {
            tenant_id,
            conversation_id: &conversation_id,
            message_id: &message_id,
            user_id: fx.athlete(),
            rating: "up",
            comment: None,
        })
        .await
        .unwrap();

    let removed = manager
        .delete_message_feedback(&message_id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert!(removed);
    assert!(manager
        .get_conversation_feedback(&conversation_id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .is_empty());

    // Deleting again removes nothing but does not error.
    let removed_again = manager
        .delete_message_feedback(&message_id, fx.athlete(), tenant_id)
        .await
        .unwrap();
    assert!(!removed_again);
}

#[tokio::test]
async fn test_upsert_message_feedback_rejects_unowned_message() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let (conversation_id, message_id) =
        seed_conversation_with_message(manager.as_ref(), tenant_id, fx.athlete()).await;

    // A different tenant cannot leave feedback on this conversation's message.
    let cross_tenant = manager
        .upsert_message_feedback(&UpsertMessageFeedbackParams {
            tenant_id: test_tenant_id_2(),
            conversation_id: &conversation_id,
            message_id: &message_id,
            user_id: fx.athlete(),
            rating: "up",
            comment: None,
        })
        .await;
    assert!(
        cross_tenant.is_err(),
        "cross-tenant feedback must be rejected"
    );

    // A forged message id (not in this conversation) is rejected too.
    let forged = manager
        .upsert_message_feedback(&UpsertMessageFeedbackParams {
            tenant_id,
            conversation_id: &conversation_id,
            message_id: "does-not-exist",
            user_id: fx.athlete(),
            rating: "up",
            comment: None,
        })
        .await;
    assert!(
        forged.is_err(),
        "feedback on a non-existent message must be rejected"
    );

    // No stray rows were written by the rejected attempts.
    assert!(manager
        .get_conversation_feedback(&conversation_id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .is_empty());
}

// ============================================================================
// Participant Tests
// ============================================================================

#[tokio::test]
async fn test_create_conversation_writes_owner_participant_row() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Owned",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let participants = manager
        .list_participants(&conv.id, tenant_id)
        .await
        .unwrap();
    assert_eq!(participants.len(), 1);
    assert_eq!(participants[0].user_id, fx.athlete());
    assert_eq!(participants[0].role, ParticipantRole::Owner);
    assert_eq!(participants[0].added_by, fx.athlete());
    assert_eq!(participants[0].conversation_id, conv.id);
    assert_eq!(participants[0].tenant_id, tenant_id.to_string());
}

#[tokio::test]
async fn test_added_participant_reads_and_posts_like_the_owner() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Shared",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    // Before the add: a stranger sees nothing and cannot write.
    assert!(manager
        .get_conversation(&conv.id, fx.member(), tenant_id)
        .await
        .unwrap()
        .is_none());
    assert!(manager
        .list_conversations(
            fx.member(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All
        )
        .await
        .unwrap()
        .items
        .is_empty());
    let refused = manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.member(),
            role: "user",
            content: "knock knock",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await;
    assert!(refused.is_err());

    let added = manager
        .add_participant(&conv.id, tenant_id, fx.member(), fx.athlete())
        .await
        .unwrap();
    assert_eq!(added.role, ParticipantRole::Member);
    assert_eq!(added.added_by, fx.athlete());

    // After: the thread is theirs to read, list, rename and post in.
    let seen = manager
        .get_conversation(&conv.id, fx.member(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        seen.user_id,
        fx.athlete(),
        "ownership is unchanged by membership"
    );

    let listed = manager
        .list_conversations(
            fx.member(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap()
        .items;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, conv.id);

    let posted = manager
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conv.id,
            user_id: fx.member(),
            role: "user",
            content: "hello from the member",
            token_count: Some(4),
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    assert_eq!(posted.content, "hello from the member");

    let messages = manager
        .get_messages(&conv.id, fx.member(), tenant_id)
        .await
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        manager
            .get_messages(&conv.id, fx.athlete(), tenant_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(manager
        .update_conversation_title(&conv.id, fx.member(), tenant_id, "Renamed by member")
        .await
        .unwrap());

    // Idempotent re-add keeps the existing row and never promotes to owner.
    let again = manager
        .add_participant(&conv.id, tenant_id, fx.athlete(), fx.member())
        .await
        .unwrap();
    assert_eq!(again.role, ParticipantRole::Owner);
    let participants = manager
        .list_participants(&conv.id, tenant_id)
        .await
        .unwrap();
    assert_eq!(participants.len(), 2);
    assert_eq!(
        participants[0].role,
        ParticipantRole::Owner,
        "owner sorts first"
    );
    assert_eq!(participants[1].user_id, fx.member());
}

#[tokio::test]
async fn test_removing_a_participant_revokes_access_but_never_the_owner() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Shared",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    manager
        .add_participant(&conv.id, tenant_id, fx.member(), fx.athlete())
        .await
        .unwrap();

    assert!(manager
        .remove_participant(&conv.id, tenant_id, fx.member())
        .await
        .unwrap());
    assert!(manager
        .get_conversation(&conv.id, fx.member(), tenant_id)
        .await
        .unwrap()
        .is_none());
    assert!(manager
        .get_messages(&conv.id, fx.member(), tenant_id)
        .await
        .unwrap()
        .is_empty());
    // A second removal has nothing to remove.
    assert!(!manager
        .remove_participant(&conv.id, tenant_id, fx.member())
        .await
        .unwrap());

    // The owner's row is never removed, so the owner keeps the thread.
    assert!(!manager
        .remove_participant(&conv.id, tenant_id, fx.athlete())
        .await
        .unwrap());
    assert!(manager
        .get_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn test_add_participant_refuses_a_conversation_outside_the_tenant() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Mine",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();

    let err = manager
        .add_participant(&conv.id, test_tenant_id_2(), fx.member(), fx.athlete())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Conversation not found"), "{err}");
    assert_eq!(
        manager
            .list_participants(&conv.id, tenant_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn test_count_keeps_owner_semantics() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Owned",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    let joined = manager
        .create_conversation(
            fx.other_owner(),
            tenant_id,
            "Joined",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    manager
        .add_participant(&joined.id, tenant_id, fx.athlete(), fx.other_owner())
        .await
        .unwrap();

    // The quota counts what the athlete opened, not what they were added to;
    // the listing shows both.
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        manager
            .list_conversations(
                fx.athlete(),
                tenant_id,
                10,
                0,
                TransportPolicy::FirstPartyOnly,
                SubjectThreads::All
            )
            .await
            .unwrap()
            .items
            .len(),
        2
    );
}

/// An archived thread stops counting against the quota but stays readable and
/// listed; only its owner, in its own tenant, can archive it; and reactivating
/// puts it back in the count, under the cap it is given.
#[tokio::test]
async fn archiving_frees_a_quota_slot_for_the_owner_only() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();

    let mut owned = Vec::new();
    for i in 0..3 {
        owned.push(
            manager
                .create_conversation(fx.athlete(), tenant_id, &format!("T{i}"), "m", None, None)
                .await
                .unwrap(),
        );
    }
    let foreign = manager
        .create_conversation(fx.other_owner(), tenant_id, "Theirs", "m", None, None)
        .await
        .unwrap();
    manager
        .add_participant(&foreign.id, tenant_id, fx.athlete(), fx.other_owner())
        .await
        .unwrap();
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        3
    );

    assert!(manager
        .archive_conversation(&owned[0].id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        2,
        "an archived thread holds no slot"
    );
    // Archiving twice frees nothing more.
    assert!(!manager
        .archive_conversation(&owned[0].id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        2
    );

    // The archived thread is still the athlete's to read, and still listed.
    let archived = manager
        .get_conversation(&owned[0].id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .expect("an archived thread stays readable");
    assert_eq!(archived.title, "T0");
    assert_eq!(
        manager
            .list_conversations(
                fx.athlete(),
                tenant_id,
                10,
                0,
                TransportPolicy::FirstPartyOnly,
                SubjectThreads::All
            )
            .await
            .unwrap()
            .items
            .len(),
        4
    );

    // A participant cannot archive a thread someone else opened, a stranger
    // cannot archive the athlete's, and the wrong tenant matches nothing.
    assert!(!manager
        .archive_conversation(&foreign.id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert!(!manager
        .archive_conversation(&owned[1].id, fx.other_owner(), tenant_id)
        .await
        .unwrap());
    assert!(!manager
        .archive_conversation(&owned[1].id, fx.athlete(), test_tenant_id_2())
        .await
        .unwrap());
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        manager
            .count_conversations(fx.other_owner(), tenant_id)
            .await
            .unwrap(),
        1
    );

    // Reactivation is scoped the same way: another user's thread, an active
    // thread and the wrong tenant are all "not archived" for this caller.
    for (id, user, tenant) in [
        (&owned[0].id, fx.other_owner(), tenant_id),
        (&owned[1].id, fx.athlete(), tenant_id),
        (&owned[0].id, fx.athlete(), test_tenant_id_2()),
    ] {
        assert_eq!(
            manager
                .reactivate_conversation(id, user, tenant, None)
                .await
                .unwrap(),
            Reactivation::NotArchived
        );
    }
    // Two active against a cap of two: the archived thread stays archived.
    assert_eq!(
        manager
            .reactivate_conversation(&owned[0].id, fx.athlete(), tenant_id, Some(2))
            .await
            .unwrap(),
        Reactivation::AtCap { current: 2 }
    );
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        2
    );
    // A cap of three leaves room, and it takes the slot back.
    assert_eq!(
        manager
            .reactivate_conversation(&owned[0].id, fx.athlete(), tenant_id, Some(3))
            .await
            .unwrap(),
        Reactivation::Reactivated
    );
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        3
    );
    // Uncapped reactivation — the /reset rollback — ignores the count.
    assert!(manager
        .archive_conversation(&owned[0].id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert_eq!(
        manager
            .reactivate_conversation(&owned[0].id, fx.athlete(), tenant_id, None)
            .await
            .unwrap(),
        Reactivation::Reactivated
    );
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        3
    );
}

/// The capped create counts only active rows, writes nothing at the cap, and
/// reports the count it refused at; `is_conversation_archived` answers for
/// the owner alone; the list carries the archive stamp.
#[tokio::test]
async fn the_capped_create_and_the_archive_read_follow_the_active_count() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let new = |title: &'static str| NewConversation {
        id: None,
        user_id: fx.athlete(),
        tenant_id,
        title,
        model: "m",
        agent_id: None,
        group_id: None,
        plan_thread: false,
    };

    let first = match manager
        .create_conversation_within_cap(&new("One"), Some(2))
        .await
        .unwrap()
    {
        SlotClaim::Claimed(conversation) => *conversation,
        SlotClaim::AtCap { current } => panic!("refused at {current} below a cap of 2"),
    };
    assert_eq!(first.title, "One");
    assert!(matches!(
        manager
            .create_conversation_within_cap(&new("Two"), Some(2))
            .await
            .unwrap(),
        SlotClaim::Claimed(_)
    ));
    match manager
        .create_conversation_within_cap(&new("Three"), Some(2))
        .await
        .unwrap()
    {
        SlotClaim::AtCap { current } => assert_eq!(current, 2),
        SlotClaim::Claimed(c) => panic!("created {} past the cap", c.title),
    }
    assert_eq!(
        manager
            .count_conversations(fx.athlete(), tenant_id)
            .await
            .unwrap(),
        2,
        "a refused create writes nothing"
    );

    // Archiving one frees the slot the capped create then takes.
    assert!(!manager
        .is_conversation_archived(&first.id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert!(manager
        .archive_conversation(&first.id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert!(manager
        .is_conversation_archived(&first.id, fx.athlete(), tenant_id)
        .await
        .unwrap());
    assert!(
        !manager
            .is_conversation_archived(&first.id, fx.other_owner(), tenant_id)
            .await
            .unwrap(),
        "only the owner's archived row reads as archived"
    );
    assert!(matches!(
        manager
            .create_conversation_within_cap(&new("Three"), Some(2))
            .await
            .unwrap(),
        SlotClaim::Claimed(_)
    ));

    let page = manager
        .list_conversations(
            fx.athlete(),
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await
        .unwrap();
    let stamped: Vec<&str> = page
        .items
        .iter()
        .filter(|c| c.archived_at.is_some())
        .map(|c| c.title.as_str())
        .collect();
    assert_eq!(stamped, vec!["One"]);
}

#[tokio::test]
async fn admin_listing_renders_a_conversation_as_its_own_read_does() {
    // The admin console lists the newest conversations across every
    // tenant. Each row it returns is the same row `get_conversation` returns
    // to the athlete, rendered the same way on both engines: the timestamps
    // are RFC 3339 with an offset, as every other conversation read gives
    // them, and the ids are the strings the athlete's read carries.
    let fx = open_fixture().await;
    let tenant_id = test_tenant_id();
    let created = fx
        .chat()
        .create_conversation(fx.athlete(), tenant_id, "Newest", "m", None, None)
        .await
        .unwrap();
    let own_read = fx
        .chat()
        .get_conversation(&created.id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .unwrap();

    let listed = fx
        .chat()
        .get_recent_conversations_admin(AdminScope::AllTenants, 5)
        .await
        .unwrap();
    let row = listed.iter().find(|c| c.id == created.id).unwrap();

    assert_eq!(row.user_id, own_read.user_id);
    assert_eq!(row.tenant_id, own_read.tenant_id);
    assert_eq!(row.title, "Newest");
    assert_eq!(row.agent_id, None);
    assert_eq!(row.model, "m");
    assert_eq!(row.group_id, None);
    assert_eq!(row.channel_type, own_read.channel_type);
    assert_eq!(row.created_at, own_read.created_at);
    assert_eq!(row.updated_at, own_read.updated_at);
    assert!(
        Timestamp::parse_from_rfc3339(&row.created_at).is_ok(),
        "created_at is RFC 3339: {}",
        row.created_at
    );
}

#[tokio::test]
async fn a_malformed_user_id_is_refused_as_invalid_input_on_every_read() {
    // `user_id` is a uuid column on PostgreSQL, so a malformed id has always
    // been refused there before the statement ran; SQLite's TEXT column used
    // to match nothing and answer as if the caller were a stranger. Both
    // engines now refuse it identically, as invalid input, on reads and on
    // writes alike — a caller cannot tell "no such thread" from "that is not
    // an id" on one backend and get an error on the other.
    let fx = open_fixture().await;
    let tenant_id = test_tenant_id();
    let conv = fx
        .chat()
        .create_conversation(fx.athlete(), tenant_id, "Mine", "m", None, None)
        .await
        .unwrap();

    let read = fx
        .chat()
        .get_conversation(&conv.id, "not-a-uuid", tenant_id)
        .await;
    let err = read.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidInput, "{err}");

    let listed = fx
        .chat()
        .list_conversations(
            "not-a-uuid",
            tenant_id,
            10,
            0,
            TransportPolicy::FirstPartyOnly,
            SubjectThreads::All,
        )
        .await;
    let err = listed.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidInput, "{err}");

    let renamed = fx
        .chat()
        .update_conversation_title(&conv.id, "not-a-uuid", tenant_id, "Theirs")
        .await;
    let err = renamed.unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidInput, "{err}");

    // The well-formed owner still reads their own thread, untouched.
    let own = fx
        .chat()
        .get_conversation(&conv.id, fx.athlete(), tenant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(own.title, "Mine");
}

/// The claim-verdict backfill walks a tenant's assistant replies through one
/// statement both backends run: oldest first, only assistant rows, past the
/// cursor message, from `since` on, capped by the limit — and an unknown
/// cursor walks from the start rather than returning nothing.
#[tokio::test]
async fn assistant_messages_walk_in_order_past_the_cursor() {
    let fx = open_fixture().await;
    let manager = fx.chat();
    let tenant_id = test_tenant_id();
    let conv = manager
        .create_conversation(
            fx.athlete(),
            tenant_id,
            "Backfill walk",
            "gemini-1.5-flash",
            None,
            None,
        )
        .await
        .unwrap();
    let before = Timestamp::now() - Elapsed::seconds(5);
    let mut ids = Vec::new();
    for (role, content) in [
        ("user", "question"),
        ("assistant", "first"),
        ("assistant", "second"),
    ] {
        let message = manager
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conv.id,
                user_id: fx.athlete(),
                role,
                content,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
        ids.push(message.id);
        sleep(StdDuration::from_millis(20)).await;
    }
    let walk = |since, after: Option<String>, limit| {
        let manager = manager.clone();
        async move {
            manager
                .list_assistant_messages_after(tenant_id, since, after.as_deref(), limit)
                .await
                .unwrap()
                .into_iter()
                .map(|m| m.message_id)
                .collect::<Vec<_>>()
        }
    };

    let all = manager
        .list_assistant_messages_after(tenant_id, None, None, 10)
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|m| m.message_id.clone()).collect::<Vec<_>>(),
        vec![ids[1].clone(), ids[2].clone()],
        "assistant rows only, oldest first"
    );
    assert_eq!(all[0].conversation_id, conv.id);
    assert_eq!(all[0].user_id, fx.athlete());
    assert_eq!(all[0].content, "first");

    assert_eq!(
        walk(None, Some(ids[1].clone()), 10).await,
        vec![ids[2].clone()]
    );
    assert_eq!(
        walk(None, Some("no-such-message".to_owned()), 10).await,
        vec![ids[1].clone(), ids[2].clone()]
    );
    assert_eq!(walk(Some(before), None, 10).await.len(), 2);
    let got = walk(Some(Timestamp::now() + Elapsed::hours(1)), None, 10).await;
    assert!(got.is_empty(), "expected empty, got {got:?}");
    assert_eq!(walk(None, None, 1).await, vec![ids[1].clone()]);
    assert_eq!(
        manager
            .list_assistant_messages_after(TenantId::generate(), None, None, 10)
            .await
            .unwrap(),
        []
    );
}
