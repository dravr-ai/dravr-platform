// ABOUTME: The messaging intake walk — profile type, the seven PAR-Q+ questions verbatim, then the check-in cadence
// ABOUTME: Fixed topic list, strict answer parsing, and the durable step records both surfaces share

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Structured intake for athletes who arrive through a messaging channel.
//!
//! ## Why the platform asks these, and not the agent
//!
//! Web and mobile ask profile type and the PAR-Q+ on real wizard steps. A
//! messaging athlete reached neither: the pillar walk covers *who they are*
//! conversationally, but nothing covered *whether it is safe for them to train*
//! — the PAR-Q+ was built, wired to `GET/POST /api/me/parq`, and asked on two
//! surfaces out of three.
//!
//! The pillar walk is the wrong machinery to fix that with. It hands a topic to
//! the model and lets it ask in its own words, then infers the answer from the
//! reply. For a standardised pre-participation instrument the wording *is* the
//! instrument, and an inferred "no" on chest pain is a safety failure, not a
//! rounding error. So the platform renders these questions verbatim and parses
//! the answers strictly — the same posture `agent_choice` takes for a numeric
//! selection, and for the same reason.
//!
//! ## Getting out of the way
//!
//! A "Yes" never blocks anything; neither does silence. Each question is asked
//! at most [`MAX_ANSWER_ATTEMPTS`] times, counted from the delivered-probe
//! ledger, and an athlete who answers something else twice ends the intake
//! rather than being asked a third time. Insisting on a medical form in a
//! stranger's first conversation is worse than not screening them, and the
//! screen stays reachable afterwards.
//!
//! ## How often the coach writes first
//!
//! The walk ends on the one question that is not a screen: how often the coach
//! may check in on its own (carnet#831) — daily, three times a week, weekly or
//! never. The web and the phone ask it as an onboarding step; here it is the
//! last numbered question, parsed as strictly as the others, and stored where
//! Settings stores it. A coach who does not train is not asked: the check-in
//! reads the athlete's own training, and they have none.
//!
//! ## Sharing the answer with the other surfaces
//!
//! Completion is recorded as the same durable step rows the wizard writes —
//! `profile_type` and `parq` — so answering on any surface counts everywhere,
//! exactly as pillar coverage already does. That is also the only way to tell
//! "screened, all clear" from "never asked": a clean PAR-Q writes no facts at
//! all, since only a "Yes" raises a flag — a clean answer only ever removes
//! the flag an earlier "Yes" to the same question left.

use dravr_tronc::text::fold_for_match;
use pierre_contremaitre::messaging_strings::{
    KEY_INTAKE_CHECK_IN, KEY_INTAKE_PARQ_CHEST_PAIN, KEY_INTAKE_PARQ_CHRONIC_CONDITION,
    KEY_INTAKE_PARQ_DIZZINESS, KEY_INTAKE_PARQ_HEART_CONDITION, KEY_INTAKE_PARQ_JOINT_PROBLEM,
    KEY_INTAKE_PARQ_MEDICATION, KEY_INTAKE_PARQ_SUPERVISED_ONLY, KEY_INTAKE_PERSONA,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{CheckInCadence, TenantId, TopicSlug};
use pierre_database::repositories::{
    HarnessMemoryRepository, OnboardingStepRecord, TenantRepository, UserOnboardingRepository,
};
use pierre_database::{AgentRepos, RepositoryRegistry};
use uuid::Uuid;

use crate::agent_store::{join_team, require_joinable};
use crate::agents::{coach_tools_for, require_bindable_agent};
use crate::parq::{persist_parq_flags, retire_parq_flags};
use crate::personal_thread::find_personal_thread;

/// How many times one question may be put to the athlete.
///
/// The first delivery plus a single re-ask: enough to survive a crossed
/// message, short of an interrogation. Past it the intake stands aside.
pub const MAX_ANSWER_ATTEMPTS: usize = 2;

/// Step id for the profile-type answer, shared with the web wizard.
pub const STEP_PROFILE_TYPE: &str = "profile_type";
/// Step id for the PAR-Q screen, shared with the web wizard.
pub const STEP_PARQ: &str = "parq";
/// Step status meaning the athlete answered.
pub const STATUS_COMPLETE: &str = "complete";
/// Step status meaning the intake stood aside without an answer.
pub const STATUS_SKIPPED: &str = "skipped";
/// Step status meaning the step is not part of this person's journey.
///
/// Written for the athlete-only steps (`about_you`, `parq`) when someone says
/// they coach others and do not train themselves, and on the « I train too »
/// setting's own row (`own_training`). Distinct from
/// [`STATUS_SKIPPED`] on purpose: a skipped screen was offered and declined, a
/// not-applicable one was never theirs to answer — and every surface reads it
/// to keep the athlete questions, and the pillar walk, away from that coach.
pub const STATUS_NOT_APPLICABLE: &str = "not_applicable";
/// Step id for the about-you answers, shared with the web wizard.
pub(crate) const STEP_ABOUT_YOU: &str = "about_you";
/// Step id of the coach-only answer the « I train too » setting records
/// ([`crate::trains_setting::set_trains`]), always [`STATUS_NOT_APPLICABLE`].
///
/// Server-only: no client writes it (`PUT /api/me/onboarding/steps` knows no
/// such step), and [`athlete_steps_waived`] reads it beside the waivers on
/// the athlete steps. The wizard and the chat intake record a coach who does
/// not train on those steps' own rows, where nothing was answered yet. The
/// setting changes an answer given long after, when `about_you` and `parq`
/// may both hold one: a row of its own means turning training off never
/// overwrites either, so on again finds them as they were, and an answer
/// landing at the same moment is never written over.
pub(crate) const STEP_OWN_TRAINING: &str = "own_training";
/// Step id for the check-in cadence answer, shared with the web and mobile
/// onboarding step.
pub const STEP_CHECK_IN: &str = "check_in";

/// The onboarding step that proposes the athlete's team; its Start and its
/// Skip both name the lead agent (carnet#1101).
pub(crate) const STEP_COACH_PROPOSAL: &str = "coach_proposal";

/// One question in the intake, in the order it is asked.
///
/// Profile type comes first for the same reason it is step 1 on the web: it is
/// the cheapest question in the set and it decides which voice the agent
/// answers in from that turn onward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntakeTopic {
    /// Athlete or agent — mirrors the wizard's profile-type step.
    Persona,
    /// PAR-Q+ Q1 — diagnosed heart condition.
    HeartCondition,
    /// PAR-Q+ Q2 — chest pain at rest or during activity.
    ChestPain,
    /// PAR-Q+ Q3 — dizziness or loss of consciousness.
    Dizziness,
    /// PAR-Q+ Q4 — another diagnosed chronic condition.
    ChronicCondition,
    /// PAR-Q+ Q5 — prescribed medication for a chronic condition.
    Medication,
    /// PAR-Q+ Q6 — bone, joint or soft-tissue problem.
    JointProblem,
    /// PAR-Q+ Q7 — advised to train only under medical supervision.
    SupervisedOnly,
    /// How often the coach checks in on its own — mirrors the onboarding
    /// step of the same name.
    CheckIn,
}

/// Every intake topic, in the order they are asked.
pub const INTAKE_TOPICS: [IntakeTopic; 9] = [
    IntakeTopic::Persona,
    IntakeTopic::HeartCondition,
    IntakeTopic::ChestPain,
    IntakeTopic::Dizziness,
    IntakeTopic::ChronicCondition,
    IntakeTopic::Medication,
    IntakeTopic::JointProblem,
    IntakeTopic::SupervisedOnly,
    IntakeTopic::CheckIn,
];

impl IntakeTopic {
    /// The PAR-Q+ question id this topic screens, or `None` for profile type
    /// and the check-in cadence.
    ///
    /// These are the ids [`crate::parq::PARQ_QUESTION_IDS`] already uses, so a
    /// flag raised in chat is the same row as one raised through the API.
    #[must_use]
    pub const fn parq_id(self) -> Option<&'static str> {
        match self {
            Self::Persona | Self::CheckIn => None,
            Self::HeartCondition => Some("heart_condition"),
            Self::ChestPain => Some("chest_pain"),
            Self::Dizziness => Some("dizziness"),
            Self::ChronicCondition => Some("chronic_condition"),
            Self::Medication => Some("medication"),
            Self::JointProblem => Some("joint_problem"),
            Self::SupervisedOnly => Some("supervised_only"),
        }
    }

    /// The slug recorded in the delivered-probe ledger.
    #[must_use]
    pub fn slug(self) -> TopicSlug {
        let tail = match self {
            Self::Persona => "persona",
            Self::CheckIn => STEP_CHECK_IN,
            screen => screen.parq_id().unwrap_or_default(),
        };
        TopicSlug::new(format!("intake:{tail}"))
    }

    /// The messaging-strings key holding this question's text.
    ///
    /// Returns the registry's own constants rather than re-typing the key
    /// literals, so a renamed key is a compile error here instead of a question
    /// that silently renders as the empty string.
    #[must_use]
    pub const fn string_key(self) -> &'static str {
        match self {
            Self::Persona => KEY_INTAKE_PERSONA,
            Self::HeartCondition => KEY_INTAKE_PARQ_HEART_CONDITION,
            Self::ChestPain => KEY_INTAKE_PARQ_CHEST_PAIN,
            Self::Dizziness => KEY_INTAKE_PARQ_DIZZINESS,
            Self::ChronicCondition => KEY_INTAKE_PARQ_CHRONIC_CONDITION,
            Self::Medication => KEY_INTAKE_PARQ_MEDICATION,
            Self::JointProblem => KEY_INTAKE_PARQ_JOINT_PROBLEM,
            Self::SupervisedOnly => KEY_INTAKE_PARQ_SUPERVISED_ONLY,
            Self::CheckIn => KEY_INTAKE_CHECK_IN,
        }
    }

    /// How many times this topic has already been put to the athlete.
    ///
    /// Counted from the ledger rather than stored: a re-ask pushes the slug
    /// again, so the ledger carries the attempt count for free and a resumed
    /// conversation cannot lose it.
    #[must_use]
    pub fn attempts(self, probed: &[TopicSlug]) -> usize {
        let slug = self.slug();
        probed.iter().filter(|s| **s == slug).count()
    }

    /// The next topic to ask, given the ledger.
    ///
    /// The first topic after the last one delivered that nobody has been asked
    /// yet: a topic is recorded when it is *delivered*, a delivered question is
    /// either answered or ends the intake, and topics go in order. An intake
    /// that opened past the role question ([`Self::first`]) never comes back to
    /// it.
    #[must_use]
    pub fn next(probed: &[TopicSlug]) -> Option<Self> {
        let after = Self::awaiting(probed)
            .and_then(|last| INTAKE_TOPICS.iter().position(|topic| *topic == last))
            .map_or(0, |at| at + 1);
        INTAKE_TOPICS
            .into_iter()
            .skip(after)
            .find(|topic| topic.attempts(probed) == 0)
    }

    /// The topic an intake opens with: the role question, or the first PAR-Q+
    /// question once the role is answered ([`STEP_PROFILE_TYPE`] `complete`),
    /// on another surface or by the « I train too » setting.
    ///
    /// Asking the role again would let a coach who trains answer « athlete »
    /// and lose the record that they coach others.
    #[must_use]
    pub fn first(steps: &[OnboardingStepRecord]) -> Self {
        if answered(steps, STEP_PROFILE_TYPE) {
            Self::HeartCondition
        } else {
            Self::Persona
        }
    }

    /// The topic the athlete's current message is answering: the last one
    /// delivered.
    #[must_use]
    pub fn awaiting(probed: &[TopicSlug]) -> Option<Self> {
        probed
            .last()
            .and_then(|slug| INTAKE_TOPICS.into_iter().find(|t| t.slug() == *slug))
    }
}

/// What the athlete said they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonaAnswer {
    /// Trains for themselves.
    Athlete,
    /// Coaches other people and does not train themselves.
    Coach,
    /// Coaches other people and trains too.
    CoachAndAthlete,
}

impl PersonaAnswer {
    /// Whether the athlete-only questions (PAR-Q+, about-you, the pillar walk)
    /// belong to this person's journey. Only a coach who does not train is
    /// spared them.
    #[must_use]
    pub const fn trains(self) -> bool {
        !matches!(self, Self::Coach)
    }
}

/// Affirmative tokens across the five compiled-in locales.
///
/// A fixed table rather than a locale lookup on purpose: an athlete whose
/// locale we resolved wrongly still gets their "yes" understood, and these
/// words do not drift. Accents are stripped before comparison, so `sí` and
/// `si`, `não` and `nao` both land here.
const YES_TOKENS: [&str; 8] = ["yes", "y", "oui", "o", "si", "ja", "j", "sim"];

/// Negative tokens across the five compiled-in locales.
const NO_TOKENS: [&str; 6] = ["no", "n", "non", "nein", "nao", "nee"];

/// Tokens naming someone who trains themselves.
const ATHLETE_TOKENS: [&str; 6] = ["athlete", "atleta", "sportler", "athletin", "moi", "me"];

/// Tokens naming someone who agents others.
const COACH_TOKENS: [&str; 6] = [
    "coach",
    "entraineur",
    "entrenador",
    "trainer",
    "treinador",
    "coaching",
];

/// Tokens naming someone who coaches others and trains too.
///
/// Compared against the whole normalised message, like the other tables, so
/// the two-word French answer is listed as it is typed.
const BOTH_TOKENS: [&str; 6] = ["both", "les deux", "deux", "ambos", "ambas", "beides"];

/// The answer as the token tables spell it: folded for matching
/// ([`fold_for_match`]: accents, case and spacing set aside), then stripped of
/// the sentence punctuation a typed answer ends with.
fn normalise(text: &str) -> String {
    fold_for_match(text)
        .chars()
        .filter(|c| !matches!(c, '.' | '!' | ',' | ';' | ':'))
        .collect()
}

/// Parse a reply to a yes/no question.
///
/// Deliberately strict: the whole message must be the answer. "yes" and "1"
/// answer the question; "yes but only when I sprint" does not, because a
/// qualified answer to a medical screen is a conversation the agent should
/// have, not a flag the platform should raise on its own.
#[must_use]
pub fn parse_yes_no(text: &str) -> Option<bool> {
    let token = normalise(text);
    if token == "1" || YES_TOKENS.contains(&token.as_str()) {
        return Some(true);
    }
    if token == "2" || NO_TOKENS.contains(&token.as_str()) {
        return Some(false);
    }
    None
}

/// Parse a reply to the profile-type question.
///
/// Same strictness as [`parse_yes_no`], and the same numbering the question
/// presents: 1 is the athlete, 2 the coach who does not train, 3 both.
#[must_use]
pub fn parse_persona(text: &str) -> Option<PersonaAnswer> {
    let token = normalise(text);
    if token == "1" || ATHLETE_TOKENS.contains(&token.as_str()) {
        return Some(PersonaAnswer::Athlete);
    }
    if token == "2" || COACH_TOKENS.contains(&token.as_str()) {
        return Some(PersonaAnswer::Coach);
    }
    if token == "3" || BOTH_TOKENS.contains(&token.as_str()) {
        return Some(PersonaAnswer::CoachAndAthlete);
    }
    None
}

/// Tokens naming a check-in every morning.
const DAILY_TOKENS: [&str; 5] = ["daily", "quotidien", "diario", "taglich", "diariamente"];

/// Tokens naming a check-in once a week.
const WEEKLY_TOKENS: [&str; 5] = ["weekly", "hebdomadaire", "semanal", "wochentlich", "hebdo"];

/// Tokens naming no check-in at all.
const OFF_TOKENS: [&str; 6] = ["off", "never", "jamais", "nunca", "nie", "aucun"];

/// Parse a reply to the check-in question.
///
/// Same strictness as [`parse_persona`], and the same numbering the question
/// presents: 1 is every morning, 2 three mornings a week, 3 once a week, 4
/// never. "Three a week" has no one-word form in any locale, so it is the
/// number alone.
#[must_use]
pub fn parse_check_in(text: &str) -> Option<CheckInCadence> {
    let token = normalise(text);
    if token == "1" || DAILY_TOKENS.contains(&token.as_str()) {
        return Some(CheckInCadence::Daily);
    }
    if token == "2" {
        return Some(CheckInCadence::ThreePerWeek);
    }
    if token == "3" || WEEKLY_TOKENS.contains(&token.as_str()) {
        return Some(CheckInCadence::Weekly);
    }
    if token == "4" || OFF_TOKENS.contains(&token.as_str()) {
        return Some(CheckInCadence::Off);
    }
    None
}

/// Persist a "Yes" to one PAR-Q question as an agent-visible medical flag.
///
/// A "No" raises nothing, which is what the API path does too — only a raised
/// flag is a fact — and retires the flag an earlier "Yes" left on that
/// question ([`record_parq_no`]). Whether the screen happened at all is
/// carried by the step row, not by the absence of flags.
///
/// # Errors
///
/// Returns the repository error if the fact upsert fails.
pub async fn record_parq_yes<R>(
    repo: &R,
    tenant_id: TenantId,
    user_id: &str,
    topic: IntakeTopic,
) -> AppResult<u64>
where
    R: HarnessMemoryRepository + ?Sized,
{
    let Some(id) = topic.parq_id() else {
        return Ok(0);
    };
    persist_parq_flags(repo, tenant_id, user_id, &[id.to_owned()]).await
}

/// Record a "No" to one PAR-Q question: the flag an earlier "Yes" to it
/// raised is retired, exactly as a clean answer on the API path retires it.
///
/// Only that question's PAR-Q flag goes. A medical fact a coach tool raised,
/// and the flag on any question this answer does not address, stay on file.
/// Returns the number of flag rows retired — zero for an athlete with no flag
/// on the question, and for the profile-type topic.
///
/// # Errors
///
/// Returns the repository error if the fact delete fails.
pub async fn record_parq_no<R>(
    repo: &R,
    tenant_id: TenantId,
    user_id: &str,
    topic: IntakeTopic,
) -> AppResult<u64>
where
    R: HarnessMemoryRepository + ?Sized,
{
    let Some(id) = topic.parq_id() else {
        return Ok(0);
    };
    retire_parq_flags(repo, tenant_id, user_id, &[id.to_owned()]).await
}

/// The role an answer records: whether this person coaches others
/// (`users.coaches_others`).
///
/// A role, never a style (carnet#827). Both coach answers record that the
/// person coaches others, which puts the group step in their onboarding and the
/// coach-facing agents in their catalogue; the athlete answer records that they
/// do not. None of them touches `coaching_persona`: the voice the agent uses in
/// the person's own conversation stays the style they had (`casual` by default)
/// or later pick under Settings. Mirrors the web step exactly.
#[must_use]
pub const fn coaches_others_for(answer: PersonaAnswer) -> bool {
    match answer {
        PersonaAnswer::Athlete => false,
        PersonaAnswer::Coach | PersonaAnswer::CoachAndAthlete => true,
    }
}

/// Record a finished (or abandoned) intake on the durable step rows.
///
/// Both surfaces read these, so an athlete screened in chat is not screened
/// again on the web, and vice versa.
///
/// # Errors
///
/// Returns the repository error if either step write fails.
pub async fn record_steps<R>(
    repo: &R,
    user_id: &str,
    tenant_id: Option<&str>,
    persona_status: &str,
    parq_status: &str,
) -> AppResult<()>
where
    R: UserOnboardingRepository + ?Sized,
{
    // The PAR-Q row first: it carries a coach-only answer, so a read between
    // the two finds no role or `trains: false`, never `true` (carnet#2060).
    repo.set_onboarding_step(user_id, STEP_PARQ, parq_status, None, tenant_id)
        .await?;
    repo.set_onboarding_step(user_id, STEP_PROFILE_TYPE, persona_status, None, tenant_id)
        .await
}

/// Record the check-in step on the durable step rows, as the onboarding step
/// on the web and the phone records it.
///
/// # Errors
///
/// Returns the repository error if the step write fails.
pub async fn record_check_in_step<R>(
    repo: &R,
    user_id: &str,
    tenant_id: Option<&str>,
    status: &str,
) -> AppResult<()>
where
    R: UserOnboardingRepository + ?Sized,
{
    repo.set_onboarding_step(user_id, STEP_CHECK_IN, status, None, tenant_id)
        .await
}

/// Whether the intake still has something to ask this athlete.
///
/// False once either surface has recorded both steps — answered or skipped. A
/// skipped step counts: the athlete already declined once, and re-opening the
/// screen every time they start a conversation is how a safety feature becomes
/// something people learn to dismiss. False too once the role is recorded
/// beside the coach-only answer ([`athlete_steps_waived`]): the PAR-Q is not
/// theirs, whether or not its own row says so.
#[must_use]
pub fn is_outstanding(steps: &[OnboardingStepRecord]) -> bool {
    let recorded = |id: &str| steps.iter().any(|step| step.step_id == id);
    !(recorded(STEP_PROFILE_TYPE) && (recorded(STEP_PARQ) || athlete_steps_waived(steps)))
}

/// Whether this person said they coach others and do not train themselves.
///
/// Read from the durable step rows, which every surface writes: any
/// athlete-only step marked [`STATUS_NOT_APPLICABLE`] means the athlete
/// questions are not theirs. The chat intake marks `parq`; the wizard marks
/// both `about_you` and `parq`; the « I train too » setting marks its own
/// row, `own_training`.
#[must_use]
pub fn athlete_steps_waived(steps: &[OnboardingStepRecord]) -> bool {
    steps
        .iter()
        .any(|step| waives_athlete_steps(&step.step_id, &step.status))
}

/// Whether this person trains, from the role answer on the durable step rows:
/// the one rule every client reads, served on `GET /api/me/onboarding-status`.
///
/// - `Some(false)`: they coach others and do not train
///   ([`athlete_steps_waived`]), as answered on any surface.
/// - `Some(true)`: the role question is answered ([`STEP_PROFILE_TYPE`]
///   `complete`) and the athlete steps are theirs: an athlete, or a coach
///   who trains too.
/// - `None`: the answer is not recorded yet (the question unanswered or
///   put off), so nobody can say. A client treats it as training: nothing
///   is taken away on a guess.
#[must_use]
pub fn trains(steps: &[OnboardingStepRecord]) -> Option<bool> {
    if athlete_steps_waived(steps) {
        return Some(false);
    }
    answered(steps, STEP_PROFILE_TYPE).then_some(true)
}

/// Whether the person answered `step_id`: its row reads [`STATUS_COMPLETE`].
pub(crate) fn answered(steps: &[OnboardingStepRecord], step_id: &str) -> bool {
    steps
        .iter()
        .any(|step| step.step_id == step_id && step.status == STATUS_COMPLETE)
}

/// Whether writing `status` to `step_id` is the coach-only answer.
fn waives_athlete_steps(step_id: &str, status: &str) -> bool {
    [STEP_PARQ, STEP_ABOUT_YOU, STEP_OWN_TRAINING].contains(&step_id)
        && status == STATUS_NOT_APPLICABLE
}

/// Release the athlete's agent signup picked for a coach who does not train.
///
/// Called by every surface right after it writes a step, so the answer and
/// the selection never disagree: the starter is an athlete's, and this person
/// said they coach others and have no training of their own. Any other step
/// write is a no-op. The agent their groups answer with is the group's own,
/// untouched.
///
/// The selection is cleared rather than pointed at the roster agent: a thread
/// of their own bound without one resolves its agent from the answer
/// ([`crate::conversation_forge::selected_or_system_agent`]) — the messaging
/// DM at every turn, an in-app thread when it is forged — so an answer that
/// changes later reads the new answer's agent, with no selection left behind
/// to undo. An in-app thread already bound keeps its agent until something
/// rebinds it: the « I train too » setting rebinds their own thread and their
/// plan thread ([`crate::trains_setting::set_trains`]).
///
/// The answer is the person's, like the step rows, while the selection is per
/// membership: every membership is cleared, not only the tenant the answer
/// arrived through.
///
/// # Errors
///
/// Returns the repository error if listing the memberships or clearing a
/// selection fails.
pub async fn release_coach_only_agent<T>(
    tenants: &T,
    user_id: Uuid,
    step_id: &str,
    status: &str,
) -> AppResult<()>
where
    T: TenantRepository + ?Sized,
{
    if !waives_athlete_steps(step_id, status) {
        return Ok(());
    }
    for tenant_id in tenants.list_membership_tenant_ids(user_id).await? {
        tenants.set_selected_agent(tenant_id, user_id, None).await?;
    }
    Ok(())
}

/// Make the lead the onboarding proposal named the athlete's selected agent.
///
/// Both Start and Skip on the team proposal send the lead's id with the step
/// write: Skip opens no topic, and a phone sends the step before its topic
/// opens, so the step write is the one place every surface passes through.
/// The selection is what the Home thread, a thread created without an agent
/// and the messaging DM answer with, so the athlete's pick replaces the
/// starter signup chose. It sets the selection only: the team the step names
/// — the lead and every ticked member — joined just before, through
/// [`validate_onboarding_team`] and [`join_onboarding_team`] (carnet#1095).
///
/// The athlete's personal thread follows when it still runs on the agent the
/// selection named before (or on none), so the thread the athlete lands on
/// answers with the lead; a thread they had already pointed at another agent
/// keeps it. Any other step, status or a missing lead is a no-op, and so is a
/// coach who does not train: their own thread resolves the roster agent from
/// that answer ([`release_coach_only_agent`]).
///
/// # Errors
///
/// Returns not found for an agent the athlete cannot read, invalid input for
/// a coach-facing agent offered to an athlete (as `/agent add` refuses it),
/// and the repository error when a read or a write fails.
pub async fn select_onboarding_lead(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: TenantId,
    step_id: &str,
    status: &str,
    lead: Option<&str>,
) -> AppResult<()> {
    let Some(lead) = lead.filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    if step_id != STEP_COACH_PROPOSAL || !(status == STATUS_COMPLETE || status == STATUS_SKIPPED) {
        return Ok(());
    }
    let user_key = user_id.to_string();
    let steps = repos
        .user_onboarding
        .get_onboarding_steps(&user_key)
        .await?;
    if athlete_steps_waived(&steps) {
        return Ok(());
    }
    require_bindable_agent(
        repos.agents.as_ref(),
        repos.users.as_ref(),
        lead,
        user_id,
        tenant_id,
    )
    .await?;
    let previous = repos.tenants.get_selected_agent(tenant_id, user_id).await?;
    repos
        .tenants
        .set_selected_agent(tenant_id, user_id, Some(lead))
        .await?;
    if let Some(thread) = find_personal_thread(repos, &user_key, tenant_id).await? {
        let bound = thread.agent_id.as_deref();
        if bound != Some(lead) && (bound.is_none() || bound == previous.as_deref()) {
            repos
                .chat
                .set_conversation_agent_id(&thread.id, Some(lead), tenant_id)
                .await?;
        }
    }
    Ok(())
}

/// Most agents one team-step write may name besides its lead: the proposal
/// offers a handful, and Discover adds a few more by hand.
pub const MAX_ONBOARDING_TEAM: usize = 12;

/// The agents the onboarding team step puts on the athlete's team, each one
/// checked before any of them joins.
///
/// The lead comes first, then every ticked member, duplicates dropped — Skip
/// sends the lead alone, so the team is never empty. Every agent must be one
/// the athlete may be given ([`require_bindable_agent`]: not found when they
/// cannot read it, invalid input for a coach-facing one) and one they can
/// join ([`require_joinable`]: held already, or published in the Store). The
/// first refusal fails the request, before anything is written.
///
/// Empty — nothing to join — under the same conditions
/// [`select_onboarding_lead`] stands aside on: another step or status, and a
/// coach who does not train.
///
/// # Errors
///
/// Returns invalid input for a list over [`MAX_ONBOARDING_TEAM`], the refusal
/// of the first agent that cannot join, or the repository error when a read
/// fails.
pub async fn validate_onboarding_team(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: TenantId,
    step_id: &str,
    status: &str,
    lead: Option<&str>,
    members: &[String],
) -> AppResult<Vec<String>> {
    if members.len() > MAX_ONBOARDING_TEAM {
        return Err(AppError::invalid_input(format!(
            "team_agent_ids names more than {MAX_ONBOARDING_TEAM} agents"
        )));
    }
    if step_id != STEP_COACH_PROPOSAL || !(status == STATUS_COMPLETE || status == STATUS_SKIPPED) {
        return Ok(Vec::new());
    }
    let mut team: Vec<String> = Vec::with_capacity(members.len() + 1);
    for id in lead.into_iter().chain(members.iter().map(String::as_str)) {
        if !id.is_empty() && !team.iter().any(|held| held == id) {
            team.push(id.to_owned());
        }
    }
    if team.is_empty() {
        return Ok(team);
    }
    let steps = repos
        .user_onboarding
        .get_onboarding_steps(&user_id.to_string())
        .await?;
    if athlete_steps_waived(&steps) {
        return Ok(Vec::new());
    }
    let agent_repos = AgentRepos::from_registry(repos);
    for id in &team {
        require_bindable_agent(
            repos.agents.as_ref(),
            repos.users.as_ref(),
            id,
            user_id,
            tenant_id,
        )
        .await?;
        require_joinable(&agent_repos, id, user_id, tenant_id).await?;
    }
    Ok(team)
}

/// Put every agent [`validate_onboarding_team`] returned on the athlete's
/// team, through the one Store install path ([`join_team`]).
///
/// Idempotent: an agent already on the team is left as it is, so a retried
/// Start converges and the install count grows once per agent.
///
/// # Errors
///
/// Returns the first install's error. Agents joined before it stay joined; a
/// retry joins the rest.
pub async fn join_onboarding_team(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    tenant_id: TenantId,
    team: &[String],
) -> AppResult<()> {
    if team.is_empty() {
        return Ok(());
    }
    let agent_repos = AgentRepos::from_registry(repos);
    let coach_tools = coach_tools_for(repos.users.as_ref(), user_id).await;
    for id in team {
        join_team(&agent_repos, id, user_id, tenant_id, coach_tools).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::slice;

    use super::*;

    fn step(step_id: &str, status: &str) -> OnboardingStepRecord {
        OnboardingStepRecord {
            step_id: step_id.to_owned(),
            status: status.to_owned(),
            chosen_channel: None,
            updated_at: None,
        }
    }

    #[test]
    fn a_check_in_answer_is_its_number_or_its_one_word_name() {
        assert_eq!(parse_check_in("1"), Some(CheckInCadence::Daily));
        assert_eq!(parse_check_in(" 2 "), Some(CheckInCadence::ThreePerWeek));
        assert_eq!(parse_check_in("3."), Some(CheckInCadence::Weekly));
        assert_eq!(parse_check_in("4"), Some(CheckInCadence::Off));
        assert_eq!(parse_check_in("Täglich"), Some(CheckInCadence::Daily));
        assert_eq!(parse_check_in("hebdomadaire"), Some(CheckInCadence::Weekly));
        assert_eq!(parse_check_in("Jamais!"), Some(CheckInCadence::Off));
    }

    /// A phone keyboard can send an accent as its own combining mark, and a
    /// thumb can double a space: neither changes the answer.
    #[test]
    fn an_answer_typed_with_a_combining_accent_or_a_doubled_space_still_parses() {
        assert_eq!(
            parse_yes_no("s\u{69}\u{301}"),
            Some(true),
            "bug: a decomposed `sí` is still `si`"
        );
        assert_eq!(
            parse_yes_no("na\u{303}o"),
            Some(false),
            "bug: a decomposed `não` is still `nao`"
        );
        assert_eq!(
            parse_persona("les  deux"),
            Some(PersonaAnswer::CoachAndAthlete),
            "bug: a doubled space keeps `les deux` apart from its token"
        );
        assert_eq!(
            parse_check_in("Ta\u{308}glich"),
            Some(CheckInCadence::Daily),
            "bug: a decomposed `Täglich` is still `taglich`"
        );
    }

    #[test]
    fn anything_but_a_check_in_answer_is_left_to_the_coach() {
        for text in ["5", "0", "every day please", "3 or 4", "", "yes"] {
            assert_eq!(parse_check_in(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_check_in_question_is_asked_last_and_screens_nothing() {
        assert_eq!(INTAKE_TOPICS.last(), Some(&IntakeTopic::CheckIn));
        assert_eq!(IntakeTopic::CheckIn.parq_id(), None);
        assert_eq!(IntakeTopic::CheckIn.slug().as_str(), "intake:check_in");
        let probed: Vec<TopicSlug> = INTAKE_TOPICS[..8].iter().map(|t| t.slug()).collect();
        assert_eq!(IntakeTopic::next(&probed), Some(IntakeTopic::CheckIn));
    }

    #[test]
    fn both_coach_answers_record_the_role_and_the_athlete_answer_clears_it() {
        assert!(!coaches_others_for(PersonaAnswer::Athlete));
        assert!(coaches_others_for(PersonaAnswer::Coach));
        assert!(coaches_others_for(PersonaAnswer::CoachAndAthlete));
    }

    #[test]
    fn only_a_coach_who_does_not_train_is_spared_the_athlete_steps() {
        assert!(PersonaAnswer::Athlete.trains());
        assert!(PersonaAnswer::CoachAndAthlete.trains());
        assert!(!PersonaAnswer::Coach.trains());
    }

    #[test]
    fn either_athlete_step_marked_not_applicable_waives_them() {
        assert!(athlete_steps_waived(&[step(
            STEP_PARQ,
            STATUS_NOT_APPLICABLE
        )]));
        assert!(athlete_steps_waived(&[step(
            STEP_ABOUT_YOU,
            STATUS_NOT_APPLICABLE
        )]));
    }

    #[test]
    fn only_a_not_applicable_athlete_step_is_the_coach_only_answer() {
        assert!(waives_athlete_steps(STEP_PARQ, STATUS_NOT_APPLICABLE));
        assert!(waives_athlete_steps(STEP_ABOUT_YOU, STATUS_NOT_APPLICABLE));
        assert!(!waives_athlete_steps(STEP_PARQ, STATUS_COMPLETE));
        assert!(!waives_athlete_steps(STEP_PARQ, STATUS_SKIPPED));
        assert!(!waives_athlete_steps(
            STEP_PROFILE_TYPE,
            STATUS_NOT_APPLICABLE
        ));
    }

    #[test]
    fn a_coach_who_does_not_train_reads_false_whatever_else_is_recorded() {
        assert_eq!(
            trains(&[
                step(STEP_PROFILE_TYPE, STATUS_COMPLETE),
                step(STEP_ABOUT_YOU, STATUS_NOT_APPLICABLE),
                step(STEP_PARQ, STATUS_NOT_APPLICABLE),
            ]),
            Some(false),
            "bug: an answered role hid the coach-only answer beside it"
        );
        // The chat intake marks the PAR-Q alone.
        assert_eq!(
            trains(&[step(STEP_PARQ, STATUS_NOT_APPLICABLE)]),
            Some(false),
            "bug: the chat intake's coach-only answer is not read"
        );
    }

    #[test]
    fn an_answered_role_with_the_athlete_steps_kept_reads_true() {
        assert_eq!(
            trains(&[step(STEP_PROFILE_TYPE, STATUS_COMPLETE)]),
            Some(true),
            "bug: an answered role with no step waived is not read as training"
        );
        assert_eq!(
            trains(&[
                step(STEP_PROFILE_TYPE, STATUS_COMPLETE),
                step(STEP_PARQ, STATUS_SKIPPED),
            ]),
            Some(true),
            "bug: a PAR-Q put off is read as a coach who does not train"
        );
    }

    #[test]
    fn an_unanswered_role_reads_unknown_never_a_guess() {
        assert_eq!(trains(&[]), None, "bug: no step row is read as an answer");
        assert_eq!(
            trains(&[step(STEP_PROFILE_TYPE, STATUS_SKIPPED)]),
            None,
            "bug: a role question put off is read as an answer"
        );
        assert_eq!(
            trains(&[step(STEP_PARQ, STATUS_COMPLETE)]),
            None,
            "bug: an answered PAR-Q is read as the role answer"
        );
    }

    /// Which rows leave the PAR-Q to be asked: no row at all, never a skip,
    /// and never beside the coach-only answer.
    #[test]
    fn a_coach_who_trains_owes_the_screen_until_they_answer_it() {
        let role = step(STEP_PROFILE_TYPE, STATUS_COMPLETE);
        assert!(
            is_outstanding(slice::from_ref(&role)),
            "bug: with no PAR-Q row the chat intake asks nothing"
        );
        assert!(
            !is_outstanding(&[role.clone(), step(STEP_PARQ, STATUS_SKIPPED)]),
            "bug: a screen recorded as skipped is asked again in chat"
        );
        assert!(
            !is_outstanding(&[role.clone(), step(STEP_PARQ, STATUS_COMPLETE)]),
            "bug: an answered screen is asked again"
        );
        assert!(
            !is_outstanding(&[role, step(STEP_OWN_TRAINING, STATUS_NOT_APPLICABLE)]),
            "bug: a coach who turned their training off is asked the PAR-Q in chat"
        );
    }

    /// An answered role opens the intake on the PAR-Q+, and the walk goes on
    /// from there without coming back to the role question.
    #[test]
    fn an_answered_role_opens_on_the_health_screen_and_never_asks_it_again() {
        assert_eq!(
            IntakeTopic::first(&[]),
            IntakeTopic::Persona,
            "bug: an intake with no role on record skips the role question"
        );
        assert_eq!(
            IntakeTopic::first(&[step(STEP_PROFILE_TYPE, STATUS_SKIPPED)]),
            IntakeTopic::Persona,
            "bug: a role put off reads as answered"
        );
        assert_eq!(
            IntakeTopic::first(&[step(STEP_PROFILE_TYPE, STATUS_COMPLETE)]),
            IntakeTopic::HeartCondition,
            "bug: an answered role is asked again"
        );
        let opened_on_the_screen = [IntakeTopic::HeartCondition.slug()];
        assert_eq!(
            IntakeTopic::next(&opened_on_the_screen),
            Some(IntakeTopic::ChestPain),
            "bug: the walk went back to the role question it skipped"
        );
        let asked_twice = [IntakeTopic::Persona.slug(), IntakeTopic::Persona.slug()];
        assert_eq!(
            IntakeTopic::next(&asked_twice),
            Some(IntakeTopic::HeartCondition),
            "bug: a role question asked again is not followed by the screen"
        );
    }

    /// The setting's own row is the whole coach-only answer, and only as
    /// not applicable.
    #[test]
    fn the_settings_own_row_reads_as_a_coach_who_does_not_train() {
        let role = step(STEP_PROFILE_TYPE, STATUS_COMPLETE);
        let about_you = step(STEP_ABOUT_YOU, STATUS_COMPLETE);
        let parq = step(STEP_PARQ, STATUS_COMPLETE);
        assert_eq!(
            trains(&[
                role.clone(),
                about_you,
                parq,
                step(STEP_OWN_TRAINING, STATUS_NOT_APPLICABLE),
            ]),
            Some(false),
            "bug: answered athlete steps hide the setting's coach-only answer"
        );
        assert_eq!(
            trains(&[role, step(STEP_OWN_TRAINING, STATUS_COMPLETE)]),
            Some(true),
            "bug: the setting's row read as the coach-only answer in another status"
        );
    }

    #[test]
    fn a_skipped_screen_or_another_step_does_not_waive_them() {
        assert!(!athlete_steps_waived(&[step(STEP_PARQ, STATUS_SKIPPED)]));
        assert!(!athlete_steps_waived(&[step(
            STEP_PROFILE_TYPE,
            STATUS_NOT_APPLICABLE
        )]));
        assert!(!athlete_steps_waived(&[]));
    }
}
