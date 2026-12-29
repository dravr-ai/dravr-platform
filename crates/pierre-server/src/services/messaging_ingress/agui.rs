// ABOUTME: AG-UI run wiring + per-channel status-bridge setup for messaging dispatch
// ABOUTME: Carries the RunScope/BroadcastSink plus the optional StatusAdapter consumer task

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use dravr_canot::agui_status::StatusAdapter;
use pierre_core::models::messaging::{ChannelConfig, MessageContent};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use uuid::Uuid;

use crate::agui::{AgUiEventFilter, BroadcastSink, RunScope};
use pierre_contremaitre::messaging_strings::KEY_THINKING_PLACEHOLDER;
use pierre_services::messaging_status_bridge::{
    attach_status_adapter, open_status_adapter, spawn_status_consumer, OpenStatusParams,
};

use super::dispatch::reply_message;
use super::outbound_persist::{persist_outbound_row, OutboundRowParams};
use super::PendingDispatch;

/// AG-UI wiring for a single messaging turn.
///
/// Holds the [`RunScope`] (auto-unregisters on drop) plus the
/// [`BroadcastSink`] the pipeline emits events through.
///
/// Optionally carries a per-channel `StatusAdapter` + a background
/// consumer task handle.
///
/// When the inbound channel supports in-place progress updates
/// (Telegram/Slack/Discord), the status bridge opens a placeholder
/// message and spawns a task that mirrors AG-UI events as
/// `editMessageText` / `chat.update` / `PATCH messages`.
///
/// On turn completion the caller calls [`Self::finalize_reply`] to
/// collapse the placeholder into the final assistant reply.
pub(super) struct MessagingAgUiWiring {
    scope: RunScope,
    sink: BroadcastSink,
    thread_id: String,
    status_adapter: Option<Arc<dyn StatusAdapter + Send + Sync>>,
    /// Channel-native id of the placeholder message the adapter edits.
    ///
    /// When `finalize` succeeds, that placeholder IS the assistant's first
    /// reply bubble, so this is the channel message id the reply was delivered
    /// under — and the id an emoji reaction on it will arrive quoting.
    status_message_id: Option<String>,
    /// Abort handle for the AG-UI → status adapter consumer task.
    ///
    /// The task normally terminates on its own when the broadcast
    /// closes (i.e. when `scope` drops); the handle is retained so
    /// early errors can stop it promptly rather than wait for the
    /// close event to propagate.
    status_consumer: Option<JoinHandle<()>>,
}

impl MessagingAgUiWiring {
    pub(super) fn run(&self) -> pierre_chat_pipeline::AgUiRun<'_> {
        pierre_chat_pipeline::AgUiRun {
            run_id: self.scope.run_id().to_owned(),
            thread_id: Some(self.thread_id.clone()),
            sink: &self.sink,
        }
    }

    /// Render the final assistant reply through the status adapter
    /// (collapsing the placeholder into the final message).
    ///
    /// Returns `true` when the adapter actually sent the reply — the
    /// caller skips the standard `send_outbound_response` path to
    /// avoid posting the reply twice.
    ///
    /// The delivery still gets an outbound row. On a channel that streams
    /// status the reply never travels the normal send path, so without this
    /// the athlete's main reply bubble would be the one message the platform
    /// holds no record of — and an emoji on it would resolve to nothing.
    ///
    /// `assistant_message_id` is `None` when what collapses the placeholder is
    /// not an answer — the notice closing an interrupted turn, say. There is
    /// no assistant row to point an emoji reaction at in that case, and
    /// stamping a fabricated one would make an unrated notice look like a
    /// rated reply.
    pub(super) async fn finalize_reply(
        &self,
        reply: &str,
        dispatch: &PendingDispatch,
        assistant_message_id: Option<&str>,
    ) -> bool {
        let Some(adapter) = self.status_adapter.as_ref() else {
            return false;
        };
        match adapter.finalize(reply).await {
            Ok(()) => {
                self.record_finalized_reply(reply, dispatch, assistant_message_id)
                    .await;
                true
            }
            Err(e) => {
                warn!(
                    run_id = %self.scope.run_id(),
                    error = %e,
                    "status adapter finalize failed; falling back to normal send"
                );
                false
            }
        }
    }

    /// Channel-native id of the placeholder this turn is editing, when the
    /// channel has one open.
    ///
    /// What the drain hand-off records: the instance that re-runs the turn
    /// attaches to this exact message, so the athlete's one "thinking…" bubble
    /// is the one that becomes the answer rather than gaining a twin.
    pub(super) fn placeholder_message_id(&self) -> Option<&str> {
        self.status_message_id.as_deref()
    }

    /// Stop mirroring pipeline progress into the placeholder.
    ///
    /// For a turn that leaves the placeholder without writing its last words
    /// into it: a drain handing it to the next run, or a reply with no words
    /// about to delete it. The consumer renders whatever AG-UI events are
    /// still queued, so left running it would keep editing that message.
    /// [`Self::finalize_reply`] needs no such call, and must not follow one
    /// where it can be avoided: the adapter orders its final edit after a
    /// status edit in flight, and aborting the consumer abandons that edit
    /// while the channel may still apply it.
    pub(super) fn stop_status_updates(&self) {
        if let Some(handle) = self.status_consumer.as_ref() {
            handle.abort();
        }
    }

    /// Persist the outbound row for a reply the status adapter delivered by
    /// collapsing its placeholder, stamped with the assistant message it
    /// carried so a reaction can resolve back to it.
    async fn record_finalized_reply(
        &self,
        reply: &str,
        dispatch: &PendingDispatch,
        assistant_message_id: Option<&str>,
    ) {
        let Some(channel_message_id) = self.status_message_id.as_deref() else {
            return;
        };
        let outgoing = reply_message(
            dispatch,
            dispatch.turn_id,
            MessageContent::Text {
                body: reply.to_owned(),
            },
        );
        persist_outbound_row(
            dispatch.resources.common.repos.messaging.as_ref(),
            &OutboundRowParams {
                session_tenant_id: dispatch.session_tenant_id,
                session_id: &dispatch.session.session_id,
                channel: &dispatch.channel,
                receipt_id: Some(channel_message_id),
                delivered: true,
                chat_message_id: assistant_message_id,
                proactive_purpose: None,
            },
            &outgoing,
        )
        .await;
    }
}

impl Drop for MessagingAgUiWiring {
    fn drop(&mut self) {
        // When the dispatch errors out before `finalize_reply` runs,
        // abort the consumer task explicitly so it doesn't linger on
        // a broadcast that may still be open (the scope drop unblocks
        // it via `Closed`, but aborting is faster and covers the case
        // where the registry retains a clone of the sender elsewhere).
        if let Some(handle) = self.status_consumer.take() {
            handle.abort();
        }
    }
}

/// Build AG-UI wiring for a messaging dispatch.
///
/// Returns `None` when the user id on the session is not a valid UUID.
///
/// In that case the messaging turn still runs but without progress
/// feedback — the channel link layer already rejects malformed user
/// ids, so this arm is effectively dead in practice.
///
/// When the channel supports in-place progress updates (Telegram,
/// Slack, Discord), this also opens a [`StatusAdapter`] and spawns
/// a background task that mirrors AG-UI events as `editMessageText`
/// / `chat.update` / `PATCH messages` calls.
///
/// `WhatsApp` and Messenger fall through to progress-free dispatch
/// because their APIs cannot edit previously-sent messages.
pub(super) async fn setup_messaging_agui(
    dispatch: &PendingDispatch,
    channel_config: &ChannelConfig,
) -> Option<MessagingAgUiWiring> {
    // Use the authoritative user id from AuthResult — same source as every
    // other request-scoped principal in the codebase. session.user_id is
    // kept on the session row for audit/identity continuity across re-binds
    // but the dispatch's authenticated principal is AuthResult.
    let user_id = dispatch.auth_result.user_id;
    let run_id = Uuid::new_v4().to_string();
    let scope = dispatch
        .resources
        .sse
        .agui_registry
        .register_scoped(&run_id);
    let sink = BroadcastSink::new(
        (*dispatch.resources.sse.agui_registry).clone(),
        AgUiEventFilter::default(),
    );
    info!(
        run_id = %run_id,
        channel = %dispatch.channel,
        user_id = %user_id,
        "AG-UI run registered for messaging turn"
    );

    // Open the per-channel status adapter and spin up the consumer
    // task *after* the run is registered — otherwise the consumer's
    // `subscribe_self` would race the register call and miss early
    // events even with the replay backlog.
    let bridge = maybe_open_status_bridge(dispatch, channel_config, &run_id).await;

    Some(MessagingAgUiWiring {
        scope,
        sink,
        thread_id: dispatch.session.conversation.clone(),
        status_adapter: bridge.as_ref().map(|b| Arc::clone(&b.adapter)),
        status_message_id: bridge.as_ref().map(|b| b.channel_message_id.clone()),
        status_consumer: bridge.and_then(|b| b.consumer),
    })
}

/// An open status bridge: the adapter, the placeholder message it edits, and
/// the background task mirroring AG-UI events into it.
struct StatusBridge {
    /// Drives the in-channel progress edits.
    adapter: Arc<dyn StatusAdapter + Send + Sync>,
    /// Channel-native id of the placeholder the adapter edits.
    channel_message_id: String,
    /// The AG-UI → status consumer task, when one was spawned.
    consumer: Option<JoinHandle<()>>,
}

/// Open a status adapter + consumer task against the pre-loaded
/// channel config.
///
/// A resumed turn whose drained run left a placeholder standing attaches to
/// that placeholder instead of sending a second one; every other turn opens a
/// fresh one.
///
/// Returns `None` when either:
///
/// - (a) the channel does not support progress rendering (`WhatsApp`/Messenger);
/// - (b) the dispatch lacks a `conversation_id`;
/// - (c) the placeholder send fails.
///
/// Any of these are treated as "skip progress, deliver a single
/// reply at the end" rather than a hard failure. The caller passes
/// the `channel_config` snapshot already loaded by
/// `dispatch_and_respond` so the bridge stays out of the DB path.
async fn maybe_open_status_bridge(
    dispatch: &PendingDispatch,
    channel_config: &ChannelConfig,
    run_id: &str,
) -> Option<StatusBridge> {
    let conversation_id = match dispatch.conversation_id.as_deref() {
        Some(c) if !c.is_empty() => c,
        _ => return None,
    };

    // Localized "thinking…" placeholder — resolved from the messaging-strings
    // registry for the user's locale so Telegram/Slack/Discord show the
    // matching-language progress message.
    let placeholder_text = dispatch
        .resources
        .mcp
        .messaging_strings_registry
        .get(KEY_THINKING_PLACEHOLDER, &dispatch.locale);

    let params = OpenStatusParams {
        channel_type: dispatch.channel_type,
        channel_config,
        conversation_id,
        thread_id: dispatch.thread_id.as_deref(),
        placeholder_text: &placeholder_text,
        // `None` in production, so the bridge hits the real platform base
        // URLs; the ingress's adapter factory supplies a mock server here
        // when a test needs to read the placeholder back.
        api_base_override: dispatch.status_api_base.as_deref(),
    };
    let standing_placeholder = dispatch
        .record
        .as_ref()
        .and_then(|record| record.placeholder_message_id.as_deref());
    let opened = match standing_placeholder {
        Some(placeholder_id) => attach_status_adapter(&params, placeholder_id)?,
        None => open_status_adapter(&params).await?,
    };

    let consumer = spawn_status_consumer(
        &dispatch.resources.sse.agui_registry,
        run_id.to_owned(),
        Arc::clone(&opened.adapter),
        Arc::clone(&dispatch.resources.mcp.messaging_strings_registry),
        dispatch.locale.clone(),
    );
    Some(StatusBridge {
        adapter: opened.adapter,
        channel_message_id: opened.channel_message_id,
        consumer,
    })
}
