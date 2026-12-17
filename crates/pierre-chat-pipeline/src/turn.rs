// ABOUTME: Turn-level input and output types for the unified chat pipeline
// ABOUTME: TurnInput carries the turn's identifiers, content and pre-turn quota standing
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Turn input and output types for [`super::run`].

use std::collections::BTreeSet;
use std::fmt;

use pierre_core::models::{
    CarriedRead, ConversationTurnId, InputSource, RoomQuote, TenantId, TurnOrigin, UsageAttribution,
};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::TransportPolicy;
use pierre_database::database::{ConversationRecord, MessageRecord};
use pierre_services::reply_allowance::ReplyStanding;
use pierre_tool_runtime::tool_access::CallerRole;

use crate::envelope::QuotaState;
use crate::next_steps::StepsAfter;
use crate::stages::agent_mention::MentionedAgent;

/// Result of persisting a user message and resolving the parent conversation.
pub struct UserMessageResult {
    /// The persisted user message.
    pub message: MessageRecord,
    /// The conversation record (for model / `agent_id` access during dispatch).
    pub conversation: ConversationRecord,
}

// The message is the athlete's own words: only ids and its length print.
impl fmt::Debug for UserMessageResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserMessageResult")
            .field("message_id", &self.message.id)
            .field("message_len", &self.message.content.len())
            .field("conversation_id", &self.conversation.id)
            .finish_non_exhaustive()
    }
}

/// A group room's recent transcript, rendered for the system prompt, with the
/// stamp of the entries it was rendered from (carnet#769).
#[derive(Clone)]
pub struct AmbientContext {
    /// The rendered block.
    pub text: String,
    /// The strictest stamp among the room entries the block quotes: a turn
    /// that reads it derives from them.
    pub transport_policy: TransportPolicy,
    /// Every member read the block quotes: each quoted entry's author other
    /// than the sender, coach and agent replies included, and every read the
    /// entry itself carried, as it was read (carnet#1511 design call 8, call
    /// 19). A turn that reads the block makes them, as it reads a member's
    /// room card.
    pub members: BTreeSet<CarriedRead>,
}

impl fmt::Debug for AmbientContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AmbientContext")
            .field("text_len", &self.text.len())
            .field("transport_policy", &self.transport_policy)
            .field("members", &self.members.len())
            .finish()
    }
}

/// Input to a single pipeline turn.
///
/// `conversation_tenant_id` is used for conversation/message DB lookups.
/// `tool_tenant_id` is used for tool execution (OAuth, activities, etc.).
/// These may differ when a messaging user belongs to a different tenant
/// than the bot that owns the channel webhook.
#[derive(Clone)]
pub struct TurnInput {
    /// Identifier of the conversation the turn is appending to.
    pub conversation_id: String,
    /// User UUID as string.
    pub user_id: String,
    /// Tenant used for conversation and message DB lookups.
    pub conversation_tenant_id: TenantId,
    /// Tenant used for tool execution (OAuth credentials, provider APIs).
    pub tool_tenant_id: TenantId,
    /// The reply's audience: `true` when the athlete is alone with the agent.
    ///
    /// `false` on a shared-room turn — a messaging group, or an in-app thread
    /// bound to a coaching group — where every member reads the reply. A
    /// shared room must never receive a user-scoped link, so the reconnect
    /// re-challenge renders its linkless copy there
    /// ([`crate::stages::auth_recovery`]).
    pub is_direct_message: bool,
    /// Raw user message content.
    pub content: String,
    /// Whether the athlete sent [`Self::content`], or the platform composed it.
    ///
    /// Drives whether the turn writes a `user` row at all; see [`TurnOrigin`].
    pub origin: TurnOrigin,
    /// How the athlete produced [`Self::content`] — typed, a draft, a chip or a
    /// resolved suggestion. Read only by analytics; meaningless on a
    /// [`TurnOrigin::Platform`] turn, which reports itself as `platform`.
    pub input_source: InputSource,
    /// Conversation-turn correlation identifier generated at the inbound
    /// boundary (web chat handler, messaging ingress, CLI entry). Threaded
    /// through every downstream LLM call and the persisted LLM usage row so
    /// per-turn observability can attribute cost/latency/tools to the
    /// originating utterance.
    pub turn_id: ConversationTurnId,
    /// Pre-rendered ambient-context block appended to the system prompt.
    ///
    /// Group messaging turns carry the room's recent speaker-labeled
    /// transcript here (built by the messaging ingress from the shared
    /// `group_transcript_entries` read model, consent-gated per viewer) so
    /// the agent can answer "what do you think of the plan above?" — each
    /// member's `chat_messages` history holds only their own exchanges.
    /// `None` for web chat and DM turns.
    pub ambient_context: Option<AmbientContext>,
    /// An athlete's room words the coach's message quotes, verified by the
    /// surface that received it (carnet#1249). Stored on the message's own
    /// `user` row ([`crate::stages::persistence::persist_user_message`]), from
    /// which every prompt reads it — this turn's and each later one's.
    pub quote: Option<RoomQuote>,
    /// Where the athlete stood against their usage caps when the turn was
    /// admitted.
    ///
    /// Measured by [`crate::turn_service::execute`]'s pre-turn check, which is
    /// also what refuses a hard breach — so the warning the athlete is shown
    /// and the counters that admitted the turn are the same measurement. Rides
    /// the envelope out as a [`crate::ReplyBlock::Notice`].
    pub quota: QuotaState,
    /// The agent the athlete addressed by `@handle` in this message, when one
    /// resolved against their installed agents.
    ///
    /// Governs this turn alone: the persona, tools, playbooks,
    /// canary and attribution all follow it, while the conversation's stored
    /// `agent_id` is never written — the next plain message reverts to the
    /// conversation's own agent. Resolved once by
    /// [`crate::turn_service::execute`] so every surface routes the same way.
    ///
    /// Boxed because it carries the agent's whole runtime context: inline, it
    /// pushed the messaging ingress future past clippy's `large_futures`
    /// budget, and a turn that mentions nobody pays for none of it.
    pub mentioned_agent: Option<Box<MentionedAgent>>,
    /// The transition this turn completes, whose next steps its reply offers
    /// ([`crate::next_steps`]) — the athlete's first tapped workout analysis.
    /// Set by [`crate::turn_service::execute`] when it resolves the tap;
    /// `None` for a turn that ends nothing, which offers no step.
    pub steps_after: Option<StepsAfter>,
    /// The grant the turn runs under ([`crate::turn_service::TurnRequest::grant`]):
    /// what every executor the turn builds is bound to, what its tool offer is
    /// narrowed to, and what decides whether it may write to the athlete's
    /// memory.
    pub grant: Vec<OAuthScope>,
    /// The caller's role the turn is decided for, read once and whole by
    /// [`crate::turn_service::execute`] on every transport: an admin keeps
    /// the coach tools in Dravr's own app too (carnet#1511 call 22). What the
    /// turn's tool offer is built for and what its executors are bound to, so
    /// the two read one value (carnet#1511, plan site 5).
    pub role: CallerRole,
    /// Whether the turn is served to a caller outside Dravr's own surfaces: an
    /// API key, a third-party OAuth app or an A2A agent (carnet#1966).
    ///
    /// Read from the request's transport and credential when the turn is
    /// built, never from the task-local transport: the learning job a turn
    /// spawns runs detached, outside the turn's `serve_over` scope. Such a
    /// turn learns nothing (`may_learn`).
    pub served_outside: bool,
    /// Who every LLM call of the turn is charged to and why (carnet#2025).
    ///
    /// The athlete, the coach's seat or the platform's post, the seat that
    /// pays, and whether the turn runs on the athlete's own key. Settled once
    /// by [`crate::turn_service::execute`], so every row the turn writes, its
    /// side calls' and its learning job's included, says the same.
    pub usage: UsageAttribution,
    /// Whose monthly allowance the turn's reply draws on, and where it stood
    /// when the turn was admitted (carnet#1062). Settled by
    /// [`crate::turn_service::execute`]; the reply's write reads it. `None`
    /// for a turn the platform started, which draws on nobody's. Boxed: every
    /// stage holds the input, and only the write reads this.
    pub replies: Option<Box<ReplyStanding>>,
}

// The athlete's message and the room transcript are athlete text: only the
// message's size and whether a transcript rode along are printed.
impl fmt::Debug for TurnInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnInput")
            .field("conversation_id", &self.conversation_id)
            .field("user_id", &self.user_id)
            .field("conversation_tenant_id", &self.conversation_tenant_id)
            .field("tool_tenant_id", &self.tool_tenant_id)
            .field("is_direct_message", &self.is_direct_message)
            .field("content_len", &self.content.len())
            .field("origin", &self.origin)
            .field("input_source", &self.input_source)
            .field("turn_id", &self.turn_id)
            .field("has_ambient_context", &self.ambient_context.is_some())
            .field("quote", &self.quote)
            .field("quota", &self.quota)
            .field("mentioned_agent", &self.mentioned_agent)
            .field("steps_after", &self.steps_after)
            .field("grant", &self.grant)
            .field("role", &self.role)
            .field("served_outside", &self.served_outside)
            .field("usage", &self.usage)
            .field("replies", &self.replies)
            .finish()
    }
}

impl TurnInput {
    /// The `origin` analytics reports for this turn: how the athlete produced
    /// the message, or `platform` for a prompt the platform composed.
    #[must_use]
    pub(crate) const fn analytics_origin(&self) -> &'static str {
        match self.origin {
            TurnOrigin::Athlete => self.input_source.as_str(),
            TurnOrigin::Platform(_) => "platform",
        }
    }

    /// Whether the turn may write what it learns to the athlete's memory.
    ///
    /// A third party's read-only grant reads the athlete's data; it never
    /// teaches the coach something the athlete's own turns would then trust.
    /// A turn served outside Dravr's own surfaces learns nothing whatever its
    /// grant: the agent's memory is first-party only, its writes as its reads
    /// (carnet#1966), so it extracts no fact and captures no pending advice.
    #[must_use]
    pub(crate) fn may_learn(&self) -> bool {
        !self.served_outside && self.grant.contains(&OAuthScope::FitnessWrite)
    }

    /// The agent this turn answers as: the mentioned agent when the athlete
    /// named one, otherwise the agent the conversation is bound to.
    ///
    /// Every per-agent read on the turn path goes through here, so a routed
    /// turn is consistently the mentioned agent's — prompt, memory scopes and
    /// attribution alike — rather than a persona swap on top of another
    /// agent's context.
    #[must_use]
    pub fn turn_agent_id<'a>(&'a self, conv: &'a ConversationRecord) -> Option<&'a str> {
        self.mentioned_agent
            .as_ref()
            .map_or(conv.agent_id.as_deref(), |mention| {
                Some(mention.agent_id.as_str())
            })
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{
        ConversationTurnId, InputSource, TenantId, TurnOrigin, UsageAttribution,
    };
    use pierre_core::permissions::scopes::OAuthScope;
    use pierre_tool_runtime::tool_access::CallerRole;
    use uuid::Uuid;

    use super::TurnInput;
    use crate::envelope::QuotaState;

    fn turn(grant: Vec<OAuthScope>, served_outside: bool) -> TurnInput {
        let tenant = TenantId::from_uuid(Uuid::nil());
        TurnInput {
            origin: TurnOrigin::Athlete,
            input_source: InputSource::Typed,
            conversation_id: "conversation".to_owned(),
            user_id: Uuid::nil().to_string(),
            conversation_tenant_id: tenant,
            tool_tenant_id: tenant,
            is_direct_message: true,
            content: "Hello".to_owned(),
            turn_id: ConversationTurnId::new(),
            ambient_context: None,
            quote: None,
            quota: QuotaState::Ok,
            mentioned_agent: None,
            steps_after: None,
            grant,
            role: CallerRole::default(),
            served_outside,
            usage: UsageAttribution::for_turn(TurnOrigin::Athlete, None, false),
            replies: None,
        }
    }

    /// The athlete's own turn learns; a third party's read-only grant never
    /// teaches the agent, nor does a turn served outside Dravr's own
    /// surfaces, whatever its grant (carnet#1966).
    #[test]
    fn only_a_first_party_turn_under_a_write_grant_learns() {
        assert!(
            turn(OAuthScope::self_grant(), false).may_learn(),
            "bug: the athlete's own turn under a write grant did not learn"
        );
        assert!(
            !turn(OAuthScope::read_only_grant(), false).may_learn(),
            "bug: a read-only grant taught the agent"
        );
        assert!(
            !turn(OAuthScope::self_grant(), true).may_learn(),
            "bug: a turn served outside wrote to the agent's memory"
        );
    }
}
