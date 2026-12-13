// ABOUTME: A verified coach post the platform makes on its own initiative, run as one chat-pipeline turn
// ABOUTME: The PlatformPost seam, its pipeline implementation, and its post-Arc install on the context
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Server-initiated coach posts.
//!
//! The coach sometimes speaks without the athlete starting the turn: a
//! completed backfill answers the athlete's earlier question in persona, the
//! coach speaks first once an athlete's data lands, and it checks in on the
//! cadence the athlete chose (carnet#831). Every such post is one ordinary
//! chat-pipeline turn the platform composed ([`TurnOrigin::Platform`]), so
//! the claim verifier, the transport policy,
//! the usage caps and the athlete's own LLM key apply exactly as on a turn they
//! sent, and a chart the agent draws on a messaging surface leaves as an image
//! rather than as its positional marker.
//!
//! The prompt is never written to the athlete's thread. The reply is stored in
//! the conversation it was posted into only when it grounded in the athlete's
//! data and did not refuse
//! ([`pierre_chat_pipeline::stages::platform_grounding`]); otherwise nothing is
//! written and [`PlatformPost::post`] answers why ([`Unposted`]). A stored reply leaves the
//! athlete's read marker where it was, so it badges as unread, and never fans
//! out to a group room.
//!
//! Delivering the reply anywhere beyond the conversation — out through a
//! messaging channel — is the caller's: the turn's blocks come back laid out
//! for the surface the post was made for.

use std::fmt;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use pierre_chat_pipeline::hooks::{ClosingCard, ReplyAdmission, StoredAs, ToolOffer};
use pierre_chat_pipeline::stages::platform_grounding;
use pierre_chat_pipeline::{
    AssistantTurn, CommandPersistence, InputSource, PipelineHooks, ResponsePostProcess,
    ScenePublisher, ServedTurn, SurfaceId, SurfaceProfile, SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::{ConversationTurnId, PostPurpose, TenantId, CHANNEL_TYPE_WEB};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_providers::ai_scope::Provenance;
use pierre_providers::request_budget::in_background;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::services::messaging_ingress::build_messaging_profile;
use crate::services::messaging_ingress::scene_publisher::{
    athlete_color_scheme, MessagingScenePublisher,
};

/// The surface a platform post is laid out for: the conversation it lands in
/// is read there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostSurface {
    /// A first-party (web or mobile) conversation, read by fetching it.
    InApp,
    /// A messaging conversation, delivered through that channel's adapter.
    Channel(ChannelType),
}

impl PostSurface {
    /// The surface's name as analytics reports a post's destination.
    #[must_use]
    pub fn destination(self) -> String {
        match self {
            Self::InApp => "in_app".to_owned(),
            Self::Channel(channel) => channel.to_string(),
        }
    }
}

/// What the turn behind a platform post may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostAccess {
    /// What the athlete's own turn may: the post answers something the
    /// athlete asked for — their own earlier question re-asked, the coach's
    /// first word once their data lands, a reaction to a workout they synced.
    Owner,
    /// Read and suggest, never act (ADR-036): a routine fires without the
    /// athlete typing anything, so its turn runs on a read-only grant and the
    /// tool layer withholds every write tool — no plan saved, no calendar
    /// pushed, nobody else messaged. Enforced on the grant, not in the prompt.
    SuggestOnly,
}

impl PostAccess {
    /// The grant the turn runs under.
    #[must_use]
    pub fn grant(self) -> Vec<OAuthScope> {
        match self {
            Self::Owner => OAuthScope::self_grant(),
            Self::SuggestOnly => OAuthScope::read_only_grant(),
        }
    }
}

/// One platform post: who it is for, where it lands, and the instruction it
/// answers. Borrowed so the request allocates nothing.
pub struct PlatformPostRequest<'a> {
    /// The athlete the turn runs as.
    pub user_id: Uuid,
    /// The athlete's own tenant: their conversation, messages, activity cache
    /// and usage counters all live under it.
    pub tenant_id: TenantId,
    /// The conversation the reply is stored in.
    pub conversation_id: &'a str,
    /// The surface that conversation is read on.
    pub surface: PostSurface,
    /// What the post is for: the turn's LLM calls are charged to the
    /// platform under it (carnet#2025).
    pub purpose: PostPurpose,
    /// BCP-47 short locale the post is written in.
    pub locale: &'a str,
    /// The instruction the turn answers — the athlete's own earlier question
    /// re-asked, or a prompt the platform composed. Never stored.
    pub prompt: &'a str,
    /// What the turn may do.
    pub access: PostAccess,
    /// Facts the platform computed and put in the prompt, when it did: a
    /// routine's findings. `None` for a post grounded in the athlete's data.
    pub findings: Option<PostFindings<'a>>,
    /// What the reply must have done to be stored: grounded in data, or, for
    /// a routine its owner built to be asked a question, asked one.
    pub admission: ReplyAdmission,
    /// Whether the turn is offered tools: none for a post written only from
    /// what the platform read and put in the prompt (a routine about a
    /// roster), so no tool can put anything else in front of the model.
    pub tools: ToolOffer,
    /// How its rows are kept: a turn of the conversation, or a notice no
    /// later turn replays (a coach's morning brief, carnet#1937).
    pub stored_as: StoredAs,
    /// A card the platform ends the reply on, when one is due: the offer to
    /// change the routine that is posting (carnet#1793). The turn draws it
    /// only on a reply that says something.
    pub closing: Option<&'a ClosingCard>,
}

/// Facts the platform computed for a post: a coach's morning brief (ADR-036).
///
/// The prompt carries them, so the reply written from them is grounded by
/// construction, and what must reach the reader word for word — links,
/// athletes left out — is appended to the stored reply rather than left to
/// the model.
#[derive(Debug, Clone, Copy)]
pub struct PostFindings<'a> {
    /// Appended to the reply, after a blank line, exactly as given.
    pub appendix: &'a str,
    /// What the findings were read under: the turn starts from it, so the
    /// stored reply is stamped with what they were drawn from (carnet#769).
    pub provenance: &'a Provenance,
}

/// Appends a post's [`PostFindings::appendix`] to its reply before it is
/// stored.
struct AppendFindings<'a>(&'a str);

impl ResponsePostProcess for AppendFindings<'_> {
    fn transform(&self, raw: &str) -> String {
        if self.0.is_empty() {
            return raw.to_owned();
        }
        format!("{}\n\n{}", raw.trim_end(), self.0)
    }
}

// The prompt can be the athlete's own question re-asked: only its size is printed.
impl fmt::Debug for PlatformPostRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformPostRequest")
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("conversation_id", &self.conversation_id)
            .field("surface", &self.surface)
            .field("purpose", &self.purpose)
            .field("locale", &self.locale)
            .field("prompt_len", &self.prompt.len())
            .field("access", &self.access)
            .field("findings", &self.findings.is_some())
            .field("admission", &self.admission)
            .field("tools", &self.tools)
            .field("stored_as", &self.stored_as)
            .field("closing", &self.closing.is_some())
            .finish()
    }
}

/// A platform post that was stored in its conversation.
pub struct PostedReply {
    /// The turn's blocks, as the pipeline laid them out for the post's
    /// surface, and the stored assistant record.
    pub assistant: AssistantTurn,
    /// The agent that answered, as a push names it; `None` when the
    /// pipeline named none.
    pub answered_by: Option<String>,
}

// The assistant record holds the reply text: only ids and sizes are printed.
impl fmt::Debug for PostedReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostedReply")
            .field("message_id", &self.assistant.message.id)
            .field("content_len", &self.assistant.message.content.len())
            .field("blocks", &self.assistant.blocks.len())
            .finish_non_exhaustive()
    }
}

/// Why a platform post stored nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unposted {
    /// The reply was withheld — ungrounded, or a refusal — or the turn could
    /// not run.
    Withheld,
    /// The turn ran and answered that there is nothing to report: the
    /// canonical sentence a routine's instruction teaches for a condition
    /// that is not met.
    NothingToReport,
}

/// Makes a platform post through the chat pipeline.
///
/// A trait so the callers' "post, else fall back" branches are testable
/// against a fake that returns a canned reply without booting the pipeline.
#[async_trait]
pub trait PlatformPost: Send + Sync {
    /// Run the post: the reply once it is stored in the conversation.
    /// Implementations log their own failures.
    ///
    /// # Errors
    ///
    /// Why nothing was stored: [`Unposted::NothingToReport`] when the turn
    /// answered that it has nothing to say, [`Unposted::Withheld`] when the
    /// reply was ungrounded or a refusal, or the turn could not run.
    async fn post(&self, request: PlatformPostRequest<'_>) -> Result<PostedReply, Unposted>;
}

/// Production [`PlatformPost`]: drives `pierre_chat_pipeline::execute`
/// through the composition-root [`ServerContext`].
///
/// Holds a [`Weak`] handle to break the DI-graph cycle — the context owns the
/// slot this post is installed into, so a strong reference back to the context
/// would leak the whole container. On a missed upgrade (shutdown in flight)
/// nothing is posted.
#[derive(Debug)]
pub struct PipelinePlatformPost {
    /// Weak handle to the composition root; upgraded per call.
    ctx: Weak<ServerContext>,
}

impl PipelinePlatformPost {
    /// Wrap a weak handle to the composition root.
    #[must_use]
    pub const fn new(ctx: Weak<ServerContext>) -> Self {
        Self { ctx }
    }
}

#[async_trait]
impl PlatformPost for PipelinePlatformPost {
    async fn post(&self, request: PlatformPostRequest<'_>) -> Result<PostedReply, Unposted> {
        let resources = self.ctx.upgrade().ok_or(Unposted::Withheld)?;
        let (profile, channel_slug) = match request.surface {
            PostSurface::InApp => (
                SurfaceProfile::resolve(&SurfaceRequest {
                    surface: SurfaceId::Web,
                    locale: request.locale.to_owned(),
                    transport: None,
                    prose_contract: None,
                }),
                CHANNEL_TYPE_WEB.to_owned(),
            ),
            PostSurface::Channel(channel) => (
                build_messaging_profile(&resources, channel, request.locale.to_owned()),
                channel.to_string(),
            ),
        };
        // Charts: a channel cannot draw a spec, so the pipeline asks the
        // publisher for a signed image URL per block once the assistant row is
        // durable — the same seam a live messaging reply wires. The app draws
        // specs itself and takes none.
        let scene_publisher = match request.surface {
            PostSurface::Channel(_) => Some(MessagingScenePublisher::new(
                Arc::clone(&resources),
                profile.render,
                athlete_color_scheme(&resources, request.user_id).await,
            )),
            PostSurface::InApp => None,
        };
        let ctx = resources.chat_pipeline_context();
        let appendix = request
            .findings
            .map(|findings| AppendFindings(findings.appendix));
        let turn = TurnRequest {
            // The platform composed this prompt; it is never written to the
            // athlete's transcript as though they had sent it — carnet#246.
            // Its calls are the platform's, under the post's purpose.
            origin: TurnOrigin::Platform(request.purpose),
            conversation_id: request.conversation_id.to_owned(),
            user_id: request.user_id,
            conversation_tenant_id: request.tenant_id,
            tool_tenant_id: request.tenant_id,
            content: request.prompt.to_owned(),
            // Not the athlete's input at all: analytics reports a platform
            // turn's origin as `platform`, whatever this says.
            input_source: InputSource::Typed,
            // Fresh correlation id — this is a new (proactive) turn.
            turn_id: ConversationTurnId::new(),
            // A post lands in the athlete's own conversation, never a room.
            ambient_context: None,
            quote: None,
            channel_type: &channel_slug,
            // The platform answers on its own initiative, into the athlete's
            // own surface.
            transport: Transport::PlatformJob,
            // The platform acting for the athlete on their own surface: as
            // the athlete for a post they asked for, read-only for a routine.
            grant: request.access.grant(),
            is_direct_message: true,
            // The surface's own answers. The prompt is platform-authored and
            // never a command, so these only keep the surface's contract
            // intact.
            ambient_group_fallback: matches!(request.surface, PostSurface::Channel(_)),
            command_persistence: CommandPersistence::Always,
            sender_id: None,
            // No AG-UI wiring: this is a detached background turn, not a live
            // request with a status placeholder to edit.
            caller: None,
            hooks: PipelineHooks {
                scene_publisher: scene_publisher
                    .as_ref()
                    .map(|publisher| -> &dyn ScenePublisher { publisher }),
                response_post_process: appendix
                    .as_ref()
                    .map(|append| -> &dyn ResponsePostProcess { append }),
                supplied_findings: request.findings.map(|findings| findings.provenance.clone()),
                admission: request.admission,
                tools: request.tools,
                stored_as: request.stored_as,
                closing_card: request.closing,
                ..PipelineHooks::none()
            },
        };
        // Through the same turn service a live turn takes, so the post
        // honours the athlete's BYO LLM key and is refused by the same caps —
        // a proactive post is a real model call, and a ladder of its own is
        // how one stops being either. It spends none of the athlete's
        // allowance: its cost lands in `llm_usage` only (carnet#2083). Nobody
        // waits on it, so the provider reads its tools make count as
        // background (carnet#1661): the turn runs its tool calls in this task.
        match in_background(pierre_chat_pipeline::execute(&ctx, turn, &profile)).await {
            Ok(ServedTurn::Pipeline(envelope)) if envelope.posted => Ok(PostedReply {
                assistant: envelope.assistant,
                answered_by: envelope.answered_by,
            }),
            // The withheld envelope still carries the reply nobody was shown.
            Ok(ServedTurn::Pipeline(envelope))
                if platform_grounding::reports_nothing(
                    &resources.mcp.messaging_strings_registry,
                    request.locale,
                    &envelope.assistant.message.content,
                ) =>
            {
                info!(
                    destination = %request.surface.destination(),
                    "Platform post withheld: the turn had nothing to report"
                );
                Err(Unposted::NothingToReport)
            }
            Ok(ServedTurn::Pipeline(_)) => {
                info!(
                    destination = %request.surface.destination(),
                    "Platform post withheld: the reply did not ground in the athlete's data"
                );
                Err(Unposted::Withheld)
            }
            // The prompt is platform-authored and never a command.
            Ok(ServedTurn::Command { .. }) => Err(Unposted::Withheld),
            Err(e) => {
                warn!(error = %e, "Platform post: the pipeline turn failed");
                Err(Unposted::Withheld)
            }
        }
    }
}

/// Install the production [`PipelinePlatformPost`] on the context's slot, now
/// that the composition-root `Arc<ServerContext>` exists.
///
/// Called once from the binary's post-`Arc` wiring: the backfill notifier is
/// built inside `ServerContext::new` — before the `Arc` — so the post, which
/// needs the `Arc`, is plumbed in afterward through the shared
/// [`std::sync::OnceLock`] slot. A second call is a startup logic bug, logged
/// not fatal.
pub fn install_platform_post(resources: &Arc<ServerContext>) -> Arc<dyn PlatformPost> {
    let post: Arc<dyn PlatformPost> =
        Arc::new(PipelinePlatformPost::new(Arc::downgrade(resources)));
    if resources.mcp.platform_post.set(Arc::clone(&post)).is_err() {
        warn!("Platform post handle already installed; skipping");
    }
    post
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_chat_pipeline::ReplyBlock;
    use pierre_core::models::MessageRecord;
    use pierre_core::transport::TransportPolicy;

    const SENTINEL: &str = "sentinel-athlete-words-4b2d";

    #[test]
    fn a_post_request_prints_the_size_of_its_prompt_never_the_prompt() {
        let prompt = format!("how did my {SENTINEL} long run go?");
        let request = PlatformPostRequest {
            user_id: Uuid::nil(),
            tenant_id: TenantId::from_uuid(Uuid::nil()),
            conversation_id: "conv-1",
            surface: PostSurface::InApp,
            purpose: PostPurpose::Routine,
            locale: "en",
            prompt: &prompt,
            access: PostAccess::SuggestOnly,
            findings: None,
            admission: ReplyAdmission::Grounded,
            tools: ToolOffer::Offered,
            stored_as: StoredAs::Turn,
            closing: None,
        };
        let printed = format!("{request:?} {request:#?}");
        assert!(!printed.contains(SENTINEL), "the prompt leaked: {printed}");
        assert!(
            printed.contains(&format!("prompt_len: {}", prompt.len())),
            "the prompt's size is printed: {printed}"
        );
    }

    #[test]
    fn supplied_findings_are_appended_word_for_word_after_a_blank_line() {
        let appendix = "Open in To handle:\n- [Ben](https://app.test/#home/athlete/1)";
        assert_eq!(
            AppendFindings(appendix).transform("Ben stopped sharing yesterday.\n\n"),
            format!("Ben stopped sharing yesterday.\n\n{appendix}"),
            "bug: the appendix does not follow the reply after one blank line"
        );
        assert_eq!(
            AppendFindings("").transform("Nothing to add.\n"),
            "Nothing to add.\n",
            "bug: an empty appendix changed the reply"
        );
    }

    #[test]
    fn a_posted_reply_prints_its_sizes_never_the_reply_text() {
        let reply = PostedReply {
            answered_by: None,
            assistant: AssistantTurn {
                message: MessageRecord {
                    id: "msg-asst".to_owned(),
                    conversation_id: "conv-1".to_owned(),
                    role: "assistant".to_owned(),
                    content: SENTINEL.to_owned(),
                    token_count: None,
                    prompt_tokens: None,
                    model: None,
                    finish_reason: None,
                    content_blocks: None,
                    created_at: "2026-09-22T20:22:00Z".to_owned(),
                    transport_policy: TransportPolicy::AnyTransport,
                    channel_type: None,
                    about_user_id: None,
                    turn_attempted_write: None,
                    answered_by: None,
                    ai_consent_sources: Vec::new(),
                },
                blocks: vec![ReplyBlock::Prose {
                    text: SENTINEL.to_owned(),
                }],
                finish_reason: None,
            },
        };
        let printed = format!("{reply:?} {reply:#?}");
        assert!(
            !printed.contains(SENTINEL),
            "the reply text leaked: {printed}"
        );
        assert!(
            printed.contains("msg-asst"),
            "the message id is printed: {printed}"
        );
    }
}
