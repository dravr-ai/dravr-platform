// ABOUTME: The notes a result carries for a caller that writes its own reply: unchecked, the Terms still owed, how far to trust it
// ABOUTME: Attached by the executor to MCP and A2A results only; Dravr's own surfaces read none of them
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_providers::ai_scope::Provenance;
use uuid::Uuid;

use crate::legal_notice;
use crate::protocol::trust_labels;
use crate::protocol::types::UniversalResponse;
use crate::reply_check;
use crate::runtime::ToolRuntime;
use crate::tool_data::ToolData;

/// What a call served, as its notes read it.
pub(super) struct ServedCall<'a> {
    /// The tool called.
    pub(super) tool_name: &'a str,
    /// What the tool declares it reads, for this call's arguments.
    pub(super) data: Option<&'a ToolData>,
    /// Where what it served came from.
    pub(super) provenance: &'a Provenance,
}

/// Note on `response`, the result of `served`, what `caller` should know of
/// it when it writes its own reply.
///
/// Dravr's claim checker never sees that reply: a result that served the
/// athlete's data says so (carnet#852), and says the caller owes the Terms
/// when it is only asked for them (carnet#1081). Served by the tool's body or
/// by a dispatch it made (`analyze_activity` reads through
/// `get_activity_intelligence`): a nested call's own `serving_items` scope
/// hides its reads from `served_items`, but it marks the provenance it
/// inherits from this call. At the MCP and A2A entry points no derivation
/// encloses the call, so that provenance is this call's own.
///
/// The same caller is told how sensitive what it was served is, and how far
/// to trust it, in a label its host reads (owl phase 1).
pub(super) async fn attach(
    runtime: &dyn ToolRuntime,
    caller: Uuid,
    served: ServedCall<'_>,
    response: &mut UniversalResponse,
) {
    if served.provenance.served_provider_data() {
        reply_check::note_unchecked_reply(response);
        legal_notice::note_owed_terms(runtime, caller, response).await;
    }
    trust_labels::attach(
        response,
        served.tool_name,
        served.data,
        &served.provenance.source_classes(),
    );
}
