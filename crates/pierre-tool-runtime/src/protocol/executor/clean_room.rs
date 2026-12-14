// ABOUTME: The dispatch chokepoint's half of the clean-room writer: which writes it holds, and how each is answered
// ABOUTME: A held write waits for its round, is composed inside a loopback call, or is refused once the turn's one is spent

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::future::Future;
use std::pin::Pin;

use futures_util::future::Either;
use pierre_providers::ai_scope;
use serde_json::Value;
use tokio::task;
use tokio::time::Instant;
use uuid::Uuid;

use super::UniversalExecutor;
use crate::clean_room::{
    self, CleanRoomCall, CleanRoomRole, HeldOn, HeldSlot, HeldWrite, HeldWrites, Hold, TurnWriter,
    LOOPBACK_DEADLINE,
};
use crate::coach_seat::{self, TurnSeat};
use crate::context::{SUPPORT_SESSION, TURN_ASK, TURN_DIRECT_MESSAGE, TURN_LOCALE};
use crate::guardian::TurnKey;
use crate::protocol::types::{UniversalRequest, UniversalResponse};
use crate::protocols::ProtocolError;

/// A held write's answer, boxed: the clean room is a whole tool loop.
type Answer<'exec> = Pin<Box<dyn Future<Output = UniversalResponse> + Send + 'exec>>;

impl UniversalExecutor {
    /// Bind the turn's clean-room writer (carnet#2041).
    ///
    /// A write the turn's reads of other members, or a coach's thread about
    /// one athlete, would hold is composed apart from them instead of
    /// refused, and the turn's listing offers it. Bound by a chat turn that
    /// answers a stored question; never inherited by a nested dispatch.
    #[must_use]
    pub fn with_turn_writer(mut self, writer: TurnWriter) -> Self {
        self.clean_room = CleanRoomRole::Writer(writer);
        self
    }

    /// Bind the clean room this executor runs.
    ///
    /// Its held write runs once, onto its target alone, by its deadline, and
    /// its answer is kept for the turn that held it. A clean room holds no
    /// write of its own.
    #[must_use]
    pub fn inside_clean_room(mut self, call: CleanRoomCall) -> Self {
        self.clean_room = CleanRoomRole::Inside(call);
        self
    }

    /// How a write this executor's turn would hold is treated: what a
    /// listing beside the executor offers by, so it offers nothing dispatch
    /// would refuse (carnet#1511 I7).
    #[must_use]
    pub(crate) const fn held_writes(&self) -> HeldWrites {
        self.clean_room.held_writes()
    }

    /// Whether this executor runs a clean room: a tool loop over it runs
    /// under its turn's key and settles none of what the turn left there, and
    /// none of its reads takes a name, on any transport ([`names_matched_for`]).
    ///
    /// [`names_matched_for`]: crate::read_subject::named::names_matched_for
    #[must_use]
    pub(crate) const fn runs_clean_room(&self) -> bool {
        matches!(self.clean_room, CleanRoomRole::Inside(_))
    }

    /// The write `caller`'s call to `tool_name` with `args` is held as, on a
    /// turn with a writer: the coach's own write in their thread about one
    /// athlete, or a write onto the caller's own account that the turn's
    /// reads of other members would refuse. `None` lets the call go on to
    /// the refusals.
    pub(super) fn held_write(
        &self,
        tool_name: &str,
        args: &Value,
        caller: Uuid,
    ) -> Option<HeldWrite> {
        if !matches!(self.clean_room, CleanRoomRole::Writer(_)) {
            return None;
        }
        let registry = self.resources.tool_registry();
        let on = if self.seat == TurnSeat::AthleteThread
            && coach_seat::writes_callers_own_data(registry, tool_name)
        {
            HeldOn::CoachInAthleteThread
        } else if self.seat.sender_is_subject()
            && coach_seat::after_member_read_refusal(
                registry,
                tool_name,
                args,
                self.member_reads(caller),
            )
            .is_some()
        {
            HeldOn::OwnAccount
        } else {
            return None;
        };
        Some(HeldWrite {
            tool_name: tool_name.to_owned(),
            target: caller,
            on,
        })
    }

    /// Answer `held` under the turn of `tenant`: refused once the turn's
    /// clean room is spent, answered pending in a round the in-process loop
    /// settles, else composed now, by [`LOOPBACK_DEADLINE`], under the turn's
    /// scopes this executor carries (a loopback call runs on the tool host's
    /// task, where none is set).
    pub(super) fn answer_held(&self, held: HeldWrite, tenant: Option<Uuid>) -> Answer<'_> {
        let CleanRoomRole::Writer(writer) = &self.clean_room else {
            return Box::pin(async move { clean_room::second_write_refusal(&held) });
        };
        let Some(token) = self.turn_token.clone() else {
            return Box::pin(async move { clean_room::second_write_refusal(&held) });
        };
        match writer.hold(held.clone()) {
            Hold::Spent => Box::pin(async move { clean_room::second_write_refusal(&held) }),
            Hold::Pending => Box::pin(async { clean_room::pending_answer() }),
            Hold::Now(held) => {
                let deadline = Instant::now() + LOOPBACK_DEADLINE;
                let key = TurnKey::new(tenant, token);
                Box::pin(self.in_turn_scope(async move {
                    let turns = self.resources.guardian_turns();
                    writer
                        .compose(held, Some(deadline), (turns.as_ref(), &key))
                        .await
                }))
            }
        }
    }

    /// Compose `held`, the write a round's pending answer waited on, under
    /// the turn of `tenant`: `None` on an executor with no writer or turn.
    #[cfg(feature = "client-chat")]
    pub(crate) async fn compose_pending_write(
        &self,
        held: HeldWrite,
        tenant: Uuid,
    ) -> Option<UniversalResponse> {
        let CleanRoomRole::Writer(writer) = &self.clean_room else {
            return None;
        };
        let key = TurnKey::new(Some(tenant), self.turn_token.clone()?);
        let turns = self.resources.guardian_turns();
        Some(Box::pin(writer.compose(held, None, (turns.as_ref(), &key))).await)
    }

    /// The held-write slot scoped around a call's body: one a body holds its
    /// write onto a named athlete in, on a turn with a writer; the target a
    /// clean room's held write lands onto alone; none otherwise.
    pub(super) fn held_slot(&self, tool_name: &str) -> Option<HeldSlot> {
        match &self.clean_room {
            CleanRoomRole::Writer(_) => Some(HeldSlot::holding()),
            CleanRoomRole::Inside(call) if call.held().tool_name == tool_name => {
                Some(HeldSlot::WritesOnto(call.held().target))
            }
            CleanRoomRole::Inside(_) | CleanRoomRole::Absent => None,
        }
    }

    /// The write a call's body held onto a named athlete through `slot`.
    pub(super) fn held_by_body(slot: Option<&HeldSlot>, tool_name: &str) -> Option<HeldWrite> {
        slot.and_then(HeldSlot::held_onto).map(|target| HeldWrite {
            tool_name: tool_name.to_owned(),
            target,
            on: HeldOn::NamedAthlete,
        })
    }

    /// A clean room's refusal of `request` before it runs: its held write a
    /// second time, after its deadline, or onto someone other than its
    /// target ([`CleanRoomCall::gate`]).
    pub(super) fn clean_room_gate(&self, request: &UniversalRequest) -> Option<UniversalResponse> {
        let CleanRoomRole::Inside(call) = &self.clean_room else {
            return None;
        };
        call.gate(
            &request.tool_name,
            &request.parameters,
            self.seat == TurnSeat::AthleteThread,
        )
    }

    /// Keep what a clean room's held write answered, then yield once, so the
    /// clean room, which returns on that answer, takes it before its tool
    /// loop goes on to a model call it would only drop.
    pub(super) async fn clean_room_capture(
        &self,
        tool_name: &str,
        answered: &Result<UniversalResponse, ProtocolError>,
    ) {
        if let CleanRoomRole::Inside(call) = &self.clean_room {
            if call.capture(tool_name, answered) {
                task::yield_now().await;
            }
        }
    }

    /// `fut` under the turn's scopes this executor carries: its locale,
    /// whether it is a direct message, the ask it answers, its support
    /// session and its group chat, and where none is set already its
    /// transport and its provenance, which the clean room's reads pass up
    /// to.
    fn in_turn_scope<'a, F>(&'a self, fut: F) -> impl Future<Output = F::Output> + Send + 'a
    where
        F: Future + Send + 'a,
        F::Output: Send,
    {
        let fut = TURN_LOCALE.scope(
            self.turn_locale.clone(),
            TURN_DIRECT_MESSAGE.scope(
                self.turn_direct_message,
                TURN_ASK.scope(
                    self.turn_ask.clone(),
                    SUPPORT_SESSION.scope(self.support_session.clone(), fut),
                ),
            ),
        );
        let fut = ai_scope::for_group_chat(self.group_chat, fut);
        let fut = match ai_scope::effective_transport(self.transport) {
            Some(served) if ai_scope::declared_transport().is_none() => {
                Either::Left(ai_scope::serve_over(served, fut))
            }
            _ => Either::Right(fut),
        };
        match self
            .provenance
            .clone()
            .filter(|_| ai_scope::current_provenance().is_none())
        {
            Some(provenance) => Either::Left(ai_scope::tracking(provenance, fut)),
            None => Either::Right(fut),
        }
    }
}
