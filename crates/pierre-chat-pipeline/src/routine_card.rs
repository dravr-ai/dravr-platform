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
//! ## Whom a card is about
//!
//! Its sender, unless they coach: a human coach may ask for one about an
//! athlete or about their roster ([`subject`]). Such a draft is parked under
//! a name of its own ([`ROUTINE_COACH_DRAFT_ACTION`]), which a binary from
//! before coach routines does not read back: it would confirm the draft as a
//! routine about its owner.
//!
//! A card drafted in a coach's thread about one athlete and about anyone else
//! is parked under the coach's Home and posted there with no model turn,
//! where it is confirmed; the thread's reply says so in one line
//! (carnet#2048).
//!
//! ## The card the platform offers on its own
//!
//! One card is not asked for by anyone: the offer to change a routine whose
//! posts went unanswered ([`change`]). It ends that routine's own post, with
//! a third button, Delete, spelled `rt:rm:<token>`.
//!
//! ## One card per conversation
//!
//! A new block replaces the card waiting in its conversation: the old draft
//! is claimed, so its buttons answer that the card was already answered.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_PRIVATELY_CARD_DRAFTED_IN_HOME, KEY_ROUTINES_CARD_CONFIRM,
    KEY_ROUTINES_CARD_NOT_NOW, KEY_ROUTINES_CARD_NO_BUTTONS, KEY_ROUTINES_CARD_REFUSED_DAYS,
    KEY_ROUTINES_CARD_REFUSED_HOUR, KEY_ROUTINES_CARD_REFUSED_UNREADABLE,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ActivityFilter, CustomDraft, DraftRefusal, Routine, RoutineKind, RoutineScope, RoutineTrigger,
    Schedule, TenantId, Weekdays,
};
use pierre_core::uuid_utils::parse_uuid;
use pierre_database::database::ConversationRecord;
use pierre_database::repositories::{
    ClaimOutcome, PendingAgentDraft, ROUTINE_COACH_DRAFT_ACTION, ROUTINE_DRAFT_ACTION,
};
use pierre_database::RepositoryRegistry;
use pierre_services::user_routines::{self, About, Owner};
use pierre_tool_runtime::coach_seat::TurnSeat;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::agent_welcome::guided_walk_owns;
use crate::envelope::ReplyBlockKind;
use crate::stages::routine_context::{keyword_cue, names_a_routine};
use crate::stages::routine_draft::{RawRoutineBlock, Unreadable};
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// A press on a card's button, answered by the platform.
mod answer;
/// The unusual-break routine's card: the consent, and the card that turns
/// it off.
mod baseline;
/// The card that offers to change a routine left unanswered.
mod change;
/// A draft as it waits for its owner's answer.
mod draft;
/// A card about anyone but the athlete of the thread it was drafted in:
/// its sender's Home, and the card posted there.
mod home;
/// Whom a card is about: its sender, an athlete they coach, or their roster.
mod subject;
/// The card's words: its summary and its refusals.
mod wording;

pub(crate) use answer::{answer, CardTap};
pub(crate) use baseline::breaks_note;
pub(crate) use change::closing;
pub use change::{
    report_declined as report_change_declined, ClosingCard, CHANGE_OFFER_DAYS,
    UNANSWERED_BEFORE_OFFER,
};
use draft::parked;
pub(crate) use draft::ParkedDraft;
use subject::{about_for, draft_room, drew_beyond_coach_view, Asked, CardPlace};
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

/// Which of a card's buttons was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardChoice {
    /// The first button: "Confirm", or "Pause it" on a change card.
    Confirm,
    /// The second: "Not now", or "Keep it" on a change card.
    NotNow,
    /// The third, which only a change card has: "Delete it". On any other
    /// card it answers that the card was already answered.
    Delete,
}

impl CardChoice {
    /// The choice as its postback writes it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Confirm => "ok",
            Self::NotNow => "no",
            Self::Delete => "rm",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ok" => Some(Self::Confirm),
            "no" => Some(Self::NotNow),
            "rm" => Some(Self::Delete),
            _ => None,
        }
    }

    /// The button's place on the card: Confirm first, Not now second, and a
    /// change card's Delete last.
    #[must_use]
    pub(crate) const fn position(self) -> usize {
        match self {
            Self::Confirm => 0,
            Self::NotNow => 1,
            Self::Delete => 2,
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
    /// The label of a third button, which only a change card has: Delete.
    pub third: Option<String>,
}

/// Why a card was offered, as the offer events name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cue {
    /// The request said every, each or daily, and named no routine.
    Keyword,
    /// The owner asked for one.
    Asked,
    /// A routine's posts went unanswered and the platform offered to change
    /// it: the card it drew, and a redraft its owner then asked for.
    IgnoredFires,
}

impl Cue {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Keyword => "keyword",
            Self::Asked => "asked",
            Self::IgnoredFires => "ignored_fires",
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
/// runs on their own seat or in their thread about one athlete they reach,
/// and no guided walk is asking the questions. A routine's own firing is a
/// turn the platform composed, so it can never draft one.
#[must_use]
pub(crate) fn turn_may_draft(input: &TurnInput, seat: TurnSeat, guided_walk: bool) -> bool {
    input.origin.persists_user_row()
        && input.is_direct_message
        && matches!(seat, TurnSeat::Subject | TurnSeat::AthleteThread)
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
    let mut pending = Vec::new();
    for action in [ROUTINE_DRAFT_ACTION, ROUTINE_COACH_DRAFT_ACTION] {
        let parked = repos
            .agent_drafts
            .pending_actions_of(&user_id, &tenant_id, action)
            .await?;
        pending.extend(parked);
    }
    // Oldest first across both names, so the last one kept is the latest.
    pending.sort_by_key(|(_, expires_at)| *expires_at);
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
    /// No card in the reply: it was posted in its owner's Home, and the one
    /// line saying so.
    InHome(String),
    /// No card and nothing to say: the card's buttons have no words in the
    /// owner's language.
    Nothing,
}

/// The card `block` earns the reply `content` of this turn, with its summary
/// appended to `content`; `None` when it earns none.
///
/// A block on a turn that may not draft ([`draft_room`]: a group's thread, a
/// turn the platform composed) or whose reply drew on a member's data beyond
/// its sender's own coach view of them ([`drew_beyond_coach_view`]) is
/// dropped without a word: its fence is already stripped. On a surface that draws no buttons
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
    let room = draft_room(input, conv, *seat, guided_walk_owns(conv))
        .filter(|_| !drew_beyond_coach_view(&input.user_id));
    let Some(room) = room else {
        info!(conversation_id = %input.conversation_id, "a routine block on a turn that may not draft one was dropped");
        return None;
    };
    let strings = &ctx.messaging_strings_registry;
    let locale = profile.locale.as_str();
    if !profile.render.renders(ReplyBlockKind::Actions) {
        append_line(content, &strings.get(KEY_ROUTINES_CARD_NO_BUTTONS, locale));
        return None;
    }
    // The unusual-break card is the platform's own: only the block's hour
    // reaches it.
    if let Ok(asked) = block
        .as_ref()
        .map(|block| (block.watches_breaks, block.hour))
    {
        if asked.0 {
            return baseline::card_for_breaks(stage, &room, asked.1, content).await;
        }
    }
    match propose(stage, &room, block).await {
        Ok(Proposal::Card(summary, card)) => {
            append_line(content, &summary);
            Some(card)
        }
        Ok(Proposal::Refused(line) | Proposal::InHome(line)) => {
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
    /// Whom the card or the routine it completes is about; `None` with
    /// neither, and for one about an athlete that names none.
    about: Option<About>,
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
            about: draft.about(),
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
            about: match (routine.scope, routine.subject) {
                (RoutineScope::Me, _) => Some(About::Me),
                (RoutineScope::Roster, _) => Some(About::Roster),
                (RoutineScope::Athlete, subject) => subject.map(About::Athlete),
                // A group's routine is the platform's own: never redrafted.
                (RoutineScope::Group, _) => None,
            },
        }
    }
}

/// The block as written, when every line of it reads; otherwise what the
/// reply says in its place.
fn readable(
    block: Result<RawRoutineBlock, Unreadable>,
    strings: &MessagingStringsRegistry,
    locale: &str,
) -> Result<RawRoutineBlock, Proposal> {
    let key = match block {
        Ok(block) => return Ok(block),
        Err(Unreadable::Days) => KEY_ROUTINES_CARD_REFUSED_DAYS,
        Err(Unreadable::Hour) => KEY_ROUTINES_CARD_REFUSED_HOUR,
        Err(Unreadable::Scope | Unreadable::Ask | Unreadable::Reference | Unreadable::Watch) => {
            KEY_ROUTINES_CARD_REFUSED_UNREADABLE
        }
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

/// The routine `block` proposes about `scope` once `base` completes it,
/// validated as its owner's settings validate one; otherwise what the reply
/// says instead.
///
/// A routine fires on a schedule or after an activity, never both, and one
/// that exists keeps the trigger it was created with: a block that would
/// switch it is refused. A card still waiting may be redrafted onto the other
/// trigger: nothing exists yet.
fn completed(
    block: RawRoutineBlock,
    base: Base,
    scope: RoutineScope,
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
        CustomDraft::try_after_activity(filter, &instruction, title.as_deref(), scope, asks)
    } else {
        let days = block
            .days
            .or(base.days)
            .ok_or_else(|| refused(KEY_ROUTINES_CARD_REFUSED_DAYS))?;
        let hour = block
            .hour
            .or(base.hour)
            .ok_or_else(|| refused(KEY_ROUTINES_CARD_REFUSED_HOUR))?;
        CustomDraft::try_new(days, hour, &instruction, title.as_deref(), scope, asks)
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

/// Whom the routine `block` proposes is about, and the routine itself once
/// `base` completes it; otherwise what the reply says in place of a card.
async fn about_and_draft(
    stage: &CardStage<'_>,
    room: &subject::DraftRoom,
    user_id: Uuid,
    block: RawRoutineBlock,
    base: Base,
) -> AppResult<Result<(CustomDraft, subject::Resolved), Proposal>> {
    let strings = &stage.ctx.messaging_strings_registry;
    let locale = stage.profile.locale.as_str();
    let asked = Asked {
        scope: block.scope,
        athlete: block.athlete.as_deref(),
        held: base.about,
        fixed: base.routine_id.is_some(),
    };
    let about = match about_for(&stage.ctx.repos, user_id, room, asked).await? {
        Ok(about) => about,
        Err(refused) => {
            info!(conversation_id = %stage.input.conversation_id, "a routine block names nobody its sender may have a routine about; no card");
            return Ok(Err(refused
                .line(strings, locale)
                .map_or(Proposal::Nothing, Proposal::Refused)));
        }
    };
    Ok(completed(block, base, about.about.scope(), strings, locale).map(|draft| (draft, about)))
}

/// Complete, validate and park `block`, and render its card.
async fn propose(
    stage: &CardStage<'_>,
    room: &subject::DraftRoom,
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
    let (draft, about) = match about_and_draft(stage, room, user_id, block, base).await? {
        Ok(pair) => pair,
        Err(instead) => return Ok(instead),
    };
    let cue = waiting
        .as_ref()
        .map_or_else(|| first_cue(&input.content), |waiting| waiting.draft.cue);
    let Some(card) = buttons(strings, locale) else {
        return Ok(Proposal::Nothing);
    };
    let ready = Drafted {
        draft,
        about,
        routine_id,
        cue,
        card,
    };
    offer(stage, drafter, waiting, owner, ready).await
}

/// A card ready to be parked: its draft, whom it is about and where it is
/// confirmed, the routine it changes, its cue and its buttons.
struct Drafted {
    draft: CustomDraft,
    about: subject::Resolved,
    routine_id: Option<Uuid>,
    cue: Cue,
    card: RoutineCard,
}

/// The card's buttons, or `None` when the locale gives them no words.
fn buttons(strings: &MessagingStringsRegistry, locale: &str) -> Option<RoutineCard> {
    let card = RoutineCard {
        draft_id: Uuid::new_v4().simple().to_string(),
        confirm: strings.get(KEY_ROUTINES_CARD_CONFIRM, locale),
        not_now: strings.get(KEY_ROUTINES_CARD_NOT_NOW, locale),
        third: None,
    };
    if card.confirm.trim().is_empty() || card.not_now.trim().is_empty() {
        warn!(
            locale,
            "the routine card's buttons have no words; no card is offered"
        );
        return None;
    }
    Some(card)
}

/// Park `ready` where it is confirmed, and render it.
///
/// A card about anyone but the athlete of the thread it was drafted in is
/// parked and posted in its sender's Home, where it is confirmed: one card
/// per conversation, so the card it replaces is the one waiting there.
async fn offer(
    stage: &CardStage<'_>,
    drafter: Drafter<'_>,
    waiting: Option<Waiting>,
    owner: Owner,
    ready: Drafted,
) -> AppResult<Proposal> {
    let repos = &stage.ctx.repos;
    let strings = &stage.ctx.messaging_strings_registry;
    let locale = stage.profile.locale.as_str();
    let Drafted {
        draft,
        about,
        routine_id,
        cue,
        card,
    } = ready;
    let home = match about.place {
        CardPlace::Reply => None,
        CardPlace::Home => Some(home::home_of(stage, &drafter).await?),
    };
    let (drafter, waiting) = match home.as_deref() {
        None => (drafter, waiting),
        Some(home) => {
            let there = Drafter {
                conversation: home,
                ..drafter
            };
            (there, waiting_draft(repos, &there).await?)
        }
    };
    let mut parked = ParkedDraft::of(&draft, about.about, drafter.conversation, routine_id, cue);
    let zone = user_routines::owner_zone(repos, drafter.user_id).await?;
    // One card per conversation: this one replaces an unusual-break card
    // that waits there.
    baseline::retire_waiting(repos, &drafter).await?;
    // A redraft of a routine the platform offered to change is its owner's
    // answer to that offer: the change card is retired and the redraft
    // carries its cue.
    let answers_offer = match routine_id {
        Some(id) => change::retire_for_redraft(repos, &drafter, owner, id).await?,
        None => false,
    };
    if answers_offer {
        parked.cue = Cue::IgnoredFires;
    }
    park(repos, &drafter, &card.draft_id, &parked).await?;
    report_offer(repos, &drafter, &parked, waiting.as_ref(), answers_offer).await?;
    let summary = summary(strings, locale, &parked, about.name.as_deref(), &zone);
    if home.is_none() {
        return Ok(Proposal::Card(summary, card));
    }
    home::post_in_home(repos, &drafter, &summary, card).await?;
    info!(conversation_id = %stage.input.conversation_id, home = %drafter.conversation, "a routine card about anyone but the thread's athlete was posted in its sender's Home");
    Ok(Proposal::InHome(
        strings.get(KEY_PRIVATELY_CARD_DRAFTED_IN_HOME, locale),
    ))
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
        tool_name: draft.action().to_owned(),
        arguments,
        deny_reason: PARK_REASON.to_owned(),
    };
    repos
        .agent_drafts
        .create_pending_action(&action, Timestamp::now() + Elapsed::hours(DRAFT_TTL_HOURS))
        .await
}

/// Report the card just parked: an offer, or the redraft of the card that
/// `replaced` held, which is claimed so its buttons are dead. A card that
/// `answers_offer`, the platform's own offer to change the routine, is a
/// redraft too: the offer was already reported when it was made.
async fn report_offer(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
    draft: &ParkedDraft,
    replaced: Option<&Waiting>,
    answers_offer: bool,
) -> AppResult<()> {
    if replaced.is_none() && !answers_offer {
        report_first_offer(repos, drafter, draft).await;
        return Ok(());
    }
    if let Some(replaced) = replaced {
        repos
            .agent_drafts
            .claim_pending_action(
                &replaced.draft_id,
                &drafter.user_id.to_string(),
                &drafter.tenant_id.to_string(),
                "denied",
            )
            .await?;
    }
    info!(
        target: "notify",
        event = "routine.edited",
        user_id = %drafter.user_id,
        tenant_id = %drafter.tenant_id,
        cue = draft.cue.as_str(),
        offer = draft.offer().as_str(),
        scope = draft.scope.as_str(),
        "routine card redrafted"
    );
    Ok(())
}

/// Report a card offered with none before it, and record it as shown to its
/// owner, which starts the quiet days before the keyword cue offers again.
async fn report_first_offer(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
    draft: &ParkedDraft,
) {
    info!(
        target: "notify",
        event = "routine.offered",
        user_id = %drafter.user_id,
        tenant_id = %drafter.tenant_id,
        cue = draft.cue.as_str(),
        offer = draft.offer().as_str(),
        scope = draft.scope.as_str(),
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
        scope = draft.scope.as_str(),
        "routine card lapsed unanswered"
    );
}

#[cfg(test)]
mod tests {
    use pierre_contremaitre::messaging_strings::{
        KEY_ROUTINES_CARD_REFUSED_COACH_ASK, KEY_ROUTINES_CARD_REFUSED_EVENT,
        KEY_ROUTINES_CARD_REFUSED_MIXED,
    };
    use pierre_contremaitre::use_case_catalogue::MAX_POSTBACK_BYTES;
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
            scope: RoutineScope::Me,
            subject: None,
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
    fn the_delete_choice_reads_back_its_postback_and_fits_the_byte_limit() {
        let token = "0123456789abcdef0123456789abcdef";
        let postback = encode(CardChoice::Delete, token);
        assert_eq!(
            postback,
            format!("rt:rm:{token}"),
            "bug: Delete's postback is not rt:rm:<token>"
        );
        assert!(
            postback.len() <= MAX_POSTBACK_BYTES,
            "bug: {postback} does not fit a Telegram callback"
        );
        assert_eq!(
            postback.strip_prefix(ROUTINE_CARD_PREFIX).and_then(parse),
            Some((CardChoice::Delete, token.to_owned())),
            "bug: Delete's postback does not read back as it was written"
        );
        assert_eq!(
            [CardChoice::Confirm, CardChoice::NotNow, CardChoice::Delete].map(CardChoice::position),
            [0, 1, 2],
            "bug: the destructive button is not the card's last"
        );
        // A choice no card has is no postback: it is typed text, never a press.
        assert_eq!(
            parse(&format!("del:{token}")),
            None,
            "bug: a choice no card has was read as a press"
        );
    }

    #[test]
    fn a_block_after_an_activity_completes_to_a_draft_with_its_filter() {
        let strings = strings();
        let Ok(drafted) = completed(
            block(FUEL),
            Base::default(),
            RoutineScope::Me,
            &strings,
            "en",
        ) else {
            panic!("bug: a routine after rides of ninety minutes was refused");
        };
        let parked = ParkedDraft::of(&drafted, About::Me, "c1", None, Cue::Asked);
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
            RoutineScope::Me,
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
        let me = RoutineScope::Me;
        let Err(Proposal::Refused(line)) = completed(
            block("ref: r1\non: activity"),
            scheduled,
            me,
            &strings,
            "en",
        ) else {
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
                completed(block("ref: r1\nhour: 7"), Base::of_draft(&event), me, &strings, "en"),
                Err(Proposal::Refused(line)) if line == "routines.card.refused_mixed"
            ),
            "bug: a routine an activity fires was given an hour"
        );
        let narrowed = completed(
            block("ref: r1\nsport: run"),
            Base::of_draft(&event),
            me,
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
                completed(
                    block("on: activity\nsport: ride"),
                    waiting,
                    me,
                    &strings,
                    "en"
                )
                .map(|redrafted| redrafted.trigger().kind()),
                Ok(TriggerKind::ActivityLanded)
            ),
            "bug: a waiting card could not be redrafted to run after an activity"
        );
    }

    #[test]
    fn a_routine_about_athletes_that_asks_is_refused_and_one_after_an_activity_is_drafted() {
        let strings = MessagingStringsRegistry::new();
        let key = KEY_ROUTINES_CARD_REFUSED_COACH_ASK;
        strings.update(key, "en", key.to_owned(), String::new());
        let asks = completed(
            block("days: mon\nhour: 7\nask: yes\ndo: Ask me how Alex slept last night."),
            Base::default(),
            RoutineScope::Athlete,
            &strings,
            "en",
        );
        assert!(
            matches!(asks, Err(Proposal::Refused(line)) if line == "routines.card.refused_coach_ask"),
            "bug: a routine about an athlete that asks a question is not refused in its own words"
        );
        let event = completed(
            block("on: activity\nsport: ride\ndo: Tell me how the roster's rides went."),
            Base::default(),
            RoutineScope::Roster,
            &strings,
            "en",
        );
        assert_eq!(
            event
                .ok()
                .map(|draft| (draft.scope(), draft.trigger().kind())),
            Some((RoutineScope::Roster, TriggerKind::ActivityLanded)),
            "bug: a routine about the roster that follows an activity was refused"
        );
        let event_asks = completed(
            block("on: activity\nsport: ride\nask: yes\ndo: Ask me how Alex's ride went."),
            Base::default(),
            RoutineScope::Athlete,
            &strings,
            "en",
        );
        assert!(
            matches!(event_asks, Err(Proposal::Refused(line)) if line == "routines.card.refused_coach_ask"),
            "bug: a routine about an athlete that follows an activity may ask a question"
        );
        let reports = completed(
            block("days: mon\nhour: 7\ndo: Tell me who trained less than usual."),
            Base::default(),
            RoutineScope::Roster,
            &strings,
            "en",
        );
        assert_eq!(
            reports.ok().map(|draft| draft.scope()),
            Some(RoutineScope::Roster),
            "bug: a scheduled routine about the roster that reports was refused"
        );
    }
}
