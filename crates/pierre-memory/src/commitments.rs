// ABOUTME: Commitment — a countable, time-boxed promise the athlete made and the agent confirmed
// ABOUTME: Swept against real activity data at window close, then reported back to the athlete
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::transport::TransportPolicy;
use serde::{Deserialize, Serialize};

/// Smallest target a commitment may carry. A zero-session promise is not a
/// promise, and it would make the met/missed comparison vacuous.
pub const MIN_TARGET_SESSIONS: u32 = 1;

/// Largest target a commitment may carry. Above this the athlete is describing
/// a training plan, which is a different entity with its own weekly structure.
pub const MAX_TARGET_SESSIONS: u32 = 30;

/// Longest observation window, in days. Matches the pending-advice ceiling: a
/// promise the athlete cannot hold in their head is not one the sweep should
/// hold either.
pub const MAX_WINDOW_DAYS: i64 = 30;

/// Upper bound on the stored restatement of the promise.
///
/// The statement reaches the agent's own system prompt and nothing else — the
/// verdict message the athlete receives is composed only from counts, dates and
/// the sanitized sport slug. Bounding it keeps a long paste from displacing the
/// prompt around it.
pub const MAX_STATEMENT_LEN: usize = 200;

/// Lifecycle state of a [`Commitment`].
///
/// The sweep and the report are deliberately separate transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentStatus {
    /// Recorded and waiting for its window to close.
    Open,
    /// Window closed, counted against real activity data, outcome recorded.
    /// Awaiting delivery back to the athlete.
    Labeled,
    /// The verdict reached the athlete.
    Reported,
    /// Closed without a usable verdict — the data never caught up, or the
    /// verdict went stale before a delivery route opened.
    Expired,
    /// Retracted by the athlete through the agent.
    Cancelled,
}

impl CommitmentStatus {
    /// Stable string identifier for DB serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Labeled => "labeled",
            Self::Reported => "reported",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse from the DB string form. Returns `None` on unknown values so the
    /// repository layer surfaces a clear error rather than silently mis-typing.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(Self::Open),
            "labeled" => Some(Self::Labeled),
            "reported" => Some(Self::Reported),
            "expired" => Some(Self::Expired),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// What the sweep concluded when it counted the athlete's activities.
///
/// `Partial` exists because two of three is the most common real result and the
/// most coachable one. Folding it into either neighbour throws away the only
/// signal worth a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitmentOutcome {
    /// Completed at least the promised number of matching sessions.
    Met,
    /// Completed some but not all of them.
    Partial,
    /// Completed none of them.
    Missed,
}

impl CommitmentOutcome {
    /// Stable string identifier for DB serialization and notify events.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Met => "met",
            Self::Partial => "partial",
            Self::Missed => "missed",
        }
    }

    /// Parse from the DB string form. Returns `None` on unknown values.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "met" => Some(Self::Met),
            "partial" => Some(Self::Partial),
            "missed" => Some(Self::Missed),
            _ => None,
        }
    }
}

/// A countable, time-boxed promise the athlete made and the agent confirmed.
///
/// Boundary versus the sibling agent-memory surfaces: a
/// [`crate::training_plans::TrainingPlan`] is an agent-authored prescription the
/// athlete did not necessarily agree to; a [`crate::playbooks::Playbook`] is a learned
/// trigger-to-intervention pattern with no owner and no due date. A commitment
/// is the athlete's own, it carries a number and a window, and it is the only
/// one of the four that gets counted against what actually happened.
///
/// It is never inferred. Post-hoc extraction from a turn cannot tell an
/// athlete's "I'll run three times" from a bare "ok" to the agent's suggestion,
/// and the difference is the whole entity — so the row is written by an
/// explicit agent tool call after the athlete has agreed to a specific count
/// and a specific window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commitment {
    /// Stable identifier.
    pub id: String,
    /// Tenant that owns the commitment.
    ///
    /// This is the *tool* tenant — the one the athlete's activity and health
    /// data lives under — because the sweep has to read that data to count.
    /// It differs from the conversation tenant on group channels.
    pub tenant_id: String,
    /// Athlete who made the promise.
    pub user_id: String,
    /// Agent that took the promise, when the turn had one.
    pub agent_id: Option<String>,
    /// Pierre conversation the promise was made in.
    ///
    /// The reporter reads it for one thing: when the messaging session that
    /// owns this conversation is a group's chat, the verdict is answered in
    /// that chat (carnet#1951). Every other verdict goes where every
    /// routine's message goes, whatever conversation the promise was made in.
    /// Storing a channel slug alongside it would be duplicated state that
    /// cannot route on its own.
    pub conversation_id: Option<String>,
    /// The promise as the agent restated it, bounded to [`MAX_STATEMENT_LEN`].
    ///
    /// Reaches the agent's own system prompt only. The verdict the athlete
    /// receives is built from the counts and the sport slug, never from this
    /// field — an activity titled with an injection payload can move a number,
    /// it can never author a sentence the athlete reads.
    pub statement: String,
    /// Sport slug the activity must match, or `None` to count any sport.
    pub sport: Option<String>,
    /// How many matching sessions were promised.
    pub target_sessions: u32,
    /// Start of the observation window.
    pub window_start: Timestamp,
    /// End of the observation window — the athlete's local end-of-day for the
    /// due date, resolved to a UTC instant once at creation. "This week" is a
    /// civil-calendar claim, so it is settled in the athlete's timezone rather
    /// than re-derived in UTC at sweep time.
    pub window_end: Timestamp,
    /// Current lifecycle state.
    pub status: CommitmentStatus,
    /// What the sweep concluded, once it has run.
    pub outcome: Option<CommitmentOutcome>,
    /// How many matching sessions were actually counted, once swept.
    pub completed_sessions: Option<u32>,
    /// When the sweep counted this commitment.
    pub swept_at: Option<Timestamp>,
    /// When the verdict reached the athlete.
    pub reported_at: Option<Timestamp>,
    /// When the commitment was recorded.
    pub created_at: Timestamp,
    /// When the row was last touched.
    pub updated_at: Timestamp,
    /// Where this commitment may be served (carnet#769): first-party-only when
    /// the turn that recorded it, or the sessions its verdict counted, were.
    /// Rows written before the stamp read as unstamped.
    #[serde(default, skip_serializing)]
    pub transport_policy: TransportPolicy,
    /// The AI-consent keys of the provider data the turn that recorded it, and
    /// the sessions its verdict counted, were drawn from (carnet#1157): once
    /// the athlete withdraws one, no prompt reads the commitment. Empty for
    /// commitments written before the column.
    #[serde(default, skip_serializing)]
    pub ai_consent_sources: Vec<String>,
}

impl Commitment {
    /// Observation window length in whole days, floored at 1.
    ///
    /// Reported on the creation notify event so a tenant whose athletes only
    /// ever promise same-day work is visible as such.
    #[must_use]
    pub fn window_days(&self) -> i64 {
        (self.window_end - self.window_start).num_days().max(1)
    }
}
