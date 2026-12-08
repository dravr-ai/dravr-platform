// ABOUTME: The half of a chat turn's offered set fixed when the turn starts: its seat and the switched-off tools
// ABOUTME: Owned, so the turn's declarations and the loopback session its agent lists through read the set from one value
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_config::environment::ServerConfig;
use pierre_mcp_schema::ToolSchema;

use super::{offered_schemas, OfferedTo, SwitchedOff};
use crate::coach_seat::TurnSeat;
use crate::registry::ToolRegistry;

/// The half of one chat turn's offered set fixed when the turn starts: whose
/// data its tools run against, and what an admin switched off for the caller.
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
}

impl TurnListing {
    /// The listing of a turn on `seat`, `switched_off` left out.
    #[must_use]
    pub const fn new(seat: TurnSeat, switched_off: SwitchedOff) -> Self {
        Self { seat, switched_off }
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
        offered_schemas(registry, self.seat, &self.switched_off, to, deployment)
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

    /// An in-app turn whose caller alone reads the reply and who read no one.
    fn in_app(grant: &[OAuthScope]) -> OfferedTo<'_> {
        OfferedTo {
            transport: Some(Transport::WebApp),
            grant,
            role: CallerRole::default(),
            readers: TurnReaders::CallerAlone,
            member_reads: MemberReads::default(),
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
        let switched_off = SwitchedOff::default();
        let listing = TurnListing::new(TurnSeat::Subject, switched_off.clone());

        let listed = names(listing.schemas(&registry, in_app(&grant), &deployment));
        let offered = names(offered_schemas(
            &registry,
            TurnSeat::Subject,
            &switched_off,
            in_app(&grant),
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
}
