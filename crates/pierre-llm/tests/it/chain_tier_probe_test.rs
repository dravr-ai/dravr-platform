// ABOUTME: The boot probe asks each HTTP tier alone, at once, and never a tier that starts a process
// ABOUTME: Builds real chains of scripted runners tagged with a provider kind and reads the BootProbe
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A call through a chain exercises only the first tier that answers. On
//! 2026-09-21 `claude_code` answered "Not logged in" on 17 of 17 turns while its
//! version check passed, and nothing said the tier was dead until it was the
//! only one left. `probe_and_bench_boot_tiers` asks each tier on its own.
//!
//! It runs before the listener binds, so it asks only the tiers that answer
//! over HTTP: a Copilot runtime or CLI child started there would outlive the
//! probe and run with no request to give it CPU under Cloud Run's `cpu_idle`
//! (carnet#1352). Those tiers start in the first turn that reaches them.
//!
//! No tier here fails *through* the chain, so the process-global chain guard is
//! never touched and the tests cannot reroute one another.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use embacle::types::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider as EmbacleLlmProvider,
    RunnerError,
};
use pierre_llm::config::LlmProviderType;
use pierre_llm::health::{BootVerdict, SkipReason, SkippedTier, TierProbe};
use pierre_llm::tier_bench::probe_request;
use pierre_llm::{ChatProvider, EmbacleProvider, QuotaCooldowns};
use tokio::time::sleep;

use crate::chain_guard_lock::fresh_chain_guard;

/// The budget each tier gets in the tests that do not exercise it.
const PER_TIER: Duration = Duration::from_secs(5);

/// What a scripted tier does when asked.
#[derive(Clone, Copy)]
enum Behaviour {
    /// Answers with this text.
    Answers(&'static str),
    /// Fails with a provider fault, which the chain falls through on.
    Fails(&'static str),
    /// Rejects the request itself, the shape of a spent Anthropic credit.
    Rejects,
    /// Answers after this long.
    AnswersAfter(Duration),
}

struct Scripted {
    label: &'static str,
    behaviour: Behaviour,
    calls: Arc<AtomicUsize>,
    models: Vec<String>,
}

impl Scripted {
    fn tier(
        label: &'static str,
        kind: LlmProviderType,
        behaviour: Behaviour,
    ) -> (EmbacleProvider, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = Self {
            label,
            behaviour,
            calls: Arc::clone(&calls),
            models: vec![format!("{label}-model")],
        };
        (
            EmbacleProvider::from_runner(Box::new(runner), label).of_kind(kind),
            calls,
        )
    }

    fn answer(&self, text: &str) -> ChatResponse {
        ChatResponse {
            replay_blocks: None,
            content: text.to_owned(),
            model: self.models[0].clone(),
            usage: None,
            finish_reason: Some("stop".to_owned()),
            warnings: None,
            tool_calls: None,
        }
    }
}

#[async_trait::async_trait]
impl EmbacleLlmProvider for Scripted {
    fn name(&self) -> &'static str {
        self.label
    }

    fn display_name(&self) -> &str {
        self.label
    }

    fn capabilities(&self) -> LlmCapabilities {
        LlmCapabilities::SYSTEM_MESSAGES
    }

    fn default_model(&self) -> &str {
        &self.models[0]
    }

    fn available_models(&self) -> &[String] {
        &self.models
    }

    async fn complete(&self, _request: &ChatRequest) -> Result<ChatResponse, RunnerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.behaviour {
            Behaviour::Answers(text) => Ok(self.answer(text)),
            Behaviour::Fails(reason) => Err(RunnerError::internal(reason)),
            Behaviour::Rejects => Err(RunnerError::invalid_request(
                "Your credit balance is too low to access the Anthropic API.",
            )),
            Behaviour::AnswersAfter(delay) => {
                sleep(delay).await;
                Ok(self.answer("pong"))
            }
        }
    }

    async fn complete_stream(&self, _request: &ChatRequest) -> Result<ChatStream, RunnerError> {
        Err(RunnerError::internal("not streamed in this test"))
    }

    async fn health_check(&self) -> Result<bool, RunnerError> {
        // The version-probe shape: the binary is there, so this says healthy
        // whatever a completion would do.
        Ok(true)
    }
}

fn chain(tiers: Vec<EmbacleProvider>) -> ChatProvider {
    ChatProvider::Embacle(EmbacleProvider::chain(tiers, QuotaCooldowns::default()).expect("tiers"))
}

#[tokio::test]
async fn a_dead_tier_behind_a_live_one_is_reported() {
    let _chain_guard = fresh_chain_guard().await;
    let (primary, primary_calls) = Scripted::tier(
        "anthropic",
        LlmProviderType::Anthropic,
        Behaviour::Answers("pong"),
    );
    let (secondary, secondary_calls) = Scripted::tier(
        "gemini",
        LlmProviderType::Gemini,
        Behaviour::Fails("Not logged in"),
    );
    let (tertiary, tertiary_calls) =
        Scripted::tier("groq", LlmProviderType::Groq, Behaviour::Answers("pong"));
    let chain = chain(vec![primary, secondary, tertiary]);

    // Through the chain the dead tier is invisible: the primary answers, the
    // version-shaped health check passes, and the secondary is never asked.
    assert!(chain.health_check().await.expect("health check runs"));
    let through_chain = chain
        .complete(&probe_request())
        .await
        .expect("the primary answers");
    assert_eq!(
        through_chain.model, "anthropic-model",
        "through the chain the primary tier answers"
    );
    assert_eq!(secondary_calls.load(Ordering::SeqCst), 0);

    let boot = chain.probe_and_bench_boot_tiers(PER_TIER, None).await;

    assert_eq!(
        boot.probed.len(),
        3,
        "every tier is asked, not only the first to answer"
    );
    assert_eq!(
        boot.probed[0],
        TierProbe {
            provider: "anthropic",
            position: 0,
            outcome: Ok("anthropic-model".to_owned()),
        }
    );
    assert_eq!(
        boot.probed[1].provider, "gemini",
        "the second probe reports the dead gemini tier"
    );
    assert_eq!(
        boot.probed[1].position, 1,
        "the dead tier is reported at its chain position"
    );
    let error = boot.probed[1]
        .outcome
        .as_ref()
        .expect_err("the dead tier is reported");
    assert!(
        error.contains("Not logged in"),
        "the tier's own reason must survive, got: {error}"
    );
    assert_eq!(
        boot.probed[2],
        TierProbe {
            provider: "groq",
            position: 2,
            outcome: Ok("groq-model".to_owned()),
        },
        "a dead tier must not stop the tiers behind it from being asked"
    );
    assert!(
        !chain.is_tier_benched("gemini"),
        "a provider fault is reported, never benched"
    );

    // Each tier was asked alone: exactly once by the probe, and the dead
    // tier's failure did not spill into a call on its neighbours.
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        2,
        "once through the chain, once alone"
    );
    assert_eq!(secondary_calls.load(Ordering::SeqCst), 1);
    assert_eq!(tertiary_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_tier_that_answers_with_nothing_is_not_healthy() {
    let (primary, _) = Scripted::tier(
        "anthropic",
        LlmProviderType::Anthropic,
        Behaviour::Answers("pong"),
    );
    let (secondary, _) =
        Scripted::tier("gemini", LlmProviderType::Gemini, Behaviour::Answers("   "));
    let chain = chain(vec![primary, secondary]);

    let boot = chain.probe_and_bench_boot_tiers(PER_TIER, None).await;

    assert_eq!(
        boot.probed[1].outcome,
        Err("empty completion".to_owned()),
        "the chain passes an empty completion over, so the probe must not call it healthy"
    );
}

/// The boot probe runs before the listener binds, so it never starts a
/// Copilot runtime child there: that tier is skipped, and a dead HTTP head
/// with nothing else asked leaves the verdict to the first turn.
#[tokio::test]
async fn the_boot_probe_never_asks_a_tier_that_starts_a_process() {
    let (head, head_calls) =
        Scripted::tier("anthropic", LlmProviderType::Anthropic, Behaviour::Rejects);
    let (sdk, sdk_calls) = Scripted::tier(
        "copilot_sdk",
        LlmProviderType::CopilotSdk,
        Behaviour::Answers("pong"),
    );
    let (cli, cli_calls) = Scripted::tier(
        "claude_code",
        LlmProviderType::ClaudeCode,
        Behaviour::Answers("pong"),
    );
    let chain = chain(vec![head, sdk, cli]);

    let boot = chain.probe_and_bench_boot_tiers(PER_TIER, None).await;

    assert_eq!(
        sdk_calls.load(Ordering::SeqCst),
        0,
        "no Copilot child at boot"
    );
    assert_eq!(cli_calls.load(Ordering::SeqCst), 0, "no CLI child at boot");
    assert_eq!(
        boot.skipped,
        [
            SkippedTier {
                provider: "copilot_sdk",
                position: 1,
                reason: SkipReason::StartsAProcess,
            },
            SkippedTier {
                provider: "claude_code",
                position: 2,
                reason: SkipReason::StartsAProcess,
            },
        ],
        "both process-spawning tiers are skipped at their positions"
    );
    assert_eq!(
        head_calls.load(Ordering::SeqCst),
        1,
        "the HTTP head is asked once at boot"
    );
    assert!(
        chain.is_tier_benched("anthropic"),
        "a head that rejects ping is benched"
    );
    assert_eq!(
        boot.verdict(),
        BootVerdict::Unknown,
        "a skipped tier may serve, so the first turn is the probe"
    );
}

/// A runner of no kind — a pooled CLI account, a scripted runner — cannot be
/// told from one that spawns, so it is not asked either.
#[tokio::test]
async fn the_boot_probe_skips_a_tier_of_no_kind() {
    let (head, head_calls) = Scripted::tier(
        "anthropic",
        LlmProviderType::Anthropic,
        Behaviour::Answers("pong"),
    );
    let untagged = EmbacleProvider::from_runner(
        Box::new(Scripted {
            label: "claude_code#2",
            behaviour: Behaviour::Answers("pong"),
            calls: Arc::new(AtomicUsize::new(0)),
            models: vec!["claude_code#2-model".to_owned()],
        }),
        "claude_code#2",
    );
    let chain = chain(vec![head, untagged]);

    let boot = chain.probe_and_bench_boot_tiers(PER_TIER, None).await;

    assert_eq!(
        head_calls.load(Ordering::SeqCst),
        1,
        "the HTTP head is asked once at boot"
    );
    assert_eq!(
        boot.skipped,
        [SkippedTier {
            provider: "claude_code#2",
            position: 1,
            reason: SkipReason::StartsAProcess,
        }],
        "a tier of no kind is skipped, not asked"
    );
    assert_eq!(
        boot.verdict(),
        BootVerdict::Healthy {
            served_by: "anthropic-model".to_owned()
        },
        "the answering head makes the boot healthy despite the skipped tier"
    );
}

/// Every tier is HTTP, every one asked, none answers: only then does the boot
/// read `Unhealthy`.
#[tokio::test]
async fn an_all_http_chain_where_nothing_answers_boots_unhealthy() {
    let (head, _) = Scripted::tier("anthropic", LlmProviderType::Anthropic, Behaviour::Rejects);
    let (gemini, _) = Scripted::tier(
        "gemini",
        LlmProviderType::Gemini,
        Behaviour::Fails("overloaded"),
    );
    let chain = chain(vec![head, gemini]);

    let boot = chain.probe_and_bench_boot_tiers(PER_TIER, None).await;

    let BootVerdict::Unhealthy { error } = boot.verdict() else {
        panic!("every tier was asked and none answered");
    };
    assert!(error.contains("anthropic:"), "got: {error}");
    assert!(error.contains("overloaded"), "got: {error}");
}

/// A solo HTTP provider is its own only tier: asked once, since no chain
/// round-trip follows the boot probe any more. A solo provider that spawns is
/// left to the first turn.
#[tokio::test]
async fn a_solo_provider_is_its_own_only_tier() {
    let (solo, calls) = Scripted::tier(
        "gemini",
        LlmProviderType::Gemini,
        Behaviour::Answers("pong"),
    );
    let boot = ChatProvider::Embacle(solo)
        .probe_and_bench_boot_tiers(PER_TIER, None)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a solo HTTP provider is asked exactly once"
    );
    assert_eq!(
        boot.verdict(),
        BootVerdict::Healthy {
            served_by: "gemini-model".to_owned()
        },
        "a solo HTTP provider that answers makes the boot healthy"
    );

    let (sdk, sdk_calls) = Scripted::tier(
        "copilot_sdk",
        LlmProviderType::CopilotSdk,
        Behaviour::Answers("pong"),
    );
    let boot = ChatProvider::Embacle(sdk)
        .probe_and_bench_boot_tiers(PER_TIER, None)
        .await;
    assert_eq!(
        sdk_calls.load(Ordering::SeqCst),
        0,
        "a solo provider that spawns a process is never asked at boot"
    );
    assert_eq!(
        boot.verdict(),
        BootVerdict::Unknown,
        "an unasked solo provider leaves the verdict to the first turn"
    );
}

/// The tiers are asked at once, so the probe costs the slowest one, not their
/// sum: it holds up the listener on a scale-from-zero start.
#[tokio::test]
async fn the_boot_tiers_are_asked_concurrently() {
    let delay = Duration::from_millis(400);
    let (head, _) = Scripted::tier(
        "anthropic",
        LlmProviderType::Anthropic,
        Behaviour::AnswersAfter(delay),
    );
    let (gemini, _) = Scripted::tier(
        "gemini",
        LlmProviderType::Gemini,
        Behaviour::AnswersAfter(delay),
    );
    let chain = chain(vec![head, gemini]);

    let started = Instant::now();
    let boot = chain.probe_and_bench_boot_tiers(PER_TIER, None).await;
    let took = started.elapsed();

    assert!(
        took < delay * 2,
        "two tiers of {delay:?} each took {took:?}"
    );
    assert!(
        boot.probed.iter().all(|probe| probe.outcome.is_ok()),
        "every concurrently asked tier answers"
    );
}

/// A tier that outlasts its budget failed with a timeout, which is a provider
/// fault: reported, never benched, and the probe does not wait for it.
#[tokio::test]
async fn a_tier_past_its_budget_is_a_timeout_and_is_not_benched() {
    let (head, _) = Scripted::tier(
        "anthropic",
        LlmProviderType::Anthropic,
        Behaviour::AnswersAfter(Duration::from_secs(30)),
    );
    let (gemini, _) = Scripted::tier(
        "gemini",
        LlmProviderType::Gemini,
        Behaviour::Answers("pong"),
    );
    let chain = chain(vec![head, gemini]);

    let started = Instant::now();
    let boot = chain
        .probe_and_bench_boot_tiers(Duration::from_millis(50), None)
        .await;

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the probe does not wait for a tier past its budget"
    );
    let error = boot.probed[0]
        .outcome
        .as_ref()
        .expect_err("the slow tier timed out");
    assert!(error.contains("boot probe"), "got: {error}");
    assert!(
        !chain.is_tier_benched("anthropic"),
        "a timed-out tier is a provider fault and is not benched"
    );
    assert_eq!(
        boot.verdict(),
        BootVerdict::Healthy {
            served_by: "gemini-model".to_owned()
        },
        "the tier that answered in budget makes the boot healthy"
    );
}
