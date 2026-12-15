// ABOUTME: The coach's morning brief: the athletes To handle holds, posted to the coach once each morning
// ABOUTME: Findings come from the roster read To handle is built from; one turn writes them, links and left-outs appended

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach morning brief (Routines P2, carnet#1791, ADR-036).
//!
//! Every morning the routine engine fires each coach's brief. It reads the
//! whole roster through the same code `GET /api/coach/roster` runs, under the
//! coach-read gate, and records the read on each sharer's who-read-my-data
//! log as the morning brief's. From each sharer's attention reasons it lists
//! the first one the coach has not marked Handled and has not switched off,
//! unless the coach left that athlete out of the brief; today's items come
//! before this week's. An athlete who doesn't share is never listed, only
//! counted.
//!
//! Deterministic code decides what is listed; one turn, charged to the coach,
//! only writes it up ([`KEY_PLATFORM_POST_MORNING_BRIEF_PROMPT`]). What must
//! reach the coach word for word is appended to the stored reply instead of
//! being left to the model: a link to each athlete in To handle, and how many
//! athletes the brief could not judge — they don't share, or their data could
//! not be read — so that a missing signal never reads as "all fine".
//!
//! Nothing listed, nothing posted: the run is recorded as empty, and the
//! brief's control in To handle says it ran with nothing to report.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;
use std::sync::Arc;

use dravr_tronc::dates::{Elapsed, Timestamp, Zone};
use pierre_chat_pipeline::hooks::{ReplyAdmission, StoredAs, ToolOffer};
use pierre_contremaitre::messaging_strings::{
    format_template, KEY_PLATFORM_POST_MORNING_BRIEF_LINKS,
    KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED, KEY_PLATFORM_POST_MORNING_BRIEF_NOT_SHARING,
    KEY_PLATFORM_POST_MORNING_BRIEF_PROMPT, KEY_PLATFORM_POST_MORNING_BRIEF_UNREADABLE,
};
use pierre_core::ai_policy::ProviderTerms;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{
    BriefSettings, CarriedRead, LeftOut, PostPurpose, Routine, RoutineKind, RoutineScope,
    RoutineTrigger, Schedule, Tenant, TenantId, Weekdays, MORNING_BRIEF_HOUR,
};
use pierre_core::transport::Transport;
use pierre_database::repositories::{
    CoachReadSurface, HeldAtListing, ListedItem, NewBuiltinRoutine,
};
#[cfg(feature = "client-notifications")]
use pierre_notifications::triggers::{trigger_coach_digest, DigestDecision};
use pierre_providers::ai_scope::{self, Provenance};
use pierre_services::coach_attention::{AttentionHorizon, AttentionKind};
use pierre_services::coach_roster::{
    gather_roster, has_kept_source, plan_stays_in_dravr, roster_access, RosterAccess,
    RosterAthleteStatus,
};
use pierre_services::missed_sessions::PlannedVsDone;
use pierre_tool_runtime::group_fitness::TRAINING_LOAD_LOOKBACK_DAYS;
use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::mcp::resources::ServerContext;
use crate::routes::coach_roster::{RosterReader, RosterRow, RosterWindow};
use crate::services::check_in_post::RoutinePoster;
use crate::services::coach_digest::{read_digest, DigestFindings, DigestWords};
use crate::services::platform_post::{PostAccess, PostSurface};
use crate::services::post_delivery::{
    personal_thread_id, post_to_one, Destination, IntentFindings, LandedPush, PostAthlete, PostEnd,
    PostIntent,
};
use crate::services::routine_claim::{ClaimRefusal, RoutineClaim};
use crate::services::routine_engine::ReconcileOutcome;

/// What one firing of a coach's brief did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BriefRun {
    /// The brief's reply was stored on that surface; it listed `items`.
    Posted {
        /// Where it landed.
        surface: PostSurface,
        /// The athletes it listed, each with the reason it listed them for.
        items: Vec<ListedItem>,
        /// The athletes it could not judge, named in its footer.
        left_out: LeftOut,
    },
    /// Its turn ran on that surface and the reply was withheld.
    Withheld {
        /// Where its turn ran.
        surface: PostSurface,
        /// The athletes it could not judge.
        left_out: LeftOut,
    },
    /// No athlete needed listing: nothing was posted. Those it could not
    /// judge are still counted, for the run to name.
    Empty(LeftOut),
    /// Its owner no longer reads a roster (not a coach, or coach access off).
    NotACoach,
    /// This slot's brief was already claimed — posted, withheld or running.
    AlreadyClaimed,
    /// Nothing could be attempted: the roster was unreadable, or no thread or
    /// instruction could be found. The day's claim, if taken, was released.
    Unattempted,
}

/// One athlete the brief lists.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Finding {
    /// The athlete.
    pub athlete: Uuid,
    /// Their name, as To handle shows it.
    pub name: String,
    /// The reason they are listed for: their first reason still open.
    pub kind: AttentionKind,
    /// Whether it is for today or this week.
    pub horizon: AttentionHorizon,
    /// The reason's figures (days quiet, provider, ...), as To handle reads them.
    pub params: BTreeMap<&'static str, Value>,
    /// Their other reasons still open, in the queue's order, each kind once
    /// and never `kind` again, an unusual break excepted. The brief does not
    /// list them: they are stored beside the listed one, so that whether a
    /// reason was open on a morning does not depend on what ranked above it
    /// (carnet#1794).
    pub also_open: Vec<AttentionKind>,
    /// What an AI tool outside Dravr is held back from about them as the
    /// brief runs ([`stamp_held`]); `None` until it is read, and when it
    /// could not be. Stored with the item, never shown or sent.
    pub held: Option<HeldAtListing>,
}

/// What the brief found on a coach's roster.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct BriefFindings {
    /// The athletes it lists: today's first, then this week's, each in
    /// roster order.
    pub items: Vec<Finding>,
    /// Athletes left out because they don't share with the coach, or the
    /// coach-read gate refused their read.
    pub not_sharing: usize,
    /// Sharers whose training could not be read this morning.
    pub unreadable: usize,
    /// Sharers whose missed sessions were not checked because a calendar
    /// could not be read (carnet#1792).
    pub missed_unreadable: usize,
    /// Sharers who switched the missed-session check off for the coach.
    pub missed_off: usize,
}

impl BriefFindings {
    /// Sharers whose missed sessions went unchecked, whatever the reason:
    /// the one figure the coach is shown.
    pub(crate) const fn missed_unchecked(&self) -> usize {
        self.missed_unreadable.saturating_add(self.missed_off)
    }

    /// The athletes the brief could not judge, as a run records them.
    pub(crate) fn left_out(&self) -> LeftOut {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        LeftOut {
            not_sharing: count(self.not_sharing),
            unreadable: count(self.unreadable),
            missed_unreadable: count(self.missed_unreadable),
            missed_off: count(self.missed_off),
        }
    }

    /// The items as a run records them.
    pub(crate) fn listed(&self) -> Vec<ListedItem> {
        self.items
            .iter()
            .map(|finding| ListedItem {
                athlete_user_id: finding.athlete,
                reason: finding.kind.as_str().to_owned(),
                also_open: finding
                    .also_open
                    .iter()
                    .map(|kind| kind.as_str().to_owned())
                    .collect(),
                held: finding.held,
            })
            .collect()
    }
}

/// What the brief lists from `rows`, the roster as To handle reads it, given
/// the sharers the coach-read gate `refused` and what the coach left out.
///
/// Only an athlete who shares with the coach is listed, and so reaches the
/// coach's model. One who doesn't share — never did, stopped (To handle shows
/// it), or is held for the Terms (carnet#1081) — or whom the gate refused is counted as
/// not sharing (Phil, 2026-11-25: the issue's "lists only consented
/// athletes and names the rest"). A sharer with nothing listed and nothing
/// of their training read is counted as unreadable. One who shares with no
/// source connected was read: there is nothing to read, which is not a
/// failure.
///
/// While the brief checks missed sessions, a sharer whose check could not
/// read a calendar, or who switched it off for the coach, is counted too
/// (carnet#1792): they may be listed for another reason, but the brief
/// says their missed sessions went unchecked.
pub(crate) fn brief_findings(
    rows: &[RosterRow],
    refused: &[Uuid],
    settings: &BriefSettings,
) -> BriefFindings {
    let mut found = BriefFindings::default();
    for row in rows.iter().filter(|row| settings.lists(row.user_id)) {
        if !row.status.shares_with_coach() || refused.contains(&row.user_id) {
            found.not_sharing += 1;
            continue;
        }
        if settings.checks(AttentionKind::PlannedSessionsMissed.as_str()) {
            match row.missed_sessions {
                Some(PlannedVsDone::Unreadable) => found.missed_unreadable += 1,
                Some(PlannedVsDone::Off) => found.missed_off += 1,
                _ => {}
            }
        }
        // One rule says what is open: the first such reason is the one
        // listed, and the rest are the ones stored beside it.
        let mut open = row.attention.iter().filter(|reason| {
            reason.dismissed_at.is_none() && settings.checks(reason.kind.as_str())
        });
        if let Some(reason) = open.next() {
            let mut also_open: Vec<AttentionKind> = Vec::new();
            for other in open {
                // An unusual break is a profiling result nothing reads from
                // here, in a table with no retention period: not stored.
                let stored = other.kind != AttentionKind::UnusualBreak;
                if stored && other.kind != reason.kind && !also_open.contains(&other.kind) {
                    also_open.push(other.kind);
                }
            }
            found.items.push(Finding {
                athlete: row.user_id,
                name: row.name.clone(),
                kind: reason.kind,
                horizon: reason.horizon,
                params: reason.params.clone(),
                also_open,
                held: None,
            });
        } else if row.status == RosterAthleteStatus::Shared && row.training.is_none() {
            found.unreadable += 1;
        }
    }
    // Stable: within a horizon the roster's own order holds.
    found.items.sort_by_key(|finding| finding.horizon);
    found
}

/// Record on each athlete `findings` lists what an AI tool outside Dravr is
/// held back from about them now: nothing computed from their training when
/// a source of theirs keeps its data inside Dravr, nothing that speaks of
/// their plan when it stays there (carnet#1794).
///
/// It is stored with the item so that what is served later about this
/// morning does not change when a service is disconnected or a plan
/// replaced. It costs one read of the roster's members and their
/// connections, then per listed athlete a tenant and a plan lookup, and,
/// for one who connected no kept service, a walk of the sessions cached
/// over the load window. An athlete it cannot read is left unrecorded, and
/// is then judged by what stands when the findings are asked for.
async fn stamp_held(
    resources: &ServerContext,
    coach: Uuid,
    groups: &[CoachingGroup],
    findings: &mut BriefFindings,
    now: Timestamp,
) {
    if findings.items.is_empty() {
        return;
    }
    let repos = &resources.common.repos;
    let roster = match gather_roster(repos, coach, groups).await {
        Ok(roster) => roster,
        Err(e) => {
            warn!(error = %e, "Morning brief: what is held back was not recorded");
            return;
        }
    };
    let terms: &dyn ProviderTerms = resources.fitness.provider_registry.as_ref();
    let since = now - Elapsed::days(TRAINING_LOAD_LOOKBACK_DAYS);
    for finding in &mut findings.items {
        let member = roster
            .members
            .iter()
            .find(|member| member.user_id == finding.athlete);
        let Some(member) = member else {
            continue;
        };
        let training = has_kept_source(repos, terms, member, since).await;
        let plan = plan_stays_in_dravr(repos, member).await;
        match (training, plan) {
            (Ok(training), Ok(plan)) => finding.held = Some(HeldAtListing { training, plan }),
            (Err(e), _) | (_, Err(e)) => {
                warn!(error = %e, "Morning brief: what is held back was not recorded");
            }
        }
    }
}

/// The findings as the prompt carries them, one athlete per line: name,
/// horizon, reason and its figures. The model writes them up in the coach's
/// language; it is told to add nothing they don't carry.
pub(crate) fn findings_lines(findings: &BriefFindings) -> String {
    findings
        .items
        .iter()
        .map(|finding| {
            let horizon = match finding.horizon {
                AttentionHorizon::Today => "today",
                AttentionHorizon::Week => "this week",
            };
            let figures: Vec<String> = finding
                .params
                .iter()
                .filter(|(name, _)| **name != "name")
                .map(|(name, value)| match value {
                    Value::String(text) => format!("{name}: {text}"),
                    other => format!("{name}: {other}"),
                })
                .collect();
            let line = format!("- {} · {horizon} · {}", finding.name, finding.kind.as_str());
            if figures.is_empty() {
                line
            } else {
                format!("{line} · {}", figures.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What the brief appends to its reply in `locale`: a link to each listed
/// athlete in To handle (when the app's address is configured), then how many
/// athletes it left out and why.
pub(crate) fn appendix(
    resources: &ServerContext,
    findings: &BriefFindings,
    frontend_url: Option<&str>,
    locale: &str,
) -> String {
    let strings = &resources.mcp.messaging_strings_registry;
    let mut lines = Vec::new();
    if let Some(base) = frontend_url.map(|url| url.trim_end_matches('/')) {
        lines.push(strings.get(KEY_PLATFORM_POST_MORNING_BRIEF_LINKS, locale));
        for finding in &findings.items {
            // A name is the link's text: brackets would end it early.
            let name: String = finding
                .name
                .chars()
                .filter(|c| !matches!(c, '[' | ']'))
                .collect();
            lines.push(format!(
                "- [{name}]({base}/#home/athlete/{})",
                finding.athlete
            ));
        }
    }
    let left_out = [
        (
            findings.not_sharing,
            KEY_PLATFORM_POST_MORNING_BRIEF_NOT_SHARING,
        ),
        (
            findings.unreadable,
            KEY_PLATFORM_POST_MORNING_BRIEF_UNREADABLE,
        ),
        // One count for both reasons: the coach is never shown which athlete
        // switched the check off.
        (
            findings.missed_unchecked(),
            KEY_PLATFORM_POST_MORNING_BRIEF_MISSED_UNCHECKED,
        ),
    ];
    let footer: Vec<String> = left_out
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, key)| format_template(&strings.get(key, locale), &[&count.to_string()]))
        .collect();
    if !footer.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(footer);
    }
    lines.join("\n")
}

/// How long after a brief listed an athlete the coach's action on them still
/// counts as acting on the brief: the pilot's measure (carnet#1791).
pub(crate) const ACTED_WITHIN: Elapsed = Elapsed::hours(24);

/// How the coach acted on an athlete a brief listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActedOn {
    /// They marked the athlete's item Handled in To handle.
    Treated,
    /// They opened the athlete.
    Opened,
}

impl ActedOn {
    /// The action as `routine.acted` and the run item record it.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Treated => "treated",
            Self::Opened => "opened",
        }
    }
}

/// Record that `coach` acted on `athlete`, the first time after a brief in the
/// last [`ACTED_WITHIN`] listed them: each listed item counts once, as
/// `routine.acted`. Logged when it cannot be recorded: the action itself
/// already happened.
pub(crate) async fn record_acted(
    resources: &ServerContext,
    coach: Uuid,
    athlete: Uuid,
    action: ActedOn,
) {
    let Some(home) = coach_home(resources, coach).await else {
        return;
    };
    let now = Timestamp::now();
    let marked = resources
        .common
        .repos
        .routine_runs
        .mark_listed_acted(
            home,
            coach,
            athlete,
            now - ACTED_WITHIN,
            action.as_str(),
            now,
        )
        .await;
    match marked {
        Ok(reasons) => {
            for reason in reasons {
                report_acted(coach, home, action, &reason);
            }
        }
        Err(e) => warn!(error = %e, "Morning brief: an action on a listed athlete went uncounted"),
    }
}

/// The coach's home tenant, where their brief lives; `None` (logged when
/// unreadable) when they hold none.
async fn coach_home(resources: &ServerContext, coach: Uuid) -> Option<TenantId> {
    match resources.common.repos.tenants.first_for_user(coach).await {
        Ok(home) => home,
        Err(e) => {
            warn!(error = %e, "Morning brief: the coach's tenant is unreadable; an action went uncounted");
            None
        }
    }
}

/// Report one listed item the coach acted on.
fn report_acted(coach: Uuid, home: TenantId, action: ActedOn, reason: &str) {
    info!(
        target: "notify",
        event = "routine.acted",
        user_id = %coach,
        tenant_id = %home,
        kind = RoutineKind::MorningBrief.as_str(),
        action = action.as_str(),
        reason,
        "routine item acted on"
    );
}

/// Fire `routine`, a coach's brief, at `now` on the coach's clock `zone`: no
/// athlete is read for a coach who owes the Terms (carnet#1081); else read the
/// roster, and when anyone needs listing claim the day, post and mark it.
pub(crate) async fn run_morning_brief(
    resources: &Arc<ServerContext>,
    poster: RoutinePoster<'_>,
    routine: &Routine,
    zone: &Zone,
    now: Timestamp,
) -> BriefRun {
    let recipient = PostAthlete {
        user_id: routine.owner_user_id,
        tenant_id: routine.tenant_id,
    };
    let destination = Destination::resolve(resources, recipient, now).await;
    if destination.withheld() {
        return BriefRun::Unattempted;
    }
    let provenance = Provenance::new();
    let (findings, digest) = match read_findings(resources, routine, &provenance, now).await {
        Ok(read) => read,
        Err(run) => return run,
    };
    // Proposals waiting on the coach are posted even when To handle lists
    // nobody (carnet#1856); the check-ins ride along, never alone.
    if findings.items.is_empty() && digest.pending() == 0 {
        info!(
            routine_id = %routine.id,
            not_sharing = findings.not_sharing,
            unreadable = findings.unreadable,
            missed_unreadable = findings.missed_unreadable,
            missed_off = findings.missed_off,
            "Morning brief: nothing to report"
        );
        return BriefRun::Empty(findings.left_out());
    }
    let day = match RoutineClaim::day(resources, routine, zone, now).await {
        Ok(day) => day,
        Err(ClaimRefusal::AlreadyClaimed) => return BriefRun::AlreadyClaimed,
        Err(ClaimRefusal::Failed) => return BriefRun::Unattempted,
    };
    let read = BriefRead {
        findings: &findings,
        digest: &digest,
        provenance: &provenance,
    };
    let delivered = post_brief(resources, poster, recipient, destination, read).await;
    let Some((surface, end)) = delivered else {
        day.release().await;
        return BriefRun::Unattempted;
    };
    if end != PostEnd::Stored {
        return BriefRun::Withheld {
            surface,
            left_out: findings.left_out(),
        };
    }
    day.mark_posted(now).await;
    if surface == PostSurface::InApp {
        push_digest(resources, routine, &digest, zone, now).await;
    }
    BriefRun::Posted {
        surface,
        items: findings.listed(),
        left_out: findings.left_out(),
    }
}

/// What the brief lists on `routine`'s owner's roster, read into
/// `provenance`; the run to report instead when there is no roster to read.
///
/// The findings go into a model's prompt: the roster is read as a model reads
/// it, over the turn's own transport, and what it served — and whose data
/// each listed line is — is tracked so the turn starts from it and stamps the
/// stored brief with it (carnet#769, carnet#1174).
async fn read_findings(
    resources: &Arc<ServerContext>,
    routine: &Routine,
    provenance: &Provenance,
    now: Timestamp,
) -> Result<(BriefFindings, DigestFindings), BriefRun> {
    let coach = routine.owner_user_id;
    let groups = match roster_access(&resources.common.repos, coach).await {
        Ok(RosterAccess::Granted(groups)) => groups,
        Ok(RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach) => {
            return Err(BriefRun::NotACoach)
        }
        Err(e) => {
            warn!(error = %e, "Morning brief: the coach's groups are unreadable");
            return Err(BriefRun::Unattempted);
        }
    };
    let reader = RosterReader {
        coach,
        outside: false,
        surface: CoachReadSurface::MorningBrief,
        for_model: true,
    };
    let read = async {
        let roster = reader.read(resources, &groups, RosterWindow::ALL).await?;
        let findings = brief_findings(&roster.athletes, &roster.refused, &routine.brief);
        // Each listed athlete is read through the coach's view of them, their
        // plan and season with their training (carnet#1511 calls 19, 23).
        for finding in &findings.items {
            let group = roster
                .athletes
                .iter()
                .find(|row| row.user_id == finding.athlete)
                .and_then(|row| row.groups.iter().find_map(|g| Uuid::parse_str(&g.id).ok()));
            let read = group.map_or_else(
                || CarriedRead::peer(finding.athlete, None),
                |group| CarriedRead::coach(finding.athlete, group, coach),
            );
            ai_scope::note_member_read(read.beyond_activities());
        }
        // The day's check-ins and the proposals waiting on the coach, read
        // under the same gate (carnet#1856). Every sharer it names is read
        // through the coach's view of them.
        let digest = read_digest(
            resources,
            coach,
            &roster.athletes,
            &roster.refused,
            CoachReadSurface::MorningBrief,
            now,
        )
        .await;
        for athlete in &digest.athletes {
            let read = CarriedRead::coach(athlete.athlete, athlete.group, coach);
            ai_scope::note_member_read(read.beyond_activities());
        }
        Ok::<_, AppError>((findings, digest))
    };
    let tracked = ai_scope::tracking(provenance.clone(), read);
    let (mut findings, digest) = ai_scope::serve_over(Transport::PlatformJob, tracked)
        .await
        .map_err(|e| {
            warn!(error = %e, "Morning brief: the roster is unreadable");
            BriefRun::Unattempted
        })?;
    // Outside the tracked read: it goes into no prompt and is no read of
    // an athlete's data for the model.
    stamp_held(resources, coach, &groups, &mut findings, now).await;
    Ok((findings, digest))
}

/// What one firing read: To handle's findings, the digest, and what they
/// were read under.
#[derive(Clone, Copy)]
struct BriefRead<'r> {
    findings: &'r BriefFindings,
    digest: &'r DigestFindings,
    provenance: &'r Provenance,
}

/// Post the brief of `read` to `recipient`, the routine's owner.
///
/// It goes to `destination`, where [`Destination::resolve`] sends a routine's
/// post: the DM they last wrote from while its window is open and their door
/// lets it onto a chat, else the app. In the app, a brief with proposals
/// waiting on the coach is pushed by [`push_digest`] once stored; any other
/// is pushed as the agent's message.
async fn post_brief(
    resources: &Arc<ServerContext>,
    poster: RoutinePoster<'_>,
    recipient: PostAthlete,
    destination: Destination,
    read: BriefRead<'_>,
) -> Option<(PostSurface, PostEnd)> {
    let BriefRead {
        findings,
        digest,
        provenance,
    } = read;
    let lines = iter::once(findings_lines(findings))
        .chain(digest.model_lines())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let strings = &resources.mcp.messaging_strings_registry;
    let prompt = |locale: &str| {
        let template = strings.get(KEY_PLATFORM_POST_MORNING_BRIEF_PROMPT, locale);
        (!template.trim().is_empty()).then(|| format_template(&template, &[&lines]))
    };
    let frontend_url = resources.common.config.frontend_url.as_deref();
    let appended = |locale: &str| {
        let words = DigestWords { strings, locale };
        let mut lines = digest.view(words).appendix(words);
        let brief = appendix(resources, findings, frontend_url, locale);
        if !brief.is_empty() {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(brief);
        }
        lines.join("\n")
    };
    let intent = PostIntent {
        purpose: PostPurpose::Routine,
        access: PostAccess::SuggestOnly,
        findings: Some(IntentFindings {
            appendix: &appended,
            provenance,
        }),
        // With proposals waiting, the push that tells the coach is the
        // digest's, which counts them (`push_digest`), not the agent's.
        // Either way no line of the brief reaches the lock screen: it names
        // the coach's athletes (carnet#1948).
        push: if digest.pending() == 0 {
            LandedPush::Pointer
        } else {
            LandedPush::Silent
        },
        admission: ReplyAdmission::Grounded,
        tools: ToolOffer::Offered,
        // Shown in the coach's thread, never replayed: its coach reads of
        // the athletes it lists would otherwise make every later turn there
        // about them and withhold the coach's own writes (carnet#1937).
        stored_as: StoredAs::Notice,
        closing: None,
    };
    post_to_one(
        resources,
        poster.post,
        poster.resolver,
        recipient,
        destination,
        &prompt,
        intent,
    )
    .await
}

/// Push the coach that their brief landed with proposals waiting on them.
///
/// Its words are what a lock screen may show, never an athlete
/// (carnet#1856). A brief with none was pushed as the agent's message.
///
/// When exactly one proposal waits, the push lets the coach decide it from
/// the lock screen (carnet#1857): it names the athlete and the proposal's
/// version for the decision the app sends back, and expires when the
/// decision stops mattering, the hour the coach's silence keeps the plan or
/// the end of the coach's day on their clock `zone`.
#[cfg(feature = "client-notifications")]
async fn push_digest(
    resources: &ServerContext,
    routine: &Routine,
    digest: &DigestFindings,
    zone: &Zone,
    now: Timestamp,
) {
    let pending = u32::try_from(digest.pending()).unwrap_or(u32::MAX);
    if pending == 0 {
        return;
    }
    let Some(service) = resources.common.notification_service.as_ref() else {
        return;
    };
    let coach = PostAthlete {
        user_id: routine.owner_user_id,
        tenant_id: routine.tenant_id,
    };
    let Some(thread) = personal_thread_id(resources, coach).await else {
        return;
    };
    let mut proposals = digest.proposals();
    let decision = match (proposals.next(), proposals.next()) {
        (Some((athlete, proposal)), None) => {
            decision_expiry(proposal.decide_by, zone, now).map(|expires_at| DigestDecision {
                athlete_user_id: athlete.athlete,
                proposal: &proposal.stamp,
                expires_at,
            })
        }
        _ => None,
    };
    trigger_coach_digest(
        service,
        coach.user_id,
        pierre_notifications::TenantId(coach.tenant_id.as_uuid()),
        &thread,
        pending,
        decision,
    )
    .await;
}

/// When a decision offered at `now` stops mattering: `decide_by`, else the
/// end of the day on `zone` (the next local midnight). `None` once that is
/// past, as for a brief sent after the coach's silence kept the plan: the
/// push then offers no decision, and never names an `apns-expiration` in
/// the past.
#[cfg(feature = "client-notifications")]
fn decision_expiry(decide_by: Option<Timestamp>, zone: &Zone, now: Timestamp) -> Option<Timestamp> {
    decide_by
        .or_else(|| {
            zone.start_of_day(zone.date_at(now).checked_add_days(1)?)
                .ok()
        })
        .filter(|expires_at| *expires_at > now)
}

/// Without notifications compiled in, a digest pushes nothing.
#[cfg(not(feature = "client-notifications"))]
async fn push_digest(
    _resources: &ServerContext,
    _routine: &Routine,
    _digest: &DigestFindings,
    _zone: &Zone,
    _now: Timestamp,
) {
}

/// Give every coach who reads a roster their morning brief, active at
/// [`MORNING_BRIEF_HOUR`] every day, unless they already have one in whatever
/// state they left it (Phil, 2026-11-24: on for every coach). The brief lives
/// in the coach's own home tenant, where their thread and phone are.
pub(crate) async fn ensure_morning_briefs(
    resources: &ServerContext,
    tenants: &[Tenant],
    now: Timestamp,
    outcome: &mut ReconcileOutcome,
) {
    let Some(schedule) = Schedule::try_new(Weekdays::EVERY_DAY, MORNING_BRIEF_HOUR) else {
        return;
    };
    for coach in roster_coaches(resources, tenants, outcome).await {
        if let Err(e) = ensure_brief(resources, coach, schedule, now).await {
            warn!(error = %e, %coach, "Routines: a coach's morning brief was not created");
            outcome.errors += 1;
        }
    }
}

/// Every coach of an active group in any of `tenants` whose coach access
/// holds. A tenant whose groups, or a coach whose access, is unreadable
/// counts an error.
async fn roster_coaches(
    resources: &ServerContext,
    tenants: &[Tenant],
    outcome: &mut ReconcileOutcome,
) -> Vec<Uuid> {
    let repos = &resources.common.repos;
    let mut coaches = BTreeSet::new();
    for tenant in tenants {
        match repos.groups.list_active_groups_for_tenant(tenant.id).await {
            Ok(groups) => coaches.extend(groups.iter().filter_map(|group| group.coach_user_id)),
            Err(e) => {
                warn!(error = %e, tenant_id = %tenant.id, "Routines: a tenant's groups are unreadable; its coaches get no new brief");
                outcome.errors += 1;
            }
        }
    }
    let mut granted = Vec::new();
    for coach in coaches {
        match roster_access(repos, coach).await {
            Ok(RosterAccess::Granted(_)) => granted.push(coach),
            Ok(RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach) => {}
            Err(e) => {
                warn!(error = %e, %coach, "Routines: a coach's access is unreadable; they get no new brief");
                outcome.errors += 1;
            }
        }
    }
    granted
}

/// Create `coach`'s brief in their home tenant unless they have one.
async fn ensure_brief(
    resources: &ServerContext,
    coach: Uuid,
    schedule: Schedule,
    now: Timestamp,
) -> AppResult<()> {
    let repos = &resources.common.repos;
    let Some(home) = repos.tenants.first_for_user(coach).await? else {
        return Ok(());
    };
    let created = repos
        .routines
        .ensure_builtin_routine(&NewBuiltinRoutine {
            tenant_id: home,
            owner: coach,
            kind: RoutineKind::MorningBrief,
            scope: RoutineScope::Roster,
            trigger: RoutineTrigger::Schedule(schedule),
            at: now,
        })
        .await?;
    if created {
        info!(%coach, "Routines: a coach's morning brief was created");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pierre_services::coach_attention::{AttentionAction, AttentionReason, AttentionTarget};
    use serde_json::json;

    use super::*;

    #[cfg(feature = "client-notifications")]
    #[test]
    fn a_decision_past_its_deadline_is_not_offered() {
        let now = Timestamp::now();
        let zone = Zone::utc();
        let later = now + Elapsed::hours(1);
        assert_eq!(
            decision_expiry(Some(later), &zone, now),
            Some(later),
            "bug: a decision still open lost its deadline"
        );
        assert_eq!(
            decision_expiry(Some(now - Elapsed::hours(1)), &zone, now),
            None,
            "bug: a decision past its deadline is offered with an expiry in the past"
        );
        assert!(
            decision_expiry(None, &zone, now).is_some_and(|midnight| midnight > now),
            "bug: a decision with no deadline does not last to the end of the day"
        );
    }

    fn reason(kind: AttentionKind, horizon: AttentionHorizon) -> AttentionReason {
        AttentionReason {
            id: kind.as_str().to_owned(),
            kind,
            horizon,
            rank: 0,
            key: "coachHome.reason.test",
            params: BTreeMap::from([("days", json!(9))]),
            evidence: Vec::new(),
            action: AttentionAction::WriteToAthlete,
            target: AttentionTarget::default(),
            fingerprint: String::new(),
            dismissed_at: None,
        }
    }

    fn row(name: &str, status: RosterAthleteStatus, attention: Vec<AttentionReason>) -> RosterRow {
        RosterRow {
            user_id: Uuid::new_v4(),
            name: name.to_owned(),
            groups: Vec::new(),
            status,
            sharing_stopped_at: None,
            training: None,
            plan: None,
            plan_thread: None,
            agent_replies: None,
            season: None,
            attention,
            missed_sessions: None,
        }
    }

    #[test]
    fn today_comes_before_this_week_and_each_athlete_is_listed_once() {
        let week = row(
            "Wes",
            RosterAthleteStatus::Shared,
            vec![reason(AttentionKind::PlanEnded, AttentionHorizon::Week)],
        );
        let today = row(
            "Tia",
            RosterAthleteStatus::Shared,
            vec![
                reason(AttentionKind::NothingReceived, AttentionHorizon::Today),
                reason(AttentionKind::PlanEnded, AttentionHorizon::Week),
            ],
        );
        let found = brief_findings(&[week, today], &[], &BriefSettings::default());
        let names: Vec<&str> = found.items.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["Tia", "Wes"],
            "bug: today's items lead, one line per athlete"
        );
        assert_eq!(
            found.items[0].kind,
            AttentionKind::NothingReceived,
            "bug: an athlete is listed for their first open reason"
        );
    }

    /// What a human coach is shown and what the run counts are the same
    /// whether or not other reasons are open beside the listed one: only
    /// what is stored beside it differs.
    #[test]
    fn other_open_reasons_are_stored_beside_the_listed_one_and_change_nothing_shown() {
        let fatigue = || reason(AttentionKind::DeepFatigueStreak, AttentionHorizon::Today);
        let mut handled = reason(AttentionKind::NothingReceived, AttentionHorizon::Today);
        handled.dismissed_at = Some(Timestamp::now());
        let alone = row("Tia", RosterAthleteStatus::Shared, vec![fatigue()]);
        let mut with_more = row(
            "Tia",
            RosterAthleteStatus::Shared,
            vec![
                handled,
                fatigue(),
                reason(AttentionKind::UnverifiedFigure, AttentionHorizon::Today),
                reason(AttentionKind::UnverifiedFigure, AttentionHorizon::Today),
                reason(AttentionKind::ProviderReconnect, AttentionHorizon::Today),
                reason(AttentionKind::UnusualBreak, AttentionHorizon::Week),
                reason(AttentionKind::PlanEnded, AttentionHorizon::Week),
            ],
        );
        with_more.user_id = alone.user_id;
        let settings = BriefSettings {
            reasons_off: vec![AttentionKind::ProviderReconnect.as_str().to_owned()],
            muted: Vec::new(),
        };
        let shown = brief_findings(&[alone], &[], &settings);
        let mut stored = brief_findings(&[with_more], &[], &settings);
        // What is held back is stored with the item and shown nowhere.
        stored.items[0].held = Some(HeldAtListing {
            training: true,
            plan: true,
        });

        assert_eq!(
            findings_lines(&stored),
            findings_lines(&shown),
            "bug: what the brief's prompt carries changed with the reasons stored beside it"
        );
        assert_eq!(
            findings_lines(&stored),
            "- Tia · today · deep_fatigue_streak · days: 9",
            "bug: the brief no longer lists one line, for the first open reason"
        );
        assert_eq!(
            (stored.items.len(), stored.left_out()),
            (shown.items.len(), shown.left_out()),
            "bug: the run's counts changed with the reasons stored beside the listed one"
        );
        let (shown_rows, stored_rows) = (shown.listed(), stored.listed());
        assert_eq!(
            (stored_rows.len(), stored_rows[0].reason.as_str()),
            (1, "deep_fatigue_streak"),
            "bug: an athlete is no longer one stored row, under the reason they were listed for"
        );
        assert_eq!(
            (&shown_rows[0].reason, shown_rows[0].also_open.len()),
            (&stored_rows[0].reason, 0),
            "bug: a lone reason is stored with others beside it"
        );
        assert_eq!(
            (
                shown_rows[0].held,
                stored_rows[0].held.map(HeldAtListing::code)
            ),
            (None, Some("tp")),
            "bug: what is held back is not stored with the item as it was read"
        );
        // Open means what it means for the listed one: not marked Handled,
        // not switched off by the coach. Each kind once, and never an
        // unusual break.
        assert_eq!(
            stored_rows[0].also_open,
            ["unverified_figure", "plan_ended"],
            "bug: the reasons stored beside the listed one are not exactly the other open ones"
        );
    }

    #[test]
    fn a_handled_reason_gives_way_to_the_next_and_a_muted_athlete_is_never_listed() {
        let mut handled = reason(AttentionKind::NothingReceived, AttentionHorizon::Today);
        handled.dismissed_at = Some(Timestamp::now());
        let partly = row(
            "Pat",
            RosterAthleteStatus::Shared,
            vec![
                handled,
                reason(AttentionKind::PlanEnded, AttentionHorizon::Week),
            ],
        );
        let muted = row(
            "Mo",
            RosterAthleteStatus::Shared,
            vec![reason(
                AttentionKind::NothingReceived,
                AttentionHorizon::Today,
            )],
        );
        let settings = BriefSettings {
            reasons_off: Vec::new(),
            muted: vec![muted.user_id],
        };
        let found = brief_findings(&[partly, muted], &[], &settings);
        assert_eq!(
            found.items.len(),
            1,
            "bug: the muted athlete was listed: {found:?}"
        );
        assert_eq!(
            found.items[0].kind,
            AttentionKind::PlanEnded,
            "bug: a reason marked Handled was listed"
        );
    }

    #[test]
    fn a_reason_switched_off_is_not_checked() {
        let quiet = row(
            "Quinn",
            RosterAthleteStatus::Shared,
            vec![reason(
                AttentionKind::NothingReceived,
                AttentionHorizon::Today,
            )],
        );
        let settings = BriefSettings {
            reasons_off: vec!["nothing_received".to_owned()],
            muted: Vec::new(),
        };
        let found = brief_findings(&[quiet], &[], &settings);
        assert!(
            found.items.is_empty(),
            "bug: a switched-off reason was listed: {found:?}"
        );
    }

    #[test]
    fn athletes_the_brief_could_not_judge_are_counted_never_dropped() {
        // Stopped sharing: To handle lists the stop, the brief only counts it.
        let stopped = row(
            "Sam",
            RosterAthleteStatus::NoCoachConsent,
            vec![reason(
                AttentionKind::ConsentRevoked,
                AttentionHorizon::Today,
            )],
        );
        let refused = row("Rae", RosterAthleteStatus::Shared, Vec::new());
        let unread = row("Uma", RosterAthleteStatus::Shared, Vec::new());
        let no_source = row("Nia", RosterAthleteStatus::NoSource, Vec::new());
        let found = brief_findings(
            &[stopped, refused.clone(), unread, no_source],
            &[refused.user_id],
            &BriefSettings::default(),
        );
        assert_eq!(
            found.not_sharing, 2,
            "bug: consent off and a refused read are not sharing"
        );
        assert_eq!(
            found.unreadable, 1,
            "bug: a sharer with nothing read is unreadable"
        );
        assert!(
            found.items.is_empty(),
            "bug: an athlete who does not share reached the prompt: {found:?}"
        );
    }

    #[test]
    fn a_finding_line_carries_its_figures_and_never_the_name_twice() {
        let mut quiet = reason(AttentionKind::NothingReceived, AttentionHorizon::Today);
        quiet.params.insert("name", json!("Tia"));
        quiet.params.insert("provider", json!("Strava"));
        let found = brief_findings(
            &[row("Tia", RosterAthleteStatus::Shared, vec![quiet])],
            &[],
            &BriefSettings::default(),
        );
        assert_eq!(
            findings_lines(&found),
            "- Tia · today · nothing_received · days: 9, provider: Strava",
            "bug: the line the model reads changed shape"
        );
    }

    #[test]
    fn athletes_whose_missed_sessions_went_unchecked_are_counted_while_it_checks_them() {
        let mut off = row("Odile", RosterAthleteStatus::Shared, Vec::new());
        off.missed_sessions = Some(PlannedVsDone::Off);
        let mut unread = row(
            "Ulysse",
            RosterAthleteStatus::Shared,
            vec![reason(AttentionKind::PlanEnded, AttentionHorizon::Week)],
        );
        unread.missed_sessions = Some(PlannedVsDone::Unreadable);
        let rows = [off, unread];
        let found = brief_findings(&rows, &[], &BriefSettings::default());
        assert_eq!(
            (found.missed_off, found.missed_unreadable),
            (1, 1),
            "bug: an unchecked athlete was not counted under why"
        );
        assert_eq!(
            found.missed_unchecked(),
            2,
            "bug: the one count the coach is shown is not the sum of both reasons"
        );
        assert_eq!(
            found.items.len(),
            1,
            "bug: an unchecked athlete is still listed for another reason"
        );
        let left_out = found.left_out();
        assert_eq!(
            (left_out.missed_off, left_out.missed_unreadable),
            (1, 1),
            "bug: the run records other counts than the findings"
        );
        assert_eq!(
            left_out.missed_unchecked(),
            2,
            "bug: the run serves another count than the sum of both reasons"
        );
        let unchecked = BriefSettings {
            reasons_off: vec![AttentionKind::PlannedSessionsMissed.as_str().to_owned()],
            ..BriefSettings::default()
        };
        let found = brief_findings(&rows, &[], &unchecked);
        assert_eq!(
            (found.missed_off, found.missed_unreadable),
            (0, 0),
            "bug: a brief that does not check missed sessions counts nobody as unchecked"
        );
    }
}
