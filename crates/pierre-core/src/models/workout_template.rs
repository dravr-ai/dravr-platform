// ABOUTME: Endurance calendar-ledger shapes — the planned session a provider write sees, its keys, and the prescribed_workouts row
// ABOUTME: The workout template itself is the dravr-cageux periodization kernel's; this file renders it onto the calendar
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use crate::transport::TransportPolicy;
use dravr_cageux::periodization::{WorkoutStep, WorkoutTemplate};
use dravr_tronc::dates::{CivilDate, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{PlannedWorkout, SportType};

/// What kind of calendar entry a [`PlannedSession`] becomes on the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannedSessionKind {
    /// A training session on one date.
    Workout,
    /// A note pinned to a whole calendar week (a plan week's focus).
    WeekNote,
}

/// One calendar entry as a provider write sees it.
///
/// Both write paths converge here: a prescription renders its
/// [`WorkoutTemplate`] into one, and a plan push renders each planned day into
/// one. A provider turns it into its own event shape — Intervals.icu into a
/// `WORKOUT` event whose description carries the step DSL, a structured-workout
/// API into its own JSON — so the reconciler that diffs sessions never learns
/// a provider's vocabulary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedSession {
    /// Dravr's key for this entry on the provider (`dravr:rx:{prescription}`
    /// or `dravr:plan:{user}:{date}:{ordinal}`). Stable across re-pushes, so
    /// the provider-side `external_id` and the ledger agree on identity.
    pub external_id: String,
    /// Workout or week note.
    pub kind: PlannedSessionKind,
    /// Civil date of the entry (a week note's is the week's first day).
    pub date: CivilDate,
    /// Sport the entry is for; carried but unused for a week note.
    pub sport: SportType,
    /// Title shown on the calendar.
    pub name: String,
    /// Planned duration, when the entry has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    /// Agent prose, verbatim — what the athlete reads on the entry.
    pub notes: String,
    /// Structured steps when Dravr has structure; empty means a timed entry
    /// carrying only the prose.
    #[serde(default)]
    pub steps: Vec<WorkoutStep>,
    /// Whether a calendar that shows this title appends Dravr's credit to it
    /// (`" · Dravr"`, carnet#2019): set for a workout when the athlete's
    /// preference and its feature flag are both on and the calendar shows
    /// session titles. Left out of the JSON when false, so an entry written
    /// without the credit hashes as it did before the field existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub credit_dravr: bool,
}

impl PlannedSession {
    /// Render a prescription's template as the calendar entry for `date`.
    #[must_use]
    pub fn from_template(template: &WorkoutTemplate, date: CivilDate, external_id: String) -> Self {
        Self {
            external_id,
            kind: PlannedSessionKind::Workout,
            date,
            sport: template.sport.clone(),
            name: template.name.clone(),
            duration_seconds: Some(template.duration_minutes.saturating_mul(60)),
            notes: String::new(),
            steps: template.structure.clone(),
            credit_dravr: false,
        }
    }

    /// Content hash of the entry, so a re-push can tell an unchanged entry
    /// from a changed one without a provider round trip. The JSON form is the
    /// canonical one (struct field order is fixed), hashed with SHA-256.
    ///
    /// # Errors
    ///
    /// Returns the serialization error when the session cannot be encoded —
    /// which no well-formed session produces.
    pub fn payload_hash(&self) -> Result<String, serde_json::Error> {
        let bytes = serde_json::to_vec(self)?;
        let digest = Sha256::digest(&bytes);
        Ok(format!("{digest:x}"))
    }
}

/// Dravr's `external_id` keys for provider calendar entries.
///
/// A key names the calendar *slot*, not the row that filled it: a plan day's
/// key is (athlete, date, ordinal), so plan and week ids — which change on
/// every supersession — never churn the calendar, and a re-push updates the
/// same entry. A prescription's key is its own ledger id, because two
/// prescriptions on one date are two entries by design.
#[derive(Debug)]
pub struct CalendarKey;

impl CalendarKey {
    /// Root every key Dravr writes starts with, plan and prescription alike.
    const ROOT: &'static str = "dravr:";
    /// Prefix shared by every plan-derived key.
    pub const PLAN_PREFIX: &'static str = "dravr:plan:";
    /// Prefix of every single-prescription key.
    pub const PRESCRIPTION_PREFIX: &'static str = "dravr:rx:";
    /// Prefix of the key on an activity Dravr wrote to record a planned
    /// session as done ([`CompletedSession::record_key`]). It keys an
    /// activity, never a calendar entry.
    pub const DONE_PREFIX: &'static str = "dravr:done:";

    /// Whether `external_id` is one of Dravr's own keys: an entry Dravr
    /// pushed, as opposed to one the athlete, a human coach or another
    /// platform put on the calendar.
    #[must_use]
    pub fn is_dravr_key(external_id: &str) -> bool {
        external_id.starts_with(Self::ROOT)
    }

    /// Key of a single prescription.
    #[must_use]
    pub fn prescription(prescription_id: Uuid) -> String {
        format!("{}{prescription_id}", Self::PRESCRIPTION_PREFIX)
    }

    /// Prefix of every plan-derived key for one athlete — what a reconcile
    /// matches against when it adopts an entry the ledger lost track of.
    #[must_use]
    pub fn plan_prefix(user_id: Uuid) -> String {
        format!("{}{user_id}:", Self::PLAN_PREFIX)
    }

    /// Key of the `ordinal`-th session on `date` of an athlete's plan.
    #[must_use]
    pub fn plan_day(user_id: Uuid, date: CivilDate, ordinal: usize) -> String {
        format!("{}{}:{ordinal}", Self::plan_prefix(user_id), date)
    }

    /// Key of the week-level note of the plan week starting `week_start`.
    #[must_use]
    pub fn plan_week_note(user_id: Uuid, week_start: CivilDate) -> String {
        format!("{}week:{}", Self::plan_prefix(user_id), week_start)
    }
}

/// A calendar event as the provider reports it back — the identity and
/// freshness a reconcile needs, nothing more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarEventRef {
    /// The provider's own id for the event.
    pub provider_event_id: String,
    /// The `external_id` the event carries, when its writer set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// Civil date of the event.
    pub date: CivilDate,
    /// When the provider last saw the event change, when it reports that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
}

/// An event Dravr pushed to a calendar that pairs its events with
/// activities, and whether it paired one (carnet#1792).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushedEventPairing {
    /// The key Dravr pushed the event under ([`CalendarKey`]).
    pub external_id: String,
    /// Civil date of the event.
    pub date: CivilDate,
    /// The activity the calendar paired with it, when it paired one.
    pub completed_activity_id: Option<String>,
}

/// A planned calendar as the missed-session check reads it: the sessions
/// others planned there, and the pairing of the events Dravr pushed.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedCalendar {
    /// The workouts the calendar plans, Dravr's own pushes left out, each
    /// naming the activity that completed it.
    pub planned: Vec<PlannedWorkout>,
    /// The events Dravr pushed there with their pairing; `None` when the
    /// calendar does not say whether a pushed event was done.
    pub pushed: Option<Vec<PushedEventPairing>>,
}

/// Where a session saved to an account's own workout library landed.
///
/// A library keeps no key of Dravr's (Intervals.icu's library workouts carry
/// no `external_id`), so a save matches what is already there by name and
/// content: an identical workout in the folder is reported, never written a
/// second time, and a different workout of the same name is left as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryWorkoutRef {
    /// The provider's own id for the library workout.
    pub workout_id: String,
    /// The provider's own id for the folder holding it.
    pub folder_id: String,
    /// The folder's name, as the library spells it.
    pub folder: String,
    /// The folder did not exist and the save created it.
    pub folder_created: bool,
    /// The folder already held this workout, name and content alike, so
    /// nothing was written.
    pub already_saved: bool,
}

/// A planned session recorded as done, as a provider write sees it
/// (carnet#2013).
///
/// Only what a person stated: the planned session it completes, its day and
/// sport, how long and how hard, and what was done. Never a figure read from
/// another provider: Strava API Policy §5.16 bars passing Strava data on to a
/// third party, and the provider written to is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedSession {
    /// The provider's id for the planned session this completes.
    pub planned_event_id: String,
    /// The athlete's calendar day it was done on: the planned session's day.
    pub date: CivilDate,
    /// The planned session's sport.
    pub sport: SportType,
    /// The activity's name: the planned session's title.
    pub name: String,
    /// How long it lasted, as stated, or the planned duration.
    pub duration_seconds: u32,
    /// The athlete's perceived exertion, 1 to 10, when stated.
    pub rpe: Option<u8>,
    /// What was done, as the coach or athlete wrote it.
    pub description: Option<String>,
}

impl CompletedSession {
    /// The key Dravr writes on the activity that records this session: the
    /// same session recorded again updates that activity instead of adding a
    /// second one.
    #[must_use]
    pub fn record_key(&self) -> String {
        format!(
            "{}{}",
            CalendarKey::DONE_PREFIX,
            self.planned_event_id.trim()
        )
    }
}

/// Which write path produced a calendar ledger row.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CalendarEventSource {
    /// A single session written by `prescribe_workout`.
    #[default]
    Prescription,
    /// One planned day of the athlete's active training plan.
    PlanDay,
    /// The week-level note of a plan week (its focus and adjustment reason).
    PlanWeekNote,
}

impl CalendarEventSource {
    /// Stable string identifier — byte-for-byte what serde emits, and the
    /// `source` column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prescription => "prescription",
            Self::PlanDay => "plan_day",
            Self::PlanWeekNote => "plan_week_note",
        }
    }

    /// Parse a `source` column value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "prescription" => Some(Self::Prescription),
            "plan_day" => Some(Self::PlanDay),
            "plan_week_note" => Some(Self::PlanWeekNote),
            _ => None,
        }
    }

    /// Whether this row was rendered from the athlete's training plan.
    #[must_use]
    pub const fn is_plan(self) -> bool {
        matches!(self, Self::PlanDay | Self::PlanWeekNote)
    }
}

/// Ledger row for one calendar entry Dravr wrote to a provider.
///
/// Every provider write — a single prescription or one entry of a plan push —
/// leaves exactly one row per attempt, so the ledger can answer "what is on
/// the athlete's calendar because of Dravr, and which provider event is it?"
/// A row is never edited into a different entry: a re-push of the same key
/// writes a new `pushed` row pointing back at the old one via `replaces_id`
/// and moves the old one to `replaced`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrescribedWorkout {
    /// Ledger row id.
    pub id: Uuid,
    /// Tenant scope.
    pub tenant_id: Uuid,
    /// Athlete the entry was written for.
    pub user_id: Uuid,
    /// Optional agent id that triggered the write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Slug of the template a prescription pushed; `None` for a plan entry,
    /// which has no template behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_slug: Option<String>,
    /// Sport label.
    pub sport: SportType,
    /// Calendar date the entry is scheduled for.
    pub prescribed_for_date: CivilDate,
    /// Provider the entry was written to (e.g. `intervals_icu`).
    pub provider: String,
    /// Provider-side event id when known (returned by the push call).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_event_id: Option<String>,
    /// Dravr's key for the event on the provider — see
    /// [`PlannedSession::external_id`]. `None` only on rows written before
    /// the ledger carried keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// Which write path produced this row.
    #[serde(default)]
    pub source: CalendarEventSource,
    /// The plan week the entry was rendered from, for plan sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_week_id: Option<String>,
    /// The row this one superseded on the provider — same calendar entry,
    /// new content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_id: Option<Uuid>,
    /// [`PlannedSession::payload_hash`] of what was pushed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_hash: Option<String>,
    /// JSON payload that was pushed (kept for debugging + replay).
    pub payload_json: String,
    /// Outcome: [`Self::STATUS_PUSHED`] while the entry is live on the
    /// provider, [`Self::STATUS_FAILED`] when the provider refused,
    /// [`Self::STATUS_REPLACED`] once a newer row took over the same entry,
    /// [`Self::STATUS_WITHDRAWN`] once the entry was deleted from the provider.
    pub status: String,
    /// Timestamp when the row was recorded.
    #[serde(default = "Timestamp::now")]
    pub created_at: Timestamp,
    /// Timestamp of the last status change.
    #[serde(default = "Timestamp::now")]
    pub updated_at: Timestamp,
    /// Where this entry may be served (carnet#769): first-party-only when the
    /// plan or turn it was written from was. Rows written before the stamp
    /// read as unstamped.
    #[serde(default, skip_serializing)]
    pub transport_policy: TransportPolicy,
}

impl PrescribedWorkout {
    /// The entry is live on the provider and `provider_event_id` names it.
    pub const STATUS_PUSHED: &'static str = "pushed";
    /// The provider refused the write; no event exists.
    pub const STATUS_FAILED: &'static str = "failed";
    /// A newer row now owns the same calendar entry.
    pub const STATUS_REPLACED: &'static str = "replaced";
    /// The entry was deleted from the provider.
    pub const STATUS_WITHDRAWN: &'static str = "withdrawn";

    /// Whether the row's entry is live on the provider.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.status == Self::STATUS_PUSHED
    }
}

#[cfg(test)]
mod tests {
    use super::{CalendarKey, PlannedSession, PlannedSessionKind};
    use crate::models::SportType;
    use dravr_tronc::dates::{CivilDate, Timestamp};
    use uuid::Uuid;

    fn workout(credit_dravr: bool) -> PlannedSession {
        PlannedSession {
            external_id: "dravr:rx:k".to_owned(),
            kind: PlannedSessionKind::Workout,
            date: CivilDate::from_ymd(2026, 12, 7).ok().unwrap_or_default(),
            sport: SportType::Ride,
            name: "Endurance 2h Z2".to_owned(),
            duration_seconds: Some(7200),
            notes: String::new(),
            steps: Vec::new(),
            credit_dravr,
        }
    }

    #[test]
    fn an_uncredited_entry_serializes_as_it_did_before_the_credit_existed(
    ) -> Result<(), serde_json::Error> {
        let json = serde_json::to_value(workout(false))?;
        assert!(
            json.get("credit_dravr").is_none(),
            "an uncredited entry's JSON, and so its hash, must not move: {json}"
        );
        let old: PlannedSession = serde_json::from_value(json)?;
        assert!(
            !old.credit_dravr,
            "a payload stored before the field reads as uncredited"
        );
        Ok(())
    }

    #[test]
    fn crediting_an_entry_changes_its_hash() -> Result<(), serde_json::Error> {
        assert_ne!(
            workout(false).payload_hash()?,
            workout(true).payload_hash()?,
            "turning the credit on or off must reach the calendar on the next push"
        );
        Ok(())
    }

    #[test]
    fn every_key_dravr_writes_is_told_apart_from_anyone_elses() {
        let athlete = Uuid::new_v4();
        let day = Timestamp::now().utc_date();
        for ours in [
            CalendarKey::prescription(Uuid::new_v4()),
            CalendarKey::plan_day(athlete, day, 0),
            CalendarKey::plan_week_note(athlete, day),
        ] {
            assert!(CalendarKey::is_dravr_key(&ours), "{ours}");
        }
        for theirs in ["", "dravr", "DRAVR:plan:x", "tp:dravr:plan:x", "12345"] {
            assert!(!CalendarKey::is_dravr_key(theirs), "{theirs}");
        }
    }
}
