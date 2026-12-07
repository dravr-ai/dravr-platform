// ABOUTME: The own writes a chat turn holds back after it read other members: withheld outright, or offered only naming an athlete
// ABOUTME: Two runs of offered_schemas, with and without the turn's reads, so the prompt can name what is held (carnet#2033)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_config::environment::ServerConfig;
use pierre_mcp_schema::ToolSchema;

use super::{offered_schemas, OfferedTo, SwitchedOff};
use crate::coach_seat::{self, TurnSeat};
use crate::read_subject::ATHLETE_ARGUMENT;
use crate::registry::ToolRegistry;

/// The own writes a turn holds back because it read other members
/// (carnet#2033), each list by name and sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeldWrites {
    /// Tools left out of the turn altogether: offered when the topic read no
    /// one, not offered under its reads.
    pub withheld: Vec<String>,
    /// Tools still offered, but with `athlete` now required: they write a
    /// coached athlete the caller names, and no longer the caller's own
    /// account ([`coach_seat::offer_after_member_read`]).
    pub named_only: Vec<String>,
}

impl HeldWrites {
    /// Whether the turn holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.withheld.is_empty() && self.named_only.is_empty()
    }
}

/// What a turn holds back of its own writes because it read other members:
/// [`offered_schemas`] when the topic read no one, against [`offered_schemas`]
/// under the turn's own reads (carnet#2033).
///
/// A withheld tool is in no declaration and in no names index, and a tool
/// that now requires `athlete` reads as one that never wrote the caller's own
/// account, so the model alone cannot tell either from a tool that does not
/// exist: the prompt names them, so the athlete hears why a save is held and
/// how to get it back. A seat where the sender is not the subject withholds
/// these writes itself and holds nothing here.
#[must_use]
pub fn held_after_member_reads(
    registry: &ToolRegistry,
    seat: TurnSeat,
    switched_off: &SwitchedOff,
    to: OfferedTo<'_>,
    deployment: &ServerConfig,
) -> HeldWrites {
    let unread = coach_seat::MemberReads::default();
    if !seat.sender_is_subject() || to.member_reads == unread {
        return HeldWrites::default();
    }
    let offered = offered_schemas(registry, seat, switched_off, to, deployment);
    let read_no_one = OfferedTo {
        member_reads: unread,
        ..to
    };
    let mut held = HeldWrites::default();
    for schema in offered_schemas(registry, seat, switched_off, read_no_one, deployment) {
        match offered.iter().find(|kept| kept.name == schema.name) {
            None => held.withheld.push(schema.name),
            Some(kept) if requires_athlete(kept) && !requires_athlete(&schema) => {
                held.named_only.push(schema.name);
            }
            Some(_) => {}
        }
    }
    held.withheld.sort_unstable();
    held.named_only.sort_unstable();
    held
}

/// Whether `schema` takes a call only when it names an athlete.
fn requires_athlete(schema: &ToolSchema) -> bool {
    schema
        .input_schema
        .required
        .as_ref()
        .is_some_and(|required| required.iter().any(|name| name == ATHLETE_ARGUMENT))
}

// The plan and memory tools the tests offer are built under `tools-memory`.
#[cfg(all(test, feature = "tools-memory"))]
mod tests {
    use std::sync::Arc;

    use pierre_core::models::{EffectiveTool, TenantPlan, ToolCategory, ToolEnablementSource};
    use pierre_core::permissions::scopes::OAuthScope;
    use pierre_core::transport::Transport;

    use super::*;
    use crate::chat_catalogue::TurnReaders;
    use crate::tool_access::CallerRole;

    /// What an in-app turn on `seat` holds of the plan and memory tools after
    /// `reads`, for a caller in `role` with `switched_off` off for them
    /// (carnet#2033).
    fn held_plan_and_memory(
        seat: TurnSeat,
        reads: coach_seat::MemberReads,
        role: CallerRole,
        switched_off: &SwitchedOff,
    ) -> HeldWrites {
        use crate::implementations::memory::create_memory_tools;
        use crate::implementations::training_plans::create_training_plan_tools;

        // The category `register_builtin_tools` gives the plan tools: one a
        // chat turn offers.
        let mut registry = ToolRegistry::new();
        for tool in create_training_plan_tools() {
            registry.register_with_category(Arc::from(tool), "memory");
        }
        for tool in create_memory_tools() {
            registry.register_with_category(Arc::from(tool), "memory");
        }
        held_after_member_reads(
            &registry,
            seat,
            switched_off,
            OfferedTo {
                transport: Some(Transport::WebApp),
                grant: &OAuthScope::self_grant(),
                role,
                readers: TurnReaders::CallerAlone,
                member_reads: reads,
            },
            &ServerConfig::default(),
        )
    }

    /// Held names as the assertions compare them.
    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_topic_that_read_several_members_names_the_own_writes_it_holds() {
        let several = coach_seat::MemberReads {
            beyond_room: true,
            any: true,
            several: true,
        };
        let athlete = CallerRole::default();
        let nothing_off = SwitchedOff::default();
        assert_eq!(
            held_plan_and_memory(TurnSeat::Subject, several, athlete, &nothing_off),
            HeldWrites {
                withheld: names(&["remember_fact", "save_training_plan"]),
                named_only: Vec::new(),
            },
            "bug: the held own writes are not named, so the model reads them as missing"
        );
        assert!(
            held_plan_and_memory(
                TurnSeat::Subject,
                coach_seat::MemberReads::default(),
                athlete,
                &nothing_off
            )
            .is_empty(),
            "bug: a topic that read no one holds a tool"
        );
        assert!(
            held_plan_and_memory(TurnSeat::AthleteThread, several, athlete, &nothing_off)
                .is_empty(),
            "bug: a coach's athlete thread names writes its seat withholds itself"
        );
        // A tool an admin switched off is no more offered in a new topic, so
        // naming it held would send the athlete after a way back that fails.
        let plan_saves_off = SwitchedOff::from_effective(&[EffectiveTool {
            tool_name: "save_training_plan".to_owned(),
            display_name: "save_training_plan".to_owned(),
            description: String::new(),
            category: ToolCategory::Fitness,
            is_enabled: false,
            source: ToolEnablementSource::TenantOverride,
            min_plan: TenantPlan::Starter,
        }]);
        assert_eq!(
            held_plan_and_memory(TurnSeat::Subject, several, athlete, &plan_saves_off).withheld,
            names(&["remember_fact"]),
            "bug: a switched-off tool is named as held, as if a new topic brought it back"
        );
    }

    #[test]
    fn a_coach_who_read_one_athlete_hears_their_own_plan_save_is_held() {
        // One athlete read through the coach's own view: a plan save stays
        // offered, but only naming that athlete, so the coach's own plan is
        // held all the same and is named as such.
        let one_coached = coach_seat::MemberReads {
            beyond_room: false,
            any: true,
            several: false,
        };
        let coach = CallerRole {
            admin: false,
            coach: true,
        };
        assert_eq!(
            held_plan_and_memory(
                TurnSeat::Subject,
                one_coached,
                coach,
                &SwitchedOff::default()
            ),
            HeldWrites {
                withheld: names(&["remember_fact"]),
                named_only: names(&["save_training_plan"]),
            },
            "bug: a save offered only for a named athlete reads as one that writes the coach"
        );
    }
}
