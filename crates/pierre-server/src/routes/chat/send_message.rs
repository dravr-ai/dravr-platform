// ABOUTME: Web chat send-message handler — auth, tenant, surface profile, turn service, egress
// ABOUTME: Owns the HTTP shape of a turn and nothing about the turn itself

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The in-app surface's ingress.
//!
//! Everything a turn *is* — the usage caps, the slash dispatch, the locale,
//! the tenant's own model key, the pipeline, the counters — lives in
//! [`pierre_chat_pipeline::turn_service`], which the messaging dispatcher
//! enters through as well. What is left here is transport: resolve who is
//! asking and under which tenant, name the surface's capabilities, and turn
//! whatever came back into an HTTP body — a JSON document, or one stream of
//! frames carrying the turn's progress, its prose, its blocks, and its
//! outcome. There is no second stream and no per-turn handshake to open one.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_stream::stream;
use axum::extract::{Path, State};
use axum::http::{header::ACCEPT, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use dravr_tronc::dates::Timestamp;
use pierre_core::models::{ConversationTurnId, RoomQuote, COMMAND_FINISH_REASON};
use pierre_services::call_room::CallRoom;
use pierre_services::locale::resolve_user_locale;
use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{field, info, instrument, trace, warn, Span};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::conversation_turn_lock::{acquire_turn_lock, evict_idle_turn_lock};
use crate::services::failed_turn_notice::{
    close_failed_turn, close_unanswered_turn, FailedTurn, TurnThread,
};
use pierre_auth::auth::{AuthMethod, AuthResult, ImpersonationGrant};
use pierre_chat_pipeline::suggestions::is_postback;
use pierre_chat_pipeline::turn_stop::TurnStop;
use pierre_chat_pipeline::{self as pipeline, ServedTurn};
use pierre_commands::dispatch::command_outliving_support_session;
use pierre_core::errors::AppError;
#[cfg(feature = "client-notifications")]
use pierre_core::models::NotificationRoom;
use pierre_core::models::TenantId;
use pierre_core::permissions::impersonation::CallerCredential;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::{Transport, CLIENT_PLATFORM_HEADER};
use pierre_database::database::ConversationRecord;
#[cfg(feature = "client-notifications")]
use pierre_notifications::triggers::{self as notification_triggers, UNSEEN_REPLY_GRACE};
use pierre_tool_runtime::context::SUPPORT_SESSION;
#[cfg(feature = "client-notifications")]
use tokio::time;

use super::common::{conversation_not_found, get_tenant_id, refuse_unshared_subject};
use super::dto::{MessageResponse, SendMessageRequest};
use super::room_quote::verify_room_quote;
use super::turn_response::{
    message_response, platform_blocks, welcome_response, AssistantResponse, TurnResponse,
    TurnTelemetryResponse,
};
use pierre_middleware::AuthenticatedUser;

/// Model label recorded for a turn a slash-command handler answered. Named
/// rather than blank so a telemetry row with no token counts is explicable.
const COMMAND_MODEL: &str = "command";
/// Provider label for the same. The finish reason is
/// [`COMMAND_FINISH_REASON`] — the stamp the persisted rows carry, so the wire
/// and the transcript name a command turn the same way.
const COMMAND_PROVIDER: &str = "platform";

/// Which first-party client sent the turn.
///
/// The [`CLIENT_PLATFORM_HEADER`] is how the two in-app clients tell
/// themselves apart on the wire; every request `@pierre/api-client` builds
/// carries it. It selects the turn's [`pipeline::SurfaceId`], and through it
/// the pipeline span's `channel` dimension, the
/// `PlatformCommandContext.channel_type` field and the persisted conversation
/// origin. An ad-hoc caller that sets nothing is read as the browser, which is
/// the shape a hand-written `curl` turn has.
#[must_use]
pub(crate) fn client_surface(headers: &HeaderMap) -> pipeline::SurfaceId {
    let platform = headers
        .get(CLIENT_PLATFORM_HEADER)
        .and_then(|v| v.to_str().ok());
    match Transport::app_session(platform) {
        Transport::MobileApp => pipeline::SurfaceId::Mobile,
        _ => pipeline::SurfaceId::Web,
    }
}

/// The transport a chat turn is served over (carnet#724).
///
/// The credential decides: an API key is a caller outside Dravr's apps, a
/// session is the athlete in one of them. The platform header only labels
/// which app — it is set by the client, so it never decides the class.
fn turn_transport(auth_method: &AuthMethod, surface: pipeline::SurfaceId) -> Transport {
    match auth_method {
        AuthMethod::ApiKey { .. } => Transport::ApiKey,
        // Refused on every REST route before a turn starts; external were
        // one ever to reach here, as the MCP client it belongs to is.
        AuthMethod::McpToken { .. } => Transport::McpHttp,
        AuthMethod::ChannelLink { .. } => Transport::Messaging,
        AuthMethod::JwtToken { .. } => match surface {
            pipeline::SurfaceId::Mobile => Transport::MobileApp,
            _ => Transport::WebApp,
        },
    }
}

/// The `channel_type` a slash-command handler and the conversation record
/// see.
///
/// Deliberately the wire word (`"web"` / `"mobile"`) rather than the
/// surface's telemetry label: this string is persisted on
/// `chat_conversations.channel_type` and read back by the client's channel
/// badge, which treats anything outside the in-app set as a messaging origin.
/// A telemetry rename must not repaint every in-app conversation with a
/// Telegram-style badge.
const fn channel_type_for(surface: pipeline::SurfaceId) -> &'static str {
    match surface {
        pipeline::SurfaceId::Mobile => "mobile",
        _ => "web",
    }
}

/// Refuse a slash command whose effect outlives the session when an admin's
/// support session types it (carnet#1634).
///
/// `/group invite`, `/join <code>` and `/group consent … yes` make the same
/// grants the invite and consent routes make, and those routes refuse an
/// impersonation token; the chat must not be the way around them. Asked before
/// anything is written, so a refused command leaves no transcript row either.
/// Every other command, and every ordinary session, passes.
async fn refuse_outliving_command(
    resources: &ServerContext,
    auth: &AuthResult,
    content: &str,
) -> Result<(), AppError> {
    let (Some(commands), Some(handlers)) = (
        resources.common.command_registry.as_ref(),
        resources.common.command_handler_registry.as_ref(),
    ) else {
        return Ok(());
    };
    match command_outliving_support_session(content, commands, handlers) {
        Some(command) => {
            auth.refuse_impersonation(
                resources.common.repos.admin_audit.as_ref(),
                &format!("run the {command} command"),
            )
            .await
        }
        None => Ok(()),
    }
}

/// Send a message and get a response with MCP tool execution.
///
/// The `#[instrument]` span is the root span for every web/mobile chat
/// turn — same shape as the messaging webhook root span — so an admin
/// can grep a single `turn_id` across web, mobile, and Telegram/Messenger
/// traffic uniformly.
#[instrument(
    skip_all,
    fields(
        channel = field::Empty,
        conversation_id = %conversation_id,
        user_id = field::Empty,
        tenant_id = field::Empty,
        turn_id = field::Empty,
        content_len = request.content.len(),
        is_command = request.content.trim_start().starts_with('/'),
    )
)]
pub(super) async fn send_message(
    State(resources): State<Arc<ServerContext>>,
    auth: AuthenticatedUser,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Json(request): Json<SendMessageRequest>,
) -> Result<Response, AppError> {
    let auth = auth.into_inner();
    refuse_outliving_command(&resources, &auth, &request.content).await?;
    let tenant_id = get_tenant_id(&auth, &resources).await?;
    let user_id_str = auth.user_id.to_string();

    // No provider gate here any more. The 403 existed because the model could
    // not tell "no recent activity" from "no connected provider" and invented
    // the difference; that is now handled where it belongs — the system prompt
    // states the absence outright (`build_provider_context`), the athlete-data
    // verifier contradicts any specific figure asserted without a source, and
    // the dispatch chokepoint refuses every REQUIRES_PROVIDER tool. A
    // providerless athlete gets an agent that says what it cannot see instead of
    // a door.
    // Populate the parent span so downstream pipeline log lines (already
    // instrumented to read `turn_id`/`channel`/`conversation_id`) carry the
    // resolved tenant + user without each callee needing to re-record them.
    let span = Span::current();
    span.record("user_id", field::display(&user_id_str));
    span.record("tenant_id", field::display(&tenant_id.to_string()));

    // Web and mobile are separate identities resolving one shared capability
    // set, so the span, the telemetry rows and the persisted conversation
    // origin all name the client that actually sent the turn.
    let surface = client_surface(&headers);
    span.record("channel", field::display(surface.as_str()));

    info!(
        channel = surface.as_str(),
        conversation_id = %conversation_id,
        content_len = request.content.len(),
        "Processed inbound chat message"
    );
    if tracing::enabled!(tracing::Level::TRACE) {
        trace!(content = %request.content, channel = surface.as_str(), "in-app user message body");
    }

    let turn_id = ConversationTurnId::new();
    span.record("turn_id", field::display(&turn_id));

    // The conversation, loaded once for everything this handler decides from
    // it: the caller's membership (a stranger gets the same 404 every chat
    // route gives), whether the turn is a direct message — which is a fact of
    // the thread, not of the surface: a conversation bound to a coaching group
    // is a group thread even in the app — and the `updated_at` a command
    // reply reports when its rows could not be written.
    let conversation = resources
        .common
        .repos
        .chat
        .get_conversation(&conversation_id, &user_id_str, tenant_id)
        .await?
        .ok_or_else(conversation_not_found)?;
    refuse_unshared_subject(&resources, &auth, &conversation).await?;

    // Whether the turn is a direct message is a fact of the thread, not of
    // the surface, and the one room classifier decides it (carnet#1422): a
    // thread bound to a coaching group is a group thread whichever surface
    // it is read on; one a group chat's messaging session writes into is a
    // room though it carries no group, what is written into it being
    // replayed to the chat; one a DM's session writes into stays a direct
    // message. A thread whose sessions cannot be read is served as a room.
    let is_direct_message = CallRoom::of_conversation(&resources.common.repos, &conversation, true)
        .await
        .is_private();

    // A quoted room message is verified before anything is written: a quote
    // the coach may not carry refuses the whole send (carnet#1249).
    let quote = match request.quote_entry_id.as_deref() {
        Some(entry_id) => Some(
            verify_room_quote(
                &resources.common.repos,
                &conversation,
                auth.user_id,
                entry_id,
                &request.content,
            )
            .await?,
        ),
        None => None,
    };

    // The athlete's stored preference is the turn service's starting point; it
    // refines it from the language of the message itself.
    let stored_locale =
        resolve_user_locale(resources.common.repos.users.as_ref(), auth.user_id).await;

    // The in-app surface: markdown prose, inline Scenes, a plan card, an
    // activity panel, and no transport ceiling. `transport: None` is what
    // selects that shape — there is no canot channel behind this request.
    let profile = pipeline::SurfaceProfile::resolve(&pipeline::SurfaceRequest {
        surface,
        locale: stored_locale,
        transport: None,
        prose_contract: None,
    });

    // SSE branch: when the client sends `Accept: text/event-stream`, return
    // a streaming response so nginx (default 60s `proxy_read_timeout`) sees
    // periodic activity and the turn's terminal frame rides a body that was
    // never idle. Whether any *delta* frame precedes it is the provider's
    // half of the question, answered at dispatch; the channel is opened on
    // the transport's own capability. The blocking JSON path below stays
    // available for clients (tests, scripts) that prefer the simpler shape.
    let wants_sse = profile.render.progressive.has_delta_channel()
        && headers
            .get(ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.contains("text/event-stream"));

    let egress = TurnEgress {
        resources: Arc::clone(&resources),
        conversation,
        is_direct_message,
        user_id: auth.user_id,
        tenant_id,
        turn_id,
        channel_type: channel_type_for(surface).to_owned(),
        transport: turn_transport(&auth.auth_method, surface),
        quote,
        support_session: auth.auth_method.impersonation().cloned(),
        caller: auth.caller_credential(),
    };

    if wants_sse {
        return Ok(send_message_sse(SseInputs {
            egress,
            profile,
            request,
        }));
    }

    let start_time = Instant::now();
    let ctx = resources.chat_pipeline_context();
    let stop = TurnStop::armed();
    let hooks = pipeline::PipelineHooks {
        // The athlete can stop this turn: `POST …/stop` (see `stop_turn`).
        stop: Some(Arc::clone(&stop)),
        ..pipeline::PipelineHooks::none()
    };
    // The thread may be the athlete's personal one, which their messaging DM
    // writes into too: one turn on it at a time (carnet#840).
    let lock = acquire_turn_lock(&egress.conversation.id);
    let held = lock.lock().await;
    let served = SUPPORT_SESSION
        .scope(
            egress.support_session.clone(),
            pipeline::execute(&ctx, egress.turn_request(&request, hooks), &profile),
        )
        .await;
    // Closed under the thread's lock, so a messaging turn on the same thread
    // cannot slip its question in between and take the notice instead.
    if let Err(error) = &served {
        close_failed_turn(
            &egress.thread(),
            &stop,
            FailedTurn::of(error),
            &profile.locale,
        )
        .await;
    }
    drop(held);
    evict_idle_turn_lock(&egress.conversation.id, &lock);
    let response = egress.into_response_body(served?, &request, start_time);

    Ok((StatusCode::OK, Json(response)).into_response())
}

/// Everything the egress needs to turn a served turn into an HTTP body.
///
/// One bundle for both branches, so the JSON body a blocking caller reads and
/// the `done` frame a streaming caller reads are produced by the same code and
/// cannot describe the same turn differently.
struct TurnEgress {
    resources: Arc<ServerContext>,
    /// The conversation as it stood when the request arrived.
    conversation: ConversationRecord,
    /// Whether only the athlete reads what is written into the conversation
    /// ([`CallRoom::of_conversation`]).
    is_direct_message: bool,
    user_id: Uuid,
    tenant_id: TenantId,
    turn_id: ConversationTurnId,
    channel_type: String,
    /// The transport the turn is served over, from the request's credential.
    transport: Transport,
    /// The room words the message quotes, verified before the turn began.
    quote: Option<RoomQuote>,
    /// The admin's support session the message was typed in, scoped around
    /// the turn as [`SUPPORT_SESSION`]: what the turn would leave behind for
    /// the athlete, such as a connection link, it refuses (carnet#1634).
    support_session: Option<ImpersonationGrant>,
    /// The credential the message came through, which the turn's row names
    /// when it is an outside caller's (the athlete's API key, carnet#1543).
    caller: CallerCredential,
}

impl TurnEgress {
    /// The thread this turn runs on, as a failed or interrupted turn's
    /// closing notice is written into it.
    fn thread(&self) -> TurnThread<'_> {
        TurnThread {
            resources: &self.resources,
            conversation_id: self.conversation.id.as_str(),
            user_id: self.user_id.to_string(),
            tenant_id: self.tenant_id,
        }
    }

    /// Shape this request as the turn service's input.
    fn turn_request<'a>(
        &'a self,
        request: &SendMessageRequest,
        hooks: pipeline::PipelineHooks<'a>,
    ) -> pipeline::TurnRequest<'a> {
        pipeline::TurnRequest {
            // The athlete typed this into the app.
            origin: pipeline::TurnOrigin::Athlete,
            conversation_id: self.conversation.id.clone(),
            user_id: self.user_id,
            // Web and mobile conversations are per-user by construction: the
            // athlete's own tenant owns the conversation and their tool
            // credentials alike, so there is no bot tenant to diverge from.
            conversation_tenant_id: self.tenant_id,
            tool_tenant_id: self.tenant_id,
            content: request.content.clone(),
            input_source: request.origin.into(),
            turn_id: self.turn_id,
            // In-app conversations are single-user; no room transcript exists.
            ambient_context: None,
            quote: self.quote.clone(),
            channel_type: &self.channel_type,
            transport: self.transport,
            // The athlete's own session, or their own API key: not narrowed.
            grant: OAuthScope::self_grant(),
            // A thread bound to a coaching group is a group thread, whichever
            // surface it is read on: `/agent add` binds the group's agent there
            // and `/group …` acts on that group. Unbound, the athlete is alone
            // with the agent unless a group chat writes into the thread
            // (`CallRoom::of_conversation`).
            is_direct_message: self.is_direct_message,
            // A solo thread is exactly that. The group commands resolve no
            // group here and are refused, instead of being aimed at whichever
            // group the athlete touched last — the messaging DM's answer, where
            // one thread stands for the whole relationship.
            ambient_group_fallback: false,
            // The in-app transcript keeps every command turn, as Telegram does.
            command_persistence: pipeline::CommandPersistence::Always,
            // No channel link on this surface, so nothing for `/logout` to
            // unlink.
            sender_id: None,
            // Only a turn an outside caller drives writes it (an API key's).
            caller: Some(self.caller.clone()),
            hooks,
        }
    }

    /// Serialize whatever the turn service produced.
    fn into_response_body(
        self,
        served: ServedTurn,
        request: &SendMessageRequest,
        start_time: Instant,
    ) -> TurnResponse {
        // Safe cast: execution time will never exceed u64::MAX milliseconds
        // (~584 million years).
        #[allow(clippy::cast_possible_truncation)]
        let execution_time_ms = start_time.elapsed().as_millis() as u64;
        match served {
            ServedTurn::Pipeline(envelope) => {
                #[cfg(feature = "client-notifications")]
                if envelope.posted {
                    notify_unseen_reply(UnseenReply {
                        resources: Arc::clone(&self.resources),
                        transport: self.transport,
                        answered_by: envelope.answered_by.clone(),
                        user_id: self.user_id,
                        tenant_id: self.tenant_id,
                        conversation_id: self.conversation.id.clone(),
                        room: NotificationRoom::of_conversation(&self.conversation),
                        message_id: envelope.assistant.message.id.clone(),
                    });
                }
                let mut response = TurnResponse::from_envelope(
                    *envelope,
                    execution_time_ms,
                    &self.resources.mcp.messaging_strings_registry,
                );
                // The one quote a send shows is the one this request verified
                // under the thread's coaching gates, which its row now holds.
                response.user_message.quote = self.quote.map(Into::into);
                response
            }
            ServedTurn::Command { command, quota } => {
                self.command_response(*command, &quota, request)
            }
        }
    }

    /// Serialize a slash-command answer as a turn.
    ///
    /// A command turn is history like any other: the turn service wrote the
    /// `/…` line and the answer to the transcript, both stamped `command`, and
    /// the answer's controls with them — so a reload shows the same reply and
    /// the same buttons, and the next coaching turn's prompt sees none of it.
    /// The ids and `conversation_updated_at` here are those persisted rows'.
    ///
    /// When the rows could not be written the reply is still delivered — the
    /// athlete asked a question and has its answer — under fresh ids the
    /// transcript will not know, with the conversation's pre-turn `updated_at`;
    /// the write failure is logged where it happened.
    fn command_response(
        &self,
        command: pipeline::CommandTurn,
        quota: &pipeline::QuotaState,
        request: &SendMessageRequest,
    ) -> TurnResponse {
        let pipeline::CommandTurn {
            text,
            card_title,
            actions,
            rotated_to,
            opened_topic,
            persisted,
            welcome,
            ..
        } = command;

        let (user_message, assistant_message, conversation_updated_at) =
            if let Some(rows) = persisted {
                (
                    message_response(rows.user_message),
                    message_response(rows.assistant_message),
                    rows.conversation.updated_at,
                )
            } else {
                let now = Timestamp::now().to_rfc3339();
                // A suggestion's postback that no longer resolves means nothing
                // to the athlete: the line is echoed empty, and the client keeps
                // the label it showed for the tap (carnet#828).
                let echoed = if is_postback(&request.content) {
                    String::new()
                } else {
                    request.content.clone()
                };
                (
                    unpersisted_message("user", echoed, now.clone()),
                    unpersisted_message("assistant", text.clone(), now),
                    self.conversation.updated_at.clone(),
                )
            };

        // A card's title labels its controls, so it rides the actions block
        // rather than being pre-folded onto the front of the body.
        let blocks = platform_blocks(text, card_title, actions, quota);
        TurnResponse {
            turn_id: self.turn_id.to_string(),
            user_message,
            assistant: AssistantResponse {
                message: assistant_message,
                blocks,
                finish_reason: Some(COMMAND_FINISH_REASON.to_owned()),
            },
            conversation_updated_at,
            // A rotated turn's welcome opens the fresh thread, which the client
            // reads whole; carried here it would be drawn under the thread the
            // athlete left.
            welcome_message: welcome
                .filter(|_| rotated_to.is_none())
                .map(|posted| welcome_response(posted.message)),
            rotated_to_conversation_id: rotated_to.map(pipeline::RotatedTo::into_conversation_id),
            opened_topic_divider_id: opened_topic,
            telemetry: TurnTelemetryResponse {
                model: COMMAND_MODEL.to_owned(),
                provider_name: COMMAND_PROVIDER.to_owned(),
                tool_calls_count: 0,
                tools_called: Vec::new(),
                tool_steps: Vec::new(),
                execution_time_ms: 0,
                provider_warnings: Vec::new(),
            },
        }
    }
}

/// A command-turn message the transcript does not hold, rendered for the
/// reply that is still owed to the athlete.
fn unpersisted_message(role: &str, content: String, created_at: String) -> MessageResponse {
    MessageResponse {
        id: Uuid::new_v4().to_string(),
        role: role.to_owned(),
        content,
        token_count: None,
        scene_blocks: None,
        finish_reason: Some(COMMAND_FINISH_REASON.to_owned()),
        actions: None,
        envelope_notice: None,
        channel_type: None,
        quote: None,
        check_in: None,
        created_at,
        turn_attempted_write: None,
    }
}

/// Inputs threaded into [`send_message_sse`].
struct SseInputs {
    egress: TurnEgress,
    profile: pipeline::SurfaceProfile,
    request: SendMessageRequest,
}

/// Streaming branch of [`send_message`].
///
/// Spawns the turn on a background task with a [`pipeline::TurnEventSink`]
/// installed on [`pipeline::PipelineHooks`], then returns an SSE response
/// whose body is that channel, frame for frame. One ordered channel carries
/// the whole turn — the progress the pipeline reports, the text the model
/// produces, the blocks the reply resolved to, and the terminal event — so
/// there is nothing to interleave and nothing to correlate:
///
/// - `event: progress` — a stage entered/left, or a tool call's latest state
/// - `event: delta` — the next slice of assistant prose
/// - `event: retract` — the prose streamed so far is not the reply; the
///   in-flight bubble empties and the next delta starts it again
/// - `event: block` — one renderable piece of the finished reply
/// - `event: done` — the whole [`TurnResponse`], identical to the body the
///   blocking branch returns
/// - `event: failed` — the sanitized reason the turn did not finish
///
/// A turn the athlete stops (`POST …/stop`) ends on `done` too: the turn
/// service hands back an envelope whose assistant message is the stopped
/// notice, and it is serialized like any other.
///
/// The frame names live on [`pipeline::TurnEvent::frame`], not here, so the
/// producer's vocabulary and the wire cannot drift.
///
/// A 15-second SSE keep-alive prevents nginx (default 60s
/// `proxy_read_timeout`) from dropping the connection during long LLM-side
/// stalls between events.
///
/// The turn is spawned under the server's in-flight tracker, not bare: while
/// the athlete holds the stream the request itself keeps the instance busy,
/// but once they hang up (app backgrounded, tab closed) the turn runs on an
/// instance Cloud Run reads as idle, and a deploy in that window used to cut
/// it silently — the athlete's question persisted, the answer never
/// (carnet#463). Tracked, the shutdown drain waits for it; and if the drain
/// still has to give up, [`close_interrupted_turn`] leaves the localized
/// interrupted notice in the conversation so the next reload shows why
/// there is no answer rather than a question hanging in the air.
fn send_message_sse(inputs: SseInputs) -> Response {
    let SseInputs {
        egress,
        profile,
        request,
    } = inputs;
    let start_time = Instant::now();

    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<pipeline::TurnEvent>();

    let terminal_tx = events_tx.clone();
    let turns = Arc::clone(&egress.resources.common.turns);
    let drain = turns.drain_token();
    turns.spawn(async move {
        let stop = TurnStop::armed();
        let hooks = pipeline::PipelineHooks {
            stream_sink: Some(events_tx),
            // The athlete can stop this turn: `POST …/stop` (see `stop_turn`).
            stop: Some(Arc::clone(&stop)),
            ..pipeline::PipelineHooks::none()
        };
        let ctx = egress.resources.chat_pipeline_context();
        // One turn at a time on the thread, which the athlete's messaging DM
        // may share (carnet#840). Taken inside the turn's own future, so a
        // drain that fires while it waits drops the wait with the turn.
        let conversation_id = egress.conversation.id.clone();
        let lock = acquire_turn_lock(&conversation_id);
        // Pinned to the heap: `select!` holds every branch inline, and the
        // chat state machine is far too large for the task's stack.
        let run = Box::pin(async {
            let held = lock.lock().await;
            let served = SUPPORT_SESSION
                .scope(
                    egress.support_session.clone(),
                    pipeline::execute(&ctx, egress.turn_request(&request, hooks), &profile),
                )
                .await;
            // Closed under the thread's lock, and before the `failed` frame
            // goes out, so a client that re-reads the thread on it already
            // finds the notice and a messaging turn cannot take it instead.
            if let Err(error) = &served {
                close_failed_turn(
                    &egress.thread(),
                    &stop,
                    FailedTurn::of(error),
                    &profile.locale,
                )
                .await;
            }
            drop(held);
            served
        });
        let outcome = tokio::select! {
            // Biased: a turn that finished in the same poll as the drain is
            // the truthful answer, not an interruption.
            biased;
            served = run => served.map(|served| egress.into_response_body(served, &request, start_time)),
            () = drain.cancelled() => {
                close_interrupted_turn(&egress, &profile.locale, start_time).await;
                Err(AppError::internal("turn interrupted by shutdown"))
            }
        };
        evict_idle_turn_lock(&conversation_id, &lock);
        for event in terminal_events(outcome) {
            // A send error means the client hung up; the turn is already
            // persisted, so there is nothing left to do about it.
            if terminal_tx.send(event).is_err() {
                trace!("chat stream receiver dropped; terminal event not delivered");
            }
        }
    });

    let body = stream! {
        while let Some(event) = events_rx.recv().await {
            let terminal = event.is_terminal();
            let (name, data) = event.frame();
            yield Ok::<_, Infallible>(Event::default().event(name).data(data));
            if terminal {
                break;
            }
        }
    };

    Sse::new(body)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keepalive"),
        )
        .into_response()
}

/// Leave the interrupted notice in the conversation when the drain gives up
/// on a running in-app turn.
///
/// The turn future has just been dropped. Its user message was persisted at
/// stage 2, so the conversation shows a question; whether it also shows an
/// answer depends on how far the turn got. When the latest message is still
/// the athlete's, the localized `messaging.turn_interrupted` notice is
/// written as the assistant's reply — the same text the messaging drain
/// closes a placeholder with — so the next reload explains the silence.
/// When an assistant reply already landed (the drain fired inside the
/// post-persist stages), nothing is written: the answer is there.
///
/// The log line shares its message with the messaging path's, so the
/// turn-loss metric counts both; `channel` tells them apart.
async fn close_interrupted_turn(egress: &TurnEgress, locale: &str, start_time: Instant) {
    warn!(
        cause = "shutdown_drain",
        elapsed_ms = start_time.elapsed().as_millis() as u64,
        channel = %egress.channel_type,
        conversation_id = egress.conversation.id.as_str(),
        turn_id = %egress.turn_id,
        "messaging turn interrupted before it produced a reply"
    );
    close_unanswered_turn(&egress.thread(), locale).await;
}

/// The tail of a streamed turn: each reply block in order, then one terminal
/// event.
///
/// A block also rides inside the `done` envelope — the same relationship a
/// prose delta has with the assistant message it accumulates into. The frames
/// are what a client draws as the turn lands; the envelope is the durable
/// record it stores.
fn terminal_events(outcome: Result<TurnResponse, AppError>) -> Vec<pipeline::TurnEvent> {
    let response = match outcome {
        Ok(response) => response,
        Err(err) => {
            // Log full detail server-side; the frame carries what a JSON
            // refusal body would — the sanitized message, the code and the
            // structured details — never raw internals.
            warn!(error = %err, "SSE chat turn failed");
            return vec![pipeline::TurnEvent::Failed(err.into())];
        }
    };
    let Ok(Value::Object(envelope)) = serde_json::to_value(&response) else {
        warn!("SSE chat turn produced an unserializable envelope");
        return vec![pipeline::TurnEvent::Failed(
            AppError::internal("The turn could not be serialized.").into(),
        )];
    };
    let blocks = envelope
        .get("assistant")
        .and_then(|assistant| assistant.get("blocks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut events: Vec<pipeline::TurnEvent> =
        blocks.into_iter().map(pipeline::TurnEvent::Block).collect();
    events.push(pipeline::TurnEvent::Done(Value::Object(envelope)));
    events
}

/// An agent's reply the athlete may not have seen, and what notifying them
/// of it needs.
#[cfg(feature = "client-notifications")]
struct UnseenReply {
    /// Shared with the spawned grace check, which outlives the request.
    resources: Arc<ServerContext>,
    transport: Transport,
    /// The agent the reply spoke as; `None` when no agent answered — a
    /// thread with none bound, or a reply the platform wrote itself.
    answered_by: Option<String>,
    user_id: Uuid,
    tenant_id: TenantId,
    conversation_id: String,
    /// The room the thread belongs to, whose door decides where the athlete
    /// is told (carnet#1860).
    room: NotificationRoom,
    /// The stored assistant row.
    message_id: String,
}

/// Raise the agent-message notification for a reply the athlete did not see.
///
/// A reply lands on the athlete's screen when they are looking at the
/// thread, and both apps then advance the read marker past it: notifying
/// them of it is one more inbox row and push for every question they ask.
/// So this waits [`UNSEEN_REPLY_GRACE`] and notifies only while the reply is
/// still unread — the athlete left the thread, hid the tab or locked the
/// phone before it arrived.
///
/// A caller outside Dravr's apps — an API key — read the reply in its own
/// response and never moves the marker, so it is never notified. The wait is
/// tracked by the shutdown drain; when the drain gives up, the check runs at
/// once instead of being dropped.
#[cfg(feature = "client-notifications")]
fn notify_unseen_reply(mut reply: UnseenReply) {
    if !reply.transport.is_app_session() {
        return;
    }
    let (Some(agent_name), Some(service)) = (
        reply.answered_by.take(),
        reply.resources.common.notification_service.clone(),
    ) else {
        return;
    };
    let turns = Arc::clone(&reply.resources.common.turns);
    let drain = turns.drain_token();
    turns.spawn(async move {
        tokio::select! {
            () = time::sleep(UNSEEN_REPLY_GRACE) => {}
            () = drain.cancelled() => {}
        }
        let seen = reply
            .resources
            .common
            .repos
            .chat
            .has_read_message(
                &reply.conversation_id,
                &reply.user_id.to_string(),
                reply.tenant_id,
                &reply.message_id,
            )
            .await;
        match seen {
            Ok(true) => return,
            Ok(false) => {}
            // Unknown is treated as unseen: a missed reply costs the athlete
            // more than one extra notification.
            Err(e) => warn!(
                conversation_id = %reply.conversation_id,
                error = %e,
                "could not read the read marker; notifying of the reply"
            ),
        }
        notification_triggers::trigger_agent_message_in_room(
            &service,
            reply.user_id,
            pierre_notifications::TenantId(reply.tenant_id.as_uuid()),
            &reply.conversation_id,
            &agent_name,
            reply.room,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt() -> AuthMethod {
        AuthMethod::JwtToken {
            tier: "starter".to_owned(),
            impersonation: None,
        }
    }

    #[test]
    fn the_credential_decides_the_class_and_the_header_only_labels_it() {
        let api_key = AuthMethod::ApiKey {
            key_id: "key".to_owned(),
            tier: "starter".to_owned(),
        };
        assert_eq!(
            turn_transport(&api_key, pipeline::SurfaceId::Mobile),
            Transport::ApiKey,
            "a client header never turns a key into an app"
        );
        assert_eq!(
            turn_transport(&jwt(), pipeline::SurfaceId::Mobile),
            Transport::MobileApp
        );
        assert_eq!(
            turn_transport(&jwt(), pipeline::SurfaceId::Web),
            Transport::WebApp
        );
        let link = AuthMethod::ChannelLink {
            channel: "telegram".to_owned(),
            channel_user_id: "42".to_owned(),
            tier: "starter".to_owned(),
        };
        assert_eq!(
            turn_transport(&link, pipeline::SurfaceId::Web),
            Transport::Messaging
        );
        assert!(!turn_transport(&jwt(), pipeline::SurfaceId::Web)
            .narrowed_by(turn_transport(&api_key, pipeline::SurfaceId::Web))
            .is_first_party());
        let mcp_token = AuthMethod::McpToken {
            token_id: "tok".to_owned(),
            tier: "starter".to_owned(),
        };
        assert!(
            !turn_transport(&mcp_token, pipeline::SurfaceId::Mobile).is_first_party(),
            "a personal MCP token is an MCP client's credential, never an app"
        );
    }
}
