// ABOUTME: Refuses a single read whose provider's terms keep it off the transport serving it, with its own error code
// ABOUTME: Also refuses members-only data in a group chat, and stamps what it serves so derived content inherits it

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::ai_policy::{first_party_only, members_only, ProviderTerms};
use pierre_core::errors::{AppError, AppResult};

use super::{
    exposure, flag, mark_first_party_only_served, mark_members_only_served, serving_group_chat,
    UNFILTERED,
};

/// Refuse a read of `provider`'s data (upstream `source`) its terms keep off
/// this transport.
///
/// With its own code, never an auth or reconnect one: the connection is fine.
/// Covers the reads whose result carries no item provenance (profile,
/// calendar) and single-item reads, and a tool that serves such a read from a
/// cache before any provider is asked.
///
/// The same read is refused while the call feeds a messaging group chat and
/// the data's terms keep it to Dravr's members (carnet#1170), with the same
/// code: the connection is fine there too.
///
/// # Errors
///
/// [`ErrorCode::UnavailableOverTransport`](pierre_core::errors::ErrorCode::UnavailableOverTransport)
/// when the call is external and the data's terms keep it first-party, or
/// when it feeds a group chat and they keep it to Dravr's members.
pub fn first_party_only_read(
    lookup: &dyn ProviderTerms,
    provider: &str,
    source: Option<&str>,
) -> AppResult<()> {
    if members_only(lookup, provider, source) && !flag(&UNFILTERED) {
        if serving_group_chat() {
            return Err(AppError::unavailable_over_transport(
                "this data is not shown in a group chat",
            ));
        }
        mark_members_only_served();
    }
    if !first_party_only(lookup, provider, source) {
        return Ok(());
    }
    if exposure().is_some_and(|gate| gate.external) {
        return Err(AppError::unavailable_over_transport(
            "this data is not available over this interface",
        ));
    }
    // Served: whatever is derived from it inherits the stamp (carnet#769).
    mark_first_party_only_served();
    Ok(())
}
