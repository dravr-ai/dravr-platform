// ABOUTME: The seam an ACP-managed provider reaches Dravr's own tools through
// ABOUTME: Returns a session guard, because the credential must die with the turn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! How a native-tool-calling provider is handed Dravr's tools.
//!
//! An ACP agent runs its own tool loop in its own subprocess and reaches its
//! caller only over MCP, so the tools it may call have to be published on a
//! listener it can dial. `embacle-tool-host` owns that listener; this seam is
//! how the pipeline asks for a turn-scoped session on it.
//!
//! The return type is a guard, not a config, and that is the whole point.
//! Dropping a [`ToolSession`] revokes its bearer, so a turn that ends —
//! normally, by error, or because the athlete walked away — leaves no live
//! credential an orphaned agent subprocess can still spend on an irreversible
//! action. A seam returning a bare `Vec<McpServerConfig>` would have to leak
//! the session to keep it valid.

use embacle_tool_host::ToolSession;
use pierre_core::models::{ConversationTurnId, TenantId, TurnOrigin};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_tool_runtime::chat_catalogue::SwitchedOff;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::tool_access::CallerRole;

use crate::stages::turn_tools::TurnTools;
use crate::turn::TurnInput;

/// The turn a tool session is opened for: what a [`TurnTools`] is built from,
/// beside the loading the turn chose.
///
/// `budget` is the turn's tool-call ceiling, already resolved by
/// `tool_budget::resolve_max_iterations`. It is passed rather than re-derived
/// so the agent's loop and the platform's own loop are bounded by one number
/// from one resolution.
///
/// `turn_id` is the Guardian turn key for this utterance, the same value the
/// in-process `ReAct` loop binds. The agent's loop runs in another process and
/// reaches the executor from a task outside any tool body, so the task-local
/// inherit cannot supply it; passing it here is what makes the per-turn
/// blast-radius budgets accumulate across the loopback calls of one
/// message instead of resetting on every call.
///
/// `turn_agent_id` is the agent the turn answers as, passed for the same
/// reason: the loopback executor cannot inherit it, and a tool that records
/// authorship must name the agent the athlete was talking to.
///
/// `seat` is [`TurnSeat::Coach`] when the sender coaches the turn's group: the session
/// then withholds and refuses every tool that would read or write the coach's
/// own data (`pierre_tool_runtime::coach_seat`, carnet#742). It is
/// [`TurnSeat::AthleteThread`] in a coach's thread about one athlete, where
/// every tool that would write the coach's own data is withheld and refused
/// (carnet#1070).
///
/// `switched_off` is what an admin switched off for the caller, resolved
/// once for the turn: the session's listing leaves it out, exactly as the
/// turn's declarations and its prompt index do.
#[derive(Debug, Clone, Copy)]
pub struct ToolSessionTurn<'a> {
    /// The caller every tool runs as.
    pub user_id: &'a str,
    /// The tenant the caller's tools run under.
    pub tenant_id: TenantId,
    /// The tenant the turn's conversation row is filed under: what the
    /// session's listing and every call read the turn's room under, as the
    /// in-process executor does.
    pub conversation_tenant_id: TenantId,
    /// The conversation the turn belongs to.
    pub conversation_id: &'a str,
    /// The Guardian turn key for this utterance.
    pub turn_id: ConversationTurnId,
    /// The agent the turn answers as.
    pub turn_agent_id: Option<&'a str>,
    /// The turn's tool-call ceiling.
    pub budget: usize,
    /// Whose data the turn's tools run against.
    pub seat: TurnSeat,
    /// The tools an admin switched off for the caller: the session's
    /// listing leaves them out, as the turn's declarations do.
    pub switched_off: &'a SwitchedOff,
    /// The grant the turn runs under: its executor's, and what the session's
    /// listing is narrowed to.
    pub grant: &'a [OAuthScope],
    /// The role the turn is decided for ([`crate::turn::TurnInput::role`]):
    /// its executor's, and what the session's listing offers by.
    pub role: CallerRole,
    /// Who started the turn ([`crate::turn::TurnInput::origin`]): a turn the
    /// platform started charges none of the session's tool calls to the
    /// athlete's counters (carnet#2083).
    pub origin: TurnOrigin,
}

impl<'a> ToolSessionTurn<'a> {
    /// The turn `input` asks, answered as `turn_agent_id` from `seat` with
    /// `switched_off` left out, bounded to `budget` tool calls.
    pub(crate) fn of_input(
        input: &'a TurnInput,
        turn_agent_id: Option<&'a str>,
        budget: usize,
        seat: TurnSeat,
        switched_off: &'a SwitchedOff,
    ) -> Self {
        Self {
            user_id: &input.user_id,
            tenant_id: input.tool_tenant_id,
            conversation_tenant_id: input.conversation_tenant_id,
            conversation_id: &input.conversation_id,
            // The Guardian turn key the in-process executor binds, so the
            // agent's loopback calls land in this utterance's bucket instead
            // of one bucket each.
            turn_id: input.turn_id,
            turn_agent_id,
            budget,
            seat,
            switched_off,
            grant: &input.grant,
            role: input.role,
            origin: input.origin,
        }
    }
}

/// Opens the turn-scoped tool session an ACP-managed provider calls into.
///
/// Implemented in `pierre-server`, where the tool registry and the host
/// live. Returns `None` when native tool calling is disabled or a session
/// cannot be opened, in which case the turn proceeds with no tools rather than
/// failing — an agent that cannot reach data should say so, not error.
#[async_trait::async_trait]
pub trait McpBridgeProvider: Send + Sync {
    /// Open a session exposing the turn's tool surface to the agent: its
    /// executor built by [`TurnTools::executor`], its listing read from
    /// [`TurnTools::listing`], so the agent lists and calls what the turn
    /// built and nothing the session derives on its own.
    ///
    /// The caller holds the returned guard for exactly as long as the turn may
    /// legitimately call tools.
    async fn open_tool_session(&self, tools: &TurnTools<'_>) -> Option<ToolSession>;
}
