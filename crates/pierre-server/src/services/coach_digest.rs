// ABOUTME: The human coach's morning digest: the day's check-ins and the proposals that wait on their call, Valider / Garder
// ABOUTME: A proposal left undecided past 15:00 on the athlete's clock keeps the coach's plan, recorded in the plan's history

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The coach morning digest (carnet#1856).
//!
//! The digest extends the morning brief (carnet#1791) rather than sitting
//! beside it: one morning post per coach (JF, 2026-11-27). Beside the
//! athletes To handle lists, the brief now carries, for every athlete who
//! shares their training with the coach:
//!
//! - **the day's check-in** (carnet#1855): how many answered, how many said
//!   the plan works, who has not answered yet. An answer that reports pain,
//!   illness or a pause already told the coach at once; the digest only
//!   names it again ([`DigestAthlete::alerted_at`]).
//! - **each proposal waiting on the coach**: the dates where the coach's
//!   draft of the athlete's plan — what the thread's agent proposed —
//!   differs from the live plan, from the athlete's today on, each with what
//!   was planned, what is proposed and the evidence line (the check-in
//!   answer, last night as a source measured it when the athlete lets the
//!   coach read their wellness).
//!
//! The coach decides per athlete ([`decide`]): « Valider » publishes the
//! draft through the same entry point as the workspace's Publish button, so
//! the athlete's plan, calendar and room move as they always do; « Garder »
//! puts each listed date back to the live plan, the workspace's own refusal
//! (`date_revert`). Both land in the plan's change history. A « Valider »
//! tells the athlete once, in their room's thread: the proposal was approved,
//! and whether their watch already holds the session (carnet#1858).
//!
//! Silence has a default: once the athlete's clock reaches
//! [`DECISION_HOUR`], a proposal for that day (or an earlier one) is no
//! longer waited on. The hourly sweep ([`silence::keep_plans_at_default`])
//! puts it back to the live plan and records it as `kept_at_default` — the
//! coach's plan stands (Phil, 2026-11-26) — and tells the athlete so, once
//! per draft and latest date it kept.
//!
//! The push that says the digest landed names no athlete: « Check-ins de ce
//! matin · 2 attendent ton avis ». What anyone reported is read once the
//! phone is unlocked.

use std::sync::Arc;

use dravr_tronc::dates::{CivilDate, LocalResolution, Timestamp, Zone};
use pierre_auth::auth::AuthResult;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_CHECK_IN_ANSWER_PLAN_OK, KEY_HUMAN_COACH_DIGEST_CHECK_INS,
    KEY_HUMAN_COACH_DIGEST_DECISION, KEY_HUMAN_COACH_DIGEST_DECISIONS,
    KEY_HUMAN_COACH_DIGEST_DEFAULT_NOTE, KEY_HUMAN_COACH_DIGEST_DURATION,
    KEY_HUMAN_COACH_DIGEST_KEEP, KEY_HUMAN_COACH_DIGEST_NIGHT, KEY_HUMAN_COACH_DIGEST_NOTHING,
    KEY_HUMAN_COACH_DIGEST_TODAY, KEY_HUMAN_COACH_DIGEST_VALIDATE, KEY_HUMAN_COACH_DIGEST_WAITING,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::groups::CoachingGroup;
use pierre_core::models::{CheckInAnswer, CheckInAnswerKind, NotificationRoom, TenantId};
use pierre_database::repositories::{CoachReadClass, CoachReadSurface, PlanChangeSource};
use pierre_memory::training_plans::{PlanWeek, PlannedDay};
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::athlete_notices::{tell_proposal_approved, ProposalNotice};
use pierre_services::coach_plan_draft::{
    coach_plan_view, CoachDraftTarget, CoachPlanView, DraftState,
};
use pierre_services::coach_roster::{roster_access, RosterAccess, RosterAthleteStatus};
use pierre_services::coached_athlete::{coached_athlete_access, CoachedAthleteAccess};
use pierre_tool_runtime::context::ToolExecutionContext;
use pierre_tool_runtime::implementations::coach_session_editor::{revert_draft_date, EditorThread};
use pierre_tool_runtime::implementations::plan_scope::{self, PlanWriter};
use pierre_tool_runtime::implementations::training_plan_drafts::{
    publish_draft_live, DraftPublish, DraftPublishOutcome, PublishNotice, PublishedDraftReport,
};
use pierre_tool_runtime::implementations::training_plans_output::CalendarPushOutcome;
use pierre_tool_runtime::read_subject::{record_coach_read, record_daily_coach_read};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::mcp::host_seams::tool_auth_method;
use crate::mcp::resources::ServerContext;
use crate::routes::coach_roster::RosterRow;
use crate::services::check_in_answer::{answer_lines, last_night, MeasuredNight};
use crate::services::post_delivery::PostAthlete;
use crate::tools::runtime_adapter::into_runtime;

pub(crate) mod silence;

/// The hour of the athlete's clock past which a proposal for their day is no
/// longer waited on: the coach's plan stays (Phil, 2026-11-26).
pub(crate) const DECISION_HOUR: u32 = 15;

/// What the calendar push's notify events name as its trigger when the
/// coach validated a proposal from the digest.
const VALIDATE_TRIGGER: &str = "coach_digest_validate";

/// One athlete who shares their training with the coach, as the digest
/// read them this morning.
#[derive(Debug, Clone)]
pub(crate) struct DigestAthlete {
    /// The athlete.
    pub athlete: Uuid,
    /// Their roster name.
    pub name: String,
    /// The group the coaching gates held in.
    pub group: Uuid,
    /// Their answer to today's check-in on their own calendar, if any.
    pub answer: Option<CheckInAnswer>,
    /// When that answer told the coach at once (pain, illness, a strong pain
    /// or a pause), if it did: the digest never waits on those.
    pub alerted_at: Option<Timestamp>,
    /// Last night as a source measured it; only read while the athlete lets
    /// the coach read their wellness.
    pub night: Option<MeasuredNight>,
    /// What waits on the coach's call on their plan, if anything.
    pub proposal: Option<Proposal>,
}

/// The dates where the coach's draft of an athlete's plan differs from the
/// live plan, from the athlete's today on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proposal {
    /// Each date, ascending.
    pub dates: Vec<ProposedDate>,
    /// When the coach's plan stays on its own: [`DECISION_HOUR`] of the
    /// athlete's today, when one of the dates is today.
    pub decide_by: Option<Timestamp>,
    /// The version of the draft it reads, `<draft_id>:<updated_at millis>`:
    /// a decision tapped on a push naming another version is refused, since
    /// the coach saved the draft again after it.
    pub stamp: String,
}

/// One proposed date: what the live plan holds on it and what the draft
/// holds instead, each session by its workout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ProposedDate {
    /// The date.
    pub date: CivilDate,
    /// Whether it is the athlete's today.
    pub today: bool,
    /// The sessions the live plan holds on it.
    pub planned: Vec<String>,
    /// The sessions the draft holds on it instead.
    pub proposed: Vec<String>,
}

/// What the digest read on the coach's roster this morning.
#[derive(Debug, Clone, Default)]
pub(crate) struct DigestFindings {
    /// Every athlete who shares with the coach and whose coaching gates held,
    /// in roster order.
    pub athletes: Vec<DigestAthlete>,
}

impl DigestFindings {
    /// The athletes whose proposals wait on the coach.
    pub(crate) fn proposals(&self) -> impl Iterator<Item = (&DigestAthlete, &Proposal)> {
        self.athletes
            .iter()
            .filter_map(|athlete| athlete.proposal.as_ref().map(|p| (athlete, p)))
    }

    /// How many athletes' proposals wait on the coach.
    pub(crate) fn pending(&self) -> usize {
        self.proposals().count()
    }

    /// The lines the brief's model reads beside To handle's: one per
    /// proposal and one per athlete who has not answered the check-in, in
    /// the shape of To handle's lines.
    pub(crate) fn model_lines(&self) -> Vec<String> {
        let proposals = self.proposals().map(|(athlete, proposal)| {
            let first = proposal.dates.first();
            let horizon = if first.is_some_and(|date| date.today) {
                "today"
            } else {
                "this week"
            };
            let sessions = |sessions: &[String]| sessions.join(" + ");
            format!(
                "- {} · {horizon} · proposal_waiting_on_you · planned: {}, proposed: {}, dates: {}",
                athlete.name,
                first.map_or_else(String::new, |date| sessions(&date.planned)),
                first.map_or_else(String::new, |date| sessions(&date.proposed)),
                proposal.dates.len()
            )
        });
        let waiting = self
            .athletes
            .iter()
            .filter(|athlete| athlete.answer.is_none())
            .map(|athlete| format!("- {} · today · no_check_in_yet", athlete.name));
        proposals.chain(waiting).collect()
    }
}

/// The digest in the coach's words: what the brief appends and what the
/// native app draws.
#[derive(Debug, Clone, Serialize)]
pub struct DigestView {
    /// The day's check-ins.
    pub check_ins: CheckInTally,
    /// The proposals that wait on the coach, one per athlete.
    pub decisions: Vec<DecisionView>,
    /// The lock-screen-safe count the push carries.
    pub pending: u32,
}

/// The day's check-ins across the athletes who share with the coach.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CheckInTally {
    /// How many share with the coach.
    pub sharing: u32,
    /// How many answered today.
    pub answered: u32,
    /// How many said the plan works.
    pub plan_ok: u32,
    /// Who has not answered yet.
    pub waiting: Vec<AthleteRef>,
    /// Who reported pain, illness or a pause: the coach was told at once.
    pub alerted: Vec<AlertedAthlete>,
}

/// An athlete who reported pain, illness or a pause, with what they said and
/// when the coach was told.
#[derive(Debug, Clone, Serialize)]
pub struct AlertedAthlete {
    /// The athlete.
    pub athlete_user_id: Uuid,
    /// Their roster name.
    pub name: String,
    /// Their answer in the coach's words.
    pub report: String,
    /// When the coach was told.
    pub alerted_at: Timestamp,
}

/// An athlete as the digest names them.
#[derive(Debug, Clone, Serialize)]
pub struct AthleteRef {
    /// The athlete.
    pub athlete_user_id: Uuid,
    /// Their roster name.
    pub name: String,
}

/// One athlete's proposal as the coach decides it.
#[derive(Debug, Clone, Serialize)]
pub struct DecisionView {
    /// The athlete.
    pub athlete_user_id: Uuid,
    /// Their roster name.
    pub name: String,
    /// Each proposed date, ascending.
    pub dates: Vec<ProposedDateView>,
    /// Their check-in answer today, when they gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_in: Option<CheckInAnswerKind>,
    /// The evidence line: the answer in the coach's words and last night as
    /// a source measured it; absent with neither.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// « Valider 3 × 8 »: publishes the proposal.
    pub validate_label: String,
    /// « Garder 4 × 8 »: keeps the coach's plan on every listed date.
    pub keep_label: String,
    /// When the coach's plan stays on its own, when a date is today.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decide_by: Option<Timestamp>,
}

/// One proposed date as the coach reads it.
#[derive(Debug, Clone, Serialize)]
pub struct ProposedDateView {
    /// The date.
    pub date: CivilDate,
    /// Whether it is the athlete's today.
    pub today: bool,
    /// What the live plan holds, in words.
    pub planned: String,
    /// What the draft proposes, in words.
    pub proposed: String,
}

/// The coach's words for the digest.
#[derive(Clone, Copy)]
pub(crate) struct DigestWords<'w> {
    /// The server strings.
    pub strings: &'w MessagingStringsRegistry,
    /// The coach's locale.
    pub locale: &'w str,
}

impl DigestWords<'_> {
    fn get(&self, key: &str) -> String {
        self.strings.get(key, self.locale)
    }

    fn render(&self, key: &str, args: &[&str]) -> String {
        self.strings.render(key, self.locale, args)
    }

    /// Sessions in words: each workout joined, or « rien de prévu ».
    fn sessions(&self, sessions: &[String]) -> String {
        if sessions.is_empty() {
            self.get(KEY_HUMAN_COACH_DIGEST_NOTHING)
        } else {
            sessions.join(" + ")
        }
    }

    /// The date in words: « aujourd'hui », else the date.
    fn date(&self, date: &ProposedDateView) -> String {
        if date.today {
            self.get(KEY_HUMAN_COACH_DIGEST_TODAY)
        } else {
            date.date.to_string()
        }
    }

    /// Last night: « nuit 5 h 40, Garmin Forerunner 965 ».
    fn night(&self, night: &MeasuredNight) -> String {
        let hours = (night.minutes / 60).to_string();
        let minutes = format!("{:02}", night.minutes % 60);
        let asleep = self.render(KEY_HUMAN_COACH_DIGEST_DURATION, &[&hours, &minutes]);
        let source = night.attribution.as_deref().unwrap_or(&night.source);
        self.render(KEY_HUMAN_COACH_DIGEST_NIGHT, &[&asleep, source])
    }

    /// The evidence line of `athlete`: their answer, then last night.
    fn evidence(&self, athlete: &DigestAthlete) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(answer) = &athlete.answer {
            parts.push(answer_lines(self.strings, self.locale, answer).join(" · "));
        }
        if let Some(night) = &athlete.night {
            parts.push(self.night(night));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

impl DigestFindings {
    /// The digest in `words`.
    pub(crate) fn view(&self, words: DigestWords<'_>) -> DigestView {
        let reference = |athlete: &DigestAthlete| AthleteRef {
            athlete_user_id: athlete.athlete,
            name: athlete.name.clone(),
        };
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let check_ins = CheckInTally {
            sharing: count(self.athletes.len()),
            answered: count(self.athletes.iter().filter(|a| a.answer.is_some()).count()),
            plan_ok: count(
                self.athletes
                    .iter()
                    .filter(|a| {
                        a.answer
                            .as_ref()
                            .is_some_and(|answer| answer.kind() == CheckInAnswerKind::PlanOk)
                    })
                    .count(),
            ),
            waiting: self
                .athletes
                .iter()
                .filter(|a| a.answer.is_none())
                .map(reference)
                .collect(),
            alerted: self
                .athletes
                .iter()
                .filter_map(|a| {
                    let (answer, alerted_at) = a.answer.as_ref().zip(a.alerted_at)?;
                    Some(AlertedAthlete {
                        athlete_user_id: a.athlete,
                        name: a.name.clone(),
                        report: answer_lines(words.strings, words.locale, answer).join(" · "),
                        alerted_at,
                    })
                })
                .collect(),
        };
        let decisions: Vec<DecisionView> = self
            .proposals()
            .map(|(athlete, proposal)| decision_view(words, athlete, proposal))
            .collect();
        DigestView {
            check_ins,
            pending: count(decisions.len()),
            decisions,
        }
    }
}

/// One athlete's proposal in `words`. The labels name the first date's
/// sessions: today's when today is proposed.
fn decision_view(
    words: DigestWords<'_>,
    athlete: &DigestAthlete,
    proposal: &Proposal,
) -> DecisionView {
    let dates: Vec<ProposedDateView> = proposal
        .dates
        .iter()
        .map(|date| ProposedDateView {
            date: date.date,
            today: date.today,
            planned: words.sessions(&date.planned),
            proposed: words.sessions(&date.proposed),
        })
        .collect();
    let (planned, proposed) = dates.first().map_or_else(
        || (String::new(), String::new()),
        |first| (first.planned.clone(), first.proposed.clone()),
    );
    DecisionView {
        athlete_user_id: athlete.athlete,
        name: athlete.name.clone(),
        dates,
        check_in: athlete.answer.as_ref().map(CheckInAnswer::kind),
        evidence: words.evidence(athlete),
        validate_label: words.render(KEY_HUMAN_COACH_DIGEST_VALIDATE, &[&proposed]),
        keep_label: words.render(KEY_HUMAN_COACH_DIGEST_KEEP, &[&planned]),
        decide_by: proposal.decide_by,
    }
}

impl DigestView {
    /// What the brief appends, word for word, before its links: the check-in
    /// tally, who has not answered, then each proposal with its evidence and
    /// what silence does. Empty when nobody shares with the coach.
    pub(crate) fn appendix(&self, words: DigestWords<'_>) -> Vec<String> {
        let mut lines = Vec::new();
        let tally = &self.check_ins;
        if tally.sharing == 0 {
            return lines;
        }
        let plan_ok_words = words.get(KEY_CHECK_IN_ANSWER_PLAN_OK);
        lines.push(words.render(
            KEY_HUMAN_COACH_DIGEST_CHECK_INS,
            &[
                &tally.answered.to_string(),
                &tally.sharing.to_string(),
                &tally.plan_ok.to_string(),
                &plan_ok_words,
            ],
        ));
        if !tally.waiting.is_empty() {
            let names: Vec<&str> = tally.waiting.iter().map(|a| a.name.as_str()).collect();
            lines.push(words.render(KEY_HUMAN_COACH_DIGEST_WAITING, &[&names.join(", ")]));
        }
        if self.decisions.is_empty() {
            return lines;
        }
        lines.push(String::new());
        lines.push(words.get(KEY_HUMAN_COACH_DIGEST_DECISIONS));
        let mut today_waits = false;
        for decision in &self.decisions {
            for date in &decision.dates {
                let when = words.date(date);
                lines.push(words.render(
                    KEY_HUMAN_COACH_DIGEST_DECISION,
                    &[&decision.name, &when, &date.proposed, &date.planned],
                ));
            }
            if let Some(evidence) = &decision.evidence {
                lines.push(format!("  {evidence}"));
            }
            today_waits |= decision.decide_by.is_some();
        }
        if today_waits {
            lines.push(words.render(
                KEY_HUMAN_COACH_DIGEST_DEFAULT_NOTE,
                &[&DECISION_HOUR.to_string()],
            ));
        }
        lines
    }
}

/// [`DECISION_HOUR`] of `date` on `zone`'s clock; the first of a doubled
/// hour, `None` for one the clocks skip.
pub(crate) fn decision_deadline(zone: &Zone, date: CivilDate) -> Option<Timestamp> {
    match zone.resolve(date.and_hms(DECISION_HOUR, 0, 0).ok()?) {
        LocalResolution::Single(at) | LocalResolution::Ambiguous(at, _) => Some(at),
        LocalResolution::None => None,
    }
}

/// The sessions `weeks` hold on `date`, by their workout.
fn sessions_on(weeks: &[PlanWeek], date: &str) -> Vec<String> {
    weeks
        .iter()
        .flat_map(|week| week.days.iter())
        .filter(|day| day.date == date)
        .map(|day: &PlannedDay| day.workout.trim().to_owned())
        .collect()
}

/// What waits on the coach in `view`, from `today` on, at `zone`.
pub(crate) fn proposal_of(view: &CoachPlanView, today: CivilDate, zone: &Zone) -> Option<Proposal> {
    let draft = view.draft.as_ref()?;
    let live = view
        .live
        .as_ref()
        .map_or(&[][..], |live| live.weeks.as_slice());
    proposal_over(view.proposed_dates(), live, &draft.weeks, today, zone).map(|over| Proposal {
        dates: over.dates,
        decide_by: over.decide_by,
        stamp: proposal_stamp(&draft.state),
    })
}

/// The version a proposal read from the draft at `state` carries.
fn proposal_stamp(state: &DraftState) -> String {
    format!("{}:{}", state.draft_id, state.updated_at.epoch_millis())
}

/// The dates a draft proposes and when the coach's silence decides them,
/// before the draft's version is known.
struct ProposalOver {
    dates: Vec<ProposedDate>,
    decide_by: Option<Timestamp>,
}

/// What waits on the coach among the `proposed` dates, from `today` on, at
/// `zone`: each with the sessions the `live` weeks and the `draft` weeks hold.
fn proposal_over(
    proposed: Vec<CivilDate>,
    live: &[PlanWeek],
    draft: &[PlanWeek],
    today: CivilDate,
    zone: &Zone,
) -> Option<ProposalOver> {
    let dates: Vec<ProposedDate> = proposed
        .into_iter()
        .filter(|date| *date >= today)
        .map(|date| {
            let key = date.to_string();
            ProposedDate {
                date,
                today: date == today,
                planned: sessions_on(live, &key),
                proposed: sessions_on(draft, &key),
            }
        })
        .collect();
    if dates.is_empty() {
        return None;
    }
    let decide_by = dates
        .iter()
        .any(|date| date.today)
        .then(|| decision_deadline(zone, today))
        .flatten();
    Some(ProposalOver { dates, decide_by })
}

/// The `proposed` dates the coach's silence has decided at `now`: every
/// proposed date before the athlete's `today`, and today itself once
/// [`DECISION_HOUR`] has passed on their clock.
pub(crate) fn dates_past_decision(
    proposed: Vec<CivilDate>,
    today: CivilDate,
    zone: &Zone,
    now: Timestamp,
) -> Vec<CivilDate> {
    let today_decided = decision_deadline(zone, today).is_some_and(|deadline| now >= deadline);
    proposed
        .into_iter()
        .filter(|date| *date < today || (*date == today && today_decided))
        .collect()
}

/// The ids of `groups`.
fn group_ids(groups: &[CoachingGroup]) -> Vec<Uuid> {
    groups.iter().map(|group| group.id).collect()
}

/// The coaching gates for `athlete` in one of `groups`: the first group
/// whose gates hold, `None` when none does.
///
/// # Errors
///
/// The repository error when the gates cannot be read: an unreadable gate is
/// not a refusal.
async fn gated(
    resources: &ServerContext,
    coach: Uuid,
    athlete: Uuid,
    groups: &[Uuid],
) -> AppResult<Option<CoachedAthleteAccess>> {
    for group in groups {
        if let Ok(access) =
            coached_athlete_access(&resources.common.repos, coach, athlete, *group).await?
        {
            return Ok(Some(access));
        }
    }
    Ok(None)
}

/// What the digest reads on `rows`, the roster as To handle reads it.
///
/// `refused` are the sharers the coach-read gate refused. Each athlete whose
/// sleep it reads goes on their who-read-my-data log under `surface`, once
/// a day.
pub(crate) async fn read_digest(
    resources: &ServerContext,
    coach: Uuid,
    rows: &[RosterRow],
    refused: &[Uuid],
    surface: CoachReadSurface,
    now: Timestamp,
) -> DigestFindings {
    let mut findings = DigestFindings::default();
    // A sharer with no source connected still checks in and has a plan.
    let sharers: Vec<&RosterRow> = rows
        .iter()
        .filter(|row| {
            row.status != RosterAthleteStatus::NoCoachConsent && !refused.contains(&row.user_id)
        })
        .collect();
    for row in sharers {
        let groups = row
            .groups
            .iter()
            .filter_map(|g| Uuid::parse_str(&g.id).ok())
            .collect::<Vec<_>>();
        let access = match gated(resources, coach, row.user_id, &groups).await {
            Ok(Some(access)) => access,
            Ok(None) => continue,
            Err(e) => {
                warn!(error = %e, "Coach digest: an athlete's coaching gates are unreadable");
                continue;
            }
        };
        findings
            .athletes
            .push(read_athlete(resources, coach, &access, surface, now).await);
    }
    findings
}

/// One sharer as the digest reads them.
async fn read_athlete(
    resources: &ServerContext,
    coach: Uuid,
    access: &CoachedAthleteAccess,
    surface: CoachReadSurface,
    now: Timestamp,
) -> DigestAthlete {
    let repos = &resources.common.repos;
    let athlete = access.athlete_user_id;
    let zone = athlete_zone(repos, athlete).await;
    let today = zone.date_at(now);
    let stored = match repos
        .check_in_answers
        .answer_on(access.tenant, athlete, today)
        .await
    {
        Ok(stored) => stored,
        Err(e) => {
            warn!(error = %e, "Coach digest: an athlete's check-in answer is unreadable");
            None
        }
    };
    let night = if access.consents.wellness_read {
        read_night(resources, coach, access, surface, now).await
    } else {
        None
    };
    let target = CoachDraftTarget::new(access.tenant, athlete, coach);
    let proposal = match coach_plan_view(repos, &target).await {
        Ok(view) => proposal_of(&view, today, &zone),
        Err(e) => {
            warn!(error = %e, "Coach digest: the coach's draft of an athlete's plan is unreadable");
            None
        }
    };
    DigestAthlete {
        athlete,
        name: access.display_name.clone(),
        group: access.group.id,
        alerted_at: stored.as_ref().and_then(|stored| stored.coach_alerted_at),
        answer: stored.map(|stored| stored.answer),
        night,
        proposal,
    }
}

/// Last night of the athlete `access` names, recorded on their log as a
/// wellness read first: a read that cannot be recorded is not made.
async fn read_night(
    resources: &ServerContext,
    coach: Uuid,
    access: &CoachedAthleteAccess,
    surface: CoachReadSurface,
    now: Timestamp,
) -> Option<MeasuredNight> {
    if let Err(e) = record_daily_coach_read(
        &resources.common.repos,
        access,
        coach,
        surface.as_str(),
        CoachReadClass::Wellness,
    )
    .await
    {
        warn!(error = %e, "Coach digest: a wellness read could not be recorded; it was not made");
        return None;
    }
    let athlete = PostAthlete {
        user_id: access.athlete_user_id,
        tenant_id: access.tenant,
    };
    last_night(resources, athlete, now).await
}

/// The coach's call on one athlete's proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// « Valider »: the proposal becomes the athlete's plan.
    Validate,
    /// « Garder »: the coach's plan stays on every proposed date.
    Keep,
}

impl Decision {
    /// The decision as the notify event names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Validate => "validate",
            Self::Keep => "keep",
        }
    }
}

/// What a decision came to.
#[derive(Debug)]
pub(crate) enum Decided {
    /// The draft was published: the dates it proposed are the plan now.
    Validated {
        /// The dates the digest listed.
        dates: Vec<CivilDate>,
        /// What the publish did.
        report: Box<PublishedDraftReport>,
    },
    /// Each listed date was put back to the live plan.
    Kept {
        /// The dates put back.
        dates: Vec<CivilDate>,
    },
    /// The athlete's plan moved under the draft: nothing was published. The
    /// coach resolves it in the athlete's workspace.
    Conflict(DraftState),
    /// The proposal the decision named is not the one waiting: the coach
    /// saved the draft again since the push that offered it. Nothing was
    /// decided.
    ProposalChanged,
    /// Nothing of the athlete's plan waits on the coach.
    NothingPending,
    /// The coach may not act for this athlete.
    NotCoached,
}

/// Decide, as the coach `auth` names, the proposal waiting on `athlete`.
///
/// The coaching gates run again first: the athlete must share their training
/// with the coach in a group the coach still coaches. The read is recorded on
/// the athlete's log as the morning brief's before anything of theirs is read.
/// With `proposal`, the version a lock-screen push offered, a proposal of
/// another version is [`Decided::ProposalChanged`] and left alone.
///
/// # Errors
///
/// `external_transport` for an outside client; the repository and publish
/// errors otherwise.
pub(crate) async fn decide(
    resources: &Arc<ServerContext>,
    auth: &AuthResult,
    athlete: Uuid,
    decision: Decision,
    proposal: Option<&str>,
) -> AppResult<Decided> {
    if auth.acts_for_outside_client() {
        return Err(plan_scope::external_write_error("plan"));
    }
    let coach = auth.user_id;
    let repos = &resources.common.repos;
    let groups = match roster_access(repos, coach).await? {
        RosterAccess::Granted(groups) => groups,
        RosterAccess::NoCoachAccess(_) | RosterAccess::NotACoach => return Ok(Decided::NotCoached),
    };
    let Some(access) = gated(resources, coach, athlete, &group_ids(&groups)).await? else {
        return Ok(Decided::NotCoached);
    };
    record_coach_read(
        repos,
        &access,
        coach,
        CoachReadSurface::MorningBrief.as_str(),
        CoachReadClass::Training,
    )
    .await?;
    let zone = athlete_zone(repos, athlete).await;
    let today = zone.date_at(Timestamp::now());
    let target = CoachDraftTarget::new(access.tenant, athlete, coach);
    let view = coach_plan_view(repos, &target).await?;
    let Some(waiting) = proposal_of(&view, today, &zone) else {
        return Ok(Decided::NothingPending);
    };
    if proposal.is_some_and(|offered| offered != waiting.stamp) {
        return Ok(Decided::ProposalChanged);
    }
    let proposal = waiting;
    let dates: Vec<CivilDate> = proposal.dates.iter().map(|date| date.date).collect();
    let decided = match decision {
        Decision::Validate => validate(resources, auth, &access, &target, &proposal).await?,
        Decision::Keep => keep(resources, auth, &access, &target, dates.clone()).await?,
    };
    if matches!(decided, Decided::Validated { .. } | Decided::Kept { .. }) {
        info!(
            target: "notify",
            event = "coach_digest.decided",
            user_id = %coach,
            tenant_id = %access.tenant,
            decision = decision.as_str(),
            dates = dates.len(),
            "a human coach decided a proposal from the morning digest"
        );
    }
    Ok(decided)
}

/// Publish the coach's draft, as the workspace's Publish button does, and
/// tell the athlete in their room's thread that the proposal was approved.
///
/// An athlete with no copy of the room's chat has no thread to open: the
/// publish's own notice tells them instead, so they are told once either way.
async fn validate(
    resources: &Arc<ServerContext>,
    auth: &AuthResult,
    access: &CoachedAthleteAccess,
    target: &CoachDraftTarget,
    proposal: &Proposal,
) -> AppResult<Decided> {
    let dates: Vec<CivilDate> = proposal.dates.iter().map(|date| date.date).collect();
    let thread = room_thread(resources, access).await;
    let notice = if thread.is_some() {
        PublishNotice::Caller
    } else {
        PublishNotice::Publish
    };
    let coach_tenant = coach_home(resources, auth.user_id).await?;
    let athlete_key = access.athlete_user_id.to_string();
    // The push runs as the coach's own push_training_plan naming the athlete
    // would: only the coach reads this answer, so the call is said to be a
    // direct message (carnet#1422).
    let context = ToolExecutionContext::new(
        auth.user_id,
        Some(coach_tenant),
        into_runtime(resources),
        tool_auth_method(auth),
    )
    .with_turn_direct_message(true);
    let outcome = publish_draft_live(
        &context,
        &DraftPublish {
            target,
            group_id: access.group.id,
            overwrite: false,
            athlete: Some(athlete_key.as_str()),
            trigger: VALIDATE_TRIGGER,
            source: PlanChangeSource::Coach,
            notice,
        },
    )
    .await?;
    Ok(match outcome {
        DraftPublishOutcome::Published(mut report) => {
            if let Some(conversation_id) = thread {
                let session = proposal
                    .dates
                    .first()
                    .map_or_else(String::new, session_named);
                report.published.athlete_notified = tell_proposal_approved(
                    &resources.common.repos,
                    resources.common.notification_service.as_ref(),
                    &ProposalNotice {
                        tenant: access.tenant,
                        athlete: access.athlete_user_id,
                        proposal_id: &report.published.draft_id,
                        coach: auth.user_id,
                        session: &session,
                        watch_updated: watch_holds(&report.calendar_push, &dates),
                        conversation_id: &conversation_id,
                        room: NotificationRoom::Group(access.group.id),
                    },
                )
                .await;
            }
            Decided::Validated { dates, report }
        }
        DraftPublishOutcome::Conflict(state) => Decided::Conflict(state),
        DraftPublishOutcome::NoDraft => Decided::NothingPending,
    })
}

/// Put each of `dates` back to the live plan, as the workspace's refusal
/// does: each lands in the plan's history as `date_revert`.
async fn keep(
    resources: &Arc<ServerContext>,
    auth: &AuthResult,
    access: &CoachedAthleteAccess,
    target: &CoachDraftTarget,
    dates: Vec<CivilDate>,
) -> AppResult<Decided> {
    let thread = EditorThread {
        target: target.clone(),
        group: access.group.id,
        writer: PlanWriter {
            agent_id: None,
            tenant: coach_home(resources, auth.user_id).await?,
            user_id: auth.user_id,
        },
    };
    let runtime = into_runtime(resources);
    for date in dates.clone() {
        revert_draft_date(&runtime, &thread, date).await?;
    }
    Ok(Decided::Kept { dates })
}

/// The athlete's copy of their room's chat, which a notice about a proposal
/// opens; `None` when they hold none there, or it cannot be read (logged).
async fn room_thread(resources: &ServerContext, access: &CoachedAthleteAccess) -> Option<String> {
    match resources
        .common
        .repos
        .chat
        .find_group_conversation(
            &access.athlete_user_id.to_string(),
            access.tenant,
            &access.group.id.to_string(),
        )
        .await
    {
        Ok(Some(conversation)) => Some(conversation.id),
        Ok(None) => {
            debug!(athlete_user_id = %access.athlete_user_id, group_id = %access.group.id, "Coach digest: the athlete holds no copy of the room's chat");
            None
        }
        Err(e) => {
            warn!(error = %e, athlete_user_id = %access.athlete_user_id, "Coach digest: the athlete's room thread is unreadable");
            None
        }
    }
}

/// The session a proposed date is about, as a notice names it: what the
/// draft holds there, or what it takes away from a date it empties.
fn session_named(date: &ProposedDate) -> String {
    let sessions = if date.proposed.is_empty() {
        &date.planned
    } else {
        &date.proposed
    };
    sessions.join(" + ")
}

/// Whether the calendar push left the athlete's watch holding the plan on
/// every one of `dates`: it ran to the end, and no entry on them failed or
/// was left alone.
fn watch_holds(push: &CalendarPushOutcome, dates: &[CivilDate]) -> bool {
    let CalendarPushOutcome::Pushed { report } = push else {
        return false;
    };
    !report.cancelled
        && !report
            .failed
            .iter()
            .any(|entry| dates.contains(&entry.date))
        && !report
            .skipped
            .iter()
            .any(|entry| dates.contains(&entry.date))
}

/// The coach's home tenant.
async fn coach_home(resources: &ServerContext, coach: Uuid) -> AppResult<TenantId> {
    resources
        .common
        .repos
        .tenants
        .first_for_user(coach)
        .await?
        .ok_or_else(|| AppError::not_found("Your tenant"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dravr_tronc::dates::civil_clock::resolve_zone;
    use pierre_memory::training_plans::{parse_plan_date, WeekStatus};
    use serde_json::json;

    fn day(date: &str, workout: &str) -> PlannedDay {
        serde_json::from_value(json!({ "date": date, "sport": "run", "workout": workout })).unwrap()
    }

    fn week(days: Vec<PlannedDay>) -> PlanWeek {
        PlanWeek {
            id: "w".to_owned(),
            tenant_id: "t".to_owned(),
            user_id: "a".to_owned(),
            plan_id: "p".to_owned(),
            week_start: "2026-11-30".to_owned(),
            focus: String::new(),
            phase_index: None,
            days,
            status: WeekStatus::Active,
            supersedes_id: None,
            adjustment_reason: String::new(),
            author_agent_id: None,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    fn date(raw: &str) -> CivilDate {
        parse_plan_date(raw).unwrap()
    }

    fn at(raw: &str) -> Timestamp {
        Timestamp::parse_from_rfc3339(raw).unwrap()
    }

    #[test]
    fn a_proposal_lists_the_dates_from_today_with_what_was_planned_and_what_is_proposed() {
        let zone = resolve_zone(Some("America/Toronto"));
        let live = [week(vec![
            day("2026-11-30", "4 × 8"),
            day("2026-12-01", "Easy"),
        ])];
        let draft = [week(vec![
            day("2026-11-30", "Long"),
            day("2026-12-01", "3 × 8"),
        ])];
        let proposed = vec![date("2026-11-30"), date("2026-12-01")];
        let proposal = proposal_over(proposed, &live, &draft, date("2026-12-01"), &zone)
            .expect("today is proposed");
        assert_eq!(
            proposal.dates,
            vec![ProposedDate {
                date: date("2026-12-01"),
                today: true,
                planned: vec!["Easy".to_owned()],
                proposed: vec!["3 × 8".to_owned()],
            }],
            "bug: a past proposed date was listed, or a date's sessions were misread"
        );
        assert_eq!(
            proposal.decide_by,
            Some(at("2026-12-01T20:00:00Z")),
            "bug: the coach's plan does not stay at 15:00 on the athlete's clock"
        );
        let later = proposal_over(
            vec![date("2026-12-02")],
            &live,
            &draft,
            date("2026-12-01"),
            &zone,
        )
        .expect("a later date is proposed");
        assert_eq!(
            later.decide_by, None,
            "bug: a proposal with no date today has a deadline today"
        );
        assert!(
            later.dates[0].planned.is_empty() && later.dates[0].proposed.is_empty(),
            "bug: a date neither plan holds names a session"
        );
    }

    #[test]
    fn silence_decides_today_only_from_fifteen_hours_and_every_earlier_date_at_once() {
        let zone = resolve_zone(Some("America/Toronto"));
        let proposed = || vec![date("2026-11-30"), date("2026-12-01"), date("2026-12-02")];
        let today = date("2026-12-01");
        assert_eq!(
            dates_past_decision(proposed(), today, &zone, at("2026-12-01T19:59:00Z")),
            vec![date("2026-11-30")],
            "bug: today was decided before 15:00, or a past date was still waited on"
        );
        assert_eq!(
            dates_past_decision(proposed(), today, &zone, at("2026-12-01T20:00:00Z")),
            vec![date("2026-11-30"), date("2026-12-01")],
            "bug: today was still waited on at 15:00, or a later date was decided"
        );
    }
}
