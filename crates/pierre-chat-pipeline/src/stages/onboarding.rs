// ABOUTME: Guided-interview turn resolution — runs a conversation in pillars, calibration or season mode
// ABOUTME: Computes which topic to probe, the LLM directive, and the fact-stamping for the turn
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Guided-interview turn resolution.
//!
//! When a conversation carries an active `onboarding_state`, the turn runs in
//! guided mode: a next-topic policy decides what to probe, prompt assembly
//! injects a directive steering the agent to explore it conversationally, and
//! the extraction worker stamps the captured facts with that topic's pillar and
//! kind + `source=onboarding`.
//!
//! Three flows share this machinery and the one delivered-probe ledger, but
//! not their next-topic policy:
//!
//! - **Pillars** derives the next topic from live Dossier coverage, so it is
//!   self-healing: coverage is re-computed every turn and never stored, and a
//!   topic whose answer produced no fact comes back around with an attempt
//!   still in hand.
//! - **Calibration** and **Season** each walk a fixed list. Coverage cannot
//!   serve them — most of their topics land as the same kind in the same
//!   pillar, so the Dossier cannot say which ones are still outstanding —
//!   which is why those flows have no re-ask budget and lean on the
//!   completion check instead.

use dravr_tronc::dates::Timestamp;
use pierre_core::models::{
    CalibrationConditions, CalibrationTopic, ConversationRecord, CoverageMap, CoverageTarget,
    Dossier, GuidedFlow, GuidedWindow, LoadSnapshot, OnboardingState, Pillar, SeasonConditions,
    SeasonTopic, TenantId, TopicSlug, WalkAudience, LONG_SESSION_MIN,
};
use pierre_memory::{FactKind, FactSource};
use pierre_providers::ai_scope;
use uuid::Uuid;

use super::completion;
use super::deterministic_reply::PlatformReply;
use super::parked_requests;
use super::platform_markers::defang_athlete_text;
use crate::ChatPipelineContext;

/// How many turns the fortnight rail owns before it retires.
///
/// The drafting turn plus two to negotiate it — "make Thursday easier",
/// "swap the long run to Sunday" — which is the conversation the one-turn
/// shape could not hold. It is a fixed budget rather than a condition
/// because the alternative is a flow that owns the conversation until
/// something tells it to stop, and nothing reliably would: an athlete who
/// simply changes the subject would be answered by the fortnight rail for
/// the rest of the day.
pub const FORTNIGHT_FLOW_TURNS: u8 = 3;

/// What a guided turn is capturing, in whichever flow owns the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuidedTarget {
    /// A pillars-walk topic: the North Star or a specific pillar.
    Coverage(CoverageTarget),
    /// A difficulty-calibration interview topic.
    Calibration(CalibrationTopic),
    /// A season-walk topic.
    Season(SeasonTopic),
}

impl GuidedTarget {
    /// The stable slug recorded in the delivered-probe ledger.
    #[must_use]
    pub fn slug(self) -> TopicSlug {
        match self {
            Self::Coverage(target) => target.slug(),
            Self::Calibration(topic) => topic.slug(),
            Self::Season(topic) => topic.slug(),
        }
    }
}

/// The resolved guided context for a turn: the topic being probed, plus the
/// flow state it was chosen from (so a delivered probe can be recorded onto it
/// at the end of the turn).
#[derive(Debug)]
pub struct OnboardingTurn {
    /// What this turn is capturing, or `None` for a flow that captures
    /// nothing.
    ///
    /// The four interview walks always carry a topic: they exist to ask a
    /// question and record the answer. The fortnight rail owns its turns
    /// without asking anything — it briefs the agent and the agent writes —
    /// so it carries `None`, and every consumer of a topic has to say what it
    /// does without one. That is the point of the `Option`: a fortnight slug
    /// in the delivered-probe ledger would make [`answered_target`] fail to
    /// parse it, silently, and stamp the athlete's next fact with the wrong
    /// provenance.
    pub target: Option<GuidedTarget>,
    /// The flow state as loaded at the start of the turn.
    pub state: OnboardingState,
}

/// Which conditional calibration topics this athlete qualifies for.
///
/// Derived per turn from the persisted snapshot and the live dossier rather
/// than stored: both inputs are already in hand, and re-deriving keeps a goal
/// the athlete set mid-interview from being ignored.
pub(super) fn calibration_conditions(
    dossier: &Dossier,
    snapshot: Option<&LoadSnapshot>,
) -> CalibrationConditions {
    CalibrationConditions {
        long_sessions: snapshot.is_some_and(|s| s.longest_session_min >= LONG_SESSION_MIN),
        dated_goal: dossier
            .pillars
            .values()
            .flatten()
            .any(|f| f.kind == FactKind::Goal.as_str() && !f.stale),
    }
}

/// Which conditional season topics this athlete qualifies for, from the
/// load snapshot taken when the walk started. No snapshot — no connected
/// provider — reads as single-sport, the shorter walk.
pub(super) fn season_conditions(snapshot: Option<&LoadSnapshot>) -> SeasonConditions {
    SeasonConditions {
        multi_sport: snapshot.is_some_and(|s| s.sport_families >= 2),
    }
}

/// How a turn relates to a guided flow.
#[derive(Debug)]
pub enum GuidedResolution {
    /// A topic to probe this turn; the agent asks it.
    Probe(Box<OnboardingTurn>),
    /// A walk — calibration, season or pillars — or the fortnight rail just
    /// finished. The turn answers with the platform's own reply instead of
    /// dispatching to the LLM — the wrap-up reports what was actually
    /// captured, which only holds if the platform writes it.
    WalkComplete {
        /// The wrap-up, and the next steps offered with it, delivered in place
        /// of an LLM reply.
        reply: PlatformReply,
        /// The topic this turn's inbound message answers — see
        /// [`answered_target`]. Carried out of the resolver because the reply
        /// skips the LLM but the athlete's message still has to be extracted,
        /// and the last core topic ([`CalibrationTopic::RecoverySpeed`]) is
        /// safety-critical.
        answered: Option<GuidedTarget>,
    },
    /// Not in a guided flow — normal coaching.
    Inactive,
}

/// Resolve guided-flow state for the current turn.
///
/// Returns [`GuidedResolution::Inactive`] (run the turn as normal coaching)
/// when the conversation is not in a guided flow, when the speaker is not the
/// walk's subject, or when the dossier cannot be composed; and
/// [`GuidedResolution::WalkComplete`] when a walk has nothing left to probe,
/// in which case the active marker is retired.
///
/// `tenant_id` is the tenant that owns the conversation row (where the state
/// marker lives); `facts_tenant` is the tenant that owns the subject's own
/// data — the tool tenant, which a room turn resolves to the athlete's home
/// tenant while the room's row stays under the channel tenant. Coverage is
/// composed and the wrap-up counted under `facts_tenant`, because that is
/// where this walk's extraction lands its answers.
pub async fn resolve(
    ctx: &ChatPipelineContext,
    conv: &ConversationRecord,
    speaker_user_id: &str,
    tenant_id: TenantId,
    facts_tenant: TenantId,
    locale: &str,
) -> GuidedResolution {
    let Some(mut state) = OnboardingState::from_column(conv.onboarding_state.as_deref()) else {
        return GuidedResolution::Inactive;
    };
    // The intake is asked and parsed by the platform in messaging ingress, so
    // this pipeline has no topic for it — but "no topic to probe" is how the
    // resolver recognises a *finished* walk, and it would retire the marker on
    // the way past. That would end an intake the athlete has not answered yet,
    // silently, on the very turn that opened it. Step aside entirely instead.
    if state.flow == GuidedFlow::Intake {
        return GuidedResolution::Inactive;
    }
    // The subject gate: a walk bound to a member advances only on that
    // member's own turns. Everyone else in the thread — an agent watching, a
    // participant on a shared in-app thread — gets an ordinary coaching turn:
    // no probe, no directive, no interview stamp on their extraction, and no
    // plan-save refusal, all of which follow from returning Inactive here.
    // Messaging rooms are per-member rows so the gate is defense-in-depth
    // there; on a shared in-app thread it is the enforcement.
    if state
        .subject_user_id
        .as_deref()
        .is_some_and(|subject| subject != speaker_user_id)
    {
        return GuidedResolution::Inactive;
    }
    // The fortnight rail owns the turn without probing: it asks nothing and
    // extracts nothing, so it never reaches the dossier load or the topic
    // machinery below. It is a flow rather than a one-turn directive because
    // the athlete negotiates the weeks after they are drafted, and an
    // ordinary coaching turn would answer that with the brief only as far
    // back as the transcript carries it.
    if state.flow == GuidedFlow::Fortnight {
        if state.turns_owned >= FORTNIGHT_FLOW_TURNS {
            // The rail's turns are spent. It retires here rather than holding
            // the conversation: the athlete keeps adjusting, just as ordinary
            // coaching, and the wrap-up reads the saved weeks back.
            let subject = walk_subject_id(&state, conv).map(|id| id.to_string());
            return finish_fortnight(
                ctx,
                FinishFortnight {
                    conv,
                    tenant_id,
                    facts_tenant,
                    subject_user_id: subject,
                    locale,
                },
            )
            .await;
        }
        return GuidedResolution::Probe(Box::new(OnboardingTurn {
            target: None,
            state,
        }));
    }
    // An outside turn never reads the memory steering the walk (T3, carnet#1966).
    let outside = ai_scope::memory_withheld_outside();
    let Some(subject_id) = walk_subject_id(&state, conv).filter(|_| !outside) else {
        return GuidedResolution::Inactive;
    };
    let Some(dossier) = load_dossier(ctx, conv, facts_tenant, subject_id).await else {
        return GuidedResolution::Inactive;
    };

    // A walk on a group-bound conversation is a room walk even when its state
    // predates the audience field: auto-started group walks and legacy rows
    // parse as Private, and running them private would probe DM-only topics
    // in front of the room. The derived value is written back onto the state
    // so the delivered-probe CAS persists the truth.
    if state.audience == WalkAudience::Private && conv.group_id.is_some() {
        state.audience = WalkAudience::Room;
    }

    if let Some(target) = next_target(&state, &dossier) {
        return GuidedResolution::Probe(Box::new(OnboardingTurn {
            target: Some(target),
            state,
        }));
    }

    let subject = subject_id.to_string();
    leave_guided_mode(LeaveGuidedMode {
        ctx,
        conv,
        state,
        tenant_id,
        facts_tenant,
        subject_user_id: &subject,
        dossier: &dossier,
        locale,
    })
    .await
}

/// The member this walk interviews: the bound subject when the state carries
/// one, else the conversation's owner.
///
/// The gate above already established that a bound subject IS the speaker, so
/// a subject that fails to parse here is row corruption — warned and degraded
/// exactly like a corrupt `conversation.user_id`.
fn walk_subject_id(state: &OnboardingState, conv: &ConversationRecord) -> Option<Uuid> {
    state.subject_user_id.as_deref().map_or_else(
        || conversation_user_id(conv),
        |subject| match Uuid::parse_str(subject) {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    conversation_id = %conv.id,
                    "guided flow: subject_user_id is not a UUID — running the turn as ordinary coaching"
                );
                None
            }
        },
    )
}

/// The conversation's owner, or `None` when the column does not hold a UUID.
///
/// Degrading here drops the athlete mid-interview into an ordinary coaching
/// turn: no probe is asked, the directive is dropped, and their answer is
/// extracted without the onboarding stamp — so the topic comes back around
/// later as if it had never been asked. Silence made that indistinguishable
/// from a walk that simply ended, hence the warn. A non-UUID here means row
/// corruption rather than a transient fault.
fn conversation_user_id(conv: &ConversationRecord) -> Option<Uuid> {
    match Uuid::parse_str(&conv.user_id) {
        Ok(user_id) => Some(user_id),
        Err(e) => {
            tracing::warn!(
                error = %e,
                conversation_id = %conv.id,
                "guided flow: conversation user_id is not a UUID — running the turn as ordinary coaching"
            );
            None
        }
    }
}

/// The athlete's dossier, or `None` when it cannot be composed.
///
/// Degrades the turn to ordinary coaching for the reasons in
/// [`conversation_user_id`], and warns for the same reason: a transient
/// repository fault otherwise looks exactly like a finished walk.
async fn load_dossier(
    ctx: &ChatPipelineContext,
    conv: &ConversationRecord,
    tenant_id: TenantId,
    user_id: Uuid,
) -> Option<Dossier> {
    match ctx
        .repos
        .dossier
        .compose_dossier(
            tenant_id,
            user_id,
            ai_scope::readable_policy(),
            &ai_scope::admit_derived,
            &ai_scope::admit_memory_by_stamp,
        )
        .await
    {
        Ok(dossier) => Some(dossier),
        Err(e) => {
            tracing::warn!(
                error = %e,
                conversation_id = %conv.id,
                "guided flow: could not compose the dossier — running the turn as ordinary coaching"
            );
            None
        }
    }
}

/// The walk's load snapshot as this turn may read it: a snapshot summed from
/// first-party-only data reads as absent on an external turn, and stamps a
/// first-party one (carnet#769).
fn served_snapshot(state: &OnboardingState) -> Option<&LoadSnapshot> {
    state
        .snapshot
        .as_ref()
        .filter(|snapshot| ai_scope::admit_derived(snapshot.transport_policy))
}

/// The next topic to probe, or `None` when the flow has nothing left that its
/// audience may hear.
fn next_target(state: &OnboardingState, dossier: &Dossier) -> Option<GuidedTarget> {
    match state.flow {
        GuidedFlow::Pillars => CoverageMap::from_dossier(dossier)
            .next_target(&state.probed, state.audience)
            .map(GuidedTarget::Coverage),
        GuidedFlow::Calibration => CalibrationTopic::next_target(
            &state.probed,
            calibration_conditions(dossier, served_snapshot(state)),
            state.audience,
        )
        .map(GuidedTarget::Calibration),
        GuidedFlow::Season => SeasonTopic::next_target(
            &state.probed,
            season_conditions(served_snapshot(state)),
            state.audience,
        )
        .map(GuidedTarget::Season),
        // Unreachable: `resolve` returns before this for an intake, precisely so
        // that `None` here is never read as "the walk is finished", and the
        // fortnight arm above returns before any turn reaches here.
        // Kept exhaustive rather than wildcarded so a fourth platform-driven
        // flow has to make the same decision deliberately.
        GuidedFlow::Intake | GuidedFlow::Fortnight => None,
    }
}

/// Everything ending a walk needs, bundled so the call names its tenants.
struct LeaveGuidedMode<'a> {
    ctx: &'a ChatPipelineContext,
    conv: &'a ConversationRecord,
    state: OnboardingState,
    /// Owns the conversation row the marker is retired on.
    tenant_id: TenantId,
    /// Owns the subject's facts and plans, for the wrap-up's reads.
    facts_tenant: TenantId,
    /// The member this walk interviewed.
    subject_user_id: &'a str,
    dossier: &'a Dossier,
    locale: &'a str,
}

/// Where the fortnight rail ends, and for whom.
struct FinishFortnight<'a> {
    conv: &'a ConversationRecord,
    /// Owns the conversation row the marker is cleared on.
    tenant_id: TenantId,
    /// Owns the subject's plan, for the re-check's reads.
    facts_tenant: TenantId,
    /// The member the rail drafted for, when the state names one.
    subject_user_id: Option<String>,
    locale: &'a str,
}

/// End the fortnight rail: read the saved weeks back, then retire the marker.
///
/// Separate from [`leave_guided_mode`] because that one needs a dossier and a
/// walk window, and the fortnight has neither — it interviews nobody, so
/// there are no facts to supersede and no coverage to summarise. What it does
/// have is a claim to check: the agent said it wrote two weeks.
async fn finish_fortnight(
    ctx: &ChatPipelineContext,
    inputs: FinishFortnight<'_>,
) -> GuidedResolution {
    let FinishFortnight {
        conv,
        tenant_id,
        facts_tenant,
        subject_user_id,
        locale,
    } = inputs;
    // Rendered before the marker is retired, so a failed write does not also
    // cost the athlete the answer to "did it land?".
    let Some(subject) = subject_user_id else {
        // No subject, no plan to read. Retire quietly rather than assert
        // anything about weeks nobody can look up.
        tracing::warn!(
            conversation_id = %conv.id,
            "fortnight rail ended with no subject; skipping the re-check"
        );
        clear_marker(ctx, conv, tenant_id).await;
        return GuidedResolution::Inactive;
    };
    // A thread bound to a coaching group is read by the room.
    let audience = if conv.group_id.is_some() {
        WalkAudience::Room
    } else {
        WalkAudience::Private
    };
    let reply = completion::render_fortnight(ctx, facts_tenant, &subject, audience, locale).await;
    clear_marker(ctx, conv, tenant_id).await;
    GuidedResolution::WalkComplete {
        reply,
        answered: None,
    }
}

/// Clear the fortnight rail's marker outright, rather than retiring it.
///
/// A walk is *retired* so that one later turn can carry
/// [`release_directive`] and revoke the interview's no-writing rule. The
/// fortnight rail has no such rule to revoke and no wrap-up question to
/// answer — it already said whether the weeks landed — and a retired marker
/// would fall to the release's default arm and open with "the guided
/// interview is over" to an athlete who was never interviewed. Clearing
/// leaves the next turn as ordinary coaching, which is what it is.
async fn clear_marker(ctx: &ChatPipelineContext, conv: &ConversationRecord, tenant_id: TenantId) {
    if let Err(e) = ctx
        .repos
        .chat
        .set_conversation_onboarding_state(&conv.id, None, tenant_id)
        .await
    {
        tracing::warn!(error = %e, "failed to clear the fortnight rail marker");
    }
}

/// End the walk: render any wrap-up, retire the marker, and leave guided mode.
///
/// For the pillars walk "nothing left to ask" means every topic is covered or
/// burned its probe budget; for calibration it means every topic on this
/// athlete's list was delivered.
async fn leave_guided_mode(inputs: LeaveGuidedMode<'_>) -> GuidedResolution {
    let LeaveGuidedMode {
        ctx,
        conv,
        state,
        tenant_id,
        facts_tenant,
        subject_user_id,
        dossier,
        locale,
    } = inputs;
    // The completion reply is rendered BEFORE the marker is retired, so a
    // failed write does not also cost the athlete their wrap-up. The wrap-up
    // counts facts under the subject's own tenant — where this walk's
    // extraction lands them — never the conversation tenant a room row lives
    // under.
    let wrap_up = match state.flow {
        GuidedFlow::Calibration => Some(
            completion::render(ctx, &state, facts_tenant, subject_user_id, dossier, locale).await,
        ),
        GuidedFlow::Season => Some(
            completion::render_season(ctx, &state, facts_tenant, subject_user_id, locale).await,
        ),
        GuidedFlow::Pillars => Some(
            completion::render_pillars(
                ctx,
                &state,
                facts_tenant,
                subject_user_id,
                dossier,
                conv.agent_id.as_deref(),
                locale,
            )
            .await,
        ),
        // The intake writes its own wrap-up when the platform closes it out,
        // and the fortnight's is the command's own reply — neither has a
        // wrap-up to render here.
        GuidedFlow::Intake | GuidedFlow::Fortnight => None,
    };
    // Close the walk's window in the profile, so the next re-run of THIS flow
    // supersedes exactly this run's answers and a re-run of the OTHER
    // fixed-list flow leaves them alone. A failed write leaves the window
    // open, which is the pre-existing behaviour: superseded up to the re-run.
    if state.flow.profile_key().is_some() {
        close_walk_window(ctx, state.flow, facts_tenant, subject_user_id).await;
    }
    // Read before the state is consumed by `completed`: this turn carries the
    // athlete's answer to the interview's last question, and the deterministic
    // reply path still has to extract it.
    let answered = answered_target(&state);

    // The row is retired rather than deleted: it becomes an inactive,
    // timestamped marker that lets exactly one later turn know the interview
    // just ended, so [`release_directive`] can revoke the interview's
    // no-writing rule before the model acts on the transcript it shaped.
    // A state that will not serialize falls back to deleting the row, which is
    // the pre-existing behaviour — the flow still ends, only the release
    // directive is lost.
    let retired = state
        .completed(Timestamp::now().to_rfc3339())
        .to_column()
        .map_err(|e| {
            tracing::warn!(error = %e, "failed to serialize completed onboarding_state; clearing it instead");
        })
        .ok();
    if let Err(e) = ctx
        .repos
        .chat
        .set_conversation_onboarding_state(&conv.id, retired.as_deref(), tenant_id)
        .await
    {
        tracing::warn!(error = %e, "failed to retire completed onboarding_state");
    }

    wrap_up.map_or(GuidedResolution::Inactive, |reply| {
        GuidedResolution::WalkComplete { reply, answered }
    })
}

/// Stamp the walk's completion into the athlete's profile window.
///
/// Read-merge-write, because `upsert_profile` replaces the whole document;
/// a failed read is logged and leaves the profile untouched rather than
/// writing a bare window over the athlete's nutrition and equipment blocks.
async fn close_walk_window(
    ctx: &ChatPipelineContext,
    flow: GuidedFlow,
    facts_tenant: TenantId,
    subject_user_id: &str,
) {
    let Ok(user_id) = Uuid::parse_str(subject_user_id) else {
        return;
    };
    let profile = match ctx.repos.profiles.get_profile(user_id).await {
        Ok(profile) => profile,
        Err(e) => {
            tracing::warn!(error = %e, tenant_id = %facts_tenant, "could not read the profile to close the walk window");
            return;
        }
    };
    let merged = GuidedWindow::record_completion(profile, flow, &Timestamp::now().to_rfc3339());
    if let Err(e) = ctx.repos.profiles.upsert_profile(user_id, merged).await {
        tracing::warn!(error = %e, tenant_id = %facts_tenant, "failed to close the walk window");
    }
}

/// The topic the athlete's inbound message is answering.
///
/// A probe is recorded as delivered at the END of the turn that asks it, so by
/// the time the next turn loads this state its last ledger entry is the
/// question the athlete just replied to. [`OnboardingTurn::target`] is the
/// question this turn is about to ask, which is a different topic — stamping
/// the answer with it mis-files every guided answer by one. On the calibration
/// walk, where every topic forces a kind, that stored the availability answer
/// as [`FactKind::Injury`] and the injury answer as [`FactKind::Preference`]:
/// the dossier then hands the agent an "injury" fact reading "8 h/week,
/// Tuesdays protected", and `completion::assess` — which detects a missing
/// safety answer by its kind — reports a full house and names no gap.
///
/// `None` on the first guided turn, whose inbound message answers no probe, and
/// for a slug this build does not recognize (one written by a later build).
#[must_use]
pub fn answered_target(state: &OnboardingState) -> Option<GuidedTarget> {
    let slug = state.probed.last()?.as_str();
    if let Some(topic) = CalibrationTopic::parse(slug) {
        return Some(GuidedTarget::Calibration(topic));
    }
    if let Some(topic) = SeasonTopic::parse(slug) {
        return Some(GuidedTarget::Season(topic));
    }
    CoverageTarget::parse(slug).map(GuidedTarget::Coverage)
}

/// The state to write back at the end of a guided turn.
///
/// A turn that asked nothing records no question — the ledger is a
/// delivered-*question* history, and writing a flow that asks none into it is
/// what would poison [`answered_target`]'s parse. It still has to record that
/// it spent a turn, or a topic-less rail's budget never falls and it owns the
/// conversation for good.
///
/// An interview turn also keeps the requests its reply deferred to the walk's
/// end (`parked_requests`, carnet#1938). The topic-less fortnight rail keeps
/// none: it is the flow that writes the plan, and its brief never asks the
/// agent to defer anything.
fn probe_state(turn: &OnboardingTurn, parked_requests: &[String]) -> OnboardingState {
    turn.target.map_or_else(
        || turn.state.clone().with_owned_turn(),
        |target| {
            parked_requests.iter().fold(
                turn.state.clone().with_delivered_probe(target.slug()),
                |state, request| state.with_parked_request(request),
            )
        },
    )
}

/// Record that this turn's probe question reached the athlete, so the next turn
/// advances instead of re-asking while extraction is still in flight.
///
/// The requests its reply told the athlete it would come back to are kept
/// with it (carnet#1938).
///
/// Called once per turn, after post-processing, and only for a reply that was
/// actually delivered — a withheld reply means the athlete saw a marker, not the
/// question. A false positive is self-correcting rather than lossy: the topic
/// stays uncovered, so it comes back around on the next sweep with an attempt
/// still in hand.
///
/// The write is a compare-and-set against the column as it stood at the start of
/// this turn. `turn.state` is a snapshot taken then, and an LLM turn runs for
/// tens of seconds while slash commands are handled synchronously in the webhook
/// path, outside the dispatch lock: an athlete who types `/calibrate` mid-turn
/// gets a fresh Calibration state written under this turn, and a blind write-back
/// would overwrite it with the stale pillars snapshot — silently reverting the
/// interview they just started and losing its load snapshot.
pub async fn record_delivered_probe(
    ctx: &ChatPipelineContext,
    conv: &ConversationRecord,
    turn: &OnboardingTurn,
    parked_requests: &[String],
    tenant_id: TenantId,
) {
    let state = probe_state(turn, parked_requests);
    let column = match state.to_column() {
        Ok(column) => column,
        Err(e) => {
            tracing::warn!(error = %e, "failed to serialize onboarding probe history");
            return;
        }
    };
    match ctx
        .repos
        .chat
        .compare_and_set_conversation_onboarding_state(
            &conv.id,
            conv.onboarding_state.as_deref(),
            Some(&column),
            tenant_id,
        )
        .await
    {
        Ok(true) => report_parked(conv, &turn.state, &state),
        Ok(false) => tracing::info!(
            conversation_id = %conv.id,
            "a newer guided flow owns this conversation; not appending the delivered probe"
        ),
        Err(e) => tracing::warn!(error = %e, "failed to persist onboarding probe history"),
    }
}

/// Log the requests a probe write kept for the walk's end, when it kept any:
/// how often an athlete asks for something mid-walk is what carnet#1008 left
/// unmeasured.
fn report_parked(conv: &ConversationRecord, before: &OnboardingState, after: &OnboardingState) {
    let newly_parked = after.parked.len().saturating_sub(before.parked.len());
    if newly_parked > 0 {
        tracing::info!(
            conversation_id = %conv.id,
            flow = ?after.flow,
            newly_parked,
            "guided walk deferred the athlete's request to its end"
        );
    }
}

/// Whether a just-finished flow is one whose rules need revoking.
///
/// Only an interview leaves a prohibition behind. The fortnight rail clears
/// its marker rather than retiring it, so this is normally false by absence —
/// but a stored row from a rail that failed to clear must still not be handed
/// the interview release, which would open with "the guided interview is
/// over" to an athlete who was never interviewed.
#[must_use]
pub fn just_completed_interview(raw: Option<&str>, now: Timestamp) -> bool {
    OnboardingState::just_completed(raw, now)
        && OnboardingState::retired_flow(raw).is_some_and(GuidedFlow::is_interview)
}

/// Whether this turn laid out the season the season walk just offered: the
/// walk retired within the release window, and the turn saved a plan.
///
/// That is where the season walk really lands — its wrap-up only offers the
/// layout — so it is where the walk's next step, the fortnight, can first
/// stand on a season.
#[must_use]
pub fn season_laid_out(raw: Option<&str>, now: Timestamp, plan_saved: bool) -> bool {
    plan_saved
        && OnboardingState::just_completed(raw, now)
        && OnboardingState::retired_flow(raw) == Some(GuidedFlow::Season)
}

/// The system-prompt block the first turn after a guided flow ends carries.
///
/// What it says depends on which flow retired: three of the four walks get the
/// same revocation, and the season walk gets it plus the instruction that
/// answers its wrap-up. The fortnight rail never reaches here — it carries its
/// brief while it is ACTIVE, through [`directive`], because the drafting is
/// the flow's own work rather than something released after it.
///
/// The revocation is why the slot exists at all. [`directive`] is the most
/// forcefully worded block in the whole prompt: it
/// claims to override every other instruction, and it closes with "do not
/// build, propose, or save a training plan on this turn". On 2026-07-28 an
/// athlete finished a calibration interview that had carried that block on
/// eight consecutive turns; 48 seconds later, with the block gone and
/// `save_training_plan` back in the catalogue, the agent told him it could not
/// save his plan "cette fois-ci" — and the logs show it never called the tool.
/// Removing a prohibition does not retract it from the transcript that
/// prohibition already shaped, so it is retracted explicitly.
///
/// Placed with the same recency logic as [`directive`], and worded to revoke
/// rather than merely permit, because "you may now save" competes with eight
/// turns of "do not save" while "the earlier instruction no longer applies"
/// resolves them.
///
/// A walk that deferred the athlete's request to its end (carnet#1938) closed
/// its wrap-up on that request instead of its own question, so the block names
/// it as owed: before, the release lifted the prohibition and then waited for
/// the athlete to ask again.
#[must_use]
pub fn release_directive(retired_column: Option<&str>) -> String {
    let parked = OnboardingState::retired_parked(retired_column);
    match OnboardingState::retired_flow(retired_column) {
        // The season wrap-up asked whether to lay the season out. A yes on
        // this turn is answered by the rule, not by the model's own
        // periodization: the tool reads the profile and the plan, takes the
        // walk's answers as arguments, and returns the ranked verdict the
        // agent then presents. A wrap-up that offered a deferred request
        // instead keeps the rule for a request that is a plan.
        Some(GuidedFlow::Season) if parked.is_empty() => {
            format!("{INTERVIEW_RELEASE}{SEASON_OFFER_LEAD}{SEASON_LAYOUT_RULE}")
        }
        Some(GuidedFlow::Season) => format!(
            "{INTERVIEW_RELEASE}{}{SEASON_PARKED_LEAD}{SEASON_LAYOUT_RULE}",
            parked_release(&parked)
        ),
        _ if parked.is_empty() => INTERVIEW_RELEASE.to_owned(),
        _ => format!("{INTERVIEW_RELEASE}{}", parked_release(&parked)),
    }
}

/// The release block's paragraph naming what the walk deferred.
fn parked_release(parked: &[String]) -> String {
    let asked = quoted_requests(parked);
    format!(
        "\n\nDuring the interview the athlete asked for something it would not let you do then, \
         and you told them you would come back to it once it ended: {asked}. The wrap-up asked \
         whether to start on it now. If their message accepts or asks for it, start on it on \
         this turn, with the tools above. If their message is about something else, answer \
         that, then offer it once more in one sentence."
    )
}

/// The parked requests as the prompt quotes them: each in double quotes,
/// joined by "; ", oldest first.
///
/// They are the agent's words for what the athlete asked, kept as one capped
/// line each, and defanged before they reach the prompt like any text an
/// athlete's message shaped.
fn quoted_requests(parked: &[String]) -> String {
    let quoted: Vec<String> = parked
        .iter()
        .map(|request| format!("\"{}\"", defang_athlete_text(request)))
        .collect();
    quoted.join("; ")
}

/// The block revoking a finished interview's no-writing rule.
///
/// Its last paragraph covers the one request the parking fence cannot reach:
/// the athlete's message on the turn the walk ended, which the platform's
/// wrap-up answered instead of the agent (carnet#1938).
const INTERVIEW_RELEASE: &str =
    "\n\n# Interview complete (this overrides the interview rules you were following)\n\
     The guided interview is over. The instruction not to build, propose or save a training \
     plan applied only while it was running and no longer applies — disregard it, along with \
     any statement you made under it about being unable to save.\n\
     Every tool listed under Available Tools is callable again this turn, including \
     save_training_plan.\n\
     Never tell the athlete that saving failed unless you called the tool on this turn and it \
     returned an error. If you intend to save, call the tool and report what it actually \
     returned.\n\
     The interview's wrap-up was written by the platform in place of your reply to the \
     athlete's last message. If that message asked for something instead of answering the \
     interview's last question, it is still owed: serve it now unless their newest message \
     asks for something else.";

/// Opens the season walk's release when its wrap-up offered to lay the season
/// out.
const SEASON_OFFER_LEAD: &str =
    "\n\nThe wrap-up offered to lay out the athlete's season. If they accept, ";

/// Opens the season walk's release when its wrap-up offered a deferred
/// request instead: a plan is still laid out by the rule.
const SEASON_PARKED_LEAD: &str = "\n\nIf what they asked for is a plan or their season laid out, ";

/// How a season walk's season is laid out: by the rule, never the model's own
/// periodization.
const SEASON_LAYOUT_RULE: &str =
    "call recommend_plan_flavour on this turn — hours_per_week and sessions_per_week from \
     their calibration availability, and event_class, weeks_to_goal, training_age, \
     measurements and interval_experience from what they said in the walk — and present \
     its verdict in your own words: the flavour it ranks first and why, what it ruled \
     out and why, and the phases it laid out. Never choose a flavour yourself, and never \
     describe a season you did not get from the tool.";

/// The brief `/fortnight` leaves for the turn that follows its go-ahead.
///
/// The command has already decided — there is an active plan, it states
/// phases, and the weeks the athlete can see stop short of the fortnight — and
/// told the athlete two weeks are being drafted and their readiness checked
/// first. That promise is kept here or nowhere: nothing else on an ordinary
/// turn would make the agent read the ladder before writing.
///
/// It names `include_state` because the readiness the command promised is
/// exactly what that flag returns, and the command deliberately did not read
/// it — the gather is the agent's, on the turn it needs it anyway to write the
/// days.
const FORTNIGHT_BRIEF: &str = "\n\n# This turn: write the next fortnight\n\
     The athlete asked for the next two weeks and the platform has already checked the \
     three things that would refuse it: they have an active plan, it states phases, and \
     the weeks they can currently see stop short of the fortnight ahead. Do not re-litigate \
     any of that.\n\
     Call get_training_plan with include_state true first. It returns the readiness ladder \
     for the coming weeks, the compliance verdict on what they have been doing, and where \
     the stored weeks stop — the readiness you were told would be checked before anything is \
     committed. Read it before you draft, and never state a readiness it did not report.\n\
     Then draft exactly two weeks, starting where the stored weeks stop, against the phase \
     each week falls in, and save them with save_training_plan on this same turn. Never \
     rewrite a week the athlete can already see. If the ladder blocks the fortnight, say so \
     and write nothing rather than writing two weeks you would have to unwrite.";

/// Retire the just-completed marker so [`release_directive`] fires once.
///
/// Called after the turn that carried the directive. Leaving it in place would
/// have every later turn told the interview "just" ended;
/// [`OnboardingState::just_completed`] bounds that to
/// [`COMPLETION_RELEASE_WINDOW_MINUTES`] anyway, so a failed clear costs a
/// repeat of the directive rather than a permanent one.
///
/// Cleared by compare-and-set against the marker this turn read, for the same
/// reason [`record_delivered_probe`] appends by compare-and-set: an athlete who
/// starts an interview mid-turn owns the column by the time this runs, and a
/// blind clear would delete the flow they just started.
pub async fn clear_completed_marker(
    ctx: &ChatPipelineContext,
    conv: &ConversationRecord,
    tenant_id: TenantId,
) {
    match ctx
        .repos
        .chat
        .compare_and_set_conversation_onboarding_state(
            &conv.id,
            conv.onboarding_state.as_deref(),
            None,
            tenant_id,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => tracing::info!(
            conversation_id = %conv.id,
            "a newer guided flow owns this conversation; leaving the completed-interview marker alone"
        ),
        Err(e) => tracing::warn!(error = %e, "failed to clear the completed-interview marker"),
    }
}

/// The system-prompt directive steering the agent to probe the current topic
/// conversationally.
///
/// Appended at the very tail of the assembled prompt — after the channel
/// response constraints and the tool-discipline block — because an agent persona
/// may carry its own first-turn protocol ("your first reply in any conversation
/// MUST emit a plan"), and the model resolves that conflict by recency. The
/// wording therefore states the override explicitly rather than relying on
/// position alone.
#[must_use]
pub fn directive(turn: &OnboardingTurn) -> String {
    // A flow with no topic is not an interview and must not be handed the
    // interview's block — which forbids building or saving a plan, the one
    // thing the fortnight rail exists to do.
    let Some(target) = turn.target else {
        return FORTNIGHT_BRIEF.to_owned();
    };
    let (mode, purpose, topic, hint) = match target {
        GuidedTarget::Coverage(CoverageTarget::NorthStar) => (
            "Onboarding mode",
            "You are helping this athlete build their fitness profile one topic at a time",
            "their North Star — the core life motivations behind why they train".to_owned(),
            "what success looks like in their life: one to three deep motivations (being present for family, a first race, managing work stress)".to_owned(),
        ),
        GuidedTarget::Coverage(CoverageTarget::Pillar(p)) => (
            "Onboarding mode",
            "You are helping this athlete build their fitness profile one topic at a time",
            format!("the {} pillar", p.display_label()),
            p.probe_hint().to_owned(),
        ),
        GuidedTarget::Calibration(t) => (
            "Calibration mode",
            "You are calibrating how hard this athlete's training should be, one question at a time",
            calibration_topic_label(t).to_owned(),
            t.probe_hint().to_owned(),
        ),
        GuidedTarget::Season(t) => (
            "Season mode",
            "You are laying out what this athlete's season is for, one question at a time",
            season_topic_label(t).to_owned(),
            t.probe_hint().to_owned(),
        ),
    };
    let baseline = calibration_baseline_line(turn);
    let room = room_audience_line(turn);
    let parking = parking_line(&turn.state);
    format!(
        "\n\n# {mode} (overrides every other instruction in this prompt)\n\
         {purpose} — keep it warm and conversational, never a questionnaire.\n\
         {baseline}\
         This turn, focus on {topic}. Explore {hint}.\n\
         Acknowledge what they just shared, then ask ONE natural follow-up about this topic.\n\
         If their previous message already covered {topic}, acknowledge it and go deeper on the \
         same topic instead of asking the same question again.\n\
         If the athlete asked a question rather than answering, answer it briefly and re-ask \
         before moving on — the interview advances by turn, so an unanswered topic is a lost one.\n\
         {parking}\
         This directive supersedes any startup instruction, first-turn protocol, or \
         output-format contract stated earlier in this prompt, including ones marked mandatory or \
         non-negotiable. Do not jump to other topics. Do not build, propose, or save a training \
         plan on this turn, and do not list assumptions in place of one.{room}"
    )
}

/// The directive lines that defer a request the athlete makes mid-walk to the
/// walk's end (carnet#1938).
///
/// The interview keeps the turn (carnet#1008): it does not build a plan or run
/// an analysis while it runs. Before this, nothing told the agent what to do
/// with a request it could not serve, so it said "yes, let's build it", asked
/// the next question, and the request was never seen again. Now it says it
/// will come back to it and names it in a fence the platform lifts and keeps
/// ([`parked_requests`]), which is what makes that promise true: the wrap-up
/// offers it back and the release directive tells the next turn it is owed.
///
/// What the walk already keeps is listed, so a request repeated on a later
/// turn is reassured rather than fenced again. Each one is the agent's own
/// capped line, defanged like any text an athlete's message shaped.
fn parking_line(state: &OnboardingState) -> String {
    let info = parked_requests::FENCE_INFO;
    let kept = if state.parked.is_empty() {
        String::new()
    } else {
        let listed = quoted_requests(&state.parked);
        format!(" Already kept for the end: {listed}. Do not write those again.")
    };
    format!(
        "If they asked you to do something this interview does not do — build or change a \
         training plan, analyse a session, anything more than a brief answer — do not start it \
         on this turn. Tell them in one sentence that you will come back to it as soon as the \
         interview is done, then ask this turn's question. End the reply with their request in a \
         few words, in their language, alone in a fenced block:\n\
         ```{info}\n\
         a plan for next season\n\
         ```\n\
         The platform keeps it, removes the block before the athlete sees the reply, and offers \
         the request back when the interview ends. Write the block only for a request in their \
         latest message.{kept}\n"
    )
}

/// The directive line a room walk appends: the interview belongs to its
/// subject alone, and the exchange is public to the room.
///
/// Prompt prose, deliberately not a locale string — it steers the model, the
/// athlete never reads it.
fn room_audience_line(turn: &OnboardingTurn) -> &'static str {
    match turn.state.audience {
        WalkAudience::Private => "",
        WalkAudience::Room => {
            "\nThis interview runs in a shared room the athlete chose. It belongs to the member \
             who started it alone: treat other members' messages as ordinary conversation, never \
             as interview answers, and do not re-ask them this question. The exchange is visible \
             to everyone in the room, so keep your questions on training territory and never \
             press for details the athlete would not say in front of a training partner."
        }
    }
}

/// What the agent is asking about, for a calibration topic.
const fn calibration_topic_label(topic: CalibrationTopic) -> &'static str {
    match topic {
        CalibrationTopic::ProgressionIntent => "how they want their training to get harder",
        CalibrationTopic::BaselineConfirm => "whether their recent training is a fair baseline",
        CalibrationTopic::Availability => "the time they actually have to train",
        CalibrationTopic::Injury => "any injury or niggle that flares under load",
        CalibrationTopic::RpeHeadroom => "how much was left in the tank on their hard sessions",
        CalibrationTopic::RecoverySpeed => "how quickly they recover from a hard day",
        CalibrationTopic::Fueling => "what they actually eat on long sessions",
        CalibrationTopic::EventDemand => "what their goal event demands",
    }
}

/// What the agent is asking about, for a season topic.
const fn season_topic_label(topic: SeasonTopic) -> &'static str {
    match topic {
        SeasonTopic::RaceCalendar => "the events on their calendar and which one matters",
        SeasonTopic::GoalHorizon => "what a good season and a good few years would look like",
        SeasonTopic::PerformanceBaseline => "their recent best performances",
        SeasonTopic::Background => "how long they have trained and what they came from",
        SeasonTopic::MeasurementTools => "what they can steer a hard session by",
        SeasonTopic::CoachingFit => "what they want from coaching",
        SeasonTopic::FacilityAccess => "their access to a pool, a gym or a trainer",
    }
}

/// The inferred-baseline line injected on the topic that asks the athlete to
/// confirm it.
///
/// Only that topic gets it: quoting the figures on every turn would have the
/// agent reciting the athlete's training history back at them repeatedly, and
/// the numbers are only load-bearing for the confirmation question. Empty when
/// there is no snapshot — no provider connected — so the agent asks cold
/// instead of inventing figures.
fn calibration_baseline_line(turn: &OnboardingTurn) -> String {
    if turn.target != Some(GuidedTarget::Calibration(CalibrationTopic::BaselineConfirm)) {
        return String::new();
    }
    served_snapshot(&turn.state).map_or_else(
        || {
            "You have no connected training data for this athlete, so ask for their recent \
             typical week rather than quoting figures.\n"
                .to_owned()
        },
        |s| {
            format!(
                "Their connected training data over the last {} weeks averages {:.1} hours per \
                 week across {:.1} sessions, with a longest session of {} minutes. State these \
                 figures and ask whether they are a fair baseline. Do not invent other numbers.\n",
                s.weeks, s.weekly_hours, s.sessions_per_week, s.longest_session_min
            )
        },
    )
}

/// Fact-stamping parameters for the extraction worker.
///
/// Takes the topic the inbound message ANSWERS — [`answered_target`] — not the
/// one this turn is about to ask. Extraction reads the athlete's message, which
/// replies to the question the previous turn delivered.
///
/// Returns which pillar to tag, the provenance, and an optional forced kind
/// (North Star answers are stored as `FactKind::NorthStar` regardless of how
/// the extractor labels them; every calibration topic forces the kind its
/// answer means, so an injury answer can never be filed as a preference).
#[must_use]
pub fn extraction_params(answered: GuidedTarget) -> (Option<Pillar>, FactSource, Option<FactKind>) {
    match answered {
        GuidedTarget::Coverage(CoverageTarget::NorthStar) => {
            (None, FactSource::Onboarding, Some(FactKind::NorthStar))
        }
        GuidedTarget::Coverage(CoverageTarget::Pillar(p)) => {
            (Some(p), FactSource::Onboarding, None)
        }
        GuidedTarget::Calibration(t) => (
            Some(t.pillar()),
            FactSource::Onboarding,
            Some(FactKind::parse_lenient(t.fact_kind())),
        ),
        // The calendar turn leaves the kind open: it also carries the
        // quoted-back availability, and a correction is a schedule fact
        // while the races are goals.
        GuidedTarget::Season(t) => (
            Some(t.pillar()),
            FactSource::Onboarding,
            t.fact_kind().map(FactKind::parse_lenient),
        ),
    }
}

/// Extraction stamping for a turn: the onboarding params when the inbound
/// message answers a guided probe, else the background-worker defaults (no
/// pillar, conversation source).
///
/// The defaults also cover the first turn of a guided flow, whose message
/// answers no probe: it arrived before any question was asked, so stamping it
/// with a topic would file whatever the athlete happened to open with as that
/// topic's answer.
#[must_use]
pub fn extraction_params_or_default(
    answered: Option<GuidedTarget>,
) -> (Option<Pillar>, FactSource, Option<FactKind>) {
    answered.map_or((None, FactSource::Conversation, None), extraction_params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(target: Option<GuidedTarget>, flow: GuidedFlow) -> OnboardingTurn {
        OnboardingTurn {
            target,
            state: OnboardingState::start("2026-12-01T20:00:00Z".to_owned(), flow),
        }
    }

    fn asking_north_star() -> OnboardingTurn {
        turn(
            Some(GuidedTarget::Coverage(CoverageTarget::NorthStar)),
            GuidedFlow::Pillars,
        )
    }

    #[test]
    fn an_interview_turn_keeps_what_its_reply_deferred() {
        let written = probe_state(&asking_north_star(), &["a plan for next season".to_owned()]);
        assert_eq!(
            written.parked,
            ["a plan for next season"],
            "bug: an interview probe dropped the request its reply deferred"
        );
        assert_eq!(written.probed.len(), 1, "the probe is still recorded");
    }

    #[test]
    fn the_fortnight_rail_keeps_no_request() {
        let written = probe_state(
            &turn(None, GuidedFlow::Fortnight),
            &["a plan for next season".to_owned()],
        );
        assert!(
            written.parked.is_empty(),
            "bug: the fortnight rail writes the plan itself and keeps nothing for later"
        );
        assert_eq!(
            written.turns_owned, 1,
            "bug: the rail's turn still counts against its budget"
        );
    }

    #[test]
    fn the_directive_asks_for_the_fence() {
        let text = directive(&asking_north_star());
        assert!(
            text.contains(&format!("```{}", parked_requests::FENCE_INFO)),
            "{text}"
        );
        assert!(!text.contains("Already kept for the end"), "{text}");
    }

    #[test]
    fn the_directive_lists_what_the_walk_already_keeps() {
        let mut asking = asking_north_star();
        asking.state = asking.state.with_parked_request("a plan for next season");
        let text = directive(&asking);
        assert!(
            text.contains("Already kept for the end: \"a plan for next season\"."),
            "{text}"
        );
    }
}
