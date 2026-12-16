// ABOUTME: Capability profile for one chat surface — what it can render, how much, in what shape
// ABOUTME: Resolved once at the ingress boundary so downstream stages read a capability, never an identity

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Surface profiles describe what a chat surface can *render*, not which
//! product it is.
//!
//! The pipeline stage order never changes across surfaces. What changes is
//! what the surface can put in front of an athlete: markdown or plain text,
//! how many characters survive the transport, whether a workout plan arrives
//! as a card or as prose, whether a chart arrives as pixels or as the
//! sentences around it.
//!
//! Every one of those used to be answered by a single channel-identity
//! boolean read at seven call sites, each asking a *different* question of
//! the same flag. One flag standing in for four unrelated
//! capabilities is why a new capability forks on "is this Telegram?" instead
//! of declaring what it needs. Here each capability is its own field, and a
//! stage reads the field whose question it is actually asking.
//!
//! [`SurfaceId`] survives that split on purpose: it is a telemetry
//! dimension (`channel = …` on every pipeline span), never a decision input.
//! The rule is "zero decisions branch on surface identity", not "zero
//! mentions of the surface".
//!
//! Per-surface behaviour that involves side effects (quota enforcement,
//! usage recording) is expressed via the hook traits in [`super::hooks`],
//! not here.

use crate::envelope::ReplyBlockKind;

/// Tool-loop iteration budget for a messaging turn.
///
/// Capped outright, to bound how long someone waits in a chat app, rather than
/// resolved from agent/admin configuration the way an in-app turn is. No
/// delivery timeout sets the number: the turn runs on its own request, outside
/// the channel's webhook.
const MESSAGING_MAX_TOOL_ITERATIONS: usize = 5;

/// Identifier for the surface a turn originated from.
///
/// Telemetry only. Every pipeline span carries it as the `channel` field, and
/// the auth-recovery link-token mint stamps it so an admin can tell which
/// surface a reconnect came from. No pipeline decision reads it — decisions
/// read [`RenderCapabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceId {
    /// Web browser chat (`frontend/`).
    Web,
    /// Native iOS app chat (the app in `dravr-ai/dravr-ios`, which sends
    /// `X-Client-Platform: mobile`).
    ///
    /// Split from [`Self::Web`] because one identity for two clients is
    /// exactly what makes a client-specific gap invisible: a coverage
    /// catalogue keyed on the surface cannot assert the mobile row, and a
    /// capability only one of them has has nowhere to be declared. Both
    /// resolve [`in_app_capabilities`], which forks on one capability only,
    /// the AI consent switch the phone app does not draw yet (carnet#1955):
    /// two rows that differ where they differ, rather than one row assuming
    /// they never do.
    Mobile,
    /// Telegram bot via webhook.
    Telegram,
    /// `WhatsApp` bot via Meta Business Cloud API webhook.
    WhatsApp,
    /// Discord bot via Gateway WebSocket or webhook.
    Discord,
    /// Slack bot via Events API webhook.
    Slack,
    /// Facebook Messenger bot via Meta Graph API webhook.
    Messenger,
    /// An external agent speaking A2A for the athlete: a text skill's turn.
    A2a,
}

impl SurfaceId {
    /// Every surface that lays a reply out for an athlete.
    ///
    /// The capability catalogue enumerates this: a row per surface, so a
    /// reader can see what each one renders side by side instead of inferring
    /// it from whichever one they happen to be looking at. [`Self::A2a`] is not
    /// one: its reply is read by an agent, and no client generates from it.
    pub const ALL: [Self; 7] = [
        Self::Web,
        Self::Mobile,
        Self::Telegram,
        Self::WhatsApp,
        Self::Discord,
        Self::Slack,
        Self::Messenger,
    ];

    /// Short string identifier used as the `channel` span/log dimension.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web_chat",
            Self::Mobile => "mobile_chat",
            Self::Telegram => "telegram",
            Self::WhatsApp => "whatsapp",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Messenger => "messenger",
            Self::A2a => "a2a",
        }
    }

    /// The wire word of the channel, as `chat_messages.channel_type` stores it
    /// on every row a turn on this surface writes: the in-app clients' own
    /// words (`web`, `mobile`) and each messaging channel's name. A thread the
    /// app and a messaging DM share (carnet#840) tags its rows from it.
    #[must_use]
    pub const fn wire_channel(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Mobile => "mobile",
            Self::Telegram => "telegram",
            Self::WhatsApp => "whatsapp",
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Messenger => "messenger",
            Self::A2a => "a2a",
        }
    }

    /// The `call_type` stamped on this surface's per-call `llm_usage` rows.
    #[must_use]
    pub const fn call_type(self) -> &'static str {
        match self {
            Self::Web | Self::Mobile => "chat",
            Self::Telegram | Self::WhatsApp | Self::Discord | Self::Slack | Self::Messenger => {
                "messaging"
            }
            // Its own row in `llm_usage`, so what a public agent costs reads
            // apart from what the athlete's own surfaces cost.
            Self::A2a => "a2a",
        }
    }
}

/// How the surface reads the natural-language part of a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProseFormat {
    /// Markdown is parsed and laid out — headings, lists, emphasis, fenced
    /// code all render. The in-app chat client.
    Markdown,
    /// The reply is shown as typed. Markdown syntax reaches the athlete as
    /// literal asterisks and hashes, so the agent is told to write prose.
    PlainText,
}

/// Which structured blocks a surface can lay out beside or instead of prose.
///
/// Each field answers one question that the retired channel-identity boolean
/// used to answer for all of them at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockSupport {
    /// The surface draws a chart/table Scene inline in the transcript from
    /// its spec, at the athlete's own theme and text size.
    pub scene_inline: bool,
    /// The surface fetches and shows a rasterised chart from a URL. What a
    /// messaging channel offers instead of an inline Scene.
    pub scene_raster: bool,
    /// The athlete's stored training plan renders as a card, so a turn that
    /// saved or read one carries the platform's `workout_plan` block. The
    /// model never writes that block; when this is false it is simply not
    /// produced.
    pub workout_plan_card: bool,
    /// `get_activities` output renders as its own "Your Activities" panel
    /// above the agent's analysis. When false the egress must prepend the
    /// list to the reply text or the athlete never sees it.
    pub activity_list_card: bool,
    /// Claim-verification verdicts render as chips attached to the reply
    /// rather than as a prose banner inside it.
    pub verdict_chips: bool,
    /// Actions on a card render as tappable native controls rather than as
    /// `label: value` text lines.
    pub action_buttons: bool,
    /// A provider reconnect prompt renders as a dedicated call-to-action
    /// element rather than as a link in the reply prose.
    pub reconnect_cta: bool,
    /// The reconnect control shows the platform's sentence beside itself.
    /// When false the sentence is folded into the reply prose.
    pub reconnect_sentence: bool,
    /// The envelope notice renders as its own panel beside the plan card.
    /// When false it is folded into the reply prose, so it reaches the
    /// athlete either way (carnet#1495).
    pub envelope_notice_card: bool,
    /// A missing AI consent renders as a switch under the reply, which the
    /// athlete turns on in place (carnet#1968). When false nothing is folded:
    /// the model's note named the settings where it is given.
    pub ai_consent_switch: bool,
}

/// Whether a surface can carry a reply *before* the turn has finished.
///
/// This is a property of the transport, not of the model: it says whether the
/// bytes have somewhere to go early, not whether anything early is produced.
/// A surface with a delta channel is the one the ingress installs a turn sink
/// for, and whether text reaches that sink is the tool loop's own answer
/// (`pierre_tool_runtime::tool_loop_io::ToolLoopParams::streams_text`), asked
/// of whichever tier runs the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressiveSupport {
    /// The reply is delivered once, whole. A messaging webhook sends one
    /// message per turn; there is no partial send to stream into.
    Complete,
    /// The surface reads a frame-delimited body it can render as frames
    /// arrive, so any text delta the turn produces reaches the athlete
    /// immediately.
    DeltaChannel,
}

impl ProgressiveSupport {
    /// Whether the surface can open a partial-delivery channel at all.
    ///
    /// The question the ingress asks before choosing an SSE response over a
    /// single JSON document: the channel is opened on the transport's
    /// capability, independent of whether this particular turn's provider
    /// fills it — the terminal frame rides the same body either way.
    #[must_use]
    pub const fn has_delta_channel(self) -> bool {
        matches!(self, Self::DeltaChannel)
    }
}

/// Everything a surface can put in front of an athlete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderCapabilities {
    /// How the surface reads prose.
    pub prose: ProseFormat,
    /// Hard character ceiling the transport will accept for one *message*.
    ///
    /// Sourced from the canot channel descriptor's `max_message_length` for
    /// messaging surfaces — Telegram 4096, Discord 2000, Slack 40000 — so the
    /// sentence the agent is told and the number the egress packs against
    /// cannot drift apart. An answer longer than this is not cut: the egress
    /// splits it into ordered messages, each inside the ceiling.
    pub max_reply_chars: usize,
    /// Structured blocks the surface lays out.
    pub blocks: BlockSupport,
    /// The surface has a back-channel: an athlete can press a rendered
    /// control and the press reaches the platform.
    pub interactive: bool,
    /// Whether the transport can carry the reply before the turn finishes.
    ///
    /// Not "does this athlete see tokens appear": that answer needs the
    /// provider whose tool loop runs too, which the loop gives itself
    /// (`ToolLoopParams::streams_text` in pierre-tool-runtime).
    pub progressive: ProgressiveSupport,
}

impl RenderCapabilities {
    /// Whether this surface is ever handed a block of `kind`.
    ///
    /// The one place a capability field is turned into an answer about a block
    /// kind. [`crate::build_envelope`] asks it before pushing a block, and the
    /// surface-capability catalogue asks it to fill each surface's `blocks`
    /// column — so what the catalogue advertises and what the egress receives
    /// are the same answer, not two readings of the same fields.
    ///
    /// Prose and notices are unconditional: every surface shows text, and a
    /// quota notice is a fact about the turn that no capability gates.
    #[must_use]
    pub const fn renders(self, kind: ReplyBlockKind) -> bool {
        match kind {
            ReplyBlockKind::Prose | ReplyBlockKind::Notice => true,
            ReplyBlockKind::Scene => self.blocks.scene_inline,
            ReplyBlockKind::SceneImage => self.blocks.scene_raster,
            ReplyBlockKind::WorkoutPlan => self.blocks.workout_plan_card,
            ReplyBlockKind::ActivityList => self.blocks.activity_list_card,
            ReplyBlockKind::Verdicts => self.blocks.verdict_chips,
            ReplyBlockKind::Actions => self.blocks.action_buttons,
            ReplyBlockKind::Reconnect => self.blocks.reconnect_cta,
            ReplyBlockKind::EnvelopeNotice => self.blocks.envelope_notice_card,
            ReplyBlockKind::AiConsent => self.blocks.ai_consent_switch,
        }
    }

    /// Every block kind this surface can be handed, in reply order.
    #[must_use]
    pub fn renderable_blocks(self) -> Vec<ReplyBlockKind> {
        ReplyBlockKind::ALL
            .into_iter()
            .filter(|kind| self.renders(*kind))
            .collect()
    }
}

/// Budget for the multi-turn tool-execution loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnBudget {
    /// Fixed iteration budget regardless of agent or admin config.
    ///
    /// Applies to messaging surfaces, where tight latency budgets and
    /// rate-limit considerations force a hard cap.
    Fixed(usize),
    /// Resolve from (in order) the agent runtime context's
    /// `max_tool_iterations`, the admin config override, then the
    /// compiled-in default.
    ///
    /// Applies to the in-app surface, where long-running analyses on a
    /// browser or app session are acceptable.
    AgentOrAdminDefault,
}

/// What a messaging transport can carry, read from canot's declared channel
/// capabilities at the ingress boundary.
///
/// Held as data rather than looked up here because the canot channel adapters
/// are feature-gated per channel: the composition root in `pierre-server`
/// compiles them in and reads them, this crate consumes the answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessagingTransportCaps {
    /// canot `ChannelCapabilities::max_message_length` — the transport's own ceiling.
    pub max_message_length: usize,
    /// canot `ChannelCapabilities::supports_media` — the channel publishes a media URL
    /// natively instead of degrading it to text.
    pub renders_media_natively: bool,
    /// canot `ChannelCapabilities::supports_cards` — the channel lays out a card with
    /// native controls instead of degrading it to text.
    pub renders_cards_natively: bool,
}

/// What the A2A surface can carry: one whole text reply, of any length.
///
/// The reply is read by an agent rather than laid out for an athlete. It
/// resolves through the messaging shape (plain prose, no cards, a fixed tool
/// budget) because that is the shape of a reply a client cannot render blocks
/// from.
pub const A2A_TRANSPORT: MessagingTransportCaps = MessagingTransportCaps {
    max_message_length: usize::MAX,
    renders_media_natively: false,
    renders_cards_natively: false,
};

/// Everything the boundary knows about a turn's surface before the pipeline
/// runs.
#[derive(Debug, Clone)]
pub struct SurfaceRequest {
    /// Which surface the turn arrived on. Telemetry dimension; also selects
    /// the in-app versus messaging capability shape via [`Self::transport`].
    pub surface: SurfaceId,
    /// BCP-47 short locale, resolved once at the boundary from the turn's own
    /// language signal, the channel link, and the user's stored locale.
    pub locale: String,
    /// The messaging transport behind this surface, or `None` for the in-app
    /// surface, which has no canot channel behind it.
    pub transport: Option<MessagingTransportCaps>,
    /// Live prose contract appended to the system prompt.
    ///
    /// Sourced from contremaitre's `messaging_context` system prompt, which a
    /// contremaitre push reaches production with in about a minute — a
    /// compiled-in constant would need a full platform deploy. Carried through
    /// [`SurfaceProfile::resolve`] verbatim; the only thing added in code is
    /// the hard ceiling sentence, derived from
    /// [`RenderCapabilities::max_reply_chars`].
    pub prose_contract: Option<String>,
}

/// Per-surface configuration for a pipeline invocation.
#[derive(Debug, Clone)]
pub struct SurfaceProfile {
    /// Which surface the turn arrived on. Telemetry only.
    pub surface: SurfaceId,
    /// BCP-47 short locale for every user-facing string this turn renders.
    /// Non-optional: resolution happens once, at the boundary.
    pub locale: String,
    /// What the surface can render.
    pub render: RenderCapabilities,
    /// Tool-loop iteration budget.
    pub budget: TurnBudget,
    /// Prompt suffix appended after all dynamic injections and before canary
    /// hardening: the live contract from [`SurfaceRequest::prose_contract`],
    /// followed by the derived hard-ceiling sentence.
    pub prose_contract: Option<String>,
}

impl SurfaceProfile {
    /// Resolve the profile for one turn.
    ///
    /// The single constructor: every surface, in production and in tests,
    /// arrives at its capabilities through this function, so a capability can
    /// never be true on one code path and false on another.
    #[must_use]
    pub fn resolve(request: &SurfaceRequest) -> Self {
        let (render, budget) = request.transport.map_or_else(
            || {
                (
                    in_app_capabilities(request.surface),
                    TurnBudget::AgentOrAdminDefault,
                )
            },
            |transport| {
                (
                    messaging_capabilities(transport),
                    TurnBudget::Fixed(MESSAGING_MAX_TOOL_ITERATIONS),
                )
            },
        );
        Self {
            surface: request.surface,
            locale: request.locale.clone(),
            render,
            budget,
            prose_contract: request
                .prose_contract
                .as_deref()
                .map(|contract| with_hard_ceiling(contract, render.max_reply_chars)),
        }
    }
}

/// Append the surface's per-message character ceiling to its live prose
/// contract.
///
/// The contract itself stays contremaitre's to write — style, tone, tool
/// manners, the concision target it asks for. What it cannot know is how much
/// one message on this transport holds, because that number differs by an
/// order of magnitude across surfaces (Discord 2000, Telegram 4096, Slack
/// 40000). Stating it here, from the same
/// [`RenderCapabilities::max_reply_chars`] the egress packs against, is what
/// keeps the sentence the model is told and the number the egress uses from
/// drifting: both read one field.
///
/// Left untouched where there is no transport ceiling to name — the in-app
/// surface's reply travels a JSON body to a client that scrolls.
fn with_hard_ceiling(contract: &str, max_reply_chars: usize) -> String {
    if max_reply_chars == usize::MAX {
        return contract.to_owned();
    }
    format!(
        "{contract}\n\nHard limit: this surface delivers at most {max_reply_chars} characters \
per message. A longer answer is split across several messages at sentence boundaries, so \
nothing is lost — but an answer that needs three bubbles is usually one that said too much."
    )
}

/// Capabilities of the in-app chat client (web SPA and the native iOS app).
///
/// [`SurfaceId::Web`] and [`SurfaceId::Mobile`] are separate identities that
/// share this capability set. Both clients render the same reply blocks —
/// markdown prose, inline Scenes from block specs, a workout-plan card, an
/// activity panel — through the same `sendTurn` transport, so the answers are
/// provably the same rather than assumed the same by sharing a variant. When
/// one client gains something the other lacks, the fork lands here, in the
/// capability that differs, and the pipeline keeps reading capabilities.
///
/// The one fork: the AI consent switch under a reply, which only the web app
/// draws (carnet#1968; the phone app's is carnet#1955).
const fn in_app_capabilities(surface: SurfaceId) -> RenderCapabilities {
    RenderCapabilities {
        prose: ProseFormat::Markdown,
        // No transport ceiling: the reply travels the chat API's JSON body to
        // a client that scrolls. The only length rule in force is the admin
        // guardrail, which the guardrails stage applies on top of this.
        max_reply_chars: usize::MAX,
        blocks: BlockSupport {
            scene_inline: true,
            scene_raster: false,
            workout_plan_card: true,
            activity_list_card: true,
            verdict_chips: true,
            action_buttons: true,
            reconnect_cta: true,
            reconnect_sentence: true,
            envelope_notice_card: true,
            ai_consent_switch: matches!(surface, SurfaceId::Web),
        },
        interactive: true,
        // The in-app transport carries frames: the chat route answers an
        // `Accept: text/event-stream` request with an SSE body that both
        // clients read frame by frame. Whether any delta frame precedes the
        // terminal one is the provider's half of the question.
        progressive: ProgressiveSupport::DeltaChannel,
    }
}

/// Capabilities of a messaging surface, derived from what its transport
/// actually does.
///
/// Nothing here is a per-channel table: the three transport answers come from
/// canot, and the rest follow from the shape of a chat message. A channel
/// that gains media support in canot starts receiving charts on the next
/// dependency bump, with no change in this file.
const fn messaging_capabilities(transport: MessagingTransportCaps) -> RenderCapabilities {
    RenderCapabilities {
        // Every supported channel renders its own dialect of rich text (or
        // none), and none of them parse the markdown the agent would write,
        // so the agent is asked for prose and the egress does the shaping.
        prose: ProseFormat::PlainText,
        max_reply_chars: transport.max_message_length,
        blocks: BlockSupport {
            // A chat message has no drawing surface; a chart arrives as a
            // fetched image or as the sentences around it.
            scene_inline: false,
            scene_raster: transport.renders_media_natively,
            // No plan-card renderer: a stripped JSON plan would leave an
            // empty reply, so the agent writes the plan as prose instead.
            workout_plan_card: false,
            // No activity panel either — the egress prepends the list.
            activity_list_card: false,
            verdict_chips: false,
            action_buttons: transport.renders_cards_natively,
            // Every channel carries a reconnect prompt in the reply — as a
            // native button where cards render, as an autolinked line where
            // they do not.
            reconnect_cta: true,
            // The button's card carries the provider and a verb, no sentence.
            reconnect_sentence: false,
            // No panel: the notice is folded into the reply text.
            envelope_notice_card: false,
            // No switch: a chat message cannot carry the athlete's consent,
            // so the model's note links the settings instead.
            ai_consent_switch: false,
        },
        interactive: transport.renders_cards_natively,
        // Webhook delivery is one message per turn; there is no partial send
        // to stream into.
        progressive: ProgressiveSupport::Complete,
    }
}
