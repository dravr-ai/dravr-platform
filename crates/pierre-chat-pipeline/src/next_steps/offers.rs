// ABOUTME: What a reply offers beyond its prose: the model's quick replies, and the card it ends on
// ABOUTME: A card the platform drew on its own keeps its buttons only while its paragraph is still in the reply

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use tracing::warn;

use crate::routine_card::{ClosingCard, RoutineCard};

/// What the model's reply offered beyond its prose, lifted out of its fences
/// by post-processing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ModelOffers {
    /// The replies the model proposed the athlete might send next, lifted
    /// out of its `dravr-actions` fences (Stage 15.54, carnet#1486). Empty
    /// on a reply the platform withheld or wrote itself.
    pub quick_replies: Vec<String>,
    /// The card of the routine the reply proposes, once its draft is parked
    /// ([`crate::routine_card`], carnet#1793).
    pub routine_card: Option<RoutineCard>,
    /// The paragraph a card the platform drew on its own ends the reply on
    /// (the offer to change a routine); `None` for a card a model's block
    /// earned, and with no card.
    pub closing_text: Option<String>,
}

impl ModelOffers {
    /// These offers for the reply `content` as it is about to be stored: a
    /// card the platform drew on its own is kept only while its paragraph is
    /// still in the reply.
    ///
    /// A stage that rewrote the reply after the card was
    /// drawn took the words with it, and buttons with nothing above them
    /// saying what they do are not shown. `drawn` is the card the turn's
    /// caller handed it, told here that nobody is shown it after all.
    #[must_use]
    pub(crate) fn worded_in(mut self, content: &str, drawn: Option<&ClosingCard>) -> Self {
        let lost = self
            .closing_text
            .as_deref()
            .is_some_and(|text| !content.contains(text));
        if lost {
            warn!("a reply lost its change card's paragraph after it was drawn; the buttons are dropped");
            self.routine_card = None;
            self.closing_text = None;
            if let Some(card) = drawn {
                card.withdraw();
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change_card() -> RoutineCard {
        RoutineCard {
            draft_id: "0123456789abcdef0123456789abcdef".to_owned(),
            confirm: "Pause it".to_owned(),
            not_now: "Keep it".to_owned(),
            third: Some("Delete it".to_owned()),
        }
    }

    #[test]
    fn a_card_whose_paragraph_left_the_reply_loses_its_buttons() {
        let paragraph = "I wrote to you for Legs check 5 times.";
        let offers = || ModelOffers {
            quick_replies: Vec::new(),
            routine_card: Some(change_card()),
            closing_text: Some(paragraph.to_owned()),
        };
        let kept = offers().worded_in(
            &format!("How are the legs?\n\n{paragraph}\n\nSource: Garmin"),
            None,
        );
        assert!(
            kept.routine_card.is_some(),
            "bug: a card whose paragraph is still in the reply lost its buttons"
        );
        let replaced = offers().worded_in("Sorry, I can't share that.", None);
        assert_eq!(
            (replaced.routine_card, replaced.closing_text),
            (None, None),
            "bug: a reply replaced after the card was drawn kept buttons with no words above them"
        );
        // A card a model's block earned carries no paragraph of the
        // platform's to look for: it is left as it is.
        let drafted = ModelOffers {
            closing_text: None,
            ..offers()
        }
        .worded_in("anything", None);
        assert!(
            drafted.routine_card.is_some(),
            "bug: a drafted routine's card was dropped"
        );
    }
}
