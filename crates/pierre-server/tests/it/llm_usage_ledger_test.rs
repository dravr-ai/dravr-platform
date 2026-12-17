// ABOUTME: Every llm_usage row says who it is charged to: the bucket, the purpose, the paying seat, the athlete's own key
// ABOUTME: Drives real turns, the recorder, the newly recorded calls and the monthly cost view on either backend (carnet#2025)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#2025. Billing charges the replies the athlete asked for, the
//! platform's own posts on their budget, and background work as cost of
//! goods. Each `llm_usage` row carries its bucket (`origin`), what it was
//! for (`purpose`), the seat that pays (`payer_user_id`) and whether it ran on
//! the athlete's own key (`byo_key`), and `llm_usage_monthly_cost` sums them.
//! The columns are read back raw, on whichever backend the lane runs, because
//! no production reader selects them: the billing view is the reader.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use futures_util::stream;
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, SurfaceId, SurfaceProfile, SurfaceRequest,
    TurnOrigin, TurnRequest,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, StreamChunk, TokenUsage,
};
use pierre_core::models::groups::{CoachConsents, GroupMember, GroupRole};
use pierre_core::models::{
    ConversationTurnId, InsertLlmUsage, PostPurpose, TenantId, TurnSummary, UsageAttribution,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::permissions::UserRole;
use pierre_core::transport::Transport;
use pierre_database::backends::factory::{Database, DatabaseBackend};
use pierre_database::RepositoryRegistry;
use pierre_llm::call_record::{LlmCallRecord, LlmCallRecorder};
use pierre_llm::health::LlmHealthState;
use pierre_llm::ChatProvider;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::agent_generation::{
    proposal_recorder, propose_agent, ConversationExcerpt, ExcerptLine, ExcerptRequest,
};
use pierre_services::chat_provider_factory::recover_if_due;
use pierre_services::coach_roster::holds_coach_seat;
use pierre_services::intake::{STATUS_NOT_APPLICABLE, STEP_PARQ};
use pierre_services::llm_usage_recorder::{
    background_charge, usage_payer, LlmUsageSink, UsageRepoCallRecorder,
};
use pierre_test_support::db::create_test_db;
use sqlx::Row;
use uuid::Uuid;

use crate::admin_user_removal_test::{join_group, seed_group, seed_user};
use crate::common::{create_test_server_resources_with_llm, create_test_user_with_plan};

/// `call_type` of the agent proposal's row: a persisted value, rows carry it.
const AGENT_GENERATION_CALL_TYPE: &str = "agent_generation";

/// `call_type` of every health-probe row: a persisted value, rows carry it.
const HEALTH_PROBE_CALL_TYPE: &str = "health_probe";

/// The persona JSON the agent-generation prompt asks for.
const PERSONA: &str = r#"{"title":"Hill coach","description":"Climbs","system_prompt":"You coach hills.","category":"training","tags":["hills"]}"#;

/// Answers every completion with `answer`, reporting usage, so each call
/// writes a priced row.
///
/// Mock is test-only: the model is the one part of these flows not run for
/// real, and what it says is beside the point of a usage row.
struct Answering {
    answer: &'static str,
}

#[async_trait]
impl LlmProvider for Answering {
    fn name(&self) -> &'static str {
        "ledger_mock"
    }
    fn display_name(&self) -> &'static str {
        "Answering mock (usage ledger)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        "ledger-model"
    }
    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, AppError> {
        Ok(ChatResponse {
            replay_blocks: None,
            content: self.answer.to_owned(),
            model: "ledger-model".to_owned(),
            usage: Some(TokenUsage::new(100, 20, 120)),
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: self.answer.to_owned(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// What one `llm_usage` row is charged to, read back raw.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Charge {
    pub(crate) id: String,
    pub(crate) tenant_id: String,
    pub(crate) call_type: String,
    pub(crate) origin: Option<String>,
    pub(crate) purpose: Option<String>,
    pub(crate) payer_user_id: Option<String>,
    pub(crate) byo_key: Option<bool>,
}

/// Every `llm_usage` row of `user_id`, oldest first.
pub(crate) async fn charges_of(db: &Database, user_id: &str) -> Vec<Charge> {
    const SQL: &str = "SELECT id, tenant_id, call_type, origin, purpose, payer_user_id, byo_key \
                       FROM llm_usage WHERE user_id = $1 ORDER BY created_at, id";
    macro_rules! read {
        ($pool:expr) => {{
            sqlx::query(SQL)
                .bind(user_id)
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| Charge {
                    id: row.get("id"),
                    tenant_id: row.get("tenant_id"),
                    call_type: row.get("call_type"),
                    origin: row.get("origin"),
                    purpose: row.get("purpose"),
                    payer_user_id: row.get("payer_user_id"),
                    byo_key: row.get("byo_key"),
                })
                .collect()
        }};
    }
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => read!(sqlite.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => read!(pg.pool()),
    }
}

/// The ids of the rows written for `turn`.
async fn turn_row_ids(repos: &RepositoryRegistry, turn: ConversationTurnId) -> Vec<String> {
    repos
        .llm_usage
        .find_llm_usage_by_turn_id(turn)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect()
}

/// One completed call, as a provider that reported its usage records it.
fn call() -> LlmCallRecord {
    LlmCallRecord {
        provider: "anthropic".to_owned(),
        model: "claude-haiku-5-5".to_owned(),
        prompt_tokens: 1_000,
        completion_tokens: 100,
        cached_tokens: 0,
        cached_write_tokens: 0,
        cached_write_1h_tokens: 0,
        reasoning_tokens: 0,
        latency_ms: 50,
        success: true,
        call_sequence: Some(1),
        token_counts_estimated: false,
        tools_called: Vec::new(),
    }
}

/// An athlete with one conversation, on a server whose model answers `answer`.
async fn athlete_with_conversation(
    answer: &'static str,
) -> (Arc<ServerContext>, Uuid, TenantId, String) {
    let resources = create_test_server_resources_with_llm(Arc::new(Answering { answer }))
        .await
        .unwrap();
    let (user_id, _user, tenant_id) = create_test_user_with_plan(
        &resources.agent.database,
        &format!("ledger-{}@test.com", Uuid::new_v4()),
        "professional",
    )
    .await
    .unwrap();
    let conversation = resources
        .common
        .repos
        .chat
        .create_conversation(
            &user_id.to_string(),
            tenant_id,
            "Ledger",
            "ledger-model",
            None,
            None,
        )
        .await
        .unwrap();
    (resources, user_id, tenant_id, conversation.id)
}

/// A turn of `origin` on the athlete's own web conversation.
fn web_turn(
    user_id: Uuid,
    tenant_id: TenantId,
    conversation_id: &str,
    origin: TurnOrigin,
) -> TurnRequest<'static> {
    TurnRequest {
        origin,
        input_source: InputSource::Typed,
        conversation_id: conversation_id.to_owned(),
        user_id,
        conversation_tenant_id: tenant_id,
        tool_tenant_id: tenant_id,
        content: "How did my week go?".to_owned(),
        turn_id: ConversationTurnId::new(),
        ambient_context: None,
        quote: None,
        channel_type: "web",
        transport: Transport::WebApp,
        is_direct_message: true,
        ambient_group_fallback: false,
        command_persistence: CommandPersistence::Always,
        sender_id: None,
        caller: None,
        hooks: PipelineHooks::none(),
        grant: OAuthScope::self_grant(),
    }
}

fn web_profile() -> SurfaceProfile {
    SurfaceProfile::resolve(&SurfaceRequest {
        surface: SurfaceId::Web,
        locale: "en".to_owned(),
        transport: None,
        prose_contract: None,
    })
}

/// Splits a turn's rows into its own calls and the background work it owed
/// (its learning job, which runs on the turn's id), checking the latter.
fn turn_calls<'a>(charges: &'a [Charge], ids: &[String]) -> Vec<&'a Charge> {
    let (background, own): (Vec<&Charge>, Vec<&Charge>) = charges
        .iter()
        .filter(|charge| ids.contains(&charge.id))
        .partition(|charge| charge.origin.as_deref() == Some("background"));
    for job in &background {
        assert!(
            matches!(
                job.purpose.as_deref(),
                Some("memory_extraction" | "advice_capture")
            ),
            "bug: a turn's background row is its learning job, named by its call type: {job:?}"
        );
    }
    own
}

/// A message the athlete typed is theirs, and a post the platform made on
/// its own is the platform's under its purpose: the same athlete, the same
/// seat, two buckets. Both through the one turn ladder every surface takes.
#[tokio::test]
async fn a_typed_turn_is_the_athletes_and_a_post_is_the_platforms() {
    let (resources, user_id, tenant_id, conversation_id) =
        athlete_with_conversation("Steady week: three rides, one long.").await;
    let ctx = resources.chat_pipeline_context();
    let repos = &resources.common.repos;

    let typed = web_turn(user_id, tenant_id, &conversation_id, TurnOrigin::Athlete);
    let typed_turn = typed.turn_id;
    pierre_chat_pipeline::execute(&ctx, typed, &web_profile())
        .await
        .expect("the typed turn is served");
    let post = web_turn(
        user_id,
        tenant_id,
        &conversation_id,
        TurnOrigin::Platform(PostPurpose::CheckIn),
    );
    let post_turn = post.turn_id;
    pierre_chat_pipeline::execute(&ctx, post, &web_profile())
        .await
        .expect("the platform's post is served");

    let charges = charges_of(&resources.agent.database, &user_id.to_string()).await;
    let user = user_id.to_string();
    let tenant = tenant_id.to_string();
    for (turn, origin, purpose) in [
        (typed_turn, "athlete", None),
        (post_turn, "platform", Some("check_in")),
    ] {
        let own = turn_calls(&charges, &turn_row_ids(repos, turn).await);
        assert!(
            !own.is_empty(),
            "bug: the {origin} turn's model call wrote no row: {charges:?}"
        );
        for charge in own {
            assert_eq!(
                (
                    charge.origin.as_deref(),
                    charge.purpose.as_deref(),
                    charge.payer_user_id.as_deref(),
                    charge.byo_key,
                    charge.tenant_id.as_str(),
                ),
                (Some(origin), purpose, Some(user.as_str()), Some(false), tenant.as_str()),
                "bug: an athlete in no group pays for their own {origin} turn, on the platform's key: {charge:?}"
            );
        }
    }
}

/// A coach: a user holding `manages_roster`, the grant attaching them to a
/// group as its coach requires.
async fn seed_coach(repos: &RepositoryRegistry, label: &str) -> (Uuid, TenantId) {
    let (coach, tenant, _) = seed_user(repos, label).await;
    repos.users.set_manages_roster(coach, true).await.unwrap();
    (coach, tenant)
}

/// `owner` joins the group they own, as its owner.
async fn join_as_owner(repos: &RepositoryRegistry, group_id: Uuid, owner: Uuid, tenant: TenantId) {
    let now = Timestamp::now();
    repos
        .groups
        .add_member(&GroupMember {
            id: Uuid::new_v4(),
            group_id,
            user_id: owner,
            tenant_id: tenant.to_string(),
            role: GroupRole::Owner,
            peer_sharing_consent: false,
            coach_sharing_consent: false,
            coach_sharing_consent_at: None,
            coach_consents: CoachConsents::default(),
            consent_given_at: now,
            joined_at: now,
            left_at: None,
            display_name: None,
        })
        .await
        .unwrap();
}

/// A group of friends, owned and joined by a plain athlete, with no human
/// coach.
async fn friends_group(repos: &RepositoryRegistry) -> (Uuid, Uuid) {
    let (owner, tenant, _) = seed_user(repos, "ledger-friend-owner").await;
    let group = seed_group(repos, owner, tenant, "Sunday riders").await;
    join_as_owner(repos, group, owner, tenant).await;
    (group, owner)
}

/// A group owned by a plain athlete whose recorded human coach is `coach`.
async fn group_coached_by(repos: &RepositoryRegistry, coach: Uuid) -> Uuid {
    let (owner, tenant, _) = seed_user(repos, "ledger-club-owner").await;
    let group = seed_group(repos, owner, tenant, "Coached club").await;
    join_as_owner(repos, group, owner, tenant).await;
    assert!(
        repos
            .groups
            .set_group_coach_user(&group.to_string(), Some(coach), tenant)
            .await
            .unwrap(),
        "test setup bug: the coach is attached to the group"
    );
    group
}

/// A group a coach owns and joined as its owner, with no other human coach.
async fn group_owned_by_coach(repos: &RepositoryRegistry, coach: Uuid, tenant: TenantId) -> Uuid {
    let group = seed_group(repos, coach, tenant, "Coach's own squad").await;
    join_as_owner(repos, group, coach, tenant).await;
    group
}

/// A plain athlete who created a group with friends holds no coach's seat:
/// neither its members nor its owner are charged to anyone but themselves.
#[tokio::test]
async fn a_group_of_friends_is_no_coach_seat() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (athlete, athlete_tenant, _) = seed_user(repos, "ledger-friend").await;
    assert_eq!(
        usage_payer(repos, athlete).await,
        Some(athlete),
        "bug: an athlete in no group pays for themselves"
    );
    let (friends, owner) = friends_group(repos).await;
    join_group(repos, friends, athlete, athlete_tenant).await;

    assert_eq!(
        (
            usage_payer(repos, athlete).await,
            usage_payer(repos, owner).await
        ),
        (Some(athlete), Some(owner)),
        "bug: a group of friends has no coach, so each pays for themselves"
    );
}

/// The seat that pays for a coached athlete is the coach of the group they
/// joined first among those whose coach holds coach access: the recorded
/// human coach, or an owner who coaches, each with `manages_roster`. A group
/// of friends joined earlier is no seat.
#[tokio::test]
async fn a_coached_athlete_is_charged_to_the_coach_of_the_group_joined_first() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let usage = LlmUsageSink::new(Arc::clone(&repos.llm_usage));
    let (human_coach, _) = seed_coach(repos, "ledger-human-coach").await;
    let (coach_owner, coach_owner_tenant) = seed_coach(repos, "ledger-coach-owner").await;
    let (friends, _) = friends_group(repos).await;
    let coached = group_coached_by(repos, human_coach).await;
    let squad = group_owned_by_coach(repos, coach_owner, coach_owner_tenant).await;
    let (athlete, athlete_tenant, _) = seed_user(repos, "ledger-athlete").await;
    let (other, other_tenant, _) = seed_user(repos, "ledger-other-athlete").await;

    // The repository stamps each join with its own instant. The two athletes
    // join the coached groups in opposite orders, so neither answer can come
    // from anything but the join order; the friends' group comes first and
    // is passed over.
    join_group(repos, friends, athlete, athlete_tenant).await;
    join_group(repos, coached, athlete, athlete_tenant).await;
    join_group(repos, squad, other, other_tenant).await;
    join_group(repos, squad, athlete, athlete_tenant).await;
    join_group(repos, coached, other, other_tenant).await;
    assert_eq!(
        (
            usage_payer(repos, athlete).await,
            usage_payer(repos, other).await
        ),
        (Some(human_coach), Some(coach_owner)),
        "bug: a group's recorded coach, or its owner who coaches, pays for the athletes who joined it first"
    );

    // Through the recorder: the athlete's own typed turn on their own key,
    // and background work done for them.
    let recorder = |call_type, attribution| {
        UsageRepoCallRecorder::new(
            usage.clone(),
            athlete_tenant.to_string(),
            athlete.to_string(),
            None,
            ConversationTurnId::new(),
            call_type,
            attribution,
        )
    };
    let typed =
        UsageAttribution::for_turn(TurnOrigin::Athlete, usage_payer(repos, athlete).await, true);
    recorder("chat", typed).record(call()).await;
    let extraction = background_charge(repos, athlete, "memory_extraction").await;
    recorder("memory_extraction", extraction)
        .record(call())
        .await;
    let charges = charges_of(&db, &athlete.to_string()).await;
    let coach = Some(human_coach.to_string());
    assert_eq!(
        charges
            .iter()
            .map(|charge| (
                charge.origin.as_deref(),
                charge.purpose.as_deref(),
                charge.payer_user_id.clone(),
                charge.byo_key,
            ))
            .collect::<Vec<_>>(),
        [
            (Some("athlete"), None, coach.clone(), Some(true)),
            (
                Some("background"),
                Some("memory_extraction"),
                coach,
                Some(false)
            ),
        ],
        "bug: a coached athlete's rows carry their bucket and their coach's seat: {charges:?}"
    );

    // A group they left no longer pays; the next coached one they joined does.
    repos
        .groups
        .remove_member(&coached.to_string(), athlete)
        .await
        .unwrap();
    assert_eq!(
        usage_payer(repos, athlete).await,
        Some(coach_owner),
        "bug: a group the athlete left no longer pays for them"
    );
}

/// Whether `coach` holds the coach's seat in chat of `group`, in `tenant`, by
/// the one rule.
async fn coaches_in_chat(
    repos: &RepositoryRegistry,
    group: Uuid,
    tenant: TenantId,
    coach: Uuid,
) -> bool {
    let id = group.to_string();
    let members = repos.groups.list_members(&id).await.unwrap();
    let group = repos
        .groups
        .get_group(&id, tenant)
        .await
        .unwrap()
        .expect("test setup bug: the group exists");
    holds_coach_seat(repos, &group, &members, coach)
        .await
        .unwrap()
}

/// An owner who coaches the group's chat without coach access pays for no
/// member (carnet#2160): one who said they coach others, and one who answered
/// that they coach and do not train. Each member pays for themselves, and the
/// owner still holds the seat in chat.
#[tokio::test]
async fn an_owner_who_coaches_without_coach_access_pays_for_no_member() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (pending, pending_tenant, _) = seed_user(repos, "ledger-pending-coach").await;
    repos.users.set_coaches_others(pending, true).await.unwrap();
    let (coach_only, coach_only_tenant, _) = seed_user(repos, "ledger-coach-only").await;
    repos
        .user_onboarding
        .set_onboarding_step(
            &coach_only.to_string(),
            STEP_PARQ,
            STATUS_NOT_APPLICABLE,
            None,
            None,
        )
        .await
        .unwrap();

    for (owner, owner_tenant, how) in [
        (pending, pending_tenant, "who said they coach others"),
        (
            coach_only,
            coach_only_tenant,
            "who coaches and does not train",
        ),
    ] {
        let group = group_owned_by_coach(repos, owner, owner_tenant).await;
        let (athlete, athlete_tenant, _) = seed_user(repos, "ledger-own-payer").await;
        join_group(repos, group, athlete, athlete_tenant).await;
        assert!(
            coaches_in_chat(repos, group, owner_tenant, owner).await,
            "test setup bug: the owner {how} does not coach the group in chat"
        );

        assert_eq!(
            (
                usage_payer(repos, athlete).await,
                usage_payer(repos, owner).await
            ),
            (Some(athlete), Some(owner)),
            "bug: an owner {how}, with no coach access, is charged for a member"
        );
    }
}

/// A group whose coach has no coach access gives way to the next group the
/// athlete joined whose coach has it; once the first group's coach is granted
/// access, that group pays again, as the one joined first.
#[tokio::test]
async fn a_group_whose_coach_has_no_access_gives_way_to_the_next_one_joined() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (pending, pending_tenant, _) = seed_user(repos, "ledger-unpaid-owner").await;
    repos.users.set_coaches_others(pending, true).await.unwrap();
    let unpaid = group_owned_by_coach(repos, pending, pending_tenant).await;
    let (human_coach, _) = seed_coach(repos, "ledger-paying-coach").await;
    let coached = group_coached_by(repos, human_coach).await;
    let (athlete, athlete_tenant, _) = seed_user(repos, "ledger-two-groups").await;
    join_group(repos, unpaid, athlete, athlete_tenant).await;
    join_group(repos, coached, athlete, athlete_tenant).await;

    assert_eq!(
        usage_payer(repos, athlete).await,
        Some(human_coach),
        "bug: the coach with access of the second group joined does not pay"
    );

    repos.users.set_manages_roster(pending, true).await.unwrap();
    assert_eq!(
        usage_payer(repos, athlete).await,
        Some(pending),
        "bug: a coach granted access does not pay for the group joined first"
    );
}

/// A platform admin attached as a group's coach holds its seat in chat by
/// their role, yet pays for no member without `manages_roster`: paying takes
/// the flag itself, not the role that also opens a roster (carnet#2160).
#[tokio::test]
async fn an_admin_attached_as_coach_without_manages_roster_pays_for_no_member() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let (admin, _, _) = seed_user(repos, "ledger-admin-coach").await;
    let mut user = repos
        .users
        .get_global(admin)
        .await
        .unwrap()
        .expect("test setup bug: the admin was just created");
    user.role = UserRole::Admin;
    repos.users.update(&user).await.unwrap();
    let (owner, owner_tenant, _) = seed_user(repos, "ledger-admin-club-owner").await;
    let group = seed_group(repos, owner, owner_tenant, "Admin's club").await;
    join_as_owner(repos, group, owner, owner_tenant).await;
    assert!(
        repos
            .groups
            .set_group_coach_user(&group.to_string(), Some(admin), owner_tenant)
            .await
            .unwrap(),
        "test setup bug: the admin is attached to the group as its coach"
    );
    let (athlete, athlete_tenant, _) = seed_user(repos, "ledger-admin-coached").await;
    join_group(repos, group, athlete, athlete_tenant).await;
    assert!(
        coaches_in_chat(repos, group, owner_tenant, admin).await,
        "test setup bug: the admin does not coach the group in chat"
    );

    assert_eq!(
        usage_payer(repos, athlete).await,
        Some(athlete),
        "bug: a platform admin without manages_roster is charged for a member"
    );
}

/// Drafting an agent from a conversation (`/agent create`) is a model call
/// with its own row: background work, charged to the athlete's seat under the
/// athlete's own tenant.
#[tokio::test]
async fn an_agent_proposal_writes_a_background_row() {
    let (resources, user_id, tenant_id, conversation_id) = athlete_with_conversation(PERSONA).await;
    let provider = ChatProvider::Custom(Arc::new(Answering { answer: PERSONA }));
    let request = ExcerptRequest {
        conversation_id: &conversation_id,
        user_id,
        tenant_id,
        max_messages: 10,
    };
    let excerpt = ConversationExcerpt {
        lines: vec![ExcerptLine {
            role: "user".to_owned(),
            content: "Help me climb faster.".to_owned(),
        }],
        total_messages: 1,
    };
    let recorder = proposal_recorder(&resources.common.repos, tenant_id, &request).await;

    let proposal = propose_agent(&provider, "Draft a persona.", &excerpt, &recorder)
        .await
        .expect("the scripted persona parses");

    assert_eq!(
        proposal.title, "Hill coach",
        "test setup bug: the scripted persona is the proposal"
    );
    let user = user_id.to_string();
    let charges = charges_of(&resources.agent.database, &user).await;
    let [charge] = charges.as_slice() else {
        panic!("bug: one proposal, one row: {charges:?}");
    };
    assert_eq!(
        (
            charge.call_type.as_str(),
            charge.origin.as_deref(),
            charge.purpose.as_deref(),
            charge.payer_user_id.as_deref(),
            charge.tenant_id.clone(),
        ),
        (
            AGENT_GENERATION_CALL_TYPE,
            Some("background"),
            Some(AGENT_GENERATION_CALL_TYPE),
            Some(user.as_str()),
            tenant_id.to_string(),
        ),
        "bug: the proposal's call is background work charged to the athlete's seat"
    );
}

/// The health probe's round-trip is billed, so it writes its row too: made
/// for no user, under the nil tenant and user, with no payer.
#[tokio::test]
async fn the_health_probe_writes_a_row_with_no_payer() {
    let db = create_test_db().await.unwrap();
    let usage = LlmUsageSink::new(Arc::clone(&db.repositories().llm_usage));
    let provider = Arc::new(ChatProvider::Custom(Arc::new(Answering { answer: "pong" })));
    let health = LlmHealthState::new();
    health.record_unhealthy("ledger_mock", "boot failed").await;

    // The turn gate's recovery pass: the chain reads Unhealthy, so the turn
    // that claims the pass asks it again.
    recover_if_due(&health, Some(&provider), &usage).await;

    let charges = charges_of(&db, &Uuid::nil().to_string()).await;
    let [charge] = charges.as_slice() else {
        panic!("bug: the recovery pass made one billed call, so one row: {charges:?}");
    };
    assert_eq!(
        (
            charge.call_type.as_str(),
            charge.tenant_id.clone(),
            charge.origin.as_deref(),
            charge.purpose.as_deref(),
            charge.payer_user_id.as_deref(),
        ),
        (
            HEALTH_PROBE_CALL_TYPE,
            TenantId::nil().to_string(),
            Some("background"),
            Some(HEALTH_PROBE_CALL_TYPE),
            None,
        ),
        "bug: the probe is background work for no user, charged to no seat"
    );
}

/// `llm_usage_monthly_cost` totals each user's UTC month per bucket, counting
/// LLM calls only: a turn's summary row is no call.
#[tokio::test]
async fn the_monthly_view_totals_each_user_month_and_bucket() {
    let db = create_test_db().await.unwrap();
    let repos = db.repositories();
    let tenant = TenantId::generate().to_string();
    let (ana, ben) = (Uuid::new_v4(), Uuid::new_v4());
    let athlete = |user| UsageAttribution::for_turn(TurnOrigin::Athlete, Some(user), false);
    let november = Timestamp::parse_from_rfc3339("2026-11-10T12:00:00Z").unwrap();
    // The last half hour of October in UTC: its month is October, wherever
    // the server's clock is.
    let october = Timestamp::parse_from_rfc3339("2026-10-31T23:30:00Z").unwrap();
    let rows = [
        (ana, athlete(ana), 0.25, november),
        (ana, athlete(ana), 0.5, november),
        (
            ana,
            UsageAttribution::for_turn(
                TurnOrigin::Platform(PostPurpose::CheckIn),
                Some(ana),
                false,
            ),
            0.125,
            november,
        ),
        (
            ana,
            UsageAttribution::background("memory_extraction", Some(ana)),
            1.0,
            october,
        ),
        (ben, athlete(ben), 2.0, november),
    ];
    for (user, attribution, cost_usd, at) in rows {
        let user = user.to_string();
        let row = repos
            .llm_usage
            .insert_llm_usage(&InsertLlmUsage {
                tenant_id: &tenant,
                user_id: &user,
                conversation_id: None,
                turn_id: ConversationTurnId::new(),
                provider: "anthropic",
                model: "claude-haiku-5-5",
                prompt_tokens: 1_000,
                completion_tokens: 100,
                total_tokens: 1_100,
                cached_tokens: 0,
                cached_write_tokens: 0,
                cached_write_1h_tokens: 0,
                reasoning_tokens: 0,
                call_type: "chat",
                tool_calls_count: 0,
                tools_called: "[]",
                execution_time_ms: Some(10),
                cost_usd,
                call_sequence: Some(1),
                attribution,
            })
            .await
            .unwrap();
        stamp(&db, &row.id, at).await;
    }
    let ana_text = ana.to_string();
    let summary = repos
        .llm_usage
        .insert_llm_usage(&InsertLlmUsage::for_turn_summary(
            &tenant,
            &ana_text,
            None,
            ConversationTurnId::new(),
            TurnSummary {
                tools_called: "[]",
                tool_calls_count: 0,
                execution_time_ms: 10,
            },
            athlete(ana),
        ))
        .await
        .unwrap();
    stamp(&db, &summary.id, november).await;

    let mut expected = vec![
        ("2026-10".to_owned(), ana.to_string(), "background", 1, 1.0),
        ("2026-11".to_owned(), ana.to_string(), "athlete", 2, 0.75),
        ("2026-11".to_owned(), ana.to_string(), "platform", 1, 0.125),
        ("2026-11".to_owned(), ben.to_string(), "athlete", 1, 2.0),
    ];
    expected.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));
    let totals = monthly_totals(&db, &tenant).await;
    assert_eq!(
        totals.len(),
        expected.len(),
        "bug: one row per user, month and bucket: {totals:?}"
    );
    for (total, want) in totals.iter().zip(&expected) {
        assert_eq!(
            (&total.0, &total.1, total.2.as_deref(), total.3),
            (&want.0, &want.1, Some(want.2), want.3),
            "bug: the view's calls and the turn summary's exclusion: {totals:?}"
        );
        assert!(
            (total.4 - want.4).abs() < 1e-9,
            "bug: the view sums the bucket's cost: {total:?} against {want:?}"
        );
    }
}

/// Moves row `id` to `at`.
async fn stamp(db: &Database, id: &str, at: Timestamp) {
    const SQL: &str = "UPDATE llm_usage SET created_at = $1 WHERE id = $2";
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => {
            sqlx::query(SQL)
                .bind(at)
                .bind(id)
                .execute(sqlite.pool())
                .await
                .unwrap();
        }
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => {
            sqlx::query(SQL)
                .bind(at)
                .bind(id)
                .execute(pg.pool())
                .await
                .unwrap();
        }
    }
}

/// One row of the view: month, user, bucket, calls, cost.
type MonthlyTotal = (String, String, Option<String>, i64, f64);

/// `tenant`'s rows of `llm_usage_monthly_cost`, by month, user and bucket.
async fn monthly_totals(db: &Database, tenant: &str) -> Vec<MonthlyTotal> {
    const SQL: &str = "SELECT month, user_id, bucket, calls, cost_usd \
                       FROM llm_usage_monthly_cost WHERE tenant_id = $1 \
                       ORDER BY month, user_id, bucket";
    macro_rules! read {
        ($pool:expr) => {{
            sqlx::query(SQL)
                .bind(tenant)
                .fetch_all($pool)
                .await
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row.get("month"),
                        row.get("user_id"),
                        row.get("bucket"),
                        row.get("calls"),
                        row.get("cost_usd"),
                    )
                })
                .collect()
        }};
    }
    match db.backend() {
        DatabaseBackend::SQLite(sqlite) => read!(sqlite.pool()),
        #[cfg(feature = "postgresql")]
        DatabaseBackend::PostgreSQL(pg) => read!(pg.pool()),
    }
}
