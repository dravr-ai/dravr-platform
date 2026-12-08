// ABOUTME: Whether a turn's message is the athlete's own ask for data, which capability recovery repairs when ungrounded
// ABOUTME: A lossy vocabulary read, and never of a prompt the platform wrote for its own post (carnet#2028)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The data-ask half of [`super::capability_recovery`]'s ungrounded trigger:
//! a turn that answered with no fetch and no injected data is repaired when
//! its message asked for data, and only a message the athlete sent can.

use pierre_core::models::TurnOrigin;

/// Lowercase substrings that make a turn *look like* a data ask.
///
/// This list used to gate whether the athlete's activities were fetched at all,
/// and in that job it was actively harmful: "Montre-moi l'évolution de mon
/// volume hebdomadaire sur les 3 derniers mois" matches none of these terms, so
/// a real Telegram turn reached the model with no activity data and the agent
/// answered from memory (2026-08-21). Grounding no longer consults it — an agent
/// that declares an activity window now always gets one.
///
/// It survives here because the job is different. Missing a term no longer
/// starves the model; it only means this best-effort repair pass does not run
/// on a turn where it might have helped. A lossy trigger for an extra check is
/// tolerable in a way that a lossy gate on the athlete's own data never was.
///
/// No phrasing of a factual correction matches a term here, and none needs to:
/// a correction is caught by the recovery stage's `DisputedClaims` trigger, which reads
/// no vocabulary. Nor is a coachless turn left to this list — it is grounded on
/// the default activity window before this pass runs (registre#201).
const DATA_ASK_TERMS: &[&str] = &[
    // Planning / prescription — needs the real training history to be specific.
    "plan",
    "programme",
    "program",
    "séance",
    "seance",
    "workout",
    "entraîne",
    "entraine",
    "semaine",
    "week",
    "taper",
    "périodis",
    "periodis",
    // Analysis / review / comparison — must cite real activities.
    "analys",
    "compare",
    "comparer",
    "comparaison",
    "progress",
    "progrès",
    "progres",
    "tendance",
    "trend",
    "charge",
    "training load",
    "forme",
    "performance",
    // Recommendation / guidance grounded in the athlete's data.
    "recommand",
    "recommend",
    "conseil",
    "suggèr",
    "sugger",
    "suggest",
    "que dois-je",
    "que faire",
    "what should i",
    "how am i",
    "comment je m",
    "dois-je",
    // Temporal + meal + outing words: a "qu'est-ce que je mange/fais
    // aujourd'hui" or "ma course de ce soir" question must ground in real
    // recent training (the agent's meal/session advice depends on today's
    // load). Their absence let the 2026-07-24 agent decline to fetch on a
    // recommendation turn. Errs toward a wasted fetch, per the contract above.
    "aujourd'hui",
    "aujourd hui",
    "today",
    "hier",
    "yesterday",
    "ce soir",
    "tonight",
    "demain",
    "tomorrow",
    "cette semaine",
    "dîner",
    "diner",
    "souper",
    "déjeuner",
    "dejeuner",
    "manger",
    "repas",
    "course",
    "sortie",
    "ravito",
    "ravitaillement",
];

/// Whether `message` reads as a request that ought to stand on real activities.
///
/// Deliberately a substring test and deliberately incomplete — see
/// [`DATA_ASK_TERMS`] for why that is acceptable at this call site and was not
/// at the one it came from.
fn looks_like_a_data_ask(message: &str) -> bool {
    let lower = message.to_lowercase();
    DATA_ASK_TERMS.iter().any(|&term| lower.contains(term))
}

/// Whether a turn whose message is `content` is the athlete asking for data.
///
/// Only the athlete's own words ask for anything: a message they sent, or
/// their earlier question the platform asks again
/// ([`TurnOrigin::prompt_is_the_athletes`]). The instruction the platform
/// writes for a post it started (a check-in, a morning brief) reads like a
/// data ask and is none: re-asked as one, it repaired 10 of 26 roster briefs
/// (carnet#2028).
pub(super) fn athlete_asked_for_data(origin: TurnOrigin, content: &str) -> bool {
    origin.prompt_is_the_athletes() && looks_like_a_data_ask(content)
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{PostPurpose, TurnOrigin};

    use super::athlete_asked_for_data;

    const ASK: &str = "Propose moi une sortie basée sur mon activité d'hier";

    #[test]
    fn the_athletes_own_data_ask_is_one() {
        assert!(
            athlete_asked_for_data(TurnOrigin::Athlete, ASK),
            "recovery bug: the athlete's data ask is no longer read as one"
        );
    }

    #[test]
    fn a_prompt_the_platform_wrote_is_never_the_athletes_data_ask() {
        assert!(
            !athlete_asked_for_data(
                TurnOrigin::Platform(PostPurpose::Routine),
                "Morning brief from these lines: who needs you today, and why"
            ),
            "recovery bug: the platform's own brief prompt was read as the athlete's data ask"
        );
        assert!(
            !athlete_asked_for_data(TurnOrigin::Platform(PostPurpose::CheckIn), ASK),
            "recovery bug: a check-in's prompt was read as the athlete's data ask"
        );
    }

    /// The backfill re-ask relays the athlete's own earlier question: it is
    /// their data ask, whoever sends it now.
    #[test]
    fn the_athletes_question_asked_again_is_still_their_data_ask() {
        assert!(
            athlete_asked_for_data(TurnOrigin::Platform(PostPurpose::BackfillComplete), ASK),
            "recovery bug: the athlete's own question, asked again once history loaded, \
             was no longer read as their data ask"
        );
    }

    #[test]
    fn a_social_message_is_no_data_ask() {
        assert!(
            !athlete_asked_for_data(TurnOrigin::Athlete, "Bravo !"),
            "recovery bug: a social message was read as a data ask"
        );
    }
}
