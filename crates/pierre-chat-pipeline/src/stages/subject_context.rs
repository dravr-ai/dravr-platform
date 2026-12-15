// ABOUTME: The turn subject's own athlete context — freshness, OKF bundle, playbooks, commitments
// ABOUTME: One gate for prompt assembly: a coach's seat in their group skips all of it (carnet#741)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Prompt stages 7d–7f.1: the turn subject's own athlete context.
//!
//! Everything here is read from the sender's own records. Grouped so the one
//! decision that the sender is not the subject (the coach's seat, see
//! [`super::group_subject`]) skips them together rather than stage by stage.

use std::fmt;

use pierre_services::memory_facts::SentenceRenderer;
use uuid::Uuid;

use super::super::surface_profile::SurfaceProfile;
use super::super::turn::TurnInput;
use super::commitments::inject_commitments;
use super::dead_connection::TurnConnections;
use super::memory::{inject_okf_bundle, inject_playbooks};
use super::refresh::refresh_and_hint;
use crate::ChatPipelineContext;

/// What the subject-context stages read.
pub struct SubjectContextInputs<'a> {
    /// Shared pipeline context.
    pub ctx: &'a ChatPipelineContext,
    /// The turn; its sender is the subject.
    pub input: &'a TurnInput,
    /// The turn's surface, for the OKF renderer's locale.
    pub profile: &'a SurfaceProfile,
    /// The sender's id, parsed.
    pub user_uuid: Uuid,
    /// The agent answering this turn, whose playbooks apply.
    pub turn_agent_id: Option<&'a str>,
    /// The sender's IANA timezone, when reported.
    pub user_timezone: Option<&'a str>,
    /// The sender's dead connections, as read when the turn started.
    pub(crate) connections: &'a TurnConnections,
}

// The turn carries the athlete's message: only its id prints.
impl fmt::Debug for SubjectContextInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubjectContextInputs")
            .field("turn_id", &self.input.turn_id)
            .field("profile", &self.profile)
            .field("user_uuid", &self.user_uuid)
            .field("turn_agent_id", &self.turn_agent_id)
            .field("user_timezone", &self.user_timezone)
            .finish_non_exhaustive()
    }
}

/// The subject's own athlete context, as [`inject_subject_context`] built it.
pub struct SubjectContext {
    /// The system prompt with the subject's blocks appended.
    pub prompt: String,
    /// The provider freshness hint, sent with the turn clock rather than in
    /// the cached prompt (see [`super::refresh`]).
    pub freshness_hint: Option<String>,
}

// The prompt holds the athlete's facts and plan: only its length prints.
impl fmt::Debug for SubjectContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubjectContext")
            .field("prompt_len", &self.prompt.len())
            .field("freshness_hint", &self.freshness_hint)
            .finish()
    }
}

/// Append the subject's own athlete context to `base_prompt`.
pub async fn inject_subject_context(
    inputs: SubjectContextInputs<'_>,
    base_prompt: String,
) -> SubjectContext {
    let SubjectContextInputs {
        ctx,
        input,
        profile,
        user_uuid,
        turn_agent_id,
        user_timezone,
        connections,
    } = inputs;

    // Stage 7d: Trigger the chat refresh and build the freshness hint.
    // How stale the athlete's provider data is has the same bearing on the
    // answer on every surface, so no surface suppresses it.
    let auth_repos = ctx.repos.auth_repos();
    let freshness_hint = refresh_and_hint(
        super::refresh::RefreshDeps {
            auth_repos: &auth_repos,
            activity_cache: ctx.repos.activity_cache.clone(),
            #[cfg(feature = "health-sync")]
            registry: &ctx.repos,
            #[cfg(feature = "health-sync")]
            sync_orchestrator: &ctx.sync_orchestrator,
        },
        &input.user_id,
        input.tool_tenant_id,
        connections,
        user_timezone,
    )
    .await;

    // Stage 7e: Render the per-user OKF context bundle (North Star + pillar +
    // medical facts, and the physiology anchors saved on the profile) from the
    // read-time Dossier into the prompt. Single fact->prompt surface;
    // user-wide (agent-agnostic) facts. Scoped to the TOOL tenant — the
    // athlete's own workspace, where every turn kind stamps their facts
    // (`turn_extraction::ExtractionTenants`), so a room turn reads the goals
    // the athlete gave in their walk or their DM.
    let base_prompt = inject_okf_bundle(
        ctx.repos.dossier.as_ref(),
        input.tool_tenant_id,
        user_uuid,
        base_prompt,
        SentenceRenderer::new(&ctx.messaging_strings_registry, &profile.locale),
    )
    .await;

    // Stage 7e.2: Inject the athlete's proven coaching playbooks (learned from
    // their own outcomes) so the agent prefers what has worked for them. Scoped
    // to the TOOL tenant — where the activity data and playbooks live.
    let playbook_tenant = input.tool_tenant_id.to_string();
    let base_prompt = inject_playbooks(
        ctx.repos.playbooks.as_ref(),
        ctx.repos.activity_cache.as_ref(),
        &playbook_tenant,
        &input.user_id,
        turn_agent_id,
        base_prompt,
    )
    .await;

    // Stage 7f.1: Render the athlete's own open commitments. Scoped to the
    // TOOL tenant — the tenant `commitment_create` writes under and the one
    // their activity data lives in, so the block and the sweep agree on which
    // promises exist. Deliberately above the training plan (7f.2): a promise
    // the athlete made themselves outranks a plan the agent wrote for them.
    let base_prompt = inject_commitments(
        &ctx.data,
        &input.tool_tenant_id.to_string(),
        &input.user_id,
        user_timezone,
        base_prompt,
    )
    .await;

    SubjectContext {
        prompt: base_prompt,
        freshness_hint,
    }
}
