// ABOUTME: The chat pipeline's clean-room writer: a held write composed from the person's words and their target's rows alone
// ABOUTME: A fresh prompt and a tool surface offering the write and its target's reads, run once, its rounds never stored (carnet#2041)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The clean-room writer (carnet#2041)
//!
//! A turn that answers a stored question carries a writer
//! ([`turn_writer`]): a write the turn's reads of other members, or a coach's
//! thread about one athlete, would hold is handed to it by the dispatch
//! chokepoint (`pierre_tool_runtime::clean_room`) instead of refused. The
//! condition is one ([`held_writes`]): the turn's listing, its names index and
//! both its executors read it, so a turn lists exactly what dispatch takes
//! (carnet#1511 I7).
//!
//! The writer composes the write afresh, in a scope that never held another
//! member's data:
//!
//! - **Inputs.** From the turn that held it, only the tool's name and whose
//!   account it lands on, never its arguments or its text. The history is the
//!   person's own rows that drew on no one but them and the target, within
//!   the replay window and through the stored question
//!   ([`history::read_room`]); a coach's own write from their thread about
//!   one athlete reads the stored question alone, on the coach's own seat with
//!   no conversation ([`history::question_alone`]). A question quoting anyone
//!   else writes nothing.
//! - **Prompt.** Contremaitre's `clean_room_write`, its `{{WRITE_TOOL}}` and
//!   `{{TARGET}}` filled, and the names of the tools offered: no member card,
//!   no room words.
//! - **Tools.** The held write, and the reads of no one but the person and
//!   the target (`Offer::CleanRoom`).
//! - **Output.** The write's own answer, as soon as it has one, or a
//!   non-error "nothing written: <why>". Its rounds are not stored, its calls
//!   are recorded as `clean_room_write`, and it never compacts.
//! - **Signals.** Its loop runs under the turn's key, so the Guardian's
//!   budgets carry over, and settles none of what is held there: a reconnect
//!   offer, consent switch or Guardian block, whether pass 1 raised it before
//!   the write or the clean room's own calls did, stays for the turn's own
//!   loop to settle once when it returns. One owner per signal, and nothing
//!   handed back by hand.

mod history;

use std::future;
use std::sync::Arc;

use async_trait::async_trait;
use embacle_tool_host::ToolSession;
use pierre_core::errors::AppResult;
use pierre_core::models::{ConversationTurnId, TenantId, TurnOrigin, UsageAttribution};
use pierre_core::permissions::scopes::OAuthScope;
use pierre_llm::call_record::LlmCallRecorder;
use pierre_llm::{ChatMessage, ChatProvider, Tool};
use pierre_providers::ai_scope;
use pierre_services::athlete_display_name::fetch_user_display_name;
use pierre_services::chat_provider_factory::chat_provider_from_resources_arc;
use pierre_services::llm_usage_recorder::UsageRepoCallRecorder;
use pierre_tool_runtime::chat_catalogue::{SwitchedOff, TurnReaders};
use pierre_tool_runtime::clean_room::{
    CleanRoomCall, CleanRoomOutcome, CleanRoomWriter, HeldOn, HeldWrite, HeldWrites, TurnWriter,
};
use pierre_tool_runtime::coach_seat::{MemberReads, TurnSeat};
use pierre_tool_runtime::context::TURN_ASK;
use pierre_tool_runtime::tool_access::CallerRole;
use pierre_tool_runtime::tool_execution;
use pierre_tool_runtime::tool_loop_io::{ToolLoopParams, ToolLoopResult};
use tokio::time::{self, Instant};
use tracing::{info, warn};
use uuid::Uuid;

use self::history::{RoomHistory, RoomThread};
use super::prompt_builder::{build_llm_messages_with_blocks, render_tool_index};
use super::turn_tools::{ListedAt, ToolLoading, TurnTools};
use crate::mcp_bridge::ToolSessionTurn;
use crate::recorders::{usage_sink, CLEAN_ROOM_WRITE_CALL_TYPE};
use crate::turn::TurnInput;
use crate::turn_frames::BoxedStage;
use crate::ChatPipelineContext;

/// How `input`'s turn treats a write its reads of other members would hold:
/// composed by its clean-room writer on a turn that answers a stored question
/// (every chat surface, the API-key and A2A text turns included), withheld
/// on a turn the platform composed. The one condition the turn's listing,
/// names index and executors all read.
pub(crate) const fn held_writes(input: &TurnInput) -> HeldWrites {
    if input.origin.persists_user_row() {
        HeldWrites::Composed
    } else {
        HeldWrites::Withheld
    }
}

/// The turn a writer composes for, as dispatch knows it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WriterTurn<'turn> {
    /// The turn.
    pub input: &'turn TurnInput,
    /// The model it answers on.
    pub model: &'turn str,
    /// The answering agent's sampling temperature, when it sets one.
    pub temperature: Option<f32>,
    /// Its tool-call ceiling.
    pub max_iterations: usize,
    /// Whose data its tools run against.
    pub seat: TurnSeat,
    /// Who reads what it writes.
    pub readers: TurnReaders,
    /// What an admin switched off for its sender.
    pub switched_off: &'turn SwitchedOff,
    /// The agent it answers as.
    pub turn_agent_id: Option<&'turn str>,
}

/// The turn's clean-room writer, on a turn whose held writes are composed
/// ([`held_writes`]); `None` on every other.
pub(crate) fn turn_writer(ctx: &ChatPipelineContext, turn: WriterTurn<'_>) -> Option<TurnWriter> {
    if held_writes(turn.input) != HeldWrites::Composed {
        return None;
    }
    let input = turn.input;
    let room = PipelineCleanRoom {
        ctx: Arc::new(ctx.clone()),
        turn: RoomTurn {
            user_id: input.user_id.clone(),
            caller: Uuid::parse_str(&input.user_id).ok(),
            tool_tenant_id: input.tool_tenant_id,
            conversation_tenant_id: input.conversation_tenant_id,
            conversation_id: input.conversation_id.clone(),
            turn_id: input.turn_id,
            question_id: TURN_ASK
                .try_with(Clone::clone)
                .ok()
                .flatten()
                .and_then(|ask| ask.user_message_id),
            is_direct_message: input.is_direct_message,
            turn_agent_id: turn.turn_agent_id.map(ToOwned::to_owned),
            grant: input.grant.clone(),
            role: input.role,
            origin: input.origin,
            usage: input.usage,
            seat: turn.seat,
            readers: turn.readers,
            switched_off: turn.switched_off.clone(),
            model: turn.model.to_owned(),
            temperature: turn.temperature,
            max_iterations: turn.max_iterations,
        },
    };
    Some(TurnWriter::new(Arc::new(room)))
}

/// What of the turn a clean room composes in, owned: it may run on a loopback
/// call's task, after the turn's borrows.
#[derive(Debug)]
struct RoomTurn {
    user_id: String,
    caller: Option<Uuid>,
    tool_tenant_id: TenantId,
    conversation_tenant_id: TenantId,
    conversation_id: String,
    turn_id: ConversationTurnId,
    question_id: Option<String>,
    is_direct_message: bool,
    turn_agent_id: Option<String>,
    grant: Vec<OAuthScope>,
    role: CallerRole,
    seat: TurnSeat,
    readers: TurnReaders,
    switched_off: SwitchedOff,
    model: String,
    temperature: Option<f32>,
    max_iterations: usize,
    /// Who the turn's calls are charged to: the clean room's are the turn's.
    usage: UsageAttribution,
    /// Who started the turn: the clean room's tool calls spend the athlete's
    /// counters exactly when the turn's do (carnet#2083).
    origin: TurnOrigin,
}

/// The chat pipeline's [`CleanRoomWriter`].
struct PipelineCleanRoom {
    /// The pipeline's handles, shared by a turn's clean room.
    ctx: Arc<ChatPipelineContext>,
    turn: RoomTurn,
}

#[async_trait]
impl CleanRoomWriter for PipelineCleanRoom {
    async fn write(&self, held: HeldWrite, deadline: Option<Instant>) -> CleanRoomOutcome {
        compose_boxed(&self.ctx, &self.turn, held, deadline).await
    }
}

/// [`compose`], built and boxed in a frame of its own: it runs a whole tool
/// loop inside the tool loop of the turn that held its write
/// (`crate::turn_frames`).
fn compose_boxed<'a>(
    ctx: &'a ChatPipelineContext,
    turn: &'a RoomTurn,
    held: HeldWrite,
    deadline: Option<Instant>,
) -> BoxedStage<'a, CleanRoomOutcome> {
    Box::pin(compose(ctx, turn, held, deadline))
}

/// Compose `held` for `turn` by `deadline`, in the fresh scope the turn's
/// writer runs it in.
async fn compose(
    ctx: &ChatPipelineContext,
    turn: &RoomTurn,
    held: HeldWrite,
    deadline: Option<Instant>,
) -> CleanRoomOutcome {
    let (Some(caller), Some(question_id)) = (turn.caller, turn.question_id.as_deref()) else {
        return nothing("the message it answers is not stored");
    };
    let call = CleanRoomCall::new(held, caller, deadline);
    let held = call.held();
    // A coach's own write from their thread about one athlete is composed on
    // the coach's own seat, outside the thread, from their message alone.
    let in_thread = held.on != HeldOn::CoachInAthleteThread;
    let thread = RoomThread {
        conversation_id: &turn.conversation_id,
        tenant: turn.conversation_tenant_id,
        caller,
        question_id,
        is_direct_message: turn.is_direct_message,
        seat: turn.seat,
    };
    let room_history = match read_history(ctx, thread, held, in_thread).await {
        Ok(room_history) => room_history,
        Err(why) => return nothing(why),
    };
    let Some(provider) = room_provider(ctx) else {
        return nothing("no model could compose it");
    };
    let (surface, tools) = room_tools(ctx, turn, &call, caller, in_thread);
    if !offers(&tools, &held.tool_name) {
        return nothing("the write is not offered on this account");
    }
    let target = target_name(ctx, held).await;
    let system = clean_room_prompt(ctx, &held.tool_name, &target, &tools);
    let (mut messages, _) =
        build_llm_messages_with_blocks(Some(&system), &room_history.rows, &room_history.blocks);
    // Held until the loop returns: dropping it revokes the agent's credential.
    let session = open_session(ctx, &provider, &surface).await;
    let params = ToolLoopParams {
        provider: provider.as_ref(),
        executor: Arc::new(surface.executor(Arc::clone(&ctx.tool_runtime))),
        tools: &tools,
        model: &turn.model,
        user_id: &turn.user_id,
        tenant_id: turn.tool_tenant_id,
        max_iterations: turn.max_iterations,
        call_recorder: Some(room_recorder(ctx, turn)),
        // Its rounds are never stored: what the turn keeps is the answer.
        tool_message_recorder: None,
        stream_sink: None,
        temperature: turn.temperature,
        mcp_servers: session.as_ref().map_or_default(ToolSession::mcp_servers),
    };
    info!(
        tool = %held.tool_name,
        on = ?held.on,
        rows = room_history.rows.len(),
        tool_count = tools.function_declarations.len(),
        loopback = session.is_some(),
        "clean_room: composing a held write apart from the turn's reads of other members"
    );
    run(&params, &mut messages, &call, deadline).await
}

/// What the clean room composes `held` from, or why it writes nothing:
/// `thread`'s rows that drew on no one but its caller and the write's target
/// when it composes `in_thread`, the stored question alone when it does not.
async fn read_history(
    ctx: &ChatPipelineContext,
    thread: RoomThread<'_>,
    held: &HeldWrite,
    in_thread: bool,
) -> Result<RoomHistory, &'static str> {
    let read = if in_thread {
        Box::pin(history::read_room(ctx, thread, held.target)).await
    } else {
        history::question_alone(&ctx.repos, thread, held.target).await
    };
    match read {
        Ok(room_history) => room_history,
        Err(error) => {
            warn!(error = %error, tool = %held.tool_name, "clean_room: the history could not be read; nothing written");
            Err("what it would be written from could not be read")
        }
    }
}

/// The model the clean room composes with; `None` when the deployment has
/// none.
fn room_provider(ctx: &ChatPipelineContext) -> Option<Arc<ChatProvider>> {
    chat_provider_from_resources_arc(ctx.chat_provider.as_ref(), ctx.llm_provider.as_ref())
        .inspect_err(|error| warn!(error = %error, "clean_room: no provider; nothing written"))
        .ok()
}

/// The clean room's tool surface for `call`, and what it declares: the held
/// write and the reads of no one but `caller` and the write's target.
/// Composed outside the thread (`in_thread` false), it runs on the caller's
/// own seat and is read by the caller alone.
fn room_tools<'turn>(
    ctx: &ChatPipelineContext,
    turn: &'turn RoomTurn,
    call: &CleanRoomCall,
    caller: Uuid,
    in_thread: bool,
) -> (TurnTools<'turn>, Tool) {
    let (seat, readers) = if in_thread {
        (turn.seat, turn.readers)
    } else {
        (TurnSeat::Subject, TurnReaders::CallerAlone)
    };
    let surface = TurnTools::new(
        ToolSessionTurn {
            user_id: &turn.user_id,
            tenant_id: turn.tool_tenant_id,
            conversation_tenant_id: turn.conversation_tenant_id,
            conversation_id: &turn.conversation_id,
            turn_id: turn.turn_id,
            turn_agent_id: turn.turn_agent_id.as_deref(),
            budget: turn.max_iterations,
            seat,
            switched_off: &turn.switched_off,
            grant: &turn.grant,
            role: turn.role,
            origin: turn.origin,
        },
        ToolLoading::AllLoaded,
    )
    .inside(call.clone(), in_thread);
    let tools = surface.declarations(
        ctx,
        ListedAt {
            transport: ai_scope::declared_transport(),
            readers,
            // What the clean room replayed so far: the target's reads alone.
            member_reads: MemberReads::of(ai_scope::current_provenance().as_ref(), caller),
        },
    );
    (surface, tools)
}

/// Whose account `held` lands on, as the clean room's prompt names it.
async fn target_name(ctx: &ChatPipelineContext, held: &HeldWrite) -> String {
    match held.on {
        HeldOn::NamedAthlete => fetch_user_display_name(&ctx.repos, held.target).await,
        HeldOn::OwnAccount | HeldOn::CoachInAthleteThread => "their own account".to_owned(),
    }
}

/// The loopback session `surface`'s tools are reached through, when
/// `provider` takes its tools over MCP and the pipeline has a bridge.
async fn open_session(
    ctx: &ChatPipelineContext,
    provider: &ChatProvider,
    surface: &TurnTools<'_>,
) -> Option<ToolSession> {
    let bridge = ctx
        .mcp_bridge
        .as_ref()
        .filter(|_| provider.needs_mcp_servers())?;
    bridge.open_tool_session(surface).await
}

/// The recorder the clean room's model calls are recorded through, as
/// `clean_room_write` calls of `turn`: under the athlete's own tenant, as
/// every row of the turn is, never the conversation's, which in a shared
/// bot's group room is the channel's (carnet#2025).
fn room_recorder(ctx: &ChatPipelineContext, turn: &RoomTurn) -> Arc<dyn LlmCallRecorder> {
    Arc::new(UsageRepoCallRecorder::new(
        usage_sink(ctx),
        turn.tool_tenant_id.to_string(),
        turn.user_id.clone(),
        Some(turn.conversation_id.clone()),
        turn.turn_id,
        CLEAN_ROOM_WRITE_CALL_TYPE,
        turn.usage,
    ))
}

/// A clean room that writes nothing, and why.
fn nothing(why: &str) -> CleanRoomOutcome {
    CleanRoomOutcome::NothingWritten(why.to_owned())
}

/// Whether `tools` declares `tool_name`.
fn offers(tools: &Tool, tool_name: &str) -> bool {
    tools
        .function_declarations
        .iter()
        .any(|declaration| declaration.name == tool_name)
}

/// The clean room's system prompt: contremaitre's `clean_room_write`, the
/// held `write` and its `target` filled in, and the names of `tools`.
fn clean_room_prompt(ctx: &ChatPipelineContext, write: &str, target: &str, tools: &Tool) -> String {
    let names: Vec<String> = tools
        .function_declarations
        .iter()
        .map(|declaration| declaration.name.clone())
        .collect();
    let prompt = ctx
        .prompt_registry
        .clean_room_write_prompt()
        .replace("{{WRITE_TOOL}}", write)
        .replace("{{TARGET}}", target);
    format!("{prompt}{}", render_tool_index(&names, false))
}

/// Run the clean room's tool loop until its write is answered, it ends, or
/// `deadline` passes: a write that started by then is awaited, never dropped.
async fn run(
    params: &ToolLoopParams<'_>,
    messages: &mut Vec<ChatMessage>,
    call: &CleanRoomCall,
    deadline: Option<Instant>,
) -> CleanRoomOutcome {
    let mut tool_loop = tool_loop(params, messages);
    let ended = tokio::select! {
        biased;
        answer = call.answered() => return CleanRoomOutcome::Written(answer),
        ended = &mut tool_loop => ended,
        () = until(deadline) => {
            if !call.started() {
                return nothing("timed out");
            }
            tokio::select! {
                biased;
                answer = call.answered() => return CleanRoomOutcome::Written(answer),
                ended = &mut tool_loop => ended,
            }
        }
    };
    if let Some(answer) = call.answer() {
        return CleanRoomOutcome::Written(answer);
    }
    CleanRoomOutcome::NothingWritten(why_nothing(&ended))
}

/// The clean room's tool loop, built and boxed in a frame of its own.
fn tool_loop<'a>(
    params: &'a ToolLoopParams<'a>,
    messages: &'a mut Vec<ChatMessage>,
) -> BoxedStage<'a, AppResult<ToolLoopResult>> {
    Box::pin(tool_execution::run_tool_loop(params, messages))
}

/// Wait until `deadline`, forever when there is none.
async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => time::sleep_until(deadline).await,
        None => future::pending().await,
    }
}

/// Why a clean room whose loop ended wrote nothing: what its model said, in
/// one line, or what stopped it.
fn why_nothing(ended: &AppResult<ToolLoopResult>) -> String {
    match ended {
        Ok(result) if result.guardian_denied.is_some() => {
            "the platform's safety limits stopped it".to_owned()
        }
        Ok(result) => {
            let said = result
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if said.is_empty() {
                "no write was made".to_owned()
            } else {
                said.chars().take(MAX_WHY_CHARS).collect()
            }
        }
        Err(error) => {
            warn!(error = %error, "clean_room: the tool loop failed; nothing written");
            "the model could not compose it".to_owned()
        }
    }
}

/// How much of the clean room's own reply a "nothing written" carries.
const MAX_WHY_CHARS: usize = 400;

#[cfg(test)]
mod tests {
    use pierre_llm::TokenUsage;

    use super::*;

    #[test]
    fn nothing_written_says_what_the_clean_room_said_in_one_line() {
        let said = ToolLoopResult {
            content: "Their message asks for\n  Bea's   zones, which I cannot see.".to_owned(),
            usage: Some(TokenUsage::new(1, 1, 2)),
            ..ToolLoopResult::default()
        };
        assert_eq!(
            why_nothing(&Ok(said)),
            "Their message asks for Bea's zones, which I cannot see.",
            "bug: the clean room's reason is not passed on in one line"
        );
        assert_eq!(
            why_nothing(&Ok(ToolLoopResult::default())),
            "no write was made",
            "bug: a silent clean room gives no reason"
        );
    }
}
