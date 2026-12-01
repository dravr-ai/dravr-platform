// ABOUTME: A stored agent binding answers, is named and is carried over only while the conversation may still run it
// ABOUTME: Drives real turns and reads the prompt the model got, beside the list, the selection readers, /reset and the plan thread
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! carnet#1926. A conversation, a selection and a room row each store an agent
//! id, and the id outlives what allowed it. Each test pairs the refusal with a
//! control that still runs the same agent, so a gate that refused everybody
//! would fail here too.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::notify_capture::{capture_notify, only};
use crate::helpers::recording_llm::RecordingProvider;

use std::sync::Arc;

use axum::http::StatusCode;
use dravr_tronc::dates::{Elapsed, Timestamp};
use dravr_tronc::mcp::tool::{McpTool, ToolContext};
use pierre_chat_pipeline::agent_welcome::{post_agent_welcome, WelcomeTarget};
use pierre_chat_pipeline::stages::introduction;
use pierre_chat_pipeline::{
    ChatPipelineContext, CommandPersistence, InputSource, PipelineHooks, RotatedTo, ServedTurn,
    SurfaceId, SurfaceProfile, SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::agents::{
    Agent, AgentCategory, AgentVisibility, CreateAgentRequest, CreateSystemAgentRequest,
};
use pierre_core::models::groups::GroupRole;
use pierre_core::models::{ConversationSubject, ConversationTurnId, TenantId, CHANNEL_TYPE_WEB};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::{
    NewConversation, NewSubjectConversation, SubjectBinding, SubjectThreads,
};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_services::agent_selection::AgentSelectionSource;
use pierre_services::answering_agent;
use pierre_services::conversation_forge::{
    forge_conversation, selected_agent_id, selected_or_system_agent, ForgeAgent, ForgeParams,
    SlotQuota,
};
use pierre_services::first_run::{record, FINISH_PROFILE, MEET_TEAM};
use pierre_services::personal_thread::{resolve_plan_thread, PersonalForge};
use pierre_services::usage_counter;
use pierre_test_support::delegation::{
    add_group_member, create_coached_group, create_coachless_group,
};
use pierre_tool_runtime::context::CONVERSATION_ID;
use pierre_tool_runtime::implementations::training_plans::SaveTrainingPlanTool;
use pierre_tool_runtime::runtime::ToolRuntime;
use serde_json::json;
use uuid::Uuid;

const QUESTION: &str = "On fait quoi samedi ?";
const REPLY: &str = "Samedi, une sortie facile.";

/// The introduction directive's own opening.
const INTRODUCTION_MARKER: &str = "You have not introduced yourself in this conversation yet.";

#[derive(Clone, Copy)]
struct Person {
    id: Uuid,
    tenant: TenantId,
}

/// Alice owns a private agent; Mallory is a member of Alice's tenant; Remy
/// belongs to a tenant of his own.
struct World {
    resources: Arc<ServerContext>,
    ctx: ChatPipelineContext,
    model: Arc<RecordingProvider>,
    alice: Person,
    mallory: Person,
    remy: Person,
    private: PrivateAgent,
}

/// An agent nobody but its owner has been given.
struct PrivateAgent {
    id: String,
    title: String,
    persona: String,
}

async fn person(resources: &ServerContext, label: &str) -> Person {
    let email = format!("{label}-{}@runtime-gate.test", Uuid::new_v4());
    let (id, _user, tenant) =
        common::create_test_user_with_plan(&resources.agent.database, &email, "professional")
            .await
            .unwrap();
    Person { id, tenant }
}

async fn private_agent(repos: &RepositoryRegistry, owner: Person, tags: &[&str]) -> PrivateAgent {
    let title = format!("Agent {}", Uuid::new_v4().simple());
    titled_agent(repos, owner, title, tags).await
}

async fn titled_agent(
    repos: &RepositoryRegistry,
    owner: Person,
    title: String,
    tags: &[&str],
) -> PrivateAgent {
    let marker = Uuid::new_v4().simple().to_string();
    let persona = format!("Persona {marker}: tu aides des coureurs.");
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": title,
        "system_prompt": persona,
        "category": "training",
        "tags": tags,
    }))
    .unwrap();
    let id = repos
        .agents
        .create(owner.id, owner.tenant, &request)
        .await
        .unwrap()
        .id
        .to_string();
    PrivateAgent { id, title, persona }
}

async fn system_agent(repos: &RepositoryRegistry, admin: Person) -> String {
    repos
        .agents
        .create_system_agent(
            admin.id,
            admin.tenant,
            &CreateSystemAgentRequest {
                title: "House Agent".to_owned(),
                description: None,
                system_prompt: "Tu réponds à tous.".to_owned(),
                category: AgentCategory::Training,
                tags: vec![],
                visibility: AgentVisibility::Tenant,
                sample_prompts: vec![],
            },
        )
        .await
        .unwrap()
        .id
        .to_string()
}

async fn world() -> World {
    let model = Arc::new(RecordingProvider::answering(REPLY));
    let resources = common::create_test_server_resources_with_chat_provider(model.clone())
        .await
        .unwrap();
    let repos = &resources.common.repos;
    let alice = person(&resources, "alice").await;
    let remy = person(&resources, "remy").await;
    let mallory = person(&resources, "mallory").await.id;
    repos
        .users
        .update_tenant_id(mallory, alice.tenant)
        .await
        .unwrap();
    let mallory = Person {
        id: mallory,
        tenant: alice.tenant,
    };
    let private = private_agent(repos, alice, &[]).await;
    assert!(
        repos
            .agents
            .get_agent_runtime_context(&private.id, mallory.tenant)
            .await
            .unwrap()
            .is_some(),
        "precondition: the agent's runtime resolves in the tenant Mallory shares with Alice"
    );
    assert!(
        repos
            .agents
            .get_by_id(&private.id, mallory.id, mallory.tenant)
            .await
            .unwrap()
            .is_none(),
        "precondition: Mallory cannot read Alice's private agent"
    );
    let ctx = resources.chat_pipeline_context();
    World {
        resources,
        ctx,
        model,
        alice,
        mallory,
        remy,
        private,
    }
}

impl World {
    fn repos(&self) -> &RepositoryRegistry {
        &self.resources.common.repos
    }

    async fn thread(&self, owner: Person, agent: Option<&str>, group: Option<Uuid>) -> String {
        let group = group.map(|id| id.to_string());
        self.repos()
            .chat
            .create_conversation(
                &owner.id.to_string(),
                owner.tenant,
                "Fil",
                "mock-model",
                agent,
                group.as_deref(),
            )
            .await
            .unwrap()
            .id
    }

    async fn serve(
        &self,
        who: Person,
        conversation: &str,
        content: &str,
        is_direct_message: bool,
    ) -> ServedTurn {
        pierre_chat_pipeline::execute(
            &self.ctx,
            TurnRequest {
                origin: TurnOrigin::Athlete,
                input_source: InputSource::Typed,
                conversation_id: conversation.to_owned(),
                user_id: who.id,
                conversation_tenant_id: who.tenant,
                tool_tenant_id: who.tenant,
                content: content.to_owned(),
                turn_id: ConversationTurnId::new(),
                ambient_context: None,
                quote: None,
                channel_type: "web",
                transport: Transport::WebApp,
                is_direct_message,
                ambient_group_fallback: false,
                command_persistence: CommandPersistence::Always,
                sender_id: None,
                caller: None,
                hooks: PipelineHooks::none(),
                grant: OAuthScope::self_grant(),
            },
            &SurfaceProfile::resolve(&SurfaceRequest {
                surface: SurfaceId::Web,
                locale: "fr".to_owned(),
                transport: None,
                prose_contract: None,
            }),
        )
        .await
        .expect("the turn is served")
    }

    /// The system prompt of the coaching call one turn made.
    async fn prompt(&self, who: Person, conversation: &str, direct: bool) -> String {
        let before = self.model.calls_so_far();
        self.serve(who, conversation, QUESTION, direct).await;
        self.model
            .system_prompt_since(before, &self.ctx.tool_discipline_prompt)
    }

    /// The answering agent's title and handle as `who`'s list names them on
    /// the row of `conversation`.
    async fn listed(&self, who: Person, conversation: &str) -> (Option<String>, Option<String>) {
        let row = self
            .repos()
            .chat
            .list_conversations(
                &who.id.to_string(),
                who.tenant,
                50,
                0,
                TransportPolicy::FirstPartyOnly,
                SubjectThreads::All,
            )
            .await
            .unwrap()
            .items
            .into_iter()
            .find(|row| row.id == conversation)
            .expect("the conversation is listed");
        (row.agent_title, row.agent_handle)
    }

    /// The agent a resumed turn names its stored reply by.
    async fn attributed(&self, who: Person, conversation: &str) -> Option<String> {
        let user = who.id.to_string();
        let row = self
            .repos()
            .chat
            .get_conversation(conversation, &user, who.tenant)
            .await
            .unwrap()
            .expect("the conversation is stored");
        introduction::agent_title(&self.ctx, &row, &user, who.tenant, "fr").await
    }

    /// The agent the rule names for a turn by `who` in `conversation`.
    async fn answering(&self, who: Person, conversation: &str) -> Option<String> {
        let user = who.id.to_string();
        let row = self
            .repos()
            .chat
            .get_conversation(conversation, &user, who.tenant)
            .await
            .unwrap()
            .expect("the conversation is stored");
        answering_agent::answering_agent(self.repos(), &row, &user, who.tenant)
            .await
            .unwrap()
            .map(|agent| agent.id.to_string())
    }

    async fn bound(&self, who: Person, conversation: &str) -> Option<String> {
        self.repos()
            .chat
            .get_conversation(conversation, &who.id.to_string(), who.tenant)
            .await
            .unwrap()
            .expect("the conversation is stored")
            .agent_id
    }

    async fn select(&self, who: Person, agent: &str) {
        let tenants = &self.repos().tenants;
        tenants
            .set_selected_agent(who.tenant, who.id, Some(agent))
            .await
            .unwrap();
        assert_eq!(
            tenants
                .get_selected_agent(who.tenant, who.id)
                .await
                .unwrap()
                .as_deref(),
            Some(agent),
            "precondition: the selection is stored"
        );
    }

    /// Tag a stored agent as written for coaches, as a row from before the
    /// writers refused one for a group.
    async fn make_coach_facing(&self, agent: &str) {
        self.tag(agent, Agent::COACH_TOOL_TAG).await;
    }

    /// Store `tag` as the one tag of `agent`, past the writers.
    async fn tag(&self, agent: &str, tag: &str) {
        let sql = "UPDATE agents SET tags = $1 WHERE id = $2";
        let tags = json!([tag]).to_string();
        let written = match self.resources.agent.database.backend() {
            DatabaseBackend::SQLite(sqlite) => sqlx::query(sql)
                .bind(tags)
                .bind(agent)
                .execute(sqlite.pool())
                .await
                .unwrap()
                .rows_affected(),
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(pg) => sqlx::query(sql)
                .bind(tags)
                .bind(agent)
                .execute(pg.pool())
                .await
                .unwrap()
                .rows_affected(),
        };
        assert_eq!(written, 1, "fixture: the agent is stored");
    }

    /// What `who` spent today against the per-agent cap of `agent`.
    async fn charged(&self, who: Person, agent: &str) -> i64 {
        usage_counter::current_counter(
            self.repos().usage_counters.as_ref(),
            &who.tenant.to_string(),
            &who.id.to_string(),
            &format!("daily_coach_messages:{agent}"),
        )
        .await
        .unwrap()
    }

    /// `who` lays their season from `conversation`, naming `argument` as its
    /// agent; returns the author the season was stored under.
    async fn season_author(
        &self,
        who: Person,
        conversation: &str,
        argument: &str,
    ) -> Option<String> {
        let today = Timestamp::now().utc_date();
        let monday = today - Elapsed::days(i64::from(today.weekday().num_days_from_monday()));
        let runtime: Arc<dyn ToolRuntime> = self.resources.clone();
        let ctx = ToolContext::new()
            .with_user(who.id.to_string())
            .with_tenant(who.tenant.to_string())
            .with_auth_method("jwt_bearer");
        let args = json!({
            "agent_id": argument,
            "replace_season": true,
            "outline": {
                "goal_race": {
                    "name": "Harricana 80",
                    "date": (monday + Elapsed::days(62)).to_string(),
                    "discipline": "trail",
                    "priority": "A"
                },
                "strategy": "build to the race",
                "phases": [
                    {"kind": "build", "start": monday.to_string(), "weeks": 6, "intent": "long runs grow"},
                    {"kind": "taper", "start": (monday + Elapsed::weeks(6)).to_string(), "weeks": 3, "intent": "shed fatigue"}
                ]
            }
        });
        let response = CONVERSATION_ID
            .scope(Some(conversation.to_owned()), async {
                SaveTrainingPlanTool.execute(&runtime, &ctx, args).await
            })
            .await;
        let payload = response
            .structured_content
            .expect("the save carries structured content");
        assert!(
            payload.get("error").is_none(),
            "the season is laid: {payload}"
        );
        self.repos()
            .training_plans
            .get_active_plan(&who.tenant.to_string(), &who.id.to_string())
            .await
            .unwrap()
            .expect("the season is stored")
            .author_agent_id
    }

    async fn give(&self, agent: &str, who: Person) {
        self.repos()
            .agents
            .assign_agent(agent, who.id, self.alice.id)
            .await
            .unwrap();
    }
}

/// A thread bound to an agent its owner cannot read runs without it and names
/// it nowhere; once they are given the agent, the same thread runs it.
#[tokio::test]
async fn a_thread_bound_to_an_unreadable_agent_neither_runs_nor_names_it() {
    let w = world().await;
    let thread = w.thread(w.mallory, Some(&w.private.id), None).await;

    let refused = w.prompt(w.mallory, &thread, true).await;
    assert!(
        !refused.contains(&w.private.persona) && !refused.contains(&w.private.title),
        "bug: an unreadable agent answered or was named: {refused}"
    );
    assert_eq!(
        w.listed(w.mallory, &thread).await,
        (None, None),
        "bug: the list names an agent its reader cannot read"
    );
    assert_eq!(
        w.attributed(w.mallory, &thread).await,
        None,
        "bug: a stored reply is attributed to an agent that may not answer"
    );
    let session = w
        .repos()
        .chat
        .get_conversation(&thread, &w.mallory.id.to_string(), w.mallory.tenant)
        .await
        .unwrap()
        .unwrap()
        .session_id;
    assert_eq!(
        session, None,
        "bug: the refused agent's session was attached"
    );

    w.give(&w.private.id, w.mallory).await;
    let answered = w.prompt(w.mallory, &thread, true).await;
    assert!(
        answered.contains(&w.private.persona),
        "an agent the owner was given answers: {answered}"
    );
    assert_eq!(
        w.listed(w.mallory, &thread).await.0.as_deref(),
        Some(w.private.title.as_str())
    );
    assert_eq!(
        w.attributed(w.mallory, &thread).await.as_deref(),
        Some(w.private.title.as_str())
    );
}

/// The owner's reading decides, not the sender's: a participant added to
/// Alice's thread is answered by the agent Alice bound it to.
#[tokio::test]
async fn a_participant_is_answered_by_the_owners_agent() {
    let w = world().await;
    let thread = w.thread(w.alice, Some(&w.private.id), None).await;
    w.repos()
        .chat
        .add_participant(
            &thread,
            w.alice.tenant,
            &w.mallory.id.to_string(),
            &w.alice.id.to_string(),
        )
        .await
        .unwrap();

    let prompt = w.prompt(w.mallory, &thread, true).await;
    assert!(prompt.contains(&w.private.persona), "{prompt}");
}

/// A room row still bound to the agent its group ran before is answered by
/// the one the group runs now.
#[tokio::test]
async fn a_room_row_on_a_former_group_agent_runs_the_current_one() {
    let w = world().await;
    let repos = w.repos();
    let current = private_agent(repos, w.alice, &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &current.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.mallory.id, w.mallory.tenant)
        .await
        .unwrap();
    let room = w.thread(w.mallory, Some(&w.private.id), Some(group)).await;

    let prompt = w.prompt(w.mallory, &room, false).await;
    assert!(
        prompt.contains(&current.persona),
        "the group's current agent answers its room: {prompt}"
    );
    assert!(
        !prompt.contains(&w.private.persona) && !prompt.contains(&w.private.title),
        "bug: the group's former agent still answers: {prompt}"
    );
    assert_eq!(
        w.listed(w.mallory, &room).await.0.as_deref(),
        Some(current.title.as_str()),
        "bug: the list does not name the agent that answers the room"
    );
    assert_eq!(
        w.attributed(w.mallory, &room).await.as_deref(),
        Some(current.title.as_str()),
        "a stored reply is attributed to the agent that answers the room"
    );
}

/// A live member from another tenant runs the group's own private agent and
/// reads its name; once removed, their old room row does neither.
#[tokio::test]
async fn a_removed_member_no_longer_runs_the_groups_agent() {
    let w = world().await;
    let repos = w.repos();
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &w.private.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.remy.id, w.remy.tenant)
        .await
        .unwrap();
    // One row bound to the agent, one that takes it from the group.
    let bound = w.thread(w.remy, Some(&w.private.id), Some(group)).await;
    let unbound = w.thread(w.remy, None, Some(group)).await;

    for room in [&bound, &unbound] {
        let prompt = w.prompt(w.remy, room, false).await;
        assert!(
            prompt.contains(&w.private.persona),
            "a live member runs the group's agent: {prompt}"
        );
    }
    for room in [&bound, &unbound] {
        assert_eq!(
            w.listed(w.remy, room).await.0.as_deref(),
            Some(w.private.title.as_str()),
            "bug: the group's current agent is not named to its members"
        );
    }

    assert!(repos
        .groups
        .remove_member(&group.to_string(), w.remy.id)
        .await
        .unwrap());

    for room in [&bound, &unbound] {
        let prompt = w.prompt(w.remy, room, false).await;
        assert!(
            !prompt.contains(&w.private.persona) && !prompt.contains(&w.private.title),
            "bug: a removed member still runs the group's private agent: {prompt}"
        );
    }
    for room in [&bound, &unbound] {
        assert_eq!(
            w.listed(w.remy, room).await,
            (None, None),
            "bug: the group's agent is named to someone who left"
        );
    }
}

/// An archived group's room runs its agent for nobody who cannot read it.
#[tokio::test]
async fn an_archived_groups_agent_answers_only_its_readers() {
    let w = world().await;
    let repos = w.repos();
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &w.private.id, "Samedi")
        .await
        .unwrap();
    for who in [w.alice, w.remy] {
        add_group_member(repos, group, who.id, who.tenant)
            .await
            .unwrap();
    }
    let rooms = [
        (
            w.remy,
            w.thread(w.remy, Some(&w.private.id), Some(group)).await,
        ),
        (
            w.alice,
            w.thread(w.alice, Some(&w.private.id), Some(group)).await,
        ),
    ];
    for (who, room) in &rooms {
        assert_eq!(
            w.answering(*who, room).await.as_deref(),
            Some(w.private.id.as_str()),
            "an active group's agent answers its members"
        );
    }

    assert!(repos
        .groups
        .delete_group(&group.to_string(), w.alice.tenant)
        .await
        .unwrap());

    let [(remy, former_room), (alice, own_room)] = rooms;
    assert_eq!(
        w.answering(remy, &former_room).await,
        None,
        "bug: an archived group's private agent answers a former member"
    );
    assert_eq!(
        w.answering(alice, &own_room).await.as_deref(),
        Some(w.private.id.as_str()),
        "its owner's own row still runs it"
    );
}

/// A coach's thread about an athlete runs its group's current agent, from
/// another tenant too, until the coach is detached from the group.
#[tokio::test]
async fn a_coachs_athlete_thread_runs_its_groups_current_agent_only() {
    let w = world().await;
    let repos = w.repos();
    let coach = w.remy;
    let group = create_coached_group(
        repos,
        w.alice.id,
        w.alice.tenant,
        &w.private.id,
        "Coached",
        coach.id,
    )
    .await
    .unwrap();
    add_group_member(repos, group, w.mallory.id, w.mallory.tenant)
        .await
        .unwrap();
    let thread = repos
        .chat
        .open_subject_conversation(&NewSubjectConversation {
            user_id: &coach.id.to_string(),
            tenant_id: coach.tenant,
            title: "Athlete",
            model: "mock-model",
            agent_id: &w.private.id,
            subject: ConversationSubject {
                athlete_user_id: w.mallory.id,
                group_id: group,
            },
        })
        .await
        .unwrap()
        .conversation
        .id;

    let prompt = w.prompt(coach, &thread, true).await;
    assert!(
        prompt.contains(&w.private.persona),
        "the group's current agent answers the coach's thread: {prompt}"
    );
    assert_eq!(
        w.listed(coach, &thread).await.0.as_deref(),
        Some(w.private.title.as_str())
    );

    assert!(repos
        .groups
        .set_group_coach_user(&group.to_string(), None, w.alice.tenant)
        .await
        .unwrap());
    let prompt = w.prompt(coach, &thread, true).await;
    assert!(
        !prompt.contains(&w.private.persona) && !prompt.contains(&w.private.title),
        "bug: a detached coach still runs the group's private agent: {prompt}"
    );
    assert_eq!(w.listed(coach, &thread).await, (None, None));
}

/// A selection counts only while the agent reads: an unreadable one gives way
/// to the default in a thread of one's own and to none in a room.
#[tokio::test]
async fn an_unreadable_selection_is_no_selection() {
    let w = world().await;
    let repos = w.repos();
    let house = system_agent(repos, w.alice).await;
    let mallory = w.mallory;
    let user = mallory.id.to_string();
    let coach_facing = private_agent(repos, w.alice, &[Agent::COACH_TOOL_TAG]).await;

    for hidden in [&w.private, &coach_facing] {
        w.select(mallory, &hidden.id).await;
        assert_eq!(
            selected_or_system_agent(repos, mallory.tenant, mallory.id).await,
            Some(house.clone()),
            "bug: an unreadable selection binds a thread"
        );
        assert_eq!(
            selected_agent_id(repos, mallory.tenant, &user).await,
            None,
            "bug: an unreadable selection binds a room row"
        );
    }

    for given in [&w.private, &coach_facing] {
        w.give(&given.id, mallory).await;
        w.select(mallory, &given.id).await;
        assert_eq!(
            selected_or_system_agent(repos, mallory.tenant, mallory.id)
                .await
                .as_deref(),
            Some(given.id.as_str()),
            "a selection the athlete reads is theirs"
        );
    }
    assert_eq!(
        selected_agent_id(repos, mallory.tenant, &user).await,
        None,
        "a coach-facing selection never binds a room row"
    );
    w.select(mallory, &w.private.id).await;
    assert_eq!(
        selected_agent_id(repos, mallory.tenant, &user)
            .await
            .as_deref(),
        Some(w.private.id.as_str())
    );
}

/// `/reset` in a thread someone else owns gives the participant a thread of
/// their own on their own agent, never on the owner's private one; the owner's
/// own reset keeps it.
#[tokio::test]
async fn a_participants_reset_never_keeps_the_owners_private_agent() {
    let w = world().await;
    let house = system_agent(w.repos(), w.alice).await;
    let thread = w.thread(w.alice, Some(&w.private.id), None).await;
    w.repos()
        .chat
        .add_participant(
            &thread,
            w.alice.tenant,
            &w.mallory.id.to_string(),
            &w.alice.id.to_string(),
        )
        .await
        .unwrap();

    for (who, expected) in [
        (w.mallory, house.as_str()),
        (w.alice, w.private.id.as_str()),
    ] {
        let ServedTurn::Command { command, .. } = w.serve(who, &thread, "/reset", true).await
        else {
            panic!("/reset runs as a command");
        };
        let fresh = command
            .rotated_to
            .as_ref()
            .map(RotatedTo::conversation_id)
            .expect("/reset opens a fresh thread")
            .to_owned();
        assert_ne!(fresh, thread);
        assert_eq!(
            w.bound(who, &fresh).await.as_deref(),
            Some(expected),
            "the thread a reset opens is bound to an agent its owner may use"
        );
    }
}

/// A room row forged with a carried-over agent follows its group, unless the
/// member may bind that agent and the group does not run it. A member's own
/// selection never takes the room over.
#[tokio::test]
async fn a_carried_binding_in_a_room_is_the_members_or_follows_the_group() {
    let w = world().await;
    let repos = w.repos();
    let other = private_agent(repos, w.alice, &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &w.private.id, "Samedi")
        .await
        .unwrap();
    for who in [w.alice, w.mallory] {
        add_group_member(repos, group, who.id, who.tenant)
            .await
            .unwrap();
    }
    let selected = private_agent(repos, w.mallory, &[]).await;
    w.select(w.mallory, &selected.id).await;
    let carries = private_agent(repos, w.mallory, &[]).await;
    let runs = w.private.id.as_str();
    let group = group.to_string();

    for (who, carried, expected, answers) in [
        (w.mallory, runs, None, runs),
        (w.mallory, other.id.as_str(), None, runs),
        (
            w.mallory,
            carries.id.as_str(),
            Some(carries.id.as_str()),
            carries.id.as_str(),
        ),
        (w.alice, runs, None, runs),
        (
            w.alice,
            other.id.as_str(),
            Some(other.id.as_str()),
            other.id.as_str(),
        ),
    ] {
        let user = who.id.to_string();
        let forged = forge_conversation(
            repos,
            ForgeParams {
                id: None,
                user_id: &user,
                tenant_id: who.tenant,
                title_fallback: "Fil",
                model: "mock-model",
                agent: ForgeAgent::Explicit(Some(carried)),
                group_id: Some(&group),
                channel_type: CHANNEL_TYPE_WEB,
                selection_source: AgentSelectionSource::ChatConversation,
                plan_thread: false,
                guided_flow: false,
                quota: SlotQuota::Exempt,
            },
        )
        .await
        .unwrap();
        assert_eq!(w.bound(who, &forged).await.as_deref(), expected);
        assert_eq!(
            w.answering(who, &forged).await.as_deref(),
            Some(answers),
            "bug: the fresh room is answered by another agent"
        );
    }
}

/// `/reset` in a room whose stored binding the member may no longer use keeps
/// the room on its group's agent, whatever the member has selected.
#[tokio::test]
async fn a_reset_of_a_room_on_a_stale_binding_stays_on_the_groups_agent() {
    let w = world().await;
    let repos = w.repos();
    let former = private_agent(repos, w.alice, &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &w.private.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.mallory.id, w.mallory.tenant)
        .await
        .unwrap();
    let selected = private_agent(repos, w.mallory, &[]).await;
    w.select(w.mallory, &selected.id).await;
    let room = w.thread(w.mallory, Some(&former.id), Some(group)).await;
    assert_eq!(
        w.answering(w.mallory, &room).await.as_deref(),
        Some(w.private.id.as_str()),
        "precondition: the group's agent answers the room"
    );

    let ServedTurn::Command { command, .. } = w.serve(w.mallory, &room, "/reset", false).await
    else {
        panic!("/reset runs as a command");
    };
    let fresh = command
        .rotated_to
        .as_ref()
        .map(RotatedTo::conversation_id)
        .expect("/reset opens a fresh room")
        .to_owned();
    assert_ne!(fresh, room);
    assert_eq!(w.bound(w.mallory, &fresh).await, None);
    assert_eq!(
        w.answering(w.mallory, &fresh).await.as_deref(),
        Some(w.private.id.as_str()),
        "bug: a reset moved the room onto the member's own selection"
    );
}

/// A plan thread follows the personal thread's agent only while its athlete
/// may be bound to it.
#[tokio::test]
async fn a_plan_thread_never_takes_an_unreadable_agent_from_home() {
    let w = world().await;
    let house = system_agent(w.repos(), w.alice).await;
    for (who, expected) in [
        (w.mallory, house.as_str()),
        (w.alice, w.private.id.as_str()),
    ] {
        let home = w.thread(who, Some(&w.private.id), None).await;
        let user = who.id.to_string();
        assert!(
            w.repos()
                .chat
                .designate_personal_conversation(&home, &user, who.tenant)
                .await
                .unwrap(),
            "precondition: the bound thread is the athlete's personal one"
        );
        let plan = resolve_plan_thread(
            w.repos(),
            &user,
            who.tenant,
            PersonalForge {
                title_fallback: "Plan",
                guided_flow: false,
                llm_chain: &w.ctx.config.llm_chain,
            },
        )
        .await
        .unwrap();
        assert!(
            plan.opened,
            "precondition: this call forged the plan thread"
        );
        assert_eq!(plan.conversation.agent_id.as_deref(), Some(expected));
    }
}

/// A member's room row bound to no agent is answered as its group's agent: it
/// introduces itself once, under the group's thread. The stored row keeps no
/// binding and no session of that agent.
#[tokio::test]
async fn an_unbound_room_introduces_its_groups_agent_once_and_stays_unbound() {
    let w = world().await;
    let repos = w.repos();
    let title = "Coach Trail Laurentides";
    let agent = titled_agent(repos, w.alice, title.to_owned(), &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &agent.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.remy.id, w.remy.tenant)
        .await
        .unwrap();
    let room = w.thread(w.remy, None, Some(group)).await;

    w.model.answer_with(&format!(
        "Salut, je suis {title} de Dravr, là pour préparer tes courses avec toi. {REPLY}"
    ));
    let first = w.prompt(w.remy, &room, false).await;
    assert!(
        first.contains(INTRODUCTION_MARKER) && first.contains(title),
        "bug: the room's agent answered without introducing itself: {first}"
    );
    assert!(
        repos
            .chat
            .has_agent_introduction(&group.to_string(), &agent.id, w.remy.tenant)
            .await
            .unwrap(),
        "the room has met its group's agent"
    );
    let second = w.prompt(w.remy, &room, false).await;
    assert!(
        second.contains(&agent.persona) && !second.contains(INTRODUCTION_MARKER),
        "bug: the room's agent introduced itself twice: {second}"
    );

    let stored = repos
        .chat
        .get_conversation(&room, &w.remy.id.to_string(), w.remy.tenant)
        .await
        .unwrap()
        .expect("the room is stored");
    assert_eq!(
        (stored.agent_id, stored.session_id),
        (None, None),
        "bug: the turn wrote the answering agent on the stored row"
    );
}

/// The per-agent cap counts the agent that answers: a room's group agent on an
/// unbound row, and never a binding that may not answer.
#[tokio::test]
async fn the_per_agent_counter_is_charged_to_the_agent_that_answers() {
    let w = world().await;
    let repos = w.repos();
    let current = private_agent(repos, w.alice, &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &current.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.remy.id, w.remy.tenant)
        .await
        .unwrap();
    let room = w.thread(w.remy, None, Some(group)).await;
    w.serve(w.remy, &room, QUESTION, false).await;
    assert_eq!(w.charged(w.remy, &current.id).await, 1);

    let refused = w.thread(w.mallory, Some(&w.private.id), None).await;
    w.serve(w.mallory, &refused, QUESTION, true).await;
    assert_eq!(
        w.charged(w.mallory, &w.private.id).await,
        0,
        "bug: a turn was charged to an agent that did not answer it"
    );
    w.give(&w.private.id, w.mallory).await;
    w.serve(w.mallory, &refused, QUESTION, true).await;
    assert_eq!(w.charged(w.mallory, &w.private.id).await, 1);
}

/// A plan tool called in a conversation authors as the agent that answers
/// there: never a refused binding, never the model's argument.
#[tokio::test]
async fn a_plan_is_authored_by_the_agent_that_answers_the_conversation() {
    let w = world().await;
    let repos = w.repos();
    let private = w.private.id.as_str();
    let current = private_agent(repos, w.alice, &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &current.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.mallory.id, w.mallory.tenant)
        .await
        .unwrap();
    let thread = w.thread(w.mallory, Some(private), None).await;
    let room = w.thread(w.mallory, None, Some(group)).await;

    let elsewhere = Uuid::new_v4().to_string();
    assert_eq!(
        w.season_author(w.mallory, &elsewhere, private).await,
        None,
        "bug: the argument authored a call made in a conversation"
    );
    assert_eq!(
        w.season_author(w.mallory, &thread, private).await,
        None,
        "bug: a binding that may not answer authored a season"
    );
    w.give(private, w.mallory).await;
    assert_eq!(
        w.season_author(w.mallory, &thread, private)
            .await
            .as_deref(),
        Some(private),
        "the bound agent authors while it may answer"
    );
    assert_eq!(
        w.season_author(w.mallory, &room, private).await.as_deref(),
        Some(current.id.as_str()),
        "an unbound room's season is its group agent's"
    );
}

/// An agent written for coaches never answers or is named in a room, whether
/// its row is bound to it or its group runs it; a thread of one's own and a
/// coach's thread about an athlete keep it.
#[tokio::test]
async fn a_coach_facing_agent_never_answers_a_room() {
    let w = world().await;
    let repos = w.repos();
    let roster = private_agent(repos, w.alice, &[Agent::COACH_TOOL_TAG]).await;
    let current = private_agent(repos, w.alice, &[]).await;
    let group = create_coached_group(
        repos,
        w.alice.id,
        w.alice.tenant,
        &current.id,
        "Samedi",
        w.remy.id,
    )
    .await
    .unwrap();
    for who in [w.alice, w.mallory] {
        add_group_member(repos, group, who.id, who.tenant)
            .await
            .unwrap();
    }
    let bound = w.thread(w.alice, Some(&roster.id), Some(group)).await;
    let follows = w.thread(w.mallory, None, Some(group)).await;
    let own = w.thread(w.alice, Some(&roster.id), None).await;
    let about = repos
        .chat
        .open_subject_conversation(&NewSubjectConversation {
            user_id: &w.remy.id.to_string(),
            tenant_id: w.remy.tenant,
            title: "Athlete",
            model: "mock-model",
            agent_id: &current.id,
            subject: ConversationSubject {
                athlete_user_id: w.mallory.id,
                group_id: group,
            },
        })
        .await
        .unwrap()
        .conversation
        .id;

    let prompt = w.prompt(w.alice, &bound, false).await;
    assert!(
        prompt.contains(&current.persona) && !prompt.contains(&roster.persona),
        "bug: a coach-facing agent answered a room: {prompt}"
    );
    assert_eq!(
        w.listed(w.alice, &bound).await.0.as_deref(),
        Some(current.title.as_str()),
        "bug: the list does not name the group's agent in place of a coach-facing one"
    );
    // The tag is compared exactly, on both engines, as the turn compares it.
    w.tag(&current.id, "Coach-Tool").await;
    assert_eq!(
        w.answering(w.mallory, &follows).await.as_deref(),
        Some(current.id.as_str()),
        "another tag is not the coach tool's"
    );
    assert_eq!(
        w.listed(w.mallory, &follows).await.0.as_deref(),
        Some(current.title.as_str()),
        "bug: the list reads a tag of another case as the coach tool's"
    );
    assert_eq!(
        w.answering(w.alice, &own).await.as_deref(),
        Some(roster.id.as_str()),
        "a thread of one's own keeps it"
    );
    assert_eq!(
        w.listed(w.alice, &own).await.0.as_deref(),
        Some(roster.title.as_str())
    );

    w.make_coach_facing(&current.id).await;
    for (who, room) in [(w.alice, &bound), (w.mallory, &follows)] {
        let prompt = w.prompt(who, room, false).await;
        assert!(
            !prompt.contains(&current.persona) && !prompt.contains(&roster.persona),
            "bug: a group's coach-facing agent answered its room: {prompt}"
        );
        assert_eq!(
            w.listed(who, room).await,
            (None, None),
            "bug: the list names a coach-facing agent in a room"
        );
    }
    assert_eq!(
        w.answering(w.remy, &about).await.as_deref(),
        Some(current.id.as_str()),
        "the coach's own thread about an athlete keeps it"
    );
}

fn assert_gone(refused: &AppError) {
    assert_eq!(refused.code, ErrorCode::ResourceNotFound, "{refused}");
}

/// Every conversation writer that names an agent deleted since its check
/// answers not found, and writes nothing.
#[tokio::test]
async fn a_conversation_write_naming_a_deleted_agent_is_not_found() {
    let w = world().await;
    let repos = w.repos();
    let chat = &repos.chat;
    let alice = w.alice.id.to_string();
    let tenant = w.alice.tenant;
    let gone = private_agent(repos, w.alice, &[]).await.id;
    let group = create_coachless_group(repos, w.alice.id, tenant, &w.private.id, "Samedi")
        .await
        .unwrap();
    let thread = w.thread(w.alice, Some(&w.private.id), None).await;
    assert!(
        repos
            .agents
            .get_by_id(&gone, w.alice.id, tenant)
            .await
            .unwrap()
            .is_some(),
        "precondition: the check reads the agent"
    );
    assert!(repos
        .agents
        .delete(&gone, w.alice.id, tenant)
        .await
        .unwrap());
    let held = chat.count_conversations(&alice, tenant).await.unwrap();

    assert_gone(
        &chat
            .create_conversation(&alice, tenant, "Fil", "mock-model", Some(&gone), None)
            .await
            .expect_err("no such agent"),
    );
    let group_id = group.to_string();
    let room = NewConversation {
        id: None,
        user_id: &alice,
        tenant_id: tenant,
        title: "Samedi",
        model: "mock-model",
        agent_id: Some(&gone),
        group_id: Some(&group_id),
        plan_thread: false,
    };
    assert_gone(
        &chat
            .open_group_conversation(&room, None)
            .await
            .expect_err("no such agent"),
    );
    assert_gone(
        &chat
            .set_conversation_agent_id(&thread, Some(&gone), tenant)
            .await
            .expect_err("no such agent"),
    );
    assert_eq!(
        w.bound(w.alice, &thread).await.as_deref(),
        Some(w.private.id.as_str()),
        "bug: a refused bind moved the thread"
    );

    let about = |agent_id| NewSubjectConversation {
        user_id: &alice,
        tenant_id: tenant,
        title: "Athlete",
        model: "mock-model",
        agent_id,
        subject: ConversationSubject {
            athlete_user_id: w.mallory.id,
            group_id: group,
        },
    };
    assert_gone(
        &chat
            .open_subject_conversation(&about(gone.as_str()))
            .await
            .expect_err("no such agent"),
    );
    assert_eq!(
        chat.count_conversations(&alice, tenant).await.unwrap(),
        held,
        "bug: a refused create left a conversation"
    );
    let opened = chat
        .open_subject_conversation(&about(w.private.id.as_str()))
        .await
        .unwrap()
        .conversation
        .id;
    assert_gone(
        &chat
            .open_subject_conversation(&about(gone.as_str()))
            .await
            .expect_err("no such agent"),
    );
    assert_gone(
        &chat
            .bind_subject_conversation(&SubjectBinding {
                user_id: &alice,
                tenant_id: tenant,
                athlete_user_id: w.mallory.id,
                from_group_id: group,
                group_id: group,
                agent_id: Some(&gone),
            })
            .await
            .expect_err("no such agent"),
    );
    assert_eq!(
        w.bound(w.alice, &opened).await.as_deref(),
        Some(w.private.id.as_str()),
        "bug: a refused bind moved the athlete's thread"
    );
}

/// An agent of `owner` in `category`, with two Example Inputs.
async fn agent_with_examples(w: &World, owner: Person, category: &str) -> PrivateAgent {
    let title = format!("Agent {}", Uuid::new_v4().simple());
    let persona = format!("Persona {}: tu aides.", Uuid::new_v4().simple());
    let request: CreateAgentRequest = serde_json::from_value(json!({
        "title": title,
        "system_prompt": persona,
        "category": category,
        "tags": [],
        "sample_prompts": EXAMPLES,
    }))
    .unwrap();
    let id = w
        .repos()
        .agents
        .create(owner.id, owner.tenant, &request)
        .await
        .unwrap()
        .id
        .to_string();
    PrivateAgent { id, title, persona }
}

const EXAMPLES: [&str; 2] = ["Quelle allure dimanche ?", "Combien de côtes mardi ?"];

/// A command that changes a room's agent welcomes it there, though the room's
/// row stays unbound, and the welcome's Example answers whoever taps it: a
/// member of another tenant, on their own unbound row, who cannot read the
/// agent.
#[tokio::test]
async fn a_rooms_new_agent_welcomes_it_and_its_example_resolves_for_a_member() {
    let w = world().await;
    let repos = w.repos();
    let chat = &repos.chat;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &w.private.id, "Samedi")
        .await
        .unwrap();
    for who in [w.alice, w.remy] {
        add_group_member(repos, group, who.id, who.tenant)
            .await
            .unwrap();
    }
    assert!(repos
        .groups
        .update_member_role(&group.to_string(), w.alice.id, GroupRole::Owner)
        .await
        .unwrap());
    let room = w.thread(w.alice, None, Some(group)).await;
    let other = w.thread(w.remy, None, Some(group)).await;
    let chosen = agent_with_examples(&w, w.alice, "training").await;

    let add = format!("/agent add {}", chosen.id);
    for expected in [true, false] {
        let ServedTurn::Command { command, .. } = w.serve(w.alice, &room, &add, false).await else {
            panic!("/agent add runs as a command");
        };
        assert_eq!(
            w.bound(w.alice, &room).await,
            None,
            "precondition: the room's row follows its group"
        );
        assert_eq!(
            command.welcome.is_some(),
            expected,
            "bug: a room is welcomed once, when its agent changes: {}",
            command.text
        );
        if let Some(welcome) = command.welcome {
            assert!(
                welcome.message.content.contains(&chosen.title),
                "{}",
                welcome.message.content
            );
            let card = welcome.card.expect("a room's welcome offers the examples");
            let values: Vec<&str> = card.actions.iter().map(|a| a.value.as_str()).collect();
            assert_eq!(values, ["ex:0:0", "ex:1:1"]);
        }
    }

    let ServedTurn::Pipeline(_) = w.serve(w.remy, &other, "ex:1:1", false).await else {
        panic!("bug: an Example tapped in an unbound room does not resolve");
    };
    let rows = chat
        .get_messages(&other, &w.remy.id.to_string(), w.remy.tenant)
        .await
        .unwrap();
    assert!(
        rows.iter()
            .any(|row| row.role == "user" && row.content == EXAMPLES[1]),
        "bug: the tap is not the example the member pressed"
    );
}

/// An agent that may not answer the thread it is bound to never welcomes it:
/// one given across tenants reads for its holder, and does not run there.
#[tokio::test]
async fn an_agent_that_does_not_answer_a_thread_neither_welcomes_nor_names_it() {
    let w = world().await;
    let repos = w.repos();
    w.give(&w.private.id, w.remy).await;
    assert!(
        repos
            .agents
            .get_by_id(&w.private.id, w.remy.id, w.remy.tenant)
            .await
            .unwrap()
            .is_some(),
        "precondition: Remy reads the agent he was given"
    );
    let house = private_agent(repos, w.remy, &[]).await;

    for (agent, answers) in [(&w.private, false), (&house, true)] {
        let thread = w.thread(w.remy, Some(&agent.id), None).await;
        assert_eq!(w.answering(w.remy, &thread).await.is_some(), answers);
        let user = w.remy.id.to_string();
        let conversation = repos
            .chat
            .get_conversation(&thread, &user, w.remy.tenant)
            .await
            .unwrap()
            .expect("the thread is stored");
        let posted = post_agent_welcome(
            repos,
            &w.resources.mcp.messaging_strings_registry,
            WelcomeTarget {
                conversation: &conversation,
                user_id: &user,
                conversation_tenant_id: w.remy.tenant,
                agent_id: &agent.id,
                agent_tenant_id: w.remy.tenant,
                locale: "fr",
                surface: SurfaceId::Web,
                renders_buttons: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            posted.is_some(),
            answers,
            "bug: the welcome and the turn name different agents"
        );
        assert_eq!(
            w.listed(w.remy, &thread).await.0,
            answers.then(|| agent.title.clone()),
            "bug: the list and the turn name different agents"
        );
    }
}

/// Feedback names the agent that answers: the group's on an unbound room row,
/// and none for a binding that may not answer.
#[tokio::test]
async fn feedback_names_the_agent_that_answers() {
    let w = world().await;
    let repos = w.repos();
    let current = private_agent(repos, w.alice, &[]).await;
    let group = create_coachless_group(repos, w.alice.id, w.alice.tenant, &current.id, "Samedi")
        .await
        .unwrap();
    add_group_member(repos, group, w.remy.id, w.remy.tenant)
        .await
        .unwrap();
    let room = w.thread(w.remy, None, Some(group)).await;
    let refused = w.thread(w.remy, Some(&w.private.id), None).await;
    let user = repos
        .users
        .get_global(w.remy.id)
        .await
        .unwrap()
        .expect("Remy is stored");
    let auth = format!(
        "Bearer {}",
        common::generate_test_token(&w.resources, &user).await
    );

    for (thread, direct, expected) in [
        (&room, false, current.id.as_str()),
        (&refused, true, "none"),
    ] {
        w.serve(w.remy, thread, QUESTION, direct).await;
        let reply = repos
            .chat
            .get_messages(thread, &w.remy.id.to_string(), w.remy.tenant)
            .await
            .unwrap()
            .into_iter()
            .rfind(|row| row.role == "assistant")
            .expect("the turn was answered")
            .id;
        let (events, guard) = capture_notify();
        let rated = AxumTestRequest::post(&format!(
            "/api/chat/conversations/{thread}/messages/{reply}/feedback"
        ))
        .header("authorization", &auth)
        .json(&json!({ "rating": "down" }))
        .send(ChatRoutes::routes(Arc::clone(&w.resources)))
        .await;
        drop(guard);
        assert_eq!(rated.status_code(), StatusCode::OK);
        assert_eq!(
            only(&events, "feedback.recorded").field("agent_id"),
            expected,
            "bug: feedback is not attributed to the agent that answered"
        );
    }
}

/// `/help` ranks its starters for the agent that answers the thread: a binding
/// that may not answer gives way to the athlete's own selection.
#[tokio::test]
async fn help_ranks_its_starters_for_the_agent_that_answers() {
    let w = world().await;
    let repos = w.repos();
    for flow in [MEET_TEAM, FINISH_PROFILE] {
        let today = Timestamp::now().utc_date();
        record(repos, w.remy.id, w.remy.tenant, flow, today, "web_chat")
            .await
            .unwrap();
    }
    let own = agent_with_examples(&w, w.remy, "nutrition").await;
    w.select(w.remy, &own.id).await;

    for bound in [&w.private.id, &own.id] {
        let thread = w.thread(w.remy, Some(bound), None).await;
        let ServedTurn::Command { command, .. } = w.serve(w.remy, &thread, "/help", true).await
        else {
            panic!("/help runs as a command");
        };
        let offered: Vec<&str> = command.actions.iter().map(|a| a.value.as_str()).collect();
        assert!(
            offered.iter().any(|value| value.ends_with(":fuel")),
            "bug: /help ranked no starter of the athlete's agent: {offered:?}"
        );
    }
}
