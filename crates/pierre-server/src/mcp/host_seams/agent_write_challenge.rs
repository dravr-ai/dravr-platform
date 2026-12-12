// ABOUTME: /mcp's 403 for an agent-write tool call no live write child covers: the health:write:<stream> step-up challenge
// ABOUTME: Reads the chokepoint's own predicate, so the 403 and the in-band step_up_required never disagree

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Owl PDPP §7.4, §7.6 row 2; carnet#1544 slice 4c, plan revision 21 §21.4
//! B3. A `tools/call` of an agent-write tool whose package holds no live
//! write child targeting the stream it names is challenged with
//! `insufficient_scope` naming the token's grant and
//! `health:write:<stream>` ([`write_challenge_scope`]). No Host Profile is
//! asked. Where the athlete can approve it in the Dravr app, the challenge
//! records an ask for the one stream the call named and links it
//! (carnet#1833). A revoked or expired child, and every other answer, is the
//! chokepoint's to give in band.

use dravr_tronc::dates::Timestamp;
use dravr_tronc::mcp::protocol::JsonRpcRequest;
use pierre_auth::auth::AuthResult;
use pierre_auth::oauth2_server::pending_step_up::PendingAsk;
use pierre_auth::oauth2_server::step_up_scope::write_challenge_scope;
use pierre_core::models::PendingStepUpKind;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_tool_runtime::protocol::executor::agent_write::{
    offered_package, write_child_standing, WriteChild,
};
use pierre_tool_runtime::security::ToolReach;
use serde_json::Value;
use tracing::warn;

use super::read_challenge::Challenge;
use super::support::support_session_bound;
use super::{called_tool, PierreAuthHook};

impl PierreAuthHook {
    /// Whether `request` calls an agent-write tool, which no scope
    /// authorises: the scope challenge then never answers it.
    pub(super) fn calls_agent_write_tool(&self, request: &JsonRpcRequest) -> bool {
        called_tool(request)
            .and_then(|name| self.resources.mcp.tool_registry.get(name))
            .is_some_and(|tool| tool.reach() == ToolReach::AgentWrite)
    }

    /// The write step-up a `tools/call` in `request` is challenged with, by
    /// `auth` in `tenant_id`, and the in-app ask it recorded; `None` for every
    /// other request.
    pub(super) async fn write_step_up_scope_for(
        &self,
        request: &JsonRpcRequest,
        auth: &AuthResult,
        tenant_id: &str,
    ) -> Option<Challenge> {
        if !self.calls_agent_write_tool(request) {
            return None;
        }
        let tool_name = called_tool(request)?;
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
        let WriteChild::Challenge { named, streams } = standing else {
            return None;
        };
        let scope = write_challenge_scope(&OAuthScope::render_granted(&auth.scopes), &streams);
        // The ask names the one stream this call did (carnet#1833): the
        // approval adds it to what the live child already targets.
        let Some(client_id) = auth.client_id.as_deref() else {
            return Some(Challenge {
                scope,
                in_app: None,
            });
        };
        let named = [named.name().to_owned()];
        let user_id = auth.user_id.to_string();
        let ask = PendingAsk {
            tenant_id,
            user_id: &user_id,
            client_id,
            parent_grant_id: package,
            kind: PendingStepUpKind::AgentWrite,
            streams: named.as_slice(),
            tool_name,
        };
        let in_app = self.record_in_app(&ask).await;
        Some(Challenge { scope, in_app })
    }
}
