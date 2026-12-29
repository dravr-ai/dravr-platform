// ABOUTME: Offers a new athlete, once, the agent for the sport their activities show as their lead
// ABOUTME: Decides when the offer is due, claims it, words it with two buttons and posts it (carnet#2207)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The lead offer's sender (carnet#2207).
//!
//! An athlete picks who leads their team at onboarding, often before any
//! activity is in. [`offer_when_due`] runs when their data lands: after the
//! first post, and after each later workout's reaction. It asks once, in a
//! message of its own, when all of this holds:
//!
//! - they train and answered the team step, and that or the first post about
//!   their data is within [`NEW_FOR`];
//! - they accepted the Terms, are not in quiet hours and are not writing
//!   where the offer would land;
//! - one sport holds more than half of their stored activities
//!   ([`SportProfile::main_sport`]);
//! - their lead is a catalogue agent that does not answer for that sport, and
//!   a published agent does ([`lead_standing`]).
//!
//! The claim is kept once the offer is made or the lead fits, so neither is
//! looked at again; anything else releases it and the next landing looks
//! again. A lead picked at the team step against a sport Dravr already knew
//! is the athlete's own decision, and settles the claim there
//! ([`settle_deliberate_choice`]); so does one they pick by hand anywhere
//! once an activity is stored ([`settle_after_hand_pick`]).
//!
//! It is outside the daily cap on unprompted posts: it is made once ever.
//!
//! [`settle_after_hand_pick`]: pierre_services::lead_offer::settle_after_hand_pick
//! [`SportProfile::main_sport`]: pierre_core::models::SportProfile::main_sport

use std::collections::HashMap;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_chat_pipeline::lead_offer::{message, report_shown, OfferNames};
use pierre_config::agent_recommendations::AgentRecommendationConfig;
use pierre_core::errors::AppResult;
use pierre_core::models::{
    sport_wire_label, PostPurpose, SportProfile, SportType, SUPPORTED_LOCALES,
};
use pierre_core::transport::Transport;
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::activity_sports::sport_label;
use pierre_services::intake::{athlete_steps_waived, STEP_COACH_PROPOSAL};
use pierre_services::lead_offer::{answers_for, lead_standing, BetterLead, LeadStanding};
use pierre_services::team_rules::declared_sports;
use pierre_tool_runtime::{stored_sport_profile, ToolRuntime};
use tracing::{debug, info, warn};

use crate::mcp::resources::ServerContext;
use crate::services::activity_landed_post::{active_zone, LandingGround};
use crate::services::adapter_resolver::AdapterResolver;
use crate::services::platform_post::PostSurface;
use crate::services::post_delivery::{
    ask_one, coach_quiet_hours, PostAthlete, Said, POST_CLAIM_LEASE,
};
use crate::services::routine_gates::{wrote_where_it_lands, Recipient};

/// How long after the team step, or after the first post about their data, an
/// athlete is new enough to be asked.
const NEW_FOR: Elapsed = Elapsed::days(30);

/// Offer `athlete` the agent for their main sport as their lead, if that is
/// due at `now`.
///
/// Every failure to read is a landing with no offer (logged): the next one
/// looks again.
pub(crate) async fn offer_when_due(
    resources: &Arc<ServerContext>,
    resolver: &dyn AdapterResolver,
    athlete: PostAthlete,
    now: Timestamp,
) {
    if !is_new(resources, athlete, now).await {
        return;
    }
    let Some(zone) = active_zone(resources, athlete).await else {
        return;
    };
    let ground = LandingGround::read(resources, athlete, now).await;
    if ground.destination.withheld() || held(resources, athlete, &zone, &ground, now).await {
        return;
    }
    let Some(claim) = Claim::take(resources, athlete, now).await else {
        return;
    };
    let provenance = Provenance::default();
    let standing = readable_standing(resources, athlete, &zone, now, &provenance).await;
    let (sport, better) = match standing {
        Some((sport, LeadStanding::Better(better))) => (sport, better),
        Some((_, LeadStanding::Settled)) => {
            debug!(user_id = %athlete.user_id, "Lead offer: the lead fits; never offered");
            claim.keep(now).await;
            return;
        }
        Some((_, LeadStanding::NoCandidate)) | None => {
            claim.release().await;
            return;
        }
    };
    let strings = &resources.mcp.messaging_strings_registry;
    let titles = titles_by_locale(resources, &better).await;
    let sport = sport_wire_label(&sport);
    let words = |locale: &str| {
        let (agent, lead) = titles
            .get(locale)
            .map_or((&better.agent.title, &better.lead.title), |(a, l)| (a, l));
        let names = OfferNames {
            sport: &sport_label(strings, &sport, locale),
            agent,
            lead,
        };
        message(strings, locale, names, &better.handle)
    };
    let said = Said {
        purpose: PostPurpose::LeadOffer,
        provenance: &provenance,
    };
    let landed = ask_one(
        resources,
        resolver,
        athlete,
        ground.destination,
        &words,
        said,
    )
    .await;
    let Some(surface) = landed else {
        claim.release().await;
        return;
    };
    claim.keep(now).await;
    report_made(athlete, surface, &better);
}

/// Report the offer of `better` that landed on `surface`.
fn report_made(athlete: PostAthlete, surface: PostSurface, better: &BetterLead) {
    report_shown(
        athlete.user_id,
        athlete.tenant_id,
        &surface.destination(),
        &better.handle,
    );
    info!(user_id = %athlete.user_id, agent = %better.handle, "Lead offer: made");
}

/// Settle the offer when the team step just selected `lead` against a sport
/// Dravr already knew, declared or recorded: the athlete chose that lead
/// knowingly, and is not asked to change it.
pub(crate) async fn settle_deliberate_choice(
    resources: &Arc<ServerContext>,
    athlete: PostAthlete,
    lead: &str,
) {
    let now = Timestamp::now();
    let Some(zone) = active_zone(resources, athlete).await else {
        return;
    };
    let deliberate = match chosen_knowingly(resources, athlete, &zone, lead, now).await {
        Ok(deliberate) => deliberate,
        Err(e) => {
            warn!(error = %e, user_id = %athlete.user_id, "Lead offer: whether the lead was a deliberate choice is unreadable; it may still be offered");
            false
        }
    };
    if !deliberate {
        return;
    }
    if let Some(claim) = Claim::take(resources, athlete, now).await {
        claim.keep(now).await;
    }
}

/// Whether the sport was known and `lead` does not answer for it. Recorded
/// training is the stronger word, so a declared sport is read only without a
/// main one.
async fn chosen_knowingly(
    resources: &Arc<ServerContext>,
    athlete: PostAthlete,
    zone: &Zone,
    lead: &str,
    now: Timestamp,
) -> AppResult<bool> {
    let repos = &resources.common.repos;
    let (user, tenant) = (athlete.user_id, athlete.tenant_id);
    let Some(lead) = repos.agents.get_by_id(lead, user, tenant).await? else {
        return Ok(false);
    };
    let recorded = main_sport(resources, athlete, zone, now, &Provenance::default()).await?;
    let known = match recorded {
        Some(sport) => vec![sport],
        None => declared_sports(
            &repos
                .dossier
                .compose_dossier(
                    tenant,
                    user,
                    ai_scope::readable_policy(),
                    &ai_scope::admit_derived,
                    &ai_scope::admit_memory_by_stamp,
                )
                .await?,
        ),
    };
    Ok(!known.is_empty() && !answers_for(&lead, &known))
}

/// Whether the athlete answered the team step, and that or the first post
/// about their data is recent.
///
/// One who connected long after onboarding is new once their data lands.
/// Never a coach who does not train: their thread resolves the roster agent,
/// and no selection is made for them.
async fn is_new(resources: &ServerContext, athlete: PostAthlete, now: Timestamp) -> bool {
    let steps = match resources
        .common
        .repos
        .user_onboarding
        .get_onboarding_steps(&athlete.user_id.to_string())
        .await
    {
        Ok(steps) => steps,
        Err(e) => {
            warn!(error = %e, "Lead offer: the onboarding steps are unreadable; not offered");
            return false;
        }
    };
    if athlete_steps_waived(&steps) {
        return false;
    }
    let Some(answered) = steps
        .iter()
        .find(|step| step.step_id == STEP_COACH_PROPOSAL)
    else {
        return false;
    };
    let recent = |at: Timestamp| now - at < NEW_FOR;
    if answered.updated_at.is_some_and(recent) {
        return true;
    }
    match resources
        .common
        .repos
        .platform_post_claims
        .platform_post_posted_at(
            athlete.tenant_id,
            athlete.user_id,
            PostPurpose::FirstSync.as_str(),
        )
        .await
    {
        Ok(posted) => posted.is_some_and(recent),
        Err(e) => {
            warn!(error = %e, "Lead offer: when the first post was made is unreadable; not offered");
            false
        }
    }
}

/// Whether quiet hours or the athlete's own conversation holds the offer.
async fn held(
    resources: &ServerContext,
    athlete: PostAthlete,
    zone: &Zone,
    ground: &LandingGround,
    now: Timestamp,
) -> bool {
    if coach_quiet_hours(resources, athlete.user_id, athlete.tenant_id, now, zone).await {
        return true;
    }
    let who = Recipient {
        tenant_id: athlete.tenant_id,
        user_id: athlete.user_id,
        zone,
        destinations: &ground.destinations(),
    };
    wrote_where_it_lands(resources, who, now).await
}

/// [`standing`], or `None` when it cannot be read (logged).
async fn readable_standing(
    resources: &Arc<ServerContext>,
    athlete: PostAthlete,
    zone: &Zone,
    now: Timestamp,
    provenance: &Provenance,
) -> Option<(SportType, LeadStanding)> {
    standing(resources, athlete, zone, now, provenance)
        .await
        .unwrap_or_else(|e| {
            warn!(error = %e, user_id = %athlete.user_id, "Lead offer: the athlete's main sport or lead is unreadable; not offered");
            None
        })
}

/// The athlete's main sport and how their lead stands against it; `None`
/// while no sport is clearly theirs.
async fn standing(
    resources: &Arc<ServerContext>,
    athlete: PostAthlete,
    zone: &Zone,
    now: Timestamp,
    provenance: &Provenance,
) -> AppResult<Option<(SportType, LeadStanding)>> {
    let Some(sport) = main_sport(resources, athlete, zone, now, provenance).await? else {
        return Ok(None);
    };
    let standing = lead_standing(
        &resources.common.repos,
        athlete.tenant_id,
        athlete.user_id,
        &sport,
    )
    .await?;
    Ok(Some((sport, standing)))
}

/// The athlete's main sport over the recommendation window, from their stored
/// activities; `provenance` records what it was read from.
async fn main_sport(
    resources: &Arc<ServerContext>,
    athlete: PostAthlete,
    zone: &Zone,
    now: Timestamp,
    provenance: &Provenance,
) -> AppResult<Option<SportType>> {
    let config = AgentRecommendationConfig::from_env();
    let runtime: Arc<dyn ToolRuntime> = Arc::<ServerContext>::clone(resources);
    let read = stored_sport_profile(
        &runtime,
        (athlete.user_id, athlete.tenant_id),
        zone.date_at(now),
        config.window_days,
    );
    // A job of the platform's, about the athlete's own data and for them.
    let read = ai_scope::tracking(provenance.clone(), read);
    let profile: SportProfile = ai_scope::serve_over(Transport::PlatformJob, read).await?;
    Ok(profile.main_sport(config.min_activities_for_sport))
}

/// The offered agent's title and the lead's, by locale. A locale whose
/// translation cannot be read (logged) is left out: the offer then names both
/// by their canonical titles.
async fn titles_by_locale(
    resources: &ServerContext,
    better: &BetterLead,
) -> HashMap<&'static str, (String, String)> {
    let mut titles = HashMap::new();
    for locale in SUPPORTED_LOCALES {
        let mut pair = [better.agent.clone(), better.lead.clone()];
        let agents = &resources.common.repos.agents;
        if let Err(e) = agents.translate_agents(&mut pair, locale).await {
            warn!(error = %e, locale, "Lead offer: agent translations unreadable; naming them canonically");
            continue;
        }
        let [agent, lead] = pair;
        titles.insert(locale, (agent.title, lead.title));
    }
    titles
}

/// The one claim an athlete's offer is made under.
struct Claim<'a> {
    resources: &'a ServerContext,
    athlete: PostAthlete,
    lease: String,
}

impl<'a> Claim<'a> {
    /// Take the claim at `now`; `None` once it is settled, while another
    /// landing holds it, or when it cannot be taken (logged).
    async fn take(
        resources: &'a ServerContext,
        athlete: PostAthlete,
        now: Timestamp,
    ) -> Option<Self> {
        let claimed = resources
            .common
            .repos
            .platform_post_claims
            .claim_platform_post_once(
                athlete.tenant_id,
                athlete.user_id,
                PostPurpose::LeadOffer.as_str(),
                PostPurpose::NO_SUBJECT,
                now - POST_CLAIM_LEASE,
                now,
            )
            .await;
        match claimed {
            Ok(lease) => lease.map(|lease| Self {
                resources,
                athlete,
                lease,
            }),
            Err(e) => {
                warn!(error = %e, "Lead offer: the once-claim failed");
                None
            }
        }
    }

    /// Settle it for good: the offer was made, or is never to be.
    async fn keep(self, now: Timestamp) {
        let kept = self
            .resources
            .common
            .repos
            .platform_post_claims
            .mark_platform_post_posted(
                self.athlete.tenant_id,
                self.athlete.user_id,
                PostPurpose::LeadOffer.as_str(),
                PostPurpose::NO_SUBJECT,
                &self.lease,
                now,
            )
            .await;
        if let Err(e) = kept {
            warn!(error = %e, "Lead offer: settling the claim failed; it may be offered again");
        }
    }

    /// Give it back, so a later landing looks again.
    async fn release(self) {
        let released = self
            .resources
            .common
            .repos
            .platform_post_claims
            .release_platform_post(
                self.athlete.tenant_id,
                self.athlete.user_id,
                PostPurpose::LeadOffer.as_str(),
                PostPurpose::NO_SUBJECT,
                &self.lease,
            )
            .await;
        if let Err(e) = released {
            warn!(error = %e, "Lead offer: releasing the claim failed");
        }
    }
}
