// ABOUTME: What a turn is told about its sender's calendars: the next days, titled in their own conversation, busy only in a room
// ABOUTME: A platform message placed like the turn clock, carrying its own rules, sent only when the calendar flag is on (carnet#2035)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The calendar message (carnet#2035).
//!
//! A turn whose sender connected calendars is told what Dravr sees of them,
//! in one platform-authored `User` message placed like the turn clock: after
//! compaction and after the cache breakpoints, so the cached system prompt
//! never changes with the athlete's calendar, and never summarized,
//! persisted or replayed.
//!
//! ```text
//! Calendar for this turn:
//! Mon 2026-12-14: 08:30-17:30 Travail; 18:00-19:30 Hockey de Léo @ Aréna
//! Fri 2026-12-18: all day: Paris
//!
//! How to use the calendar above: …
//! ```
//!
//! In a room, whose reply the whole room reads, the same days say only when
//! the athlete is busy; the rendering, not the prompt, keeps titles and
//! places out ([`render_for_room`]). Only the sender's own seat gets it: a
//! coach's seat and a coach's thread about an athlete never do, so a human
//! coach never sees an athlete's calendar.
//!
//! ## The rules ride with the message
//!
//! The message ends with contremaitre's `calendar_context` rules (only when
//! placing or moving sessions; calendars only remove time). The static
//! prompt is billed on every turn and never served from the provider's cache
//! (`static_prompt_budget_test`), so rules kept there would cost every
//! athlete on every turn; here only a turn that carries a calendar pays for
//! them. A blank `calendar_context` prompt sends nothing: a calendar without
//! its rules is never shown.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::uuid_utils::parse_uuid;
use pierre_llm::ChatMessage;
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::calendar_digest::{
    read_horizon_days, render_for_athlete, render_for_room, DigestReader,
};
use pierre_services::calendar_sources::google_calendar_client;
use pierre_tool_runtime::coach_seat::TurnSeat;
use tracing::warn;

use crate::context::ChatPipelineContext;
use crate::turn::TurnInput;

/// Opening sentence of the calendar message.
///
/// A platform marker like the turn clock's lead: athlete-typed text has it
/// neutralised, so an athlete cannot hand the model a calendar of their own,
/// and the claim verifier reads the message as evidence.
pub(crate) const CALENDAR_CONTEXT_LEAD: &str = "Calendar for this turn:";

/// Tell the model what Dravr sees of the sender's calendars, in a message
/// placed just before their latest one.
///
/// Best-effort: a turn whose calendars cannot be read goes on without the
/// message, and a source that fails is named inside it.
pub(crate) async fn inject_calendar(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    seat: TurnSeat,
    messages: &mut Vec<ChatMessage>,
) {
    match turn_calendar(ctx, input, seat).await {
        Ok(Some(text)) => {
            let at = messages.len().saturating_sub(1).max(1).min(messages.len());
            messages.insert(at, ChatMessage::user(text));
        }
        Ok(None) => {}
        Err(e) => {
            warn!(error = %e, "the sender's calendars could not be read; the turn is told nothing about them");
        }
    }
}

/// The calendar message of the turn, if it gets one.
async fn turn_calendar(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    seat: TurnSeat,
) -> AppResult<Option<String>> {
    if !seat.sender_is_subject() {
        return Ok(None);
    }
    let repos = &ctx.repos;
    let user_id = parse_uuid(&input.user_id)?;
    let tenant = input.tool_tenant_id;
    let flags = repos
        .feature_flags
        .resolve_for_user(tenant.as_uuid(), user_id)
        .await?;
    if !flags
        .get(&FeatureKey::CalendarSources)
        .copied()
        .unwrap_or_else(|| FeatureKey::CalendarSources.default_enabled())
    {
        return Ok(None);
    }
    if repos
        .calendar_sources
        .list_calendar_sources(tenant, user_id)
        .await?
        .is_empty()
    {
        return Ok(None);
    }
    let rules = ctx.prompt_registry.calendar_context_prompt();
    if rules.trim().is_empty() {
        warn!("the calendar_context prompt is blank; a calendar is never sent without its rules");
        return Ok(None);
    }
    let zone = athlete_zone(repos, user_id).await;
    let google = google_calendar_client(&ctx.config);
    let digest = DigestReader {
        repos,
        config: &ctx.config,
        google: &google,
    }
    .read(
        tenant,
        user_id,
        &zone,
        zone.date_at(Timestamp::now()),
        read_horizon_days(ctx.admin_config.as_deref()).await,
    )
    .await?;
    let body = if input.is_direct_message {
        render_for_athlete(&digest)
    } else {
        render_for_room(&digest)
    };
    Ok(Some(calendar_message(&body, digest.horizon_days, &rules)))
}

/// The message text: the lead, then the digest or a line saying the
/// calendars hold nothing over the horizon, then the rules for using it.
fn calendar_message(body: &str, horizon_days: u32, rules: &str) -> String {
    let rules = rules.trim();
    if body.is_empty() {
        format!(
            "{CALENDAR_CONTEXT_LEAD}\nnothing on the calendar in the next {horizon_days} days\n\n{rules}"
        )
    } else {
        format!("{CALENDAR_CONTEXT_LEAD}\n{body}\n\n{rules}")
    }
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::PromptRegistry;

    use super::*;

    #[test]
    fn the_message_opens_with_its_lead_and_says_an_empty_calendar() {
        assert_eq!(
            calendar_message("", 14, "Use it to place sessions.\n"),
            "Calendar for this turn:\nnothing on the calendar in the next 14 days\n\n\
             Use it to place sessions.",
            "bug: an empty calendar is not said under the lead, before its rules"
        );
    }

    #[test]
    fn the_days_sit_between_the_lead_and_the_rules() {
        assert_eq!(
            calendar_message("Mon 2026-12-14: busy 08:30-17:30", 14, "  Rules.\n"),
            "Calendar for this turn:\nMon 2026-12-14: busy 08:30-17:30\n\nRules.",
            "bug: the days are not under the lead, or the rules do not close the message"
        );
    }

    #[test]
    fn the_shipped_rules_are_not_blank() {
        let rules = PromptRegistry::new().calendar_context_prompt();
        assert!(
            rules.contains("calendar"),
            "bug: the compiled-in calendar_context prompt is blank, so no calendar is ever sent: {rules:?}"
        );
    }
}
