// ABOUTME: Guided-flow state + the two next-topic policies (Dossier coverage, calibration list)
// ABOUTME: Drives the guided multi-turn interviews: which topic to probe next, and when done
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use crate::transport::TransportPolicy;
use crate::untrusted;
use std::collections::BTreeMap;

use dravr_tronc::dates::{Elapsed, Timestamp};
use serde::{Deserialize, Serialize};

use super::{Dossier, Pillar};

/// Maximum times a single topic is probed before the walk moves past it.
///
/// Coverage is derived from the Dossier, so a probe the athlete answers
/// unextractably ("dunno", or an extraction miss) never flips its topic to
/// covered — and [`CoverageMap::next_target`] would hand back that same topic
/// forever. Two delivered probes is the budget (one ask plus one rephrase),
/// after which the walk treats the topic as settled and advances. The Dossier
/// still reports it uncovered, so `/pillars <pillar>` can re-screen it later.
pub const MAX_PROBE_ATTEMPTS: usize = 2;

/// Stable string identifier for an onboarding topic — `north_star` or a
/// [`Pillar`] slug — as persisted in [`OnboardingState::probed`].
///
/// Serialized transparently, so the stored column holds a plain JSON string
/// array. A slug this build does not recognize matches no topic rather than
/// failing the parse, keeping rows written by other builds readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TopicSlug(String);

impl TopicSlug {
    /// Wrap a stable topic identifier.
    #[must_use]
    pub const fn new(slug: String) -> Self {
        Self(slug)
    }

    /// The slug as a string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which guided interview a conversation is running.
///
/// One conversation runs at most one flow at a time. Persisted in
/// [`OnboardingState::flow`]; rows written before the field existed are
/// pillars walks, which is what [`Default`] returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidedFlow {
    /// The six-pillar profile walk — topics come from Dossier coverage.
    #[default]
    Pillars,
    /// The difficulty-calibration interview — topics come from a fixed list.
    Calibration,
    /// The messaging intake — profile type, then the seven PAR-Q+ questions.
    ///
    /// Unlike the other two, the platform asks and parses this one itself: the
    /// PAR-Q+ is a standardised instrument whose wording is the instrument, and
    /// a paraphrased question with an inferred yes/no is a different screen. So
    /// an intake turn never reaches the model, and the guided-turn resolver
    /// treats this flow as inactive.
    Intake,
    /// The season walk — the race calendar and what it demands; topics come
    /// from a fixed list, like calibration.
    Season,
    /// The fortnight rail — the next two weeks of an existing plan.
    ///
    /// The odd one out in *where* its work happens: the platform half — read
    /// the plan, decide whether two weeks can be written — is over inside the
    /// `/fortnight` handler, before the athlete reads the reply. The marker is
    /// still written ACTIVE, because the athlete negotiates the weeks after
    /// they are drafted, and it is cleared once the rail's turns are spent.
    Fortnight,
}

impl GuidedFlow {
    /// Whether this flow is an interview — it asks the athlete questions and
    /// records the answers — rather than doing work on their behalf.
    ///
    /// One decision with four consumers, deliberately. An interview must not
    /// be handed the training-plan block, the progression guardrails, the
    /// visual contract, or `save_training_plan`: it is asking questions, and
    /// on 2026-07-24 a walk carrying that context turned into an unwanted
    /// 16-week plan on the athlete's first answer. A flow that exists to
    /// *write* a plan needs all four. Splitting the four predicates apart is
    /// how three of them end up agreeing and the fourth does not.
    #[must_use]
    pub const fn is_interview(self) -> bool {
        match self {
            Self::Pillars | Self::Calibration | Self::Intake | Self::Season => true,
            Self::Fortnight => false,
        }
    }
}

/// Whether a guided-interview topic may be probed where other people read
/// the exchange.
///
/// Declared per topic, never inferred, and the default is [`Self::DmOnly`]:
/// a topic that does not explicitly claim room safety is excluded from room
/// walks. The fixed flows declare theirs in code ([`Pillar::visibility`],
/// [`super::CalibrationTopic::visibility`]); an agent-authored questionnaire
/// will supply one per topic in its package, reviewed before publication.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopicVisibility {
    /// Probed only where the athlete is alone with the agent.
    #[default]
    DmOnly,
    /// May also be probed in a shared room whose walk the athlete started
    /// there — typing the command in the room is the consent.
    RoomSafe,
}

/// Who reads a guided walk's exchange.
///
/// Recorded once at activation and never derived later from the conversation
/// alone: the athlete's choice of where to start the walk is the consent
/// record, so it must survive exactly as granted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalkAudience {
    /// A 1:1 conversation — every pre-feature row parses as this.
    #[default]
    Private,
    /// A shared room. Only [`TopicVisibility::RoomSafe`] topics are probed.
    Room,
}

/// How a guided walk ended, as its retired marker records it.
///
/// The turn after a walk ends is released from the walk's rules, and what it
/// is told depends on how the walk ended: a walk that ran out of questions had
/// its wrap-up written by the platform in place of the agent's reply, so the
/// athlete's last message may still be owed; a walk the athlete stopped to save
/// a plan wrote no wrap-up, and the plan it was stopped for is already saved
/// (carnet#2041).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalkEnd {
    /// The walk ran out of questions and the platform wrote its wrap-up.
    /// Every marker retired before the field existed ended this way.
    #[default]
    Completed,
    /// The athlete agreed to stop the walk so a training plan could be saved,
    /// and `save_training_plan` ended it on the turn that saved the plan.
    StoppedForPlanSave,
}

impl WalkEnd {
    /// Whether this is [`Self::Completed`], the value a stored column leaves
    /// unwritten.
    #[must_use]
    pub const fn is_completed(&self) -> bool {
        matches!(self, Self::Completed)
    }
}

/// The athlete's recent training load, computed once when a calibration
/// interview starts and reused by every later turn.
///
/// Held in the flow state rather than refetched per turn: the baseline-confirm
/// topic quotes it back for confirmation, and a figure that drifted mid-walk
/// would make the agent contradict itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadSnapshot {
    /// Mean training hours per week over the window.
    pub weekly_hours: f64,
    /// Mean sessions per week over the window.
    pub sessions_per_week: f64,
    /// Longest single session in the window, in minutes.
    pub longest_session_min: u32,
    /// How many weeks the means were taken over.
    pub weeks: u32,
    /// Distinct sport families (running, cycling, swimming, other) the window
    /// holds. Two or more is what makes an athlete multi-sport for the season
    /// walk's facility question. Defaults to zero on a snapshot stored before
    /// the field existed, which reads as single-sport — the shorter walk.
    #[serde(default)]
    pub sport_families: u32,
    /// Where the figures may be served (carnet#769): first-party-only when a
    /// first-party-only provider's sessions were summed into them. Stored in
    /// the flow state, so it serializes; absent from a snapshot taken before
    /// the stamp, which reads as unstamped.
    #[serde(default)]
    pub transport_policy: TransportPolicy,
}

/// Conversation-scoped state of a guided interview.
///
/// Serialized into `chat_conversations.onboarding_state`. For the pillars walk,
/// which topic is *covered* is NOT stored here — coverage is re-derived from the
/// live Dossier every turn via [`CoverageMap`], so that flow stays self-healing.
/// What is stored is the ask history, which coverage cannot express: it lets the
/// walk advance before an answer's fact lands and gives every topic a bounded
/// number of attempts. Calibration has no Dossier-derived coverage — seven of
/// its topics land as the same kind in the same pillar — so for that flow the
/// ask history is the whole completion authority.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingState {
    /// Whether the guided walk is currently active.
    pub active: bool,
    /// RFC3339 timestamp when the walk was (re)started, for observability and
    /// for scoping a re-run's supersession window.
    pub started_at: String,
    /// One entry per topic probe that actually reached the athlete, in ask
    /// order — so an entry's multiplicity is that topic's attempt count. A
    /// withheld reply is never recorded: the athlete saw a marker, not the
    /// question. Absent from rows written before this field existed, hence
    /// `serde(default)`.
    #[serde(default)]
    pub probed: Vec<TopicSlug>,
    /// Which interview this is. Absent from rows written before the field
    /// existed, and those are all pillars walks — hence `serde(default)`.
    #[serde(default)]
    pub flow: GuidedFlow,
    /// Recent-load figures computed at calibration start, or `None` for a
    /// pillars walk and for an athlete with no connected provider.
    #[serde(default)]
    pub snapshot: Option<LoadSnapshot>,
    /// RFC3339 timestamp when the interview finished, set once `active` goes
    /// false. `None` while the flow runs, and absent from rows written before
    /// the field existed — hence `serde(default)`.
    #[serde(default)]
    pub completed_at: Option<String>,
    /// The member this walk belongs to, as a UUID string. Set at activation;
    /// the turn resolver advances the walk only for this speaker, so in a
    /// shared thread every other member's message runs as ordinary coaching.
    /// `None` on rows written before the field existed and on auto-started
    /// walks, where the conversation's owner is the subject by construction.
    ///
    /// A string rather than a `Uuid` so a corrupt value degrades at the use
    /// site — mirroring how a corrupt `conversation.user_id` degrades the
    /// turn — instead of failing the whole state parse and killing the walk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_user_id: Option<String>,
    /// Who reads this walk's exchange. Absent from rows written before the
    /// field existed; those are all private walks — hence `serde(default)`.
    #[serde(default)]
    pub audience: WalkAudience,
    /// How many turns a topic-less flow has already taken.
    ///
    /// The interview walks end when they run out of topics to ask. A flow
    /// that asks nothing has no such bound, so it carries its own: without
    /// one, a fortnight rail that opened would own every later turn of the
    /// conversation forever. Absent from rows written before the field
    /// existed — hence `serde(default)`, which reads as zero.
    #[serde(default)]
    pub turns_owned: u8,
    /// What the athlete asked for during the walk that the walk would not do
    /// then, in a few words, oldest first (carnet#1938).
    ///
    /// An interview owns its turns: it asks its question and does not build a
    /// plan or run an analysis, so the agent answers a request made mid-walk
    /// with "I'll come back to it once we're done". This is where that request
    /// is kept. The wrap-up offers it back, and the release directive tells the
    /// next turn it is owed; before this, it lived only in the transcript, and
    /// the wrap-up closed on the walk's own next steps. Survives
    /// [`Self::completed`] for exactly that reason. Absent from rows written
    /// before the field existed, hence `serde(default)`; an empty list is not
    /// written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parked: Vec<String>,
    /// The athlete's message on whose turn a plan save was refused while this
    /// walk ran, the refusal telling the agent to ask whether to stop the walk
    /// and save the plan now (carnet#2041).
    ///
    /// `save_training_plan` with `end_walk` stops the walk only on a turn
    /// answering a later message of the athlete's, so the agent can neither
    /// confirm on the turn it was refused nor stop a walk it never asked
    /// about. The next probe the walk delivers clears it, so the agreement has
    /// to come in the athlete's next message. Absent from rows written before
    /// the field existed and while nothing was asked, hence `serde(default)`;
    /// `None` is not written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_confirmation_asked_on: Option<String>,
    /// How the walk ended, read on a retired marker by the next turn's
    /// release directive (carnet#2041). Meaningless while the walk runs.
    /// Absent from rows written before the field existed, which all ended by
    /// running out of questions, hence `serde(default)`; that default is not
    /// written, so a running walk and a completed one store no field.
    #[serde(default, skip_serializing_if = "WalkEnd::is_completed")]
    pub end: WalkEnd,
}

/// How many requests one walk keeps for its end. An athlete who asked for more
/// than this inside one interview has stopped answering it; the first ones are
/// the ones the walk made them wait on longest.
const MAX_PARKED_REQUESTS: usize = 3;

/// Longest parked request kept, in characters. The agent states it in a few
/// words; this bounds what an unruly reply can put into the wrap-up the
/// athlete reads and into the next turn's prompt.
const MAX_PARKED_REQUEST_CHARS: usize = 120;

/// How long after a guided interview ends its release directive keeps firing.
///
/// The directive is cleared the turn it fires, so this window only matters
/// when that clear fails to write. Bounding it stops a stuck marker from
/// asserting "the interview just finished" days later, and 30 minutes is far
/// wider than the gap that mattered in the incident it exists for — the
/// athlete's next message came 48 seconds after the wrap-up.
pub const COMPLETION_RELEASE_WINDOW_MINUTES: i64 = 30;

impl OnboardingState {
    /// Start a fresh guided walk for `flow`.
    #[must_use]
    pub fn start(started_at: String, flow: GuidedFlow) -> Self {
        Self {
            active: true,
            started_at,
            probed: Vec::new(),
            flow,
            snapshot: None,
            completed_at: None,
            subject_user_id: None,
            audience: WalkAudience::Private,
            turns_owned: 0,
            parked: Vec::new(),
            save_confirmation_asked_on: None,
            end: WalkEnd::Completed,
        }
    }

    /// This state recording that a plan save was refused on the turn answering
    /// the athlete's message `message_id`, and the agent told to ask whether
    /// to stop the walk for it.
    #[must_use]
    pub fn with_save_confirmation_asked(mut self, message_id: String) -> Self {
        self.save_confirmation_asked_on = Some(message_id);
        self
    }

    /// This state with no plan-save confirmation outstanding: the turn after
    /// the one that asked has had its answer.
    #[must_use]
    pub fn without_save_confirmation(mut self) -> Self {
        self.save_confirmation_asked_on = None;
        self
    }

    /// This state with `request` kept for the end of the walk.
    ///
    /// The request is flattened to one line and capped at
    /// `MAX_PARKED_REQUEST_CHARS` characters. It is dropped when it is blank,
    /// already kept (case aside), or past `MAX_PARKED_REQUESTS`.
    #[must_use]
    pub fn with_parked_request(mut self, request: &str) -> Self {
        let request = untrusted::cap(&untrusted::flatten_line(request), MAX_PARKED_REQUEST_CHARS);
        if request.is_empty() || self.parked.len() >= MAX_PARKED_REQUESTS {
            return self;
        }
        let lowered = request.to_lowercase();
        if self
            .parked
            .iter()
            .any(|kept| kept.to_lowercase() == lowered)
        {
            return self;
        }
        self.parked.push(request);
        self
    }

    /// The requests a retired marker kept for the end of its walk.
    ///
    /// The release directive tells the next turn they are owed. Empty for an
    /// active flow, an absent or unparseable column, or a marker with no
    /// completion stamp, the same markers [`Self::retired_flow`] reads as
    /// `None`.
    #[must_use]
    pub fn retired_parked(raw: Option<&str>) -> Vec<String> {
        Self::retired(raw).map_or_default(|(state, _)| state.parked)
    }

    /// This state with one more owned turn counted against its budget.
    #[must_use]
    pub fn with_owned_turn(mut self) -> Self {
        self.turns_owned = self.turns_owned.saturating_add(1);
        self
    }

    /// This state marked finished, stamped `at` (RFC3339).
    ///
    /// The row is kept rather than deleted so the *next* turn can tell that an
    /// interview just ended. That matters because the interview's directive is
    /// the most forcefully worded block in the prompt — it "overrides every
    /// other instruction" and ends with "do not build, propose, or save a
    /// training plan" — and the athlete's transcript keeps its shape after the
    /// block itself disappears. On 2026-07-28 an agent spent the turn after a
    /// completed calibration telling the athlete it could not save his plan,
    /// having never called the tool, which was callable on that turn.
    #[must_use]
    pub fn completed(mut self, at: String) -> Self {
        self.active = false;
        self.completed_at = Some(at);
        self
    }

    /// This state recording how its walk ended. The default,
    /// [`WalkEnd::Completed`], is what [`Self::completed`] leaves.
    #[must_use]
    pub const fn with_end(mut self, end: WalkEnd) -> Self {
        self.end = end;
        self
    }

    /// Whether the stored column is a guided interview that finished recently
    /// enough to still warrant the release directive.
    ///
    /// `false` for an active flow — that is [`Self::from_column`]'s job — for
    /// an absent, unparseable or un-stamped column, and for a completion older
    /// than [`COMPLETION_RELEASE_WINDOW_MINUTES`].
    #[must_use]
    pub fn just_completed(raw: Option<&str>, now: Timestamp) -> bool {
        let Some((_, at)) = Self::retired(raw) else {
            return false;
        };
        now.signed_duration_since(at) < Elapsed::minutes(COMPLETION_RELEASE_WINDOW_MINUTES)
    }

    /// The flow a retired marker belonged to — the release directive names
    /// what the agent may now do, and that depends on which walk ended.
    /// `None` for an active flow, an absent or unparseable column, or a
    /// marker with no completion stamp.
    #[must_use]
    pub fn retired_flow(raw: Option<&str>) -> Option<GuidedFlow> {
        Self::retired(raw).map(|(state, _)| state.flow)
    }

    /// How a retired marker's walk ended: a walk that ran out of questions
    /// and one the athlete stopped to save a plan are released differently.
    /// `None` for the markers [`Self::retired_flow`] reads as `None`.
    #[must_use]
    pub fn retired_end(raw: Option<&str>) -> Option<WalkEnd> {
        Self::retired(raw).map(|(state, _)| state.end)
    }

    /// A retired marker and its completion instant.
    fn retired(raw: Option<&str>) -> Option<(Self, Timestamp)> {
        let state = raw.and_then(|s| serde_json::from_str::<Self>(s).ok())?;
        if state.active {
            return None;
        }
        let at = state
            .completed_at
            .as_deref()
            .and_then(|s| Timestamp::parse_from_rfc3339(s).ok())?;
        Some((state, at))
    }

    /// This state with the flow-start load snapshot attached.
    #[must_use]
    pub fn with_snapshot(mut self, snapshot: Option<LoadSnapshot>) -> Self {
        self.snapshot = snapshot;
        self
    }

    /// This state bound to the member it interviews.
    ///
    /// The turn resolver advances the walk only for this speaker; everyone
    /// else in the thread runs an ordinary coaching turn.
    #[must_use]
    pub fn with_subject(mut self, user_id: String) -> Self {
        self.subject_user_id = Some(user_id);
        self
    }

    /// This state with its audience recorded.
    #[must_use]
    pub const fn with_audience(mut self, audience: WalkAudience) -> Self {
        self.audience = audience;
        self
    }

    /// This state with one more delivered probe of `topic` recorded.
    ///
    /// Takes the slug rather than a flow-specific target type so both
    /// interviews append to the one ledger.
    #[must_use]
    pub fn with_delivered_probe(mut self, topic: TopicSlug) -> Self {
        self.probed.push(topic);
        self
    }

    /// Serialize back into the `chat_conversations.onboarding_state` column.
    ///
    /// # Errors
    /// Returns the `serde_json` error when the state cannot be serialized.
    pub fn to_column(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Start a fresh walk stamped now, serialized to the JSON stored in
    /// `chat_conversations.onboarding_state`. Convenience for callers (e.g. the
    /// `/pillars` and `/calibrate` handlers) that lack a `chrono`/`serde_json`
    /// dependency.
    ///
    /// The serialization-failure fallback carries the flow. It used to be a
    /// single flow-less literal, which — once `flow` defaults to `Pillars` —
    /// would have turned a calibration start into a pillars walk silently, with
    /// the athlete reading a calibration opener and then being asked about
    /// sleep hygiene.
    #[must_use]
    pub fn start_now_column(flow: GuidedFlow) -> String {
        serde_json::to_string(&Self::start(Timestamp::now().to_rfc3339(), flow)).unwrap_or_else(
            |_| {
                match flow {
                    GuidedFlow::Pillars => r#"{"active":true,"started_at":"","flow":"pillars"}"#,
                    GuidedFlow::Calibration => {
                        r#"{"active":true,"started_at":"","flow":"calibration"}"#
                    }
                    GuidedFlow::Intake => r#"{"active":true,"started_at":"","flow":"intake"}"#,
                    GuidedFlow::Season => r#"{"active":true,"started_at":"","flow":"season"}"#,
                    GuidedFlow::Fortnight => {
                        r#"{"active":true,"started_at":"","flow":"fortnight"}"#
                    }
                }
                .to_owned()
            },
        )
    }

    /// Parse from the stored JSON column. Returns `None` on absent/invalid.
    #[must_use]
    pub fn from_column(raw: Option<&str>) -> Option<Self> {
        raw.and_then(|s| serde_json::from_str::<Self>(s).ok())
            .filter(|s| s.active)
    }
}

/// What to capture next in the onboarding walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageTarget {
    /// The North Star (life motivations) — captured first.
    NorthStar,
    /// A specific health pillar.
    Pillar(Pillar),
}

impl CoverageTarget {
    /// The stable slug recorded in [`OnboardingState::probed`].
    #[must_use]
    pub fn slug(self) -> TopicSlug {
        match self {
            Self::NorthStar => TopicSlug::new("north_star".to_owned()),
            Self::Pillar(p) => TopicSlug::new(p.as_str().to_owned()),
        }
    }

    /// Parse from a ledger slug. `None` for anything that is not a pillars-walk
    /// topic — a calibration or season slug, or a topic from a later build.
    #[must_use]
    pub fn parse(slug: &str) -> Option<Self> {
        if slug == Self::NorthStar.slug().as_str() {
            return Some(Self::NorthStar);
        }
        Pillar::parse(slug).map(Self::Pillar)
    }

    /// Whether this topic may be probed in a shared room.
    ///
    /// The North Star — what the athlete trains *for* — is the kind of thing
    /// a training partner already knows; the pillars each declare their own.
    #[must_use]
    pub const fn visibility(self) -> TopicVisibility {
        match self {
            Self::NorthStar => TopicVisibility::RoomSafe,
            Self::Pillar(p) => p.visibility(),
        }
    }
}

/// Read-time projection of which onboarding topics the user has covered.
///
/// "Covered" means the user has at least one **non-stale** fact in that bucket
/// (any source). Derived purely from the [`Dossier`] — never stored — so it can
/// never drift from the facts.
#[derive(Debug, Clone)]
pub struct CoverageMap {
    /// Whether the North Star is covered.
    pub north_star_covered: bool,
    /// Per-pillar coverage, keyed in canonical order.
    pub pillars: BTreeMap<Pillar, bool>,
}

impl CoverageMap {
    /// Derive coverage from the composed dossier.
    #[must_use]
    pub fn from_dossier(dossier: &Dossier) -> Self {
        let north_star_covered = dossier.north_star.iter().any(|f| !f.stale);
        let mut pillars = BTreeMap::new();
        for pillar in Pillar::ALL {
            let covered = dossier
                .pillars
                .get(&pillar)
                .is_some_and(|facts| facts.iter().any(|f| !f.stale));
            pillars.insert(pillar, covered);
        }
        Self {
            north_star_covered,
            pillars,
        }
    }

    /// Every uncovered topic the audience may hear, North Star first then
    /// pillars in canonical order.
    ///
    /// A room walk EXCLUDES [`TopicVisibility::DmOnly`] topics from the set
    /// rather than skipping them turn by turn: `next_target` returning `None`
    /// is the walk's completion signal, so a merely-skipped topic would keep
    /// the walk alive with nothing left it may ask.
    fn uncovered(&self, audience: WalkAudience) -> Vec<CoverageTarget> {
        let mut out = Vec::with_capacity(1 + Pillar::ALL.len());
        if !self.north_star_covered && Self::audible(CoverageTarget::NorthStar, audience) {
            out.push(CoverageTarget::NorthStar);
        }
        out.extend(
            Pillar::ALL
                .into_iter()
                .filter(|p| !self.pillars.get(p).copied().unwrap_or(false))
                .map(CoverageTarget::Pillar)
                .filter(|t| Self::audible(*t, audience)),
        );
        out
    }

    /// Whether a walk before `audience` may ask `target`.
    fn audible(target: CoverageTarget, audience: WalkAudience) -> bool {
        match audience {
            WalkAudience::Private => true,
            WalkAudience::Room => target.visibility() == TopicVisibility::RoomSafe,
        }
    }

    /// How many of the pillars `audience` may hear are covered, out of how
    /// many it may hear — the count a pillars walk's wrap-up states.
    ///
    /// The North Star is a topic of the walk but not a pillar, so it is not
    /// counted: the wrap-up reads "5 of 6 pillars", never "of 7". A room is told
    /// only about the pillars it may hear, so the count never reveals whether
    /// the athlete answered a DM-only pillar in private.
    #[must_use]
    pub fn audible_progress(&self, audience: WalkAudience) -> (usize, usize) {
        Pillar::ALL
            .into_iter()
            .filter(|pillar| Self::audible(CoverageTarget::Pillar(*pillar), audience))
            .fold((0, 0), |(covered, audible), pillar| {
                let told = self.pillars.get(&pillar).copied().unwrap_or(false);
                (covered + usize::from(told), audible + 1)
            })
    }

    /// How many delivered probes `probed` records for `target`.
    fn attempts(target: CoverageTarget, probed: &[TopicSlug]) -> usize {
        let slug = target.slug();
        probed.iter().filter(|s| **s == slug).count()
    }

    /// The next topic to probe, given the walk's delivered-probe history.
    ///
    /// Uncovered topics are ordered by how many times they have already been
    /// asked, ties broken by canonical order — so the walk sweeps every topic
    /// once before it comes back to one whose answer produced no fact, instead
    /// of stalling on it while extraction lags. A topic that has burned
    /// [`MAX_PROBE_ATTEMPTS`] is skipped for the rest of the walk.
    ///
    /// `None` means the walk is over: every topic the audience may hear is
    /// either covered or out of attempts.
    #[must_use]
    pub fn next_target(
        &self,
        probed: &[TopicSlug],
        audience: WalkAudience,
    ) -> Option<CoverageTarget> {
        self.uncovered(audience)
            .into_iter()
            .filter(|t| Self::attempts(*t, probed) < MAX_PROBE_ATTEMPTS)
            .min_by_key(|t| Self::attempts(*t, probed))
    }

    /// Onboarding is complete once the North Star and all six pillars are
    /// covered (the depth chosen for v1).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.north_star_covered && self.pillars.values().all(|covered| *covered)
    }

    /// Count of covered topics out of the 7 (North Star + 6 pillars), for
    /// progress display.
    #[must_use]
    pub fn covered_count(&self) -> usize {
        usize::from(self.north_star_covered) + self.pillars.values().filter(|c| **c).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Coverage with exactly `told` pillars covered, and the North Star as given.
    fn coverage(north_star_covered: bool, told: &[Pillar]) -> CoverageMap {
        CoverageMap {
            north_star_covered,
            pillars: Pillar::ALL
                .into_iter()
                .map(|pillar| (pillar, told.contains(&pillar)))
                .collect(),
        }
    }

    #[test]
    fn the_north_star_is_not_counted_as_a_pillar() {
        assert_eq!(
            coverage(true, &[]).audible_progress(WalkAudience::Private),
            (0, Pillar::ALL.len())
        );
    }

    #[test]
    fn a_room_count_never_reflects_a_pillar_told_in_private() {
        let dm_only: Vec<Pillar> = Pillar::ALL
            .into_iter()
            .filter(|pillar| pillar.visibility() == TopicVisibility::DmOnly)
            .collect();
        assert!(!dm_only.is_empty(), "the walk has DM-only pillars to hide");
        let told_in_private = coverage(false, &dm_only);

        assert_eq!(
            told_in_private.audible_progress(WalkAudience::Room),
            (0, Pillar::ALL.len() - dm_only.len()),
            "a room hears neither the DM-only pillars nor whether they were told"
        );
        assert_eq!(
            told_in_private.audible_progress(WalkAudience::Private),
            (dm_only.len(), Pillar::ALL.len())
        );
    }

    fn pillars_walk() -> OnboardingState {
        OnboardingState::start("2026-12-01T20:00:00Z".to_owned(), GuidedFlow::Pillars)
    }

    #[test]
    fn a_parked_request_is_kept_once_on_one_line() {
        let state = pillars_walk()
            .with_parked_request("  a plan for\nnext season ")
            .with_parked_request("A plan for next season")
            .with_parked_request(" \n ");
        assert_eq!(
            state.parked,
            ["a plan for next season"],
            "bug: a request is kept flattened, once whatever its case, and a blank one never"
        );
    }

    #[test]
    fn a_parked_request_is_capped() {
        let state = pillars_walk().with_parked_request(&"x".repeat(MAX_PARKED_REQUEST_CHARS * 2));
        assert_eq!(
            state.parked.first().map(|kept| kept.chars().count()),
            Some(MAX_PARKED_REQUEST_CHARS),
            "bug: an over-long request is kept, cut at the cap"
        );
    }

    #[test]
    fn a_walk_keeps_its_first_parked_requests() {
        let state = (0..=MAX_PARKED_REQUESTS).fold(pillars_walk(), |state, i| {
            state.with_parked_request(&format!("request {i}"))
        });
        let kept: Vec<String> = (0..MAX_PARKED_REQUESTS)
            .map(|i| format!("request {i}"))
            .collect();
        assert_eq!(
            state.parked, kept,
            "bug: the walk keeps its first requests and drops the ones past the cap"
        );
    }

    #[test]
    fn a_retired_marker_keeps_what_the_walk_parked() -> Result<(), serde_json::Error> {
        let running = pillars_walk().with_parked_request("a plan for next season");
        let active_column = running.to_column()?;
        assert!(
            OnboardingState::retired_parked(Some(&active_column)).is_empty(),
            "a running walk owes nothing yet"
        );

        let retired = running
            .completed("2026-12-01T20:30:00Z".to_owned())
            .to_column()?;
        assert_eq!(
            OnboardingState::retired_parked(Some(&retired)),
            ["a plan for next season"],
            "bug: retiring the walk dropped what it owes the next turn"
        );
        assert!(
            OnboardingState::retired_parked(None).is_empty(),
            "bug: an absent marker owes the next turn a request"
        );
        Ok(())
    }

    #[test]
    fn a_row_from_before_parking_parses_with_nothing_parked() -> Result<(), serde_json::Error> {
        let state: OnboardingState =
            serde_json::from_str(r#"{"active":true,"started_at":"","flow":"pillars"}"#)?;
        assert!(
            state.parked.is_empty(),
            "bug: a row written before parking reads as having parked something"
        );
        assert!(
            !pillars_walk().to_column()?.contains("parked"),
            "a walk that parked nothing writes no list"
        );
        Ok(())
    }

    #[test]
    fn a_row_from_before_save_confirmations_asks_nothing() -> Result<(), serde_json::Error> {
        let state: OnboardingState =
            serde_json::from_str(r#"{"active":true,"started_at":"","flow":"calibration"}"#)?;
        assert_eq!(
            state.save_confirmation_asked_on, None,
            "bug: a row written before the field reads as having asked to stop the walk"
        );
        assert!(
            !pillars_walk()
                .to_column()?
                .contains("save_confirmation_asked_on"),
            "a walk that asked nothing writes no field"
        );
        Ok(())
    }

    #[test]
    fn a_save_confirmation_survives_the_column_until_cleared() -> Result<(), serde_json::Error> {
        let asked = pillars_walk()
            .with_parked_request("a look at Saturday's ride")
            .with_save_confirmation_asked("message-1".to_owned());
        let column = asked.to_column()?;
        let read = OnboardingState::from_column(Some(&column));
        assert_eq!(
            read.as_ref()
                .and_then(|state| state.save_confirmation_asked_on.as_deref()),
            Some("message-1"),
            "bug: the message the confirmation was asked on is lost on the round trip"
        );
        assert_eq!(
            read.map(|state| state.parked),
            Some(vec!["a look at Saturday's ride".to_owned()]),
            "bug: asking to stop the walk dropped what it parked"
        );
        assert_eq!(
            asked.without_save_confirmation().save_confirmation_asked_on,
            None,
            "bug: the turn after the ask still reads as having asked"
        );
        Ok(())
    }

    #[test]
    fn a_marker_retired_before_walk_ends_were_recorded_reads_as_completed() {
        let retired = r#"{"active":false,"started_at":"","flow":"calibration","completed_at":"2026-12-01T20:30:00Z"}"#;
        assert_eq!(
            OnboardingState::retired_end(Some(retired)),
            Some(WalkEnd::Completed),
            "bug: a marker written before the field reads as a walk the athlete stopped"
        );
    }

    #[test]
    fn a_walk_stopped_for_a_plan_save_keeps_its_end_on_the_retired_marker(
    ) -> Result<(), serde_json::Error> {
        let running = pillars_walk().with_parked_request("a look at Saturday's ride");
        let completed = running
            .clone()
            .completed("2026-12-01T20:30:00Z".to_owned())
            .to_column()?;
        assert!(
            !completed.contains("\"end\""),
            "a walk that ran out of questions writes no end, got: {completed}"
        );
        assert_eq!(
            OnboardingState::retired_end(Some(&completed)),
            Some(WalkEnd::Completed),
            "bug: a walk that ran out of questions reads as one the athlete stopped, got: \
             {completed}"
        );

        let stopped = running
            .completed("2026-12-01T20:30:00Z".to_owned())
            .with_end(WalkEnd::StoppedForPlanSave)
            .to_column()?;
        assert_eq!(
            OnboardingState::retired_end(Some(&stopped)),
            Some(WalkEnd::StoppedForPlanSave),
            "bug: the retired marker lost that the athlete stopped the walk, got: {stopped}"
        );
        assert_eq!(
            OnboardingState::retired_parked(Some(&stopped)),
            ["a look at Saturday's ride"],
            "bug: stopping the walk dropped what it parked"
        );
        assert_eq!(
            OnboardingState::retired_end(Some(&pillars_walk().to_column()?)),
            None,
            "a running walk has not ended"
        );
        Ok(())
    }
}
