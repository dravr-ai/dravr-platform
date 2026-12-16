// ABOUTME: What prompt assembly puts on the wire — which blocks a turn carries and the order they close in
// ABOUTME: Drives real turns through the chat pipeline and reads the system prompt the model received
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The order of an assembled prompt is behaviour, and it has been decided by
//! incident three times:
//!
//! - **2026-07-24** — the guided-walk directive sat mid-prompt, under the
//!   channel constraints, the tool-discipline block and an output contract. A
//!   builder agent whose persona demands a plan on its first reply won that
//!   recency contest and wrote a 16-week plan on the athlete's first answer.
//! - **2026-07-25** — binding an agent replaced the only prompt that said who
//!   the assistant is. A 48-run A/B then measured the prompt tail as the one
//!   place the identity anchor suppresses model disclosure.
//! - **2026-08-05** — the directive slot was empty on ordinary turns, the turns
//!   that broke persona; 1,536 completions put that at 6.51% against 1.69%.
//!
//! Each one is asserted on the prompt a real turn sent, never on the text of
//! `prompt_assembly.rs` (carnet#661): comparing the offsets of its `// Stage`
//! comments passes when a comment moves and the code does not, and fails when
//! rustfmt wraps a line. `pierre_chat_pipeline::execute` runs against a model
//! that records its requests, wired the way production wires a provider.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use crate::common;
use crate::helpers;
use pierre_core::permissions::scopes::OAuthScope;

use pierre_core::transport::Transport;
use std::sync::Arc;

use dravr_tronc::dates::{CivilDate, Timestamp};
use dravr_tronc::mcp::tool::{McpTool, ToolContext};
use serde_json::json;
use uuid::Uuid;

use common::{create_test_server_resources_with_chat_provider, create_test_user_with_plan};
use helpers::recording_llm::RecordingProvider;
use pierre_chat_pipeline::stages::introduction::introduction_directive;
use pierre_chat_pipeline::stages::onboarding::{
    directive, release_directive, GuidedTarget, OnboardingTurn,
};
use pierre_chat_pipeline::stages::prompt_assembly::{
    agent_voice_anchor, IDENTITY_ANCHOR, TURN_DIRECTIVE,
};
use pierre_chat_pipeline::stages::prompt_builder::{render_tool_index, TOOL_BOUNDARY};
use pierre_chat_pipeline::{
    ChatPipelineContext, CommandPersistence, InputSource, PipelineHooks, SurfaceId, SurfaceProfile,
    SurfaceRequest, TurnOrigin, TurnRequest,
};
use pierre_contremaitre::messaging_strings::KEY_TURN_LANGUAGE;
use pierre_core::models::agents::{AgentCategory, CreateAgentRequest};
use pierre_core::models::periodization::{AnchorConfidence, AnchorValue, SportFamily};
use pierre_core::models::{
    ConversationTurnId, CoverageTarget, GuidedFlow, MeasurementKind, OnboardingState, SportAnchor,
    SportAnchorName, SportType, TenantId, UserPhysiologicalProfile, COACH_STATED_ORIGIN,
};
use pierre_core::prompt_fingerprint::{extract_canary_marker, inject_canary_marker};
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_tool_runtime::chat_catalogue;
use pierre_tool_runtime::coach_seat::{MemberReads, TurnSeat};
use pierre_tool_runtime::implementations::physiology::SetPhysiologyTool;
use pierre_tool_runtime::runtime::ToolRuntime;
use pierre_tool_runtime::tool_access::CallerRole;

/// A question the model answers itself: no data fetch, so the platform never
/// answers in its place.
const OPENER: &str = "Salut ! Tu peux m'aider à préparer mon premier trail ?";
const FOLLOW_UP: &str = "Merci ! Et pour rester motivé ?";
const ENGLISH_FOLLOW_UP: &str = "Thanks! And how do I stay motivated through the winter?";

/// The persona of the agents these tests bind. It says what the agent does
/// and never who the assistant is, which is the shape that made the anchor
/// necessary.
const AGENT_PERSONA: &str = "Tu aides des coureurs de trail à préparer leurs courses.";

const REPLY: &str = "Mars a été un mois de fond plutôt que de spécifique semi.";

/// Heads [`TURN_DIRECTIVE`]. The trailing newline tells it apart from the
/// fortnight brief, whose heading opens with the same words.
const ORDINARY_MARKER: &str = "# This turn\n";
/// Heads every interview directive, whichever walk owns the turn.
const INTERVIEW_MARKER: &str = "(overrides every other instruction in this prompt)";
/// Heads the directive that revokes a finished interview's rules.
const RELEASE_MARKER: &str = "# Interview complete";
/// Heads the brief the fortnight rail carries while it owns the turn.
const FORTNIGHT_MARKER: &str = "# This turn: write the next fortnight";

struct Fixture {
    resources: Arc<ServerContext>,
    ctx: ChatPipelineContext,
    tenant_id: TenantId,
    user_id: Uuid,
    provider: Arc<RecordingProvider>,
}

async fn setup(email: &str) -> Fixture {
    let provider = Arc::new(RecordingProvider::answering(REPLY));
    let resources = create_test_server_resources_with_chat_provider(provider.clone())
        .await
        .unwrap();
    let (user_id, _user, tenant_id) =
        create_test_user_with_plan(&resources.agent.database, email, "professional")
            .await
            .unwrap();
    let ctx = resources.chat_pipeline_context();
    Fixture {
        resources,
        ctx,
        tenant_id,
        user_id,
        provider,
    }
}

/// An agent the athlete authored, in the category under test.
struct Agent {
    id: String,
    slug: String,
    title: String,
}

impl Fixture {
    async fn agent(&self, title: &str, category: AgentCategory) -> Agent {
        let agents = &self.resources.common.repos.agents;
        let id = agents
            .create(
                self.user_id,
                self.tenant_id,
                &CreateAgentRequest {
                    title: title.to_owned(),
                    description: None,
                    system_prompt: AGENT_PERSONA.to_owned(),
                    category,
                    tags: vec![],
                    sample_prompts: vec![],
                    startup_query: None,
                    data_requirements: None,
                    purpose: None,
                    when_to_use: None,
                    instructions: None,
                    example_inputs: None,
                    example_outputs: None,
                    success_criteria: None,
                    max_tool_iterations: None,
                },
            )
            .await
            .unwrap()
            .id
            .to_string();
        let runtime = agents
            .get_agent_runtime_context(&id, self.tenant_id)
            .await
            .unwrap()
            .expect("the agent just created resolves");
        Agent {
            id,
            slug: runtime.slug,
            title: title.to_owned(),
        }
    }

    async fn conversation(&self, agent: Option<&Agent>) -> String {
        self.resources
            .common
            .repos
            .chat
            .create_conversation(
                &self.user_id.to_string(),
                self.tenant_id,
                "Trail",
                "mock-model",
                agent.map(|a| a.id.as_str()),
                None,
            )
            .await
            .unwrap()
            .id
    }

    /// Put the conversation in the state a guided flow leaves it in.
    async fn set_flow(&self, conversation_id: &str, column: &str) {
        let written = self
            .resources
            .common
            .repos
            .chat
            .set_conversation_onboarding_state(conversation_id, Some(column), self.tenant_id)
            .await
            .unwrap();
        assert!(written, "the guided-flow marker is written");
    }

    /// Run one web turn and return the system prompt of its coaching call.
    ///
    /// A turn also spawns background passes — memory extraction, advice
    /// capture — that reach the same provider. The coaching call is the one
    /// carrying the tool-discipline block, which every assembled prompt does
    /// whichever directive owns the turn.
    async fn turn(&self, conversation_id: &str, content: &str, locale: &str) -> String {
        let before = self.provider.calls_so_far();
        pierre_chat_pipeline::execute(
            &self.ctx,
            TurnRequest {
                origin: TurnOrigin::Athlete,
                input_source: InputSource::Typed,
                conversation_id: conversation_id.to_owned(),
                user_id: self.user_id,
                conversation_tenant_id: self.tenant_id,
                tool_tenant_id: self.tenant_id,
                content: content.to_owned(),
                turn_id: ConversationTurnId::new(),
                ambient_context: None,
                quote: None,
                channel_type: "web",
                transport: Transport::WebApp,
                is_direct_message: true,
                ambient_group_fallback: false,
                command_persistence: CommandPersistence::Always,
                sender_id: None,
                caller: None,
                hooks: PipelineHooks::none(),
                grant: OAuthScope::self_grant(),
            },
            &SurfaceProfile::resolve(&SurfaceRequest {
                surface: SurfaceId::Web,
                locale: locale.to_owned(),
                transport: None,
                prose_contract: None,
            }),
        )
        .await
        .expect("the turn is served");
        self.provider
            .system_prompt_since(before, &self.ctx.tool_discipline_prompt)
    }

    fn language(&self, locale: &str) -> String {
        self.ctx
            .messaging_strings_registry
            .get(KEY_TURN_LANGUAGE, locale)
    }

    fn guardrails(&self) -> String {
        let block = self.ctx.prompt_registry.progression_guardrails_prompt();
        assert!(
            !block.trim().is_empty(),
            "premise: the registry ships a progression-guardrails block"
        );
        block
    }
}

/// Byte offset of a block that must be on the wire exactly once.
fn sole_offset(prompt: &str, block: &str, name: &str) -> usize {
    let count = prompt.matches(block).count();
    assert_eq!(
        count, 1,
        "expected {name} on the wire exactly once, found {count}"
    );
    prompt.find(block).unwrap()
}

/// Assert that from `from` on, the hardened prompt is exactly `expected`
/// followed by the canary — no block missing, reordered, repeated or added.
///
/// The canary is read back from the prompt itself and re-applied to
/// `expected` with the function that wrote it, so the comparison holds
/// whatever the token is.
fn assert_closes_with(prompt: &str, from: &str, expected: &str) {
    let start = sole_offset(prompt, from, "the block the tail is measured from");
    let canary = extract_canary_marker(prompt).expect("the prompt on the wire is hardened");
    let wanted = inject_canary_marker(expected, canary);
    let actual = &prompt[start..];
    assert!(
        actual.starts_with(&wanted),
        "the prompt does not close the way it must.\n--- on the wire ---\n{}\n--- expected ---\n{wanted}",
        actual
            .chars()
            .take(wanted.chars().count() + 600)
            .collect::<String>()
    );
}

/// An ordinary turn with no agent bound closes with, in order and with nothing
/// else: tool discipline, the visual contract, the turn's task, the turn's
/// language, the identity anchor, the canary.
///
/// Three guards in one string. The slot is never empty — the task is there
/// (2026-08-05). The task sits below every behavioural block and only the
/// language and the anchor follow it (2026-07-24). The anchor is the last
/// platform block before the prompt is hardened (2026-07-25).
#[tokio::test]
async fn an_ordinary_turn_closes_with_its_task_its_language_and_the_anchor() {
    let fx = setup("wire-ordinary@test.com").await;
    let conv = fx.conversation(None).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    assert_closes_with(
        &prompt,
        &fx.ctx.tool_discipline_prompt,
        &format!(
            "{}\n\n{}{TURN_DIRECTIVE}\n\n{}\n\n{IDENTITY_ANCHOR}",
            fx.ctx.tool_discipline_prompt,
            fx.ctx.visual_blocks_prompt,
            fx.language("fr"),
        ),
    );
    assert!(
        !prompt.contains(INTERVIEW_MARKER) && !prompt.contains(RELEASE_MARKER),
        "the slot's arms are alternatives: an ordinary turn carries one directive"
    );
}

/// The same close on an agent-bound turn — the path whose missing anchor WAS
/// the 2026-07-25 bug, since a bound agent's persona replaces the one prompt
/// that says who the assistant is.
///
/// It adds the two agent-only blocks where they belong: the introduction rides
/// the slot's directive, one line after the task and never in place of it, and
/// the voice anchor sits just ahead of the identity anchor, which stays last.
#[tokio::test]
async fn an_agent_bound_turn_closes_with_the_same_anchor() {
    let fx = setup("wire-agent@test.com").await;
    let agent = fx
        .agent("Coach Trail Laurentides", AgentCategory::Training)
        .await;
    let conv = fx.conversation(Some(&agent)).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    assert!(
        prompt.contains(AGENT_PERSONA),
        "premise: this is the agent-bound path — the agent's own persona is on the wire"
    );
    assert_closes_with(
        &prompt,
        &fx.ctx.tool_discipline_prompt,
        &format!(
            "{}{TURN_DIRECTIVE}{}\n\n{}\n\n{}\n\n{IDENTITY_ANCHOR}",
            fx.ctx.tool_discipline_prompt,
            introduction_directive(&agent.title),
            fx.language("fr"),
            agent_voice_anchor(&agent.slug),
        ),
    );
    assert!(
        !prompt.contains(&fx.ctx.visual_blocks_prompt),
        "an agent granted no visuals is never taught the syntax its fences would be \
         refused for"
    );
}

/// The turn's language is the language of this turn's question, on every turn.
///
/// carnet#159: a francophone athlete got an English answer on a surface that
/// carried no language rule at all, because the rule was inferred from the
/// athlete's words and outweighed by tens of KB of English scaffolding.
/// carnet#825: the rule names the question's language, even when the surface
/// resolved another one, and it is read again on every turn.
#[tokio::test]
async fn the_language_named_is_the_questions_language() {
    let fx = setup("wire-language@test.com").await;
    let (french, english) = (fx.language("fr"), fx.language("en"));
    assert_ne!(
        french, english,
        "premise: the two locales name different languages"
    );

    let conv = fx.conversation(None).await;
    let first = fx.turn(&conv, OPENER, "en").await;
    assert!(
        first.contains(&french) && !first.contains(&english),
        "a French question on an English surface is answered in French"
    );

    let second = fx.turn(&conv, ENGLISH_FOLLOW_UP, "fr").await;
    assert!(
        second.contains(&english) && !second.contains(&french),
        "the language comes from this turn's question, not from the thread's first turn"
    );
}

/// A guided interview owns the slot: its directive replaces the ordinary task,
/// sits below the tool-discipline block, and is followed only by the
/// introduction, the language and the anchors.
///
/// It also takes the two blocks that would argue with it off the prompt — the
/// visual contract, an output contract that contradicts "ask one question",
/// and the progression guardrails, which are pure prompt cost on a turn that
/// prescribes no load.
#[tokio::test]
async fn an_interview_turn_carries_its_directive_last_and_no_competing_block() {
    let fx = setup("wire-interview@test.com").await;
    let agent = fx
        .agent("Coach Trail Laurentides", AgentCategory::Training)
        .await;
    let conv = fx.conversation(Some(&agent)).await;
    fx.set_flow(
        &conv,
        &OnboardingState::start_now_column(GuidedFlow::Pillars),
    )
    .await;

    let prompt = fx.turn(&conv, "Salut !", "fr").await;

    let probe = directive(&OnboardingTurn {
        target: Some(GuidedTarget::Coverage(CoverageTarget::NorthStar)),
        state: OnboardingState::start(Timestamp::now().to_rfc3339(), GuidedFlow::Pillars),
    });
    assert_closes_with(
        &prompt,
        &fx.ctx.tool_discipline_prompt,
        &format!(
            "{}{probe}{}\n\n{}\n\n{}\n\n{IDENTITY_ANCHOR}",
            fx.ctx.tool_discipline_prompt,
            introduction_directive(&agent.title),
            fx.language("fr"),
            agent_voice_anchor(&agent.slug),
        ),
    );
    assert!(
        !prompt.contains(ORDINARY_MARKER),
        "a guided turn carries the walk's directive instead of the ordinary task, never both"
    );
    assert!(
        !prompt.contains(&fx.guardrails()),
        "an interview asks questions and prescribes no load, so the guardrails stay off it"
    );
}

/// With no agent bound the visual contract is granted on a web turn — the
/// ordinary-turn test shows it there — so its absence here is the walk's doing.
#[tokio::test]
async fn an_interview_turn_withholds_the_visual_contract() {
    let fx = setup("wire-interview-visuals@test.com").await;
    let conv = fx.conversation(None).await;
    fx.set_flow(
        &conv,
        &OnboardingState::start_now_column(GuidedFlow::Pillars),
    )
    .await;

    let prompt = fx.turn(&conv, "Salut !", "fr").await;

    assert!(
        prompt.contains(INTERVIEW_MARKER),
        "premise: the walk owns this turn"
    );
    assert!(
        !prompt.contains(&fx.ctx.visual_blocks_prompt),
        "an output contract contradicts the profile-building directive it would precede"
    );
}

/// The withholding is about the flow being an interview, not about a flow
/// being active: the fortnight rail exists to write two weeks of plan, and a
/// plan is what the visual contract renders.
///
/// No agent is bound, so the grant is the platform baseline — the same one the
/// ordinary-turn test reads the contract from. The interview test above and
/// this one differ in the flow alone, which is what makes the pair a guard on
/// the gate rather than on the grant.
#[tokio::test]
async fn a_flow_that_writes_a_plan_keeps_the_visual_contract() {
    let fx = setup("wire-fortnight-visuals@test.com").await;
    let conv = fx.conversation(None).await;
    fx.set_flow(
        &conv,
        &OnboardingState::start_now_column(GuidedFlow::Fortnight),
    )
    .await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    assert!(
        prompt.contains(FORTNIGHT_MARKER) && !prompt.contains(INTERVIEW_MARKER),
        "premise: the fortnight rail owns this turn, and it is not an interview"
    );
    let tool_discipline = sole_offset(&prompt, &fx.ctx.tool_discipline_prompt, "tool discipline");
    let visual_contract = sole_offset(&prompt, &fx.ctx.visual_blocks_prompt, "the visual contract");
    let brief = sole_offset(&prompt, FORTNIGHT_MARKER, "the fortnight brief");
    assert!(
        tool_discipline < visual_contract && visual_contract < brief,
        "a flow that writes a plan keeps the contract it draws the plan with, above \
         the brief that owns the slot"
    );
}

/// The turn after an interview ends carries the directive that revokes the
/// interview's rules, in the interview directive's own slot, once.
///
/// 2026-07-28: an agent told an athlete it could not save his plan 48 seconds
/// after a completed calibration, having never called the tool. A retraction
/// placed anywhere above the slot loses the recency contest the prohibition
/// won for eight turns.
#[tokio::test]
async fn the_turn_after_an_interview_carries_the_release_in_the_same_slot_once() {
    let fx = setup("wire-release@test.com").await;
    let conv = fx.conversation(None).await;
    let now = Timestamp::now().to_rfc3339();
    let retired = OnboardingState::start(now.clone(), GuidedFlow::Calibration)
        .completed(now)
        .to_column()
        .unwrap();
    fx.set_flow(&conv, &retired).await;

    let released = fx.turn(&conv, OPENER, "fr").await;
    assert_closes_with(
        &released,
        &fx.ctx.tool_discipline_prompt,
        &format!(
            "{}\n\n{}{}\n\n{}\n\n{IDENTITY_ANCHOR}",
            fx.ctx.tool_discipline_prompt,
            fx.ctx.visual_blocks_prompt,
            release_directive(Some(&retired)),
            fx.language("fr"),
        ),
    );
    assert!(
        !released.contains(ORDINARY_MARKER) && !released.contains(INTERVIEW_MARKER),
        "the release is an alternative to the other two directives, never stacked on one"
    );

    let after = fx.turn(&conv, FOLLOW_UP, "fr").await;
    assert!(
        after.contains(ORDINARY_MARKER) && !after.contains(RELEASE_MARKER),
        "the release fires on the turn after the wrap-up, not on every turn from then on"
    );
}

/// What the athlete asked for mid-walk in carnet#1938, in the agent's words.
const PARKED_REQUEST: &str = "a plan for next season";

/// The words of a probe reply that defers the athlete's request.
const PARKING_WORDS: &str = "Noted, I'll come back to your plan as soon as we're done here. \
                             What's the one goal that would make this season a success for you?";

/// The directive's line listing what the walk already keeps for its end.
const KEPT_MARKER: &str = "Already kept for the end";

/// carnet#1938: mid-walk, the athlete asked "Help me build out a plan to get
/// me ready for next season"; the agent answered with the next probe and the
/// request was never seen again.
///
/// An interview reply that defers a request names it in a `dravr-parked`
/// fence. The fence never reaches the athlete or the transcript, the walk's
/// row keeps the request, and the next probe is told it is already kept, so
/// a repeat of it is reassured rather than fenced again.
#[tokio::test]
async fn an_interview_turn_keeps_the_request_it_deferred_for_the_next_probe() {
    let fx = setup("wire-parked@test.com").await;
    let conv = fx.conversation(None).await;
    fx.set_flow(
        &conv,
        &OnboardingState::start_now_column(GuidedFlow::Pillars),
    )
    .await;

    fx.provider.answer_with(&format!(
        "{PARKING_WORDS}\n\n```dravr-parked\n{PARKED_REQUEST}\n```"
    ));
    let first = fx
        .turn(
            &conv,
            "Help me build out a plan to get me ready for next season",
            "en",
        )
        .await;
    assert!(
        first.contains(INTERVIEW_MARKER),
        "premise: the walk owns the turn"
    );
    assert!(
        first.contains("```dravr-parked"),
        "the interview directive teaches the fence"
    );
    assert!(
        !first.contains(KEPT_MARKER),
        "nothing is kept yet on the walk's first probe"
    );

    let user_id = fx.user_id.to_string();
    let chat = &fx.resources.common.repos.chat;
    let messages = chat
        .get_messages(&conv, &user_id, fx.tenant_id)
        .await
        .unwrap();
    let reply = messages
        .iter()
        .rev()
        .find(|row| row.role == "assistant")
        .expect("the probe reply is persisted");
    assert!(
        !reply.content.contains("dravr-parked") && !reply.content.contains(PARKED_REQUEST),
        "the fence is lifted before the reply is stored or shown: {:?}",
        reply.content
    );
    assert!(
        reply.content.contains("I'll come back to your plan"),
        "the reply's own words are delivered: {:?}",
        reply.content
    );

    let walk = |stored: Option<String>| {
        OnboardingState::from_column(stored.as_deref())
            .expect("the walk still owns the conversation")
    };
    let after_first = walk(
        chat.get_conversation(&conv, &user_id, fx.tenant_id)
            .await
            .unwrap()
            .unwrap()
            .onboarding_state,
    );
    assert_eq!(
        after_first.parked,
        [PARKED_REQUEST],
        "bug: the walk's row lost the request the probe reply deferred"
    );
    assert_eq!(after_first.probed.len(), 1, "the probe is still recorded");

    fx.provider
        .answer_with("Great goal. How do you usually fuel your long rides?");
    let second = fx
        .turn(&conv, "Finishing a gran fondo under five hours.", "en")
        .await;
    assert!(
        second.contains(INTERVIEW_MARKER),
        "premise: the walk still owns the turn"
    );
    assert!(
        second.contains(&format!("{KEPT_MARKER}: \"{PARKED_REQUEST}\".")),
        "the next probe is told the request is already kept"
    );

    let after_second = walk(
        chat.get_conversation(&conv, &user_id, fx.tenant_id)
            .await
            .unwrap()
            .unwrap()
            .onboarding_state,
    );
    assert_eq!(
        after_second.parked,
        [PARKED_REQUEST],
        "a probe whose reply defers nothing keeps what earlier turns parked"
    );
    assert_eq!(
        after_second.probed.len(),
        2,
        "bug: the second probe was not recorded"
    );
}

/// An agent not yet introduced in the thread is introduced on whichever
/// directive owns the slot — the release here; the ordinary task and the
/// interview probe in the tests above — one line after it, once.
///
/// carnet#501. The introduction is appended to the result of the slot's choice
/// rather than from inside one arm of it, so no arm can drop it or carry it
/// twice.
#[tokio::test]
async fn the_release_carries_the_introduction_like_every_other_directive() {
    let fx = setup("wire-release-intro@test.com").await;
    let agent = fx
        .agent("Coach Trail Laurentides", AgentCategory::Nutrition)
        .await;
    let conv = fx.conversation(Some(&agent)).await;
    let now = Timestamp::now().to_rfc3339();
    let retired = OnboardingState::start(now.clone(), GuidedFlow::Pillars)
        .completed(now)
        .to_column()
        .unwrap();
    fx.set_flow(&conv, &retired).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    assert_closes_with(
        &prompt,
        &fx.ctx.tool_discipline_prompt,
        &format!(
            "{}{}{}\n\n{}\n\n{}\n\n{IDENTITY_ANCHOR}",
            fx.ctx.tool_discipline_prompt,
            release_directive(Some(&retired)),
            introduction_directive(&agent.title),
            fx.language("fr"),
            agent_voice_anchor(&agent.slug),
        ),
    );
}

/// Only an interview leaves a prohibition behind, so only an interview is
/// released. A fortnight rail that failed to clear its marker must not open
/// the next turn with "the guided interview is over" to an athlete who was
/// never interviewed.
#[tokio::test]
async fn a_retired_flow_that_ran_no_interview_gets_no_release() {
    let fx = setup("wire-no-release@test.com").await;
    let conv = fx.conversation(None).await;
    let now = Timestamp::now().to_rfc3339();
    let retired = OnboardingState::start(now.clone(), GuidedFlow::Fortnight)
        .completed(now)
        .to_column()
        .unwrap();
    fx.set_flow(&conv, &retired).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    assert!(
        prompt.contains(ORDINARY_MARKER) && !prompt.contains(RELEASE_MARKER),
        "a retired fortnight rail leaves an ordinary turn behind, with nothing to revoke"
    );
}

/// The progression guardrails reach a load-prescribing agent's ordinary turn,
/// above the tool-discipline block and everything after it.
///
/// They give up recency on purpose: ~450 tokens of prose landing after an
/// output contract is the contest that derailed the 2026-07-24 walk, and the
/// enforcement that matters is the save-time ramp check.
#[tokio::test]
async fn the_guardrails_sit_above_the_output_format_blocks() {
    let fx = setup("wire-guardrails-order@test.com").await;
    let agent = fx
        .agent("Coach Trail Laurentides", AgentCategory::Training)
        .await;
    let conv = fx.conversation(Some(&agent)).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    let guardrails = sole_offset(&prompt, &fx.guardrails(), "the progression guardrails");
    let tool_discipline = sole_offset(&prompt, &fx.ctx.tool_discipline_prompt, "tool discipline");
    let task = sole_offset(&prompt, TURN_DIRECTIVE, "the turn directive");
    assert!(
        guardrails < tool_discipline && tool_discipline < task,
        "guardrails must precede the tool-discipline block and the turn's directive"
    );
}

/// The suppression is about the flow's nature, not about a flow being active.
/// The fortnight rail exists to WRITE two weeks of plan, so it is the turn
/// that needs the guardrails most.
#[tokio::test]
async fn a_flow_that_writes_a_plan_keeps_the_guardrails() {
    let fx = setup("wire-guardrails-fortnight@test.com").await;
    let agent = fx
        .agent("Coach Trail Laurentides", AgentCategory::Training)
        .await;
    let conv = fx.conversation(Some(&agent)).await;
    fx.set_flow(
        &conv,
        &OnboardingState::start_now_column(GuidedFlow::Fortnight),
    )
    .await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    assert!(
        prompt.contains(FORTNIGHT_MARKER),
        "premise: the fortnight rail owns this turn"
    );
    assert!(
        prompt.contains(&fx.guardrails()),
        "a flow that exists to write a plan is not an interview and keeps the guardrails"
    );
    assert!(
        !prompt.contains(INTERVIEW_MARKER),
        "nor is it handed the interview's block, which forbids the one thing it is for"
    );
}

/// Training, Recovery and Analysis agents prescribe load; the rest do not, and
/// neither does a turn with no agent bound. Charging ~450 tokens on every turn
/// of an agent that never discusses load is the wrong default.
#[tokio::test]
async fn only_load_prescribing_agents_receive_the_guardrails() {
    let fx = setup("wire-guardrails-audience@test.com").await;
    let guardrails = fx.guardrails();

    for (category, prescribes_load) in [
        (AgentCategory::Training, true),
        (AgentCategory::Recovery, true),
        (AgentCategory::Analysis, true),
        (AgentCategory::Nutrition, false),
        (AgentCategory::Recipes, false),
        (AgentCategory::Mobility, false),
        (AgentCategory::Custom, false),
    ] {
        let agent = fx
            .agent(&format!("Coach {}", category.as_str()), category)
            .await;
        let conv = fx.conversation(Some(&agent)).await;
        let prompt = fx.turn(&conv, OPENER, "fr").await;
        assert_eq!(
            prompt.contains(&guardrails),
            prescribes_load,
            "a {} agent: guardrails on the wire must be {prescribes_load}",
            category.as_str()
        );
    }

    let unbound = fx.conversation(None).await;
    let prompt = fx.turn(&unbound, OPENER, "fr").await;
    assert!(
        !prompt.contains(&guardrails),
        "the guardrails bound how an agent prescribes; a turn with none bound gets nothing"
    );
}

/// The block is whatever the prompt registry holds when the turn runs, so a
/// contremaitre edit reaches the next turn with no redeploy — and an entry
/// emptied there appends nothing, not a blank section.
#[tokio::test]
async fn the_guardrails_are_read_from_the_registry_on_every_turn() {
    const EDITED: &str = "## Progression\nNever raise weekly load by more than a tenth.";
    /// Heads the block rendered just above where the guardrails are appended.
    const TOOL_INDEX_HEADING: &str = "## Your tools";

    let fx = setup("wire-guardrails-registry@test.com").await;
    let agent = fx
        .agent("Coach Trail Laurentides", AgentCategory::Training)
        .await;
    let registry = &fx.ctx.prompt_registry;
    // Everything from the tool index down to the tool-discipline block: the
    // stretch the guardrails are appended into, clear of the clock stamp in
    // the contract that leads the prompt.
    let stretch = |prompt: &str| {
        let from = sole_offset(prompt, TOOL_INDEX_HEADING, "the tool index");
        let to = sole_offset(prompt, &fx.ctx.tool_discipline_prompt, "tool discipline");
        prompt[from..to].to_owned()
    };

    registry.update_system_prompt(
        "progression_guardrails",
        EDITED.to_owned(),
        "edited".to_owned(),
    );
    let conv = fx.conversation(Some(&agent)).await;
    let edited = stretch(&fx.turn(&conv, OPENER, "fr").await);
    assert!(
        edited.contains(&format!("\n\n{EDITED}\n\n")),
        "the turn after a registry edit must carry the edited block"
    );

    registry.update_system_prompt(
        "progression_guardrails",
        " \n".to_owned(),
        "emptied".to_owned(),
    );
    let conv = fx.conversation(Some(&agent)).await;
    let emptied = stretch(&fx.turn(&conv, OPENER, "fr").await);
    assert_eq!(
        emptied,
        edited.replace(&format!("\n\n{EDITED}"), ""),
        "an empty registry entry must append nothing — the prompt is the edited one with \
         the block and its separator gone"
    );
}

/// The prompt states the tool boundary and indexes exactly the tools the chat
/// surface serves.
///
/// A prose list used to be generated here from the user-visible schema set
/// while the declarations came from the chat-callable one, so it advertised
/// agent CRUD and config writes the agent could not call.
#[tokio::test]
async fn the_tool_index_names_exactly_what_the_chat_surface_serves() {
    let fx = setup("wire-tool-index@test.com").await;
    let registry = &fx.ctx.tool_registry;
    // What this caller's web turn is offered: the chat-callable set as the
    // one catalogue narrows it for an athlete with no role (a tool that
    // needs an athlete to name is not theirs, carnet#1511).
    let callable: Vec<String> = chat_catalogue::offered_schemas(
        registry,
        &chat_catalogue::TurnListing::new(
            TurnSeat::Subject,
            chat_catalogue::SwitchedOff::default(),
        ),
        chat_catalogue::OfferedTo {
            transport: Some(Transport::WebApp),
            grant: &OAuthScope::self_grant(),
            role: CallerRole::default(),
            readers: chat_catalogue::TurnReaders::CallerAlone,
            member_reads: MemberReads::default(),
        },
        &fx.ctx.config,
    )
    .into_iter()
    .map(|schema| schema.name)
    .collect();
    let visible_only: Vec<String> = registry
        .athlete_audience_schemas()
        .into_iter()
        .map(|schema| schema.name)
        .filter(|name| !callable.contains(name))
        .collect();
    assert!(
        !callable.is_empty() && !visible_only.is_empty(),
        "premise: the registry holds tools the agent can call and tools it can only see"
    );

    let conv = fx.conversation(None).await;
    let prompt = fx.turn(&conv, OPENER, "fr").await;
    // The pipeline's own decision: the admin's switch and the turn's model.
    let on_demand = fx.ctx.config.chat_tools.defer_tools
        && chat_catalogue::defers_on(&fx.ctx.config.llm_chain.head_model().unwrap_or_default());

    assert!(
        prompt.contains(&format!(
            "{TOOL_BOUNDARY}{}",
            render_tool_index(&callable, on_demand)
        )),
        "the boundary statement is followed by the index of chat-callable tools, rendered \
         from that one set — so none of {visible_only:?} is advertised"
    );
    sole_offset(&prompt, "## Your tools", "the tool index");
}

/// The FTP the athlete saved reaches the prompt as an anchor of the athlete
/// context, with its source and day, above the turn's task (carnet#2094).
///
/// Live 2026-12-12 the agent told an athlete twice that it had no FTP for
/// him, while the 250 W he had saved with `set_physiology` on 2026-11-29 was
/// loaded on every turn and dropped before the prompt was built.
#[tokio::test]
async fn a_saved_ftp_reaches_the_athlete_context_above_the_turns_task() {
    let fx = setup("wire-physiology@test.com").await;
    let mut profile = UserPhysiologicalProfile::new(fx.user_id, SportType::Ride);
    profile.ftp_watts = Some(250);
    profile.threshold_stated_on.ftp_watts = Some(CivilDate::from_ymd(2026, 11, 29).unwrap());
    fx.resources
        .common
        .repos
        .user_physiological_profile
        .upsert_user_physiological_profile(fx.tenant_id, fx.user_id, &profile)
        .await
        .unwrap();
    let conv = fx.conversation(None).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    let section = sole_offset(&prompt, "## Physiology anchors", "the physiology section");
    let ftp = sole_offset(
        &prompt,
        ">Anchor: FTP 250 W, the athlete's own value. (ride, as of 2026-11-29)</user_fact>",
        "the saved FTP, fenced with its family and day, worded by the shared anchor sentence",
    );
    let task = sole_offset(&prompt, ORDINARY_MARKER, "the turn's task");
    assert!(
        section < ftp && ftp < task,
        "bug: the saved FTP must sit in the physiology section, above the turn's task that \
         points the agent at it"
    );
}

/// A per-sport anchor the athlete stated as theirs reaches the prompt as their
/// own value; the same number stored as an estimate, and one their coach set,
/// do not (carnet#2119).
#[tokio::test]
async fn a_stated_per_sport_ftp_reaches_the_athlete_context_as_their_own_value() {
    let fx = setup("wire-stated-anchor@test.com").await;
    let day = CivilDate::from_ymd(2026, 11, 29).unwrap();
    let anchor = |name, kind, origin: &str, value| SportAnchor {
        sport: SportFamily::Ride,
        anchor: name,
        kind,
        value: AnchorValue {
            value,
            low: None,
            high: None,
            origin: Some(origin.to_owned()),
            as_of: Some(day),
            method: None,
            confidence: AnchorConfidence::Low,
        },
    };
    // The athlete's own FTP goes in through the tool, naming no kind or method.
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&fx.resources);
    let ctx = ToolContext::new()
        .with_user(fx.user_id.to_string())
        .with_tenant(fx.tenant_id.to_string())
        .with_auth_method("jwt_bearer");
    let saved = SetPhysiologyTool
        .execute(
            &runtime,
            &ctx,
            json!({ "sport_anchors": [
                { "sport": "ride", "anchor": "ftp", "value": 250, "measured_on": "2026-11-29" }
            ]}),
        )
        .await
        .structured_content
        .expect("the tool answers with structured content");
    assert_eq!(saved["saved"], true, "fixture: the FTP was saved: {saved}");
    let profiles = &fx.resources.common.repos.user_physiological_profile;
    for stored in [
        anchor(
            SportAnchorName::Map,
            MeasurementKind::Estimated,
            "athlete",
            380.0,
        ),
        anchor(
            SportAnchorName::CriticalPower,
            MeasurementKind::Estimated,
            COACH_STATED_ORIGIN,
            300.0,
        ),
    ] {
        profiles
            .upsert_sport_anchor(fx.tenant_id, fx.user_id, &stored)
            .await
            .unwrap();
    }
    let conv = fx.conversation(None).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    sole_offset(
        &prompt,
        "Anchor: FTP 250 W, the athlete's own value. (ride, as of 2026-11-29)",
        "the stated FTP, worded as the athlete's own value",
    );
    for plain in [
        "380 W, the athlete's own value",
        "300 W, the athlete's own value",
    ] {
        assert!(
            !prompt.contains(plain),
            "bug: an estimate or a coach's value reads as a plain number the athlete stated: {plain}"
        );
    }
    sole_offset(
        &prompt,
        "about 380 W (estimate)",
        "the athlete's estimated MAP",
    );
    sole_offset(
        &prompt,
        "about 300 W (estimate), set by a coach",
        "the coach's critical power",
    );
}

/// A critical power, critical speed, W′ and D′ the athlete gives with no kind
/// reach the prompt as their own value, and a stated range reads as the range
/// (carnet#2119).
#[tokio::test]
async fn plain_critical_power_values_and_a_stated_range_reach_the_prompt_as_their_own() {
    let fx = setup("wire-stated-plain@test.com").await;
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(&fx.resources);
    let ctx = ToolContext::new()
        .with_user(fx.user_id.to_string())
        .with_tenant(fx.tenant_id.to_string())
        .with_auth_method("jwt_bearer");
    let saved = SetPhysiologyTool
        .execute(
            &runtime,
            &ctx,
            json!({
                "critical_power_watts": 250, "critical_speed_mps": 4.0,
                "w_prime_joules": 20000, "d_prime_meters": 150.0,
                "sport_anchors": [
                    { "sport": "ride", "anchor": "map", "value": 380, "low": 370, "high": 390,
                      "measured_on": "2026-11-29" }
                ]
            }),
        )
        .await
        .structured_content
        .expect("the tool answers with structured content");
    assert_eq!(
        saved["saved"], true,
        "fixture: the values were saved: {saved}"
    );
    let conv = fx.conversation(None).await;

    let prompt = fx.turn(&conv, OPENER, "fr").await;

    for read in [
        "critical power 250 W, the athlete's own value.",
        "critical speed 4:10/km, the athlete's own value.",
        "W′ 20000 J, the athlete's own value.",
        "D′ 150 m, the athlete's own value.",
        "MAP 370–390 W, the athlete's own value.",
    ] {
        assert!(
            prompt.contains(read),
            "bug: the prompt does not carry `{read}`: {prompt}"
        );
    }
    assert!(
        !prompt.contains("(estimate)"),
        "bug: a value the athlete gave reads as an estimate: {prompt}"
    );
}
