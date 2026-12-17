// ABOUTME: The one platform facade over every embacle runner: HTTP provider, CLI subprocess, Copilot turn provider, quota router, or a fallback chain over them
// ABOUTME: Env-driven construction, the chain assembly, the headless turn handle, and RunnerError-to-AppError bridging
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;
use std::env;
use std::fmt;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use embacle::auth::check_readiness;
use embacle::config::parse_timeout;
use embacle::pool::{credential_env_key, PooledTier};
use embacle::quota_http::AnthropicUsageChecker;
use embacle::router::{Backend, PreferInOrder, RouterProvider};
use embacle::types::LlmProvider as EmbacleLlmProvider;
use embacle::{
    validate_capabilities, ClaudeCodeRunner, CliRunnerType, ClineCliRunner, CodexCliRunner,
    ContinueCliRunner, CopilotHeadlessConfig, CopilotHeadlessRunner, CopilotRunner,
    CopilotSdkConfig, CopilotSdkRunner, CursorAgentRunner, FallbackProvider, GeminiCliRunner,
    GooseCliRunner, HeadlessTurnProvider, KiloCliRunner, KiroCliRunner, OpenAiCompatibleConfig,
    OpenAiCompatibleProvider, OpenCodeRunner, QuotaCooldowns, ResponsePolicy, RunnerConfig,
    WarpCliRunner,
};
use futures_util::StreamExt;
use pierre_core::http_client::llm_inner_client;
use pierre_core::models::llm_account::llm_account_key;
use tracing::field::Empty;
use tracing::{info, info_span, warn, Instrument, Span};

use super::{
    ChatRequest, ChatResponse, ChatStream, LlmCapabilities, LlmProvider, TokenUsage,
    ToolStreamEvent, ToolTurnStream,
};
use crate::account_ledger::AccountLedger;
use crate::chain_guard::copilot_headroom_checker;
use crate::chain_observer::ChainObserver;
use crate::config::{
    account_env_key, ChainEntry, HttpProvider, LlmProviderType, ProviderConstruction,
};
use crate::errors::AppError;
use crate::http_env;
use crate::provider::ChatProvider;
use crate::router_store;
use crate::served_tier::{observe_served_tier, record_served_tier};
use crate::stage::{LlmStage, StageModels};
use crate::tier_bench::TierBench;

/// The platform's one facade over an embacle runner.
///
/// Every provider the platform can talk to is an embacle
/// [`LlmProvider`](EmbacleLlmProvider): the HTTP APIs (Gemini, Cohere, Groq,
/// `OpenRouter`, any OpenAI-compatible endpoint), the CLI subprocess runners,
/// the two Copilot turn providers (ACP and the Rust SDK), the quota router, and
/// a [`FallbackProvider`] chain over any of them. This type presents whichever
/// one it holds behind the platform [`LlmProvider`] trait, bridging
/// `RunnerError` to [`AppError`].
///
/// A chain reports its **head** tier's identity: `name()` is what
/// `llm_usage.provider` and the price table are keyed on, and
/// `capabilities()` is what routes a turn to the native-function-calling loop
/// or the headless one. Reporting the union of the tiers would send Copilot
/// turns down the API loop.
pub struct EmbacleProvider {
    /// What `complete()`, `complete_stream()` and `health_check()` call: the
    /// runner itself, or the fallback chain over the tiers.
    runner: Arc<dyn EmbacleLlmProvider>,
    /// The first tier: what `name()`, `capabilities()`, `default_model()` and
    /// `available_models()` report. The same `Arc` as `runner` when solo.
    head: Arc<dyn EmbacleLlmProvider>,
    /// The head's Copilot turn provider, for `converse()` access — whichever
    /// transport it is, ACP or the SDK.
    turn_provider: Option<Arc<dyn HeadlessTurnProvider>>,
    /// The head's router, when it is one.
    ///
    /// `Box<dyn EmbacleLlmProvider>` cannot be downcast, and dispatch has to ask
    /// which backend is live on every turn — so the handle is kept here rather
    /// than recovered from `runner`.
    router: Option<Arc<RouterProvider>>,
    /// Cached display name (embacle returns `&str`, the platform trait needs `&'static str`)
    cached_display_name: &'static str,
    /// The chain minus its head, for the tool loops' re-run (see
    /// `run_tail_fallback` in pierre-tool-runtime). `None` when solo.
    fallback_tail: Option<Box<ChatProvider>>,
    /// The provider kind the head was built as, when it was built from one
    /// ([`Self::from_provider_type`], or a scripted runner tagged with
    /// [`Self::of_kind`]). The chain guard reads it to know which tiers spend
    /// the Copilot GitHub token; a runner of no kind spends none it measures.
    kind: Option<LlmProviderType>,
    /// The key this runner's account is known by ([`Self::on_account`]).
    account: Option<String>,
    /// The model each background stage runs on when this is the platform's
    /// head provider ([`ChatProvider::from_chain`]); empty for any other
    /// provider, a tenant's own key included.
    stage_models: StageModels,
    /// The quota cooldown book every [`FallbackProvider`] of this chain —
    /// the full chain and each tail — reads and writes, so a tier refused on
    /// quota is passed over by all of them. The tool loops, which call the
    /// head outside any chain, read and write it too. `None` when built
    /// outside [`Self::chain`].
    cooldowns: Option<QuotaCooldowns>,
    /// The tiers of this chain that cannot answer the probe request (see
    /// [`crate::tier_bench`]), shared exactly as `cooldowns` is. `None` when
    /// built outside [`Self::chain`].
    bench: Option<TierBench>,
    /// Which of the chain's accounts are out, shared like `bench`.
    ledger: Option<AccountLedger>,
}

impl EmbacleProvider {
    /// Build the provider `kind` names from the process environment.
    ///
    /// `model_override` is the model the tier's `PIERRE_LLM_CHAIN` entry names
    /// (`provider=model`), in that provider's own namespace (Copilot's
    /// `claude-sonnet-5.5` is not a model Gemini or the Anthropic API can
    /// resolve). `None` leaves the provider's own env-derived default.
    ///
    /// # Errors
    ///
    /// Returns `AppError` when the runner's binary cannot be resolved, its API
    /// key is unset, or the router rejects its backend set.
    pub async fn from_provider_type(
        kind: LlmProviderType,
        model_override: Option<&str>,
    ) -> Result<Self, AppError> {
        let built = match kind.construction() {
            ProviderConstruction::HttpApi(http) => http_env::build(http, model_override),
            ProviderConstruction::Cli(runner_type) => {
                let config = cli_runner_config(runner_type, model_override)?;
                Ok(Self::build_cli(runner_type, config))
            }
            ProviderConstruction::CopilotHeadless => Ok(Self::build_headless(model_override)),
            ProviderConstruction::CopilotSdk => Ok(Self::build_sdk(model_override)),
            ProviderConstruction::Router => Self::build_router(model_override).await,
            ProviderConstruction::OpenAiApi => Ok(Self::build_openai_api(model_override).await),
        };
        built.map(|provider| {
            let provider = provider.of_kind(kind);
            match account_env_key(kind).and_then(|key| env::var(key).ok()) {
                Some(credential) => provider.on_account(&credential),
                None => provider,
            }
        })
    }

    /// Name the account this runner authenticates as, by its credential: what
    /// its outages are saved under ([`crate::account_ledger`]). Only a digest
    /// is kept. A blank credential names none.
    #[must_use]
    pub fn on_account(mut self, credential: &str) -> Self {
        self.account = (!credential.trim().is_empty()).then(|| llm_account_key(credential));
        self
    }

    /// Record the provider kind this runner is, which decides whether a
    /// chain's guard may pass it over for a low Copilot GitHub budget.
    ///
    /// [`Self::from_provider_type`] tags everything it builds, and a further
    /// Anthropic API account is tagged `anthropic` (it spends no Copilot
    /// token, and the boot probe asks it as the HTTP tier it is). A runner
    /// built any other way — a pooled CLI account on its own token, a
    /// scripted runner — has no kind until tagged, and is never passed over
    /// for that budget.
    #[must_use]
    pub const fn of_kind(mut self, kind: LlmProviderType) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Whether this provider's head spends the token the chain guard measures.
    fn spends_copilot_github_token(&self) -> bool {
        self.kind
            .is_some_and(LlmProviderType::spends_copilot_github_token)
    }

    /// The provider kind the head was built as, `None` for a runner built any
    /// other way (a pooled account on its own token, a scripted runner).
    #[must_use]
    pub const fn kind(&self) -> Option<LlmProviderType> {
        self.kind
    }

    /// Whether the boot probe asks this provider's head: only a head known to
    /// answer over HTTP, starting no process ([`LlmProviderType::spawns_a_process`]).
    ///
    /// A head with no kind — a pooled CLI account, a router, a scripted
    /// runner — is not asked: what it is cannot be told, and asking a runner
    /// that spawns would start a child before the listener binds that then
    /// outlives every request (carnet#1352). Such a tier starts in the first
    /// turn that reaches it.
    #[must_use]
    pub fn probes_at_boot(&self) -> bool {
        self.kind.is_some_and(|kind| !kind.spawns_a_process())
    }

    /// Route this provider's background stages to `stage_models`, each held
    /// to the models this provider's head publishes
    /// ([`StageModels::checked_against`]): a stage whose model the head leaves
    /// out runs on the head's own model, so an id the head would refuse never
    /// sends that stage's calls down the chain.
    ///
    /// The models are the head's: a chain built over this provider clears a
    /// request's model on every hop, so a stage call that falls back runs on
    /// the next tier's own model. [`ChatProvider::from_chain`] is the one
    /// production caller; nothing routes a tenant's own provider.
    #[must_use]
    pub fn with_stage_models(mut self, stage_models: StageModels) -> Self {
        self.stage_models = stage_models.checked_against(&self);
        self
    }

    /// The model `stage` runs on here, or `None` for the head's own model.
    #[must_use]
    pub fn stage_model(&self, stage: LlmStage) -> Option<&str> {
        self.stage_models.model_for(stage)
    }

    /// The model this provider's turns run their tool-calling iterations on,
    /// or `None` for the turn's own model ([`crate::stage::TOOL_ITERATION_ENV`]).
    #[must_use]
    pub fn tool_iteration_model(&self) -> Option<&str> {
        self.stage_models.tool_iteration_model()
    }

    /// Wrap an already-built embacle runner whose rate limit is the
    /// account's quota — a CLI or Copilot runner, the evals' bench candidates,
    /// and tests that script a runner.
    ///
    /// Solo — no chain, no turn provider, no router.
    #[must_use]
    pub fn from_runner(runner: Box<dyn EmbacleLlmProvider>, display_name: &'static str) -> Self {
        let runner: Arc<dyn EmbacleLlmProvider> = Arc::from(runner);
        Self {
            head: Arc::clone(&runner),
            runner,
            turn_provider: None,
            router: None,
            cached_display_name: display_name,
            fallback_tail: None,
            kind: None,
            account: None,
            stage_models: StageModels::inherit_all(),
            cooldowns: None,
            bench: None,
            ledger: None,
        }
    }

    /// Chain `tiers` in order behind one provider.
    ///
    /// The chain is embacle's [`FallbackProvider`] under
    /// [`ResponsePolicy::strict`] — a provider fault or an empty completion
    /// moves the request to the next tier with its model reset; a
    /// deterministic rejection propagates — observed by the platform's
    /// guarded [`ChainObserver`], which passes over a tier that spends the
    /// Copilot GitHub token while that budget is low, passes over the primary
    /// while the breaker is open, and records the primary's outcome on the
    /// breaker.
    ///
    /// One tier is that tier, unchained. The tail (every tier but the first)
    /// is kept as its own unguarded chain for the tool loops' re-run.
    ///
    /// `cooldowns` is the one quota cooldown book of this chain: the full
    /// chain, every tail chain and the tool loops' head-only calls all read
    /// and write it, so a tier refused on quota by any of them is passed over
    /// by every one for the book's window. It is keyed by tier name, which is
    /// one account per tier here (a pooled account is `name#N`); two entries
    /// of the same provider in one chain would share a window.
    ///
    /// # Errors
    ///
    /// Returns a config error for an empty `tiers`.
    pub fn chain(tiers: Vec<Self>, cooldowns: QuotaCooldowns) -> Result<Self, AppError> {
        let copilot_tiers = tiers
            .iter()
            .map(Self::spends_copilot_github_token)
            .collect();
        let accounts: HashMap<_, _> = tiers
            .iter()
            .filter_map(|tier| Some((tier.head.name(), tier.account.clone()?)))
            .collect();
        let ledger = AccountLedger::new(cooldowns.clone(), accounts);
        Self::chain_observed(
            tiers,
            ChainObserver::guarded(copilot_tiers, ledger.clone()),
            cooldowns,
            TierBench::default(),
            ledger,
        )
    }

    fn chain_observed(
        mut tiers: Vec<Self>,
        observer: ChainObserver,
        cooldowns: QuotaCooldowns,
        bench: TierBench,
        ledger: AccountLedger,
    ) -> Result<Self, AppError> {
        if tiers.len() <= 1 {
            let mut last = tiers.pop().ok_or_else(|| {
                AppError::config("A runtime fallback chain needs at least one provider")
            })?;
            last.cooldowns = Some(cooldowns);
            last.bench = Some(bench);
            last.ledger = Some(ledger);
            return Ok(last);
        }

        let runners = tiers
            .iter()
            .map(|tier| -> Box<dyn EmbacleLlmProvider> { Box::new(Arc::clone(&tier.runner)) })
            .collect();
        let chain = FallbackProvider::new(runners)?
            .with_fallthrough(ResponsePolicy::strict())
            .with_cooldowns(cooldowns.clone())
            .with_observer(Arc::new(observer));

        let head = tiers.remove(0);
        let tail = Self::chain_observed(
            tiers,
            ChainObserver::unguarded(ledger.clone()),
            cooldowns.clone(),
            bench.clone(),
            ledger.clone(),
        )?;

        Ok(Self {
            runner: Arc::new(chain),
            head: head.head,
            turn_provider: head.turn_provider,
            router: head.router,
            cached_display_name: head.cached_display_name,
            fallback_tail: Some(Box::new(ChatProvider::Embacle(tail))),
            kind: head.kind,
            account: head.account,
            stage_models: head.stage_models,
            cooldowns: Some(cooldowns),
            bench: Some(bench),
            ledger: Some(ledger),
        })
    }

    /// The quota cooldown book this provider's chain shares, when it was
    /// built by [`Self::chain`].
    ///
    /// The tool loops converse with the head outside the chain, so embacle
    /// never sees those calls: they check the head's name here before asking
    /// it, and start its window here when it refuses on quota.
    #[must_use]
    pub const fn quota_cooldowns(&self) -> Option<&QuotaCooldowns> {
        self.cooldowns.as_ref()
    }

    /// The bench this provider's chain shares, when it was built by
    /// [`Self::chain`].
    pub(crate) const fn tier_bench(&self) -> Option<&TierBench> {
        self.bench.as_ref()
    }

    /// The account ledger this provider's chain shares, when it was built by
    /// [`Self::chain`].
    pub(crate) const fn account_ledger(&self) -> Option<&AccountLedger> {
        self.ledger.as_ref()
    }

    /// The chain minus its head, when this provider is a chain.
    ///
    /// The tool loops call the head directly — the headless loop through its
    /// turn provider, the API loop through [`Self::head_alone`] — outside the
    /// chain, so the chain's own fallback never fires for them; on a provider
    /// fault they re-run the whole loop against this tail instead.
    #[must_use]
    pub fn fallback_tail(&self) -> Option<&ChatProvider> {
        self.fallback_tail.as_deref()
    }

    /// The first tier on its own, with no chain behind it.
    ///
    /// A call through a chain exercises only whichever tier answers first, so
    /// a dead tier behind a live one is invisible until it is the only one
    /// left. The per-tier startup probe calls each tier through this, where a
    /// failure is that tier's and nobody answers for it. Shares the head's
    /// `Arc`, so a pooled or warm runner is probed as the instance that serves.
    #[must_use]
    pub fn head_alone(&self) -> Self {
        Self {
            runner: Arc::clone(&self.head),
            head: Arc::clone(&self.head),
            turn_provider: None,
            router: None,
            cached_display_name: self.cached_display_name,
            fallback_tail: None,
            kind: self.kind,
            stage_models: self.stage_models.clone(),
            account: self.account.clone(),
            cooldowns: self.cooldowns.clone(),
            bench: self.bench.clone(),
            ledger: self.ledger.clone(),
        }
    }

    /// The further accounts of the tier `entry` configures, each an ordinary
    /// tier right behind it wherever it sits in the chain, on the model
    /// [`ChainEntry::account_model`] gives that account. A pooled CLI runner
    /// reads them from `<CREDENTIAL>_2`, `_3`, … (`pooled_cli_accounts`); the
    /// Anthropic API from `ANTHROPIC_API_KEY_2`, `_3`, …
    /// (`http_env::anthropic_pooled_accounts`). Empty for every other
    /// provider, and for a pooled one with a single credential.
    #[must_use]
    pub fn pooled_accounts(entry: &ChainEntry) -> Vec<Self> {
        match entry.provider.construction() {
            ProviderConstruction::Cli(runner_type) => Self::pooled_cli_accounts(runner_type, entry),
            ProviderConstruction::HttpApi(HttpProvider::Anthropic) => {
                http_env::anthropic_pooled_accounts(entry)
            }
            ProviderConstruction::HttpApi(_)
            | ProviderConstruction::CopilotHeadless
            | ProviderConstruction::CopilotSdk
            | ProviderConstruction::OpenAiApi
            | ProviderConstruction::Router => Vec::new(),
        }
    }

    /// The further accounts of a CLI tier: account N is the runner's config
    /// with the token found under `<CREDENTIAL>_N`
    /// (`CLAUDE_CODE_OAUTH_TOKEN_2`, `_3`, …, read until the first unset
    /// one) set on the child explicitly, named `<runner>#N` by
    /// [`PooledTier`]. Empty when the runner reads no credential from its
    /// environment, or no numbered token is set.
    ///
    /// An account whose runner fails to build is skipped with a warning:
    /// the binary is the tier's own, so what breaks one breaks all, and that
    /// tier's own failure is the one the chain assembly reports.
    fn pooled_cli_accounts(runner_type: CliRunnerType, entry: &ChainEntry) -> Vec<Self> {
        let Some(key) = credential_env_key(runner_type) else {
            return Vec::new();
        };
        let mut accounts = Vec::new();
        for position in 1.. {
            let Ok(token) = env::var(format!("{key}_{}", position + 1)) else {
                break;
            };
            if token.trim().is_empty() {
                break;
            }
            match cli_runner_config(runner_type, entry.account_model(position + 1)) {
                Ok(config) => {
                    let runner = Self::cli_runner(runner_type, config.with_env(key, token.clone()));
                    let tier = PooledTier::new(runner, position);
                    info!(
                        runner = %runner_type,
                        account = tier.name(),
                        "Pooled a further account as a chain tier"
                    );
                    accounts.push(
                        Self::from_runner(Box::new(tier), runner_display_name(runner_type))
                            .on_account(&token),
                    );
                }
                Err(err) => warn!(
                    runner = %runner_type,
                    account = position + 1,
                    error = %err,
                    "A pooled account did not build; skipped"
                ),
            }
        }
        accounts
    }

    /// The embacle runner for a CLI type, on this config.
    fn cli_runner(runner_type: CliRunnerType, config: RunnerConfig) -> Box<dyn EmbacleLlmProvider> {
        match runner_type {
            CliRunnerType::ClaudeCode => Box::new(ClaudeCodeRunner::new(config)),
            CliRunnerType::Copilot => Box::new(CopilotRunner::new(config)),
            CliRunnerType::CursorAgent => Box::new(CursorAgentRunner::new(config)),
            CliRunnerType::OpenCode => Box::new(OpenCodeRunner::new(config)),
            CliRunnerType::GeminiCli => Box::new(GeminiCliRunner::new(config)),
            CliRunnerType::CodexCli => Box::new(CodexCliRunner::new(config)),
            CliRunnerType::GooseCli => Box::new(GooseCliRunner::new(config)),
            CliRunnerType::ClineCli => Box::new(ClineCliRunner::new(config)),
            CliRunnerType::ContinueCli => Box::new(ContinueCliRunner::new(config)),
            CliRunnerType::WarpCli => Box::new(WarpCliRunner::new(config)),
            CliRunnerType::KiroCli => Box::new(KiroCliRunner::new(config)),
            CliRunnerType::KiloCli => Box::new(KiloCliRunner::new(config)),
            CliRunnerType::CopilotHeadless | CliRunnerType::CopilotSdk => {
                unreachable!("the Copilot runtimes are built by build_headless and build_sdk")
            }
        }
    }

    /// Build a CLI subprocess runner
    fn build_cli(runner_type: CliRunnerType, config: RunnerConfig) -> Self {
        match runner_type {
            CliRunnerType::CopilotHeadless => return Self::build_headless(config.model.as_deref()),
            CliRunnerType::CopilotSdk => return Self::build_sdk(config.model.as_deref()),
            _ => {}
        }
        let binary_path = config.binary_path.clone();
        let runner = Self::cli_runner(runner_type, config);

        info!(
            runner = %runner_type,
            path = %binary_path.display(),
            model = runner.default_model(),
            available_models = ?runner.available_models(),
            "Creating CLI LLM runner"
        );

        spawn_readiness_warning(runner_type, binary_path);
        Self::from_runner(runner, runner_display_name(runner_type))
    }

    /// Build a Copilot Headless (ACP) runner (NDJSON JSON-RPC via `copilot --acp`)
    ///
    /// `model_override` (the chain entry's model) wins over the
    /// headless-specific `COPILOT_HEADLESS_MODEL`.
    ///
    /// A background stage asks for its own model per request (see
    /// [`crate::stage`]), which this runner honours by respawning its warm
    /// subprocess on the other model, so no stage defaults off the main model
    /// here.
    ///
    /// A turn's whole tool loop is one ACP session on one model, billed per
    /// turn, so [`crate::stage::TOOL_ITERATION_ENV`] does not reach it: there is
    /// no per-iteration call to move, and a cheaper one would save nothing.
    fn build_headless(model_override: Option<&str>) -> Self {
        let mut config = CopilotHeadlessConfig::from_env();
        if let Some(model) = entry_model(model_override) {
            config.model = model;
        }

        info!(model = %config.model, "Creating Copilot Headless runner (copilot --acp)");

        let headless: Arc<dyn HeadlessTurnProvider> =
            Arc::new(CopilotHeadlessRunner::with_config(config));
        Self::from_turn_provider(headless, "GitHub Copilot (Headless)")
    }

    /// Build a Copilot SDK runner (GitHub's Rust runtime over `copilot-runtime --server --stdio`).
    ///
    /// Same runtime the ACP path reaches, without the JS adapter: the system
    /// prompt travels in the runtime's own slot, the served model and cache
    /// counts come off `assistant.usage`, tool executions carry name, arguments
    /// and result, and an unknown model id fails instead of being remapped.
    /// `model_override` (the chain entry's model) wins over the SDK-specific
    /// `COPILOT_SDK_MODEL`.
    ///
    /// The background stages run on [`crate::stage::COPILOT_SDK_BACKGROUND_MODEL`]
    /// here unless configured otherwise, once the runner publishes that id:
    /// each is its own SDK session, and the runtime validates the requested id
    /// against its catalogue per session.
    ///
    /// A turn's whole tool loop is one SDK session on one model, billed per
    /// turn × the model's multiplier, so [`crate::stage::TOOL_ITERATION_ENV`]
    /// does not reach it: the runtime defers `session.model.switchTo` while a
    /// turn is active, and iterations inside a turn are free on this tier.
    fn build_sdk(model_override: Option<&str>) -> Self {
        let mut config = CopilotSdkConfig::from_env();
        if let Some(model) = entry_model(model_override) {
            config.model = model;
        }

        info!(
            model = %config.model,
            runtime = ?config.runtime_path,
            "Creating Copilot SDK runner (copilot-runtime --server --stdio)"
        );

        let sdk: Arc<dyn HeadlessTurnProvider> = Arc::new(CopilotSdkRunner::with_config(config));
        Self::from_turn_provider(sdk, "GitHub Copilot (SDK)")
    }

    /// A Copilot turn provider, kept both as the runner and as the typed
    /// handle the headless tool loop converses through.
    ///
    /// A Copilot turn cannot mark the system-prompt + tool-surface prefix
    /// cacheable: `cache_control` is settable only on a request the platform
    /// builds, and on a Copilot turn the runtime builds it. This is a property
    /// of the vendor protocol, not a gap here. Production serves from the
    /// `anthropic` tier, which does mark the prefix; Copilot is a fallback.
    ///
    /// On both Copilot transports the runtime builds the upstream request, so
    /// there is no field to set: the ACP schema defines the two cache counts on
    /// `Usage` and no way to influence them (no `cache_control`, no breakpoint,
    /// no ephemeral marker), and Copilot CLI 1.0.81 advertised `loadSession`,
    /// `mcpCapabilities`, `promptCapabilities` and `sessionCapabilities{close,list}`,
    /// no caching capability. The counts themselves are reported and billed on
    /// both: ACP's `/result/usage` since embacle 0.22.0, and the SDK's
    /// `assistant.usage`.
    ///
    /// What is measured differs by transport.
    ///
    /// - **ACP, across turns** — `examples/acp_cache_boundary_probe.rs` in
    ///   dravr-embacle, 2026-08-29, CLI 1.0.81 / claude-sonnet-5: prefixes of 32,
    ///   10k, 20k and 40k tokens were each served exactly 13,964 cached tokens on
    ///   the next turn, identical across a 1,250x change in what we send, while
    ///   the cache *write* tracked our prompt size (14,214 / 26,276 / 38,371 /
    ///   62,564). Copilot cached its own preamble, never our prompt, so prompt
    ///   layout was no lever there; prompt size was the only one.
    /// - **SDK, within a turn** — the runtime does cache our prompt: the first
    ///   call of a measured turn wrote 17,889 tokens and the second read the
    ///   same 17,889 back (`cacheTtlSeconds: 300`).
    /// - **SDK, across turns** — unmeasured, and the ACP result above is not
    ///   evidence for it. Port the probe to `CopilotSdkRunner` before reasoning
    ///   about cross-turn caching on this transport either way.
    ///
    /// The `anthropic` tier is the route where the platform builds the request,
    /// so the lever exists there: embacle breakpoints the tools, the system
    /// block and the tail. Measured 2026-10-13 on `claude-haiku-5-5`: a
    /// follow-up turn read 53,739 of its 57,173 prompt tokens from cache, with
    /// the leak canary fixed per conversation (carnet#891) and a
    /// tool-description sync applied in one swap.
    ///
    /// Public beside [`Self::from_runner`] for the same reason: the tool-loop
    /// tests chain a scripted turn provider as a tier, which is the only way
    /// to drive the headless path without a Copilot runtime. Those tests run
    /// pierre-tool-runtime's loop over server resources, which this crate
    /// cannot depend on, so they cannot live in a test module here.
    #[must_use]
    pub fn from_turn_provider(
        turn_provider: Arc<dyn HeadlessTurnProvider>,
        display_name: &'static str,
    ) -> Self {
        let runner: Arc<dyn EmbacleLlmProvider> =
            Arc::<dyn HeadlessTurnProvider>::clone(&turn_provider);
        Self {
            head: Arc::clone(&runner),
            runner,
            turn_provider: Some(turn_provider),
            router: None,
            cached_display_name: display_name,
            fallback_tail: None,
            kind: None,
            stage_models: StageModels::inherit_all(),
            cooldowns: None,
            bench: None,
            account: None,
            ledger: None,
        }
    }

    /// Build the quota-aware router: Claude Code in front, Copilot Headless behind.
    ///
    /// Both backends are constructed once. `CopilotHeadlessRunner` pools
    /// subprocesses and caches its observed model list in a `OnceLock`, so
    /// rebuilding it on every switch would throw both away.
    ///
    /// The lead backend is metered against the real Anthropic budget, so the
    /// router steps aside *before* a turn is spent rather than after one fails.
    /// The Copilot backend is metered too, but on GitHub's core rate-limit
    /// headroom — a proxy, not the premium-request quota, because no endpoint
    /// for the latter exists. It is deliberately second: a proxy is enough to
    /// notice a collapsing budget, not enough to lead on.
    ///
    /// `model_override` (the chain entry's model) is set on both backends.
    ///
    /// The readings and penalties live in the store [`router_store`] picks:
    /// shared through the deployment's Redis when it has one, so every
    /// instance spending this account's budget routes on one view, and in
    /// this process otherwise.
    ///
    /// # Errors
    ///
    /// Returns `AppError` when the Claude Code binary cannot be resolved or the
    /// router rejects the backend set.
    async fn build_router(model_override: Option<&str>) -> Result<Self, AppError> {
        let claude_config = cli_runner_config(CliRunnerType::ClaudeCode, model_override)?;
        let claude: Box<dyn EmbacleLlmProvider> = Box::new(ClaudeCodeRunner::new(claude_config));

        let mut headless_config = CopilotHeadlessConfig::from_env();
        if let Some(model) = entry_model(model_override) {
            headless_config.model = model;
        }
        let headless: Arc<dyn HeadlessTurnProvider> =
            Arc::new(CopilotHeadlessRunner::with_config(headless_config));

        let lead = match env::var("CLAUDE_CODE_OAUTH_TOKEN") {
            Ok(token) if !token.is_empty() => {
                Backend::metered(claude, Box::new(AnthropicUsageChecker::new(token)))
            }
            // Without the token the budget cannot be read. Unmetered is the
            // honest state: the router still leads with Claude Code and still
            // reroutes on a refusal, it simply cannot step aside in advance.
            _ => {
                warn!(
                    "CLAUDE_CODE_OAUTH_TOKEN is unset — the router leads with Claude Code but \
                     cannot read its budget, so it can only fall back reactively"
                );
                Backend::unmetered(claude)
            }
        };

        let fallback = copilot_headroom_checker()
            .map_or_else(
                || Backend::unmetered(Box::new(Arc::clone(&headless))),
                |checker| Backend::metered(Box::new(Arc::clone(&headless)), Box::new(checker)),
            )
            .with_headless(Arc::clone(&headless));

        let mut router = RouterProvider::new(vec![lead, fallback], Box::new(PreferInOrder))
            .map_err(|e| AppError::config(format!("router: {}", e.message)))?
            .with_store(
                router_store::quota_store_from_env(&[
                    CliRunnerType::ClaudeCode,
                    CliRunnerType::CopilotHeadless,
                ])
                .await,
            );
        if let Some(threshold) = threshold_from_env() {
            router = router.with_threshold(threshold);
        }
        let router = Arc::new(router);

        info!(
            threshold = threshold_from_env().unwrap_or(80.0),
            "Creating quota router (claude_code -> copilot_headless)"
        );

        let runner: Arc<dyn EmbacleLlmProvider> = Arc::<RouterProvider>::clone(&router);
        Ok(Self {
            head: Arc::clone(&runner),
            runner,
            turn_provider: None,
            router: Some(router),
            cached_display_name: "Quota Router",
            fallback_tail: None,
            kind: None,
            stage_models: StageModels::inherit_all(),
            cooldowns: None,
            bench: None,
            account: None,
            ledger: None,
        })
    }

    /// Build the `OpenAI` API provider (embacle's `OpenAiCompatibleProvider`
    /// configured for the `OpenAI` API)
    ///
    /// Reads configuration from `OPENAI_API_*` env vars. `model_override`
    /// (the chain entry's model) wins over `OPENAI_API_MODEL`. The
    /// published model list is the endpoint's own `/models`, kept at the
    /// configured model when the endpoint does not answer.
    async fn build_openai_api(model_override: Option<&str>) -> Self {
        let mut config = OpenAiCompatibleConfig::openai_api_from_env();
        if let Some(model) = entry_model(model_override) {
            config.default_model = model;
        }

        info!(
            base_url = %config.base_url,
            model = %config.default_model,
            "Creating OpenAI API provider"
        );

        let client = llm_inner_client().clone();
        let provider = OpenAiCompatibleProvider::with_client(config, client)
            .with_discovered_models()
            .await;
        Self::from_runner(Box::new(provider), "OpenAI API")
    }

    /// Access the Copilot turn provider currently able to serve a native tool turn.
    ///
    /// `Some` for a Copilot Headless or SDK provider, and — for the router —
    /// only while Copilot is the backend actually answering. `None` otherwise,
    /// which is the correct answer rather than a missing capability: when the
    /// router has Claude Code live, dispatch must take the CLI text loop,
    /// because `claude -p` runs its own tool loop and takes `--mcp-config`.
    /// Handing back a stale runner would run the ACP loop against a provider
    /// that is not serving the turn.
    ///
    /// For a chain this is the head's, which is the tier the headless tool
    /// loop bypasses the chain to reach.
    ///
    /// Returns an owned `Arc` rather than a reference because the router
    /// resolves the live backend per call; there is no field to borrow from.
    #[must_use]
    pub fn as_turn_provider(&self) -> Option<Arc<dyn HeadlessTurnProvider>> {
        if let Some(router) = &self.router {
            return router.active_runner();
        }
        self.turn_provider.clone()
    }
}

impl fmt::Debug for EmbacleProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbacleProvider")
            .field("runner", &self.runner.name())
            .field("head", &self.head.name())
            .field(
                "turn_provider",
                &self.turn_provider.as_ref().map(EmbacleLlmProvider::name),
            )
            .field("router", &self.router.is_some())
            .field("cached_display_name", &self.cached_display_name)
            .field("fallback_tail", &self.fallback_tail)
            .field("kind", &self.kind)
            .field("stage_models", &self.stage_models)
            .field("cooldowns", &self.cooldowns)
            .field("bench", &self.bench)
            .field("account", &self.account)
            .field("ledger", &self.ledger)
            .finish()
    }
}

#[async_trait]
impl LlmProvider for EmbacleProvider {
    fn name(&self) -> &'static str {
        self.head.name()
    }

    fn display_name(&self) -> &'static str {
        self.cached_display_name
    }

    fn capabilities(&self) -> LlmCapabilities {
        self.head.capabilities()
    }

    fn default_model(&self) -> &str {
        self.head.default_model()
    }

    fn available_models(&self) -> &[String] {
        self.head.available_models()
    }

    async fn complete(&self, request: &ChatRequest) -> Result<ChatResponse, AppError> {
        let span = self.request_span("complete", request);
        let (result, served) = observe_served_tier(
            EmbacleLlmProvider::complete(&*self.runner, request).instrument(span.clone()),
        )
        .await;
        // The inner scope above shadows the caller's own `observe_served_tier`,
        // so the tier it saw is handed on — the caller still learns who served.
        if let Some(tier) = served {
            record_served_tier(tier);
            span.record("served_provider", tier.provider);
            span.record("fallback_position", tier.position);
        }
        record_call_outcome(
            &span,
            result.as_ref().map_or(CallOutcome::Failed, |response| {
                CallOutcome::Answered(response.usage.as_ref())
            }),
        );
        let mut response = result.map_err(AppError::from)?;
        let (provider, capabilities) = served.map_or_else(
            || (self.head.name(), self.head.capabilities()),
            |tier| (tier.provider, tier.capabilities),
        );
        attach_capability_warnings(&mut response, provider, capabilities, request);
        Ok(response)
    }

    async fn complete_stream(&self, request: &ChatRequest) -> Result<ChatStream, AppError> {
        let span = self.request_span("complete_stream", request);
        let embacle_stream = EmbacleLlmProvider::complete_stream(&*self.runner, request)
            .instrument(span.clone())
            .await
            .inspect_err(|_| record_call_outcome(&span, CallOutcome::Failed))
            .map_err(AppError::from)?;

        // The span moves into the stream so it stays open until the stream
        // is dropped: its duration is the whole call, not just the open.
        Ok(Box::pin(embacle_stream.map(move |result| {
            match &result {
                Ok(chunk) if chunk.is_final => {
                    record_call_outcome(&span, CallOutcome::Answered(None));
                }
                Ok(_) => {}
                Err(_) => record_call_outcome(&span, CallOutcome::Failed),
            }
            result.map_err(AppError::from)
        })))
    }

    /// embacle's stream, its closing response carrying the same capability
    /// warnings [`Self::complete`] attaches, judged against the head: the
    /// stream is opened on the runner this provider wraps, and no chain
    /// observer reports another tier for it.
    async fn complete_stream_with_tools(
        &self,
        request: &ChatRequest,
    ) -> Result<ToolTurnStream, AppError> {
        let span = self.request_span("complete_stream_with_tools", request);
        let embacle_stream = EmbacleLlmProvider::complete_stream_with_tools(&*self.runner, request)
            .instrument(span.clone())
            .await
            .inspect_err(|_| record_call_outcome(&span, CallOutcome::Failed))
            .map_err(AppError::from)?;
        // Judged now rather than at `Done`: what is dropped depends on the
        // request alone, and the stream outlives the borrowed request — this
        // keeps the whole conversation from being cloned into the closure.
        let mut dropped = dropped_parameters(self.head.name(), self.head.capabilities(), request);
        // The span moves into the stream so it stays open until the stream is
        // dropped, and the closing response's usage lands on it.
        Ok(Box::pin(embacle_stream.map(move |item| {
            item.inspect_err(|_| record_call_outcome(&span, CallOutcome::Failed))
                .map_err(AppError::from)
                .map(|event| match event {
                    ToolStreamEvent::Done(mut response) => {
                        record_call_outcome(&span, CallOutcome::Answered(response.usage.as_ref()));
                        attach_warnings(&mut response, mem::take(&mut dropped));
                        ToolStreamEvent::Done(response)
                    }
                    other => other,
                })
        })))
    }

    async fn health_check(&self) -> Result<bool, AppError> {
        EmbacleLlmProvider::health_check(&*self.runner)
            .instrument(info_span!(
                "llm.request",
                provider = self.name(),
                op = "health_check"
            ))
            .await
            .map_err(AppError::from)
    }
}

impl EmbacleProvider {
    /// The span an outbound LLM call runs under. embacle's providers take a
    /// plain `reqwest::Client`, so the trace tree records the call here — by
    /// head provider and the model the request resolves to — rather than
    /// through client middleware.
    ///
    /// The rest is filled once the call answers: the chain tier that served
    /// it (position `0` is the head, anything above it a fallback), whether it
    /// succeeded, and the tokens it billed. Never the prompt or the reply.
    fn request_span(&self, op: &'static str, request: &ChatRequest) -> Span {
        info_span!(
            "llm.request",
            provider = self.name(),
            model = request
                .model
                .as_deref()
                .unwrap_or_else(|| self.default_model()),
            op,
            served_provider = Empty,
            fallback_position = Empty,
            outcome = Empty,
            prompt_tokens = Empty,
            completion_tokens = Empty,
        )
    }
}

/// How an outbound LLM call ended, as its `llm.request` span records it.
#[derive(Clone, Copy)]
enum CallOutcome<'usage> {
    /// The call answered, with the usage its response reported, if any.
    Answered(Option<&'usage TokenUsage>),
    /// The call, or the stream it opened, failed.
    Failed,
}

/// Record on an `llm.request` span how its call ended.
fn record_call_outcome(span: &Span, outcome: CallOutcome<'_>) {
    match outcome {
        CallOutcome::Answered(usage) => {
            span.record("outcome", "ok");
            if let Some(usage) = usage {
                span.record("prompt_tokens", usage.prompt_tokens);
                span.record("completion_tokens", usage.completion_tokens);
            }
        }
        CallOutcome::Failed => {
            span.record("outcome", "error");
        }
    }
}

/// Record on `response` every request parameter the provider that served it
/// silently dropped.
///
/// embacle's runners never fill [`ChatResponse::warnings`] themselves; its
/// capability guard is what names an ignored temperature, a text-simulated
/// tool list or a dropped image. Checked against the tier that answered, not
/// the chain's head: a fallback can honor less than the primary it replaced.
fn attach_capability_warnings(
    response: &mut ChatResponse,
    provider: &str,
    capabilities: LlmCapabilities,
    request: &ChatRequest,
) {
    attach_warnings(
        response,
        dropped_parameters(provider, capabilities, request),
    );
}

/// Every parameter of `request` that `provider`, with `capabilities`,
/// silently drops.
fn dropped_parameters(
    provider: &str,
    capabilities: LlmCapabilities,
    request: &ChatRequest,
) -> Vec<String> {
    // Permissive mode never fails; it only lists what was dropped.
    validate_capabilities(provider, capabilities, request, false).unwrap_or_default()
}

/// Add `dropped` to `response`'s warnings, leaving them unset when it is empty.
fn attach_warnings(response: &mut ChatResponse, dropped: Vec<String>) {
    if !dropped.is_empty() {
        response
            .warnings
            .get_or_insert_with(Vec::new)
            .extend(dropped);
    }
}

/// The model a Copilot or `OpenAI` API runner is built with: the chain
/// entry's, when it names one. `None` leaves the runner's own env-derived
/// default in place.
fn entry_model(model_override: Option<&str>) -> Option<String> {
    model_override.filter(|m| !m.is_empty()).map(str::to_owned)
}

/// Check a CLI runner's readiness off the constructing task and warn when it
/// is not ready — the admin's boot-time signal that a runner will fail its
/// first turn (binary missing, not logged in), without blocking construction.
fn spawn_readiness_warning(runner_type: CliRunnerType, binary_path: PathBuf) {
    tokio::spawn(async move {
        let readiness = check_readiness(&runner_type, &binary_path).await;
        match readiness {
            Ok(status) if status.is_ready() => {}
            Ok(status) => warn!(
                runner = %runner_type,
                status = %status,
                "CLI LLM runner is not ready"
            ),
            Err(error) => warn!(
                runner = %runner_type,
                error = %error,
                "CLI LLM runner readiness could not be checked"
            ),
        }
    });
}

/// The environment variables a CLI runner authenticates from.
///
/// embacle's sandbox clears the child's environment and passes only
/// `default_allowed_env_keys()` — `HOME`, `PATH`, `TERM`, `USER`, `LANG`. A
/// CLI reads its credential from its own variable, so that variable must pass
/// too or every call fails before reaching the API: Claude Code answers
/// "Not logged in · Please run /login" with an exit code of 1 and zero
/// tokens, which is how `claude_code` served no turn on 2026-09-21 while the
/// chain's span label said it had. The match is exhaustive so a new runner
/// declares its credential, or its absence, here.
#[must_use]
pub const fn cli_credential_env_keys(runner_type: CliRunnerType) -> &'static [&'static str] {
    match runner_type {
        CliRunnerType::ClaudeCode => &["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
        CliRunnerType::Copilot | CliRunnerType::CopilotHeadless | CliRunnerType::CopilotSdk => {
            &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]
        }
        CliRunnerType::GeminiCli => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        CliRunnerType::CodexCli => &["OPENAI_API_KEY"],
        // No credential this platform provisions: the runner reads a stored
        // login under HOME, which the default allowlist already passes.
        CliRunnerType::CursorAgent
        | CliRunnerType::OpenCode
        | CliRunnerType::GooseCli
        | CliRunnerType::ClineCli
        | CliRunnerType::ContinueCli
        | CliRunnerType::WarpCli
        | CliRunnerType::KiroCli
        | CliRunnerType::KiloCli => &[],
    }
}

/// Build a `RunnerConfig` for a runner type from environment variables,
/// with `model_override` (the chain entry's model) winning over `CLI_LLM_MODEL`.
///
/// Resolves the binary path via `CLI_LLM_BINARY` env var override or `which`
/// discovery, lets the runner's credential variables through the sandbox
/// ([`cli_credential_env_keys`]), then applies `CLI_LLM_*` overrides for
/// model, timeout, and args.
///
/// # Errors
///
/// Returns `AppError` when the runner's binary cannot be resolved.
pub fn cli_runner_config(
    runner_type: CliRunnerType,
    model_override: Option<&str>,
) -> Result<RunnerConfig, AppError> {
    let binary_override = env::var("CLI_LLM_BINARY").ok();
    let binary_path =
        embacle::resolve_binary(runner_type.binary_name(), binary_override.as_deref())?;

    let mut config = RunnerConfig::new(binary_path);
    let mut allowed = config.allowed_env_keys.clone();
    allowed.extend(
        cli_credential_env_keys(runner_type)
            .iter()
            .map(|key| (*key).to_owned()),
    );
    config = config.with_allowed_env_keys(allowed);
    config = apply_env_overrides(config, model_override);
    Ok(config)
}

/// Apply environment variable overrides to a `RunnerConfig`
///
/// Model resolution order (highest priority first):
///   1. `model_override` argument (the tier's `PIERRE_LLM_CHAIN` entry model)
///   2. `CLI_LLM_MODEL`
fn apply_env_overrides(mut config: RunnerConfig, model_override: Option<&str>) -> RunnerConfig {
    let model = entry_model(model_override)
        .or_else(|| env::var("CLI_LLM_MODEL").ok().filter(|m| !m.is_empty()));
    if let Some(model) = model {
        config = config.with_model(model);
    }

    if let Ok(timeout_str) = env::var("CLI_LLM_TIMEOUT_SECS") {
        if let Ok(timeout) = parse_timeout(&timeout_str) {
            config = config.with_timeout(timeout);
        }
    }

    if let Ok(extra) = env::var("CLI_LLM_EXTRA_ARGS") {
        let args: Vec<String> = extra
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if !args.is_empty() {
            config = config.with_extra_args(args);
        }
    }

    if let Ok(workdir) = env::var("CLI_LLM_WORKING_DIR") {
        if !workdir.is_empty() {
            config = config.with_working_directory(PathBuf::from(workdir));
        }
    }

    config
}

/// Map a CLI runner type to its static display name string
const fn runner_display_name(runner_type: CliRunnerType) -> &'static str {
    match runner_type {
        CliRunnerType::ClaudeCode => "Claude Code",
        CliRunnerType::Copilot => "GitHub Copilot (CLI)",
        CliRunnerType::CursorAgent => "Cursor Agent",
        CliRunnerType::OpenCode => "OpenCode",
        CliRunnerType::GeminiCli => "Gemini (CLI)",
        CliRunnerType::CodexCli => "Codex (CLI)",
        CliRunnerType::GooseCli => "Goose (CLI)",
        CliRunnerType::ClineCli => "Cline (CLI)",
        CliRunnerType::ContinueCli => "Continue (CLI)",
        CliRunnerType::WarpCli => "Warp (CLI)",
        CliRunnerType::KiroCli => "Kiro (CLI)",
        CliRunnerType::KiloCli => "Kilo Code (CLI)",
        CliRunnerType::CopilotHeadless => "GitHub Copilot (Headless)",
        CliRunnerType::CopilotSdk => "GitHub Copilot (SDK)",
    }
}

/// The share of a window at which the router steps aside, from the environment.
///
/// Absent or unparseable means the router's own default. A threshold outside
/// 0-100 is refused rather than clamped: a typo that reads as "never step
/// aside" is the failure this whole provider exists to prevent.
fn threshold_from_env() -> Option<f32> {
    let raw = env::var("PIERRE_LLM_ROUTER_THRESHOLD").ok()?;
    match raw.trim().parse::<f32>() {
        Ok(pct) if (0.0..=100.0).contains(&pct) => Some(pct),
        _ => {
            warn!(
                value = %raw,
                "PIERRE_LLM_ROUTER_THRESHOLD is not a percentage between 0 and 100 — using the \
                 router default instead of a value that could disable stepping aside"
            );
            None
        }
    }
}
