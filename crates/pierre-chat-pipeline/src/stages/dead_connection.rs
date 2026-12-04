// ABOUTME: The athlete's dead provider connections, read once when the turn starts
// ABOUTME: What the prompt tells the model about them and the reconnect offer the reply carries both follow it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The turn's dead connections.
//!
//! A tool that fails on a dead connection raises its own reconnect, but a turn
//! that calls none — a plan asked for, a guided walk, a post the platform
//! composed — would answer around it. So the connections are read here,
//! whatever the model does next.

use pierre_core::uuid_utils::parse_uuid;
use pierre_services::provider_refresh::{dead_connections, DeadConnection};
use pierre_tool_runtime::coach_seat::TurnSeat;

use super::auth_recovery::{offers_unasked, AuthRecoveryDeps};
use crate::turn::TurnInput;
use crate::ChatPipelineContext;

/// The turn's athlete's dead connections, and whether the reply may offer to
/// reconnect one.
#[derive(Debug, Default)]
pub(crate) struct TurnConnections {
    dead: Vec<DeadConnection>,
    offers: bool,
}

impl TurnConnections {
    /// Read the connections of the turn's sender, once, when the turn is about
    /// them; a turn about anyone else has none.
    pub(crate) async fn read(ctx: &ChatPipelineContext, input: &TurnInput, seat: TurnSeat) -> Self {
        let Ok(user_id) = parse_uuid(&input.user_id) else {
            return Self::default();
        };
        if !seat.sender_is_subject() {
            return Self::default();
        }
        Self {
            dead: dead_connections(
                &ctx.repos,
                ctx.tool_runtime.provider_registry(),
                user_id,
                input.tool_tenant_id,
            )
            .await,
            offers: offers_unasked(input, seat),
        }
    }

    /// Every dead connection, the last one flagged first.
    pub(crate) fn dead(&self) -> &[DeadConnection] {
        &self.dead
    }

    /// The connection the reply offers to reconnect: the last one flagged,
    /// when the turn may offer one. One offer a turn: the next is owed once
    /// this one is back.
    pub(crate) fn offered(&self) -> Option<&DeadConnection> {
        self.dead.first().filter(|_| self.offers)
    }
}

/// What minting a reconnect offer reads of the pipeline's context.
pub(crate) fn offer_deps(ctx: &ChatPipelineContext) -> AuthRecoveryDeps<'_> {
    AuthRecoveryDeps {
        admin_jwt_secret: &ctx.admin_jwt_secret,
        base_url: &ctx.config.base_url,
        messaging_strings_registry: &ctx.messaging_strings_registry,
        tool_runtime: &ctx.tool_runtime,
        short_links: &ctx.repos.short_links,
    }
}
