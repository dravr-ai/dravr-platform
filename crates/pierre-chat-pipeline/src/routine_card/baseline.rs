// ABOUTME: The unusual-break routine's card: the consent an athlete reads and turns on, and the card that turns it off
// ABOUTME: Worded by the platform alone; a press is answered with no model call and records the grant with the text shown

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The unusual-break card (carnet#1793, carnet#1797).
//!
//! The model asks for it with one line, `watch: breaks`
//! ([`crate::stages::routine_draft`]). Everything the athlete then reads is
//! the platform's: what Dravr learns, from which data, why, that it is
//! profiling, who sees the result and how to stop. No word of the block
//! reaches the card.
//!
//! ## Which card is drawn
//!
//! | The athlete's routine | Card | Buttons |
//! |---|---|---|
//! | on | that it is on, and when it checks | Turn off / Keep on |
//! | none, or paused, and no human coach receives their training | the consent | Turn on / No thanks |
//! | none, or paused, and they share with a human coach | none: one line saying why | |
//!
//! A routine that is on can always be turned off here, whoever the athlete
//! shares with: withdrawing is as easy as granting, on the channel they
//! granted from.
//!
//! ## What a press does
//!
//! - **Turn on** checks again that no human coach receives the athlete's
//!   training, then writes the routine and its receipt in one transaction
//!   ([`break_nudge::turn_on`]). The receipt holds the card's text as it was
//!   drawn, which is parked with the card: what the athlete confirmed is what
//!   they saw, even if the catalogue moved in between.
//! - **No thanks** writes nothing and reads nothing. It is remembered
//!   ([`BASELINE_OFFER_EXPOSURE_ID`] tapped), so Dravr never suggests the
//!   routine again; asking for it still works.
//! - **Turn off** pauses the routine, which withdraws the consent.
//!
//! ## When the agent may suggest it
//!
//! Once, when a self-coached athlete's own message talks about a break
//! ([`breaks_note`] writes `breaks: available` into the turn's routines
//! message). Never after a No thanks, never once a grant or a withdrawal is
//! on record, and not within [`SUGGEST_QUIET_DAYS`] of a card that lapsed.
//! Giving the hint spends it: the routine is recorded as shown before the
//! line is written, whatever the model then does with it.
//! Nothing of the athlete's training is read to decide it.
//!
//! The card is parked under a name of its own
//! ([`ROUTINE_BASELINE_DRAFT_ACTION`]), which a binary from before this
//! routine reads as no draft: it answers such a card as already answered.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_BASELINE_CARD_COACHED,
    KEY_ROUTINES_BASELINE_CARD_CONFIRMED, KEY_ROUTINES_BASELINE_CARD_DECLARED,
    KEY_ROUTINES_BASELINE_CARD_DECLINED, KEY_ROUTINES_BASELINE_CARD_EFFECT,
    KEY_ROUTINES_BASELINE_CARD_HEADING, KEY_ROUTINES_BASELINE_CARD_HOW,
    KEY_ROUTINES_BASELINE_CARD_KEEP_ON, KEY_ROUTINES_BASELINE_CARD_KEPT_ON,
    KEY_ROUTINES_BASELINE_CARD_NO_THANKS, KEY_ROUTINES_BASELINE_CARD_POLICY,
    KEY_ROUTINES_BASELINE_CARD_PROFILING, KEY_ROUTINES_BASELINE_CARD_STATUS_ON,
    KEY_ROUTINES_BASELINE_CARD_STOP, KEY_ROUTINES_BASELINE_CARD_TURNED_OFF,
    KEY_ROUTINES_BASELINE_CARD_TURN_OFF, KEY_ROUTINES_BASELINE_CARD_TURN_ON,
    KEY_ROUTINES_BASELINE_CARD_WHAT, KEY_ROUTINES_BASELINE_CARD_WHO, KEY_ROUTINES_CARD_ELSEWHERE,
    KEY_ROUTINES_CARD_GONE, KEY_ROUTINES_CARD_REFUSED_HOUR, KEY_ROUTINES_CARD_WHEN,
    KEY_ROUTINES_DAYS_EVERY_DAY,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    InputSource, Routine, RoutineState, Schedule, BASELINE_NUDGE_HOUR, BREAK_BASELINE_PURPOSE,
};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::repositories::{
    ClaimOutcome, PendingAgentDraft, Withdrawal, CONSENT_SOURCE_CHAT_CARD,
    ROUTINE_BASELINE_DRAFT_ACTION,
};
use pierre_database::RepositoryRegistry;
use pierre_services::break_nudge::{self, ConfirmedCard};
use pierre_services::break_nudge_events;
use pierre_services::coach_sharing::self_coached;
use pierre_services::user_routines::{self, Owner};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use super::subject::DraftRoom;
use super::wording::clock;
use super::{
    append_line, waiting_draft, CardChoice, CardStage, CardTap, Drafter, RoutineCard,
    DRAFT_TTL_HOURS, OFFER_EXPOSURE_ID, PARK_REASON,
};
use crate::stages::routine_context::{break_cue, OFFER_QUIET_DAYS};
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// The starter-exposure id the consent card is recorded under: shown when it
/// is drawn, tapped on a No thanks. No catalogue id, so no starter ranker
/// reads it. Persisted: rows carry it.
///
/// Filed in the athlete's home tenant, where the routine and its receipts
/// live, whichever tenant they were acting in: a No thanks is the person's
/// answer, and holds wherever they next write from.
pub(crate) const BASELINE_OFFER_EXPOSURE_ID: &str = "baseline_offer";

/// How long after a consent card was drawn the agent is not told it may
/// suggest the routine again, in days: a card left unanswered is not asked
/// again for a month.
const SUGGEST_QUIET_DAYS: i64 = 30;

/// How long after a hint was given a card drawn in answer to it is read as
/// hinted: a turn, with room for a slow model.
const HINT_FRESH: Elapsed = Elapsed::minutes(10);

/// Where the athlete's rights are set out, as the card names it.
const PRIVACY_POLICY: &str = "dravr.ai/privacy";

/// What the routines message says of the routine while it is on.
pub(crate) const BREAKS_ON: &str = "breaks: on";
/// What it says while the routine is paused.
pub(crate) const BREAKS_PAUSED: &str = "breaks: paused";
/// What it says when the agent may suggest the routine on this turn.
pub(crate) const BREAKS_AVAILABLE: &str = "breaks: available";

/// The card as it waits for its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ParkedConsent {
    /// The conversation it was drawn in, the only one it is answered from.
    pub conversation_id: String,
    /// The hour of the athlete's own clock the routine would check at.
    pub hour: u32,
    /// It is the card of a routine that is on: its first button turns it
    /// off. Otherwise it is the consent, and its first button turns it on.
    pub turn_off: bool,
    /// The card's text, as it was drawn: what a grant records.
    pub wording: String,
    /// The language it was drawn in.
    pub locale: String,
    /// The platform told the agent on that turn that it could suggest it.
    #[serde(default)]
    pub hinted: bool,
}

/// The card `action` holds; `None` (logged) for a row of another kind or
/// one that cannot be read.
fn parked(action: &PendingAgentDraft) -> Option<ParkedConsent> {
    if action.tool_name != ROUTINE_BASELINE_DRAFT_ACTION {
        return None;
    }
    serde_json::from_value(action.arguments.clone())
        .inspect_err(|e| {
            warn!(error = %e, pending_id = %action.id, "a parked unusual-break card cannot be read; it turns nothing on");
        })
        .ok()
}

/// The consent card's text in `locale`, for a routine checking at `hour` of
/// the clock `zone` names. `None` when any of its lines has no words: a
/// consent that does not say everything is not shown.
#[must_use]
pub(crate) fn consent_wording(
    strings: &MessagingStringsRegistry,
    locale: &str,
    hour: u32,
    zone: &str,
) -> Option<String> {
    let every_day = strings.get(KEY_ROUTINES_DAYS_EVERY_DAY, locale);
    let when = strings.render(
        KEY_ROUTINES_CARD_WHEN,
        locale,
        &[&every_day, &clock(hour), zone],
    );
    let lines = [
        strings.get(KEY_ROUTINES_BASELINE_CARD_HEADING, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_WHAT, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_HOW, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_DECLARED, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_PROFILING, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_EFFECT, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_WHO, locale),
        strings.get(KEY_ROUTINES_BASELINE_CARD_STOP, locale),
        when,
        strings.render(KEY_ROUTINES_BASELINE_CARD_POLICY, locale, &[PRIVACY_POLICY]),
    ];
    if every_day.trim().is_empty() || lines.iter().any(|line| line.trim().is_empty()) {
        return None;
    }
    Some(lines.join("\n"))
}

/// The card a block that watches breaks earns the reply `content`, with its
/// text appended; `None` when it earns none.
///
/// Only in the sender's own conversation (`room`): a coach's thread about
/// an athlete is not where anyone consents for themselves.
pub(super) async fn card_for_breaks(
    stage: &CardStage<'_>,
    room: &DraftRoom,
    asked_hour: Option<u32>,
    content: &mut String,
) -> Option<RoutineCard> {
    if !matches!(room, DraftRoom::Own) {
        info!(conversation_id = %stage.input.conversation_id, "an unusual-break block outside its sender's own conversation was dropped");
        return None;
    }
    match propose(stage, asked_hour).await {
        Ok(Drawn::Card(text, card)) => {
            append_line(content, &text);
            Some(card)
        }
        Ok(Drawn::Line(line)) => {
            append_line(content, &line);
            None
        }
        Ok(Drawn::Nothing) => None,
        Err(e) => {
            warn!(error = %e, conversation_id = %stage.input.conversation_id, "the unusual-break card could not be parked; the reply carries no card");
            None
        }
    }
}

/// What a block that watches breaks came to.
enum Drawn {
    /// A card: its text, to end the reply on, and its buttons.
    Card(String, RoutineCard),
    /// No card, and the one line saying why.
    Line(String),
    /// No card and nothing to say: the card has no words in this language.
    Nothing,
}

/// Decide, word and park the card.
async fn propose(stage: &CardStage<'_>, asked_hour: Option<u32>) -> AppResult<Drawn> {
    let CardStage {
        ctx,
        input,
        profile,
        ..
    } = stage;
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    let locale = profile.locale.as_str();
    let user_id = parse_uuid(&input.user_id)?;
    let owner = Owner::resolve(repos, user_id, input.tool_tenant_id).await?;
    let drafter = Drafter {
        user_id,
        tenant_id: input.tool_tenant_id,
        conversation: &input.conversation_id,
    };
    let zone = user_routines::owner_zone(repos, user_id).await?;
    let standing = break_nudge::nudge_of(repos, owner).await?;
    let on = standing
        .as_ref()
        .filter(|routine| routine.state == RoutineState::Active);
    let parked = match on {
        Some(routine) => status_card(stage, routine, zone.name()),
        None => match consent_card(stage, owner, asked_hour, zone.name()).await? {
            Ok(consent) => consent,
            Err(instead) => return Ok(instead),
        },
    };
    let labels = if parked.turn_off {
        (
            KEY_ROUTINES_BASELINE_CARD_TURN_OFF,
            KEY_ROUTINES_BASELINE_CARD_KEEP_ON,
        )
    } else {
        (
            KEY_ROUTINES_BASELINE_CARD_TURN_ON,
            KEY_ROUTINES_BASELINE_CARD_NO_THANKS,
        )
    };
    let text = parked.wording.clone();
    let card = RoutineCard {
        draft_id: Uuid::new_v4().simple().to_string(),
        confirm: strings.get(labels.0, locale),
        not_now: strings.get(labels.1, locale),
        third: None,
    };
    if text.trim().is_empty() || card.confirm.trim().is_empty() || card.not_now.trim().is_empty() {
        warn!(
            locale,
            "the unusual-break card has no words; no card is offered"
        );
        return Ok(Drawn::Nothing);
    }
    // One card per conversation, whatever it is for.
    if let Some(waiting) = waiting_draft(repos, &drafter).await? {
        retire(repos, &drafter, &waiting.draft_id).await?;
    }
    retire_waiting(repos, &drafter).await?;
    park(repos, &drafter, &card.draft_id, &parked).await?;
    if !parked.turn_off {
        report_offered(repos, owner, parked.hinted).await;
    }
    Ok(Drawn::Card(text, card))
}

/// The card of a routine that is on: that it is on and when it checks, with
/// the offer to turn it off.
fn status_card(stage: &CardStage<'_>, routine: &Routine, zone: &str) -> ParkedConsent {
    let locale = stage.profile.locale.as_str();
    let hour = routine
        .schedule()
        .map_or(BASELINE_NUDGE_HOUR, Schedule::hour);
    let wording = stage.ctx.messaging_strings_registry.render(
        KEY_ROUTINES_BASELINE_CARD_STATUS_ON,
        locale,
        &[&clock(hour), zone],
    );
    ParkedConsent {
        conversation_id: stage.input.conversation_id.clone(),
        hour,
        turn_off: true,
        wording,
        locale: locale.to_owned(),
        hinted: false,
    }
}

/// The consent card for an athlete whose routine is not on, or what the
/// reply says in its place: an hour nothing fires at, an athlete who shares
/// with a human coach, a consent with a line that has no words.
async fn consent_card(
    stage: &CardStage<'_>,
    owner: Owner,
    asked_hour: Option<u32>,
    zone: &str,
) -> AppResult<Result<ParkedConsent, Drawn>> {
    let CardStage {
        ctx,
        input,
        profile,
        ..
    } = stage;
    let strings = &ctx.messaging_strings_registry;
    let locale = profile.locale.as_str();
    let hour = asked_hour.unwrap_or(BASELINE_NUDGE_HOUR);
    if !break_nudge::hour_allowed(hour) {
        let line = strings.get(KEY_ROUTINES_CARD_REFUSED_HOUR, locale);
        return Ok(Err(Drawn::Line(line)));
    }
    if self_coached(&ctx.repos, owner.user_id).await?.is_none() {
        info!(user_id = %owner.user_id, "the unusual-break card was refused: the athlete shares with a human coach");
        let line = strings.get(KEY_ROUTINES_BASELINE_CARD_COACHED, locale);
        return Ok(Err(Drawn::Line(line)));
    }
    let Some(wording) = consent_wording(strings, locale, hour, zone) else {
        warn!(
            locale,
            "the unusual-break consent has a line with no words; no card is offered"
        );
        return Ok(Err(Drawn::Nothing));
    };
    let hinted = hinted_on_this_turn(&ctx.repos, input, owner).await?;
    Ok(Ok(ParkedConsent {
        conversation_id: input.conversation_id.clone(),
        hour,
        turn_off: false,
        wording,
        locale: locale.to_owned(),
        hinted,
    }))
}

/// Park `consent` under `token` for [`DRAFT_TTL_HOURS`].
async fn park(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
    token: &str,
    consent: &ParkedConsent,
) -> AppResult<()> {
    let arguments = serde_json::to_value(consent)
        .map_err(|e| AppError::internal(format!("serialize the unusual-break card: {e}")))?;
    let action = PendingAgentDraft {
        id: token.to_owned(),
        tenant_id: drafter.tenant_id.to_string(),
        user_id: drafter.user_id.to_string(),
        tool_name: ROUTINE_BASELINE_DRAFT_ACTION.to_owned(),
        arguments,
        deny_reason: PARK_REASON.to_owned(),
    };
    repos
        .agent_drafts
        .create_pending_action(&action, Timestamp::now() + Elapsed::hours(DRAFT_TTL_HOURS))
        .await
}

/// Claim the card `token` names, so its buttons answer that it was already
/// answered.
async fn retire(repos: &RepositoryRegistry, drafter: &Drafter<'_>, token: &str) -> AppResult<()> {
    repos
        .agent_drafts
        .claim_pending_action(
            token,
            &drafter.user_id.to_string(),
            &drafter.tenant_id.to_string(),
            "denied",
        )
        .await
        .map(|_| ())
}

/// The unusual-break cards of the drafter that still wait, each with its id.
/// One that elapsed is flipped to expired and, when it was a consent,
/// reported as lapsed, once.
async fn waiting_cards(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
) -> AppResult<Vec<(String, ParkedConsent)>> {
    let (user_id, tenant_id) = (drafter.user_id.to_string(), drafter.tenant_id.to_string());
    let pending = repos
        .agent_drafts
        .pending_actions_of(&user_id, &tenant_id, ROUTINE_BASELINE_DRAFT_ACTION)
        .await?;
    let now = Timestamp::now();
    let mut waiting = Vec::new();
    for (action, expires_at) in pending {
        if expires_at <= now {
            let lapsed = repos
                .agent_drafts
                .claim_pending_action(&action.id, &user_id, &tenant_id, "denied")
                .await?;
            if let ClaimOutcome::Expired(action) = lapsed {
                report_lapsed(&action);
            }
            continue;
        }
        if let Some(consent) = parked(&action) {
            waiting.push((action.id, consent));
        }
    }
    Ok(waiting)
}

/// Whether an unusual-break card waits in the drafter's conversation.
///
/// # Errors
///
/// A database error when their cards cannot be read or flipped.
pub(crate) async fn card_waits(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
) -> AppResult<bool> {
    Ok(waiting_cards(repos, drafter)
        .await?
        .iter()
        .any(|(_, consent)| consent.conversation_id == drafter.conversation))
}

/// Claim every unusual-break card waiting in the drafter's conversation: a
/// new card, of either kind, replaces it.
///
/// # Errors
///
/// A database error when their cards cannot be read or claimed.
pub(super) async fn retire_waiting(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
) -> AppResult<()> {
    for (token, consent) in waiting_cards(repos, drafter).await? {
        if consent.conversation_id == drafter.conversation {
            retire(repos, drafter, &token).await?;
        }
    }
    Ok(())
}

/// Report a consent card drawn, and record it as shown to `owner`.
///
/// The event names no person ([`break_nudge_events`]). A card that could not
/// be recorded as shown is still the card its owner asked for; only the
/// quiet month before another suggestion is lost, and logged.
async fn report_offered(repos: &RepositoryRegistry, owner: Owner, hinted: bool) {
    break_nudge_events::offered(hinted);
    if let Err(e) = record_shown(repos, owner).await {
        warn!(error = %e, "an unusual-break card could not be recorded as shown; it may be suggested again sooner");
    }
}

/// Record that the routine was put in front of `owner` now: by a card, or by
/// the hint that lets the agent suggest it. Either starts the quiet
/// [`SUGGEST_QUIET_DAYS`].
async fn record_shown(repos: &RepositoryRegistry, owner: Owner) -> AppResult<()> {
    repos
        .use_case_exposures
        .record_use_cases_shown(
            owner.home,
            owner.user_id,
            &[BASELINE_OFFER_EXPOSURE_ID],
            Timestamp::now(),
        )
        .await
}

/// Report a consent card that elapsed with no answer. The card of a routine
/// that is on offered nothing, so its lapse reports nothing.
pub(super) fn report_lapsed(action: &PendingAgentDraft) {
    if parked(action).is_none_or(|consent| consent.turn_off) {
        return;
    }
    break_nudge_events::declined("lapsed");
}

/// The one line answering a press on the `choice` button of the card
/// `action` holds, already found to be its presser's own and still waiting.
///
/// # Errors
///
/// A database error when the card, the athlete or the routine cannot be read
/// or written.
pub(super) async fn answer(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    choice: CardChoice,
    action: &PendingAgentDraft,
) -> AppResult<String> {
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    let line = |key: &str| strings.get(key, tap.locale);
    let Some(consent) = parked(action) else {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    };
    if consent.conversation_id != tap.conversation_id {
        info!(user_id = %tap.user_id, "an unusual-break card was answered outside the conversation it was drawn in; nothing spent");
        return Ok(line(KEY_ROUTINES_CARD_ELSEWHERE));
    }
    let (user_id, tenant_id) = (tap.user_id.to_string(), tap.tenant_id.to_string());
    let owner = Owner::resolve(repos, tap.user_id, tap.tenant_id).await?;
    if choice == CardChoice::Delete {
        // Only a change card has a third button.
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    }
    let declines = !consent.turn_off && choice == CardChoice::NotNow;
    if declines {
        // Remembered before the card is spent, and for good: Dravr never
        // suggests it again. A No thanks that cannot be remembered is not
        // taken: the press fails and the card waits, so a decline is never
        // answered and then forgotten.
        repos
            .use_case_exposures
            .record_use_case_tapped(
                owner.home,
                owner.user_id,
                BASELINE_OFFER_EXPOSURE_ID,
                Timestamp::now(),
            )
            .await?;
    }
    let resolution = match choice {
        CardChoice::Confirm => "confirmed",
        CardChoice::NotNow | CardChoice::Delete => "denied",
    };
    let claimed = repos
        .agent_drafts
        .claim_pending_action(&action.id, &user_id, &tenant_id, resolution)
        .await?;
    if !matches!(claimed, ClaimOutcome::Claimed(_)) {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    }
    match (consent.turn_off, choice) {
        (true, CardChoice::NotNow) => Ok(line(KEY_ROUTINES_BASELINE_CARD_KEPT_ON)),
        (true, CardChoice::Confirm) => {
            if let Some(routine) = break_nudge::nudge_of(repos, owner).await? {
                let from = (CONSENT_SOURCE_CHAT_CARD, Some(tap.surface));
                let now = Timestamp::now();
                break_nudge::turn_off(repos, &routine, Withdrawal::Pause, from, now).await?;
            }
            Ok(line(KEY_ROUTINES_BASELINE_CARD_TURNED_OFF))
        }
        (false, CardChoice::NotNow) => {
            break_nudge_events::declined("not_now");
            Ok(line(KEY_ROUTINES_BASELINE_CARD_DECLINED))
        }
        (false, CardChoice::Confirm) => turn_on(ctx, tap, owner, &consent).await,
        (_, CardChoice::Delete) => Ok(line(KEY_ROUTINES_CARD_GONE)),
    }
}

/// Turn the routine on as the confirmed `consent` says, and say so.
async fn turn_on(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    owner: Owner,
    consent: &ParkedConsent,
) -> AppResult<String> {
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    // Read again at the press: the athlete may have started sharing with a
    // human coach since the card was drawn.
    let Some(alone) = self_coached(repos, tap.user_id).await? else {
        return Ok(strings.get(KEY_ROUTINES_BASELINE_CARD_COACHED, tap.locale));
    };
    let card = ConfirmedCard {
        hour: consent.hour,
        surface: tap.surface,
        locale: &consent.locale,
        wording: &consent.wording,
    };
    let scheduler = ctx.routine_scheduler.as_deref();
    let turned_on =
        break_nudge::turn_on(repos, scheduler, owner, &alone, &card, Timestamp::now()).await?;
    if turned_on.is_none() {
        return Ok(strings.get(KEY_ROUTINES_CARD_REFUSED_HOUR, tap.locale));
    }
    let zone = user_routines::owner_zone(repos, tap.user_id).await?;
    Ok(strings.render(
        KEY_ROUTINES_BASELINE_CARD_CONFIRMED,
        tap.locale,
        &[&clock(consent.hour), zone.name()],
    ))
}

/// What the turn's routines message says of the unusual-break routine:
/// [`BREAKS_ON`], [`BREAKS_PAUSED`], [`BREAKS_AVAILABLE`], or nothing.
///
/// `available` is the one moment the agent may suggest it ([`may_suggest`]),
/// and writing it spends that moment: the routine is recorded as shown to
/// the athlete before the line is given, so the quiet
/// [`SUGGEST_QUIET_DAYS`] start whether the model then draws the card,
/// mentions the routine in prose or says nothing. A hint that cannot be
/// recorded is not given (logged): "once" is never left to a write that
/// failed.
///
/// Nothing of the athlete's training is read to decide it.
///
/// # Errors
///
/// A database error when the routine, the receipts, the athlete's groups or
/// their exposures cannot be read.
pub(crate) async fn breaks_note(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    owner: Owner,
) -> AppResult<Option<&'static str>> {
    let repos = &ctx.repos;
    if let Some(routine) = break_nudge::nudge_of(repos, owner).await? {
        return Ok(Some(match routine.state {
            RoutineState::Active => BREAKS_ON,
            RoutineState::Paused => BREAKS_PAUSED,
        }));
    }
    if !may_suggest(ctx, input, owner).await? {
        return Ok(None);
    }
    if let Err(e) = record_shown(repos, owner).await {
        warn!(error = %e, "the unusual-break suggestion could not be recorded as given; it is not given");
        return Ok(None);
    }
    Ok(Some(BREAKS_AVAILABLE))
}

/// Whether the agent may suggest the routine on this turn: the athlete has
/// none and never answered about one (no receipt, no No thanks), what they
/// typed talks about a break, the routine was not put in front of them
/// lately, no card waits in the conversation, no human coach receives their
/// training, and the platform contract teaches the agent what
/// [`BREAKS_AVAILABLE`] means.
///
/// Nothing of the athlete's training is read: not a session, not a count,
/// not whether they have any. Their words, their groups, and what Dravr
/// itself already showed them are all it looks at.
async fn may_suggest(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    owner: Owner,
) -> AppResult<bool> {
    let repos = &ctx.repos;
    if input.input_source != InputSource::Typed || !break_cue(&input.content) {
        return Ok(false);
    }
    // A hint the model was never taught would be spent for nothing: it
    // starts the quiet month. It is given only once the platform contract
    // the turn runs under names the line.
    if !ctx
        .prompt_registry
        .platform_contract_prompt()
        .contains(BREAKS_AVAILABLE)
    {
        return Ok(false);
    }
    let answered_before = !repos
        .routine_consents
        .consent_events(owner.home, owner.user_id, BREAK_BASELINE_PURPOSE)
        .await?
        .is_empty();
    if answered_before || !suggestion_is_due(repos, owner).await? {
        return Ok(false);
    }
    let drafter = Drafter {
        user_id: owner.user_id,
        tenant_id: input.tool_tenant_id,
        conversation: &input.conversation_id,
    };
    if card_waits(repos, &drafter).await? || waiting_draft(repos, &drafter).await?.is_some() {
        return Ok(false);
    }
    Ok(self_coached(repos, owner.user_id).await?.is_some())
}

/// Whether the consent card drawn on this turn answers a hint the platform
/// gave on it: what the athlete typed talks about a break, and the routine
/// was recorded as shown to them within [`HINT_FRESH`], which is what
/// [`breaks_note`] did when it gave the hint.
async fn hinted_on_this_turn(
    repos: &RepositoryRegistry,
    input: &TurnInput,
    owner: Owner,
) -> AppResult<bool> {
    if input.input_source != InputSource::Typed || !break_cue(&input.content) {
        return Ok(false);
    }
    let since = Timestamp::now() - HINT_FRESH;
    let exposures = repos
        .use_case_exposures
        .use_case_exposures(owner.home, owner.user_id)
        .await?;
    Ok(exposures.iter().any(|exposure| {
        exposure.use_case_id == BASELINE_OFFER_EXPOSURE_ID
            && exposure.tapped_at.is_none()
            && exposure.last_shown_at.is_some_and(|shown| shown > since)
    }))
}

/// Whether the exposures on record leave room for a suggestion.
///
/// They do when the consent card was never declined, was not drawn in the
/// last [`SUGGEST_QUIET_DAYS`], and no routine card was offered in the last
/// [`OFFER_QUIET_DAYS`].
///
/// The consent card's exposure is read in the athlete's home tenant, where
/// it is filed; a routine card's in the tenant they are acting in, where
/// that offer is.
async fn suggestion_is_due(repos: &RepositoryRegistry, owner: Owner) -> AppResult<bool> {
    let now = Timestamp::now();
    let at_home = repos
        .use_case_exposures
        .use_case_exposures(owner.home, owner.user_id)
        .await?;
    let consent_card = at_home
        .iter()
        .find(|exposure| exposure.use_case_id == BASELINE_OFFER_EXPOSURE_ID);
    let shown_since = |shown: Option<Timestamp>, days: i64| {
        shown.is_some_and(|shown| shown > now - Elapsed::days(days))
    };
    let declined = consent_card.is_some_and(|exposure| exposure.tapped_at.is_some());
    let drawn_lately = consent_card
        .is_some_and(|exposure| shown_since(exposure.last_shown_at, SUGGEST_QUIET_DAYS));
    if declined || drawn_lately {
        return Ok(false);
    }
    let acting = if owner.acting == owner.home {
        at_home
    } else {
        repos
            .use_case_exposures
            .use_case_exposures(owner.acting, owner.user_id)
            .await?
    };
    Ok(!acting.iter().any(|exposure| {
        exposure.use_case_id == OFFER_EXPOSURE_ID
            && shown_since(exposure.last_shown_at, OFFER_QUIET_DAYS)
    }))
}

#[cfg(test)]
mod tests {
    use pierre_config::coach_home::{BASELINE_MIN_HISTORY_DAYS, BASELINE_WINDOW_DAYS};
    use serde_json::json;

    use super::*;

    const LOCALES: [&str; 5] = ["en", "fr", "de", "es", "pt"];

    /// The consent card in `locale`, from the catalogue this build ships.
    fn shipped(locale: &str) -> String {
        let strings = MessagingStringsRegistry::new();
        consent_wording(&strings, locale, 9, "America/Toronto")
            .unwrap_or_else(|| panic!("bug: the consent card has a line with no words in {locale}"))
    }

    /// One line of the shipped card in `locale`, by its key.
    fn line(key: &str, locale: &str) -> String {
        MessagingStringsRegistry::new()
            .get_exact(key, locale)
            .unwrap_or_else(|| panic!("bug: {key} has no words of its own in {locale}"))
    }

    #[test]
    fn the_consent_card_names_the_eight_weeks_and_four_weeks_the_rule_reads() {
        // The consent names the window and the history floor, so they are
        // what the athlete agreed to: neither constant may move without the
        // strings, in any language.
        let window = (BASELINE_WINDOW_DAYS / 7).to_string();
        let floor = (BASELINE_MIN_HISTORY_DAYS / 7).to_string();
        let names = |text: &str, figure: &str| {
            text.split(|c: char| !c.is_ascii_digit())
                .any(|number| number == figure)
        };
        for locale in LOCALES {
            let how = line(KEY_ROUTINES_BASELINE_CARD_HOW, locale);
            assert!(
                names(&how, &window),
                "bug: the {locale} card does not say the {window} weeks of sessions it reads: {how}"
            );
            let effect = line(KEY_ROUTINES_BASELINE_CARD_EFFECT, locale);
            assert!(
                names(&effect, &floor),
                "bug: the {locale} card does not say the {floor} weeks of training it needs: {effect}"
            );
            let card = shipped(locale);
            assert!(
                card.contains(&how) && card.contains(&effect),
                "bug: the {locale} card is drawn without the lines that name what it reads"
            );
        }
    }

    #[test]
    fn the_card_says_who_sees_it_and_how_to_stop_in_every_language() {
        for locale in LOCALES {
            let card = shipped(locale);
            for key in [
                KEY_ROUTINES_BASELINE_CARD_WHAT,
                KEY_ROUTINES_BASELINE_CARD_DECLARED,
                KEY_ROUTINES_BASELINE_CARD_PROFILING,
                KEY_ROUTINES_BASELINE_CARD_WHO,
                KEY_ROUTINES_BASELINE_CARD_STOP,
            ] {
                let own = line(key, locale);
                assert!(
                    card.contains(&own),
                    "bug: the {locale} card is drawn without {key}"
                );
            }
            assert!(
                card.contains(PRIVACY_POLICY),
                "bug: the {locale} card does not say where the athlete's rights are set out"
            );
            assert!(
                card.contains("09:00") && card.contains("America/Toronto"),
                "bug: the {locale} card does not say when it checks, on whose clock"
            );
            for key in [
                KEY_ROUTINES_BASELINE_CARD_TURN_ON,
                KEY_ROUTINES_BASELINE_CARD_NO_THANKS,
                KEY_ROUTINES_BASELINE_CARD_TURN_OFF,
                KEY_ROUTINES_BASELINE_CARD_KEEP_ON,
                KEY_ROUTINES_BASELINE_CARD_COACHED,
                KEY_ROUTINES_BASELINE_CARD_CONFIRMED,
                KEY_ROUTINES_BASELINE_CARD_DECLINED,
                KEY_ROUTINES_BASELINE_CARD_STATUS_ON,
                KEY_ROUTINES_BASELINE_CARD_TURNED_OFF,
                KEY_ROUTINES_BASELINE_CARD_KEPT_ON,
            ] {
                line(key, locale);
            }
        }
    }

    #[test]
    fn the_card_never_calls_a_break_a_risk_in_any_language() {
        // Framing rule: load and breaks are described, never called a risk.
        for locale in LOCALES {
            let lowered = shipped(locale).to_lowercase();
            for word in ["risk", "risque", "risiko", "riesgo", "risco"] {
                assert!(
                    !lowered.contains(word),
                    "bug: the {locale} consent card frames a break as a risk"
                );
            }
        }
    }

    #[test]
    fn a_consent_missing_a_line_is_not_shown() {
        let strings = MessagingStringsRegistry::new();
        let whole = consent_wording(&strings, "en", 9, "UTC").expect("a whole card");
        assert_eq!(
            whole.lines().count(),
            10,
            "bug: the consent card is not its ten lines, one per thing it must say"
        );
        // Each line is needed: with any one of them blank, no card is drawn.
        for key in [
            KEY_ROUTINES_BASELINE_CARD_HEADING,
            KEY_ROUTINES_BASELINE_CARD_WHAT,
            KEY_ROUTINES_BASELINE_CARD_HOW,
            KEY_ROUTINES_BASELINE_CARD_DECLARED,
            KEY_ROUTINES_BASELINE_CARD_PROFILING,
            KEY_ROUTINES_BASELINE_CARD_EFFECT,
            KEY_ROUTINES_BASELINE_CARD_WHO,
            KEY_ROUTINES_BASELINE_CARD_STOP,
            KEY_ROUTINES_BASELINE_CARD_POLICY,
        ] {
            let strings = MessagingStringsRegistry::new();
            strings.update(key, "en", String::new(), String::new());
            assert_eq!(
                consent_wording(&strings, "en", 9, "UTC"),
                None,
                "bug: a consent card was drawn without {key}"
            );
        }
    }

    #[test]
    fn a_parked_card_reads_back_only_under_its_own_name() {
        let consent = ParkedConsent {
            conversation_id: "c1".to_owned(),
            hour: 9,
            turn_off: false,
            wording: "the card as drawn".to_owned(),
            locale: "fr".to_owned(),
            hinted: true,
        };
        let row = |tool_name: &str| PendingAgentDraft {
            id: "0123456789abcdef0123456789abcdef".to_owned(),
            tenant_id: "t".to_owned(),
            user_id: "u".to_owned(),
            tool_name: tool_name.to_owned(),
            arguments: serde_json::to_value(&consent).expect("a card serialises"),
            deny_reason: PARK_REASON.to_owned(),
        };
        assert_eq!(
            parked(&row(ROUTINE_BASELINE_DRAFT_ACTION)),
            Some(consent.clone()),
            "bug: a parked card does not read back with the text it was drawn with"
        );
        assert_eq!(
            parked(&row("routine.draft")),
            None,
            "bug: a row parked as a routine draft was read as an unusual-break card"
        );
        let garbled = PendingAgentDraft {
            arguments: json!({ "hour": "nine" }),
            ..row(ROUTINE_BASELINE_DRAFT_ACTION)
        };
        assert_eq!(
            parked(&garbled),
            None,
            "bug: a card that cannot be read turned something on"
        );
    }
}
