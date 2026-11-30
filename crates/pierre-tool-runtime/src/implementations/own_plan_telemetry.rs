// ABOUTME: Notify telemetry of the self-coached athlete's Plan tab, the eight plan.self.* events (carnet#1845)
// ABOUTME: What they add, change, move and call on their own plan, how they answer their agent's proposals, how « Envoyer » goes

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The athlete's own plan, measured (carnet#1845)
//!
//! Each event fires once per write that changed something, after it is
//! saved: a refused or unchanged write emits nothing, except a refused send
//! review or send, whose refusal is the answer measured. They are product
//! tier, like the coach's plan events, so the raw ids ride inline (the
//! `PostHog` sink hashes them) beside kinds, counts and causes only: no plan
//! id, no date, no workout name and no provider error text.
//!
//! A session's `sport_family` is the plan card's own reading of its sport
//! ([`plan_card::family_sport`]): `ride`, `run` or `swim`, `other` for a sport no family
//! is written for, `none` for a rest entry. An `origin` is the client's own
//! word for where the athlete acted, `unstated` when it names none or one
//! this server does not know.

use std::collections::BTreeSet;

use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_contremaitre::evidence_strings::EvidenceChipKind;
use pierre_core::errors::AppResult;
use pierre_core::models::periodization::SportFamily;
use pierre_database::repositories::{PlanChangeKind, PlanChangeQuery};
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::PlannedDay;
use pierre_services::coach_plan_draft::CoachDraftTarget;
use pierre_services::plan_calendar_push::{FailedEntry, PushReport};
use pierre_services::plan_card::{self, DayCard, PlanCard};
use serde::Deserialize;
use tracing::{info, warn};

use super::coach_session_editor::OwnPlan;
use super::training_plan_push::{OwnSendRefusal, PendingSend};

/// The `provider` of a send or review that names no calendar.
const NO_PROVIDER: &str = "none";

/// How far back the plan's history is read for the agent's save that made a
/// proposal, newest first.
const PROPOSAL_LOOKBACK: u32 = 100;

/// Where the athlete added a session from, as their client names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddOrigin {
    /// An Idées row's « Ajouter le … ».
    Idea,
    /// An idea dropped on a date.
    IdeaDropped,
    /// An idea opened in the day sheet first, « Modifier avant d'ajouter ».
    IdeaEdited,
    /// A date's « + Séance ».
    DaySheet,
    /// The client named none, or one this server does not know.
    #[default]
    #[serde(other)]
    Unstated,
}

impl AddOrigin {
    /// The origin as the event reports it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Idea => "idea",
            Self::IdeaDropped => "idea_dropped",
            Self::IdeaEdited => "idea_edited",
            Self::DaySheet => "day_sheet",
            Self::Unstated => "unstated",
        }
    }
}

/// Where the athlete moved a session from, as their client names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveOrigin {
    /// Dropped on the calendar.
    Drag,
    /// The editor's date field, « Déplacer ».
    Sheet,
    /// The move toast's « Annuler », which moves it back.
    Undo,
    /// The client named none, or one this server does not know.
    #[default]
    #[serde(other)]
    Unstated,
}

impl MoveOrigin {
    /// The origin as the event reports it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Drag => "drag",
            Self::Sheet => "sheet",
            Self::Undo => "undo",
            Self::Unstated => "unstated",
        }
    }
}

/// How an added session was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddSource {
    /// Built from a workout family.
    Family,
    /// Written by hand.
    Hand,
    /// A rest entry.
    Rest,
}

impl AddSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Family => "family",
            Self::Hand => "hand",
            Self::Rest => "rest",
        }
    }
}

/// What the athlete's write did to a session already on their plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionChange {
    /// Rebuilt from a workout family.
    Family,
    /// Rewritten by hand.
    Hand,
    /// Made a rest entry.
    Rest,
    /// Taken out.
    Removed,
    /// « Annuler » took out a session they added.
    UndoAdd,
    /// « Annuler » put the session back as it stood before their first edit.
    UndoEdit,
}

impl SessionChange {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Family => "family",
            Self::Hand => "hand",
            Self::Rest => "rest",
            Self::Removed => "removed",
            Self::UndoAdd => "undo_add",
            Self::UndoEdit => "undo_edit",
        }
    }
}

/// How the athlete answered a proposal of their agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalAnswer {
    /// It went onto their live plan.
    Accepted,
    /// It was dropped from their overlay, the live plan untouched.
    Refused,
}

impl ProposalAnswer {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Refused => "refused",
        }
    }
}

/// The family of a session whose sport label is `sport`, `rest` when it is a
/// rest entry: as the plan card reads it, `other` for a sport no family is
/// written for, `none` for a rest entry.
pub(crate) fn sport_family(sport: &str, rest: bool) -> &'static str {
    if rest {
        return "none";
    }
    plan_card::family_sport(sport).map_or("other", SportFamily::as_str)
}

/// The family of `day`, as [`sport_family`] reads it.
pub(crate) fn day_family(day: &PlannedDay) -> &'static str {
    sport_family(&day.sport, day.is_rest())
}

/// What one add the athlete made from their Plan tab was.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionAdded {
    /// Where they added it from.
    pub(crate) origin: AddOrigin,
    /// How it was made.
    pub(crate) source: AddSource,
    /// The session's family ([`sport_family`]).
    pub(crate) sport_family: &'static str,
    /// Whether this add laid their first plan.
    pub(crate) started_plan: bool,
    /// The session's date.
    pub(crate) date: CivilDate,
    /// The athlete's today.
    pub(crate) today: CivilDate,
}

/// `plan.self.session_added`: the athlete added a session to their own plan.
pub(crate) fn session_added(own: &OwnPlan, added: SessionAdded) {
    let days_ahead = (added.date - added.today).num_days();
    info!(
        target: "notify",
        event = "plan.self.session_added",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        origin = added.origin.as_str(),
        source = added.source.as_str(),
        sport_family = added.sport_family,
        started_plan = added.started_plan,
        days_ahead = days_ahead,
        "athlete added a session to their own plan"
    );
}

/// `plan.self.session_changed`: the athlete changed a session of their own
/// plan, `sport_family` the family of the session written, or of the one
/// taken out.
pub(crate) fn session_changed(own: &OwnPlan, change: SessionChange, sport_family: &str) {
    info!(
        target: "notify",
        event = "plan.self.session_changed",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        change = change.as_str(),
        sport_family = sport_family,
        "athlete changed a session of their own plan"
    );
}

/// `plan.self.session_moved`: the athlete moved a session of their own plan
/// from `from` to `to`.
pub(crate) fn session_moved(
    own: &OwnPlan,
    origin: MoveOrigin,
    from: CivilDate,
    to: CivilDate,
    sport_family: &str,
) {
    let days_shifted = (to - from).num_days();
    info!(
        target: "notify",
        event = "plan.self.session_moved",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        origin = origin.as_str(),
        days_shifted = days_shifted,
        sport_family = sport_family,
        "athlete moved a session of their own plan"
    );
}

/// Where a session's evidence stands as the plan card reads it, the server's
/// copy of the clients' `evidenceCallReason`: `outside` when it sits outside
/// its family's evidence (the stronger of the two), `convention` when it
/// rests on coaching convention, `none` otherwise and for a rest entry.
fn call_reason(day: &DayCard) -> &'static str {
    if day.rest {
        return "none";
    }
    if day.outside || day.outside_evidence.is_some() {
        return "outside";
    }
    if day
        .evidence
        .as_ref()
        .is_some_and(|evidence| evidence.kind == EvidenceChipKind::Convention)
    {
        return "convention";
    }
    "none"
}

/// `plan.self.call_set`: the athlete made or took off their own call.
///
/// `made` says which, on session `position` of `date`; its reason is read from
/// `live`, their live plan's card after the write.
pub fn call_set(
    own: &OwnPlan,
    made: bool,
    live: Option<&PlanCard>,
    date: CivilDate,
    position: u32,
) {
    let dated = date.to_string();
    let reason: &str = live
        .into_iter()
        .flat_map(|card| &card.weeks)
        .flat_map(|week| &week.days)
        .find(|day| day.date == dated && day.position == position)
        .map_or("none", call_reason);
    info!(
        target: "notify",
        event = "plan.self.call_set",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        made = made,
        reason = reason,
        "athlete made or took off their own call on a session"
    );
}

/// `plan.self.proposal_made`: the athlete's agent saved a change nobody asked
/// for into their own overlay, changing `dates` dates. Nothing for a coach's
/// draft or a save that changed no date.
pub(crate) fn proposal_made(target: &CoachDraftTarget, dates: usize) {
    if !target.is_own() || dates == 0 {
        return;
    }
    info!(
        target: "notify",
        event = "plan.self.proposal_made",
        user_id = %target.athlete(),
        tenant_id = %target.tenant(),
        dates = dates,
        "athlete's agent proposed a change to their own plan"
    );
}

/// The whole minutes since the newest save of the athlete's agent that
/// proposed any of `dates`, `None` when the plan's history holds none.
///
/// # Errors
///
/// The repository error of the history read.
async fn minutes_open(
    repos: &RepositoryRegistry,
    own: &OwnPlan,
    dates: &[CivilDate],
) -> AppResult<Option<i64>> {
    let changes = repos
        .plan_change_events
        .list_plan_changes(&PlanChangeQuery {
            tenant: own.tenant,
            athlete: own.athlete,
            coach: own.athlete,
            before: None,
            limit: PROPOSAL_LOOKBACK,
        })
        .await?;
    Ok(changes
        .iter()
        .find(|change| {
            change.kind == PlanChangeKind::AgentDraft
                && change.dates.iter().any(|date| dates.contains(date))
        })
        .map(|change| (Timestamp::now() - change.created_at).num_minutes().max(0)))
}

/// `plan.self.proposal_answered`: the athlete answered their agent's proposal.
///
/// The proposal covers `dates`. `minutes_open` is left out when the plan's
/// history holds no save that proposed it, or cannot be read.
pub async fn proposal_answered(
    repos: &RepositoryRegistry,
    own: &OwnPlan,
    answer: ProposalAnswer,
    dates: &[CivilDate],
) {
    let minutes_open = match minutes_open(repos, own, dates).await {
        Ok(minutes) => minutes,
        Err(error) => {
            warn!(
                user_id = %own.athlete,
                error = %error,
                "the proposal's history could not be read; its minutes open are left out"
            );
            None
        }
    };
    info!(
        target: "notify",
        event = "plan.self.proposal_answered",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        answer = answer.as_str(),
        dates = dates.len(),
        minutes_open = minutes_open,
        "athlete answered a proposal of their agent's"
    );
}

/// What a send review found, as `plan.self.send_reviewed` reports it.
#[derive(Debug, Clone, Copy)]
pub struct SendReviewed<'review> {
    /// The calendar the send would write; `None` while there is none, or one
    /// still to choose.
    pub provider: Option<&'review str>,
    /// The N of « Envoyer (N) »: the dates the send would change, those
    /// edited on the calendar left out.
    pub count: usize,
    /// The dates the athlete changed on the calendar since Dravr wrote them.
    pub edited_on_provider: usize,
}

/// `plan.self.send_reviewed`: the athlete opened the review of « Envoyer »,
/// answered `outcome` (`ready`, or a refusal's reason code).
fn emit_send_reviewed(own: &OwnPlan, outcome: &str, reviewed: SendReviewed<'_>) {
    info!(
        target: "notify",
        event = "plan.self.send_reviewed",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        outcome = outcome,
        provider = reviewed.provider.unwrap_or(NO_PROVIDER),
        count = reviewed.count,
        edited_on_provider = reviewed.edited_on_provider,
        "athlete opened the review of their send"
    );
}

/// `plan.self.send_reviewed` for a review that answered: `ready`.
pub fn send_reviewed(own: &OwnPlan, reviewed: SendReviewed<'_>) {
    emit_send_reviewed(own, "ready", reviewed);
}

/// `plan.self.send_reviewed` for a review refused with `refused`: its reason
/// code, no provider, both counts 0.
pub fn send_review_refused(own: &OwnPlan, refused: &OwnSendRefusal) {
    let none = SendReviewed {
        provider: None,
        count: 0,
        edited_on_provider: 0,
    };
    emit_send_reviewed(own, refused.reason(), none);
}

/// What a send did, as `plan.self.sent` reports it.
#[derive(Debug, Clone, Copy)]
struct Sent<'report> {
    outcome: &'report str,
    provider: &'report str,
    created: usize,
    updated: usize,
    removed: usize,
    skipped: usize,
    replaced: usize,
    failed: usize,
    failure: &'report str,
    pending_after: usize,
}

fn emit_sent(own: &OwnPlan, sent: Sent<'_>) {
    info!(
        target: "notify",
        event = "plan.self.sent",
        user_id = %own.athlete,
        tenant_id = %own.tenant,
        outcome = sent.outcome,
        provider = sent.provider,
        created = sent.created,
        updated = sent.updated,
        removed = sent.removed,
        skipped = sent.skipped,
        replaced = sent.replaced,
        failed = sent.failed,
        failure = sent.failure,
        pending_after = sent.pending_after,
        "athlete sent their own plan to their calendar"
    );
}

/// The cause of every entry in `failed`: theirs when they share one, `mixed`
/// when they differ, `none` when nothing failed.
fn failure_of(failed: &[FailedEntry]) -> &'static str {
    let mut causes = failed.iter().map(|entry| entry.cause);
    let Some(first) = causes.next() else {
        return "none";
    };
    if causes.all(|cause| cause == first) {
        first.as_str()
    } else {
        "mixed"
    }
}

/// `sent` when nothing failed, `failed` when entries failed and none was
/// written, `partial` when some were.
fn sent_outcome(report: &PushReport) -> &'static str {
    let written = report.created + report.updated + report.removed;
    match (report.failed.is_empty(), written) {
        (true, _) => "sent",
        (false, 0) => "failed",
        (false, _) => "partial",
    }
}

/// How many distinct dates `dates` names.
fn distinct_dates(dates: impl IntoIterator<Item = CivilDate>) -> usize {
    dates.into_iter().collect::<BTreeSet<CivilDate>>().len()
}

/// `plan.self.sent`: what the athlete's « Envoyer » did, as `report` says.
///
/// It overwrote the dates of `replaced` they had edited on the calendar, each
/// counted once however often the client named it, and left `after` pending.
pub fn sent(own: &OwnPlan, report: &PushReport, replaced: &[CivilDate], after: &PendingSend) {
    let replaced = distinct_dates(replaced.iter().copied());
    let pending_after = distinct_dates(after.entries.iter().map(|key| key.date));
    emit_sent(
        own,
        Sent {
            outcome: sent_outcome(report),
            provider: &report.provider,
            created: report.created,
            updated: report.updated,
            removed: report.removed,
            skipped: report.skipped.len(),
            replaced,
            failed: report.failed.len(),
            failure: failure_of(&report.failed),
            pending_after,
        },
    );
}

/// `plan.self.sent` for a send refused with `refused`: its reason code, no
/// provider, every count 0.
pub fn send_refused(own: &OwnPlan, refused: &OwnSendRefusal) {
    emit_sent(
        own,
        Sent {
            outcome: refused.reason(),
            provider: NO_PROVIDER,
            created: 0,
            updated: 0,
            removed: 0,
            skipped: 0,
            replaced: 0,
            failed: 0,
            failure: "none",
            pending_after: 0,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use pierre_memory::training_plans::parse_plan_date;
    use pierre_services::plan_calendar_push::FailureCause;
    use serde_json::json;

    /// A body naming `origin`, or none.
    #[derive(Debug, Deserialize)]
    struct AddBody {
        #[serde(default)]
        origin: AddOrigin,
    }

    #[derive(Debug, Deserialize)]
    struct MoveBody {
        #[serde(default)]
        origin: MoveOrigin,
    }

    fn add(body: serde_json::Value) -> AddOrigin {
        serde_json::from_value::<AddBody>(body)
            .expect("bug: an add body's origin never refuses the body")
            .origin
    }

    fn moved(body: serde_json::Value) -> MoveOrigin {
        serde_json::from_value::<MoveBody>(body)
            .expect("bug: a move body's origin never refuses the body")
            .origin
    }

    #[test]
    fn an_add_origin_reads_each_known_word_and_unstated_for_any_other() {
        for origin in [
            AddOrigin::Idea,
            AddOrigin::IdeaDropped,
            AddOrigin::IdeaEdited,
            AddOrigin::DaySheet,
            AddOrigin::Unstated,
        ] {
            assert_eq!(
                add(json!({ "origin": origin.as_str() })),
                origin,
                "bug: the client's word {} reads as itself",
                origin.as_str()
            );
        }
        assert_eq!(
            add(json!({})),
            AddOrigin::Unstated,
            "bug: a body naming no origin reads as unstated"
        );
        assert_eq!(
            add(json!({ "origin": "calendar_widget" })),
            AddOrigin::Unstated,
            "bug: an origin a newer client names reads as unstated, never a refusal"
        );
    }

    #[test]
    fn a_move_origin_reads_each_known_word_and_unstated_for_any_other() {
        for origin in [
            MoveOrigin::Drag,
            MoveOrigin::Sheet,
            MoveOrigin::Undo,
            MoveOrigin::Unstated,
        ] {
            assert_eq!(
                moved(json!({ "origin": origin.as_str() })),
                origin,
                "bug: the client's word {} reads as itself",
                origin.as_str()
            );
        }
        assert_eq!(
            moved(json!({})),
            MoveOrigin::Unstated,
            "bug: a body naming no origin reads as unstated"
        );
        assert_eq!(
            moved(json!({ "origin": "keyboard" })),
            MoveOrigin::Unstated,
            "bug: an origin a newer client names reads as unstated, never a refusal"
        );
    }

    #[test]
    fn a_sessions_family_is_the_plan_cards_and_none_for_a_rest_entry() {
        assert_eq!(sport_family("ride", false), "ride", "bug: a ride is a ride");
        assert_eq!(
            sport_family("gravel", false),
            "ride",
            "bug: a gravel ride is a ride, as the plan card reads it"
        );
        assert_eq!(
            sport_family("trail run", false),
            "run",
            "bug: a trail run is a run, as the plan card reads it"
        );
        assert_eq!(sport_family("swim", false), "swim", "bug: a swim is a swim");
        assert_eq!(
            sport_family("yoga", false),
            "other",
            "bug: a sport no family is written for is other"
        );
        assert_eq!(
            sport_family("run", true),
            "none",
            "bug: a rest entry has no family, whatever its sport label"
        );
        let rest: PlannedDay =
            serde_json::from_value(json!({ "date": "2026-12-01", "sport": "rest", "workout": "" }))
                .expect("fixture: a stored rest entry deserializes");
        assert_eq!(day_family(&rest), "none", "bug: a rest entry has no family");
    }

    fn date(text: &str) -> CivilDate {
        parse_plan_date(text).expect("fixture: a plan date parses")
    }

    fn failed(cause: FailureCause) -> FailedEntry {
        FailedEntry {
            external_id: "key".to_owned(),
            date: date("2026-12-01"),
            name: "Easy 40".to_owned(),
            error: "the provider's own words".to_owned(),
            cause,
        }
    }

    #[test]
    fn a_sends_failure_is_its_one_cause_mixed_or_none() {
        assert_eq!(
            failure_of(&[]),
            "none",
            "bug: a send where nothing failed has no failure"
        );
        assert_eq!(
            failure_of(&[
                failed(FailureCause::ProviderRefused),
                failed(FailureCause::ProviderRefused)
            ]),
            "provider_refused",
            "bug: entries failing for one cause read as that cause"
        );
        assert_eq!(
            failure_of(&[
                failed(FailureCause::ProviderUnreachable),
                failed(FailureCause::Internal)
            ]),
            "mixed",
            "bug: entries failing for different causes read as mixed"
        );
    }

    #[test]
    fn a_send_is_sent_partial_or_failed_by_what_it_wrote() {
        let mut report = PushReport {
            created: 2,
            ..PushReport::default()
        };
        assert_eq!(
            sent_outcome(&report),
            "sent",
            "bug: a send where nothing failed is sent"
        );
        report.failed.push(failed(FailureCause::ProviderRefused));
        assert_eq!(
            sent_outcome(&report),
            "partial",
            "bug: a send that wrote some entries and failed others is partial"
        );
        report.created = 0;
        assert_eq!(
            sent_outcome(&report),
            "failed",
            "bug: a send that wrote nothing and failed is failed"
        );
    }

    #[test]
    fn a_dates_count_names_each_date_once() {
        let named = [date("2026-12-01"), date("2026-12-03"), date("2026-12-01")];
        assert_eq!(
            distinct_dates(named),
            2,
            "bug: a date the client named twice is counted once"
        );
        assert_eq!(distinct_dates([]), 0, "bug: no date named counts none");
    }
}
