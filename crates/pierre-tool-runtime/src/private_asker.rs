// ABOUTME: The seam a chat tool asks a question again through, in its asker's private place (carnet#2048)
// ABOUTME: The server implements it: it claims the question once, writes it into Home or the coach's lane, and runs it there
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use pierre_core::models::TenantId;
use uuid::Uuid;

/// Where a question is asked again (carnet#2048).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivatePlace {
    /// The asker's Home.
    Home,
    /// The coach's thread about the one athlete of the room they asked in,
    /// shown in that room as their private lane.
    Lane,
}

/// A question its asker sent where it could not be answered, to ask again in
/// their private place.
#[derive(Debug, Clone)]
pub struct AskPrivately {
    /// Who asked.
    pub asker: Uuid,
    /// The asker's own tenant, which their private place lives under — never
    /// the conversation's, which in a bound messaging room is the bot's.
    pub asker_tenant: TenantId,
    /// Id of the `user` row the asker sent.
    pub origin_message_id: String,
    /// The conversation it was sent in.
    pub origin_conversation_id: String,
    /// The tenant that conversation's rows live under.
    pub origin_conversation_tenant: TenantId,
    /// Ask it in the coach's lane, not Home: offered only to the coach of a
    /// one-athlete room, about that athlete.
    pub to_lane: bool,
}

/// What asking privately did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateAskOutcome {
    /// The question is asked again in this place.
    Asked(PrivatePlace),
    /// It already was, by an earlier call for the same message: the place
    /// is the one that question is in, whichever this call would have asked
    /// in. Told only while that question is there.
    AlreadyAsked(PrivatePlace),
    /// It was not asked; the reason is for the model, worded for no one but
    /// the asker's own turn.
    Refused(String),
}

/// Asks a question again in its asker's private place. The production
/// `ServerContext` implements it; a build without it answers every call
/// refused, so the tool is never offered there.
#[async_trait]
pub trait PrivateAsker: Send + Sync {
    /// Claim the question once, write it into the private place, and start
    /// its turn there. A repeat writes nothing: it is told where the question
    /// an earlier call wrote is, and refused while there is none.
    async fn ask_privately(&self, request: AskPrivately) -> PrivateAskOutcome;
}
