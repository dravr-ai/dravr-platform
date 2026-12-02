// ABOUTME: Decodes one routines row into the routine this binary reads, or names the column it stopped at
// ABOUTME: A row of a kind, scope or trigger a newer binary wrote is left out with a warning, never fatal to the tenant's read

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Row decoding for [`super::RoutineRepository`] (ADR-036, carnet#1795).
//!
//! Both backends read a row into [`RoutineColumns`] with their own uuid codec
//! and hand it here, so what counts as a routine is decided once.

use std::fmt;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    BriefSettings, CustomRoutine, CustomSettings, Routine, RoutineKind, RoutineScope, RoutineState,
    RoutineTrigger, Schedule, TenantId, TriggerKind, Weekdays,
};
use tracing::warn;
use uuid::Uuid;

/// One routine row, decoded column by column by the backend that read it.
#[derive(Debug)]
pub(crate) struct RoutineColumns {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub owner_user_id: Uuid,
    pub kind: String,
    pub scope: String,
    pub scope_ref: Option<String>,
    pub trigger_kind: String,
    pub days_mask: i64,
    pub local_hour: i64,
    pub prompt: Option<String>,
    pub state_label: String,
    pub next_slot_ms: Option<i64>,
    pub next_fire_ms: Option<i64>,
    pub deferrals: i64,
    pub last_fired_at_ms: Option<i64>,
    pub settings: Option<String>,
}

/// What a routine row decodes to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DecodedRoutine {
    /// A routine this binary reads. Boxed: a routine dwarfs the other
    /// variant.
    Known(Box<Routine>),
    /// A row this binary cannot read as a routine: its kind, scope or trigger
    /// is one a newer binary wrote, or it is a routine built with the agent
    /// whose instruction, title or subject is missing or unreadable.
    Unknown(UnknownRoutine),
}

/// A routine row this binary cannot read, and the stored value it stopped at.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnknownRoutine {
    /// The routine's id.
    pub id: Uuid,
    /// The owner's tenant.
    pub tenant_id: Uuid,
    /// The column holding the value: `kind`, `scope`, `trigger_kind`, or a
    /// custom routine's `prompt`, `settings` or `scope_ref`.
    pub column: &'static str,
    /// The stored spelling this binary does not know; for a custom routine's
    /// instruction or settings, only whether the column was `missing` or
    /// `unreadable`, never its text.
    pub value: String,
}

impl DecodedRoutine {
    /// The routine, or `None` with a warning for a row this binary does not
    /// know.
    pub(crate) fn known(self) -> Option<Routine> {
        match self {
            Self::Known(routine) => Some(*routine),
            Self::Unknown(unknown) => {
                warn!(
                    routine_id = %unknown.id,
                    tenant_id = %unknown.tenant_id,
                    column = unknown.column,
                    value = %unknown.value,
                    "Routines: a row this binary does not know was left out of the read"
                );
                None
            }
        }
    }
}

impl RoutineColumns {
    /// The routine the columns describe, or the row as
    /// [`DecodedRoutine::Unknown`] when its kind, scope or trigger is a
    /// spelling this binary does not know. Those three are read before
    /// anything else: the other columns of a row a newer binary wrote mean
    /// what that binary says, so nothing here judges them.
    ///
    /// A routine built with the agent with no instruction, unreadable
    /// settings (an activity filter no person could ask for included), or an
    /// athlete scope naming no athlete is `Unknown` too: one such row is left
    /// out, never fatal to its tenant's read. So is a row whose kind does not
    /// fire on its trigger: a check-in an activity fires, a landing reaction
    /// on a schedule. So is a group scope on any kind but a group's digest, a
    /// group's digest on any other scope, and one naming no group.
    ///
    /// # Errors
    ///
    /// A database error naming the column when a known routine's state, days,
    /// hour or a built-in's settings is not readable, or a timestamp is out
    /// of range.
    pub(crate) fn into_routine(self) -> AppResult<DecodedRoutine> {
        let bad = |column: &str, value: &dyn fmt::Debug| {
            AppError::database(format!("routines.{column} {value:?} is not readable"))
        };
        let (id, tenant_id) = (self.id, self.tenant_id);
        let unknown = |column: &'static str, value: String| {
            Ok(DecodedRoutine::Unknown(UnknownRoutine {
                id,
                tenant_id,
                column,
                value,
            }))
        };
        let Some(kind) = RoutineKind::parse(&self.kind) else {
            return unknown("kind", self.kind);
        };
        let Some(scope) = RoutineScope::parse(&self.scope) else {
            return unknown("scope", self.scope);
        };
        // A group's digest is the one routine this binary runs for a group,
        // and it runs for nothing else.
        if (kind == RoutineKind::GroupDigest) != (scope == RoutineScope::Group) {
            return unknown("scope", self.scope);
        }
        // A kind fires on one trigger, except a routine built with the agent,
        // which is created on either.
        let fires_on = TriggerKind::parse(&self.trigger_kind).filter(|trigger| {
            matches!(
                (kind, trigger),
                (RoutineKind::Custom, _)
                    | (
                        RoutineKind::CheckIn
                            | RoutineKind::MorningBrief
                            | RoutineKind::BaselineNudge
                            | RoutineKind::GroupDigest
                            | RoutineKind::CommitmentVerdict,
                        TriggerKind::Schedule
                    )
                    | (RoutineKind::ActivityLanded, TriggerKind::ActivityLanded)
            )
        });
        let Some(fires_on) = fires_on else {
            return unknown("trigger_kind", self.trigger_kind);
        };
        let state = RoutineState::parse(&self.state_label)
            .ok_or_else(|| bad("state", &self.state_label))?;
        let schedule = match fires_on {
            TriggerKind::Schedule => {
                let days = u8::try_from(self.days_mask)
                    .ok()
                    .and_then(Weekdays::from_bits)
                    .ok_or_else(|| bad("days_mask", &self.days_mask))?;
                let hour = u32::try_from(self.local_hour)
                    .map_err(|_| bad("local_hour", &self.local_hour))?;
                // A schedule with no day is a paused check-in's: no trigger to read.
                Schedule::try_new(days, hour)
            }
            // The days and hour of a routine an activity fires mean nothing.
            TriggerKind::ActivityLanded => None,
        };
        let at = |column: &str, ms: Option<i64>| {
            ms.map(|ms| Timestamp::from_epoch_millis(ms).map_err(|_| bad(column, &ms)))
                .transpose()
        };
        let (subject, group) = match (scope, self.scope_ref.as_deref().map(Uuid::parse_str)) {
            (RoutineScope::Athlete, Some(Ok(athlete))) => (Some(athlete), None),
            (RoutineScope::Group, Some(Ok(group))) => (None, Some(group)),
            (RoutineScope::Athlete | RoutineScope::Group, _) => {
                return unknown("scope_ref", self.scope_ref.unwrap_or_default())
            }
            (RoutineScope::Me | RoutineScope::Roster, _) => (None, None),
        };
        let (custom, brief, filter) = if kind == RoutineKind::Custom {
            let Some(instruction) = self.prompt.filter(|prompt| !prompt.trim().is_empty()) else {
                return unknown("prompt", "missing".to_owned());
            };
            let Some(settings) = self.settings.as_deref() else {
                return unknown("settings", "missing".to_owned());
            };
            let Ok(settings) = serde_json::from_str::<CustomSettings>(settings) else {
                return unknown("settings", "unreadable".to_owned());
            };
            let custom = CustomRoutine {
                instruction,
                title: settings.title,
                asks: settings.asks,
                push: settings.push,
                review: settings.review,
            };
            (Some(custom), BriefSettings::default(), settings.on)
        } else {
            let brief = self
                .settings
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| bad("settings", &self.settings))?
                .unwrap_or_default();
            (None, brief, None)
        };
        let trigger = match fires_on {
            TriggerKind::Schedule => schedule.map(RoutineTrigger::Schedule),
            // A built-in reaction, or a custom row with no filter stored,
            // fires on every landed activity.
            TriggerKind::ActivityLanded => {
                Some(RoutineTrigger::ActivityLanded(filter.unwrap_or_default()))
            }
        };
        Ok(DecodedRoutine::Known(Box::new(Routine {
            id,
            tenant_id: TenantId::from_uuid(tenant_id),
            owner_user_id: self.owner_user_id,
            kind,
            scope,
            trigger,
            state,
            next_slot: at("next_slot_ms", self.next_slot_ms)?,
            next_fire: at("next_fire_ms", self.next_fire_ms)?,
            deferrals: u32::try_from(self.deferrals)
                .map_err(|_| bad("deferrals", &self.deferrals))?,
            last_fired_at: at("last_fired_at_ms", self.last_fired_at_ms)?,
            brief,
            subject,
            group,
            custom,
        })))
    }
}

#[cfg(test)]
mod tests {
    use pierre_core::models::{ActivityFilter, Review, SportFamily};

    use super::*;

    /// An active daily check-in at 08:00, as its columns are stored.
    fn check_in_columns() -> RoutineColumns {
        RoutineColumns {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            owner_user_id: Uuid::new_v4(),
            kind: "check_in".to_owned(),
            scope: "me".to_owned(),
            scope_ref: None,
            trigger_kind: "schedule".to_owned(),
            days_mask: 127,
            local_hour: 8,
            prompt: None,
            state_label: "active".to_owned(),
            next_slot_ms: None,
            next_fire_ms: None,
            deferrals: 0,
            last_fired_at_ms: None,
            settings: None,
        }
    }

    #[test]
    fn a_known_row_decodes_to_its_routine() {
        let decoded = check_in_columns().into_routine().unwrap();
        let DecodedRoutine::Known(routine) = decoded else {
            panic!("bug: a check-in row this binary wrote decoded as unknown: {decoded:?}");
        };
        assert_eq!(
            routine.kind,
            RoutineKind::CheckIn,
            "bug: a check-in row reads back as another kind"
        );
        assert!(
            routine.schedule().is_some(),
            "bug: a daily 08:00 check-in reads back with no schedule"
        );
    }

    #[test]
    fn a_nudge_row_reads_back_with_its_hour() {
        let columns = RoutineColumns {
            kind: "baseline_nudge".to_owned(),
            local_hour: 7,
            ..check_in_columns()
        };
        let DecodedRoutine::Known(routine) = columns.into_routine().unwrap() else {
            panic!("bug: an unusual-break row was left out of the read");
        };
        assert_eq!(
            routine.kind,
            RoutineKind::BaselineNudge,
            "bug: an unusual-break row read back as another kind"
        );
        assert_eq!(
            routine
                .schedule()
                .map(|schedule| (schedule.days(), schedule.hour())),
            Some((Weekdays::EVERY_DAY, 7)),
            "bug: an unusual-break row lost the hour its owner chose, or its every-day schedule"
        );
        assert_eq!(
            (routine.custom, routine.subject),
            (None, None),
            "bug: an unusual-break row read back with an instruction or an athlete"
        );
        let on_activity = RoutineColumns {
            kind: "baseline_nudge".to_owned(),
            trigger_kind: "activity_landed".to_owned(),
            ..check_in_columns()
        };
        assert!(
            matches!(
                on_activity.into_routine().unwrap(),
                DecodedRoutine::Unknown(_)
            ),
            "bug: an unusual-break row an activity fires was read as a routine"
        );
    }

    /// A group's Monday 08:00 digest, as its columns are stored.
    fn group_digest_columns(group: Uuid) -> RoutineColumns {
        RoutineColumns {
            kind: "group_digest".to_owned(),
            scope: "group".to_owned(),
            scope_ref: Some(group.to_string()),
            days_mask: 1,
            local_hour: 8,
            ..check_in_columns()
        }
    }

    #[test]
    fn a_groups_digest_row_reads_back_its_group_and_its_monday() {
        let group = Uuid::new_v4();
        let DecodedRoutine::Known(routine) = group_digest_columns(group).into_routine().unwrap()
        else {
            panic!("bug: a group's digest row was left out of the read");
        };
        assert_eq!(
            (routine.kind, routine.scope, routine.group, routine.subject),
            (
                RoutineKind::GroupDigest,
                RoutineScope::Group,
                Some(group),
                None
            ),
            "bug: a group's digest row lost its group, or reads as about an athlete"
        );
        assert_eq!(
            routine
                .schedule()
                .map(|schedule| (schedule.days().bits(), schedule.hour())),
            Some((1, 8)),
            "bug: a group's digest row lost its Monday 08:00"
        );
    }

    #[test]
    fn a_group_row_this_binary_cannot_run_is_left_out_not_fatal() {
        type Set = fn(&mut RoutineColumns);
        let cases: [(&str, &str, Set); 4] = [
            ("no group named", "scope_ref", |columns| {
                columns.scope_ref = None;
            }),
            ("a group id that is not one", "scope_ref", |columns| {
                columns.scope_ref = Some("the-club".to_owned());
            }),
            ("a digest about its owner", "scope", |columns| {
                columns.scope = "me".to_owned();
            }),
            ("a digest an activity fires", "trigger_kind", |columns| {
                columns.trigger_kind = "activity_landed".to_owned();
            }),
        ];
        for (case, column, set) in cases {
            let mut columns = group_digest_columns(Uuid::new_v4());
            set(&mut columns);
            let DecodedRoutine::Unknown(unknown) = columns.into_routine().unwrap() else {
                panic!("bug: {case} was read as a routine this binary runs");
            };
            assert_eq!(
                unknown.column, column,
                "bug: {case} stopped at the wrong column"
            );
        }
        // A routine built with the agent for a group is a later binary's.
        let custom = RoutineColumns {
            kind: "custom".to_owned(),
            prompt: Some("Sum the week up for the group.".to_owned()),
            settings: Some(r#"{"title":"Week"}"#.to_owned()),
            ..group_digest_columns(Uuid::new_v4())
        };
        assert!(
            matches!(custom.into_routine().unwrap(), DecodedRoutine::Unknown(_)),
            "bug: a custom routine scoped to a group was read as one this binary runs"
        );
    }

    #[test]
    fn a_kind_scope_or_trigger_from_a_newer_binary_decodes_as_unknown() {
        type Set = fn(&mut RoutineColumns, String);
        let cases: [(&str, &str, Set); 3] = [
            ("kind", "digest", |columns, value| columns.kind = value),
            ("scope", "group", |columns, value| columns.scope = value),
            ("trigger_kind", "event", |columns, value| {
                columns.trigger_kind = value;
            }),
        ];
        for (column, value, set) in cases {
            let mut columns = check_in_columns();
            // A newer binary's row need not carry an hour this one accepts.
            columns.local_hour = -1;
            set(&mut columns, value.to_owned());
            let (id, tenant_id) = (columns.id, columns.tenant_id);
            assert_eq!(
                columns.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    id,
                    tenant_id,
                    column,
                    value: value.to_owned(),
                }),
                "bug: a row with {column} {value:?} is not reported as unknown by that column"
            );
        }
    }

    /// A daily 08:00 routine built with the agent, as its columns are stored.
    fn custom_columns() -> RoutineColumns {
        RoutineColumns {
            kind: "custom".to_owned(),
            prompt: Some("Ask me how my legs feel this morning.".to_owned()),
            settings: Some(r#"{"title":"Legs check","asks":true}"#.to_owned()),
            ..check_in_columns()
        }
    }

    #[test]
    fn a_custom_row_decodes_to_its_instruction_title_and_flags() {
        let decoded = custom_columns().into_routine().unwrap();
        let DecodedRoutine::Known(routine) = decoded else {
            panic!("bug: a custom row this binary wrote decoded as unknown: {decoded:?}");
        };
        assert_eq!(
            routine.custom,
            Some(CustomRoutine {
                instruction: "Ask me how my legs feel this morning.".to_owned(),
                title: "Legs check".to_owned(),
                asks: true,
                push: true,
                review: Review::default(),
            }),
            "bug: a custom routine does not read back what its row stores"
        );
        assert_eq!(
            routine.brief,
            BriefSettings::default(),
            "bug: a custom routine's settings were read as a brief's"
        );
    }

    #[test]
    fn a_custom_row_with_no_instruction_is_left_out_not_fatal() {
        type Corrupt = fn(&mut RoutineColumns);
        let cases: [(&str, &str, Corrupt); 4] = [
            ("prompt", "missing", |columns| columns.prompt = None),
            ("prompt", "missing", |columns| {
                columns.prompt = Some("  ".to_owned());
            }),
            ("settings", "missing", |columns| columns.settings = None),
            ("settings", "unreadable", |columns| {
                columns.settings = Some("not json".to_owned());
            }),
        ];
        for (column, value, corrupt) in cases {
            let mut columns = custom_columns();
            corrupt(&mut columns);
            let (id, tenant_id) = (columns.id, columns.tenant_id);
            assert_eq!(
                columns.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    id,
                    tenant_id,
                    column,
                    value: value.to_owned(),
                }),
                "bug: a custom row with a {value} {column} is not left out by that column"
            );
        }
    }

    #[test]
    fn an_athlete_scope_reads_its_athlete_and_one_naming_nobody_is_left_out() {
        let athlete = Uuid::new_v4();
        let mut columns = custom_columns();
        "athlete".clone_into(&mut columns.scope);
        columns.scope_ref = Some(athlete.to_string());
        let DecodedRoutine::Known(routine) = columns.into_routine().unwrap() else {
            panic!("bug: a routine about one athlete decoded as unknown");
        };
        assert_eq!(
            routine.subject,
            Some(athlete),
            "bug: an athlete-scoped routine does not name its athlete"
        );
        let mut nobody = custom_columns();
        "athlete".clone_into(&mut nobody.scope);
        assert!(
            matches!(
                nobody.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    column: "scope_ref",
                    ..
                })
            ),
            "bug: an athlete-scoped routine naming nobody was read as a routine"
        );
    }

    #[test]
    fn a_corrupt_known_row_still_fails() {
        type Corrupt = fn(&mut RoutineColumns);
        let cases: [(&str, Corrupt); 5] = [
            ("state", |columns| {
                "archived".clone_into(&mut columns.state_label);
            }),
            ("days_mask", |columns| columns.days_mask = 255),
            ("local_hour", |columns| columns.local_hour = -1),
            ("deferrals", |columns| columns.deferrals = -1),
            ("settings", |columns| {
                columns.settings = Some("not json".to_owned());
            }),
        ];
        for (column, corrupt) in cases {
            let mut columns = check_in_columns();
            corrupt(&mut columns);
            let error = columns
                .into_routine()
                .expect_err("bug: a known row with an unreadable column was tolerated");
            assert!(
                format!("{error:?}").contains(&format!("routines.{column}")),
                "bug: a known row with an unreadable {column} failed on another column: {error:?}"
            );
        }
    }

    /// A routine built with the agent that an activity fires, as its columns
    /// are stored: no day, no hour, its filter in its settings.
    fn event_columns(settings: &str) -> RoutineColumns {
        RoutineColumns {
            trigger_kind: "activity_landed".to_owned(),
            days_mask: 0,
            local_hour: 0,
            settings: Some(settings.to_owned()),
            ..custom_columns()
        }
    }

    #[test]
    fn an_event_row_reads_back_its_filter() {
        let stored = r#"{"title":"Fuelling check","on":{"sport":"cycling","min_minutes":90}}"#;
        let DecodedRoutine::Known(routine) = event_columns(stored).into_routine().unwrap() else {
            panic!("bug: an event routine this binary wrote decoded as unknown");
        };
        assert_eq!(
            routine.trigger,
            Some(RoutineTrigger::ActivityLanded(
                ActivityFilter::try_new(Some(SportFamily::Cycling), Some(90)).unwrap()
            )),
            "bug: an event routine does not read back the filter its row stores"
        );
        assert_eq!(
            routine.schedule(),
            None,
            "bug: a routine an activity fires reads back with a schedule"
        );
        let DecodedRoutine::Known(any) = event_columns(r#"{"title":"After every one","on":{}}"#)
            .into_routine()
            .unwrap()
        else {
            panic!("bug: an event routine with an empty filter decoded as unknown");
        };
        assert_eq!(
            any.trigger,
            Some(RoutineTrigger::ActivityLanded(ActivityFilter::default())),
            "bug: an empty stored filter does not read as every activity"
        );
        let reaction = RoutineColumns {
            kind: "activity_landed".to_owned(),
            trigger_kind: "activity_landed".to_owned(),
            days_mask: 0,
            local_hour: 0,
            ..check_in_columns()
        };
        let DecodedRoutine::Known(reaction) = reaction.into_routine().unwrap() else {
            panic!("bug: the landing reaction's row decoded as unknown");
        };
        assert_eq!(
            (reaction.kind, reaction.trigger, reaction.custom),
            (
                RoutineKind::ActivityLanded,
                Some(RoutineTrigger::ActivityLanded(ActivityFilter::default())),
                None
            ),
            "bug: the landing reaction does not read as fired by every activity"
        );
    }

    #[test]
    fn an_event_row_with_an_unreadable_filter_is_left_out_not_fatal() {
        for stored in [
            r#"{"title":"Fuelling check","on":{"sport":"golf"}}"#,
            r#"{"title":"Fuelling check","on":{"sport":"other"}}"#,
            r#"{"title":"Fuelling check","on":{"min_minutes":5}}"#,
            r#"{"title":"Fuelling check","on":"every ride"}"#,
        ] {
            let columns = event_columns(stored);
            let (id, tenant_id) = (columns.id, columns.tenant_id);
            assert_eq!(
                columns.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    id,
                    tenant_id,
                    column: "settings",
                    value: "unreadable".to_owned(),
                }),
                "bug: an event row whose filter is {stored} was read, or failed its tenant's read"
            );
        }
    }

    #[test]
    fn a_kind_on_a_trigger_it_never_fires_on_is_left_out() {
        type Set = fn(&mut RoutineColumns);
        let cases: [(&str, Set); 2] = [
            ("activity_landed", |columns| {
                "activity_landed".clone_into(&mut columns.trigger_kind);
            }),
            ("schedule", |columns| {
                "activity_landed".clone_into(&mut columns.kind);
            }),
        ];
        for (value, set) in cases {
            let mut columns = check_in_columns();
            set(&mut columns);
            let (id, tenant_id) = (columns.id, columns.tenant_id);
            assert_eq!(
                columns.into_routine().unwrap(),
                DecodedRoutine::Unknown(UnknownRoutine {
                    id,
                    tenant_id,
                    column: "trigger_kind",
                    value: value.to_owned(),
                }),
                "bug: a built-in on the trigger {value:?} it never fires on was read as a routine"
            );
        }
    }
}
