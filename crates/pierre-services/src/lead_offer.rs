// ABOUTME: Whether an athlete's lead agent fits the sport they mostly train, and which agent would
// ABOUTME: The choice behind the one-time offer to switch who leads (carnet#2207)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Which agent should lead an athlete whose main sport is known
//! (carnet#2207).
//!
//! The rule is the onboarding proposal's for a declared sport
//! ([`score_declared_sport`], [`cold_start_order`]): the catalogue agent for
//! that sport, never a coach tool nor one that may not lead a cold start
//! ([`may_lead_cold_start`]). Unlike the proposal, which always names someone,
//! an offer to change asks only for an agent made for that sport: one that
//! lists others too is no reason to leave the lead.
//!
//! An athlete who changes their lead by hand once their activities are in has
//! decided, and is never offered another ([`settle_after_hand_pick`]).

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{Agent, AgentHandle, PostPurpose, SportType, TenantId};
use pierre_database::RepositoryRegistry;
use tracing::warn;
use uuid::Uuid;

use crate::agents::score_declared_sport;
use crate::conversation_forge::selected_or_system_agent;
use crate::team_rules::{cold_start_order, may_lead_cold_start};

/// How an athlete's lead stands against their main sport.
#[derive(Debug, Clone)]
pub enum LeadStanding {
    /// The lead answers for the sport, or is an agent the athlete made or
    /// was given outside the catalogue: nothing to offer, ever.
    Settled,
    /// An agent for the sport could lead in place of the current one.
    Better(Box<BetterLead>),
    /// No lead, or no published agent for the sport: nothing to offer now.
    NoCandidate,
}

/// An agent for the athlete's main sport, and the lead it would replace.
#[derive(Debug, Clone)]
pub struct BetterLead {
    /// The agent for the sport.
    pub agent: Agent,
    /// Its handle, which `/agent add` takes.
    pub handle: AgentHandle,
    /// The agent that leads now.
    pub lead: Agent,
}

/// Whether `agent` is one for any of `sports`.
#[must_use]
pub fn answers_for(agent: &Agent, sports: &[SportType]) -> bool {
    score_declared_sport(&agent.prerequisites, sports).eligible
}

/// How the agent leading `user` stands against `sport`, their main one.
///
/// # Errors
///
/// Returns the repository error when the lead or the catalogue cannot be
/// read.
pub async fn lead_standing(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user: Uuid,
    sport: &SportType,
) -> AppResult<LeadStanding> {
    let Some(lead) = selected_or_system_agent(repos, tenant, user).await else {
        return Ok(LeadStanding::NoCandidate);
    };
    let Some(lead) = repos.agents.get_by_id(&lead, user, tenant).await? else {
        return Ok(LeadStanding::NoCandidate);
    };
    let sports = [sport.clone()];
    if !lead.is_system || answers_for(&lead, &sports) {
        return Ok(LeadStanding::Settled);
    }
    let catalogue = repos.agents.list_catalogue_system_agents().await?;
    for (agent, _) in candidates(&catalogue, &sports) {
        let Some(handle) = agent
            .handle
            .as_deref()
            .and_then(|handle| AgentHandle::parse(handle).ok())
        else {
            continue;
        };
        let published = repos.store_listings.find_published_by_handle(&handle);
        if published
            .await?
            .is_some_and(|listed| listed.agent.id == agent.id)
        {
            return Ok(LeadStanding::Better(Box::new(BetterLead {
                agent: agent.clone(),
                handle,
                lead,
            })));
        }
    }
    Ok(LeadStanding::NoCandidate)
}

/// Settle the lead offer for good when `user` just picked who leads by hand
/// and any activity of theirs is stored: the sport Dravr could offer an agent
/// for was there to choose by.
///
/// Only whether an activity exists is read, never what it was, so a command's
/// reply is not derived from provider data. Best-effort: the pick stands, and
/// a failure (logged) leaves an offer that may still be made. An offer being
/// made at this instant keeps its claim, and settles it itself.
pub async fn settle_after_hand_pick(repos: &RepositoryRegistry, tenant: TenantId, user: Uuid) {
    if let Err(e) = settle(repos, tenant, user).await {
        warn!(error = %e, user_id = %user, "lead offer not settled after a hand pick; it may still be made");
    }
}

/// [`settle_after_hand_pick`]'s work.
async fn settle(repos: &RepositoryRegistry, tenant: TenantId, user: Uuid) -> AppResult<()> {
    if repos
        .activity_cache
        .latest_activity_start(user, &tenant)
        .await?
        .is_none()
    {
        return Ok(());
    }
    let now = Timestamp::now();
    let purpose = PostPurpose::LeadOffer.as_str();
    let claims = &repos.platform_post_claims;
    let claimed = claims
        .claim_platform_post_once(
            tenant,
            user,
            purpose,
            PostPurpose::NO_SUBJECT,
            now - PostPurpose::CLAIM_LEASE,
            now,
        )
        .await?;
    if let Some(lease) = claimed {
        claims
            .mark_platform_post_posted(tenant, user, purpose, PostPurpose::NO_SUBJECT, &lease, now)
            .await?;
    }
    Ok(())
}

/// The agents of `catalogue` made for `sports` and no other that may lead,
/// coach tools left out, best first.
fn candidates<'c>(catalogue: &'c [Agent], sports: &[SportType]) -> Vec<(&'c Agent, f32)> {
    let mut found: Vec<(&Agent, f32)> = catalogue
        .iter()
        .filter(|agent| !agent.is_coach_facing() && may_lead_cold_start(agent.handle.as_deref()))
        .filter_map(|agent| {
            let scored = score_declared_sport(&agent.prerequisites, sports);
            // The score is the share of its sports that match: 1 is all.
            (scored.eligible && scored.match_score >= 1.0).then_some((agent, scored.match_score))
        })
        .collect();
    found.sort_by(|a, b| cold_start_order(*a, *b));
    found
}
