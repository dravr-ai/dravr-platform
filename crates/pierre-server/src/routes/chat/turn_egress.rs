// ABOUTME: One in-app turn's egress — the turn request it is served as, and the HTTP body it becomes
// ABOUTME: Shared by the live send route and the run that resumes a turn whose athlete hung up

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! What an in-app turn is served as, and what it is answered with.
//!
//! The send route builds a [`TurnEgress`] from the request it received; a
//! recorded turn that another request resumes builds the same bundle from its
//! row (`super::recorded_turn`). Both shape the turn service's input and its
//! output through the one code here, so a resumed turn cannot be served as
//! something the live one would not have been.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use dravr_tronc::dates::Timestamp;
use pierre_auth::auth::ImpersonationGrant;
use pierre_chat_pipeline::suggestions::is_postback;
use pierre_chat_pipeline::{self as pipeline, ServedTurn};
use pierre_core::models::{ConversationTurnId, RoomQuote, TenantId, COMMAND_FINISH_REASON};
use pierre_core::permissions::impersonation::CallerCredential;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_database::database::ConversationRecord;
use uuid::Uuid;

use super::dto::{MessageResponse, SendMessageRequest};
use super::turn_response::{
    message_response, platform_blocks, welcome_response, AssistantResponse, TurnResponse,
    TurnTelemetryResponse,
};
use crate::mcp::resources::ServerContext;
use crate::services::failed_turn_notice::TurnThread;

/// Work a served reply still owes the athlete once its response is on the
/// wire, run while the request that produced the reply is still live
/// (carnet#1352).
pub(super) type OwedWork = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Model label recorded for a turn a slash-command handler answered. Named
/// rather than blank so a telemetry row with no token counts is explicable.
const COMMAND_MODEL: &str = "command";
/// Provider label for the same. The finish reason is
/// [`COMMAND_FINISH_REASON`] — the stamp the persisted rows carry, so the wire
/// and the transcript name a command turn the same way.
const COMMAND_PROVIDER: &str = "platform";

/// Everything the egress needs to turn a served turn into an HTTP body.
///
/// One bundle for both branches, so the JSON body a blocking caller reads and
/// the `done` frame a streaming caller reads are produced by the same code and
/// cannot describe the same turn differently.
pub(super) struct TurnEgress {
    pub(super) resources: Arc<ServerContext>,
    /// The conversation as it stood when the request arrived.
    pub(super) conversation: ConversationRecord,
    /// Whether only the athlete reads what is written into the conversation
    /// ([`pierre_services::call_room::CallRoom::of_conversation`]).
    pub(super) is_direct_message: bool,
    pub(super) user_id: Uuid,
    pub(super) tenant_id: TenantId,
    pub(super) turn_id: ConversationTurnId,
    pub(super) channel_type: String,
    /// The transport the turn is served over, from the request's credential.
    pub(super) transport: Transport,
    /// The room words the message quotes, verified before the turn began.
    pub(super) quote: Option<RoomQuote>,
    /// The admin's support session the message was typed in, scoped around
    /// the turn as [`pierre_tool_runtime::context::SUPPORT_SESSION`]: what the
    /// turn would leave behind for the athlete, such as a connection link, it
    /// refuses (carnet#1634).
    pub(super) support_session: Option<ImpersonationGrant>,
    /// The credential the message came through, which the turn's row names
    /// when it is an outside caller's (the athlete's API key, carnet#1543).
    pub(super) caller: CallerCredential,
}

impl TurnEgress {
    /// The thread this turn runs on, as a failed or interrupted turn's
    /// closing notice is written into it.
    pub(super) fn thread(&self) -> TurnThread<'_> {
        TurnThread {
            resources: &self.resources,
            conversation_id: self.conversation.id.as_str(),
            user_id: self.user_id.to_string(),
            tenant_id: self.tenant_id,
        }
    }

    /// Shape this request as the turn service's input.
    pub(super) fn turn_request<'a>(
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

    /// Serialize whatever the turn service produced, and name the work the
    /// reply still owes the athlete once that body is on the wire.
    ///
    /// A posted reply the athlete may not see owes the unseen-reply check
    /// ([`crate::services::unseen_reply`]). It is handed back rather than run
    /// here: the caller sends the body first and then runs it, while its
    /// request is still live, so no reply waits on a Cloud Tasks round trip.
    pub(super) fn into_response_body(
        self,
        served: ServedTurn,
        request: &SendMessageRequest,
        start_time: Instant,
    ) -> (TurnResponse, Option<OwedWork>) {
        // Safe cast: execution time will never exceed u64::MAX milliseconds
        // (~584 million years).
        #[allow(clippy::cast_possible_truncation)]
        let execution_time_ms = start_time.elapsed().as_millis() as u64;
        match served {
            ServedTurn::Pipeline(envelope) => {
                #[cfg(feature = "client-notifications")]
                let owed = envelope
                    .posted
                    .then(|| {
                        self.unseen_reply_check(
                            envelope.answered_by.clone(),
                            envelope.assistant.message.id.clone(),
                        )
                    })
                    .flatten();
                #[cfg(not(feature = "client-notifications"))]
                let owed = None;
                let mut response = TurnResponse::from_envelope(
                    *envelope,
                    execution_time_ms,
                    &self.resources.mcp.messaging_strings_registry,
                );
                // The one quote a send shows is the one this request verified
                // under the thread's coaching gates, which its row now holds.
                response.user_message.quote = self.quote.map(Into::into);
                (response, owed)
            }
            ServedTurn::Command { command, quota } => {
                (self.command_response(*command, &quota, request), None)
            }
        }
    }

    /// The check that notifies the athlete of reply `message_id`, spoken as
    /// `answered_by`, if they have not read it once the grace has passed.
    ///
    /// A caller outside Dravr's apps — an API key — read the reply in its own
    /// response and never moves the marker, so it is never notified; neither
    /// is a reply no agent spoke as.
    #[cfg(feature = "client-notifications")]
    pub(super) fn unseen_reply_check(
        &self,
        answered_by: Option<String>,
        message_id: String,
    ) -> Option<OwedWork> {
        use crate::services::unseen_reply::{queue_unseen_reply, UnseenReply};
        use pierre_core::models::NotificationRoom;

        if !self.transport.is_app_session() {
            return None;
        }
        let reply = UnseenReply {
            tenant_id: self.tenant_id.to_string(),
            user_id: self.user_id,
            conversation_id: self.conversation.id.clone(),
            message_id,
            agent_name: answered_by?,
            room: NotificationRoom::of_conversation(&self.conversation).key(),
        };
        let resources = Arc::clone(&self.resources);
        Some(Box::pin(async move {
            queue_unseen_reply(&resources, reply).await;
        }))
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
