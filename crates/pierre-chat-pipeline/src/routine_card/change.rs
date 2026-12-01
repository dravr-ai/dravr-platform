// ABOUTME: The card that offers to change a routine its recipient left unanswered: worded and decided by the platform
// ABOUTME: It ends the routine's own post; Pause, Keep and Delete are answered with no model call

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The change card (carnet#1793).
//!
//! When a routine a person built with the agent posted
//! [`UNANSWERED_BEFORE_OFFER`] times in a row and they wrote nothing back,
//! its next post ends on a paragraph and three buttons, all the platform's:
//! Pause it, Keep it, Delete it. The routine engine decides that a card is
//! due and parks it ([`ClosingCard::park`]); the turn that writes the post
//! draws it ([`closing`]). No model takes part: none is told a card is due,
//! and none words it.
//!
//! ## When the card is not drawn
//!
//! - On a turn a person sent: the card belongs to a post the platform made.
//! - On a surface that draws no buttons: a card nobody can press is not shown.
//! - **On a reply that says there is nothing to report.** That reply is
//!   withheld because it is that sentence and nothing else
//!   ([`reports_nothing`]); a paragraph added to it would turn a firing that
//!   stays silent into a post.
//!
//! ## No question mark
//!
//! A routine built to ask its owner a question posts a reply that carries a
//! question mark. The card is appended before that is read, so nothing it
//! adds may carry one: its strings have none in any language, and the
//! routine's title is set into it without any.
//!
//! ## What a press does
//!
//! | Button | Postback | What the platform does |
//! |---|---|---|
//! | Pause it | `rt:ok:<token>` | pauses the routine, as its Settings switch does |
//! | Keep it | `rt:no:<token>` | remembers it on the routine: no change is offered for it again |
//! | Delete it | `rt:rm:<token>` | deletes the routine and its runs |
//!
//! A card is single use and its presser's own: the claim names its owner and
//! its tenant. It is bound to no conversation, because the engine parks it
//! before it knows where the post lands; each button only ever touches the
//! presser's own routine, read again at the press.
//!
//! The card is parked under a name of its own
//! ([`ROUTINE_CHANGE_OFFER_ACTION`]), which a binary from before change
//! offers reads as no draft: it answers Pause and Keep as already answered,
//! and does not know the Delete postback at all.

use std::sync::atomic::{AtomicBool, Ordering};

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_ROUTINES_CARD_GONE, KEY_ROUTINES_CARD_ROUTINE_MISSING,
    KEY_ROUTINES_CHANGE_CARD_ALREADY_PAUSED, KEY_ROUTINES_CHANGE_CARD_DELETE,
    KEY_ROUTINES_CHANGE_CARD_DELETED, KEY_ROUTINES_CHANGE_CARD_EXPIRED,
    KEY_ROUTINES_CHANGE_CARD_HOW, KEY_ROUTINES_CHANGE_CARD_HOW_EVENT,
    KEY_ROUTINES_CHANGE_CARD_KEEP, KEY_ROUTINES_CHANGE_CARD_KEPT, KEY_ROUTINES_CHANGE_CARD_LEAD,
    KEY_ROUTINES_CHANGE_CARD_PAUSE, KEY_ROUTINES_CHANGE_CARD_PAUSED,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    Routine, RoutineState, RoutineTrigger, TenantId, SUPPORTED_LOCALES, TITLE_MAX_CHARS,
};
use pierre_core::untrusted::display_line;
use pierre_database::repositories::{ClaimOutcome, PendingAgentDraft, ROUTINE_CHANGE_OFFER_ACTION};
use pierre_database::RepositoryRegistry;
use pierre_services::user_routines::{self, Change, Owner, Removed, Written};
use pierre_tool_runtime::tool_execution;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use super::{append_line, CardChoice, CardTap, Cue, Drafter, RoutineCard, PARK_REASON};
use crate::envelope::ReplyBlockKind;
use crate::hooks::PipelineHooks;
use crate::stages::platform_grounding::reports_nothing;
use crate::surface_profile::SurfaceProfile;
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// How many posts in a row a routine's recipient leaves unanswered before a
/// change is offered: the count the card states.
pub const UNANSWERED_BEFORE_OFFER: usize = 5;

/// How long a change card waits for its answer, in days: far longer than a
/// draft's, since it is for people who answer slowly. It is also how long a
/// person is left alone after one.
pub const CHANGE_OFFER_DAYS: i64 = 7;

/// The card as it waits for its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ParkedOffer {
    /// The routine it is about, read again at the press.
    routine_id: Uuid,
    /// What its owner called it when the card was parked: what an answer
    /// names should the routine be gone by then.
    title: String,
}

/// The offer `action` holds; `None` (logged) for a row of another kind or
/// one that cannot be read.
fn parked(action: &PendingAgentDraft) -> Option<ParkedOffer> {
    if action.tool_name != ROUTINE_CHANGE_OFFER_ACTION {
        return None;
    }
    serde_json::from_value(action.arguments.clone())
        .inspect_err(|e| {
            warn!(error = %e, pending_id = %action.id, "a parked change card cannot be read; it changes nothing");
        })
        .ok()
}

/// A card the platform ends a reply it composed itself on: the offer to
/// change one routine, parked and waiting to be drawn.
#[derive(Debug)]
pub struct ClosingCard {
    /// The parked card's id, which its buttons' postbacks carry. No
    /// credential: a claim also takes its owner, in their tenant.
    draft_id: String,
    tenant_id: TenantId,
    owner: Uuid,
    /// The routine's title, as its owner wrote it.
    title: String,
    /// An activity fires the routine: there are no days to have fewer of.
    after_activity: bool,
    /// A reply was ended on it.
    drawn: AtomicBool,
}

impl ClosingCard {
    /// Park the card that offers to change `routine`, for
    /// [`CHANGE_OFFER_DAYS`] from `now`, under its owner in its own tenant.
    ///
    /// # Errors
    ///
    /// A database error when the card cannot be parked.
    pub async fn park(
        repos: &RepositoryRegistry,
        routine: &Routine,
        now: Timestamp,
    ) -> AppResult<Self> {
        let title = routine
            .custom
            .as_ref()
            .map_or_default(|custom| custom.title.clone());
        let draft_id = Uuid::new_v4().simple().to_string();
        let offer = ParkedOffer {
            routine_id: routine.id,
            title: title.clone(),
        };
        let arguments = serde_json::to_value(&offer)
            .map_err(|e| AppError::internal(format!("serialize the change card: {e}")))?;
        let action = PendingAgentDraft {
            id: draft_id.clone(),
            tenant_id: routine.tenant_id.to_string(),
            user_id: routine.owner_user_id.to_string(),
            tool_name: ROUTINE_CHANGE_OFFER_ACTION.to_owned(),
            arguments,
            deny_reason: PARK_REASON.to_owned(),
        };
        repos
            .agent_drafts
            .create_pending_action(&action, now + Elapsed::days(CHANGE_OFFER_DAYS))
            .await?;
        Ok(Self {
            draft_id,
            tenant_id: routine.tenant_id,
            owner: routine.owner_user_id,
            title,
            after_activity: matches!(routine.trigger, Some(RoutineTrigger::ActivityLanded(_))),
            drawn: AtomicBool::new(false),
        })
    }

    /// Whether a reply was ended on the card. A reply that was then withheld
    /// drew it too: its caller knows whether the reply was stored.
    #[must_use]
    pub fn was_drawn(&self) -> bool {
        self.drawn.load(Ordering::Relaxed)
    }

    /// Take back that a reply was ended on the card: the reply lost the
    /// card's paragraph before it was stored, so nobody is shown it.
    pub(crate) fn withdraw(&self) {
        self.drawn.store(false, Ordering::Relaxed);
    }

    /// Retire the card: nobody was shown it, so its buttons, should anyone
    /// ever hold them, answer that it was already answered.
    ///
    /// # Errors
    ///
    /// A database error when the card cannot be claimed.
    pub async fn retire(&self, repos: &RepositoryRegistry) -> AppResult<()> {
        repos
            .agent_drafts
            .claim_pending_action(
                &self.draft_id,
                &self.owner.to_string(),
                &self.tenant_id.to_string(),
                "denied",
            )
            .await
            .map(|_| ())
    }

    /// The card's paragraph and its three labels in `locale`; `None` when
    /// any of them has no words there.
    fn words(
        &self,
        strings: &MessagingStringsRegistry,
        locale: &str,
    ) -> Option<(String, RoutineCard)> {
        let how = if self.after_activity {
            KEY_ROUTINES_CHANGE_CARD_HOW_EVENT
        } else {
            KEY_ROUTINES_CHANGE_CARD_HOW
        };
        let lead = strings.render(
            KEY_ROUTINES_CHANGE_CARD_LEAD,
            locale,
            &[
                &shown_title(&self.title),
                &UNANSWERED_BEFORE_OFFER.to_string(),
            ],
        );
        let how = strings.get(how, locale);
        let card = RoutineCard {
            draft_id: self.draft_id.clone(),
            confirm: strings.get(KEY_ROUTINES_CHANGE_CARD_PAUSE, locale),
            not_now: strings.get(KEY_ROUTINES_CHANGE_CARD_KEEP, locale),
            third: Some(strings.get(KEY_ROUTINES_CHANGE_CARD_DELETE, locale)),
        };
        let worded = [&lead, &how, &card.confirm, &card.not_now]
            .into_iter()
            .chain(&card.third)
            .all(|text| !text.trim().is_empty());
        worded.then(|| (format!("{lead} {how}"), card))
    }
}

/// A routine's title as a card or an answer line shows it: one line, with
/// nothing in it that opens markup, and no question mark, so the title of a
/// routine never makes a reply read as a question.
fn shown_title(title: &str) -> String {
    display_line(title, TITLE_MAX_CHARS)
        .chars()
        .filter(|c| !matches!(c, '?' | '？' | '¿'))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// End the reply `content` on the card `hooks` carries, when the turn is one
/// that may carry it; the card's buttons and its paragraph when it was drawn.
///
/// Only a reply the platform composed, on a surface that draws buttons, that
/// says something: a reply that is the "nothing to report" sentence is left
/// exactly as it is, so the firing stays silent.
pub(crate) fn closing(
    ctx: &ChatPipelineContext,
    input: &TurnInput,
    profile: &SurfaceProfile,
    hooks: &PipelineHooks<'_>,
    content: &mut String,
) -> Option<(RoutineCard, String)> {
    let turn = DrawnOn {
        composed_by_platform: !input.origin.persists_user_row(),
        draws_buttons: profile.render.renders(ReplyBlockKind::Actions),
        locale: profile.locale.as_str(),
    };
    hooks
        .closing_card?
        .draw(&ctx.messaging_strings_registry, turn, content)
}

/// Whether `reply` is the "nothing to report" sentence, in the turn's
/// language or in any other the catalogue carries.
///
/// Every language is asked, not the turn's alone: whoever decides that the
/// firing stays silent reads the reply in the language the post was asked
/// in, which need not be the one the turn's surface resolved to. A reply
/// that is that sentence in any of them takes no card.
fn says_nothing(strings: &MessagingStringsRegistry, locale: &str, reply: &str) -> bool {
    reports_nothing(strings, locale, reply)
        || SUPPORTED_LOCALES
            .iter()
            .any(|other| reports_nothing(strings, other, reply))
}

/// What [`ClosingCard::draw`] reads of the turn whose reply it may end.
#[derive(Debug, Clone, Copy)]
struct DrawnOn<'a> {
    /// The platform composed the turn; a person sent any other.
    composed_by_platform: bool,
    /// The turn's surface draws buttons.
    draws_buttons: bool,
    /// The language of the reply.
    locale: &'a str,
}

impl ClosingCard {
    /// End `content` on the card when `turn` may carry it ([`closing`]).
    fn draw(
        &self,
        strings: &MessagingStringsRegistry,
        turn: DrawnOn<'_>,
        content: &mut String,
    ) -> Option<(RoutineCard, String)> {
        let locale = turn.locale;
        // Whoever decides that the firing stays silent reads the reply once
        // the tool scaffolding a model may leave in it is taken out, which
        // happens after this stage: the sentence is looked for the same way.
        let said = tool_execution::strip_simulation_artifacts(content);
        if !turn.composed_by_platform
            || !turn.draws_buttons
            || said.trim().is_empty()
            || says_nothing(strings, locale, &said)
        {
            return None;
        }
        let Some((text, buttons)) = self.words(strings, locale) else {
            warn!(
                locale,
                "the change card has no words; the post carries none"
            );
            return None;
        };
        append_line(content, &text);
        self.drawn.store(true, Ordering::Relaxed);
        Some((buttons, text))
    }
}

/// Retire the change card waiting on `routine_id`, if one does: its owner
/// asked the agent to redraft the routine, which is their answer to it.
/// Whether one waited.
///
/// # Errors
///
/// A database error when their cards or the routine cannot be read or
/// written.
pub(super) async fn retire_for_redraft(
    repos: &RepositoryRegistry,
    drafter: &Drafter<'_>,
    owner: Owner,
    routine_id: Uuid,
) -> AppResult<bool> {
    let (user_id, tenant_id) = (drafter.user_id.to_string(), drafter.tenant_id.to_string());
    let mut waited = false;
    for card in waiting_cards(repos, &user_id, &tenant_id, routine_id).await? {
        let claimed = repos
            .agent_drafts
            .claim_pending_action(&card, &user_id, &tenant_id, "denied")
            .await?;
        waited |= matches!(claimed, ClaimOutcome::Claimed(_));
    }
    if waited {
        if let Some(routine) = user_routines::built(repos, owner, routine_id).await? {
            close_review(repos, &routine).await?;
        }
    }
    Ok(waited)
}

/// The ids of the change cards about `routine_id` that still wait for their
/// answer: parked for `user_id` in `tenant_id`, and not elapsed.
async fn waiting_cards(
    repos: &RepositoryRegistry,
    user_id: &str,
    tenant_id: &str,
    routine_id: Uuid,
) -> AppResult<Vec<String>> {
    let pending = repos
        .agent_drafts
        .pending_actions_of(user_id, tenant_id, ROUTINE_CHANGE_OFFER_ACTION)
        .await?;
    let now = Timestamp::now();
    Ok(pending
        .into_iter()
        .filter(|(action, expires_at)| {
            *expires_at > now && parked(action).is_some_and(|offer| offer.routine_id == routine_id)
        })
        .map(|(action, _)| action.id)
        .collect())
}

/// Record on `routine` that no offer waits for an answer any more.
async fn close_review(repos: &RepositoryRegistry, routine: &Routine) -> AppResult<()> {
    let Some(custom) = routine.custom.as_ref().filter(|custom| custom.review.open) else {
        return Ok(());
    };
    repos
        .routines
        .note_review(
            routine.tenant_id,
            routine.id,
            custom.review.closed(),
            Timestamp::now(),
        )
        .await
        .map(|_| ())
}

/// Report that the offer on `routine` was turned down: `how` is `keep` or
/// `lapsed`.
pub fn report_declined(routine: &Routine, how: &'static str) {
    info!(
        target: "notify",
        event = "routine.declined",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        cue = Cue::IgnoredFires.as_str(),
        offer = "change",
        how,
        scope = routine.scope.as_str(),
        "the offer to change a routine was turned down"
    );
}

/// Report that the recipient pressed `choice` on the card about `routine`.
fn report_accepted(routine: &Routine, choice: &'static str) {
    info!(
        target: "notify",
        event = "routine.accepted",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        cue = Cue::IgnoredFires.as_str(),
        offer = "change",
        kind = routine.kind.as_str(),
        choice,
        scope = routine.scope.as_str(),
        "a routine was paused or deleted from its change card"
    );
}

/// The line answering a press on a change card that expired: the lapse is
/// reported here when the routine's next firing has not reported it yet.
///
/// # Errors
///
/// A database error when the routine cannot be read or written.
pub(super) async fn lapsed_press(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    action: &PendingAgentDraft,
) -> AppResult<String> {
    let repos = &ctx.repos;
    if let Some(offer) = parked(action) {
        let owner = Owner::resolve(repos, tap.user_id, tap.tenant_id).await?;
        let routine = user_routines::built(repos, owner, offer.routine_id).await?;
        let waiting = routine.filter(|routine| {
            routine
                .custom
                .as_ref()
                .is_some_and(|custom| custom.review.open)
        });
        // A later offer for the same routine waits on a card of its own: the
        // review's open offer is that one's, and this card's lapse was
        // reported when the routine fired before making it.
        let (user_id, tenant_id) = (tap.user_id.to_string(), tap.tenant_id.to_string());
        let later = waiting_cards(repos, &user_id, &tenant_id, offer.routine_id).await?;
        if let Some(routine) = waiting.filter(|_| later.is_empty()) {
            close_review(repos, &routine).await?;
            report_declined(&routine, "lapsed");
        }
    }
    Ok(ctx
        .messaging_strings_registry
        .get(KEY_ROUTINES_CHANGE_CARD_EXPIRED, tap.locale))
}

/// The one line answering a press on the `choice` button of the change card
/// `action` holds, already found to be its presser's own and still waiting.
///
/// The routine is read again here: one that is gone, or already paused, is
/// answered so and nothing is written to it.
///
/// # Errors
///
/// A database error when the card or the routine cannot be read or written.
pub(super) async fn answer(
    ctx: &ChatPipelineContext,
    tap: &CardTap<'_>,
    choice: CardChoice,
    action: &PendingAgentDraft,
) -> AppResult<String> {
    let repos = &ctx.repos;
    let strings = &ctx.messaging_strings_registry;
    let line = |key: &str| strings.get(key, tap.locale);
    let Some(offer) = parked(action) else {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    };
    let owner = Owner::resolve(repos, tap.user_id, tap.tenant_id).await?;
    let routine = user_routines::built(repos, owner, offer.routine_id).await?;
    if let (CardChoice::NotNow, Some(routine)) = (choice, routine.as_ref()) {
        // Remembered before the card is spent, as a No thanks is: a Keep
        // that cannot be written is not taken, and the card waits.
        let review = routine
            .custom
            .as_ref()
            .map_or_default(|custom| custom.review);
        repos
            .routines
            .note_review(
                routine.tenant_id,
                routine.id,
                review.kept(),
                Timestamp::now(),
            )
            .await?;
    }
    let resolution = match choice {
        CardChoice::Confirm | CardChoice::Delete => "confirmed",
        CardChoice::NotNow => "denied",
    };
    let (user_id, tenant_id) = (tap.user_id.to_string(), tap.tenant_id.to_string());
    let claimed = repos
        .agent_drafts
        .claim_pending_action(&action.id, &user_id, &tenant_id, resolution)
        .await?;
    if !matches!(claimed, ClaimOutcome::Claimed(_)) {
        return Ok(line(KEY_ROUTINES_CARD_GONE));
    }
    let Some(routine) = routine else {
        return Ok(line(KEY_ROUTINES_CARD_ROUTINE_MISSING));
    };
    let title = shown_title(
        routine
            .custom
            .as_ref()
            .map_or(offer.title.as_str(), |custom| custom.title.as_str()),
    );
    let named = |key: &str| strings.render(key, tap.locale, &[&title]);
    match choice {
        CardChoice::NotNow => {
            report_declined(&routine, "keep");
            Ok(line(KEY_ROUTINES_CHANGE_CARD_KEPT))
        }
        CardChoice::Confirm if routine.state == RoutineState::Paused => {
            close_review(repos, &routine).await?;
            Ok(named(KEY_ROUTINES_CHANGE_CARD_ALREADY_PAUSED))
        }
        CardChoice::Confirm => {
            let pause = Change {
                paused: Some(true),
                ..Change::default()
            };
            let scheduler = ctx.routine_scheduler.as_deref();
            let now = Timestamp::now();
            match user_routines::change(repos, scheduler, owner, routine.id, &pause, now).await? {
                Written::Done(paused) => {
                    report_accepted(&paused, "pause");
                    Ok(named(KEY_ROUTINES_CHANGE_CARD_PAUSED))
                }
                _ => Ok(line(KEY_ROUTINES_CARD_ROUTINE_MISSING)),
            }
        }
        CardChoice::Delete => match user_routines::remove(repos, owner, routine.id).await? {
            Removed::Deleted => {
                report_accepted(&routine, "delete");
                Ok(named(KEY_ROUTINES_CHANGE_CARD_DELETED))
            }
            Removed::NotFound | Removed::Builtin(_) => Ok(line(KEY_ROUTINES_CARD_ROUTINE_MISSING)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::next_steps::ModelOffers;
    use pierre_contremaitre::messaging_strings::KEY_PLATFORM_POST_ROUTINE_NOTHING_TO_REPORT;

    /// The catalogue as it ships: these tests read the card's real words.
    fn catalogue() -> MessagingStringsRegistry {
        MessagingStringsRegistry::new()
    }

    fn card(title: &str, after_activity: bool) -> ClosingCard {
        ClosingCard {
            draft_id: "0123456789abcdef0123456789abcdef".to_owned(),
            tenant_id: TenantId::from_uuid(Uuid::nil()),
            owner: Uuid::nil(),
            title: title.to_owned(),
            after_activity,
            drawn: AtomicBool::new(false),
        }
    }

    /// Every string the card or its answers can put in front of a person.
    const CARD_KEYS: [&str; 11] = [
        KEY_ROUTINES_CHANGE_CARD_LEAD,
        KEY_ROUTINES_CHANGE_CARD_HOW,
        KEY_ROUTINES_CHANGE_CARD_HOW_EVENT,
        KEY_ROUTINES_CHANGE_CARD_PAUSE,
        KEY_ROUTINES_CHANGE_CARD_KEEP,
        KEY_ROUTINES_CHANGE_CARD_DELETE,
        KEY_ROUTINES_CHANGE_CARD_PAUSED,
        KEY_ROUTINES_CHANGE_CARD_DELETED,
        KEY_ROUTINES_CHANGE_CARD_KEPT,
        KEY_ROUTINES_CHANGE_CARD_ALREADY_PAUSED,
        KEY_ROUTINES_CHANGE_CARD_EXPIRED,
    ];

    const QUESTION_MARKS: [char; 3] = ['?', '？', '¿'];

    #[test]
    fn the_card_carries_no_question_mark_in_any_language() {
        let strings = catalogue();
        for locale in SUPPORTED_LOCALES {
            for key in CARD_KEYS {
                let text = strings.get(key, locale);
                assert!(
                    !text.trim().is_empty(),
                    "bug: {key} has no words in {locale}"
                );
                assert!(
                    !text.contains(QUESTION_MARKS),
                    "bug: {key} carries a question mark in {locale}, so a question routine's \
                     reply that asked nothing would be admitted as a question: {text}"
                );
            }
            // A title that asks something is the person's own text: it is
            // set into the card without its question mark, in either width.
            for after_activity in [false, true] {
                let (text, buttons) = card("How did you sleep? 眠れた？ ¿Bien", after_activity)
                    .words(&strings, locale)
                    .unwrap_or_else(|| panic!("bug: the card has no words in {locale}"));
                let shown = [
                    text,
                    buttons.confirm,
                    buttons.not_now,
                    buttons.third.unwrap_or_default(),
                ]
                .concat();
                assert!(
                    !shown.contains(QUESTION_MARKS),
                    "bug: the drawn card carries a question mark in {locale}: {shown}"
                );
            }
        }
    }

    #[test]
    fn the_card_says_wrote_and_names_the_count_the_rule_uses() {
        let strings = catalogue();
        let count = UNANSWERED_BEFORE_OFFER.to_string();
        // What the platform counted is whether the person wrote; it never
        // saw them ignore or read anything, and no language says so.
        let judging = [
            "ignor",
            "unanswered",
            "didn't read",
            "not read",
            "pas lu",
            "nicht gelesen",
            "no has leído",
            "não leste",
            "sans réponse",
            "unbeantwortet",
            "sin respuesta",
            "sem resposta",
        ];
        for locale in SUPPORTED_LOCALES {
            let (text, _) = card("Morning legs check", false)
                .words(&strings, locale)
                .unwrap_or_else(|| panic!("bug: the card has no words in {locale}"));
            assert!(
                text.contains(&count) && text.contains("Morning legs check"),
                "bug: the card does not state the count and the routine in {locale}: {text}"
            );
            let lowered = text.to_lowercase();
            for word in judging {
                assert!(
                    !lowered.contains(word),
                    "bug: the card judges its reader in {locale} ({word}): {text}"
                );
            }
        }
        let english = card("Morning legs check", false)
            .words(&strings, "en")
            .map(|(text, _)| text)
            .unwrap_or_default();
        assert!(
            english.contains("since you last wrote to me"),
            "bug: the English card does not say what was counted: {english}"
        );
    }

    #[test]
    fn an_activity_routine_is_not_offered_fewer_days() {
        let strings = catalogue();
        for locale in SUPPORTED_LOCALES {
            let scheduled = strings.get(KEY_ROUTINES_CHANGE_CARD_HOW, locale);
            let event = strings.get(KEY_ROUTINES_CHANGE_CARD_HOW_EVENT, locale);
            let drawn = |after_activity| {
                card("Fuel check", after_activity)
                    .words(&strings, locale)
                    .map(|(text, _)| text)
                    .unwrap_or_default()
            };
            assert!(
                drawn(true).ends_with(&event) && !drawn(true).contains(&scheduled),
                "bug: a routine an activity fires is offered another time or fewer days in {locale}"
            );
            assert!(
                drawn(false).ends_with(&scheduled),
                "bug: a scheduled routine is not offered another time or fewer days in {locale}"
            );
        }
    }

    /// A registry whose card reads as plain English, whatever the pinned
    /// catalogue holds, beside the catalogue's own "nothing to report".
    fn worded() -> MessagingStringsRegistry {
        let strings = MessagingStringsRegistry::new();
        let words = [
            (
                KEY_ROUTINES_CHANGE_CARD_LEAD,
                "I wrote to you for {0} {1} times.",
            ),
            (
                KEY_ROUTINES_CHANGE_CARD_HOW,
                "Tell me and I will redraft it.",
            ),
            (KEY_ROUTINES_CHANGE_CARD_PAUSE, "Pause it"),
            (KEY_ROUTINES_CHANGE_CARD_KEEP, "Keep it"),
            (KEY_ROUTINES_CHANGE_CARD_DELETE, "Delete it"),
        ];
        for (key, text) in words {
            strings.update(key, "en", text.to_owned(), String::new());
        }
        strings
    }

    const POST: DrawnOn<'static> = DrawnOn {
        composed_by_platform: true,
        draws_buttons: true,
        locale: "en",
    };

    #[test]
    fn a_post_that_says_something_ends_on_the_card_and_its_three_buttons() {
        let strings = worded();
        let offer = card("Legs check", false);
        let mut reply = "Your legs carried 310 TSS this week.".to_owned();
        let (buttons, text) = offer
            .draw(&strings, POST, &mut reply)
            .expect("bug: a post that says something drew no card");
        assert_eq!(
            reply,
            "Your legs carried 310 TSS this week.\n\nI wrote to you for Legs check 5 times. \
             Tell me and I will redraft it.",
            "bug: the card is not the reply's last paragraph"
        );
        assert!(reply.ends_with(&text) && offer.was_drawn());
        assert_eq!(
            (
                buttons.confirm.as_str(),
                buttons.not_now.as_str(),
                buttons.third.as_deref()
            ),
            ("Pause it", "Keep it", Some("Delete it")),
            "bug: the card's buttons are not Pause, Keep, Delete in that order"
        );
    }

    #[test]
    fn a_reply_that_reports_nothing_takes_no_closing_card() {
        let strings = worded();
        let nothing = strings.get(KEY_PLATFORM_POST_ROUTINE_NOTHING_TO_REPORT, "en");
        assert!(
            !nothing.trim().is_empty(),
            "bug: the catalogue lost the sentence a silent routine answers with"
        );
        let offer = card("Legs check", false);
        for said in [nothing.clone(), format!("  \"{nothing}\"\n")] {
            let mut reply = said.clone();
            assert!(
                offer.draw(&strings, POST, &mut reply).is_none(),
                "bug: a reply that reports nothing drew a card"
            );
            assert_eq!(
                reply, said,
                "bug: a silent reply was changed, so it would no longer be withheld"
            );
            assert!(
                reports_nothing(&strings, "en", &reply) && !offer.was_drawn(),
                "bug: a silent firing became a post, or its card counts as shown"
            );
        }
        // The sentence in another language than the turn's is the same
        // silence: the post may have been asked for in that one.
        let french = strings.get(KEY_PLATFORM_POST_ROUTINE_NOTHING_TO_REPORT, "fr");
        let mut reply = french.clone();
        assert!(
            !french.trim().is_empty()
                && offer.draw(&strings, POST, &mut reply).is_none()
                && reply == french,
            "bug: a reply that reports nothing in French drew a card on a turn read as English"
        );
        let mut empty = String::new();
        assert!(
            offer.draw(&strings, POST, &mut empty).is_none() && empty.is_empty(),
            "bug: an empty reply was given a card"
        );
    }

    #[test]
    fn a_silent_reply_with_tool_scaffolding_left_in_it_takes_no_closing_card() {
        let strings = worded();
        let nothing = strings.get(KEY_PLATFORM_POST_ROUTINE_NOTHING_TO_REPORT, "en");
        let offer = card("Legs check", false);
        // The scaffolding is taken out of the reply after the card stage,
        // and what is left is the sentence alone: a card drawn here would
        // make that silent firing a post.
        let said =
            format!("{nothing}\n\n<tool_call>\n{{\"name\":\"get_activities\"}}\n</tool_call>");
        let mut reply = said.clone();
        assert!(
            offer.draw(&strings, POST, &mut reply).is_none() && !offer.was_drawn(),
            "bug: a reply that reports nothing once its scaffolding is stripped drew a card"
        );
        assert_eq!(reply, said, "bug: a silent reply was changed");
        assert!(
            reports_nothing(
                &strings,
                "en",
                &tool_execution::strip_simulation_artifacts(&reply)
            ),
            "test setup bug: the reply as stored is not the sentence alone"
        );
    }

    #[test]
    fn a_card_whose_paragraph_left_the_reply_no_longer_counts_as_drawn() {
        let strings = worded();
        let offer = card("Legs check", false);
        let mut reply = "Your legs carried 310 TSS this week.".to_owned();
        let (buttons, text) = offer
            .draw(&strings, POST, &mut reply)
            .expect("bug: a post that says something drew no card");
        let offers = |closing_text: &str| ModelOffers {
            quick_replies: Vec::new(),
            routine_card: Some(buttons.clone()),
            closing_text: Some(closing_text.to_owned()),
        };
        // Still worded: the card stays, and it was shown.
        let kept = offers(&text).worded_in(&reply, Some(&offer));
        assert!(
            kept.routine_card.is_some() && offer.was_drawn(),
            "bug: a card whose paragraph is in the stored reply lost its buttons, or is not counted as shown"
        );
        // The reply was replaced after the card stage: no buttons, and the
        // card is one nobody was shown, so the week is given back.
        let lost = offers(&text).worded_in("Sorry, I can't share that.", Some(&offer));
        assert!(
            lost.routine_card.is_none() && !offer.was_drawn(),
            "bug: a card whose paragraph left the reply kept its buttons, or still counts as shown"
        );
    }

    #[test]
    fn a_turn_its_user_sent_never_takes_a_closing_card() {
        let strings = worded();
        let offer = card("Legs check", false);
        let refused = [
            DrawnOn {
                composed_by_platform: false,
                ..POST
            },
            DrawnOn {
                draws_buttons: false,
                ..POST
            },
        ];
        for turn in refused {
            let mut reply = "Here is your week.".to_owned();
            assert!(
                offer.draw(&strings, turn, &mut reply).is_none(),
                "bug: a card was drawn on {turn:?}"
            );
            assert_eq!(reply, "Here is your week.", "bug: the reply was changed");
        }
        assert!(
            !offer.was_drawn(),
            "bug: a card nobody drew counts as shown"
        );
    }

    #[test]
    fn a_card_with_a_label_that_has_no_words_is_not_drawn() {
        let strings = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            strings.update(
                KEY_ROUTINES_CHANGE_CARD_DELETE,
                locale,
                String::new(),
                String::new(),
            );
        }
        assert!(
            card("Legs check", false).words(&strings, "en").is_none(),
            "bug: a card whose Delete button has no words was drawn"
        );
    }

    #[test]
    fn a_row_of_another_kind_is_no_change_card() {
        let offer = ParkedOffer {
            routine_id: Uuid::from_u128(7),
            title: "Legs check".to_owned(),
        };
        let mut action = PendingAgentDraft {
            id: "t".repeat(32),
            tenant_id: String::new(),
            user_id: String::new(),
            tool_name: ROUTINE_CHANGE_OFFER_ACTION.to_owned(),
            arguments: serde_json::to_value(&offer).expect("bug: an offer does not serialize"),
            deny_reason: PARK_REASON.to_owned(),
        };
        assert_eq!(
            parked(&action),
            Some(offer),
            "bug: a parked change card does not read back as it was parked"
        );
        action.tool_name = "routine.draft".to_owned();
        assert_eq!(
            parked(&action),
            None,
            "bug: a routine draft was read as a change card"
        );
    }
}
