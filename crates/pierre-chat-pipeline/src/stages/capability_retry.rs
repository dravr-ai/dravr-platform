// ABOUTME: Capability recovery's one re-ask of a "no tool" answer given before the agent saw its whole tool list
// ABOUTME: The turn's own tool surface with every tool loaded, the capability_retry prompt appended; a refusal that stands is stamped
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A "no tool" answer, checked once before the person sees it (carnet#2041).
//!
//! Live 2026-12-07: a coach asked in a group conversation to record Strava
//! sessions on intervals.icu. 60 of the turn's 69 tools went out deferred,
//! the agent ran one broad tool search, which returned 20 read tools (its
//! limit), and it answered with the capability refusal without ever loading
//! `record_session_done`.
//!
//! [`refused_unseen_tool`] is capability recovery's trigger for that shape.
//! All four must hold:
//!
//! - the reply carries the catalogued capability refusal
//!   (`KEY_CAPABILITY_REFUSAL`), never only the scope refusal: a request
//!   outside coaching, or one a provider's terms keep out, is answered as it
//!   is;
//! - a person asked ([`TurnOrigin::Athlete`], a coach included): a turn the
//!   platform composed has nobody waiting on it;
//! - the turn made no write, so running the tool loop again cannot repeat one;
//! - the agent never saw its whole list: tools went out deferred, and no
//!   search completed or one came back full
//!   ([`ToolDiscovery::left_tools_unseen`]). A turn whose tools all went out
//!   loaded saw them all and is never asked again.
//!
//! [`reask_with_every_tool`] then asks once more through the turn's own tool
//! surface ([`TurnTools`]) with every tool loaded, over the turn's messages
//! with the `capability_retry` prompt appended to its system prompt. It runs
//! the tool loop the turn ran, writes allowed, and its result continues the
//! first pass's ([`ToolLoopResult::after_prior`]). A reply that still refuses
//! is stamped `capability_claim_unverified`, so it never replays.

use std::mem;
use std::sync::Arc;

use embacle_tool_host::ToolSession;
use pierre_contremaitre::messaging_strings::KEY_CAPABILITY_REFUSAL;
use pierre_core::errors::AppResult;
use pierre_core::models::TurnOrigin;
use pierre_llm::{ChatMessage, MessageRole, Tool};
use pierre_providers::ai_scope;
use pierre_services::chat_provider_factory::chat_provider_from_resources_arc;
use pierre_tool_runtime::chat_catalogue::{SwitchedOff, TurnReaders};
use pierre_tool_runtime::clean_room::TurnWriter;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::implementations::answer_privately::PrivateAskOffer;
use pierre_tool_runtime::registry::ToolRegistry;
use pierre_tool_runtime::tool_execution;
use pierre_tool_runtime::tool_loop_io::{
    ToolDiscovery, ToolLoopParams, ToolLoopResult, ToolMessageRecorder,
};
use tracing::{info, warn};

use crate::mcp_bridge::ToolSessionTurn;
use crate::recorders::{
    turn_call_recorder, ChatRepoToolMessageRecorder, CAPABILITY_RETRY_CALL_TYPE,
};
use crate::turn::TurnInput;
use crate::turn_frames::BoxedStage;

use super::capability_recovery::CapabilityRecoveryDeps;
use super::group_subject;
use super::platform_grounding::carries_canonical_refusal;
use super::turn_tools::{ListedAt, ToolLoading, TurnTools};

/// How the turn's dispatch built and ran its tool surface, for the stages
/// after it: whether its loop streamed reply text, and what the surface was
/// built from, so the capability re-ask builds the same one with every tool
/// loaded.
///
/// Owned, so it outlives the borrows dispatch read it from.
#[derive(Debug)]
pub(crate) struct DispatchedSurface {
    /// Whether any tier that may have served the turn streams its tool
    /// loop's text, so a later stage that replaces the reply may have text on
    /// the turn's sink to take back. False when every tier answers whole,
    /// whose sink carried tool progress alone.
    pub streams_partial_text: bool,
    /// Whose data the turn's tools ran against.
    pub seat: TurnSeat,
    /// Who reads what the turn writes.
    pub readers: TurnReaders,
    /// What an admin switched off for the sender.
    pub switched_off: SwitchedOff,
    /// The agent the turn answers as, bound on its executor.
    pub turn_agent_id: Option<String>,
    /// The turn's tool-call ceiling.
    pub max_iterations: usize,
    /// The answering agent's sampling temperature, when it sets one.
    pub temperature: Option<f32>,
    /// The turn's tool rounds, which the re-ask's rounds join.
    pub tool_rounds: Arc<ChatRepoToolMessageRecorder>,
    /// The turn's clean-room writer, when it has one (carnet#2041): the
    /// re-ask hands it a held write too, and the turn's one clean room spent
    /// by the first pass stays spent.
    pub writer: Option<TurnWriter>,
    /// The turn's offer of `answer_privately`, when it has one (carnet#2048):
    /// the re-ask offers it as the first pass did, and a private ask the
    /// first pass made stays made.
    pub private_ask: Option<PrivateAskOffer>,
    /// The tool block the turn declared, as its calls sent it: a repair
    /// completion declares it too, so it reads the turn's cached tools and
    /// system prompt (carnet#2027).
    pub tools: Tool,
}

/// Whether `result`'s reply refused for want of a tool the agent may never
/// have seen, on a turn a person is waiting on that wrote nothing: capability
/// recovery's trigger for one re-ask with every tool loaded.
pub(super) fn refused_unseen_tool(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &ToolLoopResult,
) -> bool {
    asks_again(
        &result.content,
        &capability_refusal(deps),
        input.origin,
        result.attempted_write(deps.ctx.tool_runtime.tool_registry()),
        &result.tool_discovery,
    )
}

/// The four conditions of [`refused_unseen_tool`], over plain values.
fn asks_again(
    reply: &str,
    refusal: &[String],
    origin: TurnOrigin,
    wrote: bool,
    discovery: &ToolDiscovery,
) -> bool {
    origin == TurnOrigin::Athlete
        && !wrote
        && discovery.left_tools_unseen()
        && carries_canonical_refusal(reply, refusal)
}

/// The capability refusal the turn's system prompt gives, in its locale,
/// alone: the scope refusal never triggers a re-ask.
fn capability_refusal(deps: &CapabilityRecoveryDeps<'_>) -> [String; 1] {
    [deps
        .ctx
        .messaging_strings_registry
        .get(KEY_CAPABILITY_REFUSAL, deps.locale)]
}

/// [`reask`], built and boxed in a frame of its own: the tool loop is the
/// deepest future a turn builds, and a debug build lays a future out on the
/// stack of the frame that builds it (`crate::turn_frames`).
pub(super) fn reask_with_every_tool<'a>(
    deps: CapabilityRecoveryDeps<'a>,
    input: &'a TurnInput,
    dispatched: &'a DispatchedSurface,
    result: &'a mut ToolLoopResult,
) -> BoxedStage<'a, ()> {
    Box::pin(reask(deps, input, dispatched, result))
}

/// Ask the turn once more with every tool loaded, and fold the answer into
/// `result`.
async fn reask(
    deps: CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    dispatched: &DispatchedSurface,
    result: &mut ToolLoopResult,
) {
    let refusal = capability_refusal(&deps);
    let provider = match chat_provider_from_resources_arc(
        deps.ctx.chat_provider.as_ref(),
        deps.ctx.llm_provider.as_ref(),
    ) {
        Ok(provider) => provider,
        Err(error) => {
            warn!(
                error = %error,
                "capability_retry: no provider for the re-ask; the refusal stands, kept out \
                 of later prompts"
            );
            result.capability_claim_unverified = true;
            return;
        }
    };
    // The turn's own surface, every tool loaded: dispatch's executor bindings
    // and listing rules, so the re-ask can call nothing the turn could not.
    let surface = TurnTools::new(
        ToolSessionTurn::of_input(
            input,
            dispatched.turn_agent_id.as_deref(),
            dispatched.max_iterations,
            dispatched.seat,
            &dispatched.switched_off,
        ),
        ToolLoading::AllLoaded,
    )
    .with_writer(dispatched.writer.clone())
    .with_private_ask(dispatched.private_ask.clone());
    let tools = surface.declarations(
        deps.ctx,
        ListedAt {
            transport: ai_scope::declared_transport(),
            readers: dispatched.readers,
            // Read now: a member read the first pass made withholds the
            // writes it withholds on any later call, on a turn with no
            // clean-room writer.
            member_reads: group_subject::member_reads(&input.user_id),
        },
    );
    // Held until the loop returns, as dispatch holds the turn's: dropping it
    // revokes the agent's credential.
    let session = if provider.needs_mcp_servers() {
        match deps.ctx.mcp_bridge.as_ref() {
            Some(bridge) => bridge.open_tool_session(&surface).await,
            None => None,
        }
    } else {
        None
    };
    let tool_rounds: Arc<dyn ToolMessageRecorder> =
        Arc::<ChatRepoToolMessageRecorder>::clone(&dispatched.tool_rounds);
    let params = ToolLoopParams {
        provider: provider.as_ref(),
        executor: Arc::new(surface.executor(Arc::clone(&deps.ctx.tool_runtime))),
        tools: &tools,
        model: deps.active_model,
        user_id: &input.user_id,
        tenant_id: input.tool_tenant_id,
        max_iterations: dispatched.max_iterations,
        call_recorder: Some(turn_call_recorder(
            deps.ctx,
            input,
            CAPABILITY_RETRY_CALL_TYPE,
        )),
        tool_message_recorder: Some(tool_rounds),
        // Nothing streams: a draft the first pass streamed is taken back once
        // this reply replaces it, as every recovery stage's is.
        stream_sink: None,
        temperature: dispatched.temperature,
        mcp_servers: session.as_ref().map_or_default(ToolSession::mcp_servers),
    };
    let mut messages = retry_messages(
        deps.llm_messages,
        &deps.ctx.prompt_registry.capability_retry_prompt(),
    );
    info!(
        tool_count = tools.function_declarations.len(),
        loopback = session.is_some(),
        searches = result.tool_discovery.searches.len(),
        "capability_retry: the reply refused before the agent saw its whole tool list; \
         asking once more with every tool loaded"
    );
    let outcome = tool_loop(&params, &mut messages).await;
    // A loop that failed hands back nothing of what it did, and a write it
    // made before failing is still the turn's: the first pass made none, so
    // any the turn's key holds is the re-ask's.
    let wrote_before_failing = outcome.is_err() && tool_execution::turn_attempted_write(&params);
    settle(
        result,
        outcome,
        &refusal,
        deps.ctx.tool_runtime.tool_registry(),
    );
    result.write_attempted |= wrote_before_failing;
}

/// The re-ask's tool loop, built and boxed in a frame of its own.
fn tool_loop<'a>(
    params: &'a ToolLoopParams<'a>,
    messages: &'a mut Vec<ChatMessage>,
) -> BoxedStage<'a, AppResult<ToolLoopResult>> {
    Box::pin(tool_execution::run_tool_loop(params, messages))
}

/// The turn's messages with `retry` appended to its system prompt.
///
/// The system prompt holds the platform contract, so the retry's "the
/// sentence your instructions give for a capability you don't have" still
/// names the catalogued sentence. Appended rather than sent as a message of
/// its own, which several runners drop past the first. The draft refusal is
/// not among the messages: the re-ask answers the person's last message
/// afresh, with the first pass's tool rounds in hand.
fn retry_messages(llm_messages: &[ChatMessage], retry: &str) -> Vec<ChatMessage> {
    let mut messages = llm_messages.to_vec();
    match messages.first_mut() {
        Some(system) if system.role == MessageRole::System => {
            system.content.push_str("\n\n");
            system.content.push_str(retry);
        }
        _ => messages.insert(0, ChatMessage::system(retry)),
    }
    messages
}

/// Fold the re-ask's `outcome` into the turn's `result`.
///
/// The re-ask continues the first pass ([`ToolLoopResult::after_prior`]): its
/// answer, and the tools, tokens and findings of both. The re-ask's tokens
/// are the platform's decision, not the person's ask, so they ride as
/// [`ToolLoopResult::quota_exempt_usage`]: kept in the turn's usage and cost
/// rows, left out of the quota charge (carnet#2083). One that came back with
/// nothing and wrote nothing leaves the first reply standing. Whichever reply
/// stands is stamped when it still carries the capability refusal, as the
/// first is when the re-ask failed: the platform could not stand behind it,
/// so it never replays.
fn settle(
    result: &mut ToolLoopResult,
    outcome: AppResult<ToolLoopResult>,
    refusal: &[String],
    registry: &ToolRegistry,
) {
    let reask = match outcome {
        Ok(reask) => reask,
        Err(error) => {
            warn!(
                error = %error,
                "capability_retry_failed: the re-ask did not complete; the refusal stands, \
                 kept out of later prompts"
            );
            result.capability_claim_unverified = true;
            return;
        }
    };
    let keeps_first_reply = reask.is_lost_turn() && !reask.attempted_write(registry);
    let first = mem::take(result);
    let first_reply =
        keeps_first_reply.then(|| (first.content.clone(), first.finish_reason.clone()));
    *result = reask.exempt_from_quota().after_prior(first);
    if let Some((content, finish_reason)) = first_reply {
        result.content = content;
        result.finish_reason = finish_reason;
    }
    result.capability_claim_unverified = carries_canonical_refusal(&result.content, refusal);
    info!(
        tools_called = ?result.tools_called,
        wrote = result.attempted_write(registry),
        keeps_first_reply,
        still_refuses = result.capability_claim_unverified,
        "capability_retry: the re-ask settled"
    );
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::{MessagingStringsRegistry, KEY_SCOPE_REFUSAL};
    use pierre_core::errors::AppError;
    use pierre_core::models::PostPurpose;
    use pierre_llm::TokenUsage;
    use pierre_tool_runtime::tool_loop_io::ToolSearchCount;

    use super::*;

    fn sentence(key: &str) -> [String; 1] {
        [MessagingStringsRegistry::new().get(key, "en")]
    }

    fn refusal() -> [String; 1] {
        sentence(KEY_CAPABILITY_REFUSAL)
    }

    fn unsearched() -> ToolDiscovery {
        ToolDiscovery {
            deferred: true,
            searches: Vec::new(),
        }
    }

    fn searched(limit: u64, found: usize) -> ToolDiscovery {
        ToolDiscovery {
            deferred: true,
            searches: vec![ToolSearchCount {
                limit,
                found,
                failed: false,
            }],
        }
    }

    /// The 2026-12-07 reply, its sentence re-wrapped the way a channel fold
    /// can, with a line after it.
    fn refused() -> String {
        let [sentence] = refusal();
        format!(
            "{}\n\nI can only read your sessions.",
            sentence.replacen(' ', "\n", 1)
        )
    }

    #[test]
    fn a_person_refused_before_seeing_their_tools_is_asked_again() {
        assert!(
            asks_again(
                &refused(),
                &refusal(),
                TurnOrigin::Athlete,
                false,
                &unsearched()
            ),
            "bug: a refusal given before any tool search is not asked again"
        );
        assert!(
            asks_again(
                &refused(),
                &refusal(),
                TurnOrigin::Athlete,
                false,
                &searched(20, 20)
            ),
            "bug: a search that came back full may have cut off the tool, and is not asked again"
        );
    }

    #[test]
    fn each_condition_alone_keeps_the_reply_as_it_is() {
        let ask = |reply: &str, origin, wrote, discovery: &ToolDiscovery| {
            asks_again(reply, &refusal(), origin, wrote, discovery)
        };
        assert!(
            !ask(
                &refused(),
                TurnOrigin::Platform(PostPurpose::Routine),
                false,
                &unsearched()
            ),
            "a platform turn has nobody waiting on it"
        );
        assert!(
            !ask(&refused(), TurnOrigin::Athlete, true, &unsearched()),
            "a turn that wrote would write again"
        );
        assert!(
            !ask(&refused(), TurnOrigin::Athlete, false, &searched(20, 7)),
            "a search that came back short showed every tool it matched"
        );
        assert!(
            !ask(
                &refused(),
                TurnOrigin::Athlete,
                false,
                &ToolDiscovery::default()
            ),
            "a turn whose tools all went out loaded saw them all"
        );
        let [scope] = sentence(KEY_SCOPE_REFUSAL);
        assert!(
            !ask(&scope, TurnOrigin::Athlete, false, &unsearched()),
            "the scope refusal is not a missing tool"
        );
        assert!(
            !ask(
                "Here is your week.",
                TurnOrigin::Athlete,
                false,
                &unsearched()
            ),
            "bug: a reply that refuses nothing is asked again"
        );
    }

    #[test]
    fn the_retry_rides_the_system_prompt_and_the_question_stays_last() {
        let turn = vec![
            ChatMessage::system("CONTRACT"),
            ChatMessage::user("Record yesterday's 10 km run, 52 minutes."),
        ];

        let messages = retry_messages(&turn, "RETRY");

        assert_eq!(messages.len(), 2, "no draft and no second system message");
        assert_eq!(
            messages[0].content, "CONTRACT\n\nRETRY",
            "bug: the retry is not appended to the system prompt"
        );
        assert_eq!(
            messages[1].content, "Record yesterday's 10 km run, 52 minutes.",
            "bug: the person's question is not the last message"
        );
    }

    fn first_pass() -> ToolLoopResult {
        ToolLoopResult {
            content: refused(),
            finish_reason: Some("stop".to_owned()),
            usage: Some(TokenUsage::new(100, 10, 110)),
            tools_called: vec!["get_activities".to_owned()],
            tool_calls_count: 1,
            tool_discovery: unsearched(),
            ..ToolLoopResult::default()
        }
    }

    #[test]
    fn an_answer_continues_the_first_pass() {
        let mut result = first_pass();
        let reask = ToolLoopResult {
            content: "Recorded: 10 km in 52 minutes.".to_owned(),
            finish_reason: Some("end_turn".to_owned()),
            usage: Some(TokenUsage::new(50, 5, 55)),
            tools_called: vec!["record_session_done".to_owned()],
            tool_calls_count: 1,
            write_attempted: true,
            ..ToolLoopResult::default()
        };

        settle(&mut result, Ok(reask), &refusal(), &ToolRegistry::new());

        assert_eq!(
            result.content, "Recorded: 10 km in 52 minutes.",
            "bug: the re-ask's answer is not the reply"
        );
        assert_eq!(
            result.tools_called,
            ["get_activities", "record_session_done"],
            "bug: the tools of both passes are not kept, first pass first"
        );
        assert_eq!(
            result.tool_calls_count, 2,
            "bug: the calls of both passes are not counted"
        );
        assert!(
            result.write_attempted,
            "bug: the re-ask's write is lost from the turn"
        );
        assert_eq!(
            result.usage.map(|usage| usage.total_tokens),
            Some(165),
            "bug: the tokens of both passes are not summed"
        );
        assert_eq!(
            result.quota_exempt_usage.map(|usage| usage.total_tokens),
            Some(55),
            "bug: the re-ask's tokens are charged to the person's quota"
        );
        assert!(
            !result.capability_claim_unverified,
            "bug: an answered re-ask is stamped as an unverified refusal"
        );
    }

    #[test]
    fn a_refusal_that_stands_is_stamped() {
        let mut result = first_pass();
        let reask = ToolLoopResult {
            content: format!(
                "{} Strava's terms keep its data inside Dravr; tell me the session and I \
                 record it.",
                refusal()[0]
            ),
            ..ToolLoopResult::default()
        };

        settle(&mut result, Ok(reask), &refusal(), &ToolRegistry::new());

        assert!(
            result.content.contains("tell me the session"),
            "bug: the re-ask's refusal, with its alternative, is not the reply"
        );
        assert!(
            result.capability_claim_unverified,
            "bug: a refusal that stands is not stamped"
        );
    }

    #[test]
    fn a_failed_or_empty_reask_leaves_the_first_reply_stamped() {
        let mut failed = first_pass();
        settle(
            &mut failed,
            Err(AppError::internal("provider down")),
            &refusal(),
            &ToolRegistry::new(),
        );
        assert_eq!(
            failed.content,
            refused(),
            "bug: a failed re-ask replaced the first reply"
        );
        assert!(
            failed.capability_claim_unverified,
            "bug: the first reply is not stamped when the re-ask failed"
        );

        let mut empty = first_pass();
        settle(
            &mut empty,
            Ok(ToolLoopResult::default()),
            &refusal(),
            &ToolRegistry::new(),
        );
        assert_eq!(
            empty.content,
            refused(),
            "bug: a re-ask that came back empty replaced the first reply"
        );
        assert_eq!(
            empty.finish_reason.as_deref(),
            Some("stop"),
            "bug: a re-ask that came back empty replaced the first reply's stop"
        );
        assert!(
            empty.capability_claim_unverified,
            "bug: the first reply is not stamped when the re-ask came back empty"
        );
    }
}
