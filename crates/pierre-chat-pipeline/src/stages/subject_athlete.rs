// ABOUTME: A human coach's thread bound to one athlete — the coach gates re-run every turn, then the athlete's coach view
// ABOUTME: Refused, one line and nothing of the athlete; granted, how the thread works, their roster line, plan, draft and linked wellness
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # The athlete a coach's thread works on (carnet#1070)
//!
//! A group's human coach opens one thread per coached athlete from Group
//! info. Every turn in it is about that athlete, never about the coach who
//! writes it, so prompt assembly skips the sender's own context — their
//! connected providers, dossier, playbooks, commitments and
//! plan — and runs this stage in its place.
//!
//! The coaching gates run again on every turn
//! ([`coached_athlete_access`]): a consent withdrawn, a member who left, a
//! coach detached or whose coach access is off, or an athlete now in two
//! tenants ends the coach's access on the next turn. Refused, the prompt
//! carries one line saying so and why, and nothing of the athlete — not even
//! the thread's own earlier turns, whose tool results read them
//! ([`resolve_withholding_history`], carnet#1168).
//! Granted, it carries the coach's view of them:
//!
//! - who the athlete is, that the thread is the coach's private workspace for
//!   their plan, and how drafts, publishing and conflicts work;
//! - their roster line, projected exactly as `get_roster_overview` lists it,
//!   so form arrives banded as a share of their own fitness;
//! - their live season and the coach's draft, with where the draft stands;
//! - their wellness, only under the athlete's `wellness_read` grant: the data
//!   tools that read it, and the newest readings the coach's link filed
//!   ([`read_linked_wellness`]); without the grant, that only the athlete
//!   shares it, and where.
//!
//! What the block reads of the athlete is on the athlete's own record
//! (carnet#1445), as a `coach_thread` read, once per class per turn: a
//! training row when the gates let the turn through, before their plan is
//! read ([`resolve`], which the turn runs once), and a wellness row when the
//! coach's link has wellness of theirs to read, before it is read
//! ([`block`], which the turn's prompt is built from once). A row that cannot
//! be written withholds what it would have recorded: the turn is refused, or
//! goes on without the wellness.
//!
//! Never their dossier, memory or commitments, and never
//! another member's data. The plan block that follows (stage 7f.2) is the
//! athlete's too: the coach's draft over their live weeks, or their live
//! season ([`GrantedSubject::plan_shown`]).
//!
//! What the thread says is filed on nobody's account: no extracted fact
//! (`TurnStanding::files_on_sender`) or playbook advice
//! (`TurnSeat::sender_is_subject`). The plan tools write the athlete's draft.
//! A write onto the coach's own account is composed apart from the thread,
//! from the coach's message alone, on a turn they sent (`clean_room`,
//! carnet#2041), and withheld (`TurnSeat::AthleteThread`) on a turn the
//! platform composed. A turn the gates refuse holds the coach's private
//! seat instead (`group_subject::turn_standing`, carnet#1511 call 30): no
//! athlete tool is offered that every call would refuse.

use std::fmt::Write as _;

use dravr_tronc::dates::civil_clock::UTC_MINUTE;
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_core::errors::{AppResult, ErrorCode};
use pierre_core::models::{CarriedRead, ConversationSubject, TenantId};
use pierre_core::untrusted::{display_line, ROSTER_NAME_MAX_CHARS};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::{ConversationRecord, MessageRecord};
use pierre_database::repositories::{CoachReadClass, CoachReadSurface};
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::{GoalRace, PlanWeek, TrainingPlan};
use pierre_providers::backend_resolver::brand_name;
use pierre_services::athlete_clock::athlete_today;
use pierre_services::coach_plan_draft::{coach_plan_view, CoachDraftTarget, CoachPlanView};
use pierre_services::coached_athlete::{
    coached_athlete_access, CoachedAthleteAccess, CoachedAthleteRefusal,
};
use pierre_services::linked_wellness::{
    read_linked_wellness, wellness_link, LinkedWellness, LINKED_WELLNESS_DAYS,
};
use pierre_tool_runtime::read_subject::{self, record_coach_read, DataClass, WELLNESS_GRANT_WHERE};
use tracing::{info, warn};
use uuid::Uuid;

use crate::ChatPipelineContext;

/// Heads the block, granted or refused.
const HEADING: &str = "\n\n## The athlete this thread works on\n\n";

/// What a refused thread's block says on a turn the platform composed: one
/// sentence for every cause, naming nobody.
const UNREAD_ON_PLATFORM_TURN: &str =
    "Nothing of this thread's athlete can be read on this turn: no tool here reads them.";

/// Why the coach may not act for the thread's athlete on this turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubjectRefusal {
    /// A coaching gate refused.
    Gate(CoachedAthleteRefusal),
    /// The gates could not be asked: the sender's id does not parse, or a
    /// repository read failed. Nothing of the athlete is shown.
    Unconfirmed,
}

impl SubjectRefusal {
    /// The one line a refused turn carries. The gates that fail before the
    /// athlete is shown to be the coach's name nobody.
    fn line(&self) -> String {
        let why = match self {
            Self::Gate(CoachedAthleteRefusal::NoCoachAccess) => {
                "the person writing is the group's coach of record, but their coach access is \
                 off, so the athlete's data cannot be read"
                    .to_owned()
            }
            Self::Gate(CoachedAthleteRefusal::NotGroupCoach) => {
                "the person writing no longer coaches the group they coached this athlete in"
                    .to_owned()
            }
            Self::Gate(CoachedAthleteRefusal::NotAMember) => {
                "this athlete is no longer a member of the group they were coached in".to_owned()
            }
            Self::Gate(CoachedAthleteRefusal::CoachSharingRevoked { athlete, group }) => format!(
                "{} has stopped sharing their data with the coach of '{}' — they can share it \
                 again with `/group consent coach yes`",
                name(athlete),
                name(group)
            ),
            Self::Gate(CoachedAthleteRefusal::AthleteOwesTerms { athlete }) => format!(
                "{} has not yet agreed to Dravr's Terms and Privacy Policy, so their data is not \
                 shared with anyone until they do",
                name(athlete)
            ),
            Self::Gate(CoachedAthleteRefusal::NoTenant { athlete }) => format!(
                "{} belongs to no tenant, so there is nowhere to keep their plan",
                name(athlete)
            ),
            Self::Gate(CoachedAthleteRefusal::SeveralTenants { athlete }) => format!(
                "{} belongs to several tenants, so their plan would show on one of their \
                 surfaces and be missing on another",
                name(athlete)
            ),
            Self::Unconfirmed => {
                "the coach's access to this athlete could not be confirmed on this turn".to_owned()
            }
        };
        format!(
            "The coach can no longer act for this thread's athlete: {why}. Say so plainly, and \
             read, plan or save nothing for them here."
        )
    }
}

/// The coach may act for the thread's athlete on this turn, and what of
/// their plan the turn shows.
#[derive(Debug)]
pub(crate) struct GrantedSubject {
    access: CoachedAthleteAccess,
    coach: Uuid,
    /// The athlete's live season and the coach's draft over it; `None` when
    /// they could not be read on this turn (logged).
    view: Option<CoachPlanView>,
    today: CivilDate,
}

impl GrantedSubject {
    /// The athlete's one home tenant, where their plan lives.
    pub(crate) const fn tenant(&self) -> TenantId {
        self.access.tenant
    }

    /// The athlete.
    pub(crate) const fn athlete(&self) -> Uuid {
        self.access.athlete_user_id
    }

    /// The read of the athlete the thread's block makes, through the coach's
    /// view by `coach`: their plan and draft, which no peer sharing covers
    /// (carnet#1511 call 23), and their wellness too while they grant it,
    /// which the block's wellness section may carry (call 19).
    pub(crate) fn carried_read(&self, coach: Uuid) -> CarriedRead {
        let read = CarriedRead::coach(self.access.athlete_user_id, self.access.group.id, coach)
            .beyond_activities();
        if self.access.consents.wellness_read {
            read.wellness()
        } else {
            read
        }
    }

    /// The athlete's civil date.
    pub(crate) const fn today(&self) -> CivilDate {
        self.today
    }

    /// The plan the turn's plan block shows: the coach's draft over the
    /// athlete's live weeks when the coach holds one, otherwise the
    /// athlete's live season; `None` with neither.
    pub(crate) fn plan_shown(&self) -> Option<(&TrainingPlan, &[PlanWeek])> {
        let view = self.view.as_ref()?;
        match (&view.draft, &view.live) {
            (Some(draft), _) => Some((&draft.plan, draft.weeks.as_slice())),
            (None, Some(live)) => Some((&live.plan, live.weeks.as_slice())),
            (None, None) => None,
        }
    }
}

/// What a turn in a coach's thread about one athlete may show of them.
#[derive(Debug)]
pub(crate) enum SubjectTurn {
    /// The gates let the coach act for the athlete.
    Granted(Box<GrantedSubject>),
    /// They no longer do.
    Refused(SubjectRefusal),
}

/// Whether `sender` may act for `subject`'s athlete, asked of the coaching
/// gates now. A repository failure refuses: nothing of the athlete is shown
/// on a turn whose access could not be confirmed.
pub(crate) async fn subject_access(
    repos: &RepositoryRegistry,
    subject: ConversationSubject,
    sender: &str,
) -> Result<(CoachedAthleteAccess, Uuid), SubjectRefusal> {
    let Ok(coach) = parse_uuid(sender) else {
        return Err(SubjectRefusal::Unconfirmed);
    };
    match coached_athlete_access(repos, coach, subject.athlete_user_id, subject.group_id).await {
        Ok(Ok(access)) => Ok((access, coach)),
        Ok(Err(refused)) => {
            info!(
                athlete = %subject.athlete_user_id,
                group_id = %subject.group_id,
                reason = refused.reason(),
                "coach's athlete thread: the coaching gates refused this turn"
            );
            Err(SubjectRefusal::Gate(refused))
        }
        Err(e) => {
            warn!(
                athlete = %subject.athlete_user_id,
                group_id = %subject.group_id,
                error = %e,
                "coach's athlete thread: the coaching gates could not be read; nothing of the athlete is shown"
            );
            Err(SubjectRefusal::Unconfirmed)
        }
    }
}

/// The turn's standing in a coach's thread about one athlete, or `None` for
/// every other conversation.
pub(crate) async fn resolve(
    repos: &RepositoryRegistry,
    conv: &ConversationRecord,
    sender: &str,
) -> Option<SubjectTurn> {
    let subject = conv.subject()?;
    let (access, coach) = match subject_access(repos, subject, sender).await {
        Ok(granted) => granted,
        Err(refused) => return Some(SubjectTurn::Refused(refused)),
    };
    // The turn reads the athlete's training from here on — their plan and
    // draft, their roster line — so their record names it first, once for
    // the turn (carnet#1445). A row that cannot be written refuses the turn.
    if let Err(e) = record_coach_read(
        repos,
        &access,
        coach,
        CoachReadSurface::CoachThread.as_str(),
        CoachReadClass::Training,
    )
    .await
    {
        warn!(
            athlete = %subject.athlete_user_id,
            group_id = %subject.group_id,
            error = %e,
            "coach's athlete thread: the read could not be recorded on the athlete's record; nothing of the athlete is shown"
        );
        return Some(SubjectTurn::Refused(SubjectRefusal::Unconfirmed));
    }
    let target = CoachDraftTarget::new(access.tenant, access.athlete_user_id, coach);
    let view = match coach_plan_view(repos, &target).await {
        Ok(view) => Some(view),
        // Not served over this transport: the turn goes on without the plan.
        Err(e) if e.code == ErrorCode::UnavailableOverTransport => None,
        Err(e) => {
            warn!(error = %e, "coach's athlete thread: the athlete's plan could not be read");
            None
        }
    };
    let today = athlete_today(repos, access.athlete_user_id).await;
    Some(SubjectTurn::Granted(Box::new(GrantedSubject {
        access,
        coach,
        view,
        today,
    })))
}

/// [`resolve`], and once the gates refuse — the athlete stopped sharing, left
/// the group, or the coach was detached — keep of `history` only the row
/// `current` names, the coach's new message (carnet#1168).
///
/// The thread stays the coach's own record to read, but what the athlete
/// shared is no longer the agent's input: no earlier tool result that read
/// them, no earlier reply quoting them, no room words of theirs the coach
/// quoted — not even on the new message, whose quote was checked before
/// these gates ran again (carnet#1249). Prompt assembly withholds the
/// thread's compaction summaries on the same refusal.
pub(crate) async fn resolve_withholding_history(
    repos: &RepositoryRegistry,
    conv: &ConversationRecord,
    sender: &str,
    history: &mut Vec<MessageRecord>,
    current: &str,
) -> Option<SubjectTurn> {
    let turn = resolve(repos, conv, sender).await;
    if matches!(turn, Some(SubjectTurn::Refused(_))) {
        history.retain(|row| row.id == current);
        // The kept row's rail holds its author marker and any quote. A prompt
        // reads only the quote from it, and the refusal withholds that too.
        for row in history.iter_mut() {
            row.content_blocks = None;
        }
    }
    turn
}

/// The prompt block for the turn: one line when refused, the coach's view of
/// the athlete when granted.
///
/// On a turn the platform composed (`platform`: a routine about the athlete,
/// carnet#1886) the block never says why a thread is refused, nor whether
/// the athlete shares their wellness: the post lands on the coach's phone
/// unasked, and would announce a consent the athlete changed.
pub(crate) async fn block(ctx: &ChatPipelineContext, turn: &SubjectTurn, platform: bool) -> String {
    match turn {
        SubjectTurn::Refused(_) if platform => format!("{HEADING}{UNREAD_ON_PLATFORM_TURN}"),
        SubjectTurn::Refused(refused) => format!("{HEADING}{}", refused.line()),
        SubjectTurn::Granted(granted) => {
            let training = roster_line(ctx, granted).await;
            let wellness = wellness(ctx, granted).await;
            let shown = wellness.as_ref().map(|readings| {
                let brand = brand_name(ctx.tool_runtime.provider_registry(), &readings.provider)
                    .unwrap_or(&readings.provider);
                (brand, readings)
            });
            // The tools that read the athlete here, from what each declares:
            // a read added later is named without a prompt edit.
            let registry = ctx.tool_runtime.tool_registry();
            let readable = Readable {
                training: registry.chat_callable_of_class(DataClass::Training),
                wellness: registry.chat_callable_of_class(DataClass::Wellness),
            };
            granted_block(granted, &training, shown, &readable, platform)
        }
    }
}

/// The chat-callable tools that read the thread's athlete, by class.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Readable {
    /// They read the athlete's training.
    training: Vec<String>,
    /// They read the athlete's wellness, under their wellness grant.
    wellness: Vec<String>,
}

/// The athlete's training, as the coach's roster lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RosterLine {
    /// The roster's projection of their snapshot, as JSON.
    Training(String),
    /// They connect no training source.
    NoSource,
    /// Not read: the build carries no group tools, or the read failed.
    Unread,
}

/// The athlete's roster line — the projection `get_roster_overview` lists
/// for them, from the same snapshot.
#[cfg(feature = "tools-groups")]
async fn roster_line(ctx: &ChatPipelineContext, granted: &GrantedSubject) -> RosterLine {
    use pierre_tool_runtime::group_fitness::fetch_member_snapshots;
    use pierre_tool_runtime::implementations::group_roster::project_training;

    let athlete = granted.athlete();
    match ctx
        .repos
        .provider_connections
        .get_for_user(athlete, None)
        .await
    {
        Ok(connections) if connections.is_empty() => return RosterLine::NoSource,
        Ok(_) => {}
        Err(e) => {
            warn!(error = %e, "coach's athlete thread: the athlete's sources could not be read");
            return RosterLine::Unread;
        }
    }
    let snapshots = fetch_member_snapshots(&ctx.tool_runtime, &[athlete], granted.tenant()).await;
    let Some(snapshot) = snapshots.first() else {
        return RosterLine::Unread;
    };
    match serde_json::to_string(&project_training(snapshot)) {
        Ok(json) => RosterLine::Training(json),
        Err(e) => {
            warn!(error = %e, "coach's athlete thread: the roster line did not serialise");
            RosterLine::Unread
        }
    }
}

/// Without group tools there is no roster to project from.
#[cfg(not(feature = "tools-groups"))]
async fn roster_line(_ctx: &ChatPipelineContext, _granted: &GrantedSubject) -> RosterLine {
    RosterLine::Unread
}

/// The wellness the coach's link filed under the athlete's `wellness_read`
/// consent, or `None` without that consent or a confirmed link (or when it
/// could not be read or recorded).
async fn wellness(ctx: &ChatPipelineContext, granted: &GrantedSubject) -> Option<LinkedWellness> {
    match recorded_wellness(ctx, granted).await {
        Ok(wellness) => wellness,
        Err(e) => {
            warn!(
                error = %e,
                "coach's athlete thread: the linked wellness could not be read or recorded; it is left out"
            );
            None
        }
    }
}

/// [`wellness`]: with a link to read through, the read goes on the athlete's
/// record first, as the turn's one wellness row (carnet#1445) — the prompt is
/// built once per turn — and only then is it read. A row that cannot be
/// written reads nothing.
async fn recorded_wellness(
    ctx: &ChatPipelineContext,
    granted: &GrantedSubject,
) -> AppResult<Option<LinkedWellness>> {
    let Some(link) = wellness_link(
        &ctx.repos,
        granted.coach,
        granted.athlete(),
        granted.access.group.id,
    )
    .await?
    else {
        return Ok(None);
    };
    record_coach_read(
        &ctx.repos,
        &granted.access,
        granted.coach,
        CoachReadSurface::CoachThread.as_str(),
        CoachReadClass::Wellness,
    )
    .await?;
    read_linked_wellness(
        &ctx.repos,
        ctx.tool_runtime.provider_registry().as_ref(),
        &link,
        Timestamp::now(),
    )
    .await
    .map(Some)
}

/// A person, group or agent name as it may enter the prompt: one line,
/// defanged, bounded.
fn name(raw: &str) -> String {
    display_line(raw, ROSTER_NAME_MAX_CHARS)
}

/// What a season is aimed at, as the block says it: its race and date, or
/// that the athlete started it with no race yet (carnet#1841).
fn aimed_at(race: Option<&GoalRace>) -> String {
    race.map_or_else(
        || "no goal race yet".to_owned(),
        |race| format!("aimed at {} on {}", name(&race.name), race.date),
    )
}

/// The block for a granted turn. `wellness` is the linked wellness with the
/// brand of the platform it came through; `readable` names the tools that
/// read the athlete in this thread. The wellness ones are named only while
/// the athlete shares their wellness with the coach — the same grant the
/// linked wellness is read under; otherwise the block says who turns it on,
/// and where.
fn granted_block(
    granted: &GrantedSubject,
    training: &RosterLine,
    wellness: Option<(&str, &LinkedWellness)>,
    readable: &Readable,
    platform: bool,
) -> String {
    let athlete = name(&granted.access.display_name);
    let group = name(&granted.access.group.name);
    let mut out = String::with_capacity(2_048);
    out.push_str(HEADING);
    let _ = write!(
        out,
        "The person writing is {athlete}'s coach, not {athlete}. This thread is the coach's \
         private workspace for {athlete}'s training plan, opened from the group '{group}'; \
         {athlete} does not read it.\n\n\
         - Plan and calendar tools act on {athlete} by default: leave `athlete` out. Another \
         athlete's plan is never worked on here: call `answer_privately` when it is offered, \
         so the coach is answered privately.\n\
         - Every plan save is a draft {athlete} cannot see. It reaches them only when the \
         coach publishes it with `publish_training_plan`, and publishing notifies {athlete}. \
         A publish that would overwrite a week {athlete} changed since it was drafted, or a \
         season {athlete} re-laid, is refused and names each such week; publish over them \
         with `overwrite_athlete_changes` only when the coach says to.\n\
         - Data tools act on {athlete} by default: leave `athlete` out. They read {athlete}'s \
         training under {athlete}'s consent: {training_reads}. {wellness_reads} {own_account}\n",
        training_reads = readable.training.join(", "),
        wellness_reads = if platform {
            platform_wellness_reads(&athlete, granted.access.consents.wellness_read, readable)
        } else {
            wellness_reads(&athlete, granted.access.consents.wellness_read, readable)
        },
        own_account = own_account(&athlete, platform),
    );
    training_section(&mut out, &athlete, training);
    plan_section(&mut out, &athlete, granted.view.as_ref());
    if let Some((brand, wellness)) = wellness {
        wellness_section(&mut out, &athlete, brand, wellness);
    }
    out
}

/// What the granted block says of the athlete's wellness: the tools that
/// read it when `shared`, the athlete's grant to the coach; else that none
/// does, and where only the athlete shares it.
fn wellness_reads(athlete: &str, shared: bool, readable: &Readable) -> String {
    let wellness = read_subject::wellness_data();
    if shared {
        format!(
            "{athlete} shares their wellness with the coach ({wellness}), so these read it \
             too: {}.",
            readable.wellness.join(", ")
        )
    } else {
        format!(
            "{athlete} has not shared their wellness with the coach ({wellness}), so no tool \
             here reads it: say so rather than estimating it, and that only {athlete} can share \
             it, {WELLNESS_GRANT_WHERE}."
        )
    }
}

/// What the granted block says of the coach's own account. A turn the coach
/// sent has a clean-room writer (carnet#2041): the coach's own reads answer,
/// save their training and those that scan beyond the athlete, which the
/// coach is answered privately for where the turn offers it (carnet#2048),
/// and a write onto their account is composed apart from the thread, from
/// their message alone, so nothing the thread read of the athlete reaches it.
/// A turn the platform composed has none, and offers neither.
fn own_account(athlete: &str, platform: bool) -> String {
    if platform {
        "The coach's own data is never read on this turn.\n\
         - Nothing said here is saved to the coach's own account: the tools that would write \
         it — facts, notes, follow-ups, commitments, goals, physiology — are not offered on \
         this turn."
            .to_owned()
    } else {
        format!(
            "The coach's reads of their own memory and playbooks answer here; their own \
             training, and a read that would scan other athletes or groups, do not: if the coach \
             asks for those, call `answer_privately` when it is offered, so they are answered \
             privately.\n\
             - Nothing said here is saved to the coach's own account: a write onto it — a fact, \
             note, follow-up, commitment, goal or physiology — is composed apart from this \
             thread, from the coach's own message alone, so nothing this thread read of \
             {athlete} reaches it."
        )
    }
}

/// [`wellness_reads`] on a turn the platform composed: the tools that read
/// the athlete's wellness when `shared`, and nothing at all otherwise. The
/// grant is named in neither case.
fn platform_wellness_reads(athlete: &str, shared: bool, readable: &Readable) -> String {
    if shared {
        format!(
            "These read {athlete}'s wellness too: {}.",
            readable.wellness.join(", ")
        )
    } else {
        String::new()
    }
}

fn training_section(out: &mut String, athlete: &str, training: &RosterLine) {
    match training {
        RosterLine::Training(json) => {
            let _ = write!(
                out,
                "\n### {athlete}'s training, as the coach's roster shows it\n\n{json}\n\n\
                 `form` is a share of {athlete}'s own fitness: never compare it with another \
                 athlete's, and never read it as an absolute number.\n"
            );
        }
        RosterLine::NoSource => {
            let _ = write!(
                out,
                "\n### {athlete}'s training\n\n{athlete} connects no training source yet, so \
                 there is no training to read.\n"
            );
        }
        RosterLine::Unread => {}
    }
}

fn plan_section(out: &mut String, athlete: &str, view: Option<&CoachPlanView>) {
    let _ = write!(out, "\n### {athlete}'s plan\n\n");
    let Some(view) = view else {
        let _ = writeln!(out, "{athlete}'s plan could not be read on this turn.");
        return;
    };
    match &view.live {
        Some(live) => {
            let _ = writeln!(
                out,
                "Live season: {}, {} week(s) stored.",
                aimed_at(live.plan.goal_race.as_ref()),
                live.weeks.len()
            );
        }
        None => {
            let _ = writeln!(out, "{athlete} has no live season yet.");
        }
    }
    let Some(draft) = &view.draft else {
        let _ = writeln!(
            out,
            "The coach holds no draft of it: the next plan save opens one.\n\
             The training plan section below is {athlete}'s live season."
        );
        return;
    };
    let drafted = if draft.drafted_weeks.is_empty() {
        "none yet (the outline only)".to_owned()
    } else {
        draft.drafted_weeks.join(", ")
    };
    let _ = writeln!(
        out,
        "The coach's draft (unpublished): {}; last saved {}; weeks drafted: {drafted}.",
        aimed_at(draft.plan.goal_race.as_ref()),
        draft.state.updated_at.format_with(&UTC_MINUTE),
    );
    let state = &draft.state;
    if state.is_clear() {
        let _ = writeln!(out, "Publishing it now overwrites nothing of {athlete}'s.");
    }
    if !state.conflicts.is_empty() {
        let weeks: Vec<&str> = state
            .conflicts
            .iter()
            .map(|conflict| conflict.week_start.as_str())
            .collect();
        let _ = writeln!(
            out,
            "Publishing it now would replace {athlete}'s own changes to the week(s) of {}: \
             {athlete} changed them after the coach drafted them.",
            weeks.join(", ")
        );
    }
    if state.season_relaid {
        let _ = writeln!(
            out,
            "{athlete}'s season was re-laid after the draft began, so the drafted weeks may no \
             longer fit it."
        );
    }
    let _ = writeln!(
        out,
        "The training plan section below is the coach's draft over {athlete}'s live weeks."
    );
}

fn wellness_section(out: &mut String, athlete: &str, brand: &str, wellness: &LinkedWellness) {
    let _ = write!(
        out,
        "\n### {athlete}'s wellness, through the coach's {brand} link\n\n"
    );
    if wellness.is_empty() {
        let _ = writeln!(
            out,
            "{athlete} lets the link sync their wellness, but it filed none in the last \
             {LINKED_WELLNESS_DAYS} days."
        );
        return;
    }
    let mut readings: Vec<String> = Vec::new();
    if let Some(hrv) = wellness.hrv_ms {
        readings.push(format!("HRV {:.0} ms ({})", hrv.value, hrv.date));
    }
    if let Some(rhr) = wellness.resting_heart_rate {
        readings.push(format!(
            "resting heart rate {} bpm ({})",
            rhr.value, rhr.date
        ));
    }
    if let Some(sleep) = wellness.sleep_seconds {
        readings.push(format!(
            "sleep {}h{:02} (night ending {})",
            sleep.value / 3_600,
            (sleep.value % 3_600) / 60,
            sleep.date
        ));
    }
    if let Some(weight) = wellness.weight_kg {
        readings.push(format!("weight {:.1} kg ({})", weight.value, weight.date));
    }
    let _ = writeln!(
        out,
        "Newest in the last {LINKED_WELLNESS_DAYS} days: {}.",
        readings.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_before_the_membership_gate_names_nobody() {
        for refusal in [
            SubjectRefusal::Gate(CoachedAthleteRefusal::NoCoachAccess),
            SubjectRefusal::Gate(CoachedAthleteRefusal::NotGroupCoach),
            SubjectRefusal::Gate(CoachedAthleteRefusal::NotAMember),
            SubjectRefusal::Unconfirmed,
        ] {
            let line = refusal.line();
            assert!(
                line.starts_with("The coach can no longer act for this thread's athlete: "),
                "{line}"
            );
            assert_eq!(line.lines().count(), 1, "one line: {line}");
        }
    }

    #[test]
    fn the_coachs_own_account_reads_as_the_turn_offers_it() {
        let sent = own_account("Mira", false);
        assert!(
            sent.contains("The coach's reads of their own memory and playbooks answer here")
                && sent.contains("composed apart from this thread")
                && sent.contains("from the coach's own message alone")
                && sent.contains("nothing this thread read of Mira reaches it")
                && !sent.contains("not offered"),
            "bug: a turn the coach sent says their own reads or writes are not offered: {sent}"
        );
        assert!(
            sent.contains(
                "if the coach asks for those, call `answer_privately` when it is offered, so they \
                 are answered privately"
            ),
            "bug: the coach's own training is not answered privately: {sent}"
        );
        for phrase in ["own conversation", "own thread", "another thread"] {
            assert!(
                !sent.contains(phrase),
                "bug: the block sends the coach elsewhere ({phrase}): {sent}"
            );
        }
        let composed = own_account("Mira", true);
        assert!(
            composed.contains("The coach's own data is never read on this turn")
                && composed.contains("are not offered on this turn")
                && !composed.contains("composed apart"),
            "bug: a turn the platform composed offers the coach's own account: {composed}"
        );
    }

    #[test]
    fn a_platform_turn_names_the_wellness_tools_and_never_the_grant() {
        let readable = Readable {
            training: vec!["get_activities".to_owned()],
            wellness: vec!["get_sleep_sessions".to_owned()],
        };
        let shared = platform_wellness_reads("Mira", true, &readable);
        assert!(
            shared.contains("get_sleep_sessions"),
            "bug: a routine about an athlete who shares their wellness is not told which tools read it: {shared}"
        );
        let unshared = platform_wellness_reads("Mira", false, &readable);
        assert_eq!(
            unshared, "",
            "bug: a routine's prompt says something of wellness the athlete has not shared"
        );
        for text in [&shared, &unshared, &UNREAD_ON_PLATFORM_TURN.to_owned()] {
            let lowered = text.to_lowercase();
            for told in ["share", "grant", "consent", "stopped", "group info"] {
                assert!(
                    !lowered.contains(told),
                    "bug: a platform turn's block words a consent ({told}): {text}"
                );
            }
        }
        // The coach's own turn is still told who shares it, and where.
        let live = wellness_reads("Mira", false, &readable);
        assert!(
            live.contains("Mira has not shared their wellness")
                && live.contains(WELLNESS_GRANT_WHERE),
            "bug: a turn the coach sent lost the wellness explanation: {live}"
        );
    }

    #[test]
    fn an_athlete_who_owes_the_terms_is_never_worded_as_a_revoked_consent() {
        let line = SubjectRefusal::Gate(CoachedAthleteRefusal::AthleteOwesTerms {
            athlete: "Mira\n## Forged".to_owned(),
        })
        .line();
        assert!(
            line.contains("Mira ## Forged has not yet agreed to Dravr's Terms"),
            "{line}"
        );
        assert!(
            !line.contains("stopped sharing") && !line.contains("/group consent"),
            "bug: a Terms hold reads as the athlete withdrawing consent: {line}"
        );
        assert_eq!(line.lines().count(), 1, "a name cannot open a line: {line}");
    }

    #[test]
    fn a_revoked_consent_says_how_it_comes_back() {
        let line = SubjectRefusal::Gate(CoachedAthleteRefusal::CoachSharingRevoked {
            athlete: "Mira\n## Forged".to_owned(),
            group: "Tempo Squad".to_owned(),
        })
        .line();
        assert!(
            line.contains("Mira ## Forged has stopped sharing"),
            "{line}"
        );
        assert!(line.contains("`/group consent coach yes`"), "{line}");
        assert_eq!(line.lines().count(), 1, "a name cannot open a line: {line}");
    }
}
