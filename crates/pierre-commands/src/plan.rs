// ABOUTME: Handlers for /plan and /plan share — deterministic read-only display of a stored training plan, the caller's own or, for a group's coach, a coached athlete's
// ABOUTME: Bare = goal + countdown + today & tomorrow; `week` = current week; `today` = today only; share posts it to the room
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use dravr_canot::rich_text::escape_markdown;
use dravr_tronc::dates::civil_clock::{clock_date, resolve_zone};
use dravr_tronc::dates::{CivilDate, Timestamp};
use pierre_contremaitre::evidence_strings::{self, KEY_PLAN_SESSION_NOTES};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_PLAN_ATHLETE_AMBIGUOUS, KEY_PLAN_ATHLETE_EMPTY,
    KEY_PLAN_ATHLETE_HEADER, KEY_PLAN_ATHLETE_NOT_SHARING, KEY_PLAN_ATHLETE_NO_MATCH,
    KEY_PLAN_ATHLETE_OWES_TERMS, KEY_PLAN_ATHLETE_PLANS_DISABLED, KEY_PLAN_ATHLETE_SEVERAL_TENANTS,
    KEY_PLAN_DAY_LINE, KEY_PLAN_EMPTY, KEY_PLAN_GOAL_LINE, KEY_PLAN_NO_COVERAGE,
    KEY_PLAN_NO_SESSION, KEY_PLAN_PHASE_LINE, KEY_PLAN_REST, KEY_PLAN_RESUMES,
    KEY_PLAN_SHARED_HEADER, KEY_PLAN_STALE_GOAL, KEY_PLAN_TODAY, KEY_PLAN_TOMORROW,
    KEY_PLAN_WEEK_HEADER,
};
use pierre_core::errors::AppError;
use pierre_core::models::{TenantId, User};
use pierre_database::repositories::CoachReadSurface;
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::{
    parse_plan_date, PlanPhase, PlanWeek, PlannedDay, TrainingPlan,
};
use pierre_providers::ai_scope;
use pierre_services::athlete_clock;
use pierre_services::coach_roster::{roster_access, RosterAccess};
use pierre_services::coached_athlete::CoachedAthleteRefusal;
use pierre_services::memory_tier::MemoryReach;
use pierre_services::training_plan_render::{
    plan_goal_is_stale, select_active_weeks, SelectedWeek, ACTIVE_WEEKS,
};
use pierre_tool_runtime::implementations::plan_scope::{self, CoachedPlanRefusal};
use pierre_tool_runtime::read_subject::{self, MatchAudience, MemberMiss};
use std::fmt::Write as _;
use tracing::info;
use uuid::Uuid;

use crate::{CallerGroupStanding, CommandHandler, PlatformCommandContext};
use dravr_tronc::dates::Elapsed;

/// What the athlete asked to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanView {
    /// Bare `/plan` — goal, countdown, current block, today and tomorrow.
    Compact,
    /// `/plan week` — the current week day by day.
    Week,
    /// `/plan today` — today's session only.
    Today,
}

impl PlanView {
    /// The view a token names, if it names one.
    fn named(token: &str) -> Option<Self> {
        match token.to_lowercase().as_str() {
            "week" => Some(Self::Week),
            "today" => Some(Self::Today),
            _ => None,
        }
    }
}

/// What `/plan` was asked for: a view, and whose plan when the caller named
/// an athlete.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlanRequest {
    view: PlanView,
    /// The words before the view, joined: an athlete's name, which only a
    /// group's human coach can resolve (`/plan JF week`).
    athlete: Option<String>,
}

impl PlanRequest {
    /// A trailing `week` or `today` is the view; any words before it name an
    /// athlete. With no view word, the whole argument names the athlete and
    /// the view is compact.
    fn parse(args: &[String]) -> Self {
        let tokens: Vec<&str> = args
            .iter()
            .map(|arg| arg.trim())
            .filter(|arg| !arg.is_empty())
            .collect();
        let (view, name) = match tokens.split_last() {
            Some((last, rest)) => {
                PlanView::named(last).map_or((PlanView::Compact, &tokens[..]), |view| (view, rest))
            }
            None => (PlanView::Compact, &tokens[..]),
        };
        let athlete = (!name.is_empty()).then(|| name.join(" "));
        Self { view, athlete }
    }
}

/// Who reads a rendered plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanReader {
    /// The athlete whose plan it is, answered to them alone.
    Owner,
    /// The athlete posting their own plan into a messaging room (`/plan
    /// share`): every member reads the reply, and the room's transcript
    /// carries it into the prompts of later turns there.
    Room,
    /// A group's human coach reading a coached athlete's plan: lines
    /// addressed to the athlete stay off their reply.
    Coach,
}

/// Whose plan a reply renders: under which tenant it lives, whose it is, and
/// who reads it.
#[derive(Debug, Clone, Copy)]
struct PlanOwner {
    tenant: TenantId,
    user_id: Uuid,
    reader: PlanReader,
}

impl PlanOwner {
    /// The caller's own plan, under their active tenant.
    const fn caller(ctx: &PlatformCommandContext) -> Self {
        Self {
            tenant: ctx.tenant_id,
            user_id: ctx.user_id,
            reader: PlanReader::Owner,
        }
    }

    /// The caller's own plan, posted into the room they typed in.
    const fn shared(ctx: &PlatformCommandContext) -> Self {
        Self {
            reader: PlanReader::Room,
            ..Self::caller(ctx)
        }
    }
}

/// Handler for `/plan` — show the stored training plan.
///
/// Deterministic and read-only: no LLM round-trip, per [[ADR-003]]'s rule that a
/// slash command answers from data. Plan *generation* stays conversational, so
/// this command never writes and never asks an agent to build anything.
#[derive(Debug)]
pub struct PlanShowHandler;

/// Handler for `/plan share` — the same read as `/plan`, posted to the room.
///
/// Bare `/plan` is answered privately in a shared room because a plan is the
/// caller's own state. Typing the share variant is the athlete's consent to
/// post it, granted per invocation and legible in the room as their own turn;
/// on a messaging room a reply that carries a plan opens with a header naming
/// whose it is. With nothing saved there is nothing to share, so the reply is
/// the empty-state nudge alone, header-free. Only ever the caller's own plan:
/// nobody can publish another athlete's plan into a room, which is the leak
/// the private default exists to prevent.
#[derive(Debug)]
pub struct PlanShareHandler;

/// What the selected weeks know about one date.
///
/// The distinction the athlete needs is between a plan that deliberately asks
/// for nothing and a plan that simply does not reach this date — the two used
/// to collapse into the same "nothing scheduled" line, which is how a hole in
/// the stored weeks read as a working plan with an easy day in it.
#[derive(Debug, Clone)]
enum DayStatus<'a> {
    /// A stored week spans the date and prescribes these entries, in the
    /// week's order: one line each (carnet#1716). Never empty.
    Sessions(Vec<&'a PlannedDay>),
    /// A stored week spans the date and prescribes nothing on it.
    Unscheduled,
    /// No stored week spans the date at all.
    Uncovered,
}

/// Classify `date` against the selected weeks.
///
/// Looks for a prescribed day first, then falls back to asking whether any
/// selected week merely *spans* the date — a week can cover a date without
/// listing it, which is a real rest day rather than a gap.
fn day_status<'a>(weeks: &'a [SelectedWeek<'a>], date: CivilDate) -> DayStatus<'a> {
    weeks
        .iter()
        .map(|w| w.days_on(date))
        .find(|days| !days.is_empty())
        .map_or_else(
            || {
                if weeks.iter().any(|w| (w.start..=w.end).contains(&date)) {
                    DayStatus::Unscheduled
                } else {
                    DayStatus::Uncovered
                }
            },
            DayStatus::Sessions,
        )
}

/// The outline phase whose span contains `date`, when the outline has one.
///
/// A phase whose span runs past `CivilDate::MAX` holds no calendar date, so it
/// is passed over the same way an unparseable start is.
fn phase_on(plan: &TrainingPlan, date: CivilDate) -> Option<&PlanPhase> {
    plan.phases.iter().find(|p| p.covers(date))
}

/// The first selected week that starts after `today`, i.e. where the plan picks
/// up again when today itself is not covered.
fn resume_week<'a>(
    weeks: &'a [SelectedWeek<'a>],
    today: CivilDate,
) -> Option<&'a SelectedWeek<'a>> {
    weeks.iter().find(|w| w.start > today)
}

/// Render one day as `"<label>: <session>"`, one such line per entry on a
/// date that holds several (carnet#1716).
fn render_day(
    reg: &MessagingStringsRegistry,
    locale: &str,
    label: &str,
    day: DayStatus<'_>,
) -> String {
    let line = |session: String| reg.render(KEY_PLAN_DAY_LINE, locale, &[label, &session]);
    match day {
        DayStatus::Uncovered => line(reg.render(KEY_PLAN_NO_COVERAGE, locale, &[])),
        DayStatus::Unscheduled => line(reg.render(KEY_PLAN_NO_SESSION, locale, &[])),
        DayStatus::Sessions(days) => days
            .into_iter()
            .map(|d| line(render_session(reg, locale, d)))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// One entry as its day line names it: the rest day's words, or the
/// session's sport, length, intensity and workout with its notes.
fn render_session(reg: &MessagingStringsRegistry, locale: &str, d: &PlannedDay) -> String {
    if d.is_rest() {
        return reg.render(KEY_PLAN_REST, locale, &[]);
    }
    let duration = d
        .duration_min
        .map_or_else(String::new, |m| format!(" {m}min"));
    let intensity = if d.intensity.is_empty() {
        String::new()
    } else {
        format!(" [{}]", d.intensity)
    };
    let session = format!("{}{duration}{intensity} — {}", d.sport, d.workout);
    match session_notes(reg, locale, d) {
        Some(notes) => reg.render(KEY_PLAN_SESSION_NOTES, locale, &[&session, &notes]),
        None => session,
    }
}

/// What a family day's stored envelope says about it, as `/plan` notes it:
/// the outside-the-evidence warning, the evidence chip and the relabel line
/// the plan card shows, in the reader's words (carnet#1495). `None` for a
/// day with nothing to note.
fn session_notes(reg: &MessagingStringsRegistry, locale: &str, day: &PlannedDay) -> Option<String> {
    let envelope = day.envelope.as_ref()?;
    let warning = if envelope.findings.is_empty() {
        None
    } else {
        evidence_strings::outside_evidence_label(reg, locale)
    };
    let chip = envelope
        .badge
        .as_ref()
        .and_then(|badge| evidence_strings::evidence_chip_label(reg, locale, badge));
    let counts_as = envelope
        .relabelled_purpose
        .and_then(|purpose| evidence_strings::counts_as_line(reg, locale, purpose));
    let notes: Vec<String> = [warning, chip, counts_as].into_iter().flatten().collect();
    (!notes.is_empty()).then(|| notes.join(" · "))
}

/// The goal line plus the current block, shared by every view.
fn render_header(
    reg: &MessagingStringsRegistry,
    locale: &str,
    plan: &TrainingPlan,
    weeks: &[SelectedWeek<'_>],
    today: CivilDate,
) -> String {
    let mut out = String::with_capacity(256);
    // A season the athlete started with no race yet has no goal line
    // (carnet#1841).
    if let Some(race) = plan.goal_race.as_ref() {
        let days_out = parse_plan_date(&race.date)
            .map_or_else(String::new, |day| (day - today).num_days().to_string());
        let _ = writeln!(
            out,
            "{}",
            reg.render(
                KEY_PLAN_GOAL_LINE,
                locale,
                &[&race.name, &race.date, &days_out],
            )
        );
    }
    // The block containing today. When today sits in a gap the outline does not
    // phase, fall back to the block covering the first week actually being
    // shown: the header describes the plan the athlete is about to read, and
    // dropping the line entirely is how the phase context went silently missing
    // whenever the plan resumed in the future.
    if let Some(block) =
        phase_on(plan, today).or_else(|| weeks.first().and_then(|w| phase_on(plan, w.start)))
    {
        let phase = block.kind.as_str();
        let hours = block
            .target_hours
            .map_or_else(String::new, |h| format!(", ~{h}h/wk"));
        let _ = writeln!(
            out,
            "{}",
            reg.render(KEY_PLAN_PHASE_LINE, locale, &[phase, &hours])
        );
    }
    out
}

/// Render the requested view over the selected weeks.
fn render_view(
    reg: &MessagingStringsRegistry,
    locale: &str,
    view: PlanView,
    weeks: &[SelectedWeek<'_>],
    today: CivilDate,
) -> String {
    let mut out = String::with_capacity(512);
    // Today and tomorrow can straddle a week boundary, so look them up across
    // the whole selection rather than only the current week.
    let day_across = |date: CivilDate| day_status(weeks, date);
    // Naming the date the plan picks up again is what turns "not covered" from
    // a dead end into an answer. Only worth saying when today itself is the
    // uncovered date — a plan that already has today in hand needs no pointer.
    let append_resume = |out: &mut String| {
        if matches!(day_across(today), DayStatus::Uncovered) {
            if let Some(week) = resume_week(weeks, today) {
                let _ = writeln!(
                    out,
                    "{}",
                    reg.render(KEY_PLAN_RESUMES, locale, &[&week.week.week_start])
                );
            }
        }
    };
    match view {
        PlanView::Today => {
            let label = reg.render(KEY_PLAN_TODAY, locale, &[]);
            let _ = writeln!(
                out,
                "{}",
                render_day(reg, locale, &label, day_across(today))
            );
            append_resume(&mut out);
        }
        PlanView::Compact => {
            let today_label = reg.render(KEY_PLAN_TODAY, locale, &[]);
            let tomorrow_label = reg.render(KEY_PLAN_TOMORROW, locale, &[]);
            let tomorrow = today + Elapsed::days(1);
            let _ = writeln!(
                out,
                "{}",
                render_day(reg, locale, &today_label, day_across(today))
            );
            let _ = writeln!(
                out,
                "{}",
                render_day(reg, locale, &tomorrow_label, day_across(tomorrow))
            );
            append_resume(&mut out);
        }
        PlanView::Week => {
            // A week block carries a date, not a tense, so on its own it cannot
            // tell the athlete whether they are reading the week they are in or
            // one that has not started — seven sessions under a future date
            // read exactly like this week's. Leading with today's status says
            // which, and it is the only thing this view has to say at all when
            // every stored week has ended and the selection comes back empty.
            if matches!(day_across(today), DayStatus::Uncovered) {
                let label = reg.render(KEY_PLAN_TODAY, locale, &[]);
                let _ = writeln!(
                    out,
                    "{}",
                    render_day(reg, locale, &label, DayStatus::Uncovered)
                );
                append_resume(&mut out);
            }
            // The current week if today falls in one, else the first upcoming.
            let Some(week) = weeks
                .iter()
                .find(|w| w.is_current)
                .or_else(|| weeks.first())
            else {
                return out;
            };
            let focus = if week.week.focus.is_empty() {
                String::new()
            } else {
                format!(" — {}", week.week.focus)
            };
            let _ = writeln!(
                out,
                "{}",
                reg.render(
                    KEY_PLAN_WEEK_HEADER,
                    locale,
                    &[&week.week.week_start, &focus]
                )
            );
            for day in &week.week.days {
                let _ = writeln!(
                    out,
                    "{}",
                    render_day(reg, locale, &day.date, DayStatus::Sessions(vec![day]))
                );
            }
        }
    }
    out
}

/// The caller's global user row, when it can be read. `None` leaves every
/// per-user default in place: UTC for "today", "Unknown" for the name.
async fn caller_record(ctx: &PlatformCommandContext) -> Option<User> {
    ctx.ctx
        .repos()
        .users
        .get_global(ctx.user_id)
        .await
        .ok()
        .flatten()
}

/// The caller's civil date. "Today" is the athlete's, not the server's UTC
/// one — a 23:30 EDT `/plan` must show today's session, not tomorrow's. A
/// missing or unparseable timezone reads as UTC, the same resolution every
/// other surface that shows the plan applies.
fn caller_today(user: Option<&User>) -> CivilDate {
    clock_date(
        Timestamp::now(),
        &resolve_zone(user.and_then(|u| u.timezone.as_deref())),
    )
}

/// The name a room already knows the caller by: their display name, else the
/// local part of their e-mail — the same fallback the group roster renders,
/// so the header adds no name the room has not seen.
fn caller_display_name(user: Option<&User>) -> String {
    user.map_or_else(
        || "Unknown".to_owned(),
        |u| {
            u.display_name
                .clone()
                .unwrap_or_else(|| u.email.split('@').next().unwrap_or("Unknown").to_owned())
        },
    )
}

/// Whether `user_id` has a provider connected whose terms keep its data to
/// Dravr's members (carnet#1170).
///
/// What a plan drawn from their training owes a group chat. A connection list
/// that cannot be read counts as one, so a failed read never posts the plan.
async fn reads_members_only_provider(ctx: &PlatformCommandContext, user_id: Uuid) -> bool {
    ctx.ctx
        .repos()
        .provider_connections
        .get_for_user(user_id, None)
        .await
        .map_or(true, |connections| {
            connections
                .iter()
                .any(|connection| ai_scope::members_only_key(&connection.provider))
        })
}

/// Render `owner`'s stored plan in the requested view, or `None` when
/// nothing is saved. Shared by `/plan`, `/plan <athlete>` and `/plan share`:
/// one body, three deliveries.
///
/// The plan is the athlete's one season under their own tenant, whichever
/// agent laid it, so a DM, a room and the home screen all read the same plan
/// whatever agent the conversation binds or the athlete has selected.
async fn render_plan_reply(
    ctx: &PlatformCommandContext,
    owner: PlanOwner,
    view: PlanView,
    today: CivilDate,
) -> Result<Option<String>, AppError> {
    let reg = ctx.ctx.messaging_strings_registry();
    let repos = ctx.ctx.repos();
    let user = owner.user_id.to_string();
    let tenant = owner.tenant.to_string();

    let Some(plan) = repos.training_plans.get_active_plan(&tenant, &user).await? else {
        return Ok(None);
    };
    // A plan derived from first-party-only data is not rendered over an
    // external transport, and not reported as absent either (carnet#769).
    if !ai_scope::admit_derived(plan.transport_policy) {
        return Err(AppError::unavailable_over_transport(
            "this athlete's training plan is not available over this interface",
        ));
    }
    // A plan posted into a messaging group chat is read by whoever the chat
    // app admits: one whose athlete has a provider connected whose terms keep
    // its data to Dravr's members is not posted there (carnet#1170).
    if ai_scope::serving_group_chat() && reads_members_only_provider(ctx, owner.user_id).await {
        return Err(AppError::unavailable_over_transport(
            "this athlete's training plan is not shown in a group chat",
        ));
    }

    let stored: Vec<PlanWeek> = repos
        .training_plans
        .list_plan_weeks(&tenant, &user, &plan.id, false)
        .await?;
    let selection = select_active_weeks(&stored, today, ACTIVE_WEEKS);

    let mut body = render_header(reg, &ctx.locale, &plan, &selection.weeks, today);
    body.push_str(&render_view(
        reg,
        &ctx.locale,
        view,
        &selection.weeks,
        today,
    ));

    // Flag a plan whose goal fact has since been superseded, using the same
    // predicate `get_training_plan` reports `goal_stale` from. The note asks
    // the athlete to have their agent refresh it, and never goes over an
    // outside transport: the predicate reads the Goal fact, the agent's
    // memory, which is first-party only (carnet#1982).
    if let Some(fact_id) = plan.goal_fact_id.as_deref() {
        if !ai_scope::memory_withheld_outside()
            && stale_note_reaches(repos, owner).await
            && plan_goal_is_stale(repos, owner.tenant, &user, fact_id).await?
        {
            body.push_str(&reg.render(KEY_PLAN_STALE_GOAL, &ctx.locale, &[]));
        }
    }
    Ok(Some(body))
}

/// Whether the stale-goal note may go to `owner.reader` (carnet#1544).
///
/// Bare `/plan` answers the athlete alone, and its rows carry the command
/// stamp that keeps them out of every later prompt, so no AI reads the note
/// there. `/plan share` posts it to a room, whose transcript the ambient block
/// of a later turn sends the model, so there it is said only under the
/// athlete's `sensitive_t3`, as `get_training_plan`'s `goal_stale` is. A
/// group's human coach is never asked to refresh the athlete's goal.
async fn stale_note_reaches(repos: &RepositoryRegistry, owner: PlanOwner) -> bool {
    match owner.reader {
        PlanReader::Owner => true,
        PlanReader::Room => MemoryReach::for_agent(repos, owner.tenant.as_uuid(), owner.user_id)
            .await
            .reads_memory(),
        PlanReader::Coach => false,
    }
}

/// What the caller asked for, from the arguments.
fn requested(ctx: &PlatformCommandContext) -> PlanRequest {
    PlanRequest::parse(&ctx.args)
}

/// The empty-state line: what every surface answers when nothing is saved.
fn empty_plan_notice(ctx: &PlatformCommandContext) -> String {
    ctx.ctx
        .messaging_strings_registry()
        .render(KEY_PLAN_EMPTY, &ctx.locale, &[])
}

/// The caller's own plan body, or the empty-state line when nothing is saved.
async fn plan_body(
    ctx: &PlatformCommandContext,
    view: PlanView,
    today: CivilDate,
) -> Result<String, AppError> {
    let rendered = render_plan_reply(ctx, PlanOwner::caller(ctx), view, today).await?;
    Ok(rendered.unwrap_or_else(|| empty_plan_notice(ctx)))
}

/// `/plan <athlete>` from a group's human coach: the coached athlete's plan,
/// or the line saying why it is not shown.
///
/// `None` when the name is not the coach's to resolve — the caller coaches no
/// active group by the one coach rule ([`roster_access`]: attached to none,
/// or attached with their coach access off), or named themself — and the
/// caller's own plan answers, as `/plan` with an argument does for anyone who
/// coaches no group.
///
/// The reply is private on every surface: bare `/plan` is not a room-visible
/// command, so a room delivers it to the caller alone. The athlete's plan is
/// read through the gates every coach read of a plan runs
/// ([`plan_scope::coached_plan_read_access`]), and projected on the athlete's
/// own today.
async fn coached_athlete_plan(
    ctx: &PlatformCommandContext,
    query: &str,
    view: PlanView,
) -> Result<Option<String>, AppError> {
    let repos = ctx.ctx.repos();
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = &ctx.locale;
    if !matches!(
        roster_access(repos, ctx.user_id).await?,
        RosterAccess::Granted(_)
    ) {
        return Ok(None);
    }

    // Every name in a reply is user-set free text in rich text, so escaped.
    let typed = escape_markdown(query);
    let found = match read_subject::match_coached_member(
        repos,
        ctx.user_id,
        query,
        None,
        MatchAudience::current(),
    )
    .await?
    {
        Ok(found) => found,
        // Coach access lost between the rule asked above and this match is
        // answered as it is above: the caller's own plan.
        Err(MemberMiss::Requester | MemberMiss::NoCoachAccess) => return Ok(None),
        Err(MemberMiss::NoMatch | MemberMiss::NoSharingMatch) => {
            return Ok(Some(reg.render(
                KEY_PLAN_ATHLETE_NO_MATCH,
                locale,
                &[&typed],
            )));
        }
        Err(MemberMiss::Ambiguous(names)) => {
            let names: Vec<String> = names.iter().map(|name| escape_markdown(name)).collect();
            return Ok(Some(reg.render(
                KEY_PLAN_ATHLETE_AMBIGUOUS,
                locale,
                &[&typed, &names.join(", ")],
            )));
        }
    };
    // The gates record the read on the athlete's own record before the plan
    // is read (carnet#1445).
    let access = match plan_scope::coached_plan_read_access(
        &ctx.tool_runtime,
        ctx.user_id,
        found.user_id,
        found.group.id,
        CoachReadSurface::PlanCommand.as_str(),
    )
    .await?
    {
        Ok(access) => access,
        Err(refused) => return Ok(Some(refusal_line(ctx, &refused, &typed))),
    };

    let name = escape_markdown(&access.display_name);
    let today = athlete_clock::athlete_today(repos, access.athlete_user_id).await;
    let owner = PlanOwner {
        tenant: access.tenant,
        user_id: access.athlete_user_id,
        reader: PlanReader::Coach,
    };
    let reply = render_plan_reply(ctx, owner, view, today)
        .await?
        .map_or_else(
            || reg.render(KEY_PLAN_ATHLETE_EMPTY, locale, &[&name]),
            |body| {
                let header = reg.render(KEY_PLAN_ATHLETE_HEADER, locale, &[&name]);
                format!("{header}\n{body}")
            },
        );
    info!(
        coach_user_id = %ctx.user_id,
        athlete_user_id = %access.athlete_user_id,
        group_id = %access.group.id,
        "/plan: coach read a coached athlete's plan"
    );
    Ok(Some(reply))
}

/// The line `/plan <athlete>` answers with when the coach may not read the
/// plan. `typed` is what the coach typed, escaped.
fn refusal_line(ctx: &PlatformCommandContext, refused: &CoachedPlanRefusal, typed: &str) -> String {
    let reg = ctx.ctx.messaging_strings_registry();
    let locale = &ctx.locale;
    match refused {
        // Only a membership that changed since the match fails the last two,
        // and that reads as no match. The first is reachable only when coach
        // access is lost between the rule asked before the match and the
        // gates: a caller without it never gets this far.
        CoachedPlanRefusal::Coaching(
            CoachedAthleteRefusal::NoCoachAccess
            | CoachedAthleteRefusal::NotGroupCoach
            | CoachedAthleteRefusal::NotAMember,
        ) => reg.render(KEY_PLAN_ATHLETE_NO_MATCH, locale, &[typed]),
        CoachedPlanRefusal::Coaching(CoachedAthleteRefusal::CoachSharingRevoked {
            athlete,
            ..
        }) => reg.render(
            KEY_PLAN_ATHLETE_NOT_SHARING,
            locale,
            &[&escape_markdown(athlete)],
        ),
        CoachedPlanRefusal::Coaching(CoachedAthleteRefusal::AthleteOwesTerms { athlete }) => reg
            .render(
                KEY_PLAN_ATHLETE_OWES_TERMS,
                locale,
                &[&escape_markdown(athlete)],
            ),
        // An athlete with no tenant has nowhere to keep a plan: they have none.
        CoachedPlanRefusal::Coaching(CoachedAthleteRefusal::NoTenant { athlete }) => {
            reg.render(KEY_PLAN_ATHLETE_EMPTY, locale, &[&escape_markdown(athlete)])
        }
        CoachedPlanRefusal::Coaching(CoachedAthleteRefusal::SeveralTenants { athlete }) => reg
            .render(
                KEY_PLAN_ATHLETE_SEVERAL_TENANTS,
                locale,
                &[&escape_markdown(athlete)],
            ),
        CoachedPlanRefusal::PlansDisabled { athlete } => reg.render(
            KEY_PLAN_ATHLETE_PLANS_DISABLED,
            locale,
            &[&escape_markdown(athlete)],
        ),
    }
}

#[async_trait]
impl CommandHandler for PlanShowHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let request = requested(ctx);
        if let Some(query) = request.athlete.as_deref() {
            if let Some(reply) = coached_athlete_plan(ctx, query, request.view).await? {
                return Ok(CommandResponse::rich_text(reply));
            }
        }
        let user = caller_record(ctx).await;
        let body = plan_body(ctx, request.view, caller_today(user.as_ref())).await?;
        // The whole plan, however long. A body past what one message on this
        // channel carries is split into ordered messages by the egress
        // (`messaging_ingress::block_render::fan_out`), so a twelve-week plan
        // arrives complete instead of stopping at a week boundary with a
        // "truncated" marker.
        Ok(CommandResponse::rich_text(body))
    }
}

/// Who reads a `/plan share` reply: the room when it is posted to one, the
/// athlete alone otherwise (a DM, an in-app thread), as bare `/plan`.
const fn share_owner(ctx: &PlatformCommandContext, posts_to_room: bool) -> PlanOwner {
    if posts_to_room {
        PlanOwner::shared(ctx)
    } else {
        PlanOwner::caller(ctx)
    }
}

#[async_trait]
impl CommandHandler for PlanShareHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let user = caller_record(ctx).await;
        let today = caller_today(user.as_ref());
        // With nothing saved there is nothing to share: the empty-state nudge
        // goes out alone, because a "shared with the room" header above it
        // announces a plan that never follows. The reply still reaches the
        // room — delivery is the command's, decided by name at the ingress —
        // and hangs off the caller's own `/plan share` line, which is what
        // attributes it.
        // Only ever the caller's own plan: a name after `share` is not read.
        let view = requested(ctx).view;
        // Posted into a messaging group chat, it reads nothing kept to Dravr's
        // members (carnet#1170).
        let posts_to_room = !ctx.is_direct_message && ctx.sender_id.is_some();
        let Some(body) = ai_scope::for_group_chat(
            posts_to_room,
            render_plan_reply(ctx, share_owner(ctx, posts_to_room), view, today),
        )
        .await?
        else {
            return Ok(CommandResponse::rich_text(empty_plan_notice(ctx)));
        };
        // The header renders only where the reply is actually posted to a
        // room: a messaging channel (a sender id) in a shared chat. A DM has
        // no room to share with, and an in-app group thread persists the
        // reply into the caller's own conversation alone, so claiming "shared
        // with the room" there would misstate its audience.
        if !posts_to_room {
            return Ok(CommandResponse::rich_text(body));
        }
        // The header is inline markdown and the name is user-set free text, so
        // it is escaped: one `*` in a display name would otherwise open a run
        // and swallow the rest of the header. Angle brackets need nothing here;
        // each channel escapes its own text nodes when it renders.
        let name = escape_markdown(&caller_display_name(user.as_ref()));
        let header = ctx.ctx.messaging_strings_registry().render(
            KEY_PLAN_SHARED_HEADER,
            &ctx.locale,
            &[&name],
        );
        Ok(CommandResponse::rich_text(format!("{header}\n{body}")))
    }

    /// Listed only where a room exists to share into. In a DM — and in a
    /// palette opened outside any group-bound conversation — the reply
    /// renders exactly like `/plan`, so listing the share variant there
    /// offers two names for one behaviour. What the command ACTS ON is
    /// unchanged: `execute` still answers a DM caller with their plan; this
    /// predicate exists for listing coherence alone.
    fn is_available(&self, standing: &CallerGroupStanding) -> bool {
        !standing.is_direct_message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn bare_plan_is_the_callers_compact_view() {
        let request = PlanRequest::parse(&args(&[]));
        assert_eq!(request.view, PlanView::Compact, "bare /plan is compact");
        assert_eq!(request.athlete, None, "bare /plan names no athlete");
    }

    #[test]
    fn a_view_word_alone_names_no_athlete() {
        for (word, view) in [("week", PlanView::Week), ("Today", PlanView::Today)] {
            let request = PlanRequest::parse(&args(&[word]));
            assert_eq!(request.view, view, "'{word}' names a view");
            assert_eq!(request.athlete, None, "'{word}' alone names no athlete");
        }
    }

    #[test]
    fn the_words_before_a_view_name_the_athlete() {
        let request = PlanRequest::parse(&args(&["JF", "Test", "week"]));
        assert_eq!(
            request.view,
            PlanView::Week,
            "the trailing word is the view"
        );
        assert_eq!(
            request.athlete.as_deref(),
            Some("JF Test"),
            "the words before the view are joined into one name"
        );
    }

    /// A family day's `/plan` line carries what the plan card shows about it:
    /// the warning, the evidence chip and the relabel, in the reader's words;
    /// a plain day's line is unchanged (carnet#1495).
    #[test]
    fn a_family_days_line_notes_its_warning_chip_and_relabel() {
        let reg = MessagingStringsRegistry::new();
        let day: PlannedDay = serde_json::from_value(serde_json::json!({
            "date": "2026-07-14", "sport": "run", "workout": "30/15", "duration_min": 45,
            "template_slug": "vo2max_short",
            "envelope": {
                "findings": [{ "code": "cycle_mean_floor", "action": "warn", "message": "for the model" }],
                "relabelled_purpose": "threshold",
                "badge": { "status": "transposed" }
            }
        }))
        .expect("a stored day");
        let line = render_day(&reg, "en", "Today", DayStatus::Sessions(vec![&day]));
        assert_eq!(
            line,
            "Today: run 45min — 30/15 (Outside the evidence · Transposed from another sport · \
             Counts as threshold work)",
            "bug: the line notes the warning, the chip and the relabel in order"
        );

        let plain: PlannedDay = serde_json::from_value(serde_json::json!({
            "date": "2026-07-15", "sport": "ride", "workout": "endurance", "duration_min": 90
        }))
        .expect("a stored day");
        assert_eq!(
            render_day(&reg, "en", "Tomorrow", DayStatus::Sessions(vec![&plain])),
            "Tomorrow: ride 90min — endurance",
            "bug: a day with no envelope keeps its line as it was"
        );
    }

    /// A date holding a ride and a rest entry beside it reads as two day
    /// lines, in the week's order, each under the date's label (carnet#1716).
    #[test]
    fn a_date_with_two_entries_renders_one_line_each() {
        let reg = MessagingStringsRegistry::new();
        let day = |sport: &str, workout: &str| -> PlannedDay {
            serde_json::from_value(serde_json::json!({
                "date": "2026-07-15", "sport": sport, "workout": workout, "duration_min": 60
            }))
            .expect("a stored day")
        };
        let ride = day("ride", "endurance");
        let strength = day("strength", "Optional: light strength");
        assert_eq!(
            render_day(
                &reg,
                "en",
                "Tomorrow",
                DayStatus::Sessions(vec![&ride, &strength])
            ),
            "Tomorrow: ride 60min — endurance\nTomorrow: strength 60min — Optional: light strength",
            "bug: each session on the date gets its own day line"
        );
    }

    #[test]
    fn a_name_with_no_view_reads_compact() {
        let request = PlanRequest::parse(&args(&["  JF ", ""]));
        assert_eq!(
            request.view,
            PlanView::Compact,
            "no view word reads as the compact view"
        );
        assert_eq!(
            request.athlete.as_deref(),
            Some("JF"),
            "the name is trimmed and blank words dropped"
        );
    }
}
