// ABOUTME: The two asks an athlete may write in plain words instead of a command: help, and change agent
// ABOUTME: Matches a whole message in the five locales and names the slash command that answers it (carnet#2208)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Plain words that are a command (carnet#2208).
//!
//! Deliberately strict, like the onboarding answers: the whole message must be
//! the ask. "help" opens the help card; "help me with my long run" is a
//! question for the agent. Both commands only show a card, so a message read
//! wrongly changes nothing.
//!
//! [`crate::dispatch::try_dispatch`] never reads these: whether a surface
//! takes plain words is its caller's decision.

use dravr_tronc::text::fold_for_match;

/// The command that shows the help card.
const HELP: &str = "/help";

/// The command that shows the athlete's agents, each a tap away.
const AGENT: &str = "/agent";

/// "help" in the five locales, folded.
const HELP_WORDS: [&str; 5] = ["help", "aide", "ayuda", "hilfe", "ajuda"];

/// "change agent" in the five locales, folded, as the apps' own button says
/// it and as an athlete types it.
const AGENT_WORDS: [&str; 23] = [
    "change agent",
    "change agents",
    "change my agent",
    "switch agent",
    "switch agents",
    "switch my agent",
    "changer d'agent",
    "changer agent",
    "changer mon agent",
    "changer l'agent",
    "cambiar de agente",
    "cambiar agente",
    "cambiar mi agente",
    "cambiar el agente",
    "agent wechseln",
    "agenten wechseln",
    "den agenten wechseln",
    "meinen agenten wechseln",
    "mudar de agente",
    "mudar agente",
    "mudar o meu agente",
    "trocar de agente",
    "trocar agente",
];

/// The slash command `text` asks for in plain words, when the whole message
/// is that ask; `None` for anything else, a slash command included.
#[must_use]
pub fn command_for(text: &str) -> Option<&'static str> {
    let folded = fold_for_match(&text.replace('\u{2019}', "'"));
    let ask = folded.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '.' | '!' | '?' | '\u{a1}' | '\u{bf}')
    });
    if HELP_WORDS.contains(&ask) {
        Some(HELP)
    } else if AGENT_WORDS.contains(&ask) {
        Some(AGENT)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::{
        MessagingStringsRegistry, KEY_AGENT_WELCOME_CHANGE_LABEL,
    };

    use super::*;

    /// The agents offer this label as a quick reply, whose tap sends the words.
    #[test]
    fn the_change_agent_label_opens_the_list_in_every_locale() {
        let strings = MessagingStringsRegistry::new();
        for locale in ["en", "fr", "es", "de", "pt"] {
            let label = strings.get(KEY_AGENT_WELCOME_CHANGE_LABEL, locale);
            assert_eq!(
                command_for(&label),
                Some(AGENT),
                "bug: {label} is a question"
            );
        }
    }

    #[test]
    fn the_whole_ask_is_read_in_every_locale() {
        for ask in [
            "help",
            "Help!",
            "Aide ?",
            "\u{a1}Ayuda!",
            "HILFE",
            " ajuda ",
        ] {
            assert_eq!(command_for(ask), Some(HELP), "bug: {ask} is not help");
        }
        for ask in [
            "Change agent",
            "switch my agent?",
            "Changer d'agent",
            "changer d\u{2019}agent",
            "\u{bf}Cambiar de agente?",
            "Agent wechseln",
            "Mudar de agente",
        ] {
            assert_eq!(command_for(ask), Some(AGENT), "bug: {ask} is not the ask");
        }
    }

    #[test]
    fn a_longer_message_is_the_agents_to_answer() {
        for text in [
            "",
            "?",
            "/help",
            "help me with my long run",
            "I want to change agent because mine is too strict",
            "how does recovery help",
            "agent",
        ] {
            assert_eq!(command_for(text), None, "bug: {text:?} became a command");
        }
    }
}
