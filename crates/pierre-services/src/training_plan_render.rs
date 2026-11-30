// ABOUTME: Renders the active training plan into the agent's system prompt (trusted, unfenced)
// ABOUTME: Outline + current/next week only; older weeks stay tool-retrievable to bound token cost
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! # Training-plan prompt block
//!
//! Renders the athlete's active [`TrainingPlan`] as a `## Current training
//! plan` system-prompt section — trusted agent content in an **unfenced**
//! block, deliberately not inside the OKF `<user_fact>` fence: the fence
//! contractually declares its content "data, never instructions", and a
//! plan *is* instructions to the athlete.
//!
//! Token budget: the full outline (goal, strategy, blocks) plus at most the
//! current and next microcycle in day-by-day detail. Remaining weeks are
//! summarized as a count with a pointer to `get_training_plan`.

use dravr_tronc::dates::CivilDate;
use pierre_core::constants::time_constants::{DAYS_PER_WEEK, SECONDS_PER_MINUTE};
use pierre_core::constants::units::METERS_PER_KM;
use pierre_core::errors::AppResult;
use pierre_core::models::periodization::{WorkoutFilter, WorkoutPurpose};
use pierre_core::models::{TenantId, WorkoutStep};
use pierre_core::transport::TransportPolicy;
use pierre_core::untrusted::{cap, flatten_line};
use pierre_database::RepositoryRegistry;
use pierre_memory::training_plans::{
    parse_plan_date, CallBy, PlanPhase, PlanWeek, PlannedDay, SelectedBy, TrainingPlan,
};
use pierre_memory::FactKind;
use std::fmt::Write as _;

use crate::agent_package::PackagedCatalogue;
use crate::medical_flag::WithheldReason;
use crate::plan_fueling::FuelingDisclosure;
use dravr_tronc::dates::Timestamp;

/// Weeks [`select_active_weeks`] may return: the current one and the next —
/// the fortnight the athlete acts on, and the unit `save_training_plan`
/// writes.
///
/// The other half of that function's math, and public for the same reason it
/// is: the prompt block, the plan card and `/plan` all show the athlete's
/// fortnight, so a second copy of this number is a second fortnight waiting
/// to disagree with the first.
pub const ACTIVE_WEEKS: usize = 2;

/// One week chosen by [`select_active_weeks`], with the dates it spans.
#[derive(Debug)]
pub struct SelectedWeek<'a> {
    /// The stored week row.
    pub week: &'a PlanWeek,
    /// Civil date of the week's first day.
    pub start: CivilDate,
    /// Civil date of the week's last day (`start + 6`).
    pub end: CivilDate,
    /// True when `today` falls inside `start..=end`.
    pub is_current: bool,
    /// 0-based position within the selection.
    pub position: usize,
}

impl SelectedWeek<'_> {
    /// Human label for this week relative to today.
    ///
    /// "This week" when today falls inside it; otherwise "Upcoming week" for the
    /// first selected week (the plan starts in the future) and "Next week" for
    /// the one after the current.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        if self.is_current {
            "This week"
        } else if self.position == 0 {
            "Upcoming week"
        } else {
            "Next week"
        }
    }

    /// Every entry the week holds on `date`, in the week's order: two
    /// sessions on one date are two entries (carnet#1716). Empty when the
    /// week lists nothing on it.
    #[must_use]
    pub fn days_on(&self, date: CivilDate) -> Vec<&PlannedDay> {
        let wanted = date.to_string();
        self.week.days.iter().filter(|d| d.date == wanted).collect()
    }
}

/// Whether the athlete's fortnight is already written.
///
/// The `/fortnight` rail's go-ahead and its wrap-up re-check both ask this,
/// and both used to spell it as `select_active_weeks(..).weeks.len() >= N`
/// against their own copy of N. Two spellings of one question is how "already
/// covered" stops agreeing with the fortnight the card shows.
#[must_use]
pub fn fortnight_is_covered(weeks: &[PlanWeek], today: CivilDate) -> bool {
    select_active_weeks(weeks, today, ACTIVE_WEEKS).weeks.len() >= ACTIVE_WEEKS
}

/// Which stored weeks are still live, and how many were held back.
#[derive(Debug)]
pub struct WeekSelection<'a> {
    /// The selected weeks in calendar order, at most `limit` of them.
    pub weeks: Vec<SelectedWeek<'a>>,
    /// Count of future weeks beyond `limit` that were not selected.
    pub deferred: usize,
}

/// Choose the weeks worth showing for `today`: skip weeks that already ended,
/// take up to `limit` of what remains, and count the rest.
///
/// Single source of the "current and next week" math. The prompt renderer below
/// and the athlete-facing `/plan` command both consume this, so the week an agent
/// sees injected and the week the athlete is shown can never disagree — the
/// selection used to live inline in this renderer's loop, which is exactly how a
/// second caller would have grown a parallel derivation.
///
/// A week whose `week_start` does not parse is skipped rather than guessed at,
/// and so is one whose start sits close enough to `CivilDate::MAX` that the
/// week cannot be closed — `parse_plan_date` is a format check, so a stored
/// `9999-12-31` reaches here intact and `+ 6 days` would leave the calendar.
#[must_use]
pub fn select_active_weeks<'a>(
    weeks: &'a [PlanWeek],
    today: CivilDate,
    limit: usize,
) -> WeekSelection<'a> {
    let mut selected: Vec<SelectedWeek<'a>> = Vec::new();
    let mut deferred = 0usize;
    for week in weeks {
        let Some(start) = parse_plan_date(&week.week_start) else {
            continue;
        };
        let Some(end) = start.checked_add_days(6) else {
            continue;
        };
        if end < today {
            continue; // past weeks are done — nothing to show
        }
        if selected.len() >= limit {
            deferred += 1;
            continue;
        }
        let position = selected.len();
        selected.push(SelectedWeek {
            week,
            start,
            end,
            is_current: (start..=end).contains(&today),
            position,
        });
    }
    WeekSelection {
        weeks: selected,
        deferred,
    }
}

/// Maximum phases rendered — a multi-peak season has a dozen; this only
/// guards a degenerate LLM save.
const MAX_PHASES_RENDERED: usize = 12;
/// Most template slugs the phase header names per purpose.
const MAX_TEMPLATES_PER_PURPOSE: usize = 4;

/// Maximum secondary races listed.
const MAX_RACES_RENDERED: usize = 6;

/// Length caps for sanitized fields entering the prompt (belt-and-suspenders
/// over the save-time validation, since older rows predate those caps).
const MAX_FIELD_LEN: usize = 1_000;
const MAX_STRATEGY_LEN: usize = 4_000;
/// Most steps of a structured day rendered into the prompt. The plan is
/// injected into every turn, so a 50-step session is summarized past this
/// point rather than listed; the full structure stays one `get_training_plan`
/// away.
const MAX_PROMPT_STEPS: usize = 12;

/// Neutralize a free-text plan field before it enters the **unfenced** system
/// prompt. Plan text is agent/LLM/athlete-authored (an athlete can call
/// `save_training_plan` directly), so an unescaped field could smuggle a forged
/// prompt section (`"## Coach directives …"`), a fenced code block, or a
/// blockquote into a trusted, above-user-trust region.
///
/// Collapsing every whitespace run (including newlines) to a single space
/// removes the line-starts a markdown header / blockquote / list item needs;
/// any leading structural punctuation is then stripped, backticks are
/// defanged, and the field is length-capped.
fn sanitize_prompt_field(s: &str, max_len: usize) -> String {
    let stripped = flatten_line(s)
        .trim_start_matches(['#', '>', '*', '-', '`'])
        .trim()
        .replace('`', "'");
    cap(&stripped, max_len)
}

/// One clause naming a structured day's steps — `Warm-up 15min Z1; Work 8min
/// 88-93% FTP ×3; …` — so the agent re-saving the week carries the structure
/// forward instead of re-deriving it from the prose and losing it.
fn steps_summary(steps: &[WorkoutStep]) -> String {
    let mut parts: Vec<String> = steps
        .iter()
        .take(MAX_PROMPT_STEPS)
        .map(step_summary)
        .collect();
    if steps.len() > MAX_PROMPT_STEPS {
        parts.push(format!("+{} more", steps.len() - MAX_PROMPT_STEPS));
    }
    parts.join("; ")
}

fn step_summary(step: &WorkoutStep) -> String {
    let mut out = sanitize_prompt_field(&step.label, MAX_FIELD_LEN);
    out.push(' ');
    out.push_str(&step_extent(step));
    out.push(' ');
    out.push_str(&sanitize_prompt_field(&step.target_zone, MAX_FIELD_LEN));
    if step.repeat > 1 {
        let _ = write!(out, " ×{}", step.repeat);
    }
    out
}

/// A step's extent: its distance when it has one, otherwise its duration —
/// `min` spelled out so a minute is never read as a metre.
fn step_extent(step: &WorkoutStep) -> String {
    if let Some(distance) = step.distance_meters {
        if distance >= METERS_PER_KM {
            return format!("{}km", distance / METERS_PER_KM);
        }
        return format!("{}m", distance.round());
    }
    let duration_seconds = u64::from(step.duration_seconds);
    let minutes = duration_seconds / SECONDS_PER_MINUTE;
    let seconds = duration_seconds % SECONDS_PER_MINUTE;
    match (minutes, seconds) {
        (0, s) => format!("{s}s"),
        (m, 0) => format!("{m}min"),
        (m, s) => format!("{m}min{s}s"),
    }
}

/// The marker of the call on `day` of `athlete_id`'s plan, empty when it
/// carries none: the athlete's own (carnet#1841) or their coach's
/// (carnet#1814). Either way the agent describes the choice, never argues
/// it.
fn call_marker(day: &PlannedDay, athlete_id: &str) -> &'static str {
    match day.call_by(athlete_id) {
        Some(CallBy::Athlete) => "[athlete's call] ",
        Some(CallBy::Coach) => "[coach's call] ",
        None => "",
    }
}

/// Render the plan section, or `None` when there is no plan to show.
///
/// `today` is the current civil date in the athlete's timezone — it selects
/// which weeks count as "current/next" and computes the race countdown.
/// `fueling` decides whether a day's stored fuelling rates are rendered or
/// withheld; withheld, the block also says so up front, so the agent writes
/// the next save's fuelling in words rather than having it refused.
#[must_use]
pub fn render_training_plan_block(
    plan: &TrainingPlan,
    weeks: &[PlanWeek],
    today: CivilDate,
    catalogue: &PackagedCatalogue<'_>,
    fueling: &FuelingDisclosure,
) -> Option<String> {
    let mut out = String::with_capacity(1_024);
    out.push_str("\n\n## Current training plan (persisted)\n\n");
    out.push_str(
        "This plan is stored — it is the source of truth for \"my plan\", ahead of anything \
         in conversation memory. Adjust it by re-saving the changed week(s) via \
         `save_training_plan` (prospective only; past weeks are immutable).\n\n\
         It records what was PRESCRIBED, never what was done. A day marked \
         `[elapsed]` is a past prescription whose completion is unknown: read the \
         athlete's activities before saying whether that session happened, and \
         never report a prescribed session as completed. A day marked \
         `[coach's call]` is a session the athlete's coach chose to keep as \
         their own call: describe it as the coach's call, never argue it. A \
         day marked `[athlete's call]` is a session the athlete chose to keep \
         as it is, knowing where its evidence stands: describe it as their own \
         choice, never as a coach's, and never argue it.\n\n",
    );
    if let Some(withheld) = fueling.withheld() {
        // Outside Dravr's own surfaces the words name no flag: they read the
        // same for every athlete (carnet#1565).
        // A model the athlete keeps their health records from reads no flag
        // either (carnet#1544).
        out.push_str(match withheld.reason {
            WithheldReason::MedicalFlag => {
                "Fuelling amounts: a medical/PAR-Q flag is on file, so this athlete's clinician \
                 sets their carbohydrate, fluid and sodium amounts. Describe fuelling in words — \
                 what to take and when, never a rate — and leave `fueling` off every saved day: \
                 a save carrying it is refused, and stored rates show here as withheld.\n\n"
            }
            WithheldReason::ExternalTransport => {
                "Fuelling amounts are not given outside Dravr's own apps and channels. Describe \
                 fuelling in words — what to take and when, never a rate — and leave `fueling` \
                 off every saved day: a save carrying it is refused, and stored rates show here \
                 as withheld.\n\n"
            }
            WithheldReason::HealthRecordsWithheld => {
                "Fuelling amounts are withheld: this athlete keeps their health records from AI. \
                 Describe fuelling in words — what to take and when, never a rate — and leave \
                 `fueling` off every saved day: a save carrying it is refused, and stored rates \
                 show here as withheld.\n\n"
            }
        });
    }

    // Goal line with countdown when the race date parses; a season the
    // athlete started by adding a session has no race yet (carnet#1841).
    match plan.goal_race.as_ref() {
        Some(race) => {
            let countdown = parse_plan_date(&race.date)
                .map(|day| (day - today).num_days())
                .map_or_else(String::new, |d| format!(" — {d} days out"));
            let _ = writeln!(
                out,
                "Goal race: {} ({}) on {}{countdown}",
                sanitize_prompt_field(&race.name, MAX_FIELD_LEN),
                sanitize_prompt_field(&race.discipline, MAX_FIELD_LEN),
                race.date
            );
        }
        None => {
            let _ = writeln!(
                out,
                "Goal race: none yet — the athlete started this plan with no race."
            );
        }
    }
    // Only races still ahead. The calendar now survives a re-save that says
    // nothing about it, which is what an athlete wants and also means a race
    // stays on the plan after it is run — presenting last spring's B races to
    // the agent in September as things to prepare for.
    for race in plan
        .races
        .iter()
        .filter(|race| parse_plan_date(&race.date).is_none_or(|date| date >= today))
        .take(MAX_RACES_RENDERED)
    {
        let _ = writeln!(
            out,
            "Also on the calendar: {} ({}) on {} [{} priority]",
            sanitize_prompt_field(&race.name, MAX_FIELD_LEN),
            sanitize_prompt_field(&race.discipline, MAX_FIELD_LEN),
            race.date,
            race.priority.as_str()
        );
    }
    let _ = writeln!(
        out,
        "Strategy: {}",
        sanitize_prompt_field(&plan.strategy, MAX_STRATEGY_LEN)
    );

    if let Some(flavour) = plan.flavour.as_ref() {
        let chosen = match (flavour.selected_by, flavour.override_reason.as_deref()) {
            (SelectedBy::Rule, _) => "proposed by the selection rule".to_owned(),
            (by, Some(reason)) => format!(
                "chosen by the {} — {}",
                by.as_str(),
                sanitize_prompt_field(reason, MAX_FIELD_LEN)
            ),
            (by, None) => format!("chosen by the {}", by.as_str()),
        };
        let modifiers = if flavour.modifiers.is_empty() {
            String::new()
        } else {
            format!(
                " + {}",
                flavour
                    .modifiers
                    .iter()
                    .map(|m| m.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let _ = writeln!(
            out,
            "Flavour: {} ({} · {}{modifiers}), {chosen}",
            sanitize_prompt_field(&flavour.id, MAX_FIELD_LEN),
            flavour.family.as_str(),
            flavour.sequencing.as_str()
        );
    }
    if plan.season_start.is_some() || plan.season_end.is_some() {
        let _ = writeln!(
            out,
            "Season: {} to {}",
            plan.season_start.as_deref().unwrap_or("the first phase"),
            plan.season_end.as_deref().unwrap_or("the goal race")
        );
    }

    out.push_str("\nPhases:\n");
    for phase in plan.phases.iter().take(MAX_PHASES_RENDERED) {
        let marker = phase_marker(phase, today);
        let hours = phase
            .target_hours
            .map_or_else(String::new, |h| format!(", ~{h}h/wk"));
        let purpose = if phase.purpose.trim().is_empty() {
            String::new()
        } else {
            format!(
                " — {}",
                sanitize_prompt_field(&phase.purpose, MAX_FIELD_LEN)
            )
        };
        let _ = writeln!(
            out,
            "- {marker}{} × {}wk from {}{hours}: {}{purpose}",
            phase.kind.as_str(),
            phase.weeks,
            phase.start,
            sanitize_prompt_field(&phase.intent, MAX_FIELD_LEN)
        );
    }
    // Day-by-day detail for the current and next active weeks only.
    let selection = select_active_weeks(weeks, today, ACTIVE_WEEKS);

    // A header for every phase the rendered weeks actually touch, not only the
    // one covering today. The block renders a fortnight, and a fortnight that
    // crosses a phase boundary was being written against week one's targets
    // for both weeks — the taper's cap silently applied to the last build
    // week, or the build's applied to the first taper week.
    for (index, phase) in plan.phases.iter().enumerate() {
        if phase_touches_rendered_weeks(phase, &selection, today) {
            out.push_str(&render_phase_header(plan, index, phase, today, catalogue));
        }
    }
    let future_weeks = selection.deferred;
    for (position, selected) in selection.weeks.iter().enumerate() {
        let week = selected.week;
        let label = selected.label();
        // `position` is 0-based; the renderer's original numbering was 1-based.
        debug_assert!(
            position < ACTIVE_WEEKS,
            "select_active_weeks returned more than ACTIVE_WEEKS weeks: bug in the selector"
        );
        let focus = if week.focus.is_empty() {
            String::new()
        } else {
            format!(
                " — focus: {}",
                sanitize_prompt_field(&week.focus, MAX_FIELD_LEN)
            )
        };
        let _ = writeln!(out, "\n{label} (starting {}){focus}:", week.week_start);
        for day in &week.days {
            // `select_active_weeks` keeps the CURRENT week whole, so days already
            // behind `today` render beside days still ahead of it. Unmarked, they
            // read as statements of fact about the athlete's week — which is how
            // a Tuesday prescription became "t'as déjà fait ta séance vélo".
            let elapsed = if parse_plan_date(&day.date).is_some_and(|d| d < today) {
                "[elapsed] "
            } else {
                ""
            };
            // The coach, or the athlete on their own plan, kept this session
            // knowing where its evidence stands (carnet#1814, carnet#1841).
            let call = call_marker(day, &plan.user_id);
            if day.is_rest() {
                let _ = writeln!(
                    out,
                    "- {}: {elapsed}{call}rest — {}",
                    day.date,
                    sanitize_prompt_field(&day.workout, MAX_FIELD_LEN)
                );
            } else {
                let duration = day
                    .duration_min
                    .map_or_else(String::new, |m| format!(" {m}min"));
                let intensity = if day.intensity.is_empty() {
                    String::new()
                } else {
                    format!(
                        " [{}]",
                        sanitize_prompt_field(&day.intensity, MAX_FIELD_LEN)
                    )
                };
                let structure = if day.steps.is_empty() {
                    String::new()
                } else {
                    format!(" · steps: {}", steps_summary(&day.steps))
                };
                let fuel = day.fueling.as_ref().map_or_else(String::new, |f| {
                    format!(
                        " · fuel: {}",
                        sanitize_prompt_field(&fueling.clause(f), MAX_FIELD_LEN)
                    )
                });
                let _ = writeln!(
                    out,
                    "- {}: {elapsed}{call}{}{duration}{intensity} — {}{structure}{fuel}",
                    day.date,
                    sanitize_prompt_field(&day.sport, MAX_FIELD_LEN),
                    sanitize_prompt_field(&day.workout, MAX_FIELD_LEN),
                );
            }
        }
    }
    if future_weeks > 0 {
        let _ = writeln!(
            out,
            "\n({future_weeks} more stored week(s) — read them with `get_training_plan`.)"
        );
    }

    Some(out)
}

/// Progress marker (`[elapsed]`, `[current]`, or empty) for a phase relative
/// to `today`.
///
/// A phase that holds no start date carries no marker, and neither does one
/// whose span leaves the calendar: without an end there is nothing to place
/// today against.
fn phase_marker(phase: &PlanPhase, today: CivilDate) -> &'static str {
    let (Some(start), Some(end)) = (phase.start_date(), phase.end_exclusive()) else {
        return "";
    };
    if end <= today {
        "[elapsed] "
    } else if start <= today {
        "[current] "
    } else {
        ""
    }
}

/// Whether a phase overlaps any week the block is about to render.
///
/// The block shows a fortnight, so it must show the targets of every phase
/// that fortnight runs under. A week counts as touching a phase when the
/// phase covers any of its seven days: a week starting in build and ending in
/// taper belongs to both, and the agent needs both caps to write it.
///
/// Falls back to the phase covering `today` when no rendered week parses a
/// date, so a plan whose weeks are unreadable still shows the phase it is in
/// rather than nothing at all.
fn phase_touches_rendered_weeks(
    phase: &PlanPhase,
    selection: &WeekSelection<'_>,
    today: CivilDate,
) -> bool {
    let mut any_week_parsed = false;
    for selected in &selection.weeks {
        let Some(start) = parse_plan_date(&selected.week.week_start) else {
            continue;
        };
        any_week_parsed = true;
        if (0..i64::from(DAYS_PER_WEEK)).any(|offset| {
            start
                .checked_add_days(offset)
                .is_some_and(|day| phase.covers(day))
        }) {
            return true;
        }
    }
    !any_week_parsed && phase.covers(today)
}

/// The header for one phase the rendered fortnight runs under — the phase
/// covering today, and any other the fortnight reaches into: what it is for,
/// how long it has left, the targets it is written against, and the catalogue
/// templates that fit it — delivered platform-side every turn, so the agent
/// never spends a tool call learning what this phase allows.
fn render_phase_header(
    plan: &TrainingPlan,
    index: usize,
    phase: &PlanPhase,
    today: CivilDate,
    catalogue: &PackagedCatalogue<'_>,
) -> String {
    let mut out = String::with_capacity(512);
    let week = i64::from(DAYS_PER_WEEK);
    let weeks_left = phase
        .end_exclusive()
        .map_or_default(|end| ((end - today).num_days() + week - 1) / week);
    let _ = writeln!(
        out,
        "\nCurrent phase: {} ({} of {}), {weeks_left} week(s) left{}",
        phase.kind.as_str(),
        index + 1,
        plan.phases.len(),
        if phase.purpose.trim().is_empty() {
            String::new()
        } else {
            format!(
                " — {}",
                sanitize_prompt_field(&phase.purpose, MAX_FIELD_LEN)
            )
        }
    );
    if let Some(tid) = phase.tid_target.as_ref() {
        let _ = writeln!(
            out,
            "Time-in-zone target: below LT1 {}–{}%, between {}–{}%, above LT2 {}–{}%",
            pct(tid.z1.min),
            pct(tid.z1.max),
            pct(tid.z2.min),
            pct(tid.z2.max),
            pct(tid.z3.min),
            pct(tid.z3.max)
        );
    }
    let mut limits: Vec<String> = Vec::new();
    if let Some(cap) = phase.hard_sessions_max {
        limits.push(format!("at most {cap} hard session(s) a week"));
    }
    if let Some(pattern) = phase.loading_pattern {
        limits.push(format!("loading {pattern}"));
    }
    if let Some(share) = phase.volume_share_of_peak.as_ref() {
        limits.push(format!(
            "volume {}–{}% of the peak week",
            pct(share.min),
            pct(share.max)
        ));
    }
    if let Some(family) = phase.flavour_override {
        limits.push(format!("this phase runs {}", family.as_str()));
    }
    if !limits.is_empty() {
        let _ = writeln!(out, "Limits: {}", limits.join("; "));
    }
    let purposes: Vec<WorkoutPurpose> = if phase.session_mix.is_empty() {
        Vec::new()
    } else {
        let mut by_weight: Vec<(&WorkoutPurpose, &u8)> = phase.session_mix.iter().collect();
        by_weight.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        by_weight.into_iter().map(|(p, _)| *p).collect()
    };
    if purposes.is_empty() {
        let fitting = catalogue.workouts_matching(&WorkoutFilter {
            purpose: None,
            phase: Some(phase.kind),
            sport: None,
        });
        if !fitting.is_empty() {
            let _ = writeln!(
                out,
                "Templates that fit this phase (list_workout_templates phase={}): {}",
                phase.kind.as_str(),
                fitting
                    .iter()
                    .take(MAX_TEMPLATES_PER_PURPOSE * 3)
                    .map(|w| w.slug.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        return out;
    }
    out.push_str("Sessions this phase draws from, with the templates that fit:\n");
    for purpose in purposes {
        let fitting = catalogue.workouts_matching(&WorkoutFilter {
            purpose: Some(purpose),
            phase: Some(phase.kind),
            sport: None,
        });
        let slugs = if fitting.is_empty() {
            "no template fits this phase — write the session as steps".to_owned()
        } else {
            fitting
                .iter()
                .take(MAX_TEMPLATES_PER_PURPOSE)
                .map(|w| w.slug.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            out,
            "- {} (weight {}): {slugs}",
            purpose.as_str(),
            phase.session_mix.get(&purpose).copied().unwrap_or_default()
        );
    }
    out
}

/// A share of time as a whole percentage for the prompt.
fn pct(share: f32) -> String {
    format!("{:.0}", share * 100.0)
}

/// `true` when the plan's linked goal fact has expired (its `valid_until` is in
/// the past), meaning the living goal moved on and the plan snapshot is stale.
///
/// Backs the migration's "goal superseded => plan flagged stale on read". Lives
/// here rather than in the tool implementation so the `get_training_plan` tool
/// and the athlete-facing `/plan` command derive staleness the same way — the
/// alternative was a second copy of this predicate in `pierre-commands`.
///
/// A missing linked fact (deleted or replaced) counts as stale: the snapshot no
/// longer reflects a living goal.
///
/// # Errors
/// Propagates repository errors from the fact lookup.
pub async fn plan_goal_is_stale(
    repos: &RepositoryRegistry,
    tenant: TenantId,
    user_id: &str,
    goal_fact_id: &str,
) -> AppResult<bool> {
    let facts = repos
        .memory
        .list_user_facts(
            tenant,
            user_id,
            None,
            Some(FactKind::Goal),
            200,
            TransportPolicy::FirstPartyOnly,
        )
        .await?;
    let now = Timestamp::now();
    Ok(facts
        .iter()
        .find(|f| f.id == goal_fact_id)
        .is_none_or(|fact| fact.valid_until.is_some_and(|until| until < now)))
}
