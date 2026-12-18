// ABOUTME: Charging one dispatch to the athlete's tool budget and telling admins a tool ran
// ABOUTME: The last step of every dispatch that answered; a connector call names its gates, write and history reach

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::future::Future;
use std::time::Instant;

use dravr_tronc::dates::Timestamp;
use pierre_core::models::TenantId;
use pierre_providers::ai_scope::{self, HistoryReach};
use pierre_services::quota_policy::{self, history_reach_label, QuotaPolicyInputs};
use pierre_services::usage_counter::increment_counter;
use tracing::{info, warn};
use uuid::Uuid;

use super::UniversalExecutor;
use crate::protocol::types::UniversalResponse;

/// What [`UniversalExecutor::record_dispatch`] needs to charge and report one
/// dispatch. A struct because its values trip the too-many-arguments lint.
pub(super) struct DispatchRecord<'a> {
    pub(super) tool_name: &'a str,
    /// The transport this call arrived on — `chat`, `mcp`, `a2a`.
    pub(super) protocol: &'a str,
    /// Who asked: whose budget the call is charged to.
    pub(super) user_id: Uuid,
    pub(super) response: &'a UniversalResponse,
    pub(super) tenant_uuid: Option<Uuid>,
    pub(super) started: Instant,
    /// Whether the call counts as a write, as the Guardian counts one: the
    /// tool writes data or its effect cannot be undone.
    pub(super) writes: bool,
    /// How far back the rows the call served reach; `None` when no probe
    /// was opened for it ([`probing_history`]).
    pub(super) history: Option<HistoryReach>,
    /// Whether the tool aggregates the athlete's whole history.
    pub(super) whole_history: bool,
}

/// Run `fut`, a call's body, noting how far back the rows it serves reach
/// when `on`: the connector record's history gate. Off, it opens no probe of
/// its own, so a nested dispatch's reads land in its caller's.
pub(super) async fn probing_history<F: Future>(
    on: bool,
    fut: F,
) -> (F::Output, Option<HistoryReach>) {
    if on {
        let (output, reach) = ai_scope::reaching_history(fut).await;
        (output, Some(reach))
    } else {
        (fut.await, None)
    }
}

/// What a connector call's `messaging.tool_executed` adds: the caller's own
/// plan and the tool-call gate it would hold the call to (carnet#1062).
struct ConnectorGate {
    /// The caller's own tier, or `unknown` when it could not be read: a tier
    /// is never guessed.
    plan_tier: &'static str,
    /// `none`, the counter that would refuse the call, or `unknown`.
    gate: &'static str,
}

impl ConnectorGate {
    /// A gate that could not be read.
    const UNKNOWN: Self = Self {
        plan_tier: "unknown",
        gate: "unknown",
    };
}

impl DispatchRecord<'_> {
    /// The `history_reach` of this call at `now`: `none` when no probe saw
    /// its rows.
    fn history_reach(&self, now: Timestamp) -> &'static str {
        history_reach_label(self.history.unwrap_or_default(), self.whole_history, now)
    }
}

impl UniversalExecutor {
    /// Bind whether a call this executor dispatches is charged to its
    /// caller's `daily_tool_calls` / `weekly_tool_calls` (carnet#2083).
    ///
    /// A chat turn binds it from its origin: a turn the platform started — a
    /// routine wake, a check-in, a backfill's re-ask — charges the athlete
    /// nothing, on the in-process tool loop and on the loopback surface a
    /// headless agent calls through alike, since both dispatch through an
    /// executor the turn bound. A nested dispatch inherits it. Every other
    /// executor charges, as [`Self::new`] starts it.
    #[must_use]
    pub const fn with_tool_call_charge(mut self, charged: bool) -> Self {
        self.charges_tool_calls = charged;
        self
    }

    /// Charge the athlete's tool budget and tell admins a tool ran.
    ///
    /// Both belong HERE and nowhere else. Every transport funnels through
    /// `execute_tool` — the chat `ReAct` loop, MCP-direct, A2A, and an ACP
    /// agent's tool-host session — so a charge levied here
    /// is levied exactly once per real dispatch. Levied at the turn's end
    /// instead, an ACP turn paid twice for one tool (once at the tool host, once
    /// for the turn) and paid again for tools that were never ours: Copilot's
    /// own `noop` and shell calls are counted in the ACP-reported total but
    /// never reach this function, so they now cost nothing.
    ///
    /// Only a successful dispatch is *charged*. A refused or errored call
    /// consumed the athlete's quota under the old scheme, which is the same
    /// mistake as letting it satisfy a citation. It is still *reported*: the
    /// notify event sits above the charge guard and carries
    /// `success: false`, so a tool that ran and declined stays visible to
    /// admins.
    ///
    /// What no transport reports through here is a call that produced no
    /// response at all. This is `execute_tool`'s last statement before `Ok`,
    /// so an early `ProtocolError` return skips it, and so does a caller that
    /// abandons the future — which is what the loopback surface's own timeout
    /// does. `TurnToolSurface::call` also refuses outright when a turn's tool
    /// budget is spent, before reaching `execute_tool` at all. Those three
    /// exits are the notify lane's blind spot, and the closing analysis on
    /// registre#103 mistook it for a wider one: every native call that DOES
    /// return a response is catalogued here, because that surface dispatches
    /// through this executor like every other transport.
    ///
    /// A call made for a platform-started turn is reported and never charged
    /// ([`Self::with_tool_call_charge`]).
    ///
    /// A connector call — one an MCP client or an A2A agent made itself —
    /// also names its caller's own plan (`plan_tier`), the tool-call gate
    /// that plan would hold the call to (`gate`), and the verified client it
    /// came through (`client`, `none` for a credential that names no client,
    /// such as an API key), read before this call is charged; whether it
    /// counts as a write (`writes`), as the Guardian counts one, sync,
    /// connect and settings tools included, so a gate can leave them out by
    /// `tool_name`; and how far back the rows it served reach
    /// (`history_reach`: `none`, `within_30_days`, `within_90_days`,
    /// `within_365_days`, `beyond_365_days`, or `whole_history` for an
    /// all-time total), observed where its readers served them. That is the
    /// record plan gates are decided from in `PostHog`. `plan_tier`, not
    /// `tier`: the analytics sink writes its own `tier` over every event's.
    /// No argument of the call is ever recorded.
    ///
    /// Fire-and-forget: a counter write must never fail a tool the athlete
    /// already received an answer from, and neither does a gate that cannot
    /// be read, which is reported as `unknown`.
    pub(super) async fn record_dispatch(&self, r: DispatchRecord<'_>) {
        let tenant_id = r.tenant_uuid.map_or_default(|t| t.to_string());
        self.log_dispatch(&r, &tenant_id).await;
        if self.charges_tool_calls && r.response.success && !tenant_id.is_empty() {
            self.charge_tool_call(&r, &tenant_id).await;
        }
    }

    /// Log the `messaging.tool_executed` event of `r`, with the connector
    /// gate fields when an outside client made the call itself.
    async fn log_dispatch(&self, r: &DispatchRecord<'_>, tenant_id: &str) {
        let duration_ms = u64::try_from(r.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if !self.is_outside_clients_own_call() {
            info!(
                target: "notify",
                event = "messaging.tool_executed",
                tenant_id = %tenant_id,
                channel = %r.protocol,
                tool_name = %r.tool_name,
                success = r.response.success,
                duration_ms = duration_ms,
                "tool executed"
            );
            return;
        }
        let gate = self.connector_gate(r.user_id, r.tenant_uuid).await;
        let client = self
            .credential
            .as_ref()
            .and_then(|credential| credential.client_id.as_deref())
            .unwrap_or("none");
        info!(
            target: "notify",
            event = "messaging.tool_executed",
            tenant_id = %tenant_id,
            channel = %r.protocol,
            tool_name = %r.tool_name,
            success = r.response.success,
            duration_ms = duration_ms,
            plan_tier = gate.plan_tier,
            gate = gate.gate,
            client = client,
            writes = r.writes,
            history_reach = r.history_reach(Timestamp::now()),
            "tool executed"
        );
    }

    /// Charge the successful call `r` to the daily and weekly tool-call
    /// counters of its tenant; a failed write is logged, never returned.
    async fn charge_tool_call(&self, r: &DispatchRecord<'_>, tenant_id: &str) {
        let repo = self.resources.repos().usage_counters.as_ref();
        let user_id = r.user_id.to_string();
        for counter_type in ["daily_tool_calls", "weekly_tool_calls"] {
            if let Err(e) = increment_counter(repo, tenant_id, &user_id, counter_type, 1).await {
                warn!(
                    tool_name = r.tool_name,
                    counter_type, "failed to charge tool call: {e}"
                );
            }
        }
    }

    /// The caller's own plan and the tool-call gate it would hold their next
    /// call to, counted under the tenant the call is charged to.
    async fn connector_gate(&self, user_id: Uuid, tenant: Option<Uuid>) -> ConnectorGate {
        let Some(tenant) = tenant else {
            return ConnectorGate::UNKNOWN;
        };
        let admin_config = self.resources.admin_config();
        let inputs = QuotaPolicyInputs {
            repos: self.resources.repos().as_ref(),
            admin_config: admin_config.as_deref(),
        };
        match quota_policy::own_tool_gate(&inputs, TenantId::from_uuid(tenant), user_id).await {
            Ok(gate) => ConnectorGate {
                plan_tier: gate.plan_tier.as_str(),
                gate: gate.label(),
            },
            Err(e) => {
                warn!(
                    user_id = %user_id,
                    "the tool-call gate of a connector call could not be read: {e}"
                );
                ConnectorGate::UNKNOWN
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use dravr_tronc::dates::Elapsed;
    use pierre_providers::ai_scope::{note_reached, Dated};

    use super::*;

    #[tokio::test]
    async fn a_probe_off_leaves_the_enclosing_one_in_place() {
        let back = Timestamp::now() - Elapsed::days(45);
        let (((), inner), outer) = ai_scope::reaching_history(probing_history(false, async {
            note_reached(Dated::At(back));
        }))
        .await;
        assert_eq!(inner, None, "bug: a probe that is off answered a reach");
        assert_eq!(
            outer.oldest_at,
            Some(back),
            "bug: a nested dispatch's read did not land in its caller's probe"
        );
    }

    #[tokio::test]
    async fn a_probe_on_answers_its_own_reach() {
        let back = Timestamp::now() - Elapsed::days(45);
        let ((), reach) = probing_history(true, async {
            note_reached(Dated::At(back));
        })
        .await;
        assert_eq!(
            reach.map(|reach| reach.oldest_at),
            Some(Some(back)),
            "bug: a connector call's probe did not see its rows"
        );
    }
}
