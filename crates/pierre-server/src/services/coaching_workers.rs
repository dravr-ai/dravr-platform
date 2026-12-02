// ABOUTME: Spawns the coaching background workers — outcome evaluator, archetype aggregation, data access sweep, A2A reaper, resumes
// ABOUTME: Keeps the assembly of each worker out of the binary, which only decides that they should start
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Coaching background workers.
//!
//! Fire-and-forget tokio tasks that learn from, and report on, what the
//! athlete actually did — and one that finishes the learning a dead instance
//! left owed. They are grouped here rather than inlined in the binary because
//! most need handles assembled from several slices of [`ServerContext`], and
//! the binary's job is to decide *that* they start, not to know how each one
//! is put together.

use std::sync::Arc;

use pierre_providers::registry::ProviderRegistry;
use pierre_services::advice_capture::HeuristicGatedLlmExtraction;
use pierre_services::archetype_aggregation::spawn_archetype_aggregation;
use pierre_services::memory_extraction_resume::start_memory_extraction_resume;
use pierre_services::outcome_evaluator::spawn_outcome_evaluator;

use crate::mcp::resources::ServerContext;

/// Start the coaching background workers.
///
/// Takes the composition-root `Arc` rather than a bare reference because the
/// backfill resume and the A2A reaper hold the runtime handle for the life of
/// their workers. The commitment sweep is not one of them: the routine
/// engine fires it (ADR-036).
///
/// Skipped wholesale for an in-memory database — that is how the LLM health
/// probe and other throwaway test servers avoid a sweep (and, for the outcome
/// evaluator, an LLM judge call) firing against a scratch database.
pub fn start_coaching_workers(resources: &Arc<ServerContext>) {
    if resources.common.config.database.url.is_memory() {
        return;
    }

    // Labels due advice from the athlete's real activity/health data and
    // reinforces the matching playbooks. Its hybrid labeler can invoke the LLM
    // judge for ambiguous cases, hence the in-memory skip above. The judge
    // sees only what each provider's terms let a model see (carnet#734).
    spawn_outcome_evaluator(
        Arc::clone(&resources.common.repos),
        resources.common.chat_provider.as_ref().map(Arc::clone),
        Arc::clone(&resources.mcp.prompt_registry),
        Arc::<ProviderRegistry>::clone(&resources.fitness.provider_registry),
        Arc::clone(&resources.fitness.cageux_config_registry),
    );

    // Daily archetype aggregation: rolls per-user playbooks into k-anonymous
    // cross-user priors for cold-start. DB-only (no LLM). Athletes connected
    // to a provider whose terms bar cross-athlete learning (WHOOP) stay out.
    spawn_archetype_aggregation(
        Arc::clone(&resources.common.repos),
        resources
            .data()
            .provider_registry()
            .cross_athlete_learning_barred(),
    );

    // Re-runs the post-turn learning jobs an instance was taken down, or
    // throttled, while running; without it the facts and advice a turn owed
    // vanished with the instance (carnet#461, carnet#1352). Same provider,
    // prompt and advice strategy as the turn path.
    start_memory_extraction_resume(
        Arc::clone(&resources.common.repos),
        resources.common.chat_provider.as_ref().map(Arc::clone),
        Arc::clone(&resources.fitness.harness_config_registry),
        resources.memory_extraction_prompt(),
        Arc::new(HeuristicGatedLlmExtraction::new(Arc::clone(
            &resources.mcp.prompt_registry,
        ))),
    );

    // Fails the A2A tasks an instance died holding, closes their stream
    // channels and delivers the terminal push; without it a killed
    // return-immediately task reads `working` forever (carnet#462).
    #[cfg(feature = "protocol-a2a")]
    {
        use pierre_a2a::reaper::{reap_stale_tasks, REAP_INTERVAL, STALE_AFTER};
        use pierre_runtime_context::A2ACtx;
        use pierre_services::periodic::spawn_periodic;
        let ctx: Arc<dyn A2ACtx> = Arc::<ServerContext>::clone(resources);
        spawn_periodic(
            "a2a task reaper",
            REAP_INTERVAL,
            Arc::clone(&resources.common.repos.worker_runs),
            move || {
                let ctx = Arc::clone(&ctx);
                async move {
                    reap_stale_tasks(&ctx, STALE_AFTER).await?;
                    Ok(())
                }
            },
        );
    }

    // Re-runs the historical activity backfills an instance died holding:
    // the job row a spawn records outlives the instance, and without this
    // sweep the athlete who was told "no need to ask again" gets nothing
    // (carnet#460).
    #[cfg(feature = "tools-data")]
    {
        use pierre_tool_runtime::activity_backfill_resume::start_activity_backfill_resume;
        use pierre_tool_runtime::runtime::ToolRuntime;
        let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
        start_activity_backfill_resume(runtime, Arc::clone(&resources.common.repos.worker_runs));
    }

    // Reminds the athlete, once per stage, that a company they sent a data
    // access request to must answer soon or has let the legal deadline pass
    // (carnet#1646). DB-only; in the app alone, so it needs the notification
    // service, which a build without notifications does not carry.
    #[cfg(feature = "client-notifications")]
    if let Some(notifications) = &resources.common.notification_service {
        use pierre_services::data_access_request_sweep::spawn_data_access_request_sweep;
        spawn_data_access_request_sweep(
            Arc::clone(&resources.common.repos),
            Arc::clone(notifications),
        );
    }
}
