// ABOUTME: The half of a chat turn's offered set fixed when the turn starts: its seat, the switched-off tools, its held writes
// ABOUTME: Also its support session and its offer of answer_privately; owned, so the declarations and the loopback read one value

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_config::environment::ServerConfig;
use pierre_mcp_schema::ToolSchema;

use super::{offered_schemas, OfferedTo, SwitchedOff};
use crate::clean_room::HeldWrites;
use crate::coach_seat::{self, TurnSeat};
use crate::context::SUPPORT_SESSION;
use crate::implementations::answer_privately::PrivateAskOffer;
use crate::registry::ToolRegistry;

/// What of the set a turn may call its listing offers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Offer {
    /// The whole set.
    #[default]
    Whole,
    /// A clean room's (carnet#2041): its held `write`, and the reads of no
    /// one but the person and the write's target.
    ///
    /// The room never holds anyone else's data: every other write and every
    /// read of others no argument names
    /// ([`coach_seat::reads_beyond_its_subject`]) is left out.
    CleanRoom {
        /// The held write.
        write: String,
    },
}

impl Offer {
    /// Whether this offer admits `tool_name`.
    #[must_use]
    pub(crate) fn admits(&self, registry: &ToolRegistry, tool_name: &str) -> bool {
        match self {
            Self::Whole => true,
            Self::CleanRoom { write } => {
                tool_name == write
                    || (!registry.may_change_data(tool_name)
                        && !coach_seat::reads_beyond_its_subject(registry, tool_name))
            }
        }
    }
}

/// The half of one chat turn's offered set fixed when the turn starts.
///
/// Whose data its tools run against, what an admin switched off for the
/// caller, how it treats a write its reads would hold, what of the set it
/// offers, whether it runs in an admin's support session, and its offer of
/// `answer_privately` (carnet#2048).
///
/// The other half ([`OfferedTo`]: the transport, the grant and role, who reads
/// what the turn writes, what it has read of other members) is read where the
/// set is listed: the turn's declarations read it in the pipeline's task, a
/// loopback session on the host task its agent lists from. Cheap to clone, so
/// a loopback session holds it for as long as its agent lists.
#[derive(Debug, Clone)]
pub struct TurnListing {
    seat: TurnSeat,
    switched_off: SwitchedOff,
    held: HeldWrites,
    offer: Offer,
    support_session: bool,
    private_ask: Option<PrivateAskOffer>,
}

impl TurnListing {
    /// The listing of a turn on `seat`, `switched_off` left out, that holds
    /// the writes its reads would carry ([`HeldWrites::Withheld`]), offers
    /// the whole set, and offers no `answer_privately`.
    ///
    /// Whether the turn runs in an admin's support session is read here, from
    /// the task-local the turn scopes around itself ([`SUPPORT_SESSION`]), as
    /// the turn's executor reads it when it is built: a loopback session's
    /// clone carries it onto the host task, where that scope is gone.
    #[must_use]
    pub fn new(seat: TurnSeat, switched_off: SwitchedOff) -> Self {
        Self {
            seat,
            switched_off,
            held: HeldWrites::Withheld,
            offer: Offer::Whole,
            support_session: SUPPORT_SESSION.try_with(Option::is_some).unwrap_or(false),
            private_ask: None,
        }
    }

    /// This listing, on a turn that treats a held write as `held` says.
    #[must_use]
    pub const fn with_held_writes(mut self, held: HeldWrites) -> Self {
        self.held = held;
        self
    }

    /// This listing, offering what `offer` admits of the set.
    #[must_use]
    pub fn offering(mut self, offer: Offer) -> Self {
        self.offer = offer;
        self
    }

    /// This listing, with the turn's offer of `answer_privately`
    /// ([`PrivateAskOffer::of_turn`], carnet#2048): the tool is listed only
    /// under an offer, and its lane's argument only under the lane's.
    #[must_use]
    pub fn with_private_ask(mut self, offer: Option<PrivateAskOffer>) -> Self {
        self.private_ask = offer;
        self
    }

    /// The turn's offer of `answer_privately`: what the turn's executors are
    /// bound to, so the turn's listing and its calls read one value.
    #[must_use]
    pub const fn private_ask(&self) -> Option<&PrivateAskOffer> {
        self.private_ask.as_ref()
    }

    /// Whether the turn runs in an admin's support session.
    #[must_use]
    pub(crate) const fn support_session(&self) -> bool {
        self.support_session
    }

    /// Whose data the turn's tools run against.
    #[must_use]
    pub(crate) const fn seat(&self) -> TurnSeat {
        self.seat
    }

    /// What an admin switched off for the caller.
    #[must_use]
    pub(crate) const fn switched_off(&self) -> &SwitchedOff {
        &self.switched_off
    }

    /// How the turn treats a write its reads would hold.
    #[must_use]
    pub(crate) const fn held_writes(&self) -> HeldWrites {
        self.held
    }

    /// What of the set the listing offers.
    #[must_use]
    pub(crate) const fn offer(&self) -> &Offer {
        &self.offer
    }

    /// The tools the turn offers `to` its caller ([`offered_schemas`]), in
    /// registry order.
    #[must_use]
    pub fn schemas(
        &self,
        registry: &ToolRegistry,
        to: OfferedTo<'_>,
        deployment: &ServerConfig,
    ) -> Vec<ToolSchema> {
        offered_schemas(registry, self, to, deployment)
    }
}

// The plan and memory tools the tests list are built under `tools-memory`.
#[cfg(all(test, feature = "tools-memory"))]
mod tests {
    use std::sync::Arc;

    use pierre_core::permissions::scopes::OAuthScope;
    use pierre_core::transport::Transport;

    use super::*;
    use crate::chat_catalogue::TurnReaders;
    use crate::coach_seat::MemberReads;
    use crate::implementations::memory::create_memory_tools;
    use crate::implementations::training_plans::create_training_plan_tools;
    use crate::tool_access::CallerRole;

    /// The plan and memory tools, under the category `register_builtin_tools`
    /// gives them: one a chat turn offers.
    fn plan_and_memory_registry() -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        for tool in create_training_plan_tools() {
            registry.register_with_category(Arc::from(tool), "memory");
        }
        for tool in create_memory_tools() {
            registry.register_with_category(Arc::from(tool), "memory");
        }
        registry
    }

    /// An in-app turn whose caller alone reads the reply and who read
    /// `member_reads` of others.
    fn in_app(grant: &[OAuthScope], member_reads: MemberReads) -> OfferedTo<'_> {
        OfferedTo {
            transport: Some(Transport::WebApp),
            grant,
            role: CallerRole::default(),
            readers: TurnReaders::CallerAlone,
            member_reads,
        }
    }

    fn names(schemas: Vec<ToolSchema>) -> Vec<String> {
        schemas.into_iter().map(|schema| schema.name).collect()
    }

    #[test]
    fn the_listing_is_the_set_the_turn_may_call() {
        let registry = plan_and_memory_registry();
        let deployment = ServerConfig::default();
        let grant = OAuthScope::self_grant();
        let listing = TurnListing::new(TurnSeat::Subject, SwitchedOff::default());

        let listed = names(listing.schemas(
            &registry,
            in_app(&grant, MemberReads::default()),
            &deployment,
        ));
        let offered = names(offered_schemas(
            &registry,
            &listing,
            in_app(&grant, MemberReads::default()),
            &deployment,
        ));

        assert!(
            listed.iter().any(|name| name == "save_training_plan"),
            "bug: an in-app turn lists no plan save: {listed:?}"
        );
        assert_eq!(
            listed, offered,
            "bug: the listing differs from the set the turn may call"
        );
    }

    // carnet#2041: a turn with a clean-room writer lists the own writes its
    // reads would hold; one without withholds them as it always did.
    #[test]
    fn a_turn_with_a_writer_lists_the_writes_its_reads_hold() {
        let registry = plan_and_memory_registry();
        let deployment = ServerConfig::default();
        let grant = OAuthScope::self_grant();
        let read_several = MemberReads::every_read();
        let held = TurnListing::new(TurnSeat::Subject, SwitchedOff::default());
        let composed = held.clone().with_held_writes(HeldWrites::Composed);

        let withheld = names(held.schemas(&registry, in_app(&grant, read_several), &deployment));
        let listed = names(composed.schemas(&registry, in_app(&grant, read_several), &deployment));

        for write in ["remember_fact", "save_training_plan"] {
            assert!(
                !withheld.iter().any(|name| name == write),
                "bug: a turn with no writer lists {write} after reading other members"
            );
            assert!(
                listed.iter().any(|name| name == write),
                "bug: a turn with a writer withholds {write}: {listed:?}"
            );
        }
    }

    // carnet#2041: a clean room lists its held write and reads, no other
    // write.
    #[test]
    fn a_clean_room_lists_its_held_write_and_no_other() {
        let registry = plan_and_memory_registry();
        let deployment = ServerConfig::default();
        let grant = OAuthScope::self_grant();
        let listing = TurnListing::new(TurnSeat::Subject, SwitchedOff::default()).offering(
            Offer::CleanRoom {
                write: "remember_fact".to_owned(),
            },
        );

        let listed = names(listing.schemas(
            &registry,
            in_app(&grant, MemberReads::default()),
            &deployment,
        ));

        assert!(
            listed.iter().any(|name| name == "remember_fact"),
            "bug: the clean room does not list its held write: {listed:?}"
        );
        assert!(
            listed.iter().any(|name| name == "get_training_plan"),
            "bug: the clean room does not list the person's own reads: {listed:?}"
        );
        assert!(
            !listed.iter().any(|name| name == "save_training_plan"),
            "bug: the clean room lists a write other than its held one: {listed:?}"
        );
    }
}
