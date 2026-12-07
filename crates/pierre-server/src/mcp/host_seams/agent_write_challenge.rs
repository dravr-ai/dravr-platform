// ABOUTME: /mcp's 403 for an agent-write tool call no live write child covers: the health:write:<stream> step-up challenge
// ABOUTME: Reads the chokepoint's own predicate, so the 403 and the in-band step_up_required never disagree

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Owl PDPP §7.4, §7.6 row 2; carnet#1544 slice 4c, plan revision 21 §21.4
//! B3. A `tools/call` of an agent-write tool whose package holds no live
//! write child targeting the stream it names is challenged with
//! `insufficient_scope` naming the token's grant and
//! `health:write:<stream>` ([`write_challenge_scope`]). No Host Profile is
//! asked. A revoked or expired child, and every other answer, is the
//! chokepoint's to give in band.

use dravr_tronc::dates::Timestamp;
use dravr_tronc::mcp::protocol::JsonRpcRequest;
use pierre_auth::auth::AuthResult;
use pierre_auth::oauth2_server::step_up_scope::write_challenge_scope;
use pierre_core::permissions::impersonation::CallerCredential;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_core::transport::Transport;
use pierre_tool_runtime::protocol::executor::agent_write::{
    offered_package, write_child_standing, WriteChild,
};
use pierre_tool_runtime::security::ToolReach;
use pierre_tool_runtime::support_session::live_support;

use crate::mcp::resources::ServerContext;
use serde_json::Value;
use tracing::warn;

use super::{called_tool, PierreAuthHook};

impl PierreAuthHook {
    /// Whether `request` calls an agent-write tool, which no scope
    /// authorises: the scope challenge then never answers it.
    pub(super) fn calls_agent_write_tool(&self, request: &JsonRpcRequest) -> bool {
        called_tool(request)
            .and_then(|name| self.resources.mcp.tool_registry.get(name))
            .is_some_and(|tool| tool.reach() == ToolReach::AgentWrite)
    }

    /// The write step-up scope a `tools/call` in `request` is challenged
    /// with, by `auth` in `tenant_id`; `None` for every other request.
    pub(super) async fn write_step_up_scope_for(
        &self,
        request: &JsonRpcRequest,
        auth: &AuthResult,
        tenant_id: &str,
    ) -> Option<String> {
        if !self.calls_agent_write_tool(request) {
            return None;
        }
        // The package as the chokepoint reads it: dark while the catalogue
        // does not word the write consent, and none in an admin's support
        // session, which the chokepoint refuses in band.
        let credential = auth.caller_credential();
        let package = offered_package(
            Some(&credential),
            &self.resources.mcp.messaging_strings_registry,
        )?;
        if support_session_bound(&self.resources, auth, &credential).await {
            return None;
        }
        let args = request
            .params
            .as_ref()
            .and_then(|params| params.get("arguments"))
            .cloned()
            .unwrap_or(Value::Null);
        let standing = write_child_standing(
            &self.resources.common.repos,
            (auth.user_id, tenant_id),
            package,
            &args,
            Timestamp::now(),
        )
        .await
        .map_err(
            |error| warn!(%error, "an agent-write child could not be read for /mcp's challenge"),
        )
        .ok()?;
        match standing {
            WriteChild::Challenge { streams, .. } => Some(write_challenge_scope(
                &OAuthScope::render_granted(&auth.scopes),
                &streams,
            )),
            _ => None,
        }
    }
}

/// Whether `auth`'s `credential` runs an admin's support session now; a
/// lookup that fails reads as one, so no challenge is given over it.
async fn support_session_bound(
    resources: &ServerContext,
    auth: &AuthResult,
    credential: &CallerCredential,
) -> bool {
    live_support(
        &resources.common.repos,
        auth.user_id,
        &auth.scopes,
        Some(credential),
        Transport::McpHttp,
    )
    .await
    .map_or(true, |live| live.is_some())
}
