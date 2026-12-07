// ABOUTME: What a turn is told about its sender's calendars: the next days, titled in their own conversation, busy only in a room
// ABOUTME: A platform message placed like the turn clock, sent once the contract teaches it and the calendar flag is on (carnet#2035)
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
//! ```
//!
//! In a room, whose reply the whole room reads, the same days say only when
//! the athlete is busy; the rendering, not the prompt, keeps titles and
//! places out ([`render_for_room`]). Only the sender's own seat gets it: a
//! coach's seat and a coach's thread about an athlete never do, so a human
//! coach never sees an athlete's calendar.
//!
//! ## Only where the contract teaches the block
//!
//! The message is sent only when the platform contract names
//! [`CALENDAR_CONTEXT_LEAD`], which carries the rules for using it (only
//! when placing or moving sessions; calendars only remove time). Until
//! contremaitre's contract does, after the deploy, the model is told nothing.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::feature_flags::FeatureKey;
use pierre_core::uuid_utils::parse_uuid;
use pierre_llm::ChatMessage;
use pierre_services::athlete_clock::athlete_zone;
use pierre_services::calendar_digest::{
    read_horizon_days, render_for_athlete, render_for_room, DigestReader,
};
use pierre_services::calendar_sources::GoogleCalendarClient;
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
    if !seat.sender_is_subject()
        || !ctx
            .prompt_registry
            .platform_contract_prompt()
            .contains(CALENDAR_CONTEXT_LEAD)
    {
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
    let zone = athlete_zone(repos, user_id).await;
    let google = GoogleCalendarClient::new();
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
    Ok(Some(calendar_message(&body, digest.horizon_days)))
}

/// The message text: the lead, then the digest, or a line saying the
/// calendars hold nothing over the horizon.
fn calendar_message(body: &str, horizon_days: u32) -> String {
    if body.is_empty() {
        format!("{CALENDAR_CONTEXT_LEAD}\nnothing on the calendar in the next {horizon_days} days")
    } else {
        format!("{CALENDAR_CONTEXT_LEAD}\n{body}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_opens_with_its_lead_and_says_an_empty_calendar() {
        assert_eq!(
            calendar_message("", 14),
            "Calendar for this turn:\nnothing on the calendar in the next 14 days",
            "bug: an empty calendar is not said under the lead"
        );
        assert!(
            calendar_message("Mon 2026-12-14: busy 08:30-17:30", 14)
                .starts_with(CALENDAR_CONTEXT_LEAD),
            "bug: the calendar message does not open with its lead"
        );
    }
}
