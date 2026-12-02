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
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_stream::stream;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pierre_core::models::ConversationTurnId;
use pierre_services::call_room::CallRoom;
use pierre_services::locale::resolve_user_locale;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::{field, info, instrument, trace, warn, Span};

use crate::services::conversation_turn_lock::{acquire_turn_lock, evict_idle_turn_lock};
use crate::services::failed_turn_notice::{close_failed_turn, close_unanswered_turn, FailedTurn};
use crate::services::turn_lease::LeasedTurn;
use crate::services::turn_runner::CloudTasksRunner;
use pierre_auth::auth::{AuthMethod, AuthResult};
use pierre_chat_pipeline::turn_stop::TurnStop;
use pierre_chat_pipeline::{self as pipeline, ServedTurn};
use pierre_commands::dispatch::command_outliving_support_session;
use pierre_contremaitre::messaging_strings::KEY_TURN_QUEUED;
use pierre_core::errors::AppError;
use pierre_core::transport::{Transport, CLIENT_PLATFORM_HEADER};
use pierre_tool_runtime::context::SUPPORT_SESSION;

use super::common::{conversation_not_found, get_tenant_id, refuse_unshared_subject};
use super::dto::SendMessageRequest;
use super::recorded_turn::{claim, record_live, recording_runner, HeldRow, Recording};
use super::room_quote::verify_room_quote;
use super::turn_egress::{OwedWork, TurnEgress};
use super::turn_response::TurnResponse;
use crate::mcp::resources::ServerContext;
use pierre_middleware::AuthenticatedUser;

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
    let resources = Arc::clone(&egress.resources);
    let (response, owed) = egress.into_response_body(served?, &request, start_time);
    json_body(&resources, &response, owed)
}

/// The blocking branch's body: the JSON document, then the work the reply
/// still owes (`OwedWork`), while the request is still live (carnet#1352).
///
/// The document's bytes are sent first, but the body ends only once that
/// work is done: a client that parses the whole body (`response.json()`)
/// still waits for it — one Cloud Tasks create — and only one that reads the
/// bytes as they arrive has the reply sooner. The work runs on the in-flight
/// tracker, so a client that closes the connection once it has the document
/// cannot cut it short.
fn json_body(
    resources: &ServerContext,
    response: &TurnResponse,
    owed: Option<OwedWork>,
) -> Result<Response, AppError> {
    let Some(owed) = owed else {
        return Ok((StatusCode::OK, Json(response)).into_response());
    };
    let document = serde_json::to_vec(response)
        .map_err(|e| AppError::internal(format!("turn response did not serialize: {e}")))?;
    let (done_tx, done_rx) = oneshot::channel();
    resources.common.turns.spawn(async move {
        owed.await;
        if done_tx.send(()).is_err() {
            trace!("turn response body dropped before its owed work finished");
        }
    });
    let body = stream! {
        yield Ok::<_, Infallible>(Bytes::from(document));
        if done_rx.await.is_err() {
            trace!("turn's owed work was dropped before it finished");
        }
    };
    Ok((
        StatusCode::OK,
        [(CONTENT_TYPE, "application/json")],
        Body::from_stream(body),
    )
        .into_response())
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
/// - `event: queued` — the turn is on file, behind an older turn of its
///   thread, and will be answered in the thread rather than on this stream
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
/// The turn runs on the server's in-flight tracker, so the shutdown drain
/// sees it. While the athlete holds the stream the request keeps the
/// instance busy; when they hang up (app backgrounded, tab closed) the body
/// is dropped, and what becomes of the turn depends on whether it was
/// recorded (`super::recorded_turn`, carnet#1352):
///
/// - On the Cloud Tasks runner the athlete's own question is recorded and
///   claimed before it starts, since an instance with no request in flight
///   gets no CPU (`cpu_idle`). A hang-up before its reply is committed hands
///   it to a delivery that runs it again inside a request — unless the run
///   already sent a write to the dispatch gate, which a re-run would make a
///   second time: that turn is closed with the interrupted notice instead. A
///   hang-up after the commit lets the reply land.
/// - Every other turn — in-process, a slash command, a tapped suggestion, an
///   outside caller, a support session — is carried to its end by the
///   tracker, as it always has been.
///
/// The body is read to the channel's close, not to the terminal frame: the
/// turn's task sends that frame, then does the work the reply still owes —
/// the unseen-reply check — while the request is still live, and only then
/// lets the body end.
///
/// A drain that gives up on a running turn hands a recorded one back while
/// it has attempts left and wrote nothing; otherwise [`close_interrupted_turn`]
/// leaves the localized interrupted notice in the conversation, so the next
/// reload shows why there is no answer rather than a question hanging in the
/// air (carnet#463).
fn send_message_sse(inputs: SseInputs) -> Response {
    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<pipeline::TurnEvent>();
    // Cancelled when the body below is dropped before its terminal frame:
    // the athlete hung up.
    let detached = CancellationToken::new();
    let hang_up = detached.clone().drop_guard();
    let turns = Arc::clone(&inputs.egress.resources.common.turns);
    turns.spawn(Box::pin(stream_turn(inputs, events_tx, detached)));

    let body = stream! {
        let mut hang_up = Some(hang_up);
        while let Some(event) = events_rx.recv().await {
            let terminal = event.is_terminal();
            let (name, data) = event.frame();
            yield Ok::<_, Infallible>(Event::default().event(name).data(data));
            if terminal {
                // The athlete holds the turn's outcome: nobody hung up on it.
                if let Some(guard) = hang_up.take() {
                    drop(guard.disarm());
                }
            }
        }
        // The channel closed: the turn's task is done with this request.
        if let Some(guard) = hang_up.take() {
            drop(guard.disarm());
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

/// How a streamed turn's run ended.
enum Ended<S = Result<ServedTurn, AppError>> {
    /// The turn service returned.
    Served(S),
    /// The shutdown drain gave up on it.
    Drained,
    /// The athlete hung up on a recorded turn before its reply was
    /// committed: a turn on the Cloud Tasks runner is never left running
    /// without a request.
    HungUp,
}

/// A streamed turn's row, and the runner a hand-off enqueues it on.
type HeldTurn = (HeldRow, Arc<CloudTasksRunner>);

/// The streamed turn: recorded where it is recorded, run, its row settled,
/// its terminal frames sent, and the work its reply still owes done.
async fn stream_turn(
    inputs: SseInputs,
    events_tx: mpsc::UnboundedSender<pipeline::TurnEvent>,
    detached: CancellationToken,
) {
    let start_time = Instant::now();
    let terminal_tx = events_tx.clone();
    let drain = inputs.egress.resources.common.turns.drain_token();
    let Ok(held) = start_recording(&inputs, &drain, &detached).await else {
        send_event(&terminal_tx, queued_event(&inputs));
        return;
    };
    let SseInputs {
        egress,
        profile,
        request,
    } = inputs;

    let stop = TurnStop::armed();
    let leased = held
        .as_ref()
        .map(|(row, _)| row.leased(&egress.resources, None));
    let heartbeat = held
        .as_ref()
        .map(|(row, _)| row.heartbeat(&egress.resources));
    let superseded = || leased.as_ref().is_some_and(LeasedTurn::superseded);
    let hooks = pipeline::PipelineHooks {
        stream_sink: Some(events_tx),
        // The athlete can stop this turn: `POST …/stop` (see `stop_turn`).
        stop: Some(Arc::clone(&stop)),
        recorded: leased.as_ref().map(LeasedTurn::hook),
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
    let mut run = Box::pin(async {
        let held_lock = lock.lock().await;
        let served = SUPPORT_SESSION
            .scope(
                egress.support_session.clone(),
                pipeline::execute(&ctx, egress.turn_request(&request, hooks), &profile),
            )
            .await;
        // Closed under the thread's lock, and before the `failed` frame
        // goes out, so a client that re-reads the thread on it already
        // finds the notice and a messaging turn cannot take it instead. A
        // run another took the row from closes nothing: that run answers.
        if let Err(error) = &served {
            if !superseded() {
                close_failed_turn(
                    &egress.thread(),
                    &stop,
                    FailedTurn::of(error),
                    &profile.locale,
                )
                .await;
            }
        }
        drop(held_lock);
        served
    });
    // Only a recorded turn ends on a hang-up: it can be handed to a
    // delivery. Every other turn is carried to its end by the tracker.
    let ended = run_until_cut(run.as_mut(), [&drain, &detached], held.is_some(), || {
        stop.committed()
    })
    .await;
    drop(run);
    drop(heartbeat);
    evict_idle_turn_lock(&conversation_id, &lock);
    // Read once the run is gone, so no call can reach the gate after it.
    let wrote = TurnStop::dispatched_a_write(&ctx, egress.tenant_id, egress.turn_id);
    let streamed = StreamedTurn {
        egress,
        profile,
        request,
        start_time,
    };
    let (outcome, owed) = streamed
        .settle(ended, held.as_ref(), superseded(), wrote)
        .await;
    send_terminal(&terminal_tx, outcome);
    // After the terminal frame, while the body still holds the request open.
    if let Some(owed) = owed {
        owed.await;
    }
}

/// Run `run` until it ends, or until the drain or — when `watch_hang_up`, on
/// a recorded turn — the athlete hanging up cuts it short, whichever comes
/// first. `cut` is `[drain, hang-up]`.
///
/// A hang-up once `committed()` says the reply is being stored is let pass:
/// the run goes on to store it, and nothing hands the turn off.
async fn run_until_cut<F: Future>(
    mut run: Pin<&mut F>,
    cut: [&CancellationToken; 2],
    mut watch_hang_up: bool,
    committed: impl Fn() -> bool,
) -> Ended<F::Output> {
    let [drain, hung_up] = cut;
    loop {
        tokio::select! {
            // Biased: a turn that finished in the same poll as the drain or
            // the hang-up is the truthful answer, not an interruption.
            biased;
            served = &mut run => return Ended::Served(served),
            () = drain.cancelled() => return Ended::Drained,
            () = hung_up.cancelled(), if watch_hang_up => {
                // Past the commit the reply is being stored: let it land.
                if committed() {
                    watch_hang_up = false;
                } else {
                    return Ended::HungUp;
                }
            }
        }
    }
}

/// A live turn left on file for its watch delivery, which answers it in the
/// thread: an older turn of the thread held it past the claim wait, or the
/// drain or a hang-up came first.
struct Queued;

/// Record and claim the live turn where turns are recorded.
///
/// `Ok(None)` serves it unrecorded.
async fn start_recording(
    inputs: &SseInputs,
    drain: &CancellationToken,
    detached: &CancellationToken,
) -> Result<Option<HeldTurn>, Queued> {
    let Some(runner) = recording_runner(&inputs.egress, &inputs.request).map(Arc::clone) else {
        return Ok(None);
    };
    let Some(row_id) = record_live(
        &inputs.egress,
        &inputs.request,
        &inputs.profile.locale,
        &runner,
    )
    .await
    else {
        return Ok(None);
    };
    match claim(&inputs.egress, row_id, &runner, [drain, detached]).await {
        Recording::Held(row) => Ok(Some((row, runner))),
        Recording::Unrecorded => Ok(None),
        Recording::Queued => Err(Queued),
    }
}

/// The frame a queued turn ends its stream on: the athlete's question is
/// saved and will be answered in the thread, so it is not a failure to send
/// again.
///
/// The sentence is [`KEY_TURN_QUEUED`], authored in dravr-contremaitre. A
/// catalogue that renders it blank ends the stream on the sanitized `failed`
/// frame instead, so the client never shows an empty notice.
fn queued_event(inputs: &SseInputs) -> pipeline::TurnEvent {
    let message = inputs
        .egress
        .resources
        .mcp
        .messaging_strings_registry
        .get(KEY_TURN_QUEUED, &inputs.profile.locale);
    if message.trim().is_empty() {
        warn!(
            key = KEY_TURN_QUEUED,
            "queued turn's sentence is blank in the catalogue; ending on a failed frame"
        );
        return pipeline::TurnEvent::Failed(
            AppError::internal("turn queued behind an older turn of its thread").into(),
        );
    }
    info!(turn_id = %inputs.egress.turn_id, "streamed turn queued for its watch delivery");
    pipeline::TurnEvent::Queued(pipeline::TurnQueued {
        key: KEY_TURN_QUEUED,
        message,
    })
}

/// What a streamed turn settles its row and its answer from.
struct StreamedTurn {
    egress: TurnEgress,
    profile: pipeline::SurfaceProfile,
    request: SendMessageRequest,
    start_time: Instant,
}

impl StreamedTurn {
    /// Settle the row however the run ended, and say what the stream ends on
    /// and what the reply still owes once it has.
    ///
    /// A served turn finishes its row, unless the run lost the row to another,
    /// which answers instead. A recorded turn the drain or a hang-up cut is
    /// handed to a delivery while it has attempts left and `wrote` nothing;
    /// any other is closed with the interrupted notice.
    async fn settle(
        self,
        ended: Ended,
        held: Option<&HeldTurn>,
        superseded: bool,
        wrote: bool,
    ) -> (Result<TurnResponse, AppError>, Option<OwedWork>) {
        let resources = Arc::clone(&self.egress.resources);
        match ended {
            Ended::Served(Ok(served)) => {
                if let Some((row, _)) = held {
                    row.finish(&resources).await;
                }
                let (response, owed) =
                    self.egress
                        .into_response_body(served, &self.request, self.start_time);
                (Ok(response), owed)
            }
            Ended::Served(Err(error)) => {
                if let Some((row, _)) = held.filter(|_| !superseded) {
                    row.finish(&resources).await;
                }
                (Err(error), None)
            }
            Ended::Drained => {
                self.cut(held, "shutdown_drain", wrote).await;
                (
                    Err(AppError::internal("turn interrupted by shutdown")),
                    None,
                )
            }
            Ended::HungUp => {
                self.cut(held, "client_hung_up", wrote).await;
                let error = AppError::internal("client hung up before the turn was answered");
                (Err(error), None)
            }
        }
    }

    /// A run cut short: hand a recorded turn with attempts left to a
    /// delivery, and close any other with the interrupted notice.
    ///
    /// A run that `wrote` — sent a call that may change the athlete's data to
    /// the dispatch gate — is never handed off: the delivery would run the
    /// turn again from its question and make that call a second time.
    async fn cut(&self, held: Option<&HeldTurn>, cause: &'static str, wrote: bool) {
        let resources = &self.egress.resources;
        match held {
            Some((row, runner)) if row.has_attempts_left() && !wrote => {
                row.hand_off(resources, runner).await;
            }
            Some((row, _)) => {
                if wrote {
                    info!(turn_id = %self.egress.turn_id, cause, "cut in-app turn already sent a write; closing it rather than running it again");
                }
                close_interrupted_turn(&self.egress, &self.profile.locale, self.start_time, cause)
                    .await;
                row.finish(resources).await;
            }
            None => {
                close_interrupted_turn(&self.egress, &self.profile.locale, self.start_time, cause)
                    .await;
            }
        }
    }
}

/// Send a turn's terminal frames. A send error means the client hung up; the
/// turn is already settled, so there is nothing left to do about it.
fn send_terminal(
    terminal_tx: &mpsc::UnboundedSender<pipeline::TurnEvent>,
    outcome: Result<TurnResponse, AppError>,
) {
    for event in terminal_events(outcome) {
        send_event(terminal_tx, event);
    }
}

/// Send one frame down the turn's stream.
fn send_event(
    terminal_tx: &mpsc::UnboundedSender<pipeline::TurnEvent>,
    event: pipeline::TurnEvent,
) {
    if terminal_tx.send(event).is_err() {
        trace!("chat stream receiver dropped; terminal event not delivered");
    }
}

/// Leave the interrupted notice in the conversation when a running in-app
/// turn is given up on: the drain gave up on it (`shutdown_drain`), or the
/// athlete hung up on a recorded turn that cannot be run again
/// (`client_hung_up`).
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
async fn close_interrupted_turn(
    egress: &TurnEgress,
    locale: &str,
    start_time: Instant,
    cause: &'static str,
) {
    warn!(
        cause,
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

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::pin::pin;
    use std::sync::atomic::{AtomicBool, Ordering};

    use tokio::task::yield_now;

    use super::*;

    /// A hang-up that arrives after the reply was committed lets the run
    /// store it: the loop keeps waiting, and ends on what the run returns,
    /// never on `HungUp` — which would hand off a turn whose reply is
    /// landing, and answer the athlete twice.
    #[tokio::test]
    async fn a_hang_up_after_the_commit_lets_the_reply_land() {
        let drain = CancellationToken::new();
        let hung_up = CancellationToken::new();
        let committed = AtomicBool::new(false);
        let (stored_tx, stored_rx) = oneshot::channel::<()>();
        let run = pin!(async {
            // The turn commits to its reply, then stores it.
            committed.store(true, Ordering::SeqCst);
            let _ = stored_rx.await;
            "stored"
        });
        let ending = run_until_cut(run, [&drain, &hung_up], true, || {
            committed.load(Ordering::SeqCst)
        });
        let athlete = async {
            while !committed.load(Ordering::SeqCst) {
                yield_now().await;
            }
            // The athlete hangs up between the commit and the stored reply.
            hung_up.cancel();
            for _ in 0..8 {
                yield_now().await;
            }
            let _ = stored_tx.send(());
        };
        let (ended, ()) = tokio::join!(ending, athlete);
        assert!(
            matches!(ended, Ended::Served("stored")),
            "bug: a hang-up after the commit cut the run before its reply was stored"
        );
    }

    /// Before the commit, a hang-up cuts a recorded turn so it can be handed
    /// to a delivery; an unrecorded turn is not watched and runs on.
    #[tokio::test]
    async fn a_hang_up_before_the_commit_cuts_only_a_recorded_turn() {
        let drain = CancellationToken::new();
        let hung_up = CancellationToken::new();
        hung_up.cancel();
        let ended = run_until_cut(pin!(pending::<()>()), [&drain, &hung_up], true, || false).await;
        assert!(
            matches!(ended, Ended::HungUp),
            "a hang-up before the commit cuts a recorded turn"
        );

        let ended = run_until_cut(pin!(async {}), [&drain, &hung_up], false, || false).await;
        assert!(
            matches!(ended, Ended::Served(())),
            "an unrecorded turn is carried to its end"
        );

        drain.cancel();
        let ended = run_until_cut(pin!(pending::<()>()), [&drain, &hung_up], false, || false).await;
        assert!(
            matches!(ended, Ended::Drained),
            "a drain cuts even an unrecorded turn before its commit"
        );
    }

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
