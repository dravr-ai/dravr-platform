// ABOUTME: One construction of a chat turn's tool surface: its executor, the set it offers, which of those go out loaded
// ABOUTME: The turn's dispatch builds it and hands it to the loopback session a headless agent calls back through
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A chat turn's tool surface, built once.
//!
//! A turn reaches Dravr's tools two ways. The pipeline's own tool loop sends
//! function declarations and dispatches every call through an executor; a
//! runner that takes its tools over MCP (Copilot headless, a CLI runner on a
//! fallback tier) lists and calls them through the loopback session
//! `pierre-server` opens for the turn. [`TurnTools`] is the one value both
//! read: what the executor is bound to, the half of the offered set fixed
//! when the turn starts ([`TurnListing`]), and which declarations go out
//! loaded ([`ToolLoading`]). The dispatch builds it and hands it to the bridge
//! ([`crate::McpBridgeProvider::open_tool_session`]), so the loopback binds its
//! executor and lists its tools from the turn's own value, never from
//! settings of its own.
//!
//! What a listing reads where it is made stays out of it: the transport, who
//! reads what the turn writes, and what the turn has read of other members by
//! then. The declarations read them in the pipeline's task (`ListedAt`); the
//! loopback reads them from its executor on the host task its agent lists
//! from. So does the provenance a call accumulates into: an executor takes the
//! derivation scope it is built in, so a surface built inside a fresh
//! `ai_scope::tracking` scope reads and records only what that scope does.
//!
//! A turn that answers a stored question carries its clean-room writer
//! ([`Self::with_writer`], carnet#2041): both its executors hand a held write
//! to it, and its listing offers the writes it composes. A clean room's own
//! surface ([`Self::inside`]) offers its held write and the reads of no one
//! else, and carries no writer. The turn's offer of `answer_privately`
//! (`with_private_ask`, carnet#2048) is bound the same way: its listing and
//! both its executors read the one value, and share its one call.

use std::sync::Arc;

use pierre_core::transport::Transport;
use pierre_llm::Tool;
use pierre_tool_runtime::chat_catalogue::{self, Offer, OfferedTo, TurnListing, TurnReaders};
use pierre_tool_runtime::clean_room::{CleanRoomCall, HeldWrites, TurnWriter};
use pierre_tool_runtime::coach_seat::MemberReads;
use pierre_tool_runtime::implementations::answer_privately::PrivateAskOffer;
use pierre_tool_runtime::protocol::UniversalExecutor;
use pierre_tool_runtime::runtime::ToolRuntime;

use crate::mcp_bridge::ToolSessionTurn;
use crate::ChatPipelineContext;

use super::tool_dispatch::{self, TurnBinding};

/// Which of a turn's offered tools go out loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolLoading {
    /// Every tool outside `chat_catalogue::LOADED_CORE` goes out deferred: a
    /// provider with on-demand loading receives it but loads it into the
    /// model's context only when the model looks it up by name (carnet#406).
    Deferred,
    /// Every offered tool goes out loaded.
    AllLoaded,
}

impl ToolLoading {
    /// [`Self::Deferred`] where the turn's tool offer defers the tools beyond
    /// the loaded core, [`Self::AllLoaded`] where it does not.
    pub(crate) const fn deferring(defer_tools: bool) -> Self {
        if defer_tools {
            Self::Deferred
        } else {
            Self::AllLoaded
        }
    }

    /// Mark `tools` loaded as this says. Declarations are built loaded, so
    /// [`Self::AllLoaded`] leaves them as they are.
    fn apply(self, tools: &mut Tool) {
        match self {
            Self::Deferred => chat_catalogue::defer_beyond_core(tools),
            Self::AllLoaded => {}
        }
    }
}

/// What the turn's declarations are listed under where they are built: the
/// half of the offered set ([`OfferedTo`]) that is not fixed when the turn
/// starts, less the grant and role the turn itself carries.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListedAt {
    /// The transport the turn is served over (`None` is external, as at
    /// dispatch).
    pub transport: Option<Transport>,
    /// Who reads what the turn writes.
    pub readers: TurnReaders,
    /// What the turn has read of members other than its caller.
    pub member_reads: MemberReads,
}

/// One chat turn's tool surface: the executor its calls run through, the set
/// it offers and which of those go out loaded.
///
/// Built from the turn a tool session is opened for ([`ToolSessionTurn`])
/// and a [`ToolLoading`]. A step that needs the turn's tools under another
/// loading builds a second one from the same turn, and gets the same executor
/// bindings and the same listing rules.
#[derive(Debug, Clone)]
pub struct TurnTools<'turn> {
    turn: ToolSessionTurn<'turn>,
    listing: TurnListing,
    loading: ToolLoading,
    clean_room: SurfaceRoom,
}

/// What a surface's executor does with a write its turn would hold.
#[derive(Debug, Clone, Default)]
enum SurfaceRoom {
    /// Refuse it, as the turn's reads and seat decide.
    #[default]
    Refused,
    /// Hand it to the turn's clean-room writer.
    Writer(TurnWriter),
    /// The surface is a clean room's own: no write is held, and its held
    /// write runs as the call says. `bound` is whether the executor binds the
    /// turn's conversation.
    Inside { call: CleanRoomCall, bound: bool },
}

impl<'turn> TurnTools<'turn> {
    /// The surface of `turn`: the set it may call, its declarations loaded as
    /// `loading` says. Holding the writes its reads would carry, until
    /// [`Self::with_writer`] binds a writer.
    #[must_use]
    pub fn new(turn: ToolSessionTurn<'turn>, loading: ToolLoading) -> Self {
        Self {
            turn,
            listing: TurnListing::new(turn.seat, turn.switched_off.clone()),
            loading,
            clean_room: SurfaceRoom::Refused,
        }
    }

    /// This surface with the turn's clean-room writer, when the turn has one:
    /// its executors hand a held write to it, and its listing offers what the
    /// writer composes (carnet#2041).
    #[must_use]
    pub fn with_writer(mut self, writer: Option<TurnWriter>) -> Self {
        if let Some(writer) = writer {
            self.listing = self.listing.with_held_writes(HeldWrites::Composed);
            self.clean_room = SurfaceRoom::Writer(writer);
        }
        self
    }

    /// This surface with the turn's offer of `answer_privately` (carnet#2048).
    ///
    /// Its listing offers the tool as the offer says, and every executor it
    /// builds is bound to the same offer, so a call is taken exactly where the
    /// tool is listed and the turn makes it once.
    #[must_use]
    pub fn with_private_ask(mut self, offer: Option<PrivateAskOffer>) -> Self {
        self.listing = self.listing.with_private_ask(offer);
        self
    }

    /// This surface as the clean room `call` runs: it offers the held write
    /// and the reads of no one but the person and the write's target, and its
    /// executor binds the turn's conversation only when `bound`.
    #[must_use]
    pub(crate) fn inside(mut self, call: CleanRoomCall, bound: bool) -> Self {
        // A clean room never passes a question on (carnet#2048): whatever offer
        // the surface carried, its listing and executors carry none.
        self.listing = self
            .listing
            .with_private_ask(None)
            .offering(Offer::CleanRoom {
                write: call.held().tool_name.clone(),
            });
        self.clean_room = SurfaceRoom::Inside { call, bound };
        self
    }

    /// The turn the surface serves: the caller its calls run as, under which
    /// tenant, and the tool-call budget a loopback session spends.
    #[must_use]
    pub const fn turn(&self) -> &ToolSessionTurn<'turn> {
        &self.turn
    }

    /// The half of the offered set fixed when the turn starts: what a
    /// loopback session lists from.
    #[must_use]
    pub const fn listing(&self) -> &TurnListing {
        &self.listing
    }

    /// The executor the turn's calls run through over `runtime`: the turn's
    /// grant, role, conversation, Guardian turn key and seat
    /// (`executor_on`), and the agent the turn answers as, so a tool that
    /// records authorship names the agent the athlete was talking to.
    ///
    /// Built where it is called: it inherits the transport, the turn's ask
    /// and locale and the provenance scoped there, and carries them onto
    /// whatever task its calls run on.
    #[must_use]
    pub fn executor(&self, runtime: Arc<dyn ToolRuntime>) -> UniversalExecutor {
        let mut binding = TurnBinding::of_session(&self.turn);
        if matches!(self.clean_room, SurfaceRoom::Inside { bound: false, .. }) {
            binding.unbind_conversation();
        }
        let executor = tool_dispatch::executor_on(runtime, &binding, self.turn.seat)
            // Bound, not inherited: the turn agent's task-local is scoped
            // only around a tool body, and a surface is built outside one.
            .with_turn_agent(self.turn.turn_agent_id.map(ToOwned::to_owned))
            // The offer the listing reads, and its one call (carnet#2048).
            .with_private_ask(self.listing.private_ask().cloned());
        match &self.clean_room {
            SurfaceRoom::Refused => executor,
            SurfaceRoom::Writer(writer) => executor.with_turn_writer(writer.clone()),
            SurfaceRoom::Inside { call, .. } => executor.inside_clean_room(call.clone()),
        }
    }

    /// The function declarations the turn sends, listed `at` the point they
    /// are built: the listing under the turn's grant and role, loaded as the
    /// surface's [`ToolLoading`] says.
    pub(crate) fn declarations(&self, ctx: &ChatPipelineContext, at: ListedAt) -> Tool {
        let ListedAt {
            transport,
            readers,
            member_reads,
        } = at;
        let mut tools = chat_catalogue::declarations(self.listing.schemas(
            &ctx.tool_registry,
            OfferedTo {
                transport,
                grant: self.turn.grant,
                role: self.turn.role,
                readers,
                member_reads,
            },
            &ctx.config,
        ));
        self.loading.apply(&mut tools);
        tools
    }
}

#[cfg(test)]
mod tests {
    use pierre_llm::FunctionDeclaration;

    use super::*;

    /// A core tool and one beyond the core, as `chat_catalogue::declarations`
    /// builds them: loaded.
    fn core_and_beyond() -> Tool {
        Tool {
            function_declarations: ["get_activities", "search_recipes"]
                .into_iter()
                .map(|name| FunctionDeclaration::new(name.to_owned(), String::new(), None))
                .collect(),
        }
    }

    fn deferred(tools: &Tool) -> Vec<(&str, bool)> {
        tools
            .function_declarations
            .iter()
            .map(|decl| (decl.name.as_str(), decl.defer_loading))
            .collect()
    }

    #[test]
    fn a_deferring_turn_defers_the_tools_beyond_the_core() {
        let mut tools = core_and_beyond();

        ToolLoading::deferring(true).apply(&mut tools);

        assert_eq!(
            deferred(&tools),
            vec![("get_activities", false), ("search_recipes", true)],
            "bug: a deferring turn must keep the core loaded and defer the rest"
        );
    }

    #[test]
    fn a_turn_that_does_not_defer_sends_every_tool_loaded() {
        let mut tools = core_and_beyond();

        ToolLoading::deferring(false).apply(&mut tools);

        assert_eq!(
            deferred(&tools),
            vec![("get_activities", false), ("search_recipes", false)],
            "bug: every offered tool must go out loaded when the turn does not defer"
        );
    }
}
