// ABOUTME: What a turn is told about its sender's routines: the ones they built, the card that waits, the offer cue
// ABOUTME: A platform message sent only once the contract teaches the routine block; never stored or replayed

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The routines message (carnet#1793).
//!
//! A turn on which a routine may be drafted is told what its sender already
//! has, in one platform-authored `User` message placed like the turn clock:
//!
//! ```text
//! Routines for this turn:
//! r1 · mon wed fri 07:00 · on · "Morning legs check" · do: Ask me how my legs feel.
//! r2 · daily 21:00 · paused · "Sleep question" · do: Ask me when I plan to sleep.
//! r3 · after each ride ≥ 90 min · on · "Fuelling check" · do: Tell me whether I fuelled enough.
//! waiting card · sun 18:00 · "Sunday week review" · do: Review my last seven days.
//! offer: yes
//! ```
//!
//! A routine a human coach built about an athlete, or about their roster,
//! says so on its line (carnet#1886):
//!
//! ```text
//! r4 · mon 07:00 · on · about Alex Tremblay · "Alex's week" · do: Summarise Alex's last seven days.
//! r5 · fri 16:00 · on · about your athletes · "Friday roster" · do: Tell me who trained less than usual.
//! ```
//!
//! The athlete is named only while they are on the coach's roster, which the
//! roster already shows the coach; otherwise the line reads `about a former
//! athlete`. Whether they share anything is never read here.
//!
//! The model never sees a routine's id. `r<n>` is the routine's place among
//! its owner's own, oldest first, and the card stage resolves it against
//! that same list ([`crate::routine_card`]), so a reference can only name a
//! routine of this owner and a made-up one names nothing.
//!
//! ## Inert until the contract teaches the block
//!
//! The message is sent only when the platform contract the turn runs under
//! names the routine fence. Until that prompt rule lands the model is told
//! nothing and writes no block, so the whole feature is off.
//!
//! ## The offer cue
//!
//! `offer: yes` tells the model it may propose a routine unprompted. It is
//! written when the message says something recurs ([`keyword_cue`]) without
//! already naming a routine ([`names_a_routine`]), no card waits in the
//! conversation, none was offered to this person in the last
//! [`OFFER_QUIET_DAYS`] days, and they are under the limit.
//!
//! ## The unusual-break routine
//!
//! In the sender's own conversation the message ends on one more line about
//! the unusual-break routine (carnet#1793), so the model answers "is it on?"
//! truthfully and knows the one moment it may suggest it:
//!
//! ```text
//! breaks: on
//! ```
//!
//! `breaks: on` or `breaks: paused` while they have the routine;
//! `breaks: available` when they have none, never answered about one, train
//! without a human coach, and their own message talks about a break
//! ([`break_cue`]). The decision is [`crate::routine_card::breaks_note`]'s;
//! nothing of their training is read for it, and writing `available` spends
//! the one suggestion.

use std::collections::HashMap;

use dravr_tronc::dates::{Elapsed, Timestamp, Weekday};
use pierre_core::errors::AppResult;
use pierre_core::models::{
    ActivityFilter, InputSource, Routine, RoutineScope, RoutineState, RoutineTrigger, SportFamily,
    Weekdays, MAX_ACTIVE_CUSTOM_ROUTINES,
};
use pierre_core::untrusted::{display_line, ROSTER_NAME_MAX_CHARS};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::RepositoryRegistry;
use pierre_llm::ChatMessage;
use pierre_services::coached_athlete::on_roster;
use pierre_services::user_routines::{self, Owner};
use pierre_tool_runtime::coach_seat::TurnSeat;
use tracing::warn;
use uuid::Uuid;

use super::platform_markers::defang_athlete_text;
use super::routine_draft::{FENCE_INFO, WEEKDAYS, WEEKEND};
use crate::envelope::ReplyBlockKind;
use crate::routine_card::{
    breaks_note, custom_routines, turn_may_draft, waiting_draft, Drafter, ParkedDraft,
    OFFER_EXPOSURE_ID,
};
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// Opening sentence of the routines message.
///
/// A platform marker like the turn clock's: neutralized in text a person
/// typed, so nobody can hand the model routines, a waiting card or an offer
/// of their own.
pub(crate) const ROUTINES_CONTEXT_LEAD: &str = "Routines for this turn:";

/// How many of its owner's routines the message lists, newest first.
const MAX_LISTED: usize = 6;

/// How much of a listed routine's instruction the message quotes, in
/// characters. The waiting card's is quoted whole: it is what a redraft
/// completes.
const LISTED_INSTRUCTION_CHARS: usize = 160;

/// How long after a card was offered the keyword cue stays quiet, in days.
pub(crate) const OFFER_QUIET_DAYS: i64 = 7;

/// The words that say something recurs, when a calendar unit follows.
const RECURRENCE: [&[&str]; 5] = [
    &["every"],
    &["each"],
    &["chaque"],
    &["tous", "les"],
    &["toutes", "les"],
];

/// How many words after a recurrence word a calendar unit may stand: "every
/// other day", "tous les deux jours".
const UNIT_WITHIN: usize = 2;

/// The calendar units a recurrence word counts with, singular.
const UNITS: [&str; 27] = [
    "day",
    "morning",
    "evening",
    "night",
    "week",
    "weekend",
    "month",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "jour",
    "matin",
    "soir",
    "semaine",
    "week-end",
    "mois",
    "lundi",
    "mardi",
    "mercredi",
    "jeudi",
    "vendredi",
    "samedi",
    "dimanche",
];

/// The words that say "every day" on their own.
const STANDALONE: [&str; 2] = ["daily", "everyday"];

/// The French stem that says "every day" on its own: `quotidien`,
/// `quotidienne`, `quotidiennement`, `au quotidien`.
const STANDALONE_STEM: &str = "quotidien";

/// What a standalone word describes when it is a quantity, not a habit: "my
/// daily calorie target", "mon apport quotidien".
const QUANTITIES: [&str; 16] = [
    "calorie", "calories", "intake", "target", "goal", "load", "limit", "budget", "average",
    "total", "steps", "apport", "objectif", "charge", "moyenne", "pas",
];

/// `message` lowercased and cut into words. A hyphen stays inside a word
/// ("week-end", "check-in"); anything else that is not a letter or a digit
/// separates two.
fn words(message: &str) -> Vec<String> {
    message
        .to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '-'))
        .map(|word| word.trim_matches('-').to_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether `word` is a calendar unit, singular or plural.
fn is_unit(word: &str) -> bool {
    UNITS.contains(&word)
        || word
            .strip_suffix('s')
            .is_some_and(|singular| UNITS.contains(&singular))
}

/// Whether `message` says something recurs: "every Monday", "each morning",
/// "tous les deux jours", "daily".
///
/// A recurrence word counts only with a calendar unit within
/// [`UNIT_WITHIN`] words after it, so "every time my knee hurts",
/// "everything" and "chaque fois" say nothing. A standalone word does not
/// count beside a quantity it describes ("daily calorie target", "apport
/// quotidien").
#[must_use]
pub(crate) fn keyword_cue(message: &str) -> bool {
    let words = words(message);
    let word_at = |at: usize| words.get(at).map(String::as_str);
    (0..words.len()).any(|at| {
        let recurs = RECURRENCE.iter().any(|phrase| {
            let said = phrase
                .iter()
                .enumerate()
                .all(|(offset, part)| word_at(at + offset) == Some(*part));
            let after = at + phrase.len();
            said && (after..after + UNIT_WITHIN).any(|unit| word_at(unit).is_some_and(is_unit))
        });
        let word = words[at].as_str();
        let french = word.starts_with(STANDALONE_STEM);
        let quantity = |neighbour: Option<&str>| neighbour.is_some_and(|w| QUANTITIES.contains(&w));
        // In French the quantity comes first: "apport quotidien".
        let described =
            quantity(word_at(at + 1)) || (french && quantity(at.checked_sub(1).and_then(word_at)));
        recurs || ((STANDALONE.contains(&word) || french) && !described)
    })
}

/// The phrases that say the sender is in a break from training, or coming
/// back from one, each as the words [`words`] cuts it into.
const BREAK_TALK: [&[&str]; 16] = [
    &["break"],
    &["breaks"],
    &["time", "off"],
    &["haven", "t", "trained"],
    &["stopped", "training"],
    &["out", "of", "rhythm"],
    &["getting", "back"],
    &["pause"],
    &["pauses"],
    &["arrêt"],
    &["pas", "entraîné"],
    &["pas", "entraînée"],
    &["plus", "de", "rythme"],
    &["reprise"],
    &["reprendre"],
    &["repris"],
];

/// Whether `message` talks about a break in training: "I took a break",
/// "haven't trained in two weeks", « j'ai du mal à reprendre ».
///
/// A pre-filter and nothing more: it spares the reads behind
/// `breaks: available` on every other turn, and the model still judges
/// whether suggesting the routine fits what was said.
#[must_use]
pub(crate) fn break_cue(message: &str) -> bool {
    let words = words(message);
    (0..words.len()).any(|at| {
        BREAK_TALK.iter().any(|phrase| {
            phrase
                .iter()
                .enumerate()
                .all(|(offset, part)| words.get(at + offset).is_some_and(|word| word == part))
        })
    })
}

/// Whether `message` already names a routine: a request for one, which the
/// contract's rule covers without a hint.
#[must_use]
pub(crate) fn names_a_routine(message: &str) -> bool {
    let words = words(message);
    words.iter().enumerate().any(|(at, word)| {
        word.starts_with("routine")
            || word.starts_with("remind")
            || word.starts_with("rappel")
            || matches!(word.as_str(), "check-in" | "checkin" | "brief" | "briefs")
            || (word == "check" && words.get(at + 1).is_some_and(|next| next == "in"))
    })
}

/// `days` in the words the routine block reads them back in.
fn days_words(days: Weekdays) -> String {
    const SHORT: [(Weekday, &str); 7] = [
        (Weekday::Mon, "mon"),
        (Weekday::Tue, "tue"),
        (Weekday::Wed, "wed"),
        (Weekday::Thu, "thu"),
        (Weekday::Fri, "fri"),
        (Weekday::Sat, "sat"),
        (Weekday::Sun, "sun"),
    ];
    if days == Weekdays::EVERY_DAY {
        return "daily".to_owned();
    }
    if days == Weekdays::of(&WEEKDAYS) {
        return "weekdays".to_owned();
    }
    if days == Weekdays::of(&WEEKEND) {
        return "weekends".to_owned();
    }
    SHORT
        .iter()
        .filter(|(day, _)| days.contains(*day))
        .map(|(_, word)| *word)
        .collect::<Vec<_>>()
        .join(" ")
}

/// When a routine an activity fires runs, in the words the routines message
/// lists it by: "after each ride ≥ 90 min".
fn event_words(filter: ActivityFilter) -> String {
    let activity = match filter.sport() {
        Some(SportFamily::Running) => "run",
        Some(SportFamily::Cycling) => "ride",
        Some(SportFamily::Swimming) => "swim",
        Some(SportFamily::Other) | None => "activity",
    };
    filter.min_minutes().map_or_else(
        || format!("after each {activity}"),
        |minutes| format!("after each {activity} ≥ {minutes} min"),
    )
}

/// When a routine fires, in the words the routines message lists it by: its
/// days and hour, or the activities that fire it.
fn when_words(trigger: RoutineTrigger) -> String {
    match trigger {
        RoutineTrigger::Schedule(schedule) => {
            format!("{} {:02}:00", days_words(schedule.days()), schedule.hour())
        }
        RoutineTrigger::ActivityLanded(filter) => event_words(filter),
    }
}

/// Text a person wrote, as the message quotes it: platform framings
/// neutralized, double quotes turned single so it cannot close its own
/// quotation, cut at `max_chars` when one is given.
fn quoted(text: &str, max_chars: Option<usize>) -> String {
    let plain = defang_athlete_text(text).replace('"', "'");
    match max_chars {
        Some(max) if plain.chars().count() > max => {
            let cut: String = plain.chars().take(max).collect();
            format!("{cut}…")
        }
        _ => plain,
    }
}

/// Whom a routine or a waiting card is about, in the words its line says it
/// in; empty for one about its owner.
///
/// `athlete` is the roster name of the athlete a routine about one is about,
/// `None` once they are off its owner's roster. A name is athlete-chosen
/// text: one line, defanged, bounded.
fn about_words(scope: RoutineScope, athlete: Option<&str>) -> String {
    match (scope, athlete) {
        // A group's routine is never on its owner's list.
        (RoutineScope::Me | RoutineScope::Group, _) => String::new(),
        (RoutineScope::Roster, _) => "about your athletes · ".to_owned(),
        (RoutineScope::Athlete, Some(name)) => format!(
            "about {} · ",
            defang_athlete_text(&display_line(name, ROSTER_NAME_MAX_CHARS))
        ),
        (RoutineScope::Athlete, None) => "about a former athlete · ".to_owned(),
    }
}

/// The roster name of each athlete among `subjects` who is on `coach`'s
/// roster now; one who left it is absent. Consent is not read.
async fn roster_names(
    repos: &RepositoryRegistry,
    coach: Uuid,
    subjects: impl Iterator<Item = Uuid>,
) -> AppResult<HashMap<Uuid, String>> {
    let mut names = HashMap::new();
    for athlete in subjects {
        if names.contains_key(&athlete) {
            continue;
        }
        if let Some(seat) = on_roster(repos, coach, athlete).await? {
            names.insert(athlete, seat.display_name);
        }
    }
    Ok(names)
}

/// The routines message, or `None` when there is nothing to tell.
///
/// `routines` are the ones the owner built with the agent, oldest first;
/// `waiting` is the card that waits in the conversation; `offer` says
/// whether an unprompted offer is cued. `athletes` holds the roster name of
/// each athlete a routine or the card is about who is on its owner's roster
/// now.
#[must_use]
pub(crate) fn routines_message(
    routines: &[Routine],
    waiting: Option<&ParkedDraft>,
    offer: bool,
    athletes: &HashMap<Uuid, String>,
) -> Option<String> {
    let named = |subject: Option<Uuid>| {
        subject
            .and_then(|athlete| athletes.get(&athlete))
            .map(String::as_str)
    };
    let listed: Vec<String> = routines
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(at, routine)| {
            let custom = routine.custom.as_ref()?;
            let when = when_words(routine.trigger?);
            let state = match routine.state {
                RoutineState::Active => "on",
                RoutineState::Paused => "paused",
            };
            Some(format!(
                "r{} · {when} · {state} · {}\"{}\" · do: {}",
                at + 1,
                about_words(routine.scope, named(routine.subject)),
                quoted(&custom.title, None),
                quoted(&custom.instruction, Some(LISTED_INSTRUCTION_CHARS)),
            ))
        })
        .take(MAX_LISTED)
        .collect();
    if listed.is_empty() && waiting.is_none() && !offer {
        return None;
    }
    let mut lines = vec![ROUTINES_CONTEXT_LEAD.to_owned()];
    lines.extend(listed);
    if let Some(card) = waiting {
        let changes = card
            .routine_id
            .and_then(|id| routines.iter().position(|routine| routine.id == id))
            .map_or_default(|at| format!("changes r{} · ", at + 1));
        let when = card.event.map_or_else(
            || {
                format!(
                    "{} {:02}:00",
                    days_words(Weekdays::from_bits(card.days).unwrap_or(Weekdays::NONE)),
                    card.hour
                )
            },
            event_words,
        );
        lines.push(format!(
            "waiting card · {changes}{when} · {}\"{}\" · do: {}",
            about_words(card.scope, named(card.subject)),
            quoted(&card.title, None),
            quoted(&card.instruction, None),
        ));
    }
    if offer {
        lines.push("offer: yes".to_owned());
    }
    Some(lines.join("\n"))
}

/// Everything the routines message is decided from.
pub(crate) struct RoutineContextFor<'a> {
    /// The pipeline's shared state.
    pub ctx: &'a ChatPipelineContext,
    /// The turn.
    pub input: &'a TurnInput,
    /// What the turn's surface draws.
    pub profile: &'a SurfaceProfile,
    /// Whose data the turn reads.
    pub seat: TurnSeat,
    /// Whether a guided walk owns the thread.
    pub guided_flow_active: bool,
}

/// Tell the model about the sender's routines, in a message placed just
/// before their latest one, like the turn clock: after compaction, so it is
/// never summarized, and out of the cached system prompt.
///
/// It is sent in the sender's own conversation and in their thread about an
/// athlete they reach, the two rooms a routine may be drafted in.
///
/// Nothing is inserted on a turn that may not draft a routine, on a surface
/// that draws no buttons, before the contract teaches the block, or when
/// there is nothing to tell. Best-effort: a turn whose routines cannot be
/// read goes on without the message.
pub(crate) async fn inject_routines(
    target: &RoutineContextFor<'_>,
    messages: &mut Vec<ChatMessage>,
) {
    let text = match turn_routines(target).await {
        Ok(Some(text)) => text,
        Ok(None) => return,
        Err(e) => {
            warn!(error = %e, "the sender's routines could not be read; the turn is told nothing about them");
            return;
        }
    };
    let at = messages.len().saturating_sub(1).max(1).min(messages.len());
    messages.insert(at, ChatMessage::user(text));
}

/// The routines message of the turn, if it gets one.
async fn turn_routines(target: &RoutineContextFor<'_>) -> AppResult<Option<String>> {
    let RoutineContextFor {
        ctx,
        input,
        profile,
        seat,
        guided_flow_active,
    } = target;
    if !turn_may_draft(input, *seat, *guided_flow_active)
        || !profile.render.renders(ReplyBlockKind::Actions)
        || !ctx
            .prompt_registry
            .platform_contract_prompt()
            .contains(FENCE_INFO)
    {
        return Ok(None);
    }
    let repos = &ctx.repos;
    let user_id = parse_uuid(&input.user_id)?;
    let owner = Owner::resolve(repos, user_id, input.tool_tenant_id).await?;
    let routines = custom_routines(repos, owner).await?;
    let drafter = Drafter {
        user_id,
        tenant_id: input.tool_tenant_id,
        conversation: &input.conversation_id,
    };
    let waiting = waiting_draft(repos, &drafter).await?;
    let subjects = routines
        .iter()
        .filter_map(|routine| routine.subject)
        .chain(waiting.as_ref().and_then(|waiting| waiting.draft.subject));
    let athletes = roster_names(repos, user_id, subjects).await?;
    let offer = waiting.is_none()
        && input.input_source == InputSource::Typed
        && keyword_cue(&input.content)
        && !names_a_routine(&input.content)
        && offer_is_due(ctx, owner).await?;
    let message = routines_message(
        &routines,
        waiting.as_ref().map(|waiting| &waiting.draft),
        offer,
        &athletes,
    );
    // The unusual-break routine is an athlete's own: it is spoken of only in
    // their own conversation.
    let breaks = if *seat == TurnSeat::Subject {
        breaks_note(ctx, input, owner).await?
    } else {
        None
    };
    Ok(with_breaks(message, breaks))
}

/// `message` ending on the line about the unusual-break routine, when there
/// is one to write: a message of its own when there was nothing else to
/// tell.
fn with_breaks(message: Option<String>, breaks: Option<&str>) -> Option<String> {
    let Some(breaks) = breaks else {
        return message;
    };
    let lead = message.unwrap_or_else(|| ROUTINES_CONTEXT_LEAD.to_owned());
    Some(format!("{lead}\n{breaks}"))
}

/// Whether an unprompted offer may be made to `owner` now: they are under
/// the limit, and no card was offered to them in the last
/// [`OFFER_QUIET_DAYS`] days. Read only once the cue matched.
async fn offer_is_due(ctx: &ChatPipelineContext, owner: Owner) -> AppResult<bool> {
    let repos = &ctx.repos;
    if user_routines::active_custom(repos, owner).await? >= MAX_ACTIVE_CUSTOM_ROUTINES {
        return Ok(false);
    }
    let quiet_since = Timestamp::now() - Elapsed::days(OFFER_QUIET_DAYS);
    let exposures = repos
        .use_case_exposures
        .use_case_exposures(owner.acting, owner.user_id)
        .await?;
    Ok(!exposures.iter().any(|exposure| {
        exposure.use_case_id == OFFER_EXPOSURE_ID
            && exposure
                .last_shown_at
                .is_some_and(|shown| shown > quiet_since)
    }))
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{
        BriefSettings, CustomRoutine, Review, RoutineKind, RoutineScope, Schedule, TenantId,
        INSTRUCTION_CHARS, TITLE_MAX_CHARS,
    };
    use uuid::Uuid;

    use super::*;
    use crate::routine_card::Cue;

    fn routine(title: &str, instruction: &str, days: Weekdays, hour: u32) -> Routine {
        Routine {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            owner_user_id: Uuid::new_v4(),
            kind: RoutineKind::Custom,
            scope: RoutineScope::Me,
            trigger: Schedule::try_new(days, hour).map(RoutineTrigger::Schedule),
            state: RoutineState::Active,
            next_slot: None,
            next_fire: None,
            deferrals: 0,
            last_fired_at: None,
            brief: BriefSettings::default(),
            subject: None,
            group: None,
            custom: Some(CustomRoutine {
                instruction: instruction.to_owned(),
                title: title.to_owned(),
                asks: false,
                push: true,
                review: Review::default(),
            }),
        }
    }

    fn card(routine_id: Option<Uuid>, instruction: &str) -> ParkedDraft {
        ParkedDraft {
            conversation_id: "c1".to_owned(),
            routine_id,
            days: Weekdays::of(&[Weekday::Sun]).bits(),
            hour: 18,
            event: None,
            instruction: instruction.to_owned(),
            title: "Sunday week review".to_owned(),
            asks: false,
            scope: RoutineScope::Me,
            subject: None,
            cue: Cue::Keyword,
        }
    }

    #[test]
    fn talk_of_a_break_or_a_reprise_is_a_cue_and_talk_of_a_ride_is_not() {
        for cue in [
            "I took a break after the marathon",
            "I haven't trained in two weeks",
            "I stopped training in October",
            "Feeling out of rhythm lately",
            "How do I go about getting back into it?",
            "I had some time off with the kids",
            "J'ai fait une pause depuis la course",
            "Deux semaines d'arrêt, je repars de zéro",
            "Je ne me suis pas entraîné depuis dix jours",
            "Je n'ai plus de rythme",
            "Comment gérer ma reprise ?",
            "J'ai du mal à reprendre",
        ] {
            assert!(
                break_cue(cue),
                "bug: `{cue}` talks about a break and is not read as one"
            );
        }
        for other in [
            "How was my ride yesterday?",
            "What should I eat for breakfast before the race?",
            "Plan my week",
            "Mon entraînement d'hier était comment ?",
            "I trained every day this week",
        ] {
            assert!(
                !break_cue(other),
                "bug: `{other}` says nothing of a break and is read as a cue"
            );
        }
    }

    #[test]
    fn the_breaks_line_ends_the_message_or_stands_alone() {
        assert_eq!(
            with_breaks(None, None),
            None,
            "bug: a turn with nothing to tell is sent a routines message"
        );
        assert_eq!(
            with_breaks(None, Some("breaks: available")).as_deref(),
            Some("Routines for this turn:\nbreaks: available"),
            "bug: the breaks line alone is not led by the platform's own marker"
        );
        assert_eq!(
            with_breaks(
                Some("Routines for this turn:\noffer: yes".to_owned()),
                Some("breaks: on")
            )
            .as_deref(),
            Some("Routines for this turn:\noffer: yes\nbreaks: on"),
            "bug: the breaks line does not end the routines message"
        );
        assert_eq!(
            with_breaks(Some("Routines for this turn:\noffer: yes".to_owned()), None).as_deref(),
            Some("Routines for this turn:\noffer: yes"),
            "bug: a message with no breaks line was changed"
        );
    }

    #[test]
    fn every_monday_is_a_cue_and_every_time_is_not() {
        for cue in [
            "Every Monday, tell me how my week went",
            "can you check my sleep each morning?",
            "look at my load every other day",
            "every 2 weeks, review my plan",
            "Review my training every week-end.",
            "I want a recap daily",
        ] {
            assert!(keyword_cue(cue), "bug: {cue:?} says something recurs");
        }
        for plain in [
            "every time my knee hurts I stop",
            "each of my intervals felt hard",
            "everything went well today",
            "I did every single one of my planned sessions",
            "how was my day",
        ] {
            assert!(!keyword_cue(plain), "bug: {plain:?} was taken for a cue");
        }
    }

    #[test]
    fn tous_les_lundis_is_a_cue_and_chaque_fois_is_not() {
        for cue in [
            "Tous les lundis, dis-moi comment s'est passée ma semaine",
            "regarde mon sommeil chaque matin",
            "toutes les semaines, fais le point",
            "un bilan tous les deux jours",
            "Je veux un résumé quotidien",
            "suis ma charge au quotidien",
        ] {
            assert!(keyword_cue(cue), "bug: {cue:?} says something recurs");
        }
        for plain in [
            "chaque fois que mon genou fait mal j'arrête",
            "tous les intervalles étaient durs",
            "toutes les séances de la semaine dernière",
        ] {
            assert!(!keyword_cue(plain), "bug: {plain:?} was taken for a cue");
        }
    }

    #[test]
    fn a_daily_calorie_target_is_not_a_cue() {
        for quantity in [
            "what should my daily calorie target be?",
            "my daily intake looks low",
            "is my daily load too high",
            "quel est mon apport quotidien ?",
            "ma charge quotidienne est-elle trop haute",
            "mon objectif quotidien de pas",
        ] {
            assert!(
                !keyword_cue(quantity),
                "bug: {quantity:?} describes a quantity, not something to do every day"
            );
        }
        assert!(
            keyword_cue("tell me my calories daily, in the evening"),
            "bug: a daily habit about a quantity is still a habit"
        );
    }

    #[test]
    fn a_message_that_names_a_routine_is_a_request_not_a_cue() {
        for request in [
            "Set up a routine to review my week every Sunday",
            "remind me every morning to stretch",
            "A daily reminder to drink would help",
            "rappelle-moi chaque soir de m'étirer",
            "un rappel tous les lundis",
            "move my check-in to every Monday",
            "send the brief every day at 6",
        ] {
            assert!(
                keyword_cue(request) && names_a_routine(request),
                "bug: {request:?} asks for a routine by name"
            );
        }
        assert!(
            !names_a_routine("every Sunday evening, review my week"),
            "bug: a message that names no routine was read as a request for one"
        );
    }

    #[test]
    fn a_routine_an_activity_fires_is_listed_by_its_activities_not_a_clock() {
        let after = |sport, minutes| {
            ActivityFilter::try_new(sport, minutes).expect("bug: a filter in range was refused")
        };
        let fuelling = Routine {
            trigger: Some(RoutineTrigger::ActivityLanded(after(
                Some(SportFamily::Cycling),
                Some(90),
            ))),
            ..routine(
                "Fuelling check",
                "Tell me whether I fuelled enough for this ride.",
                Weekdays::EVERY_DAY,
                7,
            )
        };
        let waiting = ParkedDraft {
            days: 0,
            hour: 0,
            event: Some(after(None, None)),
            ..card(None, "Tell me how the session went.")
        };
        let message = routines_message(&[fuelling], Some(&waiting), false, &HashMap::new())
            .expect("bug: an owner with an event routine is told nothing");
        assert_eq!(
            message,
            "Routines for this turn:\n\
             r1 · after each ride ≥ 90 min · on · \"Fuelling check\" · do: Tell me whether I fuelled enough for this ride.\n\
             waiting card · after each activity · \"Sunday week review\" · do: Tell me how the session went.",
            "bug: a routine an activity fires is listed with a day and an hour, or not at all"
        );
    }

    #[test]
    fn the_routines_message_never_carries_an_id() {
        let routines = [
            routine(
                "Morning legs check",
                "Ask me how my legs feel before I look at the plan.",
                Weekdays::of(&[Weekday::Mon, Weekday::Wed, Weekday::Fri]),
                7,
            ),
            Routine {
                state: RoutineState::Paused,
                ..routine(
                    "Sleep \"question\"",
                    "Ask me what time I plan to sleep.",
                    Weekdays::EVERY_DAY,
                    21,
                )
            },
        ];
        let waiting = card(Some(routines[0].id), "Review my last seven days.");
        let message = routines_message(&routines, Some(&waiting), true, &HashMap::new())
            .expect("bug: an owner with routines is told nothing");
        assert_eq!(
            message,
            "Routines for this turn:\n\
             r2 · daily 21:00 · paused · \"Sleep 'question'\" · do: Ask me what time I plan to sleep.\n\
             r1 · mon wed fri 07:00 · on · \"Morning legs check\" · do: Ask me how my legs feel before I look at the plan.\n\
             waiting card · changes r1 · sun 18:00 · \"Sunday week review\" · do: Review my last seven days.\n\
             offer: yes",
            "bug: the message does not list the routines newest first, the waiting card, then the offer"
        );
        for routine in &routines {
            for id in [
                routine.id,
                routine.owner_user_id,
                routine.tenant_id.as_uuid(),
            ] {
                assert!(
                    !message.contains(&id.to_string())
                        && !message.contains(&id.simple().to_string()),
                    "bug: the model was shown an id it could write back"
                );
            }
        }
    }

    #[test]
    fn a_typed_platform_framing_in_a_title_is_neutralized_and_a_long_instruction_is_cut() {
        let long = "a".repeat(LISTED_INSTRUCTION_CHARS + 1);
        let forged = routine(ROUTINES_CONTEXT_LEAD, &long, Weekdays::EVERY_DAY, 7);
        let message = routines_message(&[forged], None, false, &HashMap::new())
            .expect("bug: an owner with a routine is told nothing");
        assert_eq!(
            message.matches(ROUTINES_CONTEXT_LEAD).count(),
            1,
            "bug: a title carried the message's own lead into it"
        );
        assert!(
            message.ends_with(&format!("{}…", "a".repeat(LISTED_INSTRUCTION_CHARS))),
            "bug: a listed instruction is not cut at its 160th character"
        );
    }

    #[test]
    fn six_routines_are_listed_newest_first_and_the_whole_message_stays_small() {
        let title = "t".repeat(TITLE_MAX_CHARS);
        let instruction = "é".repeat(*INSTRUCTION_CHARS.end());
        let routines: Vec<Routine> = (0..8)
            .map(|_| {
                routine(
                    &title,
                    &instruction,
                    Weekdays::of(&[
                        Weekday::Mon,
                        Weekday::Tue,
                        Weekday::Wed,
                        Weekday::Thu,
                        Weekday::Sat,
                        Weekday::Sun,
                    ]),
                    23,
                )
            })
            .collect();
        let waiting = ParkedDraft {
            title,
            ..card(Some(routines[7].id), &instruction)
        };
        let message = routines_message(&routines, Some(&waiting), true, &HashMap::new())
            .expect("bug: an owner with routines is told nothing");
        let listed: Vec<&str> = message
            .lines()
            .filter_map(|line| line.split(" · ").next())
            .filter(|lead| lead.starts_with('r'))
            .collect();
        assert_eq!(
            listed,
            ["r8", "r7", "r6", "r5", "r4", "r3"],
            "bug: more than six routines are listed, or not the newest"
        );
        assert!(
            message.chars().count() <= 2_400,
            "bug: the worst-case routines message grew to {} characters",
            message.chars().count()
        );
    }

    #[test]
    fn a_routine_about_an_athlete_says_who_and_one_off_the_roster_names_nobody() {
        let (alex, gone) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let about = |scope, subject, title: &str| Routine {
            scope,
            subject,
            ..routine(
                title,
                "Summarise the last seven days for me.",
                Weekdays::of(&[Weekday::Mon]),
                7,
            )
        };
        let routines = [
            about(RoutineScope::Athlete, Some(alex), "Alex's week"),
            about(RoutineScope::Roster, None, "Friday roster"),
            about(RoutineScope::Athlete, Some(gone), "Old routine"),
            about(RoutineScope::Me, None, "My week"),
        ];
        let waiting = ParkedDraft {
            scope: RoutineScope::Athlete,
            subject: Some(alex),
            ..card(None, "Tell me how Alex slept this week.")
        };
        let athletes = HashMap::from([(alex, "Alex\nTremblay".to_owned())]);
        let message = routines_message(&routines, Some(&waiting), false, &athletes)
            .expect("bug: a coach with routines is told nothing");
        assert_eq!(
            message,
            "Routines for this turn:\n\
             r4 · mon 07:00 · on · \"My week\" · do: Summarise the last seven days for me.\n\
             r3 · mon 07:00 · on · about a former athlete · \"Old routine\" · do: Summarise the last seven days for me.\n\
             r2 · mon 07:00 · on · about your athletes · \"Friday roster\" · do: Summarise the last seven days for me.\n\
             r1 · mon 07:00 · on · about Alex Tremblay · \"Alex's week\" · do: Summarise the last seven days for me.\n\
             waiting card · sun 18:00 · about Alex Tremblay · \"Sunday week review\" · do: Tell me how Alex slept this week.",
            "bug: a routine about someone else does not say who on one line, or names an athlete \
             who left the roster"
        );
        for id in [alex, gone] {
            assert!(
                !message.contains(&id.to_string()),
                "bug: the model was shown an athlete's id"
            );
        }
    }

    #[test]
    fn no_routine_and_no_cue_adds_nothing_to_the_turn() {
        assert_eq!(
            routines_message(&[], None, false, &HashMap::new()),
            None,
            "bug: a turn with nothing to tell was sent a routines message"
        );
        assert_eq!(
            routines_message(&[], None, true, &HashMap::new()).as_deref(),
            Some("Routines for this turn:\noffer: yes"),
            "bug: a cued offer with no routine is not told to the model"
        );
    }
}
