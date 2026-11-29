// ABOUTME: The card a routine drafted in chat is confirmed with: the draft parked, its summary, its two buttons
// ABOUTME: Confirm and Not now are answered by the platform in one line; only Confirm makes a routine exist

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The routine card (carnet#1793).
//!
//! The model proposes a routine by ending its reply on a `dravr-routine`
//! block ([`crate::stages::routine_draft`]). This module turns a block into a
//! card, and a press on the card into a routine:
//!
//! - [`card_for_reply`] completes the block from the routine it refers to or
//!   from the card waiting in the conversation, validates it as its owner's
//!   settings would ([`CustomDraft`]), parks it in the pending-action store
//!   for [`DRAFT_TTL_HOURS`] and appends the summary to the reply. No
//!   `routines` row is written and nothing is scheduled.
//! - [`answer()`] answers a press on Confirm or Not now in one platform line,
//!   with no model call. Confirm claims the draft, single use, from the
//!   conversation it was drafted in only, and creates or changes the routine
//!   through [`user_routines`], the one place the limit and the first slot
//!   are decided.
//!
//! ## Why the model cannot make a routine
//!
//! A draft is reached only by its claim token, which the model is never
//! shown: it rides the buttons' postback, `rt:ok:<token>` or `rt:no:<token>`.
//! A postback is acted on only as the whole text of a turn its owner sent,
//! resolved before any model reads it. Text the model writes is a reply, and
//! a reply is never resolved as a postback.
//!
//! ## One card per conversation
//!
//! A new block replaces the card waiting in its conversation: the old draft
//! is claimed, so its buttons answer that the card was already answered.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_CARD_CONFIRM, KEY_ROUTINES_CARD_NOT_NOW,
    KEY_ROUTINES_CARD_NO_BUTTONS, KEY_ROUTINES_CARD_REFUSED_DAYS, KEY_ROUTINES_CARD_REFUSED_HOUR,
    KEY_ROUTINES_CARD_REFUSED_SCOPE, KEY_ROUTINES_CARD_REFUSED_UNREADABLE,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ActivityFilter, CustomDraft, DraftRefusal, Routine, RoutineKind, RoutineScope, RoutineTrigger,
    Schedule, TenantId, Weekdays,
};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::ConversationRecord;
use pierre_database::repositories::{ClaimOutcome, PendingAgentDraft, ROUTINE_DRAFT_ACTION};
use pierre_database::RepositoryRegistry;
use pierre_services::user_routines::{self, Owner};
use pierre_tool_runtime::coach_seat::TurnSeat;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::agent_welcome::guided_walk_owns;
use crate::envelope::ReplyBlockKind;
use crate::next_steps::drew_on_another_member;
use crate::stages::routine_context::{keyword_cue, names_a_routine};
use crate::stages::routine_draft::{RawRoutineBlock, Unreadable};
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// A press on a card's button, answered by the platform.
mod answer;
/// The card's words: its summary and its refusals.
mod wording;

pub(crate) use answer::{answer, CardTap};
use wording::{refusal_line, summary};

/// What a routine card's postback opens with: `rt:<choice>:<token>`.
pub(crate) const ROUTINE_CARD_PREFIX: &str = "rt:";

/// The length of a draft's claim token: a uuid in its simple form.
const TOKEN_LEN: usize = 32;

/// How long a card waits for its answer, in hours.
///
/// A card on a messaging channel is often read hours later, and a stale one
/// is harmless: it is single use, the limit is checked again at Confirm, and
/// a change checks again that its routine exists.
const DRAFT_TTL_HOURS: i64 = 24;

/// The parked row's `deny_reason`: the store's column names why a row waits.
const PARK_REASON: &str = "awaiting_confirmation";

/// The starter-exposure id an offered card is recorded under.
///
/// It keeps the keyword cue from being answered with a card twice in
/// [`crate::stages::routine_context::OFFER_QUIET_DAYS`]. No catalogue id, so
/// no starter ranker reads it.
pub(crate) const OFFER_EXPOSURE_ID: &str = "routine_offer";

/// Which of the card's two buttons was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardChoice {
    /// "Confirm".
    Confirm,
    /// "Not now".
    NotNow,
}

impl CardChoice {
    /// The choice as its postback writes it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Confirm => "ok",
            Self::NotNow => "no",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ok" => Some(Self::Confirm),
            "no" => Some(Self::NotNow),
            _ => None,
        }
    }

    /// The button's place on the card: Confirm first, Not now second.
    #[must_use]
    pub(crate) const fn position(self) -> usize {
        match self {
            Self::Confirm => 0,
            Self::NotNow => 1,
        }
    }
}

/// The postback the `choice` button of the card on draft `token` sends.
#[must_use]
pub(crate) fn encode(choice: CardChoice, token: &str) -> String {
    format!("{ROUTINE_CARD_PREFIX}{}:{token}", choice.as_str())
}

/// `<choice>:<token>` after [`ROUTINE_CARD_PREFIX`]; `None` for anything
/// else.
///
/// A token is exactly 32 lowercase hex characters, as a draft's id is minted,
/// so nothing shorter, longer or typed in another alphabet reaches the store.
#[must_use]
pub(crate) fn parse(rest: &str) -> Option<(CardChoice, String)> {
    let (choice, token) = rest.split_once(':')?;
    let is_token = token.len() == TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    is_token.then_some((CardChoice::parse(choice)?, token.to_owned()))
}

/// The card a reply ends on: its draft's id and its two labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoutineCard {
    /// The parked draft's id, which the card's postbacks carry to claim it.
    /// No credential: a claim also takes its owner's own turn in the
    /// conversation it was drafted in.
    pub draft_id: String,
    /// The Confirm button's label, in the owner's language.
    pub confirm: String,
    /// The Not now button's label.
    pub not_now: String,
}

/// Why a card was offered, as the offer events name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cue {
    /// The request said every, each or daily, and named no routine.
    Keyword,
    /// The owner asked for one.
    Asked,
}

impl Cue {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Keyword => "keyword",
            Self::Asked => "asked",
        }
    }
}

/// What a card offers, as the offer events name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offer {
    Create,
    Change,
}

impl Offer {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Change => "change",
        }
    }
}

/// A draft as it waits in the pending-action store: the routine it would
/// make, whole and already validated, never a partial block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ParkedDraft {
    /// The conversation it was drafted in, the only one it is answered from.
    pub conversation_id: String,
    /// The routine it changes; `None` when it creates one. Resolved by the
    /// server from its owner's own routines, never an id the model wrote.
    #[serde(default)]
    pub routine_id: Option<Uuid>,
    /// The days it fires on, as [`Weekdays::bits`]; none for a routine an
    /// activity fires.
    pub days: u8,
    /// The hour of its owner's clock it fires at; 0 for a routine an
    /// activity fires.
    pub hour: u32,
    /// Which activities fire it, for a routine that runs after an activity;
    /// absent on a scheduled one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<ActivityFilter>,
    /// What it runs.
    pub instruction: String,
    /// What its owner calls it.
    pub title: String,
    /// Whether its job is to ask its owner a question.
    #[serde(default)]
    pub asks: bool,
    /// Why the first card of this exchange was offered.
    pub cue: Cue,
}

impl ParkedDraft {
    /// The draft `validated` is, parked from `conversation_id`, changing
    /// `routine_id` when it names one.
    fn of(
        validated: &CustomDraft,
        conversation_id: &str,
        routine_id: Option<Uuid>,
        cue: Cue,
    ) -> Self {
        let settings = validated.settings();
        let schedule = validated.trigger().schedule();
        Self {
            conversation_id: conversation_id.to_owned(),
            routine_id,
            days: schedule.map_or(0, |schedule| schedule.days().bits()),
            hour: schedule.map_or(0, Schedule::hour),
            event: validated.trigger().filter(),
            instruction: validated.instruction().to_owned(),
            title: settings.title,
            asks: settings.asks,
            cue,
        }
    }

    const fn offer(&self) -> Offer {
        if self.routine_id.is_some() {
            Offer::Change
        } else {
            Offer::Create
        }
    }

    /// The days it fires on; none for a mask no week holds, which the draft
    /// then refuses.
    fn weekdays(&self) -> Weekdays {
        Weekdays::from_bits(self.days).unwrap_or(Weekdays::NONE)
    }

    /// The routine it would make, validated again as its owner's settings
    /// validate one: a draft is checked when it is parked and when it is
    /// confirmed.
    fn validated(&self) -> Result<CustomDraft, DraftRefusal> {
        self.event.map_or_else(
            || {
                CustomDraft::try_new(
                    self.weekdays(),
                    self.hour,
                    &self.instruction,
                    Some(&self.title),
                    RoutineScope::Me,
                    self.asks,
                )
            },
            |filter| {
                CustomDraft::try_after_activity(
                    filter,
                    &self.instruction,
                    Some(&self.title),
                    RoutineScope::Me,
                    self.asks,
                )
            },
        )
    }
}

/// Whose drafts are read, and the conversation the turn runs in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Drafter<'a> {
    /// The owner.
    pub user_id: Uuid,
    /// The tenant they act in, where their drafts are parked and claimed.
    pub tenant_id: TenantId,
    /// The conversation of the turn.
    pub conversation: &'a str,
}

/// A draft waiting for its owner's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Waiting {
    /// Its id, which its card's postbacks carry to claim it.
    pub draft_id: String,
    /// What it would make.
    pub draft: ParkedDraft,
}

/// Whether the turn is one a routine may be drafted on.
///
/// It is when the person sent it themselves, they alone read the reply, it
/// is about their own data, and no guided walk is asking the questions. A
/// routine's own firing is a turn the platform composed, so it can never
/// draft one.
#[must_use]
pub(crate) fn turn_may_draft(input: &TurnInput, seat: TurnSeat, guided_walk: bool) -> bool {
    input.origin.persists_user_row()
        && input.is_direct_message
        && seat.sender_is_subject()
        && !guided_walk
}

/// The routines `owner` built with the agent, oldest first: the order their
/// references `r1`, `r2`… count in.
///
/// # Errors
///
/// A database error when their routines cannot be read.
pub(crate) async fn custom_routines(
    repos: &RepositoryRegistry,
    owner: Owner,
) -> AppResult<Vec<Routine>> {
    let routines = repos
        .routines
        .routines_of(owner.home, owner.user_id)
        .await?;
    Ok(routines
        .into_iter()
        .filter(|routine| routine.kind == RoutineKind::Custom && routine.custom.is_some())
        .collect())
}

/// The draft waiting in the drafter's conversation, if any: the latest one
/// parked there.
///
/// Every draft of theirs that elapsed unanswered is reported as lapsed on
/// the way, once: reading it flips it to expired.
///
/// # Errors
///
/// A database error when their drafts cannot be read or flipped.
pub(crate) async fn waiting_draft(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
) -> AppResult<Option<Waiting>> {
    let (user_id, tenant_id) = (drafter.user_id.to_string(), drafter.tenant_id.to_string());
    let pending = repos
        .agent_drafts
        .pending_actions_of(&user_id, &tenant_id, ROUTINE_DRAFT_ACTION)
        .await?;
    let now = Timestamp::now();
    let mut waiting = None;
    for (action, expires_at) in pending {
        if expires_at <= now {
            let lapsed = repos
                .agent_drafts
                .claim_pending_action(&action.id, &user_id, &tenant_id, "denied")
                .await?;
            if let ClaimOutcome::Expired(action) = lapsed {
                report_lapsed(drafter, &action);
            }
            continue;
        }
        let Some(draft) = parked(&action) else {
            continue;
        };
        if draft.conversation_id == drafter.conversation {
            waiting = Some(Waiting {
                draft_id: action.id,
                draft,
            });
        }
    }
    Ok(waiting)
}

/// The draft `action` holds; `None` (logged) for a row that is no draft this
/// binary reads.
fn parked(action: &PendingAgentDraft) -> Option<ParkedDraft> {
    if action.tool_name != ROUTINE_DRAFT_ACTION {
        return None;
    }
    match serde_json::from_value::<ParkedDraft>(action.arguments.clone()) {
        Ok(draft) => Some(draft),
        Err(e) => {
            warn!(error = %e, pending_id = %action.id, "a parked routine draft cannot be read; it makes no routine");
            None
        }
    }
}

/// Everything the card stage reads about the turn whose reply it ends.
pub(crate) struct CardStage<'a> {
    /// The pipeline's shared state.
    pub ctx: &'a ChatPipelineContext,
    /// The turn.
    pub input: &'a TurnInput,
    /// The conversation the turn runs in.
    pub conv: &'a ConversationRecord,
    /// Whose data the turn reads.
    pub seat: TurnSeat,
    /// What the turn's surface draws, and its locale.
    pub profile: &'a SurfaceProfile,
}

/// What a block came to.
enum Proposal {
    /// A card: its summary, to end the reply on, and its buttons.
    Card(String, RoutineCard),
    /// No card, and the one line saying why.
    Refused(String),
    /// No card and nothing to say: the card's buttons have no words in the
    /// owner's language.
    Nothing,
}

/// The card `block` earns the reply `content` of this turn, with its summary
/// appended to `content`; `None` when it earns none.
///
/// A block on a turn that may not draft ([`turn_may_draft`], a group's
/// thread, a reply drawn from someone else's data) is dropped without a
/// word: its fence is already stripped. On a surface that draws no buttons
/// the reply says where a routine can be set up, and nothing is parked: a
/// card nobody can press is not offered.
pub(crate) async fn card_for_reply(
    stage: &CardStage<'_>,
    block: Result<RawRoutineBlock, Unreadable>,
    content: &mut String,
) -> Option<RoutineCard> {
    let CardStage {
        ctx,
        input,
        conv,
        seat,
        profile,
    } = stage;
    if !turn_may_draft(input, *seat, guided_walk_owns(conv))
        || conv.group_id.is_some()
        || drew_on_another_member(&input.user_id)
    {
        info!(conversation_id = %input.conversation_id, "a routine block on a turn that may not draft one was dropped");
        return None;
    }
    let strings = &ctx.messaging_strings_registry;
    let locale = profile.locale.as_str();
    if !profile.render.renders(ReplyBlockKind::Actions) {
        append_line(content, &strings.get(KEY_ROUTINES_CARD_NO_BUTTONS, locale));
        return None;
    }
    match propose(stage, block).await {
        Ok(Proposal::Card(summary, card)) => {
            append_line(content, &summary);
            Some(card)
        }
        Ok(Proposal::Refused(line)) => {
            append_line(content, &line);
            None
        }
        Ok(Proposal::Nothing) => None,
        Err(e) => {
            warn!(error = %e, conversation_id = %input.conversation_id, "a routine draft could not be parked; the reply carries no card");
            None
        }
    }
}

/// End `content` on `line`, a paragraph of its own; an empty line adds
/// nothing.
fn append_line(content: &mut String, line: &str) {
    if line.trim().is_empty() {
        return;
    }
    if !content.trim().is_empty() {
        content.push_str("\n\n");
    }
    content.push_str(line);
}

/// A routine's settings as a block may leave them out: what the block does
/// not say is read from here.
#[derive(Default)]
struct Base {
    routine_id: Option<Uuid>,
    days: Option<Weekdays>,
    hour: Option<u32>,
    /// The activities that fire it, when an activity does.
    event: Option<ActivityFilter>,
    instruction: Option<String>,
    title: Option<String>,
    asks: bool,
}

impl Base {
    fn of_draft(draft: &ParkedDraft) -> Self {
        let scheduled = draft.event.is_none();
        Self {
            routine_id: draft.routine_id,
            days: scheduled.then(|| draft.weekdays()),
            hour: scheduled.then_some(draft.hour),
            event: draft.event,
            instruction: Some(draft.instruction.clone()),
            title: Some(draft.title.clone()),
            asks: draft.asks,
        }
    }

    fn of_routine(routine: &Routine) -> Self {
        let schedule = routine.trigger.and_then(RoutineTrigger::schedule);
        Self {
            routine_id: Some(routine.id),
            days: schedule.map(Schedule::days),
            hour: schedule.map(Schedule::hour),
            event: routine.trigger.and_then(RoutineTrigger::filter),
            instruction: routine.custom.as_ref().map(|c| c.instruction.clone()),
            title: routine.custom.as_ref().map(|c| c.title.clone()),
            asks: routine.custom.as_ref().is_some_and(|c| c.asks),
        }
    }
}

/// The block as written, when every line of it reads and it is about its
/// owner; otherwise what the reply says in its place.
fn readable(
    block: Result<RawRoutineBlock, Unreadable>,
    strings: &MessagingStringsRegistry,
    locale: &str,
) -> Result<RawRoutineBlock, Proposal> {
    let key = match block {
        Ok(block) if block.scope.is_some_and(|scope| scope != RoutineScope::Me) => {
            KEY_ROUTINES_CARD_REFUSED_SCOPE
        }
        Ok(block) => return Ok(block),
        Err(Unreadable::Days) => KEY_ROUTINES_CARD_REFUSED_DAYS,
        Err(Unreadable::Hour) => KEY_ROUTINES_CARD_REFUSED_HOUR,
        Err(Unreadable::Scope) => KEY_ROUTINES_CARD_REFUSED_SCOPE,
        Err(Unreadable::Ask | Unreadable::Reference) => KEY_ROUTINES_CARD_REFUSED_UNREADABLE,
        Err(Unreadable::Event) => {
            let line = refusal_line(strings, locale, DraftRefusal::FilterOutOfRange);
            return Err(Proposal::Refused(line));
        }
        Err(Unreadable::Mixed) => {
            let line = refusal_line(strings, locale, DraftRefusal::TriggerMixed);
            return Err(Proposal::Refused(line));
        }
    };
    Err(Proposal::Refused(strings.get(key, locale)))
}

/// What `block` leaves out is read from: the routine it refers to, or the
/// card `waiting` in the conversation. `None` when it refers to no routine
/// of its owner's.
///
/// # Errors
///
/// A database error when the owner's routines cannot be read.
async fn base_of(
    repos: &RepositoryRegistry,
    owner: Owner,
    block: &RawRoutineBlock,
    waiting: Option<&Waiting>,
) -> AppResult<Option<Base>> {
    let Some(reference) = block.reference else {
        // A block that says when and what is a routine of its own; a partial
        // one adjusts the card that waits.
        let says_when = block.on_activity || (block.days.is_some() && block.hour.is_some());
        let whole = says_when && block.instruction.is_some();
        let adjusted = waiting.filter(|_| !whole);
        return Ok(Some(adjusted.map_or_else(Base::default, |waiting| {
            Base::of_draft(&waiting.draft)
        })));
    };
    let routines = custom_routines(repos, owner).await?;
    let Some(routine) = reference.checked_sub(1).and_then(|at| routines.get(at)) else {
        return Ok(None);
    };
    // A card already waiting on this routine is what the owner is adjusting:
    // what it changed is kept.
    let adjusted = waiting.filter(|waiting| waiting.draft.routine_id == Some(routine.id));
    Ok(Some(adjusted.map_or_else(
        || Base::of_routine(routine),
        |waiting| Base::of_draft(&waiting.draft),
    )))
}

/// The routine `block` proposes once `base` completes it, validated as its
/// owner's settings validate one; otherwise what the reply says instead.
///
/// A routine fires on a schedule or after an activity, never both, and one
/// that exists keeps the trigger it was created with: a block that would
/// switch it is refused. A card still waiting may be redrafted onto the other
/// trigger: nothing exists yet.
fn completed(
    block: RawRoutineBlock,
    base: Base,
    strings: &MessagingStringsRegistry,
    locale: &str,
) -> Result<CustomDraft, Proposal> {
    let refused = |key: &str| Proposal::Refused(strings.get(key, locale));
    let refusal = |refusal| Proposal::Refused(refusal_line(strings, locale, refusal));
    let asks_schedule = block.days.is_some() || block.hour.is_some();
    let asks_event = block.on_activity || block.sport.is_some() || block.min_minutes.is_some();
    let switches = base.routine_id.is_some()
        && ((base.event.is_some() && asks_schedule) || (base.event.is_none() && asks_event));
    if switches || (asks_schedule && asks_event) {
        return Err(refusal(DraftRefusal::TriggerMixed));
    }
    // With no instruction at all the draft refuses one that is too short.
    let instruction = block.instruction.or(base.instruction).unwrap_or_default();
    let title = block.title.or(base.title);
    let asks = block.asks.unwrap_or(base.asks);
    let drafted = if asks_event || (base.event.is_some() && !asks_schedule) {
        let held = base.event.unwrap_or_default();
        let filter = ActivityFilter::try_new(
            block.sport.or_else(|| held.sport()),
            block.min_minutes.or_else(|| held.min_minutes()),
        )
        .map_err(refusal)?;
        CustomDraft::try_after_activity(
            filter,
            &instruction,
            title.as_deref(),
            RoutineScope::Me,
            asks,
        )
    } else {
        let days = block
            .days
            .or(base.days)
            .ok_or_else(|| refused(KEY_ROUTINES_CARD_REFUSED_DAYS))?;
        let hour = block
            .hour
            .or(base.hour)
            .ok_or_else(|| refused(KEY_ROUTINES_CARD_REFUSED_HOUR))?;
        CustomDraft::try_new(
            days,
            hour,
            &instruction,
            title.as_deref(),
            RoutineScope::Me,
            asks,
        )
    };
    drafted.map_err(refusal)
}

/// Why a card with no card before it is offered on `message`.
fn first_cue(message: &str) -> Cue {
    if keyword_cue(message) && !names_a_routine(message) {
        Cue::Keyword
    } else {
        Cue::Asked
    }
}

/// Complete, validate and park `block`, and render its card.
async fn propose(
    stage: &CardStage<'_>,
    block: Result<RawRoutineBlock, Unreadable>,
) -> AppResult<Proposal> {
    let CardStage {
        ctx,
        input,
        profile,
        ..
    } = stage;
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    let locale = profile.locale.as_str();
    let block = match readable(block, strings, locale) {
        Ok(block) => block,
        Err(instead) => return Ok(instead),
    };
    let user_id = parse_uuid(&input.user_id)?;
    let owner = Owner::resolve(repos, user_id, input.tool_tenant_id).await?;
    let drafter = Drafter {
        user_id,
        tenant_id: input.tool_tenant_id,
        conversation: &input.conversation_id,
    };
    let waiting = waiting_draft(repos, &drafter).await?;
    let Some(base) = base_of(repos, owner, &block, waiting.as_ref()).await? else {
        info!("a routine block refers to no routine of its owner's; no card");
        return Ok(Proposal::Refused(
            strings.get(KEY_ROUTINES_CARD_REFUSED_UNREADABLE, locale),
        ));
    };
    let routine_id = base.routine_id;
    let draft = match completed(block, base, strings, locale) {
        Ok(draft) => draft,
        Err(instead) => return Ok(instead),
    };
    let cue = waiting
        .as_ref()
        .map_or_else(|| first_cue(&input.content), |waiting| waiting.draft.cue);
    let parked = ParkedDraft::of(&draft, &input.conversation_id, routine_id, cue);
    let card = RoutineCard {
        draft_id: Uuid::new_v4().simple().to_string(),
        confirm: strings.get(KEY_ROUTINES_CARD_CONFIRM, locale),
        not_now: strings.get(KEY_ROUTINES_CARD_NOT_NOW, locale),
    };
    if card.confirm.trim().is_empty() || card.not_now.trim().is_empty() {
        warn!(
            locale,
            "the routine card's buttons have no words; no card is offered"
        );
        return Ok(Proposal::Nothing);
    }
    let zone = user_routines::owner_zone(repos, user_id).await?;
    park(repos, &drafter, &card.draft_id, &parked).await?;
    report_offer(repos, &drafter, &parked, waiting.as_ref()).await?;
    let summary = summary(strings, locale, &parked, &zone);
    Ok(Proposal::Card(summary, card))
}

/// Park `draft` under `token` for [`DRAFT_TTL_HOURS`].
async fn park(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
    token: &str,
    draft: &ParkedDraft,
) -> AppResult<()> {
    let arguments = serde_json::to_value(draft)
        .map_err(|e| AppError::internal(format!("serialize routine draft: {e}")))?;
    let action = PendingAgentDraft {
        id: token.to_owned(),
        tenant_id: drafter.tenant_id.to_string(),
        user_id: drafter.user_id.to_string(),
        tool_name: ROUTINE_DRAFT_ACTION.to_owned(),
        arguments,
        deny_reason: PARK_REASON.to_owned(),
    };
    repos
        .agent_drafts
        .create_pending_action(&action, Timestamp::now() + Elapsed::hours(DRAFT_TTL_HOURS))
        .await
}

/// Report the card just parked: an offer, or the redraft of the card that
/// `replaced` held, which is claimed so its buttons are dead.
async fn report_offer(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
    draft: &ParkedDraft,
    replaced: Option<&Waiting>,
) -> AppResult<()> {
    let Some(replaced) = replaced else {
        info!(
            target: "notify",
            event = "routine.offered",
            user_id = %drafter.user_id,
            tenant_id = %drafter.tenant_id,
            cue = draft.cue.as_str(),
            offer = draft.offer().as_str(),
            "routine card offered"
        );
        if let Err(e) = repos
            .use_case_exposures
            .record_use_cases_shown(
                drafter.tenant_id,
                drafter.user_id,
                &[OFFER_EXPOSURE_ID],
                Timestamp::now(),
            )
            .await
        {
            warn!(error = %e, "a routine offer could not be recorded as shown; the cue may offer again sooner");
        }
        return Ok(());
    };
    repos
        .agent_drafts
        .claim_pending_action(
            &replaced.draft_id,
            &drafter.user_id.to_string(),
            &drafter.tenant_id.to_string(),
            "denied",
        )
        .await?;
    info!(
        target: "notify",
        event = "routine.edited",
        user_id = %drafter.user_id,
        tenant_id = %drafter.tenant_id,
        cue = draft.cue.as_str(),
        offer = draft.offer().as_str(),
        "routine card redrafted"
    );
    Ok(())
}

/// Report a draft that elapsed with no answer.
fn report_lapsed(drafter: &Drafter<'_>, action: &PendingAgentDraft) {
    let Some(draft) = parked(action) else {
        return;
    };
    info!(
        target: "notify",
        event = "routine.declined",
        user_id = %drafter.user_id,
        tenant_id = %drafter.tenant_id,
        cue = draft.cue.as_str(),
        offer = draft.offer().as_str(),
        how = "lapsed",
        "routine card lapsed unanswered"
    );
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::{
        KEY_ROUTINES_CARD_REFUSED_EVENT, KEY_ROUTINES_CARD_REFUSED_MIXED,
    };
    use pierre_core::models::{SportFamily, TriggerKind};

    use super::*;
    use crate::stages::routine_draft::lift_routine_block;

    fn draft(days: Weekdays, routine_id: Option<Uuid>, asks: bool) -> ParkedDraft {
        ParkedDraft {
            conversation_id: "c1".to_owned(),
            routine_id,
            days: days.bits(),
            hour: 7,
            event: None,
            instruction: "Ask me how my legs feel.".to_owned(),
            title: "Legs check".to_owned(),
            asks,
            cue: Cue::Asked,
        }
    }

    fn block(body: &str) -> RawRoutineBlock {
        lift_routine_block(&format!("```dravr-routine\n{body}\n```"))
            .block
            .expect("bug: a fenced block was not found")
            .expect("bug: a readable block was refused")
    }

    /// A registry whose refusals read as their own key.
    fn strings() -> MessagingStringsRegistry {
        let registry = MessagingStringsRegistry::new();
        for key in [
            KEY_ROUTINES_CARD_REFUSED_EVENT,
            KEY_ROUTINES_CARD_REFUSED_MIXED,
            KEY_ROUTINES_CARD_REFUSED_DAYS,
        ] {
            registry.update(key, "en", key.to_owned(), String::new());
        }
        registry
    }

    const FUEL: &str = "on: activity\nsport: ride\nmin: 90\ndo: Tell me whether I fuelled enough.";

    #[test]
    fn a_block_after_an_activity_completes_to_a_draft_with_its_filter() {
        let strings = strings();
        let Ok(drafted) = completed(block(FUEL), Base::default(), &strings, "en") else {
            panic!("bug: a routine after rides of ninety minutes was refused");
        };
        let parked = ParkedDraft::of(&drafted, "c1", None, Cue::Asked);
        assert_eq!(
            (parked.days, parked.hour, parked.event),
            (0, 0, drafted.trigger().filter()),
            "bug: a routine an activity fires was parked with a day, an hour or no filter"
        );
        assert_eq!(
            parked.validated().map(|again| again.trigger()),
            Ok(drafted.trigger()),
            "bug: a parked event draft does not validate back to the routine it was parked as"
        );
        let Err(Proposal::Refused(line)) = completed(
            block("on: activity\nmin: 5\ndo: Tell me how it went, briefly."),
            Base::default(),
            &strings,
            "en",
        ) else {
            panic!("bug: a shortest activity of five minutes was accepted");
        };
        assert_eq!(
            line, "routines.card.refused_event",
            "bug: a filter out of range is not answered with the event refusal"
        );
    }

    #[test]
    fn a_routine_keeps_its_trigger_and_a_waiting_card_may_change_it() {
        let strings = strings();
        let scheduled = Base::of_draft(&draft(Weekdays::EVERY_DAY, Some(Uuid::nil()), false));
        let Err(Proposal::Refused(line)) =
            completed(block("ref: r1\non: activity"), scheduled, &strings, "en")
        else {
            panic!("bug: a scheduled routine was switched to an activity trigger");
        };
        assert_eq!(
            line, "routines.card.refused_mixed",
            "bug: a switch of trigger is not answered with its own refusal"
        );
        let event = ParkedDraft {
            days: 0,
            hour: 0,
            event: Some(ActivityFilter::default()),
            ..draft(Weekdays::NONE, Some(Uuid::nil()), false)
        };
        assert!(
            matches!(
                completed(block("ref: r1\nhour: 7"), Base::of_draft(&event), &strings, "en"),
                Err(Proposal::Refused(line)) if line == "routines.card.refused_mixed"
            ),
            "bug: a routine an activity fires was given an hour"
        );
        let narrowed = completed(
            block("ref: r1\nsport: run"),
            Base::of_draft(&event),
            &strings,
            "en",
        );
        assert!(
            matches!(
                narrowed
                    .as_ref()
                    .map(|narrowed| narrowed.trigger().filter().and_then(ActivityFilter::sport)),
                Ok(Some(SportFamily::Running))
            ),
            "bug: an edit of an event routine's sport did not keep it on its activity trigger"
        );
        // A card nobody confirmed yet is not a routine: it may be redrafted
        // onto the other trigger.
        let waiting = Base::of_draft(&draft(Weekdays::EVERY_DAY, None, false));
        assert!(
            matches!(
                completed(block("on: activity\nsport: ride"), waiting, &strings, "en")
                    .map(|redrafted| redrafted.trigger().kind()),
                Ok(TriggerKind::ActivityLanded)
            ),
            "bug: a waiting card could not be redrafted to run after an activity"
        );
    }

    #[test]
    fn a_draft_reads_back_from_the_store_and_one_parked_by_another_kind_does_not() {
        let waiting = draft(Weekdays::EVERY_DAY, None, true);
        let mut action = PendingAgentDraft {
            id: "t".repeat(TOKEN_LEN),
            tenant_id: String::new(),
            user_id: String::new(),
            tool_name: ROUTINE_DRAFT_ACTION.to_owned(),
            arguments: serde_json::to_value(&waiting).expect("bug: a draft does not serialize"),
            deny_reason: PARK_REASON.to_owned(),
        };
        assert_eq!(
            parked(&action),
            Some(waiting),
            "bug: a parked draft does not read back as it was parked"
        );
        action.tool_name = "coach.create_proposal".to_owned();
        assert_eq!(
            parked(&action),
            None,
            "bug: a row that is no routine draft was read as one"
        );
    }
}
