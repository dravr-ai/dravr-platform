// ABOUTME: The llm_usage row of a probe the platform makes for itself: the health probe, and a chain's check of a tier
// ABOUTME: Background work for no user, under the nil tenant and user, with no payer (carnet#2025)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The row every probe the platform makes for itself writes.
//!
//! Two kinds of call ask a tier "ping": the health probe ([`super::probe`]),
//! and a fallback chain's second opinion on a tier that rejected a call
//! ([`ChatProvider::set_bench_check_recorder`]). Both are billed, and neither is
//! made for an athlete, so both write the one row [`probe_recorder`] shapes.

use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::models::{ConversationTurnId, TenantId, UsageAttribution};
use pierre_llm::call_record::{LlmCallRecord, LlmCallRecorder};
use pierre_llm::ChatProvider;
use uuid::Uuid;

use crate::llm_usage_recorder::{LlmUsageSink, UsageRepoCallRecorder};

/// `call_type` of every billed call the health probe makes.
pub(crate) const HEALTH_PROBE_CALL_TYPE: &str = "health_probe";

/// `call_type` of the probe a fallback chain asks a tier that rejected a
/// call, to tell a dead tier from a wrong request.
pub(crate) const TIER_CHECK_CALL_TYPE: &str = "tier_check";

/// The recorder of one probe pass's `call_type` calls, all on one fresh turn
/// so a pass's cost is one query on `turn_id`.
///
/// The probe is made for no user: its rows are written under the nil tenant,
/// the explicit "not tenant-scoped" marker ([`TenantId::nil`]), and the nil
/// user, as background work with no payer (carnet#2025). They count in the
/// platform-wide totals and in no tenant's or athlete's.
pub(super) fn probe_recorder(
    usage: &LlmUsageSink,
    call_type: &'static str,
) -> Arc<dyn LlmCallRecorder> {
    Arc::new(UsageRepoCallRecorder::new(
        usage.clone(),
        TenantId::nil().to_string(),
        Uuid::nil().to_string(),
        None,
        ConversationTurnId::new(),
        call_type,
        UsageAttribution::background(call_type, None),
    ))
}

/// Records each of a chain's second opinions as its own probe pass: the row
/// [`probe_recorder`] writes, on a fresh turn per call.
struct TierChecks {
    usage: LlmUsageSink,
}

#[async_trait]
impl LlmCallRecorder for TierChecks {
    async fn record(&self, record: LlmCallRecord) {
        probe_recorder(&self.usage, TIER_CHECK_CALL_TYPE)
            .record(record)
            .await;
    }
}

/// Record through `usage` every second opinion `chat_provider`'s chain asks
/// of a tier that rejected a call ([`ChatProvider::set_bench_check_recorder`]).
///
/// The check runs inside the turn that hit the rejection, but the chain sees
/// no turn: its row is the platform's own, as a probe pass's is. `false` when
/// the provider is no chain, or its checks were wired already.
#[must_use]
pub fn record_tier_checks(chat_provider: &ChatProvider, usage: &LlmUsageSink) -> bool {
    chat_provider.set_bench_check_recorder(Arc::new(TierChecks {
        usage: usage.clone(),
    }))
}
