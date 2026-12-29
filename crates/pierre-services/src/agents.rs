// ABOUTME: Agent business logic extracted from route handlers
// ABOUTME: Prerequisites checking, bulk assignment, rejection formatting, and provider display
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashSet;
use std::fmt::Write as _;
use std::hash::BuildHasher;
use std::slice;

use serde::Deserialize;

use dravr_cageux::models::sport_alias::{resolve_sport_type, sport_matches_family};
use pierre_config::agent_recommendations::AgentRecommendationConfig;
use pierre_core::models::agents::{Agent, AgentPrerequisites};
use pierre_core::models::{SportProfile, SportType};

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;

/// Platform default locale, re-exported from the messaging-strings registry so
/// callers in crates that don't depend on `pierre-contremaitre` (e.g. the
/// agent-proposal REST path) can default to it without a parallel constant.
pub use pierre_contremaitre::messaging_strings::DEFAULT_LOCALE;
use pierre_database::database::repositories::AgentsRepository;
use pierre_database::database::repositories::TenantRepository;
use pierre_database::database::repositories::UserRepository;
use pierre_database::repositories::CoachTools;
use pierre_groups::group_agent::require_athlete_facing;
use tracing::warn;
use uuid::Uuid;

/// A missing prerequisite for an agent, protocol-agnostic
#[derive(Debug)]
pub struct MissingPrerequisite {
    /// Type of prerequisite (provider, `activity_count`, `activity_type`)
    pub prerequisite_type: String,
    /// The specific requirement (e.g., "strava", "50 activities", "Run")
    pub requirement: String,
    /// Human-readable message explaining what's missing
    pub message: String,
}

/// Result of a prerequisites check
#[derive(Debug)]
pub struct PrerequisiteCheckResult {
    /// Whether all prerequisites are met
    pub met: bool,
    /// List of missing prerequisites (empty if all met)
    pub missing: Vec<MissingPrerequisite>,
}

/// Check if prerequisites are met given user's connected providers.
///
/// An agent's `providers` list names the providers it was written against,
/// but what it expresses is "needs activity data": a Garmin runner is as
/// valid for a running agent as a Strava one, and [`score_agent`] has always
/// gated on that reading. So a non-empty list is satisfied by any connected
/// provider, and the one missing prerequisite it can report names the listed
/// providers as examples of what to connect. An empty list needs nothing.
#[must_use]
pub fn check_prerequisites<S: BuildHasher>(
    prerequisites: &AgentPrerequisites,
    user_providers: &HashSet<String, S>,
) -> PrerequisiteCheckResult {
    let mut missing = Vec::new();

    if !meets_prerequisites(prerequisites, !user_providers.is_empty()) {
        let names: Vec<String> = prerequisites
            .providers
            .iter()
            .map(|p| capitalize_provider(p))
            .collect();
        missing.push(MissingPrerequisite {
            prerequisite_type: "provider".to_owned(),
            requirement: prerequisites.providers.join(", "),
            message: format!("Connect {} to unlock this agent", join_with_or(&names)),
        });
    }

    let met = missing.is_empty();
    PrerequisiteCheckResult { met, missing }
}

/// Whether an athlete meets an agent's `prerequisites`.
///
/// The rule [`check_prerequisites`] reports on, for a caller that knows only
/// whether a provider is connected.
#[must_use]
pub fn meets_prerequisites(prerequisites: &AgentPrerequisites, has_provider: bool) -> bool {
    has_provider || !needs_activity_data(prerequisites)
}

/// Whether the agent needs a fitness provider at all — the one reading of
/// `prerequisites.providers` that both the prerequisite check and the
/// recommendation scorer share.
fn needs_activity_data(prerequisites: &AgentPrerequisites) -> bool {
    !prerequisites.providers.is_empty()
}

/// "Strava", "Strava or Garmin", "Strava, Garmin or Whoop".
fn join_with_or(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

/// Outcome of scoring one agent against a user's profile.
#[derive(Debug, Clone, Copy)]
pub struct AgentRecommendation {
    /// Whether this agent is *eligible* for the "Recommended for you" set
    /// (providers connected and either a sport match or a cold-start starter).
    /// The caller still caps the surfaced set to `max_recommended` by score.
    pub eligible: bool,
    /// Relevance score in `0.0..=1.0` (higher is a better match). Used to rank
    /// the recommended set; ineligible agents keep their score for
    /// transparency but stay in the full catalog.
    pub match_score: f32,
}

/// Score a single agent against the user's connected providers and recent
/// sport mix, using the env-tunable [`AgentRecommendationConfig`].
///
/// An agent is only ever eligible when its provider prerequisites are met.
/// Beyond that:
/// - **Sport-specific** agents (non-empty `activity_types`) score by how much
///   the user's active sports overlap the agent's required types.
/// - **Sport-agnostic** agents (empty `activity_types`) help everyone, so once
///   their providers are connected they get `sport_agnostic_base_score`.
/// - With **no activity profile yet** (cold start), only the broadly-useful,
///   provider-free starter agents are eligible — everything sport- or
///   provider-gated waits until we can see what the user actually does.
#[must_use]
pub fn score_agent<S: BuildHasher>(
    prerequisites: &AgentPrerequisites,
    profile: Option<&SportProfile>,
    user_providers: &HashSet<String, S>,
    config: &AgentRecommendationConfig,
) -> AgentRecommendation {
    // Provider gate: an agent that needs a fitness provider requires the user to
    // have at least one connected — the same reading `check_prerequisites`
    // applies. The activity_types overlap below is what actually establishes
    // sport relevance. An agent with no provider prerequisite (sport-agnostic)
    // is never gated here.
    let needs_provider = needs_activity_data(prerequisites);
    if needs_provider && user_providers.is_empty() {
        return AgentRecommendation {
            eligible: false,
            match_score: 0.0,
        };
    }

    let sport_agnostic = prerequisites.activity_types.is_empty();

    match profile {
        Some(profile) if profile.total_activities > 0 => {
            if sport_agnostic {
                AgentRecommendation {
                    eligible: true,
                    match_score: config.sport_agnostic_base_score,
                }
            } else {
                let overlap = profile.activity_type_overlap(
                    &prerequisites.activity_types,
                    config.min_activities_for_sport,
                    config.min_share_for_sport,
                );
                let min_met = profile.total_activities >= prerequisites.min_activities;
                let match_score = if min_met {
                    overlap
                } else {
                    overlap * config.below_min_activities_penalty
                };
                AgentRecommendation {
                    eligible: overlap > 0.0,
                    match_score,
                }
            }
        }
        _ => {
            // Cold start: recommend only the broadly-useful agents that need
            // neither a provider nor a specific sport.
            let starter = sport_agnostic && prerequisites.providers.is_empty();
            AgentRecommendation {
                eligible: starter,
                match_score: if starter {
                    config.sport_agnostic_base_score
                } else {
                    0.0
                },
            }
        }
    }
}

/// Score a sport-specific agent for an athlete with no activity profile yet
/// against the sports they said they train (the about-you step).
///
/// [`score_agent`] keeps every sport-specific agent out of a cold start,
/// because there is nothing to see what the athlete does. The athlete's own
/// answer is something: a runner with a connected watch and no synced run yet
/// was led by the Mobility agent while the road-running agent waited
/// (carnet#1151). So a sport-specific agent is eligible here when one of its
/// activity types matches a declared sport, scored like
/// [`SportProfile::activity_type_overlap`]: the share of its activity types
/// the athlete declared, so an agent for exactly that sport ranks above one
/// that spreads across three.
///
/// No provider is asked for: a runner who connected nothing is still a
/// runner, and the running agent answers them better than whichever starter
/// comes first (carnet#2193). A sport-agnostic agent is never eligible
/// through this.
#[must_use]
pub fn score_declared_sport(
    prerequisites: &AgentPrerequisites,
    declared: &[SportType],
) -> AgentRecommendation {
    let ineligible = AgentRecommendation {
        eligible: false,
        match_score: 0.0,
    };
    if prerequisites.activity_types.is_empty() || declared.is_empty() {
        return ineligible;
    }
    let matches = prerequisites
        .activity_types
        .iter()
        .filter_map(|t| resolve_sport_type(t))
        .filter(|sport| declared.iter().any(|d| sport_matches_family(d, sport)))
        .count();
    if matches == 0 {
        return ineligible;
    }
    let match_score = f32::from(u16::try_from(matches).unwrap_or(u16::MAX))
        / f32::from(u16::try_from(prerequisites.activity_types.len()).unwrap_or(u16::MAX));
    AgentRecommendation {
        eligible: true,
        match_score,
    }
}

/// One candidate agent reduced to the fields the LLM re-ranking step reads.
///
/// Deliberately excludes the full `system_prompt` (bulk, and irrelevant to
/// *which* agent fits) so the re-rank prompt stays small and on-point — the
/// model ranks on `title` / `category` / `tags` / `blurb` only.
#[derive(Debug, Clone)]
pub struct ProposalCandidate {
    /// Agent id (slug) the model must echo back to select this agent.
    pub id: String,
    /// Agent display title.
    pub title: String,
    /// Agent category label (e.g. `training`, `recovery`).
    pub category: String,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// The "when to use this coach" / purpose blurb the model ranks on.
    pub blurb: String,
    /// Deterministic prefilter score, retained for fallback ordering.
    pub match_score: f32,
}

/// One agent the re-ranking step selected, in priority order.
#[derive(Debug, Clone)]
pub struct RankedSelection {
    /// Agent id echoed from the candidate list.
    pub id: String,
    /// One-sentence, second-person rationale for surfacing this agent.
    pub reason: String,
}

/// Human-readable language name for a BCP-47 `locale` code.
///
/// Used to instruct the re-rank LLM which language to write each `reason` in,
/// so the rationale matches the user's conversation language instead of
/// defaulting to English. Falls back to French — the platform default locale —
/// for unrecognized codes, keeping the reason consistent with the French
/// default the messaging-strings registry serves for those locales.
#[must_use]
pub fn language_name(locale: &str) -> &'static str {
    match base_locale(locale).as_str() {
        "en" => "English",
        "es" => "Spanish",
        "de" => "German",
        "pt" => "Portuguese",
        _ => "French",
    }
}

/// Lowercased primary subtag of a BCP-47 locale (`"fr-CA"` → `"fr"`).
fn base_locale(locale: &str) -> String {
    locale
        .split(['-', '_'])
        .next()
        .unwrap_or(locale)
        .to_ascii_lowercase()
}

/// The canonical serde code for a sport, with the `Other("…")` debug wrapper
/// unwrapped.
///
/// This is what the API sends: the clients hold the sport→label catalogue in
/// all five locales, so a prettified English string would arrive as something
/// they have to fold back into a code before they can translate it — which is
/// exactly the alias table `@pierre/shared-constants` used to carry.
#[must_use]
pub fn sport_code(label: &str) -> String {
    label
        .strip_circumfix("Other(\"", "\")")
        .unwrap_or(label)
        .to_owned()
}

/// Deterministic rationale localized to `locale` for a sport-matched agent.
///
/// Mirrors the language the re-rank LLM would write in, so the fallback path
/// (LLM unavailable or returned too few selections) does not leak English into
/// a non-English proposal. `sport` is the athlete's primary sport display name.
#[must_use]
pub fn fallback_reason_for_sport(sport: &str, locale: &str) -> String {
    match base_locale(locale).as_str() {
        "en" => format!("Matches your {sport} training."),
        "es" => format!("Coincide con tu entrenamiento de {sport}."),
        "de" => format!("Passt zu deinem {sport}-Training."),
        "pt" => format!("Combina com o teu treino de {sport}."),
        _ => format!("Correspond à ton entraînement en {sport}."),
    }
}

/// Deterministic rationale localized to `locale` for an all-round agent.
///
/// Counterpart to [`fallback_reason_for_sport`] used when no primary sport is
/// known or the agent has no activity-type prerequisites to match against.
#[must_use]
pub fn fallback_reason_generic(locale: &str) -> &'static str {
    match base_locale(locale).as_str() {
        "en" => "A solid all-round agent to start with.",
        "es" => "Un buen agente todoterreno para empezar.",
        "de" => "Ein solider Allround-Agent für den Anfang.",
        "pt" => "Um bom agente completo para começar.",
        _ => "Un bon agent polyvalent pour commencer.",
    }
}

/// Build the user-message body for the agent re-ranking LLM call.
///
/// Pairs the athlete `profile_summary` (a short human-readable description the
/// caller derives from the [`SportProfile`]) with the candidate list, asks for
/// at most `max` selections, and instructs the model to write each rationale in
/// the user's `locale` language. Pure and deterministic so it unit-tests
/// without an LLM.
#[must_use]
pub fn build_rerank_user_prompt(
    profile_summary: &str,
    candidates: &[ProposalCandidate],
    max: usize,
    locale: &str,
) -> String {
    let mut list = String::new();
    for candidate in candidates {
        let tags = if candidate.tags.is_empty() {
            String::new()
        } else {
            format!("\n  tags: {}", candidate.tags.join(", "))
        };
        let _ = writeln!(
            list,
            "- id: {id}\n  title: {title}\n  category: {category}{tags}\n  when_to_use: {blurb}",
            id = candidate.id,
            title = candidate.title,
            category = candidate.category,
            blurb = candidate.blurb,
        );
    }
    format!(
        "Athlete profile:\n{profile_summary}\n\nCandidate personas:\n{list}\n\
         Select at most {max} personas that best fit this athlete right now. \
         Write each \"reason\" in {language}.",
        language = language_name(locale),
    )
}

/// Raw shape the model returns; mapped into [`RankedSelection`] after
/// validating ids against the candidate set.
#[derive(Debug, Deserialize)]
struct RawSelection {
    id: String,
    reason: String,
}

/// Parse the model's response into ordered selections.
///
/// Tolerant of the model wrapping the JSON array in prose or a markdown fence:
/// the first `[` and last `]` delimit the array. Selections referencing an id
/// outside `valid_ids` are dropped, duplicates are removed (first wins), and
/// the result is capped at `max`. Returns an empty vec on any parse failure —
/// the caller then falls back to deterministic ordering.
#[must_use]
pub fn parse_rerank_response<S: BuildHasher>(
    content: &str,
    valid_ids: &HashSet<String, S>,
    max: usize,
) -> Vec<RankedSelection> {
    let Some(array) = extract_json_array(content) else {
        return Vec::new();
    };
    let Ok(raw) = serde_json::from_str::<Vec<RawSelection>>(array) else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    raw.into_iter()
        .filter(|s| valid_ids.contains(&s.id) && seen.insert(s.id.clone()))
        .take(max)
        .map(|s| RankedSelection {
            id: s.id,
            reason: s.reason.trim().to_owned(),
        })
        .collect()
}

/// Slice the substring spanning the first `[` to the last `]`, or `None` when
/// the content holds no bracket pair.
pub(crate) fn extract_json_array(content: &str) -> Option<&str> {
    let start = content.find('[')?;
    let end = content.rfind(']')?;
    (end > start).then(|| &content[start..=end])
}

/// Format a rejection reason by combining the base reason with optional notes
///
/// Returns just the reason if notes are empty or absent,
/// otherwise combines them as "reason: notes".
#[must_use]
pub fn format_rejection_reason(reason: &str, notes: Option<&str>) -> String {
    match notes {
        Some(n) if !n.trim().is_empty() => format!("{reason}: {}", n.trim()),
        _ => reason.to_owned(),
    }
}

/// Result of a bulk agent assignment operation
#[derive(Debug)]
pub struct BulkAssignmentResult {
    /// The users whose assignment this call changed, in request order: newly
    /// assigned, or newly unassigned. A user who already had the agent (or
    /// already did not) is not among them, since nothing happened to them.
    pub affected_users: Vec<Uuid>,
    /// Total number of users requested
    pub total_requested: usize,
}

/// Assign an agent to multiple users after verifying tenant membership
///
/// Each target user is validated to belong to the specified tenant before
/// the assignment is made. Fails on the first tenant membership violation.
///
/// # Errors
///
/// Returns error if any user ID is invalid, any user doesn't belong to the tenant,
/// or any database operation fails
pub async fn bulk_assign_agent<DB: TenantRepository + ?Sized>(
    manager: &dyn AgentsRepository,
    database: &DB,
    agent_id: &str,
    tenant_id: TenantId,
    admin_user_id: Uuid,
    user_ids: &[String],
) -> AppResult<BulkAssignmentResult> {
    let mut assigned = Vec::new();

    for user_id_str in user_ids {
        let user_id = Uuid::parse_str(user_id_str)
            .map_err(|_| AppError::invalid_input(format!("Invalid user ID: {user_id_str}")))?;

        verify_tenant_membership(database, user_id, tenant_id).await?;

        if manager
            .assign_agent(agent_id, user_id, admin_user_id)
            .await?
        {
            assigned.push(user_id);
        }
    }

    Ok(BulkAssignmentResult {
        affected_users: assigned,
        total_requested: user_ids.len(),
    })
}

/// Unassign an agent from multiple users after verifying tenant membership
///
/// Each target user is validated to belong to the specified tenant before
/// the unassignment. Fails on the first tenant membership violation.
///
/// # Errors
///
/// Returns error if any user ID is invalid, any user doesn't belong to the tenant,
/// or any database operation fails
pub async fn bulk_unassign_agent<DB: TenantRepository + ?Sized>(
    manager: &dyn AgentsRepository,
    database: &DB,
    agent_id: &str,
    tenant_id: TenantId,
    user_ids: &[String],
) -> AppResult<BulkAssignmentResult> {
    let mut removed = Vec::new();

    for user_id_str in user_ids {
        let user_id = Uuid::parse_str(user_id_str)
            .map_err(|_| AppError::invalid_input(format!("Invalid user ID: {user_id_str}")))?;

        verify_tenant_membership(database, user_id, tenant_id).await?;

        if manager.unassign_agent(agent_id, user_id).await? {
            removed.push(user_id);
        }
    }

    Ok(BulkAssignmentResult {
        affected_users: removed,
        total_requested: user_ids.len(),
    })
}

/// Verify that a user belongs to a specific tenant
///
/// # Errors
///
/// Returns error if the user is not a member of the specified tenant
async fn verify_tenant_membership<DB: TenantRepository + ?Sized>(
    database: &DB,
    user_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<()> {
    let user_tenants = database.list_for_user(user_id).await.map_err(|e| {
        AppError::database(format!(
            "Failed to verify tenant membership for user {user_id}: {e}"
        ))
    })?;

    user_tenants
        .iter()
        .any(|t| t.id == tenant_id)
        .ok_or_else(|| {
            AppError::auth_invalid(format!("User {user_id} does not belong to this tenant"))
        })
}

/// Capitalize provider name for user-friendly display
#[must_use]
pub fn capitalize_provider(provider: &str) -> String {
    let provider_lower = provider.to_lowercase();
    match provider_lower.as_str() {
        "strava" => "Strava".to_owned(),
        "garmin" => "Garmin".to_owned(),
        "terra" => "Terra".to_owned(),
        _ => {
            let mut chars = provider.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        }
    }
}

/// Whether this user may see coach-facing agents (tagged
/// [`Agent::COACH_TOOL_TAG`]).
///
/// Only users who coach others (`users.coaches_others`, the onboarding role
/// answer) get them. Athletes never see, find, or get recommended a
/// coach-facing agent, on any surface that lists the catalogue. The reply
/// style (`coaching_persona`) plays no part: it is a voice, not a role
/// (carnet#827).
///
/// Fails closed: any user-lookup error resolves to `false`, so a transient
/// failure hides coach tools rather than leaking them to an athlete.
pub async fn user_sees_coach_tools(users: &dyn UserRepository, user_id: Uuid) -> bool {
    users.coaches_others(user_id).await.unwrap_or(false)
}

/// [`user_sees_coach_tools`] as the audience a catalogue read takes.
pub async fn coach_tools_for(users: &dyn UserRepository, user_id: Uuid) -> CoachTools {
    if user_sees_coach_tools(users, user_id).await {
        CoachTools::Include
    } else {
        CoachTools::Exclude
    }
}

/// Leave out of `items` the coach-facing agents this user may not see
/// ([`user_sees_coach_tools`]); `agent_of` reads each item's agent.
///
/// The one audience rule for every list of a user's agents: an athlete never
/// sees an agent written for a coach.
pub async fn retain_visible_agents<T, F>(
    users: &dyn UserRepository,
    user_id: Uuid,
    items: &mut Vec<T>,
    agent_of: F,
) where
    T: Send,
    F: Fn(&T) -> &Agent + Send,
{
    if !user_sees_coach_tools(users, user_id).await {
        items.retain(|item| !agent_of(item).is_coach_facing());
    }
}

/// Whether `agent_id` names a coach-facing agent this user may not be given.
/// To them it reads as an agent that does not exist, as on every list.
///
/// # Errors
///
/// Returns the repository error if looking the agent up fails.
pub async fn is_hidden_coach_tool(
    agents: &dyn AgentsRepository,
    users: &dyn UserRepository,
    agent_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<bool> {
    let coach_facing = agents
        .get_by_id(agent_id, user_id, tenant_id)
        .await?
        .is_some_and(|agent| agent.is_coach_facing());
    Ok(coach_facing && !user_sees_coach_tools(users, user_id).await)
}

/// The agent `agent_id` names, when `user_id` may bind a conversation to it.
///
/// An agent they can read, and a coach-facing one only when they coach
/// others ([`user_sees_coach_tools`]) — the rule `/agent add`
/// and the activate tool already apply.
///
/// # Errors
///
/// Returns [`AppError::not_found`] for an agent the user cannot read,
/// [`AppError::invalid_input`] for a coach-facing agent named by an athlete,
/// or the repository error if the lookup fails.
pub async fn require_bindable_agent(
    agents: &dyn AgentsRepository,
    users: &dyn UserRepository,
    agent_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<Agent> {
    let agent = agents
        .get_by_id(agent_id, user_id, tenant_id)
        .await?
        .ok_or_else(|| AppError::not_found(format!("Agent {agent_id}")))?;
    if agent.is_coach_facing() && !user_sees_coach_tools(users, user_id).await {
        return Err(AppError::invalid_input(
            "A coach-facing agent answers coaches only",
        ));
    }
    Ok(agent)
}

/// [`require_bindable_agent`] for a group room's conversation.
///
/// A room's turns reach every member, so no coach-facing agent answers there, whoever binds
/// it — the rule every path that sets a group's agent applies.
///
/// # Errors
///
/// As [`require_bindable_agent`], plus [`AppError::invalid_input`] for any
/// coach-facing agent.
pub async fn require_room_agent(
    agents: &dyn AgentsRepository,
    users: &dyn UserRepository,
    agent_id: &str,
    user_id: Uuid,
    tenant_id: TenantId,
) -> AppResult<Agent> {
    let agent = require_bindable_agent(agents, users, agent_id, user_id, tenant_id).await?;
    require_athlete_facing(&agent)?;
    Ok(agent)
}

/// `agent`'s name in `locale`, or its canonical name when its translation
/// cannot be read.
pub async fn localized_name(
    agents: &dyn AgentsRepository,
    mut agent: Agent,
    locale: &str,
) -> String {
    if let Err(e) = agents
        .translate_agents(slice::from_mut(&mut agent), locale)
        .await
    {
        warn!(error = %e, agent_id = %agent.id, locale, "agent's translation unreadable; using its canonical name");
    }
    agent.title
}
