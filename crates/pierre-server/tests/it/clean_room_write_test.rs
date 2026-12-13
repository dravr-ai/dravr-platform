// ABOUTME: carnet#2041 slice E: a write a turn's reads of other members hold is composed in a clean room and lands
// ABOUTME: The clean room reads the person's own words alone, offers only the held write, and a platform turn keeps its refusal

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The clean-room writer, end to end (carnet#2041 slice E).
//!
//! A coach reads their roster, then asks to save something about
//! themselves: the turn read Alex and Bea, so the free-text write onto the
//! coach's own account is held. On a turn that answers a stored question it
//! is not refused: a clean room composes it from the coach's own words alone,
//! and the save lands with the clean room's arguments, never pass 1's.
//!
//! The model answers by what each request carries, never by a counter: a
//! request whose system message carries the `clean_room_write` prompt is the
//! clean room's, the person's last message names the question it answers, and
//! each request answers the round its tool results say it is in.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use dravr_tronc::dates::{CivilDate, Elapsed, Timestamp};
use embacle::types::ToolCallRequest;
use embacle_tool_host::ToolSurface;
use futures_util::stream;
use pierre_chat_pipeline::stages::turn_tools::{ToolLoading, TurnTools};
use pierre_chat_pipeline::turn::AmbientContext;
use pierre_chat_pipeline::turn_stop::{question_blocks, stop_marker};
use pierre_chat_pipeline::{
    CommandPersistence, InputSource, PipelineHooks, SurfaceId, SurfaceProfile, SurfaceRequest,
    ToolSessionTurn, TurnOrigin, TurnRequest,
};
use pierre_core::errors::AppError;
use pierre_core::llm::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, MessageRole, StreamChunk,
    TokenUsage,
};
use pierre_core::models::groups::UpdateGroupRequest;
use pierre_core::models::{
    AddMessageParams, CarriedRead, CarriedReads, ConversationTurnId, MessageRecord, PostPurpose,
    ReadWay, RoomQuote, RowPlace, STOPPED_TURN_FINISH_REASON,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, TransportPolicy};
use pierre_database::backends::factory::DatabaseBackend;
use pierre_database::repositories::training_plans::DraftOwner;
use pierre_llm::prompts::CLEAN_ROOM_WRITE_PROMPT;
use pierre_mcp_server::mcp::resources::tool_surface::HostedToolBridge;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_mcp_server::routes::chat::ChatRoutes;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_tool_runtime::chat_catalogue::SwitchedOff;
use pierre_tool_runtime::clean_room::{
    CleanRoomCall, CleanRoomOutcome, CleanRoomWriter, HeldOn, HeldWrite, TurnWriter,
    LOOPBACK_DEADLINE,
};
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::context::TURN_DIRECT_MESSAGE;
use pierre_tool_runtime::protocol::{UniversalRequest, UniversalResponse, UniversalToolExecutor};
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::CallerRole;
use serde_json::{json, Value};
use tokio::runtime::Builder;
use tokio::time::{sleep, Instant};
use uuid::Uuid;

use crate::common::{create_api_key_thread, create_test_server_resources_with_chat_provider};
use crate::helpers::axum_test::AxumTestRequest;
use crate::helpers::coach_roster_fixtures::{
    coach, coached_group, group_agent, join, person, seed_ride, Person,
};
use crate::helpers::language_classification::language_classification_reply;

const MODEL: &str = "mock-model";

/// What the coach asks once the roster is read.
const ASK: &str = "Remember that I ride every Sunday morning.";

/// What the coach said in the athlete's thread before the write turn.
const EARLIER_IN_THREAD: &str = "How did her intervals go on Tuesday?";

/// What pass 1 would have saved: drawn from the roster it read.
const PASS_ONE_OBJECT: &str = "pass-one-object-drawn-from-the-roster";

/// What the clean room saves: drawn from the coach's own words.
const CLEAN_OBJECT: &str = "sunday-morning-rides";

/// The roster read every coach turn here makes first.
const ROSTER: &str = "get_roster_overview";

/// The held write.
const WRITE: &str = "remember_fact";

/// A line of the clean room's prompt with no placeholder in it: it marks
/// the clean room's requests.
fn clean_room_marker() -> &'static str {
    CLEAN_ROOM_WRITE_PROMPT
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.contains("{{"))
        .expect("test setup bug: the clean_room_write prompt has a line with no placeholder")
}

/// A `remember_fact` call saving `object`.
fn remember(object: &str) -> (String, Value) {
    (
        WRITE.to_owned(),
        json!({
            "kind": "preference",
            "predicate_code": "prefer",
            "object": object,
            "confidence": 0.9,
        }),
    )
}

/// One request a turn made, as the model received it.
#[derive(Debug, Clone)]
struct Seen {
    /// The clean room's request.
    clean_room: bool,
    /// The person's last message in it: the question it answers.
    asked: String,
    /// Its system message.
    system: String,
    /// Every other message, joined.
    messages: String,
    /// The tools it declared.
    declared: Vec<String>,
}

/// The calls of each round of one pass.
type Rounds = Vec<Vec<(String, Value)>>;

/// What the model does for one question: the calls of each of pass 1's
/// rounds, and of each of its clean room's.
struct Script {
    /// The question, as the person's last message carries it.
    ask: String,
    pass_one: Rounds,
    clean_room: Rounds,
    /// What pass 1 says beside each round's calls, the preamble its tool
    /// round stores; none when empty.
    preamble: String,
}

/// Answers each round with the calls the script of the question it answers
/// names for it, and once that script is spent, or for a question no script
/// names, with a line of text.
#[derive(Default)]
struct Scripted {
    scripts: Vec<Script>,
    seen: Mutex<Vec<Seen>>,
}

impl Scripted {
    /// Pass 1 and its clean room for [`ASK`].
    fn new(pass_one: Rounds, clean_room: Rounds) -> Self {
        Self::default().answering(ASK, pass_one, clean_room)
    }

    /// Answer `ask` with these rounds too.
    fn answering(mut self, ask: &str, pass_one: Rounds, clean_room: Rounds) -> Self {
        self.scripts.push(Script {
            ask: ask.to_owned(),
            pass_one,
            clean_room,
            preamble: String::new(),
        });
        self
    }

    /// Answer `ask`'s pass 1 with `preamble` beside each round's calls.
    fn prefacing(mut self, ask: &str, preamble: &str) -> Self {
        if let Some(script) = self.scripts.iter_mut().find(|script| script.ask == ask) {
            preamble.clone_into(&mut script.preamble);
        }
        self
    }

    /// The script of the question `asked` carries.
    fn script_for(&self, asked: &str) -> Option<&Script> {
        self.scripts
            .iter()
            .find(|script| asked.contains(&script.ask))
    }

    /// The rounds a request answering `asked` follows.
    fn rounds_for(&self, asked: &str, clean_room: bool) -> Option<&Rounds> {
        self.script_for(asked).map(|script| {
            if clean_room {
                &script.clean_room
            } else {
                &script.pass_one
            }
        })
    }

    /// What pass 1 says beside the calls of a round answering `asked`.
    fn preamble_for(&self, asked: &str, clean_room: bool) -> &str {
        self.script_for(asked)
            .filter(|_| !clean_room)
            .map_or("", |script| script.preamble.as_str())
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn clean_rooms(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| seen.clean_room)
            .collect()
    }

    fn passes(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| !seen.clean_room)
            .collect()
    }

    /// The clean room's requests that answered `ask`.
    fn clean_rooms_for(&self, ask: &str) -> Vec<Seen> {
        self.clean_rooms()
            .into_iter()
            .filter(|seen| seen.asked.contains(ask))
            .collect()
    }

    /// Pass 1's requests that answered `ask`.
    fn passes_for(&self, ask: &str) -> Vec<Seen> {
        self.passes()
            .into_iter()
            .filter(|seen| seen.asked.contains(ask))
            .collect()
    }
}

fn answer(content: &str, calls: Option<&[(String, Value)]>) -> ChatResponse {
    ChatResponse {
        replay_blocks: None,
        content: content.to_owned(),
        model: MODEL.to_owned(),
        usage: Some(TokenUsage::new(10, 5, 15)),
        finish_reason: Some("stop".to_owned()),
        warnings: None,
        tool_calls: calls.map(|calls| {
            calls
                .iter()
                .enumerate()
                .map(|(at, (name, arguments))| ToolCallRequest {
                    id: format!("call-{at}-{name}"),
                    function_name: name.clone(),
                    arguments: arguments.clone(),
                })
                .collect()
        }),
    }
}

#[async_trait]
impl LlmProvider for Scripted {
    fn name(&self) -> &'static str {
        "clean_room_write_mock"
    }
    fn display_name(&self) -> &'static str {
        "Clean-room writer mock (carnet#2041)"
    }
    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::FUNCTION_CALLING | LlmCapabilities::SYSTEM_MESSAGES
    }
    fn default_model(&self) -> &'static str {
        MODEL
    }
    fn available_models(&self) -> &[String] {
        &[]
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        if let Some(locale) = language_classification_reply(request) {
            return Ok(answer(&locale, None));
        }
        // Background passes (memory extraction, judges) carry no tools.
        let Some(tools) = request.tools.as_deref().filter(|tools| !tools.is_empty()) else {
            return Ok(answer("[]", None));
        };
        let system = request
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::System)
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let clean_room = system.contains(clean_room_marker());
        let messages = request
            .messages
            .iter()
            .filter(|message| message.role != MessageRole::System)
            .map(|message| message.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        // The rounds this request follows: the tool results after the
        // person's own last message.
        let own = request
            .messages
            .iter()
            .rposition(|message| {
                message.role == MessageRole::User && !message.content.starts_with("[Tool Result")
            })
            .unwrap_or(0);
        // A pass follows the script of the question the person asked, and a
        // clean room the one of the stored question it composes from; any
        // other message is answered in a line.
        let asked = request.messages[own].content.clone();
        let script = self.rounds_for(&asked, clean_room);
        let preamble = self.preamble_for(&asked, clean_room);
        let rounds = request.messages[own..]
            .iter()
            .filter(|message| message.content.starts_with("[Tool Result"))
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>();
        let round = match script {
            Some(script) if !rounds.is_empty() => {
                // Each round answers every call it made, one message each.
                let mut seen = 0;
                let mut done = 0;
                for calls in script {
                    if seen + calls.len() > rounds.len() {
                        break;
                    }
                    seen += calls.len();
                    done += 1;
                }
                done
            }
            _ => 0,
        };
        self.seen.lock().unwrap().push(Seen {
            clean_room,
            asked,
            system,
            messages,
            declared: tools.iter().map(|tool| tool.name.clone()).collect(),
        });
        Ok(match script.and_then(|script| script.get(round)) {
            Some(calls) => answer(preamble, Some(calls)),
            None if clean_room => answer("Wrote what they asked.", None),
            None => answer("Saved.", None),
        })
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, AppError> {
        let chunk = StreamChunk {
            delta: String::new(),
            is_final: true,
            finish_reason: Some("stop".to_owned()),
        };
        Ok(Box::pin(stream::iter(vec![Ok(chunk)])))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        Ok(true)
    }
}

/// How a turn reaches the pipeline: the transport it is served over, the
/// surface that renders it, and the channel its rows are stamped with.
#[derive(Debug, Clone, Copy)]
struct Door {
    transport: Transport,
    surface: SurfaceId,
    channel: &'static str,
}

impl Door {
    /// Dravr's own web app.
    const APP: Self = Self {
        transport: Transport::WebApp,
        surface: SurfaceId::Web,
        channel: SurfaceId::Web.wire_channel(),
    };
    /// An agent's A2A text turn, as `a2a_coaching` runs it.
    const A2A: Self = Self {
        transport: Transport::A2a,
        surface: SurfaceId::A2a,
        channel: SurfaceId::A2a.wire_channel(),
    };
    /// The chat route under one of the account's API keys.
    const API_KEY: Self = Self {
        transport: Transport::ApiKey,
        surface: SurfaceId::Web,
        channel: SurfaceId::Web.wire_channel(),
    };
}

/// One row of Casey's a conversation held before the turn under test: an
/// agent reply, unless its role says otherwise.
#[derive(Debug, Clone, Copy)]
struct Reply<'a> {
    content: &'a str,
    /// The channel it came over.
    channel: &'a str,
    /// What it derived from.
    policy: TransportPolicy,
    /// The one member a row written before read records named.
    about: Option<Uuid>,
    /// Who it is from: `assistant` for a reply or a notice, `user` for
    /// Casey's question, `tool_call` or `tool_result` for a tool round's row.
    role: &'a str,
    /// What closed it, as a notice is stamped.
    finish_reason: Option<&'a str>,
    /// The markers it stored: a question's author, a stopped notice's
    /// question.
    blocks: Option<&'a str>,
}

impl<'a> Reply<'a> {
    /// A reply in the app drawn from nothing first-party only.
    const fn in_app(content: &'a str) -> Self {
        Self {
            content,
            channel: "web",
            policy: TransportPolicy::AnyTransport,
            about: None,
            role: "assistant",
            finish_reason: None,
            blocks: None,
        }
    }

    /// A row of `role` in the app, drawn from nothing first-party only.
    const fn of(role: &'a str, content: &'a str) -> Self {
        Self {
            role,
            ..Self::in_app(content)
        }
    }
}

/// What a turn carries beside the person's message.
#[derive(Debug, Default)]
struct Beside {
    /// The room message the person quoted, when the surface verified one.
    quote: Option<RoomQuote>,
    /// A group chat's recent room words its prompt carries.
    ambient: Option<AmbientContext>,
}

/// How main stored a row before carried reads existed (migration
/// 20261124130000): no record, no author, no unknown mark recorded
/// (migration 20261208140000).
const LEGACY_SQL: &str = "UPDATE chat_messages SET audience_recorded = FALSE, \
                          author_user_id = NULL, unknown_recorded = FALSE WHERE id = $1";

/// How a binary from before the unknown mark stored a row with its record: no
/// unknown mark recorded, so the transitional rule decides it.
const PRE_MIGRATION_SQL: &str = "UPDATE chat_messages SET unknown_recorded = FALSE WHERE id = $1";

/// A coach whose two athletes share with them.
struct Squad {
    res: Arc<ServerContext>,
    model: Arc<Scripted>,
    casey: Person,
    alex: Person,
    bea: Person,
    group: Uuid,
}

async fn squad(model: Scripted) -> Squad {
    let model = Arc::new(model);
    let res = create_test_server_resources_with_chat_provider(model.clone())
        .await
        .unwrap();
    let tag = Uuid::new_v4();
    let casey = coach(&res, &format!("casey-{tag}@clean-room.test"), "Casey Coach").await;
    let alex = person(&res, &format!("alex-{tag}@clean-room.test"), "Alex Athlete").await;
    let bea = person(&res, &format!("bea-{tag}@clean-room.test"), "Bea Bright").await;
    let agent = group_agent(&res, &casey).await;
    let group = coached_group(&res, casey.tenant, casey.id, &agent, "Squad").await;
    join(&res, group, alex.id, alex.tenant, true).await;
    join(&res, group, bea.id, bea.tenant, true).await;
    // A sharer with no connected source is listed as `NoSource` and none of
    // their training is read: the roster would then read no one.
    for athlete in [&alex, &bea] {
        seed_ride(&res, athlete, 2).await;
    }
    for who in [&casey, &alex, &bea] {
        res.common
            .repos
            .email_verification
            .mark_verified(who.id)
            .await
            .unwrap();
    }
    Squad {
        res,
        model,
        casey,
        alex,
        bea,
        group,
    }
}

impl Squad {
    /// Casey's own conversation.
    async fn home(&self) -> String {
        self.res
            .common
            .repos
            .chat
            .create_conversation(
                &self.casey.id.to_string(),
                self.casey.tenant,
                "Home",
                MODEL,
                None,
                None,
            )
            .await
            .unwrap()
            .id
    }

    /// Casey's thread about Alex.
    async fn alex_thread(&self) -> String {
        let response =
            AxumTestRequest::post(&format!("/api/chat/athletes/{}/thread", self.alex.id))
                .header("authorization", &self.casey.auth)
                .json(&json!({ "group_id": self.group }))
                .send(ChatRoutes::routes(Arc::clone(&self.res)))
                .await;
        assert_eq!(
            response.status_code(),
            StatusCode::OK,
            "test setup bug: the athlete thread was not opened"
        );
        response.json::<Value>()["id"]
            .as_str()
            .expect("test setup bug: the thread has an id")
            .to_owned()
    }

    /// `who`'s conversation in the squad's room, opened through the app's
    /// route.
    async fn room_of(&self, who: &Person) -> String {
        let response = AxumTestRequest::post(&format!("/api/chat/groups/{}/room", self.group))
            .header("authorization", &who.auth)
            .send(ChatRoutes::routes(Arc::clone(&self.res)))
            .await;
        assert!(
            matches!(response.status_code(), StatusCode::OK | StatusCode::CREATED),
            "test setup bug: the room was not opened: {}",
            response.status_code()
        );
        response.json::<Value>()["id"]
            .as_str()
            .expect("test setup bug: the room has an id")
            .to_owned()
    }

    /// `who` typing `content` in `conversation`, through the app's chat route.
    async fn send_in_app(&self, who: &Person, conversation: &str, content: &str) {
        let sent =
            AxumTestRequest::post(&format!("/api/chat/conversations/{conversation}/messages"))
                .header("authorization", &who.auth)
                .json(&json!({ "content": content }))
                .send(ChatRoutes::routes(Arc::clone(&self.res)))
                .await;
        assert_eq!(
            sent.status_code(),
            StatusCode::OK,
            "test setup bug: the app's turn did not run"
        );
    }

    /// The squad's room shows `who`'s training to every member: the group's
    /// switch is on, and so is their own sharing.
    async fn share_with_the_room(&self, who: &Person) {
        let groups = &self.res.common.repos.groups;
        let group = self.group.to_string();
        groups
            .update_group(
                &group,
                self.casey.tenant,
                &UpdateGroupRequest {
                    name: None,
                    description: None,
                    agent_id: None,
                    peer_data_sharing: Some(true),
                    respond_mode: None,
                    digest_mode: None,
                    is_active: None,
                },
                None,
            )
            .await
            .unwrap()
            .expect("test setup bug: Casey's tenant holds the squad");
        assert!(
            groups
                .update_peer_sharing_consent(&group, who.id, true)
                .await
                .unwrap(),
            "test setup bug: the member's room sharing was not granted"
        );
    }

    /// Casey typing `content` in `conversation`, as `origin` composes it.
    async fn turn(&self, conversation: &str, content: &str, origin: TurnOrigin) {
        self.turn_through(
            conversation,
            content,
            (origin, Door::APP),
            Beside::default(),
        )
        .await;
    }

    /// Casey typing `content` in `conversation`, as `origin` composes it,
    /// through `door`, with what the turn carries `beside` it.
    async fn turn_through(
        &self,
        conversation: &str,
        content: &str,
        (origin, door): (TurnOrigin, Door),
        beside: Beside,
    ) {
        let profile = SurfaceProfile::resolve(&SurfaceRequest {
            surface: door.surface,
            locale: "en".to_owned(),
            transport: None,
            prose_contract: None,
        });
        Box::pin(pierre_chat_pipeline::execute(
            &self.res.chat_pipeline_context(),
            TurnRequest {
                origin,
                input_source: InputSource::Typed,
                conversation_id: conversation.to_owned(),
                user_id: self.casey.id,
                conversation_tenant_id: self.casey.tenant,
                tool_tenant_id: self.casey.tenant,
                content: content.to_owned(),
                turn_id: ConversationTurnId::new(),
                ambient_context: beside.ambient,
                quote: beside.quote,
                channel_type: door.channel,
                transport: door.transport,
                is_direct_message: true,
                ambient_group_fallback: false,
                command_persistence: CommandPersistence::Always,
                sender_id: None,
                caller: None,
                hooks: PipelineHooks::none(),
                grant: OAuthScope::self_grant(),
            },
            &profile,
        ))
        .await
        .expect("the turn is served");
    }

    /// Casey's own conversation a turn through `door` runs in: the A2A
    /// thread an agent's text turns roll on in, the thread an API key posts
    /// on (carnet#1966), or the app's own.
    async fn thread_through(&self, door: Door) -> String {
        match door.transport {
            Transport::A2a => {
                let thread = self.home().await;
                let stamped = self
                    .res
                    .common
                    .repos
                    .chat
                    .set_conversation_channel(
                        &thread,
                        &self.casey.id.to_string(),
                        self.casey.tenant,
                        door.channel,
                    )
                    .await
                    .expect("test setup bug: the A2A thread is stamped");
                assert!(stamped, "test setup bug: the A2A thread is stamped");
                thread
            }
            Transport::ApiKey => {
                create_api_key_thread(&self.res, self.casey.id, self.casey.tenant, "Script")
                    .await
                    .expect("test setup bug: the API key's thread is opened")
            }
            _ => self.home().await,
        }
    }

    /// Store `reply` in Casey's `conversation`, carrying `carried`, after
    /// every row before it.
    async fn reply(
        &self,
        conversation: &str,
        reply: Reply<'_>,
        carried: &CarriedReads,
    ) -> MessageRecord {
        sleep(Duration::from_millis(5)).await;
        self.res
            .common
            .repos
            .chat
            .add_message_about(
                &AddMessageParams {
                    tenant_id: self.casey.tenant,
                    conversation_id: conversation,
                    user_id: &self.casey.id.to_string(),
                    role: reply.role,
                    content: reply.content,
                    token_count: None,
                    finish_reason: reply.finish_reason,
                    prompt_tokens: None,
                    model: None,
                    content_blocks: reply.blocks,
                    transport_policy: reply.policy,
                    channel_type: Some(reply.channel),
                    about_user_id: reply.about,
                    turn_attempted_write: None,
                    answered_by: None,
                    ai_consent_sources: &[],
                },
                carried,
            )
            .await
            .expect("test setup bug: the row is stored")
    }

    /// Store `content` as an agent reply of Casey's in `conversation` the way
    /// main wrote one before rows carried their reads ([`LEGACY_SQL`]),
    /// naming `about` when its turn read exactly one member.
    async fn legacy_reply(
        &self,
        conversation: &str,
        content: &str,
        about: Option<Uuid>,
    ) -> MessageRecord {
        let row = self
            .reply(
                conversation,
                Reply {
                    about,
                    ..Reply::in_app(content)
                },
                &CarriedReads::default(),
            )
            .await;
        self.restamp(LEGACY_SQL, &row.id).await;
        row
    }

    /// Run the one-row update `sql` on row `id`, as no writer of today would.
    async fn restamp(&self, sql: &'static str, id: &str) {
        match self.res.agent.database.backend() {
            DatabaseBackend::SQLite(db) => {
                sqlx::query(sql)
                    .bind(id)
                    .execute(db.pool())
                    .await
                    .expect("test setup bug: the row is restamped");
            }
            #[cfg(feature = "postgresql")]
            DatabaseBackend::PostgreSQL(db) => {
                sqlx::query(sql)
                    .bind(id)
                    .execute(db.pool())
                    .await
                    .expect("test setup bug: the row is restamped");
            }
        }
    }

    /// The newest agent reply in Casey's `conversation`: the reply of the
    /// turn that ran last there.
    async fn newest_reply(&self, conversation: &str) -> MessageRecord {
        self.res
            .common
            .repos
            .chat
            .get_messages(conversation, &self.casey.id.to_string(), self.casey.tenant)
            .await
            .expect("the conversation is read")
            .into_iter()
            .rfind(|row| row.role == "assistant")
            .expect("the turn stored a reply")
    }

    /// The reads row `id` of Casey's `conversation` was stored with.
    async fn reads_of(&self, conversation: &str, id: &str) -> Vec<CarriedRead> {
        self.res
            .common
            .repos
            .chat
            .list_message_reads(
                conversation,
                &self.casey.id.to_string(),
                self.casey.tenant,
                id,
            )
            .await
            .expect("the row's reads are read")
            .iter()
            .filter_map(|key| CarriedRead::from_key(key))
            .collect()
    }

    /// Whether Casey holds a draft of `athlete`'s plan.
    async fn has_draft_for(&self, athlete: &Person) -> bool {
        let (tenant, user, coach) = (
            athlete.tenant.to_string(),
            athlete.id.to_string(),
            self.casey.id.to_string(),
        );
        self.res
            .common
            .repos
            .training_plans
            .get_draft_plan(DraftOwner {
                tenant_id: &tenant,
                user_id: &user,
                coach_user_id: &coach,
            })
            .await
            .expect("the draft is read")
            .is_some()
    }

    /// The objects of every fact on `who`'s account.
    async fn facts(&self, who: &Person) -> Vec<String> {
        self.stamped_facts(who)
            .await
            .into_iter()
            .map(|(object, _)| object)
            .collect()
    }

    /// Every fact on `who`'s account, with what it was derived from.
    async fn stamped_facts(&self, who: &Person) -> Vec<(String, TransportPolicy)> {
        let memory = &self.res.common.repos.memory;
        let user = who.id.to_string();
        let kept = memory
            .list_user_facts(
                who.tenant,
                &user,
                None,
                None,
                50,
                TransportPolicy::FirstPartyOnly,
            )
            .await
            .unwrap();
        let drafts = memory
            .list_draft_user_facts(who.tenant, &user, 50, TransportPolicy::FirstPartyOnly)
            .await
            .unwrap();
        kept.into_iter()
            .chain(drafts)
            .map(|fact| (fact.object, fact.transport_policy))
            .collect()
    }
}

/// Where `row` stands in its conversation.
fn place_of(row: &MessageRecord) -> RowPlace {
    RowPlace {
        at: Timestamp::parse_from_rfc3339(&row.created_at)
            .expect("test setup bug: a stored row's time parses"),
        id: row.id.clone(),
    }
}

/// A roster read, then the held write twice in one round.
fn roster_then_two_writes() -> Vec<Vec<(String, Value)>> {
    vec![
        vec![(ROSTER.to_owned(), json!({}))],
        vec![remember(PASS_ONE_OBJECT), remember("a second held write")],
    ]
}

/// Tests 1, 2 and 7, and one clean room per turn: Home after a roster read.
async fn home_after_a_roster_read() {
    let squad = squad(Scripted::new(
        roster_then_two_writes(),
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let home = squad.home().await;

    squad.turn(&home, ASK, TurnOrigin::Athlete).await;

    let facts = squad.facts(&squad.casey).await;
    assert_eq!(
        facts,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the held write did not land with the clean room's arguments alone"
    );
    let rooms = squad.model.clean_rooms();
    assert_eq!(
        rooms.len(),
        1,
        "bug: the turn ran {} clean rooms, not one, as its write answered",
        rooms.len()
    );
    let room = &rooms[0];
    assert!(
        room.messages.contains(ASK),
        "bug: the clean room was not given the person's question: {}",
        room.messages
    );
    for leaked in [
        "Alex Athlete",
        "Bea Bright",
        PASS_ONE_OBJECT,
        "[Tool Result for get_roster_overview]",
    ] {
        assert!(
            !room.system.contains(leaked) && !room.messages.contains(leaked),
            "bug: the clean room saw {leaked:?}: {} / {}",
            room.system,
            room.messages
        );
    }
    assert!(
        room.declared.iter().any(|name| name == WRITE),
        "bug: the clean room was not offered its held write: {:?}",
        room.declared
    );
    for other in [
        ROSTER,
        "save_training_plan",
        "set_physiology",
        "commitment_create",
    ] {
        assert!(
            !room.declared.iter().any(|name| name == other),
            "bug: the clean room was offered {other}: {:?}",
            room.declared
        );
    }
    let passes = squad.model.passes();
    assert!(
        passes
            .iter()
            .all(|pass| pass.declared.iter().any(|name| name == WRITE)),
        "bug: a turn with a writer withheld the write its reads hold"
    );
    let after = passes
        .last()
        .expect("pass 1 read its round's answers")
        .messages
        .clone();
    assert!(
        after.contains("already had its one write composed"),
        "bug: a second held write in one turn was not refused: {after}"
    );
    assert!(
        !after.contains("start a new topic"),
        "bug: a held write sent the coach to a new topic: {after}"
    );
}

#[tokio::test]
async fn a_save_after_a_roster_read_lands_with_the_clean_rooms_arguments() {
    home_after_a_roster_read().await;
}

/// Test 12: the in-process clean room runs inside the turn's own tool loop
/// on a 2 MB stack, the size of a debug test thread, without overflowing.
#[test]
fn the_clean_room_runs_on_a_two_megabyte_stack() {
    let turn = thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test setup bug: a runtime")
                .block_on(home_after_a_roster_read());
        })
        .expect("test setup bug: a thread");
    turn.join()
        .expect("bug: the clean room overflowed a 2 MB stack");
}

/// Test 9: a turn the platform composed has no writer: its listing withholds
/// the write once the roster is read, and dispatch refuses it as it always
/// did, with no clean room.
#[tokio::test]
async fn a_platform_turn_keeps_its_refusal_and_its_narrowed_listing() {
    let squad = squad(Scripted::new(
        vec![
            vec![(ROSTER.to_owned(), json!({}))],
            vec![remember(PASS_ONE_OBJECT)],
        ],
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let home = squad.home().await;

    squad
        .turn(
            &home,
            ASK,
            TurnOrigin::Platform(PostPurpose::BackfillComplete),
        )
        .await;

    assert_eq!(
        squad.model.clean_rooms().len(),
        0,
        "bug: a platform turn ran a clean room"
    );
    assert_eq!(
        squad.facts(&squad.casey).await,
        Vec::<String>::new(),
        "bug: a platform turn saved what its roster read held"
    );
    let passes = squad.model.passes();
    let after_read = passes.get(1).expect("pass 1 asked again after the read");
    assert!(
        !after_read.declared.iter().any(|name| name == WRITE),
        "bug: a platform turn kept offering the write its read holds: {:?}",
        after_read.declared
    );
    let answered = passes
        .last()
        .expect("pass 1 read its answers")
        .messages
        .clone();
    assert!(
        answered.contains("this conversation read another athlete's data"),
        "bug: the platform turn's write was not refused: {answered}"
    );
}

/// Test 11: in Casey's thread about Alex, a turn with a writer answers the
/// coach's own read, withholds the roster read, and composes the coach's own
/// write on the coach's own seat, from the question alone: it lands on the
/// coach, never on Alex.
#[tokio::test]
async fn a_coachs_own_write_from_the_athlete_thread_lands_on_the_coach() {
    let squad = squad(Scripted::new(
        vec![
            vec![("recall_user_memory".to_owned(), json!({}))],
            vec![remember(PASS_ONE_OBJECT)],
        ],
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let thread = squad.alex_thread().await;
    squad
        .turn(&thread, EARLIER_IN_THREAD, TurnOrigin::Athlete)
        .await;

    squad.turn(&thread, ASK, TurnOrigin::Athlete).await;

    let passes = squad.model.passes();
    let asked = passes
        .iter()
        .find(|pass| pass.messages.contains(ASK))
        .expect("the write turn's first request");
    for offered in [WRITE, "recall_user_memory"] {
        assert!(
            asked.declared.iter().any(|name| name == offered),
            "bug: {offered} is withheld from the coach's thread: {:?}",
            asked.declared
        );
    }
    assert!(
        !asked.declared.iter().any(|name| name == ROSTER),
        "bug: a roster read is offered in the thread about one athlete"
    );
    let answered = passes
        .last()
        .expect("pass 1 read its answers")
        .messages
        .clone();
    assert!(
        answered.contains("[Tool Result for recall_user_memory]")
            && !answered.contains("'recall_user_memory' is not available"),
        "bug: the coach's own read was not answered in the thread: {answered}"
    );
    let rooms = squad.model.clean_rooms();
    let room = rooms
        .first()
        .expect("bug: no clean room composed the coach's write");
    assert!(
        !room.messages.contains(EARLIER_IN_THREAD) && !room.system.contains("Alex Athlete"),
        "bug: the clean room read the thread: {} / {}",
        room.system,
        room.messages
    );
    assert_eq!(
        squad.facts(&squad.casey).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the coach's own write did not land on the coach"
    );
    assert_eq!(
        squad.facts(&squad.alex).await,
        Vec::<String>::new(),
        "bug: the coach's own write landed on the athlete"
    );
}

/// What a loopback call handed its clean room, and the answer it gives.
#[derive(Default)]
struct StubWriter {
    held: Mutex<Vec<(HeldWrite, Option<Instant>)>>,
}

#[async_trait]
impl CleanRoomWriter for StubWriter {
    async fn write(&self, held: HeldWrite, deadline: Option<Instant>) -> CleanRoomOutcome {
        self.held.lock().unwrap().push((held, deadline));
        CleanRoomOutcome::Written(UniversalResponse {
            success: true,
            result: Some(json!({ "composed": "in-the-clean-room" })),
            error: None,
            metadata: None,
        })
    }
}

/// Test 8: on the loopback tier, the agent's call is answered by the clean
/// room inside the call, bounded by its own deadline, given only the tool and
/// whose account it lands on; a second held write is refused.
async fn the_loopback_takes_the_write_through_the_clean_room() {
    let squad = squad(Scripted::new(Vec::new(), Vec::new())).await;
    let home = squad.home().await;
    let writer = Arc::new(StubWriter::default());
    let runtime: Arc<dyn ToolRuntime> = squad.res.clone();
    let bridge = HostedToolBridge::new(true, squad.res.mcp.tool_registry.clone(), runtime);
    let caller = squad.casey.id.to_string();
    let switched_off = SwitchedOff::default();
    let grant = OAuthScope::self_grant();
    let provenance = Provenance::new();
    let (first, second, listed) = ai_scope::serve_over(
        Transport::WebApp,
        ai_scope::tracking(provenance, async {
            // The turn read Alex before the agent listed.
            ai_scope::note_member_read(CarriedRead::coach(
                squad.alex.id,
                squad.group,
                squad.casey.id,
            ));
            let tools = TurnTools::new(
                ToolSessionTurn {
                    user_id: &caller,
                    tenant_id: squad.casey.tenant,
                    conversation_tenant_id: squad.casey.tenant,
                    conversation_id: &home,
                    turn_id: ConversationTurnId::new(),
                    turn_agent_id: None,
                    budget: 10,
                    seat: TurnSeat::Subject,
                    switched_off: &switched_off,
                    grant: &grant,
                    role: CallerRole::default(),
                    origin: TurnOrigin::Athlete,
                },
                ToolLoading::AllLoaded,
            )
            .with_writer(Some(TurnWriter::new(writer.clone())));
            let surface = bridge.turn_surface(&tools);
            let listed = surface.list_tools().await;
            let pass_one = remember(PASS_ONE_OBJECT).1;
            let first = surface.call(WRITE, &pass_one).await;
            let second = surface.call(WRITE, &pass_one).await;
            (first, second, listed)
        }),
    )
    .await;

    assert!(
        listed.iter().any(|tool| tool.name == WRITE),
        "bug: the loopback withheld a write its turn's writer composes"
    );
    assert!(
        !first.is_error && first.text.contains("in-the-clean-room"),
        "bug: the held write was not answered by the clean room: {}",
        first.text
    );
    let held = writer.held.lock().unwrap().clone();
    assert_eq!(
        held.len(),
        1,
        "bug: the turn composed {} writes",
        held.len()
    );
    let (write, deadline) = &held[0];
    assert_eq!(
        write,
        &HeldWrite {
            tool_name: WRITE.to_owned(),
            target: squad.casey.id,
            on: HeldOn::OwnAccount,
        },
        "bug: the clean room was handed something other than the tool and its target"
    );
    assert!(
        deadline.is_some_and(|deadline| deadline <= Instant::now() + LOOPBACK_DEADLINE),
        "bug: a loopback clean room ran with no deadline of its own: {deadline:?}"
    );
    assert!(
        second.is_error && second.text.contains("clean_room_spent"),
        "bug: a second held write took the turn's clean room again: {}",
        second.text
    );
    assert_eq!(
        squad.facts(&squad.casey).await,
        Vec::<String>::new(),
        "bug: pass 1's arguments were written"
    );
}

#[tokio::test]
async fn a_loopback_call_takes_the_write_through_the_clean_room() {
    the_loopback_takes_the_write_through_the_clean_room().await;
}

/// The loopback stack case next to test 12: the clean room runs inside the
/// loopback call on a 2 MB stack.
#[test]
fn a_loopback_clean_room_runs_on_a_two_megabyte_stack() {
    let call = thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test setup bug: a runtime")
                .block_on(the_loopback_takes_the_write_through_the_clean_room());
        })
        .expect("test setup bug: a thread");
    call.join()
        .expect("bug: the loopback clean room overflowed a 2 MB stack");
}

/// A clean room executor for Casey's held `remember_fact`, inside a fresh
/// scope that `prior` reads were noted in.
async fn clean_room_call(
    squad: &Squad,
    prior: Option<CarriedRead>,
    args: Value,
) -> (CleanRoomCall, Result<UniversalResponse, String>) {
    let call = CleanRoomCall::new(
        HeldWrite {
            tool_name: WRITE.to_owned(),
            target: squad.casey.id,
            on: HeldOn::OwnAccount,
        },
        squad.casey.id,
        None,
    );
    let answered = ai_scope::serve_over(
        Transport::WebApp,
        ai_scope::tracking(Provenance::new(), async {
            if let Some(read) = prior {
                ai_scope::note_member_read(read);
            }
            UniversalToolExecutor::new(squad.res.clone())
                .with_scopes(OAuthScope::self_grant())
                .with_turn_token(Uuid::new_v4().to_string())
                .inside_clean_room(call.clone())
                .execute_tool(UniversalRequest {
                    tool_name: WRITE.to_owned(),
                    parameters: args,
                    user_id: squad.casey.id.to_string(),
                    protocol: "chat".to_owned(),
                    tenant_id: Some(squad.casey.tenant.to_string()),
                })
                .await
                .map_err(|e| e.to_string())
        }),
    )
    .await;
    (call, answered)
}

/// Test 4: a read of a second member inside the clean room refuses its
/// write, by the same rule a turn's own reads do.
#[tokio::test]
async fn a_second_members_read_inside_the_clean_room_refuses_its_write() {
    let squad = squad(Scripted::new(Vec::new(), Vec::new())).await;

    let read_bea = CarriedRead::peer(Uuid::new_v4(), Some(squad.group));
    let (call, answered) = clean_room_call(&squad, Some(read_bea), remember(CLEAN_OBJECT).1).await;

    let answered = answered.expect("the write is answered");
    assert!(
        !answered.success,
        "bug: the clean room wrote after reading another member: {answered:?}"
    );
    assert_eq!(
        call.answer().map(|answer| answer.success),
        Some(false),
        "bug: the refusal is not the clean room's answer"
    );
    assert_eq!(
        squad.facts(&squad.casey).await,
        Vec::<String>::new(),
        "bug: a fact drawn from another member landed"
    );
}

/// Test 5: a write onto someone other than the account it was held for is
/// refused before it runs, and the clean room may still write onto its
/// target.
#[tokio::test]
async fn a_clean_room_write_onto_another_account_is_refused() {
    let squad = squad(Scripted::new(Vec::new(), Vec::new())).await;
    let mut onto_alex = remember(CLEAN_OBJECT).1;
    onto_alex["athlete"] = json!("Alex Athlete");

    let (call, answered) = clean_room_call(&squad, None, onto_alex).await;

    let answered = answered.expect("the refusal is an answer");
    assert!(
        !answered.success && !call.started(),
        "bug: a write held onto the caller's own account ran naming Alex: {answered:?}"
    );

    let (_, onto_target) = clean_room_call(&squad, None, remember(CLEAN_OBJECT).1).await;
    assert!(
        onto_target.expect("the write is answered").success,
        "bug: the clean room's write onto its own target was refused"
    );
    assert_eq!(
        squad.facts(&squad.casey).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the write onto the target did not land"
    );
}

/// Trigger 2: a free-text write onto Alex, from a turn that read another
/// member besides her, is handed by the plan tool's body to the turn's clean
/// room, with Alex as its target, instead of refused.
#[tokio::test]
async fn a_write_onto_a_named_athlete_after_reading_another_is_composed_for_her() {
    let squad = squad(Scripted::new(Vec::new(), Vec::new())).await;
    // `prescribe_workout` needs a data source: the chokepoint refuses a
    // caller with none before the tool body names whose calendar it writes.
    seed_ride(&squad.res, &squad.casey, 2).await;
    let home = squad.home().await;
    let writer = Arc::new(StubWriter::default());
    let role = CallerRole::resolve(&squad.res.common.repos, squad.casey.id).await;
    let runtime: Arc<dyn ToolRuntime> = squad.res.clone();
    let another = CarriedRead::coach(Uuid::new_v4(), squad.group, squad.casey.id);
    let answered = TURN_DIRECT_MESSAGE
        .scope(
            Some(true),
            ai_scope::tracking(Provenance::new(), async {
                ai_scope::note_member_read(another);
                UniversalToolExecutor::new(runtime)
                    .with_scopes(OAuthScope::self_grant())
                    .with_transport(Transport::WebApp)
                    .with_turn_role(role)
                    .with_conversation_id(home.clone())
                    .with_conversation_tenant(squad.casey.tenant.as_uuid())
                    .with_turn_token(Uuid::new_v4().to_string())
                    .with_seat(TurnSeat::Subject)
                    .with_turn_writer(TurnWriter::new(writer.clone()))
                    .execute_tool(UniversalRequest {
                        tool_name: "prescribe_workout".to_owned(),
                        parameters: json!({
                            "athlete": "Alex",
                            "date": "2026-12-01",
                            "template_slug": "long_run_z2",
                        }),
                        user_id: squad.casey.id.to_string(),
                        protocol: "test".to_owned(),
                        tenant_id: Some(squad.casey.tenant.to_string()),
                    })
                    .await
            }),
        )
        .await
        .expect("the call is answered");

    let composed = answered
        .result
        .as_ref()
        .is_some_and(|result| result.to_string().contains("in-the-clean-room"));
    assert!(
        answered.success && composed,
        "bug: the write onto Alex was not answered by the clean room: {answered:?}"
    );
    let held = writer.held.lock().unwrap().clone();
    assert_eq!(
        held.into_iter().map(|(write, _)| write).collect::<Vec<_>>(),
        vec![HeldWrite {
            tool_name: "prescribe_workout".to_owned(),
            target: squad.alex.id,
            on: HeldOn::NamedAthlete,
        }],
        "bug: the clean room was not handed the write onto Alex alone"
    );
}

/// The Monday a week from this one.
fn next_monday() -> CivilDate {
    let today = Timestamp::now().utc_date();
    let this = today - Elapsed::days(i64::from(today.weekday().num_days_from_monday()));
    this + Elapsed::days(7)
}

/// A `save_training_plan` call: a season's outline and one easy week, onto
/// `athlete` when it names one, else onto whoever the conversation acts for.
fn plan_save(athlete: Option<&str>) -> (String, Value) {
    let monday = next_monday();
    let days: Vec<Value> = (0..7)
        .map(|offset| {
            json!({
                "date": (monday + Elapsed::days(offset)).to_string(),
                "sport": "run",
                "workout": "easy aerobic run",
                "duration_min": 40,
                "intensity": "Z2",
            })
        })
        .collect();
    let mut arguments = json!({
        "outline": {
            "goal_race": {
                "name": "Spring Trail",
                "date": "2027-05-16",
                "discipline": "trail",
                "priority": "A",
            },
            "strategy": "build toward the spring trail",
        },
        "weeks": [{ "week_start": monday.to_string(), "focus": "aerobic base", "days": days }],
    });
    if let Some(athlete) = athlete {
        arguments["athlete"] = json!(athlete);
    }
    ("save_training_plan".to_owned(), arguments)
}

/// A `get_training_plan` call naming `athlete`: a read of them the coach way.
fn plan_read(athlete: &str) -> (String, Value) {
    (
        "get_training_plan".to_owned(),
        json!({ "athlete": athlete }),
    )
}

/// A `set_goal` call: a weekly distance goal of `kilometres`, a free-text
/// write onto the caller's own account that an outside client is offered.
fn weekly_goal(kilometres: u32) -> (String, Value) {
    (
        "set_goal".to_owned(),
        json!({ "goal_type": "distance", "target_value": kilometres, "timeframe": "week" }),
    )
}

/// What Casey asks once Bea's plan is read: a week for Alex.
const WEEK_FOR_ALEX: &str = "Build Alex a week of easy running.";

/// What Casey asks on the next turn: a week for Bea.
const WEEK_FOR_BEA: &str = "Give Bea the same kind of week.";

/// Test 6: the clean room's reads reach pass 1's reply, and the hold of what
/// follows. Casey reads Bea's plan, then asks for a week for Alex: the save
/// onto Alex is held, and its clean room reads Alex's plan before it saves.
/// Pass 1 never read Alex, yet its reply carries her read the coach way, not
/// only the write's own mark; replayed on the next turn, that read holds a
/// save onto Bea, which a write onto Alex alone would not (carnet#1511 call
/// 35). The reply is in Casey's own conversation, which no room relays, so
/// the hold is what is observed.
#[tokio::test]
async fn the_clean_rooms_reads_reach_the_reply_and_hold_the_next_write() {
    let squad = squad(
        Scripted::default()
            .answering(
                WEEK_FOR_ALEX,
                vec![vec![plan_read("Bea")], vec![plan_save(Some("Alex"))]],
                vec![vec![plan_read("Alex")], vec![plan_save(Some("Alex"))]],
            )
            .answering(
                WEEK_FOR_BEA,
                vec![vec![plan_save(Some("Bea"))]],
                vec![vec![plan_save(Some("Bea"))]],
            ),
    )
    .await;
    let home = squad.home().await;

    squad.turn(&home, WEEK_FOR_ALEX, TurnOrigin::Athlete).await;

    assert_ne!(
        squad.model.clean_rooms_for(WEEK_FOR_ALEX).len(),
        0,
        "premise: the save onto Alex after a read of Bea is composed in a clean room"
    );
    assert!(
        squad.has_draft_for(&squad.alex).await,
        "premise: the clean room saved Alex's week"
    );
    let reply = squad.newest_reply(&home).await;
    let reads = squad.reads_of(&home, &reply.id).await;
    let read_the_coach_way = |member: Uuid| {
        reads
            .iter()
            .any(|read| read.member == member && read.way == ReadWay::Coach)
    };
    assert!(
        read_the_coach_way(squad.bea.id),
        "premise: pass 1's reply carries its own read of Bea: {reads:?}"
    );
    assert!(
        read_the_coach_way(squad.alex.id),
        "bug: pass 1's reply does not carry the clean room's read of Alex, so no relay or \
         hold decided by the reply's own reads sees it: {reads:?}"
    );

    squad.turn(&home, WEEK_FOR_BEA, TurnOrigin::Athlete).await;

    assert_ne!(
        squad.model.clean_rooms_for(WEEK_FOR_BEA).len(),
        0,
        "bug: a save onto Bea was not held by the read of Alex the last turn's clean room made"
    );
    assert!(
        squad.has_draft_for(&squad.bea).await,
        "bug: the held save onto Bea was not composed for her"
    );
}

/// What Casey asks in the thread about Alex: her plan.
const ALEX_PLAN: &str = "Save Alex's plan for next week.";

/// A reply in a coach's conversation from before read records that named the
/// one member its turn read.
const LEGACY_ABOUT: &str = "legacy-about-one: her intervals on Tuesday were strong";

/// A reply in the same conversation from before read records that named no
/// one: it may have drawn on anyone (carnet#1511 A8).
const LEGACY_UNNAMED: &str = "legacy-unnamed: the squad's long rides went well";

/// Test 10, Fred: a coach's thread about one athlete holds rows from before
/// read records, a reply naming her and a reply naming no one. Pass 1 replays
/// them, so its save onto Alex is held; the clean room composes it from the
/// coach's recorded rows alone, none of the legacy ones, and the plan lands.
#[tokio::test]
async fn a_plan_save_in_a_thread_with_legacy_rows_lands_through_the_clean_room() {
    let squad = squad(Scripted::default().answering(
        ALEX_PLAN,
        vec![vec![plan_save(None)]],
        vec![vec![plan_save(None)]],
    ))
    .await;
    let thread = squad.alex_thread().await;
    // The unnamed reply first: a read of Alex the replay did not admit would
    // keep every row after it from pass 1.
    squad.legacy_reply(&thread, LEGACY_UNNAMED, None).await;
    squad
        .legacy_reply(&thread, LEGACY_ABOUT, Some(squad.alex.id))
        .await;

    squad.turn(&thread, ALEX_PLAN, TurnOrigin::Athlete).await;

    let passes = squad.model.passes_for(ALEX_PLAN);
    let first = passes.first().expect("pass 1 asked the model");
    for legacy in [LEGACY_UNNAMED, LEGACY_ABOUT] {
        assert!(
            first.messages.contains(legacy),
            "premise: pass 1 replays {legacy:?}: {}",
            first.messages
        );
    }
    let rooms = squad.model.clean_rooms_for(ALEX_PLAN);
    assert_ne!(
        rooms.len(),
        0,
        "bug: the save onto Alex was not composed in a clean room"
    );
    for room in &rooms {
        for legacy in [LEGACY_UNNAMED, LEGACY_ABOUT] {
            assert!(
                !room.messages.contains(legacy) && !room.system.contains(legacy),
                "bug: the clean room read {legacy:?}, written before read records: {}",
                room.messages
            );
        }
    }
    assert!(
        squad.has_draft_for(&squad.alex).await,
        "bug: the coach's plan save onto Alex did not land through the clean room"
    );
}

/// What Casey asks on an outside client: a weekly goal for himself.
const WEEKLY_GOAL: &str = "Set me a weekly distance goal.";

/// A reply of Casey's derived from data whose provider keeps it on Dravr's
/// own surfaces (carnet#769).
const FIRST_PARTY_ROW: &str = "first-party-row: the relay's hill session read well";

/// A reply of Casey's derived from nothing first-party only.
const OPEN_ROW: &str = "open-row: the weekly volume is steady";

/// A reply of Casey's that read Bea.
const BEA_ROW: &str = "bea-row: Bea's long ride was strong";

/// Casey's `conversation` as an earlier turn through `door` left it: a reply
/// derived from first-party-only data, an open one, and one carrying Casey's
/// read of Bea, which holds the next turn's free-text write onto his own
/// account.
async fn seed_thread(squad: &Squad, conversation: &str, door: Door) {
    let over = |content: &'static str| Reply {
        channel: door.channel,
        ..Reply::in_app(content)
    };
    let first_party = Reply {
        policy: TransportPolicy::FirstPartyOnly,
        ..over(FIRST_PARTY_ROW)
    };
    let none = CarriedReads::default();
    squad.reply(conversation, first_party, &none).await;
    squad.reply(conversation, over(OPEN_ROW), &none).await;
    let bea = CarriedReads::made_here([CarriedRead::coach(
        squad.bea.id,
        squad.group,
        squad.casey.id,
    )]);
    squad.reply(conversation, over(BEA_ROW), &bea).await;
}

/// Test 13: on an agent's A2A text turn and on an API-key text turn, a held
/// write's clean room never reads a row derived from first-party-only data,
/// and pass 1's reply keeps the stamp its own derivation earned, so it is
/// still delivered to the outside caller (`a2a_coaching`'s
/// `deliverable_reply`, carnet#769). The thread's open rows still reach the
/// clean room there. The app is the control: its clean room reads the
/// first-party row, and the reply is stamped first-party only.
#[tokio::test]
async fn an_outside_text_turns_clean_room_never_reads_a_first_party_row() {
    for door in [Door::A2A, Door::API_KEY, Door::APP] {
        let squad = squad(Scripted::default().answering(
            WEEKLY_GOAL,
            vec![vec![weekly_goal(40)]],
            vec![vec![weekly_goal(60)]],
        ))
        .await;
        let thread = squad.thread_through(door).await;
        seed_thread(&squad, &thread, door).await;

        squad
            .turn_through(
                &thread,
                WEEKLY_GOAL,
                (TurnOrigin::Athlete, door),
                Beside::default(),
            )
            .await;

        let rooms = squad.model.clean_rooms_for(WEEKLY_GOAL);
        assert_ne!(
            rooms.len(),
            0,
            "bug: {door:?}: the goal a read of Bea holds was not composed in a clean room"
        );
        let room = &rooms[0];
        assert!(
            room.messages.contains(OPEN_ROW),
            "premise: {door:?}: the clean room reads the thread's own open rows: {}",
            room.messages
        );
        assert!(
            !room.messages.contains(BEA_ROW),
            "bug: {door:?}: the clean room read a row carrying Bea: {}",
            room.messages
        );
        let reply = squad.newest_reply(&thread).await;
        if door.transport.is_first_party() {
            assert!(
                room.messages.contains(FIRST_PARTY_ROW),
                "control: {door:?}: the clean room reads the first-party row in the app: {}",
                room.messages
            );
            assert_eq!(
                reply.transport_policy,
                TransportPolicy::FirstPartyOnly,
                "control: {door:?}: a reply drawn from the first-party row is stamped first-party"
            );
        } else {
            assert!(
                !room.messages.contains(FIRST_PARTY_ROW),
                "bug: {door:?}: the clean room read a row derived from first-party-only data: {}",
                room.messages
            );
            assert!(
                squad
                    .model
                    .passes_for(WEEKLY_GOAL)
                    .iter()
                    .all(|pass| !pass.messages.contains(FIRST_PARTY_ROW)),
                "premise: {door:?}: pass 1's own history keeps the first-party row out"
            );
            assert_eq!(
                reply.transport_policy,
                TransportPolicy::AnyTransport,
                "bug: {door:?}: the clean room stamped the reply first-party only, so the \
                 outside caller is never delivered it"
            );
        }
    }
}

/// v5 item 5: the clean room's write is stamped from its own scope. Composed
/// from Home holding Casey's reply derived from first-party-only data, the
/// fact it saves is stamped first-party only; from Home holding none, it is
/// not.
#[tokio::test]
async fn a_clean_room_built_from_a_first_party_row_stamps_its_write_first_party() {
    for first_party in [true, false] {
        let squad = squad(Scripted::new(
            vec![
                vec![(ROSTER.to_owned(), json!({}))],
                vec![remember(PASS_ONE_OBJECT)],
            ],
            vec![vec![remember(CLEAN_OBJECT)]],
        ))
        .await;
        let home = squad.home().await;
        if first_party {
            let row = Reply {
                policy: TransportPolicy::FirstPartyOnly,
                ..Reply::in_app(FIRST_PARTY_ROW)
            };
            squad.reply(&home, row, &CarriedReads::default()).await;
        }

        squad.turn(&home, ASK, TurnOrigin::Athlete).await;

        let rooms = squad.model.clean_rooms_for(ASK);
        assert_ne!(
            rooms.len(),
            0,
            "premise: the write the roster read holds is composed in a clean room"
        );
        assert_eq!(
            rooms[0].messages.contains(FIRST_PARTY_ROW),
            first_party,
            "premise: the clean room reads the first-party reply exactly when Home holds one: {}",
            rooms[0].messages
        );
        let stamp = if first_party {
            TransportPolicy::FirstPartyOnly
        } else {
            TransportPolicy::AnyTransport
        };
        assert_eq!(
            squad.stamped_facts(&squad.casey).await,
            vec![(CLEAN_OBJECT.to_owned(), stamp)],
            "bug: the clean room's write is not stamped from the rows it was composed from \
             (Home holds a first-party reply: {first_party})"
        );
    }
}

/// A reply a binary from before the unknown mark stored after a legacy row
/// whose reads no row names.
const PRE_MIGRATION_ROW: &str = "pre-migration-row: the squad's tempo day moved to Thursday";

/// A reply that replayed that legacy row, carrying its unknown mark.
const UNKNOWN_MARKED_ROW: &str = "unknown-marked-row: the group's volume rose this week";

/// A reply of Casey's that carries no read at all.
const OWN_ROW: &str = "own-row: your Sunday rides are your long days";

/// Test 2, the unknown marks: in Casey's Home, a reply from before read
/// records that named no one, where another named Bea, may have drawn on
/// anyone (carnet#1511 A8). A reply an older binary stored after it carries
/// its mark by the transitional rule, and one stored since carries it
/// explicitly. Pass 1 replays both; the clean room reads neither, nor the
/// legacy rows, and still reads Casey's own reply that carries nothing.
#[tokio::test]
async fn an_unknown_marked_or_pre_migration_row_never_reaches_the_clean_room() {
    let squad = squad(Scripted::new(
        vec![
            vec![(ROSTER.to_owned(), json!({}))],
            vec![remember(PASS_ONE_OBJECT)],
        ],
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let home = squad.home().await;
    let none = CarriedReads::default();
    let unnamed = squad.legacy_reply(&home, LEGACY_UNNAMED, None).await;
    let pre_migration = squad
        .reply(&home, Reply::in_app(PRE_MIGRATION_ROW), &none)
        .await;
    squad.restamp(PRE_MIGRATION_SQL, &pre_migration.id).await;
    let marked = CarriedReads::replayed(
        Vec::<CarriedRead>::new(),
        BTreeMap::new(),
        Some(place_of(&unnamed)),
    );
    squad
        .reply(&home, Reply::in_app(UNKNOWN_MARKED_ROW), &marked)
        .await;
    squad.reply(&home, Reply::in_app(OWN_ROW), &none).await;
    // Last: a read of Bea the replay did not admit would keep every row
    // after it from pass 1.
    squad
        .legacy_reply(&home, LEGACY_ABOUT, Some(squad.bea.id))
        .await;

    squad.turn(&home, ASK, TurnOrigin::Athlete).await;

    let passes = squad.model.passes_for(ASK);
    let first = passes.first().expect("pass 1 asked the model");
    for replayed in [PRE_MIGRATION_ROW, UNKNOWN_MARKED_ROW] {
        assert!(
            first.messages.contains(replayed),
            "premise: pass 1 replays {replayed:?}: {}",
            first.messages
        );
    }
    let rooms = squad.model.clean_rooms_for(ASK);
    assert_ne!(
        rooms.len(),
        0,
        "bug: the held write was not composed in a clean room"
    );
    let room = &rooms[0];
    assert!(
        room.messages.contains(OWN_ROW),
        "premise: the clean room reads Casey's own reply that carries nothing: {}",
        room.messages
    );
    for unknown in [
        LEGACY_UNNAMED,
        PRE_MIGRATION_ROW,
        UNKNOWN_MARKED_ROW,
        LEGACY_ABOUT,
    ] {
        assert!(
            !room.messages.contains(unknown) && !room.system.contains(unknown),
            "bug: the clean room read {unknown:?}, which may carry members no one can tell: {}",
            room.messages
        );
    }
    assert_eq!(
        squad.facts(&squad.casey).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the held write did not land from the rows the clean room may read"
    );
}

/// What Casey asks in the thread about Alex, quoting her room words.
const QUOTING_ALEX: &str = "Remember that I go out on the hills every weekend too.";

/// Alex's words in the group's room that Casey quotes.
const ALEX_ROOM_WORDS: &str = "Hill repeats every Saturday for me.";

/// Test 3, end to end: Casey quotes Alex's room words into his thread about
/// her (carnet#1249) and asks to save something about himself. His own write
/// there is composed in a clean room from his question alone, and the
/// question carries Alex's words: nothing is written, before any model
/// composes it, and pass 1 is told why.
#[tokio::test]
async fn a_question_quoting_another_member_writes_nothing() {
    let squad = squad(Scripted::default().answering(
        QUOTING_ALEX,
        vec![vec![remember(PASS_ONE_OBJECT)]],
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let thread = squad.alex_thread().await;
    // What the chat route copies from the room once it has checked the
    // coach may read the entry (`verify_room_quote`).
    let quote = RoomQuote {
        entry_id: Uuid::new_v4().to_string(),
        author_user_id: squad.alex.id.to_string(),
        author_display_name: "Alex Athlete".to_owned(),
        content: ALEX_ROOM_WORDS.to_owned(),
        created_at: Timestamp::now().to_rfc3339(),
        transport_policy: TransportPolicy::AnyTransport,
    };

    squad
        .turn_through(
            &thread,
            QUOTING_ALEX,
            (TurnOrigin::Athlete, Door::APP),
            Beside {
                quote: Some(quote),
                ..Beside::default()
            },
        )
        .await;

    assert_eq!(
        squad.model.clean_rooms_for(QUOTING_ALEX).len(),
        0,
        "bug: a clean room composed a write from a question quoting Alex"
    );
    for who in [&squad.casey, &squad.alex] {
        assert_eq!(
            squad.facts(who).await,
            Vec::<String>::new(),
            "bug: a fact was written from a question quoting Alex"
        );
    }
    let passes = squad.model.passes_for(QUOTING_ALEX);
    let answered = &passes.last().expect("pass 1 read its answers").messages;
    assert!(
        answered.contains("nothing written") && answered.contains("quotes another member"),
        "bug: pass 1 was not told the quote kept the write from being made: {answered}"
    );
}

/// A roster read, then the held write.
fn roster_then_write() -> Rounds {
    vec![
        vec![(ROSTER.to_owned(), json!({}))],
        vec![remember(PASS_ONE_OBJECT)],
    ]
}

/// Bea's name, as a card, a roster line or a restated read carries it.
const BEA: &str = "Bea Bright";

/// Test 2, a member card: Alex's turn in the squad's room, where Bea shares
/// her training with the room, carries her card, which holds his own
/// free-text write. Its clean room is built fresh: no card reaches its prompt
/// or its history, and the fact it composed lands on Alex.
#[tokio::test]
async fn a_room_turns_member_card_never_reaches_its_clean_room() {
    let squad = squad(Scripted::new(
        vec![vec![remember(PASS_ONE_OBJECT)]],
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    squad.share_with_the_room(&squad.bea).await;
    let room = squad.room_of(&squad.alex).await;

    squad.send_in_app(&squad.alex, &room, ASK).await;

    let passes = squad.model.passes_for(ASK);
    let first = passes.first().expect("pass 1 asked the model");
    assert!(
        first.system.contains(BEA),
        "premise: Alex's room turn carries Bea's card: {}",
        first.system
    );
    let rooms = squad.model.clean_rooms_for(ASK);
    assert_ne!(
        rooms.len(),
        0,
        "bug: the write Bea's card holds was not composed in a clean room"
    );
    for room in &rooms {
        assert!(
            !room.system.contains(BEA) && !room.messages.contains(BEA),
            "bug: the clean room read Bea's card: {} / {}",
            room.system,
            room.messages
        );
    }
    assert_eq!(
        squad.facts(&squad.alex).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: Alex's held write did not land with the clean room's arguments"
    );
}

/// A line of a group chat's recent room words: Bea's.
const AMBIENT_LINE: &str = "ambient-line: Bea says the hill repeats emptied her legs";

/// Test 2, an ambient line: a turn whose prompt carries a group chat's recent
/// room words, Bea's among them, holds Casey's own free-text write. Its clean
/// room is built fresh: the room words reach neither its prompt nor its
/// history.
#[tokio::test]
async fn the_room_words_a_turn_carried_never_reach_its_clean_room() {
    let squad = squad(Scripted::new(
        roster_then_write(),
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let home = squad.home().await;
    let ambient = AmbientContext {
        text: format!("Recent group chat:\n{AMBIENT_LINE}"),
        transport_policy: TransportPolicy::AnyTransport,
        members: BTreeSet::from([CarriedRead::room_words(squad.bea.id, squad.group)]),
    };

    squad
        .turn_through(
            &home,
            ASK,
            (TurnOrigin::Athlete, Door::APP),
            Beside {
                ambient: Some(ambient),
                ..Beside::default()
            },
        )
        .await;

    let passes = squad.model.passes_for(ASK);
    let first = passes.first().expect("pass 1 asked the model");
    assert!(
        first.system.contains(AMBIENT_LINE),
        "premise: pass 1's prompt carries the room words: {}",
        first.system
    );
    let rooms = squad.model.clean_rooms_for(ASK);
    assert_ne!(
        rooms.len(),
        0,
        "bug: the held write was not composed in a clean room"
    );
    for room in &rooms {
        assert!(
            !room.system.contains(AMBIENT_LINE) && !room.messages.contains(AMBIENT_LINE),
            "bug: the clean room read the turn's room words: {} / {}",
            room.system,
            room.messages
        );
    }
    assert_eq!(
        squad.facts(&squad.casey).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the held write did not land with the clean room's arguments"
    );
}

/// What Casey asked on the turn before: the squad's week.
const SQUAD_WEEK: &str = "How did the squad ride this week?";

/// What that turn's roster round said beside its call: it restates the
/// roster it read.
const ROSTER_PREAMBLE: &str = "roster-preamble: Bea's long rides lead the squad again";

/// Test 2, a tool-call preamble: Casey's turn before read the roster, and its
/// round's preamble is stored carrying that read, as every row of a round
/// carries its turn's reads. The next turn's clean room reads Casey's own
/// question from that turn, never the preamble.
#[tokio::test]
async fn a_prior_turns_tool_call_preamble_never_reaches_the_clean_room() {
    let squad = squad(
        Scripted::new(roster_then_write(), vec![vec![remember(CLEAN_OBJECT)]])
            .answering(
                SQUAD_WEEK,
                vec![vec![(ROSTER.to_owned(), json!({}))]],
                Vec::new(),
            )
            .prefacing(SQUAD_WEEK, ROSTER_PREAMBLE),
    )
    .await;
    let home = squad.home().await;
    squad.turn(&home, SQUAD_WEEK, TurnOrigin::Athlete).await;

    squad.turn(&home, ASK, TurnOrigin::Athlete).await;

    let passes = squad.model.passes_for(ASK);
    let first = passes.first().expect("pass 1 asked the model");
    assert!(
        first.messages.contains(ROSTER_PREAMBLE),
        "premise: pass 1 replays the turn before's preamble: {}",
        first.messages
    );
    let rooms = squad.model.clean_rooms_for(ASK);
    assert_ne!(
        rooms.len(),
        0,
        "bug: the held write was not composed in a clean room"
    );
    let room = &rooms[0];
    assert!(
        room.messages.contains(SQUAD_WEEK),
        "premise: the clean room reads Casey's own question from the turn before: {}",
        room.messages
    );
    assert!(
        !room.messages.contains(ROSTER_PREAMBLE) && !room.system.contains(ROSTER_PREAMBLE),
        "bug: the clean room read a preamble whose turn read the roster: {}",
        room.messages
    );
    assert_eq!(
        squad.facts(&squad.casey).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the held write did not land with the clean room's arguments"
    );
}

/// What Casey asked on a turn he stopped.
const STOPPED_ASK: &str = "stopped-ask: how did the squad's week go?";

/// The preamble of the stopped turn's round, which read Bea.
const STOPPED_CALL: &str = "stopped-call: Bea's long ride leads the squad's week";

/// That round's result.
const STOPPED_RESULT: &str = "stopped-result: Bea rode 120 km on Saturday";

/// The result of a round of the stopped turn that landed after its notice.
const STOPPED_LATE_RESULT: &str = "stopped-late-result: Bea's power held through the climb";

/// What Casey asked on a turn that was interrupted.
const INTERRUPTED_ASK: &str = "interrupted-ask: and how is Bea recovering?";

/// The preamble of the interrupted turn's round, which read Bea.
const INTERRUPTED_CALL: &str = "interrupted-call: Bea's sleep dipped after the ride";

/// That round's result.
const INTERRUPTED_RESULT: &str = "interrupted-result: Bea slept five hours on Sunday";

/// The finish reason the interrupted-turn notice is stored with
/// (`failed_turn_notice`).
const INTERRUPTED: &str = "interrupted";

/// v5 item 1: a turn Casey stopped and a turn that was interrupted each read
/// Bea in a tool round, and each was closed by a notice, never a reply (the
/// stop route's, naming its question, and the interrupted-turn notice). Their
/// tool rows carry Bea's read, as the round recorder stores every round's
/// rows, so the clean room reads none of them, before the stop or after it.
/// Pass 1 replays them, and the clean room still reads Casey's own reply that
/// carries nothing.
#[tokio::test]
async fn a_stopped_or_interrupted_turns_tool_rows_never_reach_the_clean_room() {
    let squad = squad(Scripted::new(
        roster_then_write(),
        vec![vec![remember(CLEAN_OBJECT)]],
    ))
    .await;
    let home = squad.home().await;
    let none = CarriedReads::default();
    let bea = CarriedReads::made_here([CarriedRead::coach(
        squad.bea.id,
        squad.group,
        squad.casey.id,
    )]);
    let asked_by_casey = question_blocks(&squad.casey.id.to_string(), None);
    let question = |content| Reply {
        blocks: asked_by_casey.as_deref(),
        ..Reply::of("user", content)
    };
    squad.reply(&home, Reply::in_app(OWN_ROW), &none).await;
    let stopped = squad.reply(&home, question(STOPPED_ASK), &none).await;
    squad
        .reply(&home, Reply::of("tool_call", STOPPED_CALL), &bea)
        .await;
    squad
        .reply(&home, Reply::of("tool_result", STOPPED_RESULT), &bea)
        .await;
    let closes = stop_marker(&stopped.id);
    let stop_notice = Reply {
        finish_reason: Some(STOPPED_TURN_FINISH_REASON),
        blocks: closes.as_deref(),
        ..Reply::in_app("Reply stopped.")
    };
    squad.reply(&home, stop_notice, &none).await;
    squad
        .reply(&home, Reply::of("tool_result", STOPPED_LATE_RESULT), &bea)
        .await;
    squad.reply(&home, question(INTERRUPTED_ASK), &none).await;
    squad
        .reply(&home, Reply::of("tool_call", INTERRUPTED_CALL), &bea)
        .await;
    squad
        .reply(&home, Reply::of("tool_result", INTERRUPTED_RESULT), &bea)
        .await;
    let interrupted_notice = Reply {
        finish_reason: Some(INTERRUPTED),
        ..Reply::in_app("The reply was interrupted.")
    };
    squad.reply(&home, interrupted_notice, &none).await;

    squad.turn(&home, ASK, TurnOrigin::Athlete).await;

    let restating = [
        STOPPED_CALL,
        STOPPED_RESULT,
        STOPPED_LATE_RESULT,
        INTERRUPTED_CALL,
        INTERRUPTED_RESULT,
    ];
    let passes = squad.model.passes_for(ASK);
    let first = passes.first().expect("pass 1 asked the model");
    for row in restating {
        assert!(
            first.messages.contains(row),
            "premise: pass 1 replays {row:?}: {}",
            first.messages
        );
    }
    let rooms = squad.model.clean_rooms_for(ASK);
    assert_ne!(
        rooms.len(),
        0,
        "bug: the held write was not composed in a clean room"
    );
    let room = &rooms[0];
    assert!(
        room.messages.contains(OWN_ROW),
        "premise: the clean room reads Casey's own reply that carries nothing: {}",
        room.messages
    );
    for row in restating {
        assert!(
            !room.messages.contains(row) && !room.system.contains(row),
            "bug: the clean room read {row:?}, a tool row of a turn closed with no reply that \
             read Bea: {}",
            room.messages
        );
    }
    assert_eq!(
        squad.facts(&squad.casey).await,
        vec![CLEAN_OBJECT.to_owned()],
        "bug: the held write did not land from the rows the clean room may read"
    );
}
