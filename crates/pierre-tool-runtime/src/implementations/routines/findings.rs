// ABOUTME: get_routine_findings: what a person's routines did since a time they give, and for a human coach whom the brief listed
// ABOUTME: Serves what the stored rows say and no more; athletes the caller's AI tool may not see are one number, never a cause

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # What the routines did (carnet#1794)
//!
//! [`GetRoutineFindingsTool`] answers a model its owner connected from
//! outside Dravr, on its own schedule: each run of the routines
//! [`list_routines`](super::ListRoutinesTool) shows, since a time the caller
//! gives, and whether it posted. For a human coach it adds the athletes their
//! morning brief listed and the reason for each.
//!
//! 1. **The window is the caller's.** `since` defaults to the last 24 hours
//!    and reaches back 7 days at most ([`Window`]). Dravr keeps nothing about
//!    the call: no cursor, no "last read". The result echoes `since` and
//!    `until`, and the caller passes `until` back.
//! 2. **A finding is what a stored row says.** A run row says a routine ran
//!    and how it ended; a brief's item row says which athlete it listed and
//!    for which reason. No figure and no reply text is stored against a run,
//!    so none is served, and the result says so (`evidence: not_stored`). The
//!    reply itself stays in Dravr.
//! 3. **An athlete is named only if all of this holds at the call**, not
//!    when the brief fired: they are a live member of a group the caller
//!    coaches, they share with the coach and allowed AI tools, their data is
//!    not kept inside Dravr by a service's terms, the coach-read gate lets
//!    the read through, and the reason is one this surface serves
//!    ([`what_it_means`]). For an athlete with a source whose terms keep its
//!    data inside Dravr (a service they connected, or one a session of
//!    theirs was relayed from), only a reason that comes from Dravr's own
//!    records is served ([`from_dravr_records_alone`]): a reason computed
//!    from their training may rest on that source. And a reason that speaks
//!    of their plan is not served while that plan is one an outside client
//!    is never shown ([`speaks_of_the_plan`]). The rule applies whoever
//!    calls: the tool exists for an AI tool outside Dravr.
//!    What is held back about an athlete is what was held when the brief
//!    listed them, where the row says, or what is held at the call: either
//!    one withholds ([`held_for`]). A service disconnected since, or a plan
//!    replaced since, does not release a finding stored before.
//!    The reasons of a row are read in the brief's own order, the listed
//!    one then those stored beside it, and only the servable ones count
//!    ([`reasons_read`]). An athlete whose training is held back is served
//!    every one of them: a reason the brief ranks below the training ones
//!    is then served on each morning it was open, whatever else was. Anyone
//!    else is served the first: the reason they were listed for, or, when
//!    that one is never served here or their plan is held, the next one
//!    stored beside it, so that an athlete does not drop out of the
//!    findings on the morning an unusual break opened. A row written before
//!    the other open reasons were stored holds the listed one alone, so for
//!    up to 7 days after that change a window can still show the older
//!    pattern.
//! 4. **Everyone else is one number** ([`left_out`]): never who, never why.
//!    It is present for every human coach, zero included.
//! 5. **Each athlete named is told.** The read goes on their own record
//!    under this tool's name before anything of theirs is served
//!    ([`gate_page_reads`]); an athlete who is left out is never recorded as
//!    read.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::iter;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_barrage::Stream;
use dravr_tronc::dates::{Elapsed, Timestamp};
use dravr_tronc::mcp::schema::{Tool, ToolResponse};
use dravr_tronc::mcp::tool::{McpTool, ToolCapabilities, ToolContext};
use pierre_core::ai_policy::ProviderTerms;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{CarriedRead, LeftOut, Routine, RoutineScope};
use pierre_database::repositories::{ListedAthlete, RunWithItems};
use pierre_mcp_schema::PropertySchema;
use pierre_providers::ai_scope;
use pierre_services::coach_attention::AttentionKind;
use pierre_services::coach_roster::{
    gather_roster, has_kept_source, order_roster, plan_stays_in_dravr, roster_access, RosterAccess,
    RosterMember,
};
use pierre_services::user_routines;
use pierre_tools_core::ToolResult;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use tracing::warn;
use uuid::Uuid;

use super::{
    asks_to_create_or_reword, outside_outcome, owner_of, set_up_in_dravr, AboutView, OutsideOutcome,
};
use crate::annotations::{annotations, Effect, Reach};
use crate::coach_roster::gate_page_reads;
use crate::context::ToolExecutionContext;
use crate::conversions::{
    answers_with, object_schema, ok_typed, tool_definition, tool_result_to_response,
};
use crate::group_fitness::TRAINING_LOAD_LOOKBACK_DAYS;
use crate::runtime::ToolRuntime;
use crate::tool_data::ToolData;

/// The tool's name, as a read of an athlete is recorded under.
const TOOL_NAME: &str = "get_routine_findings";

/// How far back a call reads when it gives no `since`.
const DEFAULT_WINDOW_HOURS: i64 = 24;

/// The furthest back a call may read.
const MAX_WINDOW_DAYS: i64 = 7;

/// Most runs one call returns, newest first.
const MAX_RUNS: usize = 50;

/// Most findings one call returns, newest first.
const MAX_FINDINGS: usize = 200;

/// The window a call reads: after `since`, up to `until`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    /// Runs after this instant are read.
    since: Timestamp,
    /// When the call was answered: the next call's `since`.
    until: Timestamp,
    /// The caller asked for further back than is served.
    clamped: bool,
}

impl Window {
    /// The window a call made at `now` reads, given the `since` it asked
    /// for: the last day when it asked for none, and never more than a week.
    /// A `since` in the future is kept: nothing ran after it.
    fn of(asked: Option<Timestamp>, now: Timestamp) -> Self {
        let floor = now - Elapsed::days(MAX_WINDOW_DAYS);
        let (since, clamped) = match asked {
            None => (now - Elapsed::hours(DEFAULT_WINDOW_HOURS), false),
            Some(asked) if asked < floor => (floor, true),
            Some(asked) => (asked, false),
        };
        Self {
            since,
            until: now,
            clamped,
        }
    }
}

/// What a finding of `kind` means, in one fixed sentence with no figure in
/// it; `None` for a reason this surface never serves.
///
/// An athlete who stopped sharing is not a finding to relay about them, and
/// an unusual break is scored from a pattern the athlete agreed their human
/// coach may see, not an AI tool outside Dravr: both fall in the count.
const fn what_it_means(kind: AttentionKind) -> Option<&'static str> {
    match kind {
        AttentionKind::NothingReceived => Some("No session has reached Dravr for several days."),
        AttentionKind::DeepFatigueStreak => {
            Some("Form has sat in the deep-fatigue band on consecutive mornings.")
        }
        AttentionKind::PlannedSessionsMissed => {
            Some("No matching activity on planned days in a row.")
        }
        AttentionKind::PlanEnded => Some("Their plan ended and nothing follows it."),
        AttentionKind::NewMemberNoPlan => Some("A new member of the group has no plan."),
        AttentionKind::PlanDraftWaiting => {
            Some("A draft of their plan is waiting to be published.")
        }
        AttentionKind::ProviderReconnect => {
            Some("A source they connected stopped working and needs reconnecting.")
        }
        AttentionKind::UnverifiedFigure => {
            Some("A reply from Dravr in the group cited a figure nothing in their data matches.")
        }
        AttentionKind::ConsentRevoked | AttentionKind::UnusualBreak => None,
    }
}

/// Whether a reason of `kind` is raised from Dravr's own records alone: the
/// plan, a draft of it, a membership. Nothing a service the athlete connected
/// supplied is read to raise it.
///
/// It decides what is served about an athlete with a service whose terms
/// keep its data inside Dravr. A reason raised from sessions, load, a
/// calendar or a connection's state may rest on that service. So may an
/// unmatched figure: the check compares a reply with the athlete's data, and
/// the reply was written from it. Every kind is named, so a new one is
/// decided here before it compiles.
const fn from_dravr_records_alone(kind: AttentionKind) -> bool {
    match kind {
        AttentionKind::PlanEnded
        | AttentionKind::NewMemberNoPlan
        | AttentionKind::PlanDraftWaiting => true,
        AttentionKind::NothingReceived
        | AttentionKind::DeepFatigueStreak
        | AttentionKind::PlannedSessionsMissed
        | AttentionKind::ProviderReconnect
        | AttentionKind::UnverifiedFigure
        | AttentionKind::UnusualBreak
        | AttentionKind::ConsentRevoked => false,
    }
}

/// Whether a reason of `kind` says something of the athlete's plan: that it
/// ended, or that there is none.
///
/// A plan built from data that stays inside Dravr is never described to an
/// outside client, and neither is a reason that describes it or tells that
/// it is there. A coach's own draft is the coach's, and is not the plan.
/// Every kind is named, so a new one is decided here before it compiles.
const fn speaks_of_the_plan(kind: AttentionKind) -> bool {
    match kind {
        AttentionKind::PlanEnded | AttentionKind::NewMemberNoPlan => true,
        AttentionKind::PlanDraftWaiting
        | AttentionKind::NothingReceived
        | AttentionKind::DeepFatigueStreak
        | AttentionKind::PlannedSessionsMissed
        | AttentionKind::ProviderReconnect
        | AttentionKind::UnverifiedFigure
        | AttentionKind::UnusualBreak
        | AttentionKind::ConsentRevoked => false,
    }
}

/// What is held back about one athlete, beyond the reasons no one is served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Held {
    /// Some of their training comes from a source whose terms keep its data
    /// inside Dravr: nothing computed from training is served.
    training: bool,
    /// Their plan is one an outside client is never shown: nothing that
    /// speaks of it is served.
    plan: bool,
}

/// The athletes a call holds something back about.
#[derive(Debug, Default)]
struct HeldBack {
    /// Those with a source whose terms keep its data inside Dravr.
    training: BTreeSet<Uuid>,
    /// Those whose plan an outside client is never shown.
    plan: BTreeSet<Uuid>,
}

impl HeldBack {
    /// What is held back about `athlete`.
    fn about(&self, athlete: Uuid) -> Held {
        Held {
            training: self.training.contains(&athlete),
            plan: self.plan.contains(&athlete),
        }
    }
}

/// The attention reason a stored spelling names; `None` for one this binary
/// does not know.
fn known_reason(stored: &str) -> Option<AttentionKind> {
    serde_json::from_value(Value::String(stored.to_owned())).ok()
}

/// What a stored reason means here, given what is `held` back about its
/// athlete.
///
/// `None` for a reason this surface never serves, for one computed from
/// training when that is held back, for one that speaks of the plan when
/// that is, and for a spelling this binary does not know.
fn served_reason(stored: &str, held: Held) -> Option<&'static str> {
    known_reason(stored)
        .filter(|kind| !held.training || from_dravr_records_alone(*kind))
        .filter(|kind| !held.plan || !speaks_of_the_plan(*kind))
        .and_then(what_it_means)
}

/// Athletes these findings do not cover, as one number: never a cause.
///
/// `not_shown_now` are the roster's athletes the caller's AI tool is not
/// shown now (they do not share, or did not allow AI tools). `newest` is the
/// newest roster run in the window: the athletes it could not read or check
/// that morning. Its own count of athletes who do not share is left out of
/// the sum, since they are already among `not_shown_now`. `withheld_now` are
/// the athletes with a stored finding that is not served now.
///
/// One athlete may be counted twice, so the number is an upper bound, which
/// never understates a missing signal.
fn left_out(not_shown_now: usize, newest: Option<&LeftOut>, withheld_now: usize) -> u32 {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let that_morning = newest.map_or(0, |counts| {
        counts.unreadable.saturating_add(counts.missed_unchecked())
    });
    count(not_shown_now)
        .saturating_add(that_morning)
        .saturating_add(count(withheld_now))
}

/// What a human coach's model reads beside a count above zero.
fn left_out_note(left_out: u32) -> String {
    if left_out == 1 {
        "Up to 1 athlete is not covered by these findings. Never infer who they are, or why."
            .to_owned()
    } else {
        format!(
            "Up to {left_out} athletes are not covered by these findings. Never infer who they \
             are, or why."
        )
    }
}

/// Whether what a run found is kept with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    /// The figures behind a finding are not stored with it, so this answer
    /// carries none.
    NotStored,
}

/// One run of a routine.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RoutineRunView {
    /// The routine that ran, as `list_routines` names it.
    pub routine_id: String,
    /// `check_in`, `morning_brief` or `custom`.
    pub kind: String,
    /// What the person calls it; absent for a built-in.
    pub title: Option<String>,
    /// Whom it is about. Never who.
    pub about: AboutView,
    /// When it ran (RFC 3339).
    pub ran_at: String,
    /// What it did. `posted` means the reply is in the person's Dravr
    /// conversation; it is not served here.
    pub outcome: OutsideOutcome,
}

/// One athlete a human coach's morning brief listed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RoutineFinding {
    /// The routine whose run listed them.
    pub routine_id: String,
    /// The athlete's roster name: what the other tools take as `athlete`.
    pub athlete: String,
    /// Why they were listed, as a stable code.
    pub reason: String,
    /// What the code means. It carries no figure.
    pub what: String,
    /// When they were listed (RFC 3339).
    pub listed_at: String,
    /// Their human coach has since marked them Handled or opened them in Dravr.
    pub handled: bool,
}

/// What `get_routine_findings` answers with.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RoutineFindingsResult {
    /// The start of the window read (RFC 3339): runs after it.
    pub since: String,
    /// When this was answered (RFC 3339): pass it as the next `since`.
    pub until: String,
    /// True when the call asked for further back than 7 days.
    pub clamped: bool,
    /// The runs in the window, newest first.
    pub runs: Vec<RoutineRunView>,
    /// For a human coach: the athletes their morning brief listed, newest
    /// first. Absent for anyone else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub findings: Option<Vec<RoutineFinding>>,
    /// For a human coach: how many athletes these findings do not cover, at
    /// most, without who or why. Absent for anyone else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_out: Option<u32>,
    /// An explanation of `left_out`; present when it is above zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The figures behind a run or a finding are not stored with it.
    pub evidence: Evidence,
    /// True when the window held more runs or findings than one call
    /// returns.
    pub truncated: bool,
}

/// One run in the window, with the routine it belongs to.
struct WindowRun<'listed> {
    routine: &'listed Routine,
    read: RunWithItems,
}

/// What a human coach is told beside their runs.
struct RosterPart {
    findings: Vec<RoutineFinding>,
    left_out: u32,
    truncated: bool,
}

/// The `since` a call asked for; `None` when it asked for none.
fn asked_since(args: &Value) -> AppResult<Option<Timestamp>> {
    match args.get("since") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(given)) => Timestamp::parse_from_rfc3339(given.trim())
            .map(Some)
            .map_err(|_| {
                AppError::invalid_input(
                    "`since` must be an RFC 3339 instant, for example 2026-12-01T07:00:00Z",
                )
            }),
        Some(_) => Err(AppError::invalid_input(
            "`since` must be an RFC 3339 instant given as text",
        )),
    }
}

/// The runs in `window` of every routine in `routines`, newest first, cut at
/// [`MAX_RUNS`]; and whether any were cut.
async fn window_runs<'listed>(
    context: &ToolExecutionContext,
    routines: &'listed [Routine],
    window: Window,
) -> AppResult<(Vec<WindowRun<'listed>>, bool)> {
    let repos = context.resources.repos();
    let per_routine = u32::try_from(MAX_RUNS + 1).unwrap_or(u32::MAX);
    let mut runs = Vec::new();
    for routine in routines {
        let read = repos
            .routine_runs
            .runs_since(routine.tenant_id, routine.id, window.since, per_routine)
            .await?;
        runs.extend(read.into_iter().map(|read| WindowRun { routine, read }));
    }
    runs.sort_by_key(|run| Reverse(run.read.run.ran_at));
    let truncated = runs.len() > MAX_RUNS;
    runs.truncate(MAX_RUNS);
    Ok((runs, truncated))
}

/// The reasons of `item` that are served about its athlete, given what is
/// `held` back about them, in the brief's own order: the one it listed them
/// for, then those stored beside it.
///
/// An athlete whose training is held back is served every servable one, so
/// that whether a reason was open does not depend on a training reason that
/// ranked above it. Anyone else is served the first servable one alone: the
/// listed reason, or the next when the listed one is never served here (an
/// unusual break) or speaks of a plan that is held. Without that, an athlete
/// would leave the findings on exactly the morning such a reason opened.
fn reasons_read(item: &ListedAthlete, held: Held) -> impl Iterator<Item = &str> {
    let served = if held.training { usize::MAX } else { 1 };
    iter::once(&item.reason)
        .chain(&item.also_open)
        .map(String::as_str)
        .filter(move |reason| served_reason(reason, held).is_some())
        .take(served)
}

/// What is held back about the athlete of `item`: what was when the brief
/// listed them, where the row says, or what is `now`. Either one withholds,
/// so nothing is served that either moment would hold back.
fn held_for(item: &ListedAthlete, now: &HeldBack) -> Held {
    let now = now.about(item.athlete_user_id);
    let then = item.held;
    Held {
        training: now.training || then.is_some_and(|held| held.training),
        plan: now.plan || then.is_some_and(|held| held.plan),
    }
}

/// The athletes `runs` listed for a reason this surface serves about them,
/// and every athlete they listed at all.
fn listed_athletes(runs: &[WindowRun<'_>], held: &HeldBack) -> (BTreeSet<Uuid>, BTreeSet<Uuid>) {
    let mut served = BTreeSet::new();
    let mut all = BTreeSet::new();
    let items = runs.iter().flat_map(|run| run.read.items.iter());
    for item in items {
        if known_reason(&item.reason).is_none() {
            warn!(
                reason = %item.reason,
                "a stored attention reason is not known to this binary: not served"
            );
        }
        all.insert(item.athlete_user_id);
        if reasons_read(item, held_for(item, held)).next().is_some() {
            served.insert(item.athlete_user_id);
        }
    }
    (served, all)
}

/// The findings of `runs` about the athletes in `names`, newest first, cut
/// at [`MAX_FINDINGS`]; and whether any were cut.
///
/// An athlete who is not in `names` has no entry, and no entry carries a
/// reason this surface does not serve about that athlete.
fn named_findings(
    runs: &[WindowRun<'_>],
    names: &HashMap<Uuid, String>,
    held: &HeldBack,
) -> (Vec<RoutineFinding>, bool) {
    let mut findings: Vec<(Timestamp, RoutineFinding)> = Vec::new();
    for run in runs {
        let routine_id = run.routine.id.to_string();
        for item in &run.read.items {
            let Some(name) = names.get(&item.athlete_user_id) else {
                continue;
            };
            let about = held_for(item, held);
            let served = reasons_read(item, about).filter_map(|reason| {
                let what = served_reason(reason, about)?;
                Some((
                    item.listed_at,
                    RoutineFinding {
                        routine_id: routine_id.clone(),
                        athlete: name.clone(),
                        reason: reason.to_owned(),
                        what: what.to_owned(),
                        listed_at: item.listed_at.to_rfc3339(),
                        handled: item.acted,
                    },
                ))
            });
            findings.extend(served);
        }
    }
    findings.sort_by(|(listed, finding), (other_listed, other)| {
        other_listed
            .cmp(listed)
            .then_with(|| finding.athlete.cmp(&other.athlete))
    });
    let truncated = findings.len() > MAX_FINDINGS;
    findings.truncate(MAX_FINDINGS);
    let findings: Vec<RoutineFinding> = findings.into_iter().map(|(_, finding)| finding).collect();
    (findings, truncated)
}

/// Whether an item of `runs` holds, for `athlete`, a reason that speaks of
/// their plan: the listed one or one stored beside it.
fn listed_for_the_plan(runs: &[WindowRun<'_>], athlete: Uuid) -> bool {
    runs.iter()
        .flat_map(|run| run.read.items.iter())
        .filter(|item| item.athlete_user_id == athlete)
        .flat_map(|item| iter::once(&item.reason).chain(&item.also_open))
        .any(|reason| known_reason(reason).is_some_and(speaks_of_the_plan))
}

/// What is held back about the athletes of `members` that `runs` listed.
///
/// Training is held back for an athlete with a source whose terms keep its
/// data inside Dravr, read over the window the brief's own training reasons
/// are computed from. The plan is held back for one whose live plan stays
/// in Dravr. Both are as they stand at the call, asked before the coach-read
/// gate so that an athlete they hold back is never recorded as read; what
/// stood when the brief ran is on the row ([`held_for`]).
async fn held_back(
    context: &ToolExecutionContext,
    terms: &dyn ProviderTerms,
    members: &[RosterMember],
    runs: &[WindowRun<'_>],
) -> AppResult<HeldBack> {
    let repos = context.resources.repos();
    // The brief that listed them read the days before it ran, not before
    // this call: the window opens that far before the oldest run with items.
    let oldest_listing = runs
        .iter()
        .filter(|run| !run.read.items.is_empty())
        .map(|run| run.read.run.ran_at)
        .min()
        .unwrap_or_else(Timestamp::now);
    let since = oldest_listing - Elapsed::days(TRAINING_LOAD_LOOKBACK_DAYS);
    let listed: BTreeSet<Uuid> = runs
        .iter()
        .flat_map(|run| run.read.items.iter())
        .map(|item| item.athlete_user_id)
        .collect();
    let mut held = HeldBack::default();
    for member in members {
        if !listed.contains(&member.user_id) {
            continue;
        }
        if has_kept_source(repos, terms, member, since).await? {
            held.training.insert(member.user_id);
        }
        if listed_for_the_plan(runs, member.user_id) && plan_stays_in_dravr(repos, member).await? {
            held.plan.insert(member.user_id);
        }
    }
    Ok(held)
}

/// What a human coach who reads the roster of `groups` is told beside
/// `runs`: the athletes named, and the one count for everyone else.
async fn roster_part(
    context: &ToolExecutionContext,
    groups: &[CoachingGroup],
    runs: &[WindowRun<'_>],
) -> AppResult<RosterPart> {
    let repos = context.resources.repos();
    let coach = context.user_id;
    let gathered = gather_roster(repos, coach, groups).await?;
    // Who the caller's AI tool is shown, before anyone is ordered, gated or
    // recorded as read.
    let (shown, not_shown_now) = gathered.included_by_coach_assistant();
    let terms = context.resources.provider_registry();
    let outside: &dyn ProviderTerms = terms.as_ref();
    // Decided now, for the athletes these runs listed, before any reason of
    // theirs is read as servable.
    let held = held_back(context, outside, &shown.members, runs).await?;
    let (served, listed) = listed_athletes(runs, &held);
    // An athlete with a stored item who is no longer shown is already in
    // `not_shown_now`, and one who left the roster is in no count: the
    // roster itself shows who is on it.
    let (candidates, without_served_reason): (Vec<_>, Vec<_>) = shown
        .members
        .into_iter()
        .filter(|member| listed.contains(&member.user_id))
        .partition(|member| served.contains(&member.user_id));
    let ordered = order_roster(repos, candidates, Some(outside)).await?;
    let asked = ordered.len();
    let gated = gate_page_reads(repos, coach, ordered, TOOL_NAME).await?;
    let mut names: HashMap<Uuid, String> = HashMap::new();
    for (member, _) in gated.readable {
        if let Some(group) = member.member.shared_via {
            // What this connection may now restate (carnet#1174).
            ai_scope::note_member_read(CarriedRead::coach(member.member.user_id, group, coach));
        }
        names.insert(member.member.user_id, member.name);
    }
    let withheld_now = without_served_reason.len() + asked.saturating_sub(names.len());
    let (findings, truncated) = named_findings(runs, &names, &held);

    // The newest run about the roster in the window: `runs` is newest first.
    let newest = runs
        .iter()
        .find(|run| run.routine.scope == RoutineScope::Roster)
        .map(|run| &run.read.run.left_out);
    Ok(RosterPart {
        findings,
        left_out: left_out(not_shown_now, newest, withheld_now),
        truncated,
    })
}

/// What the caller's routines did since `args` ask.
///
/// Built and boxed in a frame of its own, as the roster overview is: a debug
/// build lays a future out on the stack of the frame that builds it.
fn routine_findings(
    context: ToolExecutionContext,
    args: Value,
) -> Pin<Box<dyn Future<Output = AppResult<ToolResult>> + Send>> {
    Box::pin(async move {
        if asks_to_create_or_reword(&args) {
            return set_up_in_dravr(&context).await;
        }
        let window = Window::of(asked_since(&args)?, Timestamp::now());
        let repos = context.resources.repos();
        let owner = owner_of(&context).await?;
        let routines: Vec<Routine> = user_routines::listed(repos, owner)
            .await?
            .into_iter()
            .map(|listed| listed.routine)
            .filter(|routine| {
                routine.kind.served_outside() && AboutView::of(routine.scope).is_some()
            })
            .collect();
        let (runs, runs_cut) = window_runs(&context, &routines, window).await?;
        let roster = match roster_access(repos, context.user_id).await? {
            RosterAccess::Granted(groups) => Some(roster_part(&context, &groups, &runs).await?),
            RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach => None,
        };
        let shown_runs: Vec<RoutineRunView> = runs
            .iter()
            .filter_map(|run| {
                Some(RoutineRunView {
                    routine_id: run.routine.id.to_string(),
                    kind: run.routine.kind.as_str().to_owned(),
                    title: run
                        .routine
                        .custom
                        .as_ref()
                        .map(|custom| custom.title.clone()),
                    about: AboutView::of(run.routine.scope)?,
                    ran_at: run.read.run.ran_at.to_rfc3339(),
                    outcome: outside_outcome(run.read.run.outcome),
                })
            })
            .collect();
        let findings_cut = roster.as_ref().is_some_and(|part| part.truncated);
        let left_out = roster.as_ref().map(|part| part.left_out);
        ok_typed(
            TOOL_NAME,
            RoutineFindingsResult {
                since: window.since.to_rfc3339(),
                until: window.until.to_rfc3339(),
                clamped: window.clamped,
                runs: shown_runs,
                note: left_out.filter(|n| *n > 0).map(left_out_note),
                left_out,
                findings: roster.map(|part| part.findings),
                evidence: Evidence::NotStored,
                truncated: runs_cut || findings_cut,
            },
        )
    })
}

/// Reads what the caller's routines did since a time the caller gives.
#[derive(Debug)]
pub struct GetRoutineFindingsTool;

#[async_trait]
impl McpTool<dyn ToolRuntime> for GetRoutineFindingsTool {
    fn definition(&self) -> Tool {
        let mut properties = HashMap::new();
        properties.insert(
            "since".to_owned(),
            PropertySchema {
                property_type: "string".to_owned(),
                description: Some(
                    "Runs after this RFC 3339 instant, for example 2026-12-01T07:00:00Z; \
                     default the last 24 hours, at most 7 days back."
                        .to_owned(),
                ),
                ..Default::default()
            },
        );
        let schema = object_schema(properties, None);
        answers_with::<RoutineFindingsResult>(tool_definition(
            "get_routine_findings",
            "What this person's routines did since `since` (default the last 24 hours, at \
             most 7 days): each run and whether it posted in Dravr and, for a human coach, the \
             athletes their morning brief listed and the reason. Dravr keeps no cursor; a \
             reply's `until` is the `since` value that continues from where that read ended. A \
             finding carries the reason, not the figures. `left_out` counts athletes not \
             covered, without naming them or the reason.",
            schema,
            annotations("Get routine findings", Effect::ReadOnly, Reach::Internal),
        ))
    }

    fn capabilities(&self) -> ToolCapabilities {
        ToolCapabilities::REQUIRES_AUTH
            | ToolCapabilities::REQUIRES_TENANT
            | ToolCapabilities::READS_DATA
    }

    async fn execute(
        &self,
        state: &Arc<dyn ToolRuntime>,
        ctx: &ToolContext,
        args: Value,
    ) -> ToolResponse {
        let context = ToolExecutionContext::from_tronc(state, ctx);
        tool_result_to_response(routine_findings(context, args).await)
    }
}

// Findings are derived from training: the caller's own runs, and for a human
// coach the reasons their brief listed athletes for. The tool serves everyone
// and decides its coach part inside, so it is not declared a coach tool and
// an athlete is offered it. Each run carries the title its owner gave the
// routine, which is written text. A coach's call reads every athlete their
// brief listed, whom no argument names, so it reads others (carnet#2041): a
// coach's thread about one athlete withholds it.
crate::declare_security!(
    GetRoutineFindingsTool => empty,
    reads: ToolData::own(&[Stream::Workout, Stream::TrainingLoad])
        .with_athlete_text()
        .reading_others(),
);

#[cfg(test)]
mod tests {
    use pierre_database::repositories::HeldAtListing;

    use super::*;

    /// An athlete with a source whose terms keep its data inside Dravr.
    const KEPT: Held = Held {
        training: true,
        plan: false,
    };

    fn at(rfc3339: &str) -> Timestamp {
        Timestamp::parse_from_rfc3339(rfc3339).expect("bug: the test's own instant does not parse")
    }

    #[test]
    fn a_call_reads_the_last_day_by_default_and_never_more_than_a_week() {
        let now = at("2026-12-02T12:00:00Z");
        assert_eq!(
            Window::of(None, now),
            Window {
                since: at("2026-12-01T12:00:00Z"),
                until: now,
                clamped: false
            },
            "bug: a call with no `since` does not read the last 24 hours"
        );
        let week_ago = at("2026-11-25T12:00:00Z");
        assert_eq!(
            Window::of(Some(week_ago), now),
            Window {
                since: week_ago,
                until: now,
                clamped: false
            },
            "bug: a `since` exactly 7 days back is cut, or said to be"
        );
        assert_eq!(
            Window::of(Some(at("2026-11-25T11:59:59Z")), now),
            Window {
                since: week_ago,
                until: now,
                clamped: true
            },
            "bug: a `since` one second past 7 days back is served, or cut without saying so"
        );
        let tomorrow = at("2026-12-03T12:00:00Z");
        assert_eq!(
            Window::of(Some(tomorrow), now).since,
            tomorrow,
            "bug: a `since` in the future is moved, so runs before it would be read"
        );
    }

    #[test]
    fn a_since_that_is_no_instant_is_refused_and_none_is_none() {
        assert_eq!(
            asked_since(&serde_json::json!({})).ok(),
            Some(None),
            "bug: a call with no `since` is read as asking for one"
        );
        assert_eq!(
            asked_since(&serde_json::json!({ "since": "2026-12-01T07:00:00Z" })).ok(),
            Some(Some(at("2026-12-01T07:00:00Z"))),
            "bug: an RFC 3339 `since` is not read as the instant it names"
        );
        for bad in [
            serde_json::json!({ "since": "yesterday" }),
            serde_json::json!({ "since": 1_764_572_400 }),
        ] {
            assert!(
                asked_since(&bad).is_err(),
                "bug: {bad} is taken as a `since`"
            );
        }
    }

    #[test]
    fn the_athletes_not_covered_are_one_sum_and_non_sharers_are_counted_once() {
        let that_morning = LeftOut {
            not_sharing: 5,
            unreadable: 1,
            missed_unreadable: 2,
            missed_off: 3,
        };
        assert_eq!(
            left_out(4, Some(&that_morning), 2),
            12,
            "bug: the count is not `not shown now` + unreadable + unchecked + withheld now; \
             the run's own non-sharers must not be added to those not shown now"
        );
        assert_eq!(
            left_out(0, None, 0),
            0,
            "bug: a roster every athlete of which is covered counts someone"
        );
        assert_eq!(
            left_out(1, None, 0),
            1,
            "bug: an athlete not shown is not counted when no run fell in the window"
        );
    }

    #[test]
    fn the_note_says_up_to_and_never_a_cause() {
        for n in [1, 3] {
            let note = left_out_note(n);
            assert!(
                note.starts_with(&format!("Up to {n} athlete")),
                "bug: the note does not give the count as an upper bound: {note}"
            );
            for cause in ["shar", "allow", "consent", "read", "check"] {
                assert!(
                    !note.contains(cause),
                    "bug: the note hints at why an athlete is not covered (`{cause}`): {note}"
                );
            }
        }
    }

    #[test]
    fn a_stopped_share_and_an_unusual_break_are_never_served_as_a_reason() {
        assert_eq!(
            served_reason("consent_revoked", Held::default()),
            None,
            "bug: that an athlete stopped sharing is served to an outside AI tool"
        );
        assert_eq!(
            served_reason("unusual_break", Held::default()),
            None,
            "bug: an unusual break is served to an outside AI tool"
        );
        assert_eq!(
            served_reason("a_reason_from_a_later_binary", Held::default()),
            None,
            "bug: a reason this binary does not know is served"
        );
        let missed = served_reason("planned_sessions_missed", Held::default())
            .expect("bug: a missed-sessions finding is not served");
        assert!(
            !missed.chars().any(|c| c.is_ascii_digit()),
            "bug: what a reason means carries a figure nothing stored backs: {missed}"
        );
    }

    #[test]
    fn an_athlete_with_a_kept_source_is_served_only_what_dravr_itself_recorded() {
        let from_records = ["plan_ended", "new_member_no_plan", "plan_draft_waiting"];
        let from_a_service = [
            "nothing_received",
            "deep_fatigue_streak",
            "planned_sessions_missed",
            "provider_reconnect",
            "unverified_figure",
        ];
        for reason in from_records {
            assert_eq!(
                served_reason(reason, KEPT),
                served_reason(reason, Held::default()),
                "bug: `{reason}`, which Dravr raises from its own records, is withheld for an \
                 athlete with a kept source"
            );
            assert!(
                served_reason(reason, KEPT).is_some(),
                "bug: `{reason}` is served to nobody"
            );
        }
        for reason in from_a_service {
            assert_eq!(
                served_reason(reason, KEPT),
                None,
                "bug: `{reason}`, which may rest on a service that keeps its data in Dravr, is \
                 served for an athlete who has one"
            );
            assert!(
                served_reason(reason, Held::default()).is_some(),
                "bug: `{reason}` is no longer served for an athlete with only readable sources"
            );
        }
        for never in ["unusual_break", "consent_revoked"] {
            assert_eq!(
                (
                    served_reason(never, KEPT),
                    served_reason(never, Held::default())
                ),
                (None, None),
                "bug: `{never}` is served to an outside AI tool"
            );
        }
    }

    #[test]
    fn a_plan_that_stays_in_dravr_withholds_what_speaks_of_it_and_nothing_else() {
        let plan_held = Held {
            training: false,
            plan: true,
        };
        for reason in ["plan_ended", "new_member_no_plan"] {
            assert_eq!(
                served_reason(reason, plan_held),
                None,
                "bug: `{reason}` is served though the plan it speaks of is never shown outside"
            );
        }
        for reason in [
            "plan_draft_waiting",
            "nothing_received",
            "deep_fatigue_streak",
            "planned_sessions_missed",
            "provider_reconnect",
            "unverified_figure",
        ] {
            assert_eq!(
                served_reason(reason, plan_held),
                served_reason(reason, Held::default()),
                "bug: `{reason}`, which says nothing of the plan, is withheld with it"
            );
        }
        let both = Held {
            training: true,
            plan: true,
        };
        assert_eq!(
            served_reason("plan_draft_waiting", both).is_some(),
            served_reason("plan_ended", both).is_none(),
            "bug: with both held back, only the coach's own draft is still served"
        );
    }

    fn listed(reason: &str, also_open: &[&str]) -> ListedAthlete {
        ListedAthlete {
            athlete_user_id: Uuid::nil(),
            reason: reason.to_owned(),
            also_open: also_open.iter().map(|other| (*other).to_owned()).collect(),
            held: None,
            listed_at: at("2026-12-02T12:00:00Z"),
            acted: false,
        }
    }

    #[test]
    fn the_reasons_beside_the_listed_one_are_all_served_only_when_training_is_held_back() {
        let item = listed("deep_fatigue_streak", &["unverified_figure", "plan_ended"]);
        assert_eq!(
            reasons_read(&item, Held::default()).collect::<Vec<_>>(),
            ["deep_fatigue_streak"],
            "bug: an athlete with nothing held back is served beyond the reason they were \
             listed for"
        );
        assert_eq!(
            reasons_read(&item, KEPT).collect::<Vec<_>>(),
            ["plan_ended"],
            "bug: an athlete whose training is held back is not served exactly the reasons \
             Dravr raised from its own records that morning"
        );
        // A row from before the other open reasons were stored.
        let legacy = listed("plan_ended", &[]);
        assert_eq!(
            reasons_read(&legacy, KEPT).collect::<Vec<_>>(),
            ["plan_ended"],
            "bug: a row holding the listed reason alone is not served as that reason"
        );
    }

    #[test]
    fn a_reason_never_served_does_not_hide_the_one_ranked_after_it() {
        let broke = listed("unusual_break", &["plan_draft_waiting", "plan_ended"]);
        assert_eq!(
            reasons_read(&broke, Held::default()).collect::<Vec<_>>(),
            ["plan_draft_waiting"],
            "bug: an athlete listed for an unusual break is served nothing, or more than the \
             first servable reason beside it"
        );
        let plan_held = Held {
            training: false,
            plan: true,
        };
        let ended = listed("plan_ended", &["nothing_received"]);
        assert_eq!(
            reasons_read(&ended, plan_held).collect::<Vec<_>>(),
            ["nothing_received"],
            "bug: an athlete whose plan is held is served nothing, though a reason that says \
             nothing of the plan was open beside it"
        );
    }

    #[test]
    fn what_was_held_when_the_brief_ran_withholds_whatever_is_held_now_and_the_reverse() {
        let athlete = Uuid::nil();
        let then = |training, plan| ListedAthlete {
            held: Some(HeldAtListing { training, plan }),
            ..listed("plan_ended", &[])
        };
        let nothing_now = HeldBack::default();
        assert_eq!(
            held_for(&then(true, true), &nothing_now),
            Held {
                training: true,
                plan: true
            },
            "bug: what was held when the brief ran is released because it is not held now"
        );
        let both_now = HeldBack {
            training: BTreeSet::from([athlete]),
            plan: BTreeSet::from([athlete]),
        };
        assert_eq!(
            held_for(&then(false, false), &both_now),
            Held {
                training: true,
                plan: true
            },
            "bug: what is held now is released because it was not when the brief ran"
        );
        // A row that does not say is read by what is held now alone.
        let legacy = listed("plan_ended", &[]);
        assert_eq!(
            (
                held_for(&legacy, &nothing_now),
                held_for(&legacy, &both_now)
            ),
            (
                Held::default(),
                Held {
                    training: true,
                    plan: true
                }
            ),
            "bug: a row with nothing recorded is not read by what is held at the call"
        );
    }
}
