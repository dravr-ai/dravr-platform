// ABOUTME: Puts a ceiling on the static half of the system prompt, which we pay for on most turns
// ABOUTME: Growth here is billed at the provider's cache-WRITE premium whenever the cache is cold

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Why a budget, and why on the static half specifically.
//!
//! The Anthropic tier serves production chat and bills cached text at two
//! rates: a premium to write it, a fraction of the input price to read it back.
//! The head of the prompt (the contract, the persona, the tool index) lives an
//! hour and everything after it, the tool-discipline blocks included, five
//! minutes. Most turns come further apart than either: over the 30 days to
//! 2026-12-15, 571 of 1,108 turns opened on a call that read nothing back, and
//! 31% came within five minutes of the last one (carnet#2111). So a static byte
//! is written, at the premium, on about every other turn in the head and on
//! more than two turns in three after it.
//!
//! Where a block stands matters there. A block that changes from turn to turn
//! rewrites all that follows it, the conversation included, so it costs least
//! at the end.
//!
//! The Copilot CLI tier caches only its vendor's own preamble: measured
//! 2026-08-30, prefixes of 32 to 40k tokens were each served the same 13,964
//! cached tokens. There every static byte is written on every turn, wherever
//! it stands.
//!
//! The ceilings are deliberately loose. This is a ratchet against unnoticed
//! drift — the failure mode where a block grows a few hundred bytes at a time
//! and nobody sees the total — not a straitjacket on editing a prompt. Raise a
//! ceiling in the same commit that legitimately grows a block, and say what the
//! new bytes buy.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

use pierre_contremaitre::messaging_strings::{MessagingStringsRegistry, KEY_TURN_LANGUAGE};
use pierre_contremaitre::PromptRegistry;

/// Ceiling for the blocks present on EVERY turn, whatever the surface.
///
/// Measured 2026-08-30 at contremaitre 28bcc41: 36,947 B, of which
/// `platform_contract` alone is 22,784 — 62% of the always-on mass, and the
/// first place to look if this ever needs raising. Raised to 44,000 for the
/// ~3.2 KB of tool-use rules the public tool descriptions shed moving into
/// `tool_discipline_shared`: 43,128 B at contremaitre 79d0c88, 43,450 B at
/// 09dfb83, whose saved-recipes rule adds 322 B to that block. Raised to
/// 44,500 for the 710 B `platform_contract` gained at contremaitre a240d21b
/// (66321a7): the rule that the athlete's own words about a session and its
/// moving time change how the day is read — 44,160 B, and 44,374 B once
/// a3536e8 rewrote the calendar rule. Raised to 46,000 for the 1,032 B of
/// `platform_contract` rule 11 (contremaitre 4991cdc, carnet#1793): the
/// fenced `dravr-routine` block the agent writes so the platform can show a
/// routine card, which is the one switch of routines built with the agent —
/// 45,406 B. Raised to 49,000 for the tool-use rules the public tool
/// descriptions shed for the Claude directory policy (carnet#1996), now in
/// `tool_discipline_shared` so every agent on web and messaging keeps them:
/// which fields to read and quote, when to confirm, push or refresh, and how a
/// plan's sessions and fuelling are written — 48,483 B. Raised to 50,200 for
/// the rules the public output schemas shed for the same policy, now in
/// `tool_discipline_shared` (1,077 B): estimates and attributions, stale goals
/// and flavour inputs, envelope findings, coverage, withheld figures and
/// draft facts — 49,687 B. Raised to 50,400 for the `record_session_done` rule
/// its public description shed for the same policy (only what the athlete or
/// coach stated, never figures from another app): 50,279 B. Raised to 50,700
/// for `platform_contract` rule 12 (carnet#2208), which tells an athlete who
/// asks how to change agent, and ends on the button that does it: 50,594 B.
const ALWAYS_ON_CEILING: usize = 50_700;

/// Ceiling for a messaging turn, which adds the plain-text channel contract.
///
/// Measured 2026-08-30 at contremaitre 28bcc41: 45,853 B — the always-on set
/// plus `messaging_context` and the plain-text variant. Raised to 53,000 for
/// the same moved tool-use rules: 51,821 B at contremaitre 79d0c88, 52,143 B
/// at 09dfb83. Raised to 54,000 for the calendar rule contremaitre a3536e8
/// rewrote in `tool_discipline_shared` (the athlete's own plan reaches their
/// calendar only on their yes, and is never claimed pushed): 53,136 B.
/// Raised to 55,000 for the same rule 11 (contremaitre 4991cdc): 54,168 B.
/// Raised to 58,000 for the same tool-use rules the public tool descriptions
/// shed for the Claude directory policy (carnet#1996), carried by
/// `tool_discipline_shared` on this surface too: 57,250 B. Raised to 59,200
/// for the same output-schema rules (1,077 B): 58,454 B. Raised to 59,400 for
/// the roster agent's pointer to `answer_privately` in a group chat
/// (contremaitre 120ce6b): 59,209 B. Lowered back to 59,200 once contremaitre
/// 2f3b4eb trimmed that sentence (the tool's own description says when to
/// call it): 59,138 B.
const MESSAGING_CEILING: usize = 59_200;

/// The widest of the five turn-language directives.
///
/// Stage 7g.3b appends exactly one of them on every turn, so the worst case is
/// the one that costs most. Reading all five also means a locale added to the
/// registry enters this budget the day it lands, rather than the day someone
/// remembers to list it.
fn widest_turn_language_directive(strings: &MessagingStringsRegistry) -> usize {
    ["fr", "en", "es", "de", "pt"]
        .iter()
        .map(|locale| strings.get(KEY_TURN_LANGUAGE, locale).len())
        .max()
        .unwrap_or(0)
}

/// The blocks that reach the model on every turn regardless of surface.
///
/// `turn_language` joins the list at carnet#159: ~700 B naming the turn's
/// resolved locale, bought because the alternative was the model inferring the
/// language from the athlete's words against tens of KB of English context —
/// and losing, in French, on a turn reporting medical symptoms. It is billed
/// per turn like everything else here, which is why it is measured here rather
/// than left out because it comes from a different registry.
fn always_on(
    registry: &PromptRegistry,
    strings: &MessagingStringsRegistry,
) -> Vec<(&'static str, usize)> {
    vec![
        (
            "platform_contract",
            registry.platform_contract_prompt().len(),
        ),
        ("pierre_system", registry.pierre_system_prompt().len()),
        (
            "tool_discipline (web)",
            registry.tool_discipline_prompt().len(),
        ),
        (
            "tool_discipline_shared",
            registry.tool_discipline_shared_prompt().len(),
        ),
        (
            "progression_guardrails",
            registry.progression_guardrails_prompt().len(),
        ),
        ("turn_language", widest_turn_language_directive(strings)),
    ]
}

/// The static prompt has a ceiling, and every byte under it is sent on every turn.
#[test]
fn the_always_on_prompt_stays_within_budget() {
    let registry = PromptRegistry::new();
    let strings = MessagingStringsRegistry::new();
    let parts = always_on(&registry, &strings);
    let total: usize = parts.iter().map(|(_, n)| n).sum();

    for (name, bytes) in &parts {
        assert!(
            *bytes > 0,
            "{name} resolved to nothing — a registry miss would shrink the \
             budget while silently removing a rule the model needs"
        );
    }

    assert!(
        total <= ALWAYS_ON_CEILING,
        "always-on prompt is {total} B, over the {ALWAYS_ON_CEILING} B ceiling.\n\
         Breakdown: {parts:?}\n\
         Every byte here is re-sent on EVERY turn, and billed at the cache-write \
         premium on each one that finds the cache cold. Raise the ceiling in the \
         same commit if the growth is warranted, and say what it buys."
    );
}

/// Messaging pays for the channel contract on top.
#[test]
fn a_messaging_turn_stays_within_budget() {
    let registry = PromptRegistry::new();
    let strings = MessagingStringsRegistry::new();
    let total: usize = registry.platform_contract_prompt().len()
        + registry.pierre_system_prompt().len()
        + registry.tool_discipline_messaging_prompt().len()
        + registry.tool_discipline_shared_prompt().len()
        + registry.progression_guardrails_prompt().len()
        + registry.messaging_context_prompt().len()
        + widest_turn_language_directive(&strings);

    assert!(
        total <= MESSAGING_CEILING,
        "messaging static prompt is {total} B, over the {MESSAGING_CEILING} B ceiling"
    );
}

/// The two surface variants stay comparable in size.
///
/// They are selected exclusively — one or the other, never both — so a large
/// divergence means a rule landed on one surface and not the other, which is
/// the drift the shared block was extracted to prevent.
#[test]
fn the_two_surface_variants_have_not_drifted_apart() {
    let registry = PromptRegistry::new();
    let web = registry.tool_discipline_prompt().len();
    let messaging = registry.tool_discipline_messaging_prompt().len();

    let (larger, smaller) = if web > messaging {
        (web, messaging)
    } else {
        (messaging, web)
    };
    assert!(
        larger - smaller < 3_000,
        "the surface tool-discipline documents differ by {} B (web {web}, \
         messaging {messaging}). They are selected exclusively, so a gap this \
         wide usually means a rule was added to one and not the other.",
        larger - smaller
    );
}
