// ABOUTME: A press on a routine card's button, answered by the platform in one line with no model call
// ABOUTME: Confirm claims the draft, single use, and creates or changes the routine; a change card's press goes to its own module

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::civil_clock::format_civil_day;
use dravr_tronc::dates::Timestamp;
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_CARD_ATHLETE_GONE, KEY_ROUTINES_CARD_CHANGED,
    KEY_ROUTINES_CARD_CHANGED_EVENT, KEY_ROUTINES_CARD_CONFIRMED,
    KEY_ROUTINES_CARD_CONFIRMED_EVENT, KEY_ROUTINES_CARD_DECLINED, KEY_ROUTINES_CARD_ELSEWHERE,
    KEY_ROUTINES_CARD_EXPIRED, KEY_ROUTINES_CARD_GONE, KEY_ROUTINES_CARD_LIMIT,
    KEY_ROUTINES_CARD_ROUTINE_MISSING,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{DraftRefusal, RoutineScope, TenantId, MAX_ACTIVE_CUSTOM_ROUTINES};
use pierre_core::usage_log::{self, LimitHit};
use pierre_database::repositories::{
    is_routine_draft, ClaimOutcome, ROUTINE_BASELINE_DRAFT_ACTION, ROUTINE_CHANGE_OFFER_ACTION,
};
use pierre_services::user_routines::{self, Change, ChangeOrigin, Owner, Written};
use tracing::info;
use uuid::Uuid;

use super::wording::{clock, days_phrase, event_phrase, refusal_line};
use super::{baseline, change, parked, report_lapsed, CardChoice, Drafter, Offer, ParkedDraft};
use crate::ChatPipelineContext;

/// The limit's name in the usage log.
const LIMIT_TYPE: &str = "max_active_custom_routines";

/// Who pressed a card's button, and where.
pub(crate) struct CardTap<'a> {
    /// Who sent the turn.
    pub user_id: Uuid,
    /// The tenant they act in, where their drafts are parked.
    pub tenant_id: TenantId,
    /// The conversation the press arrived in.
    pub conversation_id: &'a str,
    /// Whether they sent the turn themselves: a turn the platform composed
    /// presses nothing.
    pub sent_by_user: bool,
    /// The locale the answer is written in.
    pub locale: &'a str,
    /// The chat surface, for the usage log.
    pub surface: &'a str,
}

/// The one line answering a press on the `choice` button of the card on
/// draft `token`.
///
/// Confirm creates or changes the routine and, for a scheduled one, queues
/// its wake, once: the
/// claim is single use, so a second press answers that the card was already
/// answered. At the limit it answers so and keeps the draft, so the owner
/// can pause a routine and press again. Not now discards the draft.
///
/// # Errors
///
/// A database error when the draft, the owner or the routine cannot be read
/// or written.
pub(crate) async fn answer(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    choice: CardChoice,
    token: &str,
) -> AppResult<String> {
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    let line = |key: &str| strings.get(key, tap.locale);
    if !tap.sent_by_user {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    }
    let drafter = Drafter {
        user_id: tap.user_id,
        tenant_id: tap.tenant_id,
        conversation: tap.conversation_id,
    };
    let (user_id, tenant_id) = (tap.user_id.to_string(), tap.tenant_id.to_string());
    let Some(action) = repos
        .agent_drafts
        .pending_action(token, &user_id, &tenant_id)
        .await?
    else {
        return unanswerable(ctx, tap, &drafter, token).await;
    };
    if action.tool_name == ROUTINE_CHANGE_OFFER_ACTION {
        return change::answer(ctx, tap, choice, &action).await;
    }
    if choice == CardChoice::Delete {
        // Only a change card has a third button: on any other card the
        // press spends nothing and changes nothing.
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    }
    if action.tool_name == ROUTINE_BASELINE_DRAFT_ACTION {
        return baseline::answer(ctx, tap, choice, &action).await;
    }
    let Some(draft) = parked(&action) else {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    };
    if draft.conversation_id != tap.conversation_id {
        info!(user_id = %tap.user_id, "a routine card was answered outside the conversation it was drafted in; nothing spent");
        return Ok(line(KEY_ROUTINES_CARD_ELSEWHERE));
    }
    let owner = Owner::resolve(repos, tap.user_id, tap.tenant_id).await?;
    if choice == CardChoice::Confirm && draft.routine_id.is_none() {
        let active = user_routines::active_custom(repos, owner).await?;
        if active >= MAX_ACTIVE_CUSTOM_ROUTINES {
            return Ok(at_limit(strings, tap, active));
        }
    }
    let resolution = match choice {
        CardChoice::Confirm => "confirmed",
        CardChoice::NotNow | CardChoice::Delete => "denied",
    };
    let claimed = repos
        .agent_drafts
        .claim_pending_action(token, &user_id, &tenant_id, resolution)
        .await?;
    if !matches!(claimed, ClaimOutcome::Claimed(_)) {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    }
    if choice == CardChoice::NotNow {
        info!(
            target: "notify",
            event = "routine.declined",
            user_id = %tap.user_id,
            tenant_id = %tap.tenant_id,
            cue = draft.cue.as_str(),
            offer = draft.offer().as_str(),
            how = "not_now",
            scope = draft.scope.as_str(),
            "routine card declined"
        );
        return Ok(line(KEY_ROUTINES_CARD_DECLINED));
    }
    confirm(ctx, tap, owner, &draft).await
}

/// The line answering a press on a card no draft waits under: one that
/// elapsed is flipped and reported here, anything else was answered already,
/// or was never this person's.
async fn unanswerable(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    drafter: &Drafter<'_>,
    token: &str,
) -> AppResult<String> {
    let line = |key: &str| ctx.messaging_strings_registry.get(key, tap.locale);
    let (user_id, tenant_id) = (tap.user_id.to_string(), tap.tenant_id.to_string());
    let stale = ctx
        .repos
        .agent_drafts
        .claim_pending_action(token, &user_id, &tenant_id, "denied")
        .await?;
    Ok(match stale {
        ClaimOutcome::Expired(action) if is_routine_draft(&action.tool_name) => {
            report_lapsed(drafter, &action);
            line(KEY_ROUTINES_CARD_EXPIRED)
        }
        ClaimOutcome::Expired(action) if action.tool_name == ROUTINE_BASELINE_DRAFT_ACTION => {
            baseline::report_lapsed(&action);
            line(KEY_ROUTINES_CARD_EXPIRED)
        }
        ClaimOutcome::Expired(action) if action.tool_name == ROUTINE_CHANGE_OFFER_ACTION => {
            change::lapsed_press(ctx, tap, &action).await?
        }
        _ => line(KEY_ROUTINES_CARD_GONE),
    })
}

/// The line answering a Confirm at the limit, logged as a limit reached.
fn at_limit(strings: &MessagingStringsRegistry, tap: &CardTap<'_>, active: u32) -> String {
    let (user_id, tenant_id) = (tap.user_id.to_string(), tap.tenant_id.to_string());
    usage_log::limit_reached(&LimitHit {
        user_id: &user_id,
        tenant_id: Some(&tenant_id),
        limit_type: LIMIT_TYPE,
        current: i64::from(active),
        limit: i64::from(MAX_ACTIVE_CUSTOM_ROUTINES),
        surface: tap.surface,
    });
    strings.render(KEY_ROUTINES_CARD_LIMIT, tap.locale, &[&active.to_string()])
}

/// Make the routine a claimed `draft` describes, or apply the change it
/// describes, and say what happened.
async fn confirm(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    owner: Owner,
    draft: &ParkedDraft,
) -> AppResult<String> {
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    let scheduler = ctx.routine_scheduler.as_deref();
    let now = Timestamp::now();
    let written = match draft.routine_id {
        // Whom it is about is checked again here, against the roster as it
        // stands now: an athlete who left it since the card gets no routine.
        // What they share is not asked.
        None => match (draft.validated(), draft.about()) {
            (Ok(validated), Some(about)) => {
                user_routines::create(repos, scheduler, owner, &validated, about, now).await?
            }
            (Err(refusal), _) => Written::Refused(refusal),
            (Ok(_), None) => Written::Refused(DraftRefusal::ScopeUnavailable),
        },
        Some(id) => {
            // A routine keeps the trigger it was created with: the card
            // changes the days and hour of a scheduled one, the filter of one
            // an activity fires.
            let timed = draft.event.is_none();
            let change = Change {
                days: timed.then(|| draft.weekdays()),
                hour: timed.then_some(draft.hour),
                filter: draft.event,
                instruction: Some(draft.instruction.clone()),
                title: Some(draft.title.clone()),
                asks: Some(draft.asks),
                ..Change::default()
            };
            user_routines::change(
                repos,
                scheduler,
                owner,
                id,
                &change,
                ChangeOrigin::Dravr,
                now,
            )
            .await?
        }
    };
    let routine = match written {
        Written::Done(routine) => routine,
        Written::AtLimit { active } => return Ok(at_limit(strings, tap, active)),
        Written::Refused(DraftRefusal::ScopeUnavailable)
            if draft.scope == RoutineScope::Athlete =>
        {
            return Ok(strings.get(KEY_ROUTINES_CARD_ATHLETE_GONE, tap.locale));
        }
        Written::Refused(refusal) => {
            return Ok(refusal_line(strings, tap.locale, refusal));
        }
        // A routine card changes only a routine built with the agent: the
        // unusual-break routine has a card of its own, and `r<n>` never
        // names it.
        Written::NotFound | Written::Builtin(_) | Written::NeedsCard | Written::NoSuchSetting => {
            return Ok(strings.get(KEY_ROUTINES_CARD_ROUTINE_MISSING, tap.locale));
        }
    };
    info!(
        target: "notify",
        event = "routine.accepted",
        user_id = %tap.user_id,
        tenant_id = %tap.tenant_id,
        cue = draft.cue.as_str(),
        offer = draft.offer().as_str(),
        kind = routine.kind.as_str(),
        scope = routine.scope.as_str(),
        "routine card confirmed"
    );
    if let Some(filter) = draft.event {
        let after = event_phrase(strings, tap.locale, filter, draft.scope);
        let key = match draft.offer() {
            Offer::Change => KEY_ROUTINES_CARD_CHANGED_EVENT,
            Offer::Create => KEY_ROUTINES_CARD_CONFIRMED_EVENT,
        };
        return Ok(strings.render(key, tap.locale, &[&draft.title, &after]));
    }
    let days = days_phrase(strings, tap.locale, draft.weekdays());
    let hour = clock(draft.hour);
    Ok(match draft.offer() {
        Offer::Change => strings.render(
            KEY_ROUTINES_CARD_CHANGED,
            tap.locale,
            &[&draft.title, &days, &hour],
        ),
        Offer::Create => {
            let zone = user_routines::owner_zone(repos, tap.user_id).await?;
            let next = routine
                .next_fire
                .map_or_default(|fire| format_civil_day(zone.date_at(fire), tap.locale));
            strings.render(
                KEY_ROUTINES_CARD_CONFIRMED,
                tap.locale,
                &[&draft.title, &days, &hour, &next],
            )
        }
    })
}
