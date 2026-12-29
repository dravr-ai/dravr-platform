// ABOUTME: The one turn ladder — quota, slash, locale, BYO model, pipeline, usage, envelope
// ABOUTME: Every chat surface enters a turn here, so a capability cannot land on one and miss another

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! One turn, one ladder.
//!
//! A chat turn used to be assembled twice: once in the web route and once in
//! the messaging dispatcher. Each copy ran the same six steps — check the
//! quotas, answer a slash command, resolve the locale, resolve the tenant's
//! own model key, run the pipeline, record the usage — and each copy was free
//! to drift from the other. It did. Messaging bypassed every usage cap for
//! four months because enforcement was a step in the *other* ladder
//! (registre#9), and the per-conversation cap it did eventually check was
//! measured against a counter that path never incremented.
//!
//! [`execute`] is that ladder, once. A surface arrives with a
//! [`TurnRequest`] and a [`SurfaceProfile`] and leaves with a
//! [`ServedTurn`]; everything between is identical for every surface, because
//! it is literally the same code. What stays outside is transport: the
//! per-conversation ordering lock, the panic boundary, the empty-reply guard,
//! and the shape of the reply on the wire. Those are properties of a channel,
//! not of a turn.
//!
//! # Why not a bare envelope
//!
//! [`execute`] returns an enum rather than a [`TurnEnvelope`] because a slash
//! command is not a coaching turn: no model ran, no tokens were spent, and
//! its rows — when the surface's [`CommandPersistence`] writes them — are
//! stamped so no later prompt replays them. Folding that into the envelope a
//! pipeline turn produces would make every consumer tell the two apart by
//! sniffing fields; the enum says it outright.

use std::fmt;

use std::sync::Arc;

use pierre_commands::dispatch::{try_dispatch, DispatchOutcome, DispatchRequest};
use pierre_commands::plain_words;
use pierre_commands::RotatedTo;
use pierre_contremaitre::messaging_strings::{MessagingStringsRegistry, KEY_USE_CASES_NEXT_TIME};
use pierre_core::errors::AppResult;
use pierre_core::models::groups::TranscriptSpeaker;
use pierre_core::models::{
    ConversationTurnId, InputSource, OnboardingState, RoomQuote, TenantId, TurnOrigin,
};
use pierre_core::permissions::impersonation::{CallerCredential, CredentialKind};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_llm::call_record::LlmCallRecorder;
use pierre_llm::stage::LlmStage;
use pierre_providers::ai_scope;
use pierre_services::llm_usage_recorder::UsageRepoCallRecorder;
use pierre_services::provider_notice::under_ai_consent;
use pierre_tool_runtime::tool_access::CallerRole;
use tracing::field::Empty;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::agent_welcome::PostedWelcome;
use crate::envelope::{ActionKind, QuotaState, TurnAction, TurnEnvelope};
use crate::hooks::PipelineHooks;
use crate::language::{resolve_turn_locale, LocaleClassifier};
use crate::next_steps::{NextSteps, StepsAfter, StepsFor};
use crate::quota_policy::{check_pre_chat_quotas_scoped, settle_quota_notice, PreChatScope};
use crate::recorders::usage_sink;
use crate::reply_count;
use crate::room_copy::fan_out_to_group_transcript;
use crate::room_relay::read_in_the_room;
use crate::stages::agent_mention::resolve_agent_mention;
use crate::stages::command_persistence::{
    is_room_visible, persist_command_turn, CommandPersistence, PersistedCommandReply,
};
use crate::stages::guardrails::reports_an_emergency;
use crate::stages::prompt_assembly::answering_agent_id;
use crate::surface_profile::{SurfaceId, SurfaceProfile};
use crate::turn::{AmbientContext, TurnInput};
use crate::turn_stop::StopScope;
use crate::ChatPipelineContext;
use crate::{chat_provider_from_resources_arc, record_turn_span_context};

mod byo_provider;
mod command_welcome;
mod frames;
mod outside_turn;
mod suggestion_tap;
mod usage_charge;

use command_welcome::{answering_before, welcome_if_bound};
use frames::{localized_run, tracked_turn};
use outside_turn::OutsideTurn;
use suggestion_tap::{resolve_suggestion_tap, TapOutcome};

/// Everything a surface knows about one inbound turn before the ladder runs.
pub struct TurnRequest<'a> {
    /// Conversation the turn appends to (`chat_conversations.id`).
    pub conversation_id: String,
    /// Authenticated athlete.
    pub user_id: Uuid,
    /// Tenant the conversation and its messages are read and written under.
    ///
    /// Differs from [`Self::tool_tenant_id`] on a shared messaging bot's group
    /// room, where one conversation is read by every member.
    pub conversation_tenant_id: TenantId,
    /// The athlete's own tenant: the one their tool credentials, provider
    /// connections **and usage counters** live under.
    ///
    /// Quotas are checked and recorded against this tenant on every surface.
    /// Counting a Telegram turn under the bot's tenant is what made messaging
    /// usage invisible to every quota read (registre#9).
    pub tool_tenant_id: TenantId,
    /// The athlete's message, already sanitized by the ingress that received
    /// it — or, when [`Self::origin`] says so, a prompt the platform composed.
    pub content: String,
    /// Who authored [`Self::content`].
    ///
    /// Every inbound surface sends [`TurnOrigin::Athlete`]. A background job
    /// re-entering the pipeline to answer on its own initiative sends
    /// [`TurnOrigin::Platform`], which keeps the prompt out of the athlete's
    /// transcript and out of their guided flow, and its cost out of their
    /// quota counters (carnet#2083).
    pub origin: TurnOrigin,
    /// How the athlete produced [`Self::content`], as the surface saw it
    /// (carnet#828). A suggestion's postback is resolved by [`execute`], which
    /// overrides this with [`InputSource::UseCase`] for a starter, or
    /// [`InputSource::NextStep`] for a step a reply offered (carnet#830).
    pub input_source: InputSource,
    /// Correlation id minted at the inbound boundary.
    pub turn_id: ConversationTurnId,
    /// Pre-rendered room transcript for a group turn; `None` for a DM or an
    /// in-app conversation.
    pub ambient_context: Option<AmbientContext>,
    /// An athlete's room words the coach's message quotes, already verified
    /// by the surface against the room's consent rule (carnet#1249). Stored
    /// on the message's own row, so it replays — and is withheld — with it.
    /// `None` on every turn that quotes nothing.
    pub quote: Option<RoomQuote>,
    /// Canonical channel identifier (`"web"`, `"mobile"`, `"telegram"`, …)
    /// used for slash-command analytics and the command context.
    pub channel_type: &'a str,
    /// `true` when the athlete is alone with the agent: a messaging DM, or an
    /// in-app conversation with no coaching group bound to it.
    pub is_direct_message: bool,
    /// Whether a `/group` command typed in a conversation bound to no group
    /// may act on the first group the athlete belongs to. `true` only on the
    /// messaging surfaces, where a DM with the bot is the athlete's one thread
    /// and the ambient group is the group they mean; `false` in the app, where
    /// a solo thread is exactly that and the group commands are refused rather
    /// than aimed at whichever group was touched last.
    pub ambient_group_fallback: bool,
    /// Which slash-command turns this surface writes to the transcript.
    pub command_persistence: CommandPersistence,
    /// Channel-native sender id, for commands that unlink a channel; `None`
    /// on the in-app surface, which has no channel link.
    pub sender_id: Option<&'a str>,
    /// The transport the surface serves this turn over (carnet#724).
    ///
    /// Every read the turn makes — its prompt builders, its tools, a command
    /// it answers — runs under it, so a provider whose terms keep its data
    /// inside Dravr's own surfaces is withheld from a turn served over an API
    /// key. Required, with no default: a surface cannot forget to declare.
    pub transport: Transport,
    /// The grant the turn runs under: [`OAuthScope::self_grant`] for the
    /// athlete in Dravr's own surfaces, the token's own scopes for a third
    /// party acting for them. Every tool the turn offers and calls answers to
    /// it. Required, like the transport: a surface cannot forget to narrow.
    pub grant: Vec<OAuthScope>,
    /// The credential a caller outside Dravr's own surfaces asked through
    /// (an A2A agent's grant, the athlete's API key): the client and kind the
    /// turn's row in the athlete's "who read my data" feed names
    /// (carnet#1543). `None` on Dravr's own surfaces and the platform's own
    /// turns, which write no such row.
    pub caller: Option<CallerCredential>,
    /// Progress, streaming and chart-publishing wiring for this turn.
    pub hooks: PipelineHooks<'a>,
}

// The content is the athlete's message, the ambient context other members'
// messages, and the sender a phone number on some channels: none prints.
impl fmt::Debug for TurnRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnRequest")
            .field("conversation_id", &self.conversation_id)
            .field("user_id", &self.user_id)
            .field("conversation_tenant_id", &self.conversation_tenant_id)
            .field("tool_tenant_id", &self.tool_tenant_id)
            .field("content_len", &self.content.len())
            .field("origin", &self.origin)
            .field("input_source", &self.input_source)
            .field("turn_id", &self.turn_id)
            .field("has_ambient_context", &self.ambient_context.is_some())
            .field("quote", &self.quote)
            .field("channel_type", &self.channel_type)
            .field("is_direct_message", &self.is_direct_message)
            .field("ambient_group_fallback", &self.ambient_group_fallback)
            .field("command_persistence", &self.command_persistence)
            .field("sender_id", &self.sender_id.map(|_| "[REDACTED]"))
            .field("transport", &self.transport)
            .field("grant", &self.grant)
            .field("caller", &self.caller.as_ref().map(|caller| caller.kind))
            .field("hooks", &self.hooks)
            .finish()
    }
}

/// A slash command's answer, in a shape no surface owns.
///
/// Deliberately the handler's own output rather than a rendered reply: web
/// lays it out as response blocks, a messaging channel as a card or text.
/// Neither re-runs the dispatch.
#[derive(Debug, Clone)]
pub struct CommandTurn {
    /// The command definition's `name:` id (`"coach"`, `"group-status"`),
    /// or `None` when the text was `/`-prefixed but matched nothing.
    pub command_name: Option<String>,
    /// The reply body, already localized by the handler, in inline markdown:
    /// the in-app surfaces parse it as is, and a messaging channel converts it
    /// into canot's rich-text dialect at its egress, so the persisted row and
    /// every delivery read from the same text.
    pub text: String,
    /// [`Self::text`] carries inline markdown a channel renderer must
    /// translate into native formatting. `false` when the body is shown as
    /// typed — the unknown-command reply, and handlers that answered plain.
    pub is_rich_text: bool,
    /// Title labelling [`Self::actions`], when the handler returned a card.
    pub card_title: Option<String>,
    /// Controls the athlete can press.
    pub actions: Vec<TurnAction>,
    /// The conversation the athlete is now on, when the command moved them
    /// — `/reset`, and `/group create` in the app.
    ///
    /// A messaging channel has already had its session repointed by the
    /// handler, so this is the in-app clients' copy of the same fact: the
    /// thread they posted to is not the thread the next turn belongs to.
    /// [`RotatedTo::AthleteAndTurn`] files this turn's own rows there too:
    /// `/group create`'s answer and invite button belong to the group's new
    /// chat (carnet#1186), and a guided walk typed in a coach's thread about
    /// one athlete runs in their Home (carnet#2048), while `/reset` leaves
    /// its rows in the thread it archives.
    pub rotated_to: Option<RotatedTo>,
    /// The divider of the topic the command opened in the athlete's personal
    /// thread, where `/reset` divides the thread instead of rotating it
    /// (carnet#840). The athlete stays on the thread; the in-app clients
    /// re-read it to draw the divider.
    pub opened_topic: Option<String>,
    /// The transcript rows this turn wrote, when the surface's
    /// [`CommandPersistence`] covered the command and the write succeeded.
    /// `None` is a turn the transcript does not hold: a private reply in a
    /// shared room, or a write that failed after the answer was produced —
    /// the answer is still delivered, and the failure is logged.
    pub persisted: Option<PersistedCommandReply>,
    /// The opening the agent posted because this command bound it into the
    /// thread (carnet#735) — `/agent add`, or `/group create` adopting the
    /// thread. Written after the command's own rows, so a surface delivers it
    /// after the reply.
    ///
    /// On a rotation it is the first row of [`Self::rotated_to`], not of the
    /// thread the command was typed in: `/reset` lands the athlete on a fresh
    /// thread bound to the same agent, and the agent opens it (carnet#750).
    pub welcome: Option<PostedWelcome>,
}

/// How one call to [`execute`] ended.
#[derive(Debug)]
pub enum ServedTurn {
    /// The pipeline ran and produced a reply.
    Pipeline(Box<TurnEnvelope>),
    /// A slash command answered. No model call and no token spend — a
    /// command's output is account state, not coaching — but the turn is
    /// history like any other: it is written to the transcript under the
    /// surface's [`CommandPersistence`] and kept out of every later prompt.
    Command {
        /// The handler's answer.
        command: Box<CommandTurn>,
        /// Where the athlete stood against their caps when the command ran.
        /// A command spends no budget, but it is as good a moment as any to
        /// tell them the budget is nearly spent.
        quota: QuotaState,
    },
}

/// Identifiers a slash command is dispatched against.
///
/// Separate from [`TurnRequest`] because the messaging ingress answers a
/// command before a coaching turn exists at all: the athlete's `/logout`
/// never becomes a conversation turn, so it arrives here without one.
pub struct SlashRequest<'a> {
    /// Authenticated athlete.
    pub user_id: Uuid,
    /// The athlete's own tenant — the scope their account data resolves in.
    pub tenant_id: TenantId,
    /// Conversation the command was typed in.
    pub conversation_id: &'a str,
    /// Tenant that owns [`Self::conversation_id`]'s row.
    pub conversation_tenant_id: TenantId,
    /// Canonical channel identifier for analytics and the command context.
    pub channel_type: &'a str,
    /// Locale every string the handler returns is written in.
    pub locale: &'a str,
    /// `true` when the athlete is alone with the agent.
    pub is_direct_message: bool,
    /// See [`TurnRequest::ambient_group_fallback`].
    pub ambient_group_fallback: bool,
    /// Which command turns this surface writes to the transcript.
    pub persistence: CommandPersistence,
    /// Channel-native sender id for commands that unlink a channel.
    pub sender_id: Option<&'a str>,
    /// The raw text the athlete typed.
    pub text: &'a str,
    /// How the athlete produced [`Self::text`]. A command a tapped suggestion
    /// stood for ([`InputSource::UseCase`], [`InputSource::NextStep`]) ends
    /// its reply teaching the athlete to type it next time (carnet#830).
    pub input_source: InputSource,
    /// Who the text came from. A command the platform composed never takes an
    /// archived thread's quota slot back; the athlete's may — the same rule
    /// [`execute`] applies to a coaching turn.
    pub origin: TurnOrigin,
    /// See [`TurnRequest::transport`].
    pub transport: Transport,
    /// The chat surface the command was typed on, reported with the starters
    /// of an agent welcome the command posts.
    pub surface: SurfaceId,
    /// Whether that surface draws a welcome's starters as buttons. See
    /// [`WelcomeTarget::renders_buttons`](crate::agent_welcome::WelcomeTarget::renders_buttons).
    pub renders_buttons: bool,
}

// The typed command line carries invite codes and single-use confirm tokens,
// and the sender is a phone number on some channels: neither prints.
impl fmt::Debug for SlashRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlashRequest")
            .field("user_id", &self.user_id)
            .field("tenant_id", &self.tenant_id)
            .field("conversation_id", &self.conversation_id)
            .field("conversation_tenant_id", &self.conversation_tenant_id)
            .field("channel_type", &self.channel_type)
            .field("locale", &self.locale)
            .field("is_direct_message", &self.is_direct_message)
            .field("ambient_group_fallback", &self.ambient_group_fallback)
            .field("persistence", &self.persistence)
            .field("sender_id", &self.sender_id.map(|_| "[REDACTED]"))
            .field("text_len", &self.text.len())
            .field("input_source", &self.input_source)
            .field("origin", &self.origin)
            .field("transport", &self.transport)
            .field("surface", &self.surface)
            .field("renders_buttons", &self.renders_buttons)
            .finish()
    }
}

/// Run one chat turn.
///
/// The ladder, in order: measure the athlete's standing against their usage
/// caps and refuse a hard breach; hand back a caller-served request; answer a
/// slash command; refuse a turn whose monthly replies are spent; bring an
/// archived conversation back under the `max_active_conversations` cap, or
/// refuse the turn; resolve the turn's locale from the athlete's own words;
/// resolve the tenant's own model key; run the pipeline; record the usage the
/// next turn's check will read.
///
/// # Errors
///
/// Returns [`pierre_core::errors::AppError::quota_exceeded`] when a usage cap
/// refuses the turn — the conversation cap included, when the turn would
/// reactivate an archived thread at it — whatever the slash handler returned
/// when a command fails, and whatever the pipeline returned otherwise.
///
/// The whole turn runs under one `chat.turn` span naming the tenant, user,
/// conversation and turn, so every log line and child span beneath it — the
/// pipeline's stages, each `llm.request`, each tool call — is attributable to
/// them. The agent and group are recorded once the conversation resolves them.
#[tracing::instrument(
    name = "chat.turn",
    skip_all,
    fields(
        turn_id = %request.turn_id,
        channel = profile.surface.as_str(),
        conversation_id = %request.conversation_id,
        tenant_id = %request.conversation_tenant_id,
        user_id = %request.user_id,
        agent_id = Empty,
        group_id = Empty,
    )
)]
pub async fn execute(
    ctx: &ChatPipelineContext,
    request: TurnRequest<'_>,
    profile: &SurfaceProfile,
) -> AppResult<ServedTurn> {
    // A turn an outside caller drove is one row of the athlete's feed.
    let outside = OutsideTurn::of(&request);
    // Everything the turn reads serves the transport its surface declared, and
    // accumulates into the turn's own provenance: every row the turn writes is
    // stamped with what it served so far (carnet#769). Facts the platform put
    // in the prompt start it with what they were read under.
    let served = tracked_turn(ctx, request, profile).await;
    if let Some(turn) = outside {
        turn.record(ctx, &served).await;
    }
    served
}

/// Whether `request` is served to a caller outside Dravr's own surfaces,
/// which the agent's memory never reaches (carnet#1966).
///
/// The transport says so for an API key, an MCP client and an A2A agent. A
/// third-party OAuth app's token reaches the chat route as a session does and
/// is served over the app's transport, so there its credential says so. The
/// match is exhaustive: a credential kind added later must be classified.
fn served_outside(request: &TurnRequest<'_>) -> bool {
    let outside_credential = request
        .caller
        .as_ref()
        .is_some_and(|caller| match caller.kind {
            CredentialKind::OAuthGrant
            | CredentialKind::ApiKey
            | CredentialKind::McpToken
            | CredentialKind::A2aClientCredentials => true,
            CredentialKind::FirstPartySession | CredentialKind::ChannelLink => false,
        });
    outside_credential || !request.transport.is_first_party()
}

async fn execute_turn(
    ctx: &ChatPipelineContext,
    mut request: TurnRequest<'_>,
    profile: &SurfaceProfile,
) -> AppResult<ServedTurn> {
    let user_id_str = request.user_id.to_string();

    // The conversation names the agent that answers in it, which the per-agent
    // cap is keyed on and a tapped starter resolves against. A missing row is
    // fine — the athlete may be opening a new conversation — so a lookup
    // failure narrows the scope rather than refusing the turn.
    let conversation = ctx
        .repos
        .chat
        .get_conversation(
            &request.conversation_id,
            &user_id_str,
            request.conversation_tenant_id,
        )
        .await
        .ok()
        .flatten();
    let agent_id = answering_agent_id(
        ctx,
        conversation.as_ref(),
        &user_id_str,
        request.conversation_tenant_id,
    )
    .await;
    // Named now so a turn that ends before the pipeline — a refused cap, a
    // slash command — still names its agent; the pipeline re-records the one
    // a `@handle` mention routes the turn to.
    record_turn_span_context(
        agent_id.as_deref(),
        conversation
            .as_ref()
            .and_then(|conv| conv.group_id.as_deref()),
    );
    read_in_the_room(ctx, conversation.as_ref(), request.user_id).await;

    let quota = check_pre_chat_quotas_scoped(
        ctx,
        request.tool_tenant_id,
        request.user_id,
        &PreChatScope {
            conversation_id: Some(request.conversation_id.as_str()),
            agent_id: agent_id.as_deref(),
            // A platform turn spends none of the athlete's tool calls, and the
            // emergency redirect is answered whatever is left (carnet#1062).
            draws_tool_calls: request.origin.charges_athlete_quota()
                && !reports_an_emergency(ctx, &request.content),
        },
    )
    .await?;

    // A tapped suggestion arrives as its postback. Resolved here, before the
    // ladder reads the text, so everything after — the command dispatch, the
    // persisted user row, the athlete's bubble — sees the words it stands for
    // (carnet#828).
    let steps_after = match Box::pin(resolve_suggestion_tap(
        ctx,
        &mut request,
        conversation.as_ref(),
        agent_id.as_deref(),
        profile,
    ))
    .await?
    {
        TapOutcome::Proceed { steps_after } => steps_after,
        TapOutcome::Answered(notice) => {
            let quota = settle_quota_notice(
                ctx.repos.usage_counters.as_ref(),
                request.tool_tenant_id,
                &user_id_str,
                quota,
            )
            .await;
            return Ok(ServedTurn::Command {
                command: notice,
                quota,
            });
        }
    };

    if let Some(command) = dispatch_slash(
        ctx,
        &SlashRequest {
            user_id: request.user_id,
            tenant_id: request.tool_tenant_id,
            conversation_id: &request.conversation_id,
            conversation_tenant_id: request.conversation_tenant_id,
            channel_type: request.channel_type,
            locale: &profile.locale,
            is_direct_message: request.is_direct_message,
            ambient_group_fallback: request.ambient_group_fallback,
            persistence: request.command_persistence,
            sender_id: request.sender_id,
            text: &request.content,
            input_source: request.input_source,
            origin: request.origin,
            transport: request.transport,
            surface: profile.surface,
            renders_buttons: profile.render.blocks.action_buttons,
        },
    )
    .await?
    {
        // A command answered, so the notice has somewhere to ride. It spends
        // no budget, but it is as good a moment as any to tell the athlete
        // theirs is nearly gone (registre#260).
        let quota = settle_quota_notice(
            ctx.repos.usage_counters.as_ref(),
            request.tool_tenant_id,
            &user_id_str,
            quota,
        )
        .await;
        return Ok(ServedTurn::Command {
            command: Box::new(command),
            quota,
        });
    }

    // Not a command, so the turn wants a reply: refused here when the ones it
    // would draw on are spent this month, so `/help` still works (carnet#1062).
    let replies = Box::pin(reply_count::admit_into_thread(
        ctx,
        &request,
        conversation.as_ref(),
    ))
    .await?;

    let mut ctx_for_turn = ctx.clone();
    let byo_provider =
        byo_provider::resolve_byo_chat_provider(ctx, request.tool_tenant_id, request.user_id).await;
    let usage = Box::pin(usage_charge::turn_usage(
        ctx,
        &request,
        conversation.as_ref(),
        byo_provider.is_some(),
    ))
    .await;
    if let Some(provider) = byo_provider {
        ctx_for_turn.chat_provider = Some(provider);
    }

    // The athlete's current message decides the turn's language, over their
    // stored preference: the reply answers in the language of the question
    // (carnet#825), and every platform string this turn renders has to match
    // it. When no local detector can tell, the turn's own provider is asked,
    // and that call writes its own `llm_usage` row on the turn, under the
    // athlete's tenant like every other.
    let classifier_provider = chat_provider_from_resources_arc(
        ctx_for_turn.chat_provider.as_ref(),
        ctx_for_turn.llm_provider.as_ref(),
    )
    .ok();
    let classification_recorder: Arc<dyn LlmCallRecorder> = Arc::new(UsageRepoCallRecorder::new(
        usage_sink(ctx),
        request.tool_tenant_id.to_string(),
        user_id_str.clone(),
        Some(request.conversation_id.clone()),
        request.turn_id,
        LlmStage::LanguageClassification.call_type(),
        usage,
    ));
    let classification_prompt = ctx.prompt_registry.language_classification_prompt();
    let classifier = classifier_provider
        .as_deref()
        .map(|provider| LocaleClassifier {
            provider,
            prompt: &classification_prompt,
            recorder: Some(&classification_recorder),
        });
    let profile = SurfaceProfile {
        locale: resolve_turn_locale(classifier, &request.content, &profile.locale).await,
        ..profile.clone()
    };

    // `@handle` hands this one turn to an installed agent. Resolved here, on
    // the ladder every surface climbs, so a Telegram mention and a web mention
    // route identically and no client has to know the grammar. A slash command
    // never reaches this point, which is what keeps `/agent add @handle` a
    // command argument rather than a mention. Installs live in the athlete's
    // own tenant, so that is where the handle resolves.
    let mentioned_agent = resolve_agent_mention(
        ctx.repos.agents.as_ref(),
        &request.content,
        request.user_id,
        request.tool_tenant_id,
    )
    .await;

    // Kept beside the turn's own copy: a stopped turn is described from here,
    // after its future — and the input it owned — has been dropped.
    let admitted_quota = quota.clone();
    let turn_user_id = user_id_str.clone();
    // Taken here, while the turn's request is whole: the learning job it
    // spawns runs outside the turn's transport scope.
    let outside = served_outside(&request);
    let turn_input = TurnInput {
        conversation_id: request.conversation_id.clone(),
        user_id: user_id_str,
        conversation_tenant_id: request.conversation_tenant_id,
        tool_tenant_id: request.tool_tenant_id,
        is_direct_message: request.is_direct_message,
        content: request.content.clone(),
        origin: request.origin,
        input_source: request.input_source,
        turn_id: request.turn_id,
        ambient_context: request.ambient_context,
        quote: request.quote,
        quota,
        mentioned_agent: mentioned_agent.map(Box::new),
        steps_after,
        grant: request.grant.clone(),
        // Read once, so the turn's catalogue and its calls agree (carnet#1511).
        role: CallerRole::resolve(&ctx.repos, request.user_id).await,
        served_outside: outside,
        usage,
        replies,
    };

    // Every tool the turn dispatches renders in the language the turn
    // resolved, not the profile's stored one: the activity list ships beside
    // the reply and must read in the same language.
    let run = localized_run(&ctx_for_turn, turn_input, &profile, &request.hooks);
    let envelope = match request.hooks.stop.as_ref().filter(|stop| stop.watches()) {
        None => run.await?,
        Some(stop) => {
            let scope = StopScope {
                ctx,
                profile: &profile,
                conversation_id: &request.conversation_id,
                user_id: &turn_user_id,
                tenant_id: request.conversation_tenant_id,
                tool_tenant_id: request.tool_tenant_id,
                turn_id: request.turn_id,
                quota: &admitted_quota,
            };
            tokio::select! {
                // Biased: a turn that finished in the same poll as its stop
                // is the truthful answer. Pinned to the heap — `select!` holds
                // every branch inline, and the turn is far too large for that.
                biased;
                served = Box::pin(run) => served?,
                // The athlete stopped the turn. Its future is dropped with
                // whatever it was drafting; the envelope carries the notice,
                // and the accounting below runs as for any served turn — a
                // stopped turn spent a message and whatever its finished
                // model calls cost.
                stopped = stop.stopped(&scope) => stopped?,
            }
        }
    };

    // Only a turn the athlete sent spends their allowance (carnet#2083).
    if request.origin.charges_athlete_quota() {
        usage_charge::charge_athlete_turn(
            ctx,
            &usage_charge::AthleteTurnCharge {
                tenant_id: request.tool_tenant_id,
                user_id: request.user_id,
                conversation_id: &request.conversation_id,
                turn_id: request.turn_id,
                content: &request.content,
                agent_id: agent_id.as_deref(),
            },
            &envelope,
            &profile,
        )
        .await;
    }

    Ok(ServedTurn::Pipeline(Box::new(envelope)))
}

/// Try to answer `request.text` as a slash command, typed as one or asked for
/// in plain words ([`plain_words`]).
///
/// `Ok(None)` means the text was not a command and the caller should run a
/// coaching turn (or, at a messaging ingress, persist the message and
/// dispatch one). Every chat surface reaches
/// [`pierre_commands::dispatch::try_dispatch`] through here, so a command
/// behaves the same wherever it is typed and the channel-specific work is
/// confined to rendering what comes back.
///
/// A host with no command catalog configured — a test context that skips
/// `commands/` — resolves every text to `Ok(None)`, so the turn falls through
/// to the agent rather than failing.
///
/// An answered command is then written to the transcript under
/// `request.persistence` — the `/…` line and the reply, both stamped so they
/// never replay into a prompt. The write is best-effort: a reply that was
/// produced is delivered even when the rows could not land, and the failure
/// is logged rather than turned into an error the athlete reads as "the
/// command failed".
///
/// # Errors
///
/// Returns whatever the command handler returned when it fails.
pub async fn dispatch_slash(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
) -> AppResult<Option<CommandTurn>> {
    // What the command reads accumulates into a provenance of its own, as a
    // turn's does, so the reply it stores is stamped with the members it
    // read on every surface, a messaging one that runs no turn included
    // (carnet#1422). Inside a turn, the turn's provenance receives them too.
    Box::pin(ai_scope::tracking(
        ai_scope::Provenance::new(),
        dispatch_slash_tracked(ctx, request),
    ))
    .await
}

/// The command `request` runs: its own text when that is a slash command, or
/// the one its plain words ask for (carnet#2208).
///
/// Plain words count only from an athlete alone with their agent on one of
/// Dravr's surfaces, since a room's "help" may be meant for the room.
fn command_text<'a>(request: &SlashRequest<'a>) -> Option<&'a str> {
    if request.text.trim_start().starts_with('/') {
        return Some(request.text);
    }
    if !request.is_direct_message || !request.transport.is_first_party() {
        return None;
    }
    plain_words::command_for(request.text)
}

async fn dispatch_slash_tracked(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
) -> AppResult<Option<CommandTurn>> {
    let Some(text) = command_text(request) else {
        return Ok(None);
    };
    let (Some(command_registry), Some(handler_registry)) = (
        ctx.command_registry.as_ref(),
        ctx.command_handler_registry.as_ref(),
    ) else {
        debug!("command catalog not configured; treating slash text as a coaching turn");
        return Ok(None);
    };

    let user_id = request.user_id.to_string();
    let agent_before = answering_before(ctx, request, &user_id).await;
    // A command's replies and walk prompts are model input like a turn's, so
    // its reads are reads for a model (carnet#723), served over the transport
    // its surface declared (carnet#724), under the athlete's AI consents
    // (carnet#726).
    let outcome = Box::pin(ai_scope::serve_over(
        request.transport,
        ai_scope::for_model(under_ai_consent(
            &ctx.repos,
            request.tenant_id.as_uuid(),
            request.user_id,
            try_dispatch(DispatchRequest {
                ctx: &ctx.command_ctx,
                command_registry,
                command_handler_registry: handler_registry,
                user_id: request.user_id,
                tenant_id: request.tenant_id,
                channel_type: request.channel_type,
                locale: request.locale,
                is_direct_message: request.is_direct_message,
                ambient_group_fallback: request.ambient_group_fallback,
                conversation_id: Some(request.conversation_id),
                conversation_tenant_id: request.conversation_tenant_id,
                sender_id: request.sender_id,
                text,
                tool_runtime: &ctx.tool_runtime,
                origin: request.origin,
            }),
        )),
    ))
    .await?;

    let Some(mut command) = command_turn(outcome, request.channel_type) else {
        return Ok(None);
    };
    teach_tapped_command(ctx, request, &mut command);
    offer_command_steps(ctx, request, &user_id, &mut command).await;
    persist_if_covered(ctx, request, &mut command).await;
    command.welcome = match command.rotated_to.as_ref().map(RotatedTo::conversation_id) {
        // A thread the command just forged held no agent before it existed.
        Some(fresh) => welcome_if_bound(ctx, request, &user_id, fresh, None).await,
        // A topic the command just opened is a fresh start the same way: its
        // agent opens it, as it would a new thread (carnet#840).
        None if command.opened_topic.is_some() => {
            welcome_if_bound(ctx, request, &user_id, request.conversation_id, None).await
        }
        None => match agent_before {
            Some(before) => {
                welcome_if_bound(
                    ctx,
                    request,
                    &user_id,
                    request.conversation_id,
                    before.as_deref(),
                )
                .await
            }
            None => None,
        },
    };
    Ok(Some(command))
}

/// End a command a tapped suggestion stood for with one quiet line naming
/// it, so an athlete who only ever taps learns they could have typed it
/// (carnet#830).
///
/// The command is the text that ran — the catalogue entry's own `command:`.
/// A typed command teaches nothing: the athlete already knows it. Nor does
/// one that matched no command, which is not one to type again.
fn teach_tapped_command(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    command: &mut CommandTurn,
) {
    teach(
        &ctx.messaging_strings_registry,
        request.input_source,
        request.locale,
        request.text,
        command,
    );
}

/// [`teach_tapped_command`]'s rule, over the strings it renders the line
/// from: `text` ran as `command` after the athlete produced it as `source`.
fn teach(
    strings: &MessagingStringsRegistry,
    source: InputSource,
    locale: &str,
    text: &str,
    command: &mut CommandTurn,
) {
    if !matches!(source, InputSource::UseCase | InputSource::NextStep)
        || command.command_name.is_none()
    {
        return;
    }
    let line = strings.render(KEY_USE_CASES_NEXT_TIME, locale, &[text.trim()]);
    if line.trim().is_empty() {
        return;
    }
    if !command.text.trim().is_empty() {
        command.text.push_str("\n\n");
    }
    command.text.push_str(&line);
}

/// Give a command's reply the next steps the transition table names for it
/// ([`StepsAfter::for_command`]), picked from the athlete's state.
///
/// None when the reply already carries controls of its own (`/help`'s
/// shortcuts, `/agent`'s and `/discover`'s cards), in a shared room — the
/// steps are one athlete's state — when the command moved the athlete to
/// another thread, or when a guided walk now owns this one: the command
/// started it, and its reply is the walk's first question, which the athlete
/// answers in their own words. Read over the transport the command was served
/// on, so a step never leads to an answer this surface cannot ground.
async fn offer_command_steps(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    user_id: &str,
    command: &mut CommandTurn,
) {
    let Some(after) = command
        .command_name
        .as_deref()
        .and_then(StepsAfter::for_command)
    else {
        return;
    };
    if !command.actions.is_empty()
        || !request.is_direct_message
        || command.rotated_to.is_some()
        || command.opened_topic.is_some()
        || walk_owns_thread(ctx, request, user_id).await
    {
        return;
    }
    let steps = Box::pin(ai_scope::serve_over(
        request.transport,
        NextSteps::after(
            &ctx.repos,
            &ctx.messaging_strings_registry,
            after,
            &StepsFor {
                user_id: request.user_id,
                tenant_id: request.tenant_id,
                locale: request.locale,
                ran: Some(request.text),
            },
        ),
    ))
    .await;
    steps.report_shown(user_id, request.conversation_tenant_id, request.surface);
    command.actions = steps.into_actions();
}

/// Whether a guided walk owns the thread the command was typed in. A thread
/// that cannot be read is treated as owned, so no step competes with a walk
/// nobody could rule out.
async fn walk_owns_thread(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    user_id: &str,
) -> bool {
    match ctx
        .repos
        .chat
        .get_conversation(
            request.conversation_id,
            user_id,
            request.conversation_tenant_id,
        )
        .await
    {
        Ok(conversation) => conversation.is_some_and(|conversation| {
            OnboardingState::from_column(conversation.onboarding_state.as_deref()).is_some()
        }),
        Err(e) => {
            warn!(error = %e, conversation_id = %request.conversation_id, "thread unreadable after the command; its reply offers no next step");
            true
        }
    }
}

/// Shape a dispatch outcome as a command turn; `None` when the text was not a
/// command at all.
fn command_turn(outcome: DispatchOutcome, channel_type: &str) -> Option<CommandTurn> {
    match outcome {
        DispatchOutcome::NotACommand => None,
        DispatchOutcome::UnknownCommand { body } => Some(CommandTurn {
            command_name: None,
            text: body,
            is_rich_text: false,
            card_title: None,
            actions: Vec::new(),
            rotated_to: None,
            opened_topic: None,
            persisted: None,
            welcome: None,
        }),
        DispatchOutcome::Executed {
            command_name,
            response,
            rotated_to,
            opened_topic,
        } => {
            info!(
                command = %command_name,
                channel = %channel_type,
                "Slash command executed"
            );
            let card_title = if response.is_card() {
                response.card_title.clone()
            } else {
                None
            };
            let actions = response
                .actions
                .iter()
                .map(|action| TurnAction {
                    label: action.label.clone(),
                    kind: ActionKind::from_wire(&action.action_type),
                    value: action.value.clone(),
                })
                .collect();
            Some(CommandTurn {
                command_name: Some(command_name),
                text: response.text,
                is_rich_text: response.is_rich_text,
                card_title,
                actions,
                rotated_to,
                opened_topic,
                persisted: None,
                welcome: None,
            })
        }
    }
}

/// Write the turn to the transcript when the surface's policy covers it.
///
/// Best-effort: the reply is already produced and owed to the athlete, so a
/// write that fails is logged and the turn goes out unpersisted.
///
/// A room-visible command turn in a shared messaging room is also fanned out
/// to the group's shared transcript: the reply was posted to the room, so the
/// room's history — the ambient block a later turn reads — carries it, and a
/// agent can discuss the plan an athlete just shared. The in-app surfaces
/// persist every command turn into the caller's own conversation and fan
/// nothing out, exactly as before.
async fn persist_if_covered(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    command: &mut CommandTurn,
) {
    if !request
        .persistence
        .persists(command.command_name.as_deref())
    {
        return;
    }
    let persisted = match persist_command_turn(ctx.repos.chat.as_ref(), request, command).await {
        Ok(persisted) => persisted,
        Err(e) => {
            warn!(
                error = %e,
                conversation_id = %request.conversation_id,
                command = ?command.command_name,
                "command reply could not be written to the transcript; delivering it unpersisted"
            );
            return;
        }
    };
    if request.persistence == CommandPersistence::RoomVisibleOnly
        && is_room_visible(command.command_name.as_deref())
    {
        fan_out_room_visible_turn(ctx, request, &persisted).await;
    }
    command.persisted = Some(persisted);
}

/// Append both rows of a room-visible command turn to the group's shared
/// transcript — the `/…` line as the member, the reply as the agent — when
/// the conversation is group-bound. Best-effort like the rows themselves: a
/// failed append is logged, never turned into a failed command.
async fn fan_out_room_visible_turn(
    ctx: &ChatPipelineContext,
    request: &SlashRequest<'_>,
    persisted: &PersistedCommandReply,
) {
    let user_id = request.user_id.to_string();
    let rows = [
        (TranscriptSpeaker::Member, &persisted.user_message),
        (TranscriptSpeaker::Coach, &persisted.assistant_message),
    ];
    for (speaker, row) in rows {
        if let Err(e) = fan_out_to_group_transcript(
            ctx.repos.groups.as_ref(),
            &persisted.conversation,
            request.conversation_tenant_id,
            &user_id,
            speaker,
            (row, &[]),
        )
        .await
        {
            warn!(
                error = %e,
                conversation_id = %request.conversation_id,
                speaker = ?speaker,
                "room-visible command turn could not reach the group transcript"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(command_name: Option<&str>, text: &str) -> CommandTurn {
        CommandTurn {
            command_name: command_name.map(ToOwned::to_owned),
            text: text.to_owned(),
            is_rich_text: true,
            card_title: None,
            actions: Vec::new(),
            rotated_to: None,
            opened_topic: None,
            persisted: None,
            welcome: None,
        }
    }

    /// The line's words are contremaitre's; a template is installed here so
    /// this pins what the platform does with them — names the command that
    /// ran, once, after the reply — whatever the copy says.
    fn strings_with_the_line() -> MessagingStringsRegistry {
        let strings = MessagingStringsRegistry::new();
        strings.update(
            KEY_USE_CASES_NEXT_TIME,
            "en",
            "Next time, type {0}.".to_owned(),
            "test".to_owned(),
        );
        strings
    }

    #[test]
    fn a_tapped_command_ends_on_the_line_naming_it() {
        let strings = strings_with_the_line();
        for source in [InputSource::UseCase, InputSource::NextStep] {
            let mut command = reply(Some("plan"), "Today: endurance ride.");
            teach(&strings, source, "en", " /plan today ", &mut command);
            assert_eq!(
                command.text,
                "Today: endurance ride.\n\nNext time, type /plan today."
            );
        }
    }

    #[test]
    fn a_typed_or_unknown_command_teaches_nothing() {
        let strings = strings_with_the_line();
        for source in [InputSource::Typed, InputSource::Draft, InputSource::Chip] {
            let mut command = reply(Some("status"), "Your account.");
            teach(&strings, source, "en", "/status", &mut command);
            assert_eq!(command.text, "Your account.", "{source:?}");
        }
        let mut unknown = reply(None, "No such command.");
        teach(&strings, InputSource::NextStep, "en", "/nope", &mut unknown);
        assert_eq!(unknown.text, "No such command.");
    }

    #[test]
    fn a_catalogue_without_the_line_leaves_the_reply_as_it_was() {
        let strings = MessagingStringsRegistry::new();
        strings.update(
            KEY_USE_CASES_NEXT_TIME,
            "en",
            String::new(),
            "test".to_owned(),
        );
        let mut command = reply(Some("status"), "Your account.");
        teach(
            &strings,
            InputSource::NextStep,
            "en",
            "/status",
            &mut command,
        );
        assert_eq!(command.text, "Your account.");
    }
}
