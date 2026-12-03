// ABOUTME: The reconnect offer a tool's answer carries when the rows it served come from a dead connection
// ABOUTME: Says which provider is disconnected and the date its data stops, and records the turn's offer
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! A stored row answers long after the connection that delivered it died.
//!
//! On 2026-11-16 `get_sleep_sessions` and `get_recovery_metrics` answered an
//! athlete from stored rows while their Garmin session was dead: both
//! succeeded, nothing in either answer said the data had stopped, and the turn
//! carried no reconnect control. A tool that serves what the platform holds
//! passes its answer through [`accompany`], which adds, for a provider that is
//! disconnected with nothing serving in its place:
//!
//! - `reconnect_required` on the payload: the provider as the athlete knows
//!   it, when it last synced, and a note saying the data stops there;
//! - the turn's reconnect offer ([`crate::reconnect::ReconnectOffers`]), which
//!   every tool loop takes when it returns, and the chat pipeline mints a link
//!   from. The backend travels there alone: this sidecar never names it, so no
//!   model reads a service the athlete did not choose.
//!
//! `get_activities` carries its own offer on its payload
//! ([`crate::reconnect::offer_in_payload`]) and does not come through here.

use std::sync::Arc;

#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
use dravr_tronc::dates::Timestamp;
use pierre_core::models::TenantId;
use pierre_providers::backend_resolver::user_facing_name;
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
use pierre_services::provider_refresh::{dead_connections, DeadConnection};
use serde_json::{json, Value};
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
use uuid::Uuid;

#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
use crate::context::ToolExecutionContext;
use crate::context::{
    scoped_conversation_id, scoped_read_subject, DispatchOrigin, GUARDIAN_TURN_TOKEN,
};
use crate::guardian::TurnKey;
use crate::reconnect::RECONNECT_REQUIRED_KEY;
use crate::runtime::ToolRuntime;
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
use pierre_core::errors::AppResult;
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
use pierre_tools_core::ToolResult;

/// The stored rows an answer was made from, which say when each provider's
/// data stops.
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rows {
    /// The activity cache.
    Activities,
    /// The wellness store, by the sync cursor's name (`sleep`, `recovery`,
    /// `health`).
    Wellness(&'static str),
}

/// The athlete's disconnected providers: the chat's own rule
/// ([`dead_connections`]), the last one flagged first.
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
pub(super) async fn dead_providers(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
) -> Vec<DeadConnection> {
    dead_connections(
        runtime.repos(),
        runtime.provider_registry(),
        user_id,
        tenant_id,
    )
    .await
}

/// Record `backend` as the connection the turn this call answers offers to
/// reconnect.
///
/// Recorded only for the athlete's own chat turn and only for a call the model
/// asked for, the rule `get_activities`' offer follows: a one-shot MCP or A2A
/// call has no turn to report to, a prefetched read was never asked for, and a
/// coach reading their athlete would be handed a sign-in for their own account
/// (carnet#1387).
pub(super) fn record(runtime: &Arc<dyn ToolRuntime>, tenant_id: TenantId, backend: &str) {
    if scoped_conversation_id().is_none()
        || scoped_read_subject().is_some()
        || DispatchOrigin::current() != DispatchOrigin::Model
    {
        return;
    }
    let Some(turn) = GUARDIAN_TURN_TOKEN.try_with(Clone::clone).ok().flatten() else {
        return;
    };
    runtime.reconnect_offers().record_offer(
        &TurnKey::new(Some(tenant_id.as_uuid()), turn),
        backend.to_owned(),
    );
}

/// Record the turn's offer to reconnect `named`, or the first disconnected
/// provider when none is named, for an answer that already says which are.
#[cfg(feature = "tools-connection")]
pub(super) async fn offer(
    context: &ToolExecutionContext,
    tenant_id: TenantId,
    named: Option<&str>,
) {
    let dead = dead_providers(&context.resources, context.user_id, tenant_id).await;
    if let Some(dead) = dead
        .iter()
        .find(|dead| named.is_none_or(|named| dead.names(named)))
    {
        record(&context.resources, tenant_id, &dead.backend);
    }
}

/// The note to the model on an answer served while `backend`'s connection is
/// dead, its data stopping at `synced_at`.
fn dead_note(backend: &str, what: &str, synced_at: Option<&str>) -> String {
    let name = user_facing_name(backend);
    let stops = synced_at.map_or_else(
        || "when its data stops is not recorded".to_owned(),
        |at| format!("its data stops at {at}"),
    );
    format!(
        "{name} is disconnected: its sign-in expired and the athlete must reconnect it. The \
         {what} above are what was synced before that: {stops}, and nothing newer from {name} \
         is in them. Say plainly that {name} is disconnected and the date its data stops, \
         before anything you state from it, and never present it as current."
    )
}

/// The `reconnect_required` sidecar for `what` served while `backend`'s
/// connection is dead.
///
/// The provider is named under `disconnected`, never `provider`: the backstop
/// that withholds a provider's items from a model reads an object with a
/// `provider` as one of that provider's items, and for an athlete who has not
/// consented to AI use of its data it dropped this sidecar with them. That a
/// connection is dead is the platform's own fact, not the provider's data.
pub(super) fn sidecar(backend: &str, what: &str, synced_at: Option<&str>) -> Value {
    json!({
        "disconnected": user_facing_name(backend),
        "reason": "auth",
        "last_synced_at": synced_at,
        "note": dead_note(backend, what, synced_at),
    })
}

/// The `reconnect_required` sidecar for `what` answered without `backend`,
/// whose connection is dead and which keeps no stored copy of it.
#[cfg(feature = "tools-data")]
pub(super) fn missing_sidecar(backend: &str, what: &str) -> Value {
    let name = user_facing_name(backend);
    json!({
        "disconnected": name,
        "reason": "auth",
        "note": format!(
            "{name} is disconnected: its sign-in expired and the athlete must reconnect it. The \
             {what} above were read WITHOUT {name}. Say plainly that {name} is disconnected and \
             its {what} are missing."
        ),
    })
}

/// Put `sidecar` on `payload`, an object that carries none yet.
pub(super) fn put_sidecar(payload: &mut Value, sidecar: Value) {
    if let Some(object) = payload.as_object_mut() {
        object
            .entry(RECONNECT_REQUIRED_KEY.to_owned())
            .or_insert(sidecar);
    }
}

/// `result`, with the reconnect offer of the disconnected providers whose rows
/// it was made from.
///
/// `rows` are the stores the answer read: a provider that never delivered to
/// any of them is left out, since its reconnect would not change the answer.
/// No `rows` means the answer is about the connections themselves, and every
/// disconnected provider counts. A failed or refused `result` is returned as
/// it is.
///
/// # Errors
///
/// `result`'s own error.
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
pub(super) async fn accompany(
    context: &ToolExecutionContext,
    result: AppResult<ToolResult>,
    rows: &[Rows],
    what: &str,
) -> AppResult<ToolResult> {
    let mut result = result?;
    let Some(tenant) = context.tenant_id.map(TenantId::from_uuid) else {
        return Ok(result);
    };
    if result.is_error {
        return Ok(result);
    }
    let runtime = &context.resources;
    let mut stopped: Vec<(DeadConnection, Option<Timestamp>)> = Vec::new();
    for dead in dead_providers(runtime, context.user_id, tenant).await {
        let synced = last_synced(runtime, context.user_id, tenant, &dead, rows).await;
        if rows.is_empty() || synced.is_some() {
            stopped.push((dead, synced));
        }
    }
    let Some((first, synced)) = stopped.first() else {
        return Ok(result);
    };
    record(runtime, tenant, &first.backend);
    let mut offer = sidecar(
        &first.backend,
        what,
        synced.map(Timestamp::to_rfc3339).as_deref(),
    );
    // One control a turn, every disconnected provider said.
    let also: Vec<String> = stopped
        .iter()
        .skip(1)
        .map(|(dead, synced)| {
            dead_note(
                &dead.backend,
                what,
                synced.map(Timestamp::to_rfc3339).as_deref(),
            )
        })
        .collect();
    if let (Some(note), false) = (offer.get_mut("note"), also.is_empty()) {
        let said = note.as_str().unwrap_or_default().to_owned();
        *note = Value::String(format!("{said} {}", also.join(" ")));
    }
    put_sidecar(&mut result.content, offer);
    Ok(result)
}

/// When `dead` last delivered to any of `rows`, every store when none is
/// named; `None` when it never did, or the store cannot be read.
#[cfg(any(
    feature = "tools-data",
    feature = "tools-sleep",
    feature = "tools-connection"
))]
async fn last_synced(
    runtime: &Arc<dyn ToolRuntime>,
    user_id: Uuid,
    tenant_id: TenantId,
    dead: &DeadConnection,
    rows: &[Rows],
) -> Option<Timestamp> {
    let repos = runtime.repos();
    let every = [
        Rows::Activities,
        Rows::Wellness("sleep"),
        Rows::Wellness("recovery"),
        Rows::Wellness("health"),
    ];
    let mut latest: Option<Timestamp> = None;
    for store in if rows.is_empty() { &every[..] } else { rows } {
        let at = match store {
            Rows::Activities => repos
                .activity_cache
                .latest_activity_sync(user_id, &tenant_id, &dead.backend)
                .await
                .ok()
                .flatten(),
            // The wellness sync knows a provider by its own name.
            Rows::Wellness(data_type) => repos
                .sync_cursors
                .get_sync_cursor(&user_id.to_string(), &tenant_id, dead.provider(), data_type)
                .await
                .ok()
                .flatten()
                .and_then(|cursor| cursor.last_sync_at),
        };
        latest = latest.max(at);
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sidecar_names_the_provider_and_the_day_its_data_stops_never_the_backend() {
        let offer = sidecar(
            "sciotte_garmin",
            "sleep sessions",
            Some("2026-11-24T21:45:00+00:00"),
        );
        assert_eq!(offer["disconnected"], "garmin");
        assert_eq!(offer["last_synced_at"], "2026-11-24T21:45:00+00:00");
        let note = offer["note"].as_str().unwrap_or_default();
        assert!(
            note.contains("disconnected") && note.contains("stops at 2026-11-24"),
            "bug: the note does not say the data stopped, and when: {note}"
        );
        assert!(
            !offer.to_string().contains("sciotte"),
            "bug: the model would read the backend's name: {offer}"
        );
    }

    #[test]
    fn an_offer_a_payload_already_carries_stands() {
        let mut payload = json!({ "reconnect_required": { "provider": "whoop" } });
        put_sidecar(&mut payload, sidecar("sciotte_garmin", "activities", None));
        assert_eq!(payload["reconnect_required"]["provider"], "whoop");
    }
}
