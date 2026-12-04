// ABOUTME: What a model-asked tool result leaves under its turn: for the headless loop, and an outside turn's tool list
// ABOUTME: The reconnect offer, the incomplete-window mark, envelope findings and consent switches, under the turn

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::TenantId;
use pierre_core::transport::Transport;
use pierre_services::provider_refresh::dead_connections;
use serde_json::Value;

use super::subject::Parties;
use super::UniversalExecutor;
use crate::consent_offers::consent_offers_in_payload;
use crate::context::DispatchOrigin;
use crate::envelope_notices::envelope_in_payload;
use crate::guardian::TurnKey;
use crate::incomplete_window::mark_if_incomplete;
use crate::protocol::types::UniversalResponse;
use crate::protocols::ProtocolError;
use crate::read_subject::ReadSubject;
use crate::reconnect::offer_in_payload;
use crate::runtime::ToolRuntime;
use crate::turn_tools::records_turn_tools;

/// Record what `payload`, a `tool_name` result of a headless turn, leaves for
/// the loop: the backend of a dead connection the window was served without,
/// whether the window was incomplete (carnet#1481), the envelope findings
/// a plan save, publish or prescription reported (carnet#1495), and the AI
/// consents whose switch the reply carries (carnet#1968). A turn an
/// outside caller drove, served over `transport`, also records the tool, so
/// its usage row names it however the turn ends (carnet#1543).
pub(super) fn record(
    resources: &dyn ToolRuntime,
    turn: &TurnKey,
    tool_name: &str,
    payload: Option<&Value>,
    transport: Option<Transport>,
) {
    if records_turn_tools(transport) {
        resources.turn_tools().record(turn, tool_name);
    }
    if let Some(slug) = payload.and_then(|p| offer_in_payload(tool_name, p)) {
        resources.reconnect_offers().record_offer(turn, slug);
    }
    mark_if_incomplete(resources.incomplete_windows(), turn, tool_name, payload);
    if let Some(payload) = payload {
        resources
            .envelope_notices()
            .record(turn, envelope_in_payload(tool_name, payload));
        resources
            .consent_offers()
            .record(turn, consent_offers_in_payload(payload));
    }
}

impl UniversalExecutor {
    /// What a call `provider` refused answers: the typed refusal, or, for a read
    /// of another member, the sentence that names them.
    ///
    /// The headless loop never reads the error: it goes to the ACP subprocess,
    /// which hands it to the model. Left under the turn, the offer rides the
    /// reply the model writes; a loop that does read the error makes it the
    /// reply instead.
    pub(super) async fn provider_refused(
        &self,
        tool_name: &str,
        subject: Option<&ReadSubject>,
        turn: &TurnKey,
        parties: &Parties,
        provider: String,
    ) -> Result<UniversalResponse, ProtocolError> {
        if let Some(subject) = subject {
            return Ok(self.athlete_reconnect_refusal(tool_name, subject, &provider));
        }
        if self.turn_token.is_some() && DispatchOrigin::current() == DispatchOrigin::Model {
            self.record_refusal(turn, parties, &provider).await;
        }
        Err(ProtocolError::ProviderAuthRequired { provider })
    }

    /// Record `backend`, whose refusal ended a model-asked call of the turn, as
    /// the connection the turn offers to reconnect, when it is a dead one of
    /// the requester's. A refusal over a provider they never connected is the
    /// sign-in the call itself hands over, and its sentence is not this offer's.
    async fn record_refusal(&self, turn: &TurnKey, parties: &Parties, backend: &str) {
        let Some(tenant) = parties.requester_tenant.map(TenantId::from_uuid) else {
            return;
        };
        let dead = dead_connections(
            self.resources.repos(),
            self.resources.provider_registry(),
            parties.requester,
            tenant,
        )
        .await;
        if dead.iter().any(|connection| connection.names(backend)) {
            self.resources
                .reconnect_offers()
                .record_offer(turn, backend.to_owned());
        }
    }
}
