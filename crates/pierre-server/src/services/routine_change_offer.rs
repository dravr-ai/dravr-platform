// ABOUTME: Whether a routine's next post carries the offer to change it: five posts in a row its recipient wrote nothing after
// ABOUTME: Decided at fire time from rows that exist; one offer a week per person, taken before the turn and given back unshown

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Change offers (carnet#1793).
//!
//! When a routine a person built with the agent posted
//! [`UNANSWERED_BEFORE_OFFER`] times in a row and they wrote nothing back,
//! its next post ends on a card: Pause it, Keep it, Delete it
//! ([`pierre_chat_pipeline::hooks::ClosingCard`]). The engine asks [`due`]
//! before the routine's turn and tells [`settle`] how the firing ended.
//!
//! ## What "answered" means
//!
//! A post is answered when its recipient wrote to Dravr after it, within
//! [`ANSWER_WINDOW`], and before that routine posted again: on any surface,
//! in any tenant they belong to. That is all the platform can observe. It
//! cannot tell which message answers which post, so a person who writes
//! every day about other things is never offered a change.
//!
//! Only a post counts. A firing that was withheld, found nothing to report,
//! was held by a gate or skipped is stepped over: it neither breaks the run
//! of five nor adds to it. A coach's routine about an athlete who stopped
//! sharing ends "nothing to report" each time, so it can never draw a card,
//! and the card's timing tells the coach nothing about an athlete.
//!
//! Nothing is stored per firing. The count is read from `routine_runs` and
//! the recipient's own `user` rows when the routine is about to fire.
//!
//! ## Limits
//!
//! - **One offer a week per person**, across all their routines: one claim
//!   in `platform_post_claims` (`routine` / `change_offer`), taken before
//!   the turn and released when no card was shown. It is never marked
//!   posted, so it never counts toward the daily cap.
//! - **Keep is final** for that routine.
//! - **[`MAX_CHANGE_OFFERS`] offers left unanswered** end the offers for
//!   that routine. It keeps firing: Dravr never pauses a routine on its own.
//! - A card waits [`CHANGE_OFFER_DAYS`] days. Left that long it lapsed, and
//!   the next offer needs five more unanswered posts.
//!
//! What its owner answered is kept on the routine
//! ([`pierre_core::models::Review`]); an edit, a pause or a resume restarts
//! the count.

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::hooks::{
    report_change_declined, ClosingCard, CHANGE_OFFER_DAYS, UNANSWERED_BEFORE_OFFER,
};
use pierre_core::errors::AppResult;
use pierre_core::models::{PostPurpose, Review, Routine, RoutineKind, RoutineState, TenantId};
use tracing::{info, warn};

use crate::mcp::resources::ServerContext;

/// How long after a post its recipient's writing still answers it.
pub(crate) const ANSWER_WINDOW: Elapsed = Elapsed::hours(24);

/// How many offers a routine's owner may leave unanswered before Dravr stops
/// offering to change it.
pub(crate) const MAX_CHANGE_OFFERS: u8 = 3;

/// What the week's claim is filed under, beside the routine purpose.
/// Persisted: rows carry it.
const CLAIM_SUBJECT: &str = "change_offer";

/// How long a person is left alone after an offer, and how long its card
/// waits.
const OFFER_QUIET: Elapsed = Elapsed::days(CHANGE_OFFER_DAYS);

/// The offer a firing carries: the week's claim, and the card parked for it.
pub(crate) struct ChangeOffer {
    card: ClosingCard,
    /// The week's claim, released when no card was shown.
    lease: String,
    /// The routine's review as it stood when the offer was found due.
    review: Review,
}

impl ChangeOffer {
    /// The card the routine's post ends on.
    pub(crate) const fn card(&self) -> &ClosingCard {
        &self.card
    }
}

/// The offer `routine`'s firing at `now` carries, if one is due: the week's
/// claim is taken and the card parked.
///
/// A failure to read or write anything here (logged) carries no offer: the
/// routine fires as it always does.
pub(crate) async fn due(
    resources: &ServerContext,
    routine: &Routine,
    now: Timestamp,
) -> Option<ChangeOffer> {
    match find_due(resources, routine, now).await {
        Ok(offer) => offer,
        Err(e) => {
            warn!(error = %e, routine_id = %routine.id, "Change offer: whether one is due could not be read; the routine fires without it");
            None
        }
    }
}

/// [`due`], with its errors.
async fn find_due(
    resources: &ServerContext,
    routine: &Routine,
    now: Timestamp,
) -> AppResult<Option<ChangeOffer>> {
    let Some(mut review) = eligible(routine) else {
        return Ok(None);
    };
    let repos = &resources.common.repos;
    if review.open {
        let waits = review
            .since()
            .is_some_and(|offered| offered >= now - OFFER_QUIET);
        if waits {
            return Ok(None);
        }
        // The last card was left its whole life: reported once, here or on
        // a press of the dead card, whichever comes first.
        review = review.closed();
        repos
            .routines
            .note_review(routine.tenant_id, routine.id, review, now)
            .await?;
        report_change_declined(routine, "lapsed");
        if review.offers >= MAX_CHANGE_OFFERS {
            return Ok(None);
        }
    }
    if !unanswered_run(resources, routine, review, now).await? {
        return Ok(None);
    }
    let claims = &repos.platform_post_claims;
    let Some(lease) = claims
        .claim_platform_post_since(
            routine.tenant_id,
            routine.owner_user_id,
            PostPurpose::Routine.as_str(),
            CLAIM_SUBJECT,
            now - OFFER_QUIET,
            now,
        )
        .await?
    else {
        return Ok(None);
    };
    match ClosingCard::park(repos, routine, now).await {
        Ok(card) => Ok(Some(ChangeOffer {
            card,
            lease,
            review,
        })),
        Err(e) => {
            release(resources, routine, &lease).await;
            Err(e)
        }
    }
}

/// The review of a routine a change may be offered for.
///
/// One its owner built with the agent, active, that they did not ask to
/// keep and were not offered [`MAX_CHANGE_OFFERS`] times already. An offer
/// still waiting is looked at by the caller.
fn eligible(routine: &Routine) -> Option<Review> {
    let custom = routine.custom.as_ref()?;
    let review = custom.review;
    let offered_out = review.offers >= MAX_CHANGE_OFFERS && !review.open;
    (routine.kind == RoutineKind::Custom
        && routine.state == RoutineState::Active
        && !review.keep
        && !offered_out)
        .then_some(review)
}

/// Whether the routine's [`UNANSWERED_BEFORE_OFFER`] latest posts since its
/// review started were each left unanswered.
async fn unanswered_run(
    resources: &ServerContext,
    routine: &Routine,
    review: Review,
    now: Timestamp,
) -> AppResult<bool> {
    let repos = &resources.common.repos;
    let wanted = u32::try_from(UNANSWERED_BEFORE_OFFER).unwrap_or(u32::MAX);
    let posts = repos
        .routine_runs
        .recent_posts(routine.tenant_id, routine.id, review.since(), wanted)
        .await?;
    if posts.len() < UNANSWERED_BEFORE_OFFER {
        return Ok(false);
    }
    // The recipient may write from any tenant they belong to; the routine's
    // own is read first, where nearly everyone writes.
    let mut tenants: Vec<TenantId> = vec![routine.tenant_id];
    for tenant in repos.tenants.list_for_user(routine.owner_user_id).await? {
        if !tenants.contains(&tenant.id) {
            tenants.push(tenant.id);
        }
    }
    // Newest first: each post's window closes at the next post, or a day
    // after it, whichever comes first.
    let mut closes = now;
    for posted in posts {
        let until = closes.min(posted + ANSWER_WINDOW);
        for tenant in &tenants {
            let wrote = repos
                .chat
                .user_wrote_between(*tenant, routine.owner_user_id, posted, until)
                .await?;
            if wrote {
                return Ok(false);
            }
        }
        closes = posted;
    }
    Ok(true)
}

/// The firing `offer` rode ended: record the offer when its post was stored
/// with the card on it, otherwise give the week back and retire the card,
/// since nobody was shown anything.
pub(crate) async fn settle(
    resources: &ServerContext,
    routine: &Routine,
    offer: Option<ChangeOffer>,
    posted: bool,
    now: Timestamp,
) {
    let Some(offer) = offer else {
        return;
    };
    if posted && offer.card.was_drawn() {
        note_offered(resources, routine, offer.review, now).await;
    } else {
        give_back(resources, routine, &offer).await;
    }
}

/// Nobody was shown the card: give the week back and retire it.
async fn give_back(resources: &ServerContext, routine: &Routine, offer: &ChangeOffer) {
    release(resources, routine, &offer.lease).await;
    if let Err(e) = offer.card.retire(&resources.common.repos).await {
        warn!(error = %e, routine_id = %routine.id, "Change offer: a card nobody was shown could not be retired; it expires on its own");
    }
}

/// The post was stored with the card on it: note the offer on the routine,
/// whose review stood at `review`, and report it.
async fn note_offered(
    resources: &ServerContext,
    routine: &Routine,
    review: Review,
    now: Timestamp,
) {
    let noted = resources
        .common
        .repos
        .routines
        .note_review(routine.tenant_id, routine.id, review.offered(now), now)
        .await;
    if let Err(e) = noted {
        warn!(error = %e, routine_id = %routine.id, "Change offer: the offer made could not be noted on its routine; it may be offered again sooner");
    }
    info!(
        target: "notify",
        event = "routine.offered",
        user_id = %routine.owner_user_id,
        tenant_id = %routine.tenant_id,
        cue = "ignored_fires",
        offer = "change",
        scope = routine.scope.as_str(),
        "a routine's post carried the offer to change it"
    );
}

/// Give the week's claim back: no card was shown.
async fn release(resources: &ServerContext, routine: &Routine, lease: &str) {
    let released = resources
        .common
        .repos
        .platform_post_claims
        .release_platform_post(
            routine.tenant_id,
            routine.owner_user_id,
            PostPurpose::Routine.as_str(),
            CLAIM_SUBJECT,
            lease,
        )
        .await;
    if let Err(e) = released {
        warn!(error = %e, routine_id = %routine.id, "Change offer: the week's claim was not released; no offer is made for a week");
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{BriefSettings, CustomRoutine, RoutineScope};
    use uuid::Uuid;

    use super::*;

    /// A routine of `kind` in `state`, carrying a stored instruction and
    /// `review` whatever its kind: the rule must turn a built-in away by its
    /// kind, not because it happens to carry no instruction.
    fn routine(kind: RoutineKind, state: RoutineState, review: Review) -> Routine {
        Routine {
            id: Uuid::new_v4(),
            tenant_id: TenantId::generate(),
            owner_user_id: Uuid::new_v4(),
            kind,
            scope: RoutineScope::Me,
            trigger: None,
            state,
            next_slot: None,
            next_fire: None,
            deferrals: 0,
            last_fired_at: None,
            brief: BriefSettings::default(),
            subject: None,
            group: None,
            custom: Some(CustomRoutine {
                instruction: "Tell me how my HRV moved this week.".to_owned(),
                title: "HRV".to_owned(),
                asks: false,
                push: true,
                review,
            }),
        }
    }

    #[test]
    fn only_an_active_routine_built_with_the_agent_is_offered_a_change() {
        let untouched = Review::default();
        assert_eq!(
            eligible(&routine(
                RoutineKind::Custom,
                RoutineState::Active,
                untouched
            )),
            Some(untouched),
            "bug: an active routine built with the agent is never offered a change"
        );
        for kind in RoutineKind::ALL {
            if kind == RoutineKind::Custom {
                continue;
            }
            assert_eq!(
                eligible(&routine(kind, RoutineState::Active, untouched)),
                None,
                "bug: the built-in {kind:?} routine is offered a change"
            );
        }
        assert_eq!(
            eligible(&routine(
                RoutineKind::Custom,
                RoutineState::Paused,
                untouched
            )),
            None,
            "bug: a paused routine is offered a change"
        );
        let mut plain = routine(RoutineKind::Custom, RoutineState::Active, untouched);
        plain.custom = None;
        assert_eq!(
            eligible(&plain),
            None,
            "bug: a routine with no stored instruction is offered a change"
        );
    }

    #[test]
    fn a_keep_and_three_offers_left_unanswered_end_the_offers() {
        let offered = |offers: u8, open: bool, keep: bool| {
            let review = Review {
                since_ms: Some(1_800_000_000_000),
                open,
                offers,
                keep,
            };
            eligible(&routine(RoutineKind::Custom, RoutineState::Active, review)).is_some()
        };
        assert!(
            !offered(0, false, true) && !offered(1, true, true),
            "bug: a routine its owner asked to keep is looked at for another offer"
        );
        // The third offer still waiting is looked at once more, so that its
        // lapse is reported; once it is closed the offers have ended.
        assert!(
            offered(MAX_CHANGE_OFFERS - 1, false, false) && offered(MAX_CHANGE_OFFERS, true, false),
            "bug: a routine under its three offers, or whose third still waits, is not looked at"
        );
        assert!(
            !offered(MAX_CHANGE_OFFERS, false, false),
            "bug: a fourth offer may be made after three were left unanswered"
        );
    }
}
