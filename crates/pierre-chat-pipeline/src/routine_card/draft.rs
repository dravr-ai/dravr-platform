// ABOUTME: A routine draft as it waits in the pending-action store: the routine it would make, whole and validated
// ABOUTME: Read back only under the name it was parked under, so a draft about an athlete never confirms as one about its owner

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::{
    ActivityFilter, CustomDraft, DraftRefusal, RoutineScope, Schedule, Weekdays,
};
use pierre_database::repositories::{
    is_routine_draft, PendingAgentDraft, ROUTINE_COACH_DRAFT_ACTION, ROUTINE_DRAFT_ACTION,
};
use pierre_services::user_routines::About;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use super::{Cue, Offer};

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
    /// Whom it is about. Left out for its owner, which is also what a draft
    /// parked before scopes reads back as.
    #[serde(default = "about_owner", skip_serializing_if = "is_about_owner")]
    pub scope: RoutineScope,
    /// The athlete it is about, for a routine about one: resolved by the
    /// server from its owner's roster, never an id the model wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<Uuid>,
    /// Why the first card of this exchange was offered.
    pub cue: Cue,
}

const fn about_owner() -> RoutineScope {
    RoutineScope::Me
}

// serde hands `skip_serializing_if` a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_about_owner(scope: &RoutineScope) -> bool {
    *scope == RoutineScope::Me
}

impl ParkedDraft {
    /// The draft `validated` is, about `about`, parked from
    /// `conversation_id`, changing `routine_id` when it names one.
    pub(super) fn of(
        validated: &CustomDraft,
        about: About,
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
            scope: about.scope(),
            subject: about.subject(),
            cue,
        }
    }

    /// Whom it is about; `None` for a draft about one athlete that names
    /// none, which makes no routine.
    pub(crate) const fn about(&self) -> Option<About> {
        match (self.scope, self.subject) {
            (RoutineScope::Me, _) => Some(About::Me),
            (RoutineScope::Roster, _) => Some(About::Roster),
            (RoutineScope::Athlete, Some(athlete)) => Some(About::Athlete(athlete)),
            // Nobody drafts a routine for a group.
            (RoutineScope::Athlete, None) | (RoutineScope::Group, _) => None,
        }
    }

    /// The name it is parked under: its own for a draft about someone else,
    /// so a binary from before coach routines never reads it back as one
    /// about its owner.
    pub(super) const fn action(&self) -> &'static str {
        match self.scope {
            RoutineScope::Me => ROUTINE_DRAFT_ACTION,
            RoutineScope::Athlete | RoutineScope::Roster | RoutineScope::Group => {
                ROUTINE_COACH_DRAFT_ACTION
            }
        }
    }

    pub(super) const fn offer(&self) -> Offer {
        if self.routine_id.is_some() {
            Offer::Change
        } else {
            Offer::Create
        }
    }

    /// The days it fires on; none for a mask no week holds, which the draft
    /// then refuses.
    pub(super) fn weekdays(&self) -> Weekdays {
        Weekdays::from_bits(self.days).unwrap_or(Weekdays::NONE)
    }

    /// The routine it would make, validated again as its owner's settings
    /// validate one: a draft is checked when it is parked and when it is
    /// confirmed.
    pub(super) fn validated(&self) -> Result<CustomDraft, DraftRefusal> {
        self.event.map_or_else(
            || {
                CustomDraft::try_new(
                    self.weekdays(),
                    self.hour,
                    &self.instruction,
                    Some(&self.title),
                    self.scope,
                    self.asks,
                )
            },
            |filter| {
                CustomDraft::try_after_activity(
                    filter,
                    &self.instruction,
                    Some(&self.title),
                    self.scope,
                    self.asks,
                )
            },
        )
    }
}

/// The draft `action` holds; `None` (logged) for a row that is no draft this
/// binary reads, or for a draft parked under the name of the other kind: one
/// about someone else never reads back as one about its owner.
pub(super) fn parked(action: &PendingAgentDraft) -> Option<ParkedDraft> {
    if !is_routine_draft(&action.tool_name) {
        return None;
    }
    match serde_json::from_value::<ParkedDraft>(action.arguments.clone()) {
        Ok(draft) if draft.action() != action.tool_name => {
            warn!(pending_id = %action.id, "a parked routine draft is filed under the name of the other kind; it makes no routine");
            None
        }
        Ok(draft) => Some(draft),
        Err(e) => {
            warn!(error = %e, pending_id = %action.id, "a parked routine draft cannot be read; it makes no routine");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PARK_REASON, TOKEN_LEN};
    use super::*;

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

    #[test]
    fn a_coach_draft_is_parked_under_its_own_action_name() {
        let athlete = Uuid::from_u128(42);
        let about_athlete = ParkedDraft {
            scope: RoutineScope::Athlete,
            subject: Some(athlete),
            ..draft(Weekdays::EVERY_DAY, None, false)
        };
        let about_roster = ParkedDraft {
            scope: RoutineScope::Roster,
            ..draft(Weekdays::EVERY_DAY, None, false)
        };
        let own = draft(Weekdays::EVERY_DAY, None, false);
        assert_eq!(
            (own.action(), about_athlete.action(), about_roster.action()),
            (
                "routine.draft",
                "routine.draft.coach",
                "routine.draft.coach"
            ),
            "bug: a draft about someone else shares the name an older binary reads back"
        );
        assert_eq!(
            (about_athlete.about(), about_roster.about(), own.about()),
            (
                Some(About::Athlete(athlete)),
                Some(About::Roster),
                Some(About::Me)
            ),
            "bug: a parked draft does not say whom it is about"
        );
        let row = |draft: &ParkedDraft, name: &str| PendingAgentDraft {
            id: "t".repeat(TOKEN_LEN),
            tenant_id: String::new(),
            user_id: String::new(),
            tool_name: name.to_owned(),
            arguments: serde_json::to_value(draft).expect("bug: a draft does not serialize"),
            deny_reason: PARK_REASON.to_owned(),
        };
        assert_eq!(
            parked(&row(&about_athlete, ROUTINE_COACH_DRAFT_ACTION)),
            Some(about_athlete.clone()),
            "bug: a coach draft does not read back with its scope and its athlete"
        );
        // Filed under the other kind's name, neither reads back: a draft
        // about an athlete can never be confirmed as one about its owner.
        assert_eq!(
            parked(&row(&about_athlete, ROUTINE_DRAFT_ACTION)),
            None,
            "bug: a draft about an athlete read back under the name of a draft about its owner"
        );
        assert_eq!(
            parked(&row(&own, ROUTINE_COACH_DRAFT_ACTION)),
            None,
            "bug: a draft about its owner read back under the coach name"
        );
        assert_eq!(
            about_athlete.validated().map(|again| again.scope()),
            Ok(RoutineScope::Athlete),
            "bug: a coach draft validates back as a routine about its owner"
        );
        let unnamed = ParkedDraft {
            subject: None,
            ..about_athlete
        };
        assert_eq!(
            unnamed.about(),
            None,
            "bug: a draft about one athlete that names none is about someone"
        );
    }

    #[test]
    fn a_draft_parked_before_scopes_reads_back_as_about_its_owner() {
        let before = serde_json::json!({
            "conversation_id": "c1",
            "days": Weekdays::EVERY_DAY.bits(),
            "hour": 7,
            "instruction": "Ask me how my legs feel.",
            "title": "Legs check",
            "cue": "asked",
        });
        let read: ParkedDraft = serde_json::from_value(before)
            .expect("bug: a draft parked before scopes is unreadable");
        assert_eq!(
            (read.scope, read.subject, read.about()),
            (RoutineScope::Me, None, Some(About::Me)),
            "bug: a draft parked before scopes is about someone other than its owner"
        );
        // And a draft about its owner is still written as it was, so the
        // binary it replaces reads it back.
        let written =
            serde_json::to_value(&read).expect("bug: a draft about its owner does not serialize");
        assert!(
            written.get("scope").is_none() && written.get("subject").is_none(),
            "bug: a draft about its owner is written with a scope: {written}"
        );
    }
}
