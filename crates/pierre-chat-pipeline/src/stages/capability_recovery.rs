// ABOUTME: Capability-failure recovery — catches a reply claiming broken data access, verifies, re-asks
// ABOUTME: A verified fetch disproves the claim with real data; an auth-shaped failure routes to the reconnect link
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Capability-failure recovery for the chat pipeline.
//!
//! Live incidents 2026-07-24 and 2026-08-11 (Telegram): the agent answered
//! «Je ne suis pas capable de récupérer tes activités … (problème de
//! connexion de mon côté)» on turns where **no tool was ever invoked** and
//! every session read in the surrounding weeks had succeeded. The claim was
//! fabricated, then persisted, then replayed — teaching the model the access
//! was broken (the learned-helplessness loop the replay scrub exists to
//! break, defeated there by a phrasing mutation).
//!
//! The replay scrub can only stop *yesterday's* claim from poisoning
//! *tomorrow*. This stage handles *today's* claim while the turn is still
//! open:
//!
//! 1. Detect an outbound reply carrying capability-failure vocabulary
//!    ([`narration::contains_capability_failure`]).
//! 2. Run one platform-side `get_activities` fetch — read-only, so unlike
//!    re-entering dispatch it cannot double any side-effecting tool call.
//! 3. On success, the claim is disproven: re-ask the model once with the
//!    fetched data attached (same wire shape as an in-loop tool result) and
//!    deliver the corrected reply if it comes back clean.
//! 4. On an auth-shaped failure the claim was *right*: raise
//!    `pending_provider_auth_required` so [`super::auth_recovery`] replaces
//!    the apology with a localized reconnect link — the athlete gets a
//!    re-challenge they can act on instead of a dead end.
//! 5. On any other failure (backpressure, service fault) the reply stands —
//!    an honest "can't fetch right now" during a real outage must reach the
//!    athlete.
//!
//! One trigger does re-enter the tool loop: a "no tool" answer given before
//! the agent saw its whole tool list is asked again once, every tool loaded,
//! writes allowed (`capability_retry`). It cannot double a side
//! effect: it runs only on a turn whose first pass made no write.

use std::fmt;
use std::sync::Arc;

use dravr_colleur::verify_peer_claims;
use serde_json::json;
use tracing::{info, warn};

use super::capability_reask::{
    reask_over_partial_window, reask_while_unavailable, reask_with_verified_data,
    reask_without_data,
};
use super::capability_retry::{reask_with_every_tool, refused_unseen_tool, DispatchedSurface};
use super::capability_subject::{
    apply_subject_recovery, conversation_group_id, resolve_ask_subject, AskSubject,
};
use super::disputed_claims::{
    previous_reply_asserted_athlete_facts, previous_reply_asserted_unsupplied_facts,
};
use super::peer_grounding::{
    fetch_peer_activities_outcome, mentioned_peers, PeerGroundingBlock, PeerMention,
    PEER_FETCH_TOOL,
};
use super::prefetch::{REFRESH_GROUNDING_LEAD, STARTUP_GROUNDING_LEAD};
use super::tool_dispatch::turn_executor;
use super::turn_evidence::collect_turn_evidence;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;
use pierre_contremaitre::messaging_strings::KEY_TURN_LANGUAGE;
use pierre_core::models::{MemberFitnessSnapshot, OnboardingState};
use pierre_core::narration;
use pierre_core::uuid_utils::parse_uuid;
use pierre_llm::call_record::{complete_recorded, LlmCallRecorder};
use pierre_llm::claim_judge::RecordedJudge;
use pierre_llm::{ChatMessage, ChatRequest};
use pierre_services::chat_provider_factory::chat_provider_from_resources_arc;
use pierre_tool_runtime::coach_seat::TurnSeat;
use pierre_tool_runtime::consent_offers::consent_offers_in_payload;
use pierre_tool_runtime::protocol::{
    auth_required_provider, is_no_provider_refusal, UniversalRequest, UniversalResponse,
};
use pierre_tool_runtime::tool_loop_io::ToolLoopResult;

/// The read-only verification tool for the REQUESTER's own data. Every
/// connected provider serves it, so one fetch adjudicates the claim regardless
/// of which backend the athlete uses.
///
/// It answers only an ask about the requester. An ask that names a group
/// peer is routed by [`super::capability_subject`] to the consent-gated peer
/// tool instead — a question about somebody else cannot be adjudicated with
/// the asker's own activities (live 2026-08-30: doing so manufactured a
/// confident denial of peer access that three earlier turns had exercised).
pub(super) const VERIFICATION_TOOL: &str = "get_activities";

/// How many activities the verification fetch asks for.
///
/// Was 5, which could not answer the questions this pass actually gets. Live
/// 2026-09-02: seven recovery fetches, every one `requested_limit: 5`, against
/// an athlete asking about a six-activity week — so the repair pass re-grounded
/// the model on a window too small to contain the answer, and on the no-agent
/// path it was the only fetch of the whole conversation (registre#201).
///
/// Twenty covers a month of training for a typical athlete: enough for "how was
/// my week", "which ride was longest", and "propose a session from my recent
/// training", while staying well inside the re-ask prompt budget.
const VERIFICATION_LIMIT: u32 = 20;

/// Appended after the fetched data on the re-ask. English on purpose: the
/// platform's system corpus is English.
///
/// It names the draft as the thing being replaced and the athlete's last
/// message as the thing being answered, and says outright that the athlete
/// has answered. Read without that, a data dump after the agent's question is
/// an athlete who never replied — live 2026-09-30 on a `/season` walk the
/// agent opened «Je n'ai pas reçu ta réponse» and asked again (registre#678).
///
/// It does not ask for the reply "in their language". A re-ask is the last
/// message in the request, which is the strongest position in the prompt, and
/// asking the model to infer the language there is what it does worst — see
/// Stage 7g.3b in [`super::prompt_assembly`] for the live case. The turn's
/// resolved locale directive is appended after this instead, naming the
/// language outright.
///
/// Authored here rather than in the prompt catalogue because it is a statement
/// of fact about this code path: "the activities above were just fetched
/// successfully" is true only on the re-ask this stage builds, right after its
/// own verification fetch succeeded. Text that hot-reloads independently of
/// that fetch could assert a success the code did not have.
pub(super) const REASK_INSTRUCTION: &str =
    "Your data tools are connected and working — the activities \
     above were just fetched successfully on your behalf. Your draft reply above was written \
     without them: replace it with your reply to the athlete's last message, using this data. \
     Do not claim any connection or data-access problem, and do not say the athlete has not \
     answered.";

/// Heads every repair turn this stage and [`super::capability_subject`] write.
///
/// A repair turn is platform-written tool output riding in a `user` message —
/// the same carrier the tool loop uses for its results, because several
/// runners drop a mid-list `system` message and a `tool` message needs a
/// matching tool call the draft never made. The carrier is the athlete's, so
/// the turn says outright that the athlete did not write it: read as the
/// athlete speaking, a data dump after the agent's question is an athlete who
/// never answered (registre#678). The draft it replaces is withdrawn, streamed
/// or not, so the frame also keeps the replacement from referring to it
/// (carnet#1481).
pub const REPAIR_EVIDENCE_FRAME: &str = "[Platform verification — tool output fetched by the \
     platform on your behalf, not a message from the athlete. The athlete has not written \
     again: their last message is still the one you are answering. Any draft of yours above \
     is withdrawn: the athlete receives only the reply you write now, so write it as your \
     first answer and never refer to a previous one.]";

/// Bundled borrows for [`apply_capability_recovery`], mirroring
/// [`super::auth_recovery::AuthRecoveryDeps`].
#[derive(Clone, Copy)]
pub struct CapabilityRecoveryDeps<'a> {
    /// Pipeline context: the tool runtime for the verification executor and
    /// the provider handles for the single re-ask completion.
    pub ctx: &'a ChatPipelineContext,
    /// The turn's assembled messages, extended (not mutated) by the re-ask.
    pub llm_messages: &'a [ChatMessage],
    /// Model the turn ran on, so the re-ask does not drift to another one.
    pub active_model: &'a str,
    /// Group roster snapshots (empty outside a group conversation), matched
    /// against the reply to catch unverified claims about a named peer.
    pub peer_roster: &'a [MemberFitnessSnapshot],
    /// The peer blocks the grounding stage injected this turn — the
    /// platform's own record, never a match on the messages' text.
    pub peer_blocks: &'a [PeerGroundingBlock],
    /// The turn's resolved locale, so a repair completion is told which
    /// language to write in rather than left to infer it from a request whose
    /// last message this stage wrote in English.
    pub locale: &'a str,
    /// The guided flow that owns this turn, as loaded at its start, when one
    /// does. An interview turn runs without the activity prefetch on purpose
    /// and its reply is the next question, so it is never "ungrounded" — see
    /// [`recovery_trigger`].
    pub guided_walk: Option<&'a OnboardingState>,
    /// Whose data the turn's tools ran against. The verification fetch reads
    /// the sender's own activities, which off the subject's seat — a group's
    /// coach (carnet#1084), a coach in their athlete thread (carnet#1070) —
    /// are not what the turn is about: there it does not run, exactly as the
    /// activity prefetches do not.
    pub seat: TurnSeat,
    /// Records each re-ask completion, here and in [`super::capability_subject`].
    pub reask_recorder: &'a Arc<dyn LlmCallRecorder>,
    /// Receives every call to the peer-claim verifier.
    pub verifier_recorder: &'a Arc<dyn LlmCallRecorder>,
}

impl fmt::Debug for CapabilityRecoveryDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The transcript and the peers' data are athlete content: only their
        // sizes print.
        f.debug_struct("CapabilityRecoveryDeps")
            .field("ctx", &self.ctx)
            .field("llm_messages", &self.llm_messages.len())
            .field("active_model", &self.active_model)
            .field("peer_roster", &self.peer_roster.len())
            .field("peer_blocks", &self.peer_blocks.len())
            .field("locale", &self.locale)
            .field("guided_walk", &self.guided_walk)
            .field("seat", &self.seat)
            .finish_non_exhaustive()
    }
}

/// Apply capability-failure recovery in place.
///
/// Runs after the Guardian-denied short-circuit and before
/// [`super::auth_recovery::apply_auth_recovery`], so a verification fetch
/// that fails auth-shaped lands on the same reconnect path a failed in-loop
/// tool call does. Leaves `result` untouched unless the verification fetch
/// settled the claim one way or the other. `dispatched` is what the turn's
/// tool surface was built from, which a capability retry builds again.
pub(crate) async fn apply_capability_recovery(
    deps: CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    dispatched: &DispatchedSurface,
    result: &mut ToolLoopResult,
) {
    // A turn the tool loop already routed to auth recovery or the Guardian
    // is getting a deterministic replacement reply — nothing to verify.
    if result.pending_provider_auth_required.is_some() || result.guardian_denied.is_some() {
        return;
    }

    let Some(trigger) = recovery_trigger(&deps, input, result) else {
        return;
    };

    info!(
        trigger = trigger.as_str(),
        tool_calls = result.tool_calls_count,
        reply_len = result.content.len(),
        "capability_recovery_triggered: running a verification fetch"
    );

    // A peer claim is adjudicated against this turn's evidence by the claim
    // verifier, not by a self-fetch — the athlete's own activities say
    // nothing about what a PEER did.
    if matches!(trigger, RecoveryTrigger::UnverifiedPeerClaim) {
        apply_peer_claim_recovery(&deps, input, result, "").await;
        return;
    }

    if matches!(trigger, RecoveryTrigger::RefusedUnseenTool) {
        reask_with_every_tool(deps, input, dispatched, result).await;
        return;
    }

    // The window was read; what it lacks cannot be fetched in this turn. The
    // re-ask says what the covered dates support, and no more.
    if matches!(trigger, RecoveryTrigger::CountOverPartialWindow) {
        reask_over_partial_window(&deps, result).await;
        return;
    }

    // An ask about a roster peer is adjudicated with THAT peer's data. The
    // requester's own activities answer only an ask about the requester.
    let claimed_failure = matches!(trigger, RecoveryTrigger::ClaimedFailure);
    if route_to_subject(&deps, input, result, claimed_failure).await {
        return;
    }

    let outcome = run_verification_fetch(&deps, input).await;
    settle_requester(&deps, input, result, trigger, outcome).await;
}

/// Act on what the verification fetch of the requester's own activities
/// proved: hand a dead connection to the reconnect offer, re-ask a reply the
/// data contradicts or that came back empty, or let it stand.
async fn settle_requester(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &mut ToolLoopResult,
    trigger: RecoveryTrigger,
    outcome: VerificationOutcome,
) {
    let claimed_failure = matches!(trigger, RecoveryTrigger::ClaimedFailure);
    match outcome {
        VerificationOutcome::AuthRequired(provider_slug) => {
            info!(
                provider = %provider_slug,
                "capability_failure_confirmed: verification fetch needs re-auth; \
                 routing to the reconnect re-challenge"
            );
            result.pending_provider_auth_required = Some(provider_slug);
            // The athlete gets an actionable reconnect link, but it describes
            // this moment only — stamp it out of every later prompt.
            result.capability_claim_unverified = true;
        }
        // A turn that spent its tools and came back with nothing, whose data
        // source cannot be read either: delivered as is, the athlete gets an
        // empty reply. Re-ask for what can be said without the data.
        VerificationOutcome::Unverifiable
            if matches!(trigger, RecoveryTrigger::DegenerateReply) =>
        {
            reask_while_unavailable(deps, result).await;
        }
        // The claim may be an honest outage report, so it still reaches the
        // athlete — but the platform could not stand behind it, so it does not
        // get to teach the model anything on a later turn. A sender who is not
        // the turn's subject has nothing of theirs to check it against either.
        VerificationOutcome::Unverifiable | VerificationOutcome::NotTheSubject => {
            result.capability_claim_unverified = claimed_failure;
        }
        // Nothing is connected, so a claim of "no data" is true and needs no
        // stamping, and there is no link to offer: that reply stands. Any other
        // trigger means the draft answered a data question with no data behind
        // it, so whatever figures it holds were made up: re-ask without them.
        VerificationOutcome::NoDataSource => {
            if !claimed_failure {
                reask_without_data(deps, result).await;
            }
        }
        VerificationOutcome::Verified(payload) => {
            // A reply regrounded on this read carries the switches for what
            // it held back, as one the loop read does (carnet#1968).
            result.ai_consent.merge(consent_offers_in_payload(&payload));
            reground_requester(deps, input, result, payload, claimed_failure).await;
        }
    }
}

/// Hand the turn to the subject-routed arm when the ask names a roster
/// peer. `true` when it did — the requester-scoped fetch must not run then.
async fn route_to_subject(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &mut ToolLoopResult,
    claimed_failure: bool,
) -> bool {
    let requester = parse_uuid(&input.user_id).unwrap_or_default();
    let AskSubject::Peers(peers) = resolve_ask_subject(
        &input.content,
        &result.content,
        claimed_failure,
        deps.peer_roster,
        requester,
    ) else {
        return false;
    };
    info!(
        peers = ?peers.iter().map(|p| p.display_name.as_str()).collect::<Vec<_>>(),
        "capability_recovery_subject: the ask names a roster peer; routing the fetch to them"
    );
    apply_subject_recovery(deps, input, result, claimed_failure, peers).await;
    true
}

/// The requester's own fetch succeeded, so the claim is disproven: re-ask
/// with the data, and hold the replacement to the same standard as the reply
/// it replaced.
async fn reground_requester(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &mut ToolLoopResult,
    payload: serde_json::Value,
    claimed_failure: bool,
) {
    // Book the verification call like any other tool call this turn —
    // per-turn observability reads `tools_called` to answer "which tools
    // ran".
    result.tool_calls_count += 1;
    result.tools_called.push(VERIFICATION_TOOL.to_owned());
    let before = result.content.clone();
    let verified_text = reask_with_verified_data(deps, payload, result).await;
    // The re-ask replaces the reply on success. When it does not, the
    // original text survives — and if that text was a data-access claim, the
    // fetch just proved it false, so it must never replay.
    result.capability_claim_unverified = result.content == before && claimed_failure;
    // A replacement that names a roster peer with numbers gets the claim
    // verifier, with the verification payload as evidence.
    if result.content != before
        && matches!(
            recovery_trigger(deps, input, result),
            Some(RecoveryTrigger::UnverifiedPeerClaim)
        )
    {
        apply_peer_claim_recovery(deps, input, result, &verified_text).await;
    }
}

/// Why this turn is being verified.
#[derive(Clone, Copy)]
enum RecoveryTrigger {
    /// The reply carries capability-failure vocabulary. Lexical, so it only
    /// ever catches phrasings someone has already seen and catalogued — kept
    /// as the cheap fast path, never relied on alone.
    ClaimedFailure,
    /// The athlete asked a question that needs real activities, the turn made
    /// no tool call, and no activity block was injected for it. Structural:
    /// it holds for any phrasing in any language, including the mutations the
    /// vocabulary has always trailed (2026-07-24 → 08-11 → 08-11 14:15, three
    /// escapes in three weeks). An answer built with no data behind it is the
    /// failure, whatever words it wears.
    UngroundedDataAsk,
    /// Tools ran (or activity data was injected) and the reply is a dangling
    /// fragment — the exact complement of [`Self::UngroundedDataAsk`]: there
    /// the model had no data and answered anyway; here it had data and failed
    /// to answer at all. Live incident 2026-08-22 (Telegram group): the
    /// fallback provider dispatched four tool calls and delivered «by
    /// Dravr.» — nine characters of sign-off with the answer missing.
    DegenerateReply,
    /// The reply names a group roster member and carries numbers. Numeric
    /// claims about another person are the highest-stakes content an agent
    /// produces, and the 2026-08-22 challenge turn fabricated both a duration
    /// («4h30», real: 0h53) and a missing-distance detail against the peer's
    /// true record sitting in its own context — so every such reply is
    /// checked against this turn's evidence by the claim verifier.
    UnverifiedPeerClaim,
    /// The previous assistant turn asserted concrete facts about the athlete's
    /// own training, and this turn answered with no fetch behind it.
    ///
    /// Purely structural — it reads no vocabulary at all, which is the point.
    /// `DATA_ASK_TERMS` fired on 7 of 15 turns live on 2026-09-02 and on **none
    /// of the last five**, which were exactly the turns where the athlete was
    /// disputing facts about his own data:
    ///
    /// - *"300km de dimanche? Tu parles de quoi?"*
    /// - *"road 2 aus etait hier, mardi. T'es melé big"*
    /// - *"date ride etait lundi. Ca va pas les dates"*
    ///
    /// A correction is not phrased like a question, so it never looks like a
    /// data ask — yet it is the strongest available signal that the model's
    /// grounding is wrong and needs re-fetching (registre#202).
    DisputedClaims,
    /// A window this turn read was incomplete — a cached slice served while
    /// the live read ran on, or a read that stopped at its row cap — and the
    /// reply states figures. Structural, like the others: the replay of
    /// 2026-11-09 stated 43 trail runs since 2020 from a 151-row cached
    /// window, then 599 from the 2,000 rows the read stopped at, both as fact
    /// (carnet#1481). The re-ask keeps what the covered dates support and
    /// drops the counts and totals for the period asked.
    CountOverPartialWindow,
    /// The reply is the catalogued capability refusal, on a person's turn
    /// that wrote nothing, and the agent never saw its whole tool list
    /// ([`super::capability_retry`]). Checked first: no fetch answers it.
    RefusedUnseenTool,
}

impl RecoveryTrigger {
    /// Stable telemetry label.
    const fn as_str(self) -> &'static str {
        match self {
            Self::ClaimedFailure => "claimed_failure",
            Self::UngroundedDataAsk => "ungrounded_data_ask",
            Self::DegenerateReply => "degenerate_reply",
            Self::UnverifiedPeerClaim => "unverified_peer_claim",
            Self::DisputedClaims => "disputed_claims",
            Self::CountOverPartialWindow => "count_over_partial_window",
            Self::RefusedUnseenTool => "refused_unseen_tool",
        }
    }
}

/// Lowercase substrings that make a turn *look like* a data ask.
///
/// This list used to gate whether the athlete's activities were fetched at all,
/// and in that job it was actively harmful: "Montre-moi l'évolution de mon
/// volume hebdomadaire sur les 3 derniers mois" matches none of these terms, so
/// a real Telegram turn reached the model with no activity data and the agent
/// answered from memory (2026-08-21). Grounding no longer consults it — an agent
/// that declares an activity window now always gets one.
///
/// It survives here because the job is different. Missing a term no longer
/// starves the model; it only means this best-effort repair pass does not run
/// on a turn where it might have helped. A lossy trigger for an extra check is
/// tolerable in a way that a lossy gate on the athlete's own data never was.
///
/// No phrasing of a factual correction matches a term here, and none needs to:
/// a correction is caught by [`RecoveryTrigger::DisputedClaims`], which reads
/// no vocabulary. Nor is a coachless turn left to this list — it is grounded on
/// the default activity window before this pass runs (registre#201).
const DATA_ASK_TERMS: &[&str] = &[
    // Planning / prescription — needs the real training history to be specific.
    "plan",
    "programme",
    "program",
    "séance",
    "seance",
    "workout",
    "entraîne",
    "entraine",
    "semaine",
    "week",
    "taper",
    "périodis",
    "periodis",
    // Analysis / review / comparison — must cite real activities.
    "analys",
    "compare",
    "comparer",
    "comparaison",
    "progress",
    "progrès",
    "progres",
    "tendance",
    "trend",
    "charge",
    "training load",
    "forme",
    "performance",
    // Recommendation / guidance grounded in the athlete's data.
    "recommand",
    "recommend",
    "conseil",
    "suggèr",
    "sugger",
    "suggest",
    "que dois-je",
    "que faire",
    "what should i",
    "how am i",
    "comment je m",
    "dois-je",
    // Temporal + meal + outing words: a "qu'est-ce que je mange/fais
    // aujourd'hui" or "ma course de ce soir" question must ground in real
    // recent training (the agent's meal/session advice depends on today's
    // load). Their absence let the 2026-07-24 agent decline to fetch on a
    // recommendation turn. Errs toward a wasted fetch, per the contract above.
    "aujourd'hui",
    "aujourd hui",
    "today",
    "hier",
    "yesterday",
    "ce soir",
    "tonight",
    "demain",
    "tomorrow",
    "cette semaine",
    "dîner",
    "diner",
    "souper",
    "déjeuner",
    "dejeuner",
    "manger",
    "repas",
    "course",
    "sortie",
    "ravito",
    "ravitaillement",
];

/// Whether `message` reads as a request that ought to stand on real activities.
///
/// Deliberately a substring test and deliberately incomplete — see
/// [`DATA_ASK_TERMS`] for why that is acceptable at this call site and was not
/// at the one it came from.
fn looks_like_a_data_ask(message: &str) -> bool {
    let lower = message.to_lowercase();
    DATA_ASK_TERMS.iter().any(|&term| lower.contains(term))
}

/// Decide whether this turn needs verification, and say why.
///
/// The structural arm is the load-bearing one. The 2026-08-11 root-cause
/// review found the model answers data asks with no tool call and no injected
/// data, then rationalises the gap in whatever words it likes; the words are a
/// symptom the platform has chased three times. [`looks_like_a_data_ask`] is a
/// deliberately lossy read of the athlete's wording: a turn it flags that
/// produced neither a tool call nor an injected block is ungrounded by
/// construction. Turns it misses simply do not get this repair pass — which is
/// why the same predicate must never gate the fetch itself.
///
/// A turn an interview owns (`/season`, `/calibrate`, `/pillars`) runs
/// without the prefetch on purpose, and live 2026-09-30 both ungrounded arms
/// misfired on consecutive `/season` answers, replacing the agent's next
/// question (registre#678). Each arm is narrowed to its own misfire: the
/// athlete's answer — « des courses de trail (25-65 km) » matches "course" —
/// is never a data ask; and a question quoting the athlete's own dates and
/// distances back is not an assertion, though figures the athlete never gave
/// still are (see [`previous_reply_asserted_unsupplied_facts`]).
fn recovery_trigger(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &ToolLoopResult,
) -> Option<RecoveryTrigger> {
    if refused_unseen_tool(deps, input, result) {
        return Some(RecoveryTrigger::RefusedUnseenTool);
    }
    if narration::contains_capability_failure(&result.content)
        || reply_denies_a_named_peer(deps, input, result)
    {
        return Some(RecoveryTrigger::ClaimedFailure);
    }
    // Gated on tools-ran-or-data-injected so a short reply on a purely social
    // turn («Bravo !») never reaches the check — see `is_degenerate_reply`.
    if narration::is_degenerate_reply(&result.content)
        && (result.tool_calls_count > 0
            || turn_carries_activity_block(deps.llm_messages)
            || !deps.peer_blocks.is_empty())
    {
        return Some(RecoveryTrigger::DegenerateReply);
    }
    // Peer claims outrank the ungrounded check: a reply naming a roster
    // member with numbers gets the claim verifier, whatever else it is. The
    // digit gate keeps pure social peer talk ("bravo Phil!") out.
    if !deps.peer_roster.is_empty()
        && result.content.bytes().any(|b| b.is_ascii_digit())
        && !peers_named_in_reply(deps, input, result).is_empty()
    {
        return Some(RecoveryTrigger::UnverifiedPeerClaim);
    }
    // A partial window this turn read, and figures in the reply: whatever
    // they count, they count a slice, not the period asked.
    if result.window_incomplete && result.content.bytes().any(|b| b.is_ascii_digit()) {
        return Some(RecoveryTrigger::CountOverPartialWindow);
    }
    // Nothing was fetched and nothing was injected: whatever this reply says,
    // it stands on no evidence from this turn.
    let ungrounded_turn =
        result.tool_calls_count == 0 && !turn_carries_activity_block(deps.llm_messages);
    // An interview answer is not a data ask, whatever words it uses.
    let interview = deps.guided_walk.filter(|walk| walk.flow.is_interview());
    if ungrounded_turn && interview.is_none() && looks_like_a_data_ask(&input.content) {
        return Some(RecoveryTrigger::UngroundedDataAsk);
    }
    // The structural arm: no vocabulary, so no phrasing can slip past it. If
    // the agent just asserted numbers about the athlete's training and this
    // turn adds nothing fresh, re-ground — whether the athlete asked a
    // question, corrected a fact, or simply pushed back (registre#202). An
    // interview's question quotes the athlete's answers back, so there only
    // figures the athlete never supplied count.
    let asserted = match interview {
        // No probe has reached the athlete yet: they are answering the walk's
        // opener, a command turn kept out of replay. The last assistant
        // message in the prompt is then an older reply they are not
        // answering, and the opener is platform text, not a claim.
        Some(walk) if walk.probed.is_empty() => false,
        Some(_) => previous_reply_asserted_unsupplied_facts(deps.llm_messages),
        None => previous_reply_asserted_athlete_facts(deps.llm_messages),
    };
    if ungrounded_turn && asserted {
        return Some(RecoveryTrigger::DisputedClaims);
    }
    None
}

/// Whether the reply denies access to a roster peer's data — «je n'ai jamais
/// eu accès à l'historique de Jean-Daniel» — which is a capability claim
/// about somebody else and gets adjudicated with THAT person's data.
///
/// Gated on a roster AND a named member: the peer register on its own would
/// read a DM's «je n'ai pas accès aux données de fréquence cardiaque de cette
/// sortie» as a claim, and there is nobody to fetch for there.
fn reply_denies_a_named_peer(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &ToolLoopResult,
) -> bool {
    !deps.peer_roster.is_empty()
        && narration::contains_peer_access_denial(&result.content)
        && !peers_named_in_reply(deps, input, result).is_empty()
}

/// Roster peers the REPLY names (not the inbound message — the 2026-08-22
/// fabrication answered « J'en doute », which named nobody; the reply did).
pub(super) fn peers_named_in_reply(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &ToolLoopResult,
) -> Vec<PeerMention> {
    mentioned_peers(
        &result.content,
        deps.peer_roster,
        parse_uuid(&input.user_id).unwrap_or_default(),
    )
}

/// Whether the prefetch stage put an activity block in this turn's messages.
///
/// Keys on the two lead sentences that stage prepends, so no extra plumbing is
/// needed to learn what it decided. When a block is present the model HAS the
/// data and is told to answer from it without re-fetching — a zero-tool turn
/// is then correct, not ungrounded.
pub(crate) fn turn_carries_activity_block(llm_messages: &[ChatMessage]) -> bool {
    llm_messages.iter().any(|m| {
        m.content.contains(STARTUP_GROUNDING_LEAD) || m.content.contains(REFRESH_GROUNDING_LEAD)
    })
}

/// What one verification fetch concluded about the model's claim.
pub(super) enum VerificationOutcome {
    /// The fetch needs re-auth: the claim was right but useless — the athlete
    /// needs the reconnect link, not an apology. Carries the provider slug.
    AuthRequired(String),
    /// The fetch failed non-auth (backpressure, service fault): the claim may
    /// be an honest outage report, so the reply stands. Already logged.
    Unverifiable,
    /// Not fetched: the sender is not the turn's subject, so their own
    /// activities say nothing about it. Nothing was attempted, and nothing
    /// failed.
    NotTheSubject,
    /// The athlete has no provider connected: there is nothing to verify the
    /// claim against, and nothing to reconnect. A "I can't see your data" is
    /// simply true, so the reply stands as written.
    NoDataSource,
    /// The fetch succeeded: the claim is disproven. Carries the tool payload.
    Verified(serde_json::Value),
}

/// Run one read-only [`VERIFICATION_TOOL`] fetch of the sender's own
/// activities and classify what it proves.
///
/// Off the subject's seat it does not run ([`VerificationOutcome::NotTheSubject`]):
/// a group coach's or an athlete thread's coach's own rides are not the
/// room's or the athlete's, and a re-ask with them would present them as such
/// ([`CapabilityRecoveryDeps::seat`]).
pub(super) async fn run_verification_fetch(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
) -> VerificationOutcome {
    if !deps.seat.sender_is_subject() {
        info!(seat = ?deps.seat, "capability_recovery: the sender is not this turn's subject; their activities are not fetched");
        return VerificationOutcome::NotTheSubject;
    }
    fetch_sender_activities(deps.ctx, input, deps.seat).await
}

/// The verification fetch itself.
///
/// Auth-required rides two shapes: the executor's typed error
/// (`ProtocolError::ProviderAuthRequired`) and a `success: false` response
/// stamped with `META_AUTH_REQUIRED_PROVIDER` (the token layer uses this one).
/// The tool loop scans for the same pair at `tool_execution.rs`. An athlete
/// with no connection at all is refused with `META_NO_PROVIDER_CONNECTED`
/// instead, which is [`VerificationOutcome::NoDataSource`], never a re-auth.
async fn fetch_sender_activities(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    seat: TurnSeat,
) -> VerificationOutcome {
    // The turn's own executor, on its seat (carnet#1448): were the gate above
    // ever to let another seat through, the fetch would still read whom the
    // turn is about, never the coach.
    let executor = turn_executor(ctx, input, seat);

    let request = UniversalRequest {
        tool_name: VERIFICATION_TOOL.to_owned(),
        parameters: json!({ "limit": VERIFICATION_LIMIT }),
        user_id: input.user_id.clone(),
        protocol: "chat".to_owned(),
        tenant_id: Some(input.tool_tenant_id.to_string()),
    };

    match executor.execute_tool(request).await {
        Ok(response) if response.success => VerificationOutcome::Verified(
            response
                .result
                .unwrap_or_else(|| json!({ "status": "success" })),
        ),
        Ok(response) => classify_refusal(&response),
        Err(e) => {
            if let Some(provider_slug) = e.provider_auth_required_provider() {
                return VerificationOutcome::AuthRequired(provider_slug.to_owned());
            }
            warn!(
                error = %e,
                "capability_failure_unverifiable: verification fetch failed non-auth; \
                 leaving the reply as delivered"
            );
            VerificationOutcome::Unverifiable
        }
    }
}

/// What a `success: false` verification response proves: no provider at all,
/// a connection that needs re-auth, or an outage the reply may honestly report.
fn classify_refusal(response: &UniversalResponse) -> VerificationOutcome {
    if is_no_provider_refusal(response) {
        info!(
            "capability_recovery: the athlete has no provider connected; \
             the reply stands without a verification fetch"
        );
        return VerificationOutcome::NoDataSource;
    }
    if let Some(provider_slug) = auth_required_provider(response) {
        return VerificationOutcome::AuthRequired(provider_slug);
    }
    warn!(
        error = response.error.as_deref().unwrap_or("unknown"),
        "capability_failure_unverifiable: verification fetch reported failure; \
         leaving the reply as delivered"
    );
    VerificationOutcome::Unverifiable
}

/// The message list a repair completion runs over: the turn as the model saw
/// it, the draft reply as the assistant's turn, then the platform's evidence
/// under [`REPAIR_EVIDENCE_FRAME`].
///
/// The draft rides as the assistant turn so the athlete's message stays the
/// last thing the athlete said and the model's own question stays asked. An
/// empty draft is left out rather than sent as an empty assistant turn, which
/// several providers reject.
#[must_use]
pub(super) fn repair_messages(
    llm_messages: &[ChatMessage],
    draft: &str,
    evidence_turn: &str,
) -> Vec<ChatMessage> {
    let mut messages = Vec::with_capacity(llm_messages.len() + 2);
    messages.extend_from_slice(llm_messages);
    if !draft.trim().is_empty() {
        messages.push(ChatMessage::assistant(draft));
    }
    messages.push(ChatMessage::user(format!(
        "{REPAIR_EVIDENCE_FRAME}\n\n{evidence_turn}"
    )));
    messages
}

// ════════════════════════════════════════════════════════════════════════
// Peer-claim verification (the checking half of the fabrication gate)
// ════════════════════════════════════════════════════════════════════════

/// Build the repair prompt for one peer re-ask.
///
/// Deliberately NOT the `[Tool Result for ...]` framing the tool loop uses:
/// on 2026-08-23 both repair completions against that shape came back
/// `finish_reason: stop` with zero content after ~20s — the CLI's agentic
/// wrapper reads a tool-result dump plus a meta-instruction as a completed
/// task and ends the turn silent. A plain chat-shaped ask ("write the
/// corrected reply now, reply with the message text only") keeps it in
/// chat-output behavior. English on purpose, like the access-failure re-ask.
///
/// The payload is what the platform holds, not proof of a live read: a peer
/// fetch serves the activity cache when the live fetch fails, so a prompt that
/// called it "verified … fetched just now" had a coach retract a true "his
/// Strava needs reconnecting" and claim a live fetch that never happened (run
/// 42510466793). The prompt states neither, and forbids narrating either.
///
/// The flagged claims are the checker's verdict, not a fact: it can miss
/// evidence the turn did read, and a re-ask that told the model to drop every
/// flagged claim had it retract a correct start time under challenge
/// (carnet#1038). So the model checks each one against the payload first.
///
/// `language_directive` is the turn's resolved locale rendered by
/// [`turn_language_directive`], appended last. The prompt used to close with
/// "in their language" and leave the rest to inference; a repair is the last
/// message in the request and inference loses there.
#[must_use]
pub fn peer_repair_prompt(
    peer_name: &str,
    unsupported: &[String],
    payload: &str,
    language_directive: &str,
) -> String {
    format!(
        "Here are {peer_name}'s activities for the last four weeks as the platform holds \
         them:\n{payload}\n\nA check found no support for these claims your previous \
         answer made about {peer_name}: {claims}.\n\nCheck each of them against the data above \
         and the roster context before you change it: keep a claim the data confirms or the \
         roster context states, correct one either contradicts, and say plainly only what \
         neither can confirm. Then write the \
         corrected reply to the athlete's last question now, using only the data above and the \
         roster context. Do not say how or when this data was fetched, or what state any of \
         {peer_name}'s connections is in, beyond what the data and the roster context state. \
         If your original reply included a dravr-viz chart or table, produce the corrected \
         block again from this data. Reply with the message text only.\n\n{language_directive}",
        claims = unsupported.join("; "),
    )
}

/// The turn's locale directive, for a repair completion's last message.
///
/// One source with the system prompt's Stage 7g.3b block: both read
/// `KEY_TURN_LANGUAGE` from the messaging-strings registry at the turn's
/// resolved locale, so a repair can never name a different language than the
/// prompt it repairs.
#[must_use]
pub fn turn_language_directive(deps: &CapabilityRecoveryDeps<'_>) -> String {
    deps.ctx
        .messaging_strings_registry
        .get(KEY_TURN_LANGUAGE, deps.locale)
}

/// Adjudicate a reply's claims about a named peer, and repair when they fail.
///
/// The flow mirrors [`apply_capability_recovery`]'s verify-then-re-ask
/// contract: (1) a verifier completion checks every claim about the peer
/// against this turn's evidence; (2) unsupported claims trigger one real
/// consent-gated peer fetch; (3) one re-ask with the fetched data attached
/// replaces the reply only if a second verification passes. A reply whose
/// unsupported claims survive is stamped `capability_claim_unverified`, so
/// the fabrication cannot replay into later prompts and become established
/// fact — the same no-replay machinery the access-failure claims use.
///
/// `extra_evidence` is data the model saw that is not in `deps.llm_messages`
/// — the verification payload a re-ask was built on — so a claim the repair
/// took from it is judged against it.
async fn apply_peer_claim_recovery(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    result: &mut ToolLoopResult,
    extra_evidence: &str,
) {
    let peers = peers_named_in_reply(deps, input, result);
    let Some(peer) = peers.first() else {
        return;
    };
    let Ok(provider) = chat_provider_from_resources_arc(
        deps.ctx.chat_provider.as_ref(),
        deps.ctx.llm_provider.as_ref(),
    ) else {
        warn!("peer claim recovery found no provider for the verifier; leaving the reply");
        return;
    };

    let evidence = turn_evidence_with(deps.llm_messages, extra_evidence);
    let unsupported = verify_peer_claims(
        &RecordedJudge::new(provider.as_ref(), Some(deps.verifier_recorder)),
        &deps.ctx.prompt_registry.peer_claim_verifier_prompt(),
        deps.active_model,
        &evidence,
        &result.content,
        &peer.display_name,
    )
    .await;
    if unsupported.is_empty() {
        info!(
            peer = %peer.display_name,
            "peer_claim_verified: every claim about the peer is supported by this turn's evidence"
        );
        return;
    }

    warn!(
        peer = %peer.display_name,
        unsupported = ?unsupported,
        "peer_claim_unsupported: reply carries claims about a peer that no evidence backs"
    );

    let Some(peer_payload) = fetch_peer_evidence(deps, input, &peer.display_name, result).await
    else {
        // No truth to repair with (consent, kill-switch, outage): the reply
        // stands — it may still be right — but it must never teach.
        result.capability_claim_unverified = true;
        return;
    };

    let accepted = reask_with_peer_evidence(
        deps,
        provider.as_ref(),
        &peer.display_name,
        &evidence,
        &unsupported,
        &peer_payload,
        result,
    )
    .await;
    if !accepted {
        result.capability_claim_unverified = true;
    }
}

/// Run the consent-gated peer fetch, book it as a real tool run, and format
/// the payload as re-ask evidence. `None` when the fetch declined or failed.
async fn fetch_peer_evidence(
    deps: &CapabilityRecoveryDeps<'_>,
    input: &TurnInput,
    peer_name: &str,
    result: &mut ToolLoopResult,
) -> Option<String> {
    // The turn's own executor, on its seat (carnet#1448).
    let executor = Arc::new(turn_executor(deps.ctx, input, deps.seat));
    let group_id = conversation_group_id(deps, input).await;
    let payload = fetch_peer_activities_outcome(
        &executor,
        &input.user_id,
        input.tool_tenant_id,
        peer_name,
        group_id.as_deref(),
    )
    .await
    .fetched()?;
    result.tool_calls_count += 1;
    result.tools_called.push(PEER_FETCH_TOOL.to_owned());
    Some(payload.to_string())
}

/// One re-ask with the fetched peer data attached; `true` when the verified
/// clean reply replaced the original.
async fn reask_with_peer_evidence(
    deps: &CapabilityRecoveryDeps<'_>,
    provider: &pierre_llm::ChatProvider,
    peer_name: &str,
    evidence: &str,
    unsupported: &[String],
    peer_payload: &str,
    result: &mut ToolLoopResult,
) -> bool {
    let prompt = peer_repair_prompt(
        peer_name,
        unsupported,
        peer_payload,
        &turn_language_directive(deps),
    );
    let Some(content) = request_peer_reask(deps, provider, &result.content, &prompt).await else {
        return false;
    };
    let evidence_with_fetch = format!("{evidence}\n{peer_payload}");
    if !reask_reply_is_clean(deps, provider, peer_name, &evidence_with_fetch, &content).await {
        return false;
    }
    info!(
        peer = %peer_name,
        reply_len = content.len(),
        "peer_claim_reask_recovered: re-ask with fetched peer data verified clean"
    );
    result.content = content;
    true
}

/// The re-ask completion itself; `None` when the provider call failed or
/// only produced degenerate output.
///
/// The messaging provider intermittently ends a completion with empty or
/// fragment content (the ACP empty-turn class, ~5% per call), and an empty
/// repair must never be "verified clean" — zero claims is not a corrected
/// reply, it is a lost turn (live 2026-08-23: the gate caught a fabricated
/// «8.1h» but the empty re-ask sailed through acceptance and the athlete got
/// the generic apology). One bounded retry mirrors the headless loop's
/// degenerate-turn retry; a second degenerate completion reports failure so
/// the caller keeps the original, stamped.
///
/// `draft` is the reply being repaired; it rides as the assistant turn so the
/// prompt's "your previous answer" points at something the model can read.
pub(super) async fn request_peer_reask(
    deps: &CapabilityRecoveryDeps<'_>,
    provider: &pierre_llm::ChatProvider,
    draft: &str,
    prompt: &str,
) -> Option<String> {
    let messages = repair_messages(deps.llm_messages, draft, prompt);
    let request = ChatRequest::new(messages).with_model(deps.active_model);
    for attempt in 0..2u8 {
        match complete_recorded(provider, &request, Some(deps.reask_recorder)).await {
            Ok(reply) if !narration::is_degenerate_reply(&reply.content) => {
                return Some(reply.content);
            }
            Ok(reply) => {
                warn!(
                    attempt,
                    reply_len = reply.content.len(),
                    "peer_claim_reask_degenerate: repair completion carried no answer"
                );
            }
            Err(e) => {
                warn!(
                    error = %e,
                    "peer_claim_reask_failed: re-ask did not complete; keeping the original reply"
                );
                return None;
            }
        }
    }
    None
}

/// Whether the re-ask's reply may replace the original: the repair is held
/// to the same standard as the original — it must verify against the
/// enlarged evidence set (otherwise the repair could fabricate too) and
/// carry no capability-failure claim.
pub(super) async fn reask_reply_is_clean(
    deps: &CapabilityRecoveryDeps<'_>,
    provider: &pierre_llm::ChatProvider,
    peer_name: &str,
    evidence_with_fetch: &str,
    reply: &str,
) -> bool {
    let still_unsupported = verify_peer_claims(
        &RecordedJudge::new(provider, Some(deps.verifier_recorder)),
        &deps.ctx.prompt_registry.peer_claim_verifier_prompt(),
        deps.active_model,
        evidence_with_fetch,
        reply,
        peer_name,
    )
    .await;
    if !still_unsupported.is_empty() || narration::contains_capability_failure(reply) {
        warn!(
            peer = %peer_name,
            still_unsupported = ?still_unsupported,
            "peer_claim_reask_persisted: re-ask still unsupported; keeping the original reply, \
             stamped so it never replays"
        );
        return false;
    }
    true
}

/// [`collect_turn_evidence`] plus data the model saw that is not in the
/// message list — a verification payload a re-ask was built on.
fn turn_evidence_with(llm_messages: &[ChatMessage], extra: &str) -> String {
    let mut evidence = collect_turn_evidence(llm_messages);
    if !extra.is_empty() {
        evidence.push('\n');
        evidence.push_str(extra);
    }
    evidence
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use pierre_llm::MessageRole;
    use pierre_tool_runtime::protocol::provider_helpers::no_provider_refusal;
    use pierre_tool_runtime::protocol::META_AUTH_REQUIRED_PROVIDER;

    use super::*;

    /// An empty draft — the degenerate reply the stage also repairs — is left
    /// out rather than sent as an empty assistant turn, which several
    /// providers reject; the evidence still carries the frame.
    #[test]
    fn an_empty_draft_is_not_sent_as_an_assistant_turn() {
        let turn = vec![
            ChatMessage::system("persona"),
            ChatMessage::user("Comment était ma semaine ?"),
        ];

        let with_draft = repair_messages(&turn, "by Dravr.", "EVIDENCE");
        assert_eq!(with_draft.len(), 4);
        assert_eq!(with_draft[2].role, MessageRole::Assistant);
        assert_eq!(with_draft[2].content, "by Dravr.");
        assert_eq!(
            with_draft[3].content,
            format!("{REPAIR_EVIDENCE_FRAME}\n\nEVIDENCE")
        );

        let without = repair_messages(&turn, "  \n", "EVIDENCE");
        assert_eq!(without.len(), 3);
        assert_eq!(without[1].content, "Comment était ma semaine ?");
        assert_eq!(without[2].role, MessageRole::User);
        assert!(without[2].content.starts_with(REPAIR_EVIDENCE_FRAME));
    }

    /// The draft a repair turn replaces is withdrawn, so the frame every
    /// repair turn carries says so: a replacement that "corrects its previous
    /// answer" points at a reply the athlete no longer has (seen live on
    /// 2026-11-14 over a partial 2022 window, carnet#1481). The frame is the
    /// model-facing contract every re-ask shares, so its wording is the spec.
    #[test]
    fn the_repair_frame_withdraws_the_draft_it_replaces() {
        assert!(
            REPAIR_EVIDENCE_FRAME.contains("Any draft of yours above is withdrawn"),
            "bug: the repair frame lets the replacement treat the draft as delivered"
        );
        assert!(
            REPAIR_EVIDENCE_FRAME.contains("never refer to a previous one"),
            "bug: the repair frame lets the replacement refer to the withdrawn draft"
        );
    }

    /// An athlete with no provider connected has nothing to reconnect: the
    /// no-provider refusal must classify as `NoDataSource`, never as a re-auth
    /// (which once told such an athlete their "Strava connection expired"),
    /// while a dead connection's stamp still routes to the reconnect offer.
    #[test]
    fn a_providerless_refusal_is_no_data_source_not_a_reauth() {
        let refusal = no_provider_refusal();
        assert!(
            matches!(
                classify_refusal(&refusal),
                VerificationOutcome::NoDataSource
            ),
            "a providerless refusal must leave the reply standing"
        );

        let mut metadata = HashMap::new();
        metadata.insert(
            META_AUTH_REQUIRED_PROVIDER.to_owned(),
            json!("sciotte_garmin"),
        );
        let dead = UniversalResponse {
            success: false,
            result: None,
            error: Some("session expired".to_owned()),
            metadata: Some(metadata),
        };
        assert!(
            matches!(
                classify_refusal(&dead),
                VerificationOutcome::AuthRequired(ref slug) if slug == "sciotte_garmin"
            ),
            "a dead connection still routes to the reconnect offer"
        );
    }
}
