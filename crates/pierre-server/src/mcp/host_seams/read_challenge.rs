// ABOUTME: /mcp's 403 for a tools/call a one-off read step-up would cure: the step-up scope, and the in-app ask it recorded
// ABOUTME: Reads the chokepoint's own predicate and Host Profile rule, so the 403 and the in-band step_up_required never disagree

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Owl PDPP §7.6 row 2; carnet#1544 slice 4b, carnet#1833. A `tools/call`
//! under a consent grant's ceiling that the ceiling refuses and a one-off
//! question would open is challenged with `insufficient_scope` naming the
//! token's grant and the one-off question over the streams it needs
//! ([`step_up_scope::challenge_scope`]). Where the athlete can approve it in
//! the Dravr app instead, the challenge records an ask under the token's own
//! parent grant and its reason links the app ([`Challenge::reason`]).

use dravr_tronc::dates::Timestamp;
use dravr_tronc::mcp::modern::meta_keys;
use dravr_tronc::mcp::protocol::JsonRpcRequest;
use pierre_auth::auth::AuthResult;
use pierre_auth::oauth2_server::host_profile::{self, CurableCall};
use pierre_auth::oauth2_server::pending_step_up::PendingAsk;
use pierre_auth::oauth2_server::step_up_scope;
use pierre_contremaitre::consent_strings;
use pierre_core::models::PendingStepUpKind;
use pierre_core::permissions::scopes::OAuthScope;
use pierre_tool_runtime::step_up_ask::{self, approve_in_app};
use pierre_tool_runtime::tool_access;
use serde_json::Value;

use super::support::support_session_bound;
use super::{called_tool, PierreAuthHook};

/// The reason of `/mcp`'s 403 for a step-up the app cures by connecting
/// again.
const REAUTHORIZE_REASON: &str = "The athlete's one-off approval is needed for this tool";

/// A step-up `/mcp` challenges a call with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Challenge {
    /// The scope a host re-authorizes with, named in the
    /// `WWW-Authenticate` challenge
    pub(super) scope: String,
    /// The Dravr app's Account pane, where an ask this call recorded waits
    /// for the athlete; `None` when none was recorded
    pub(super) in_app: Option<String>,
}

impl Challenge {
    /// The 403's reason, which the MCP runtime sends as the JSON-RPC error
    /// message: the in-app link when an ask waits there, never a link to an
    /// ask that does not exist.
    pub(super) fn reason(&self) -> String {
        self.in_app.as_deref().map_or_else(
            || REAUTHORIZE_REASON.to_owned(),
            |url| {
                format!(
                    "{REAUTHORIZE_REASON}. {}",
                    approve_in_app(url, "the scope this challenge names")
                )
            },
        )
    }
}

impl PierreAuthHook {
    /// The step-up a `tools/call` in `request` is challenged with.
    ///
    /// A call under a consent grant's ceiling that the ceiling refuses and a
    /// one-off question would open ([`tool_access::step_up_cure`]), while the
    /// step-up screen is worded, from a client that can complete a step-up
    /// ([`host_profile::may_step_up`]: its metadata document declares a Host
    /// Profile T2, or, with no metadata document, this request does); `None`
    /// for every other request, which the dispatch chokepoint refuses in band.
    pub(super) async fn step_up_scope_for(
        &self,
        request: &JsonRpcRequest,
        auth: &AuthResult,
    ) -> Option<Challenge> {
        let ceiling = auth.ceiling.as_ref()?;
        let name = called_tool(request)?;
        if !consent_strings::step_up_worded(&self.resources.mcp.messaging_strings_registry) {
            return None;
        }
        let args = request
            .params
            .as_ref()
            .and_then(|params| params.get("arguments"))
            .cloned()
            .unwrap_or(Value::Null);
        let streams = tool_access::step_up_cure(
            &self.resources.mcp.tool_registry,
            (name, &args),
            &auth.scopes,
            ceiling,
        )?;
        let repos = &self.resources.common.repos;
        let client_id = auth.client_id.as_deref()?;
        let user_id = auth.user_id.to_string();
        let call = CurableCall {
            tenant_id: &ceiling.tenant_id,
            client_id,
            user_id: &user_id,
            client_grant_id: &ceiling.client_grant_id,
            request_tier: request
                .params
                .as_ref()
                .and_then(|params| params.get("_meta"))
                .and_then(|meta| meta.get(meta_keys::CLIENT_CAPABILITIES))
                .and_then(host_profile::request_host_tier),
        };
        if !host_profile::may_step_up(
            repos.oauth2_server.as_ref(),
            repos.host_profile_claims.as_ref(),
            call,
        )
        .await
        {
            return None;
        }
        let scope =
            step_up_scope::challenge_scope(&OAuthScope::render_granted(&auth.scopes), &streams);
        // The parent is the token's own grant, never one the ceiling picked
        // for a token without the claim: such a token records no ask.
        let Some(parent_grant_id) = auth.client_grant_id.as_deref() else {
            return Some(Challenge {
                scope,
                in_app: None,
            });
        };
        if support_session_bound(&self.resources, auth, &auth.caller_credential()).await {
            return Some(Challenge {
                scope,
                in_app: None,
            });
        }
        let names: Vec<String> = streams
            .iter()
            .map(|stream| stream.name().to_owned())
            .collect();
        let ask = PendingAsk {
            tenant_id: &ceiling.tenant_id,
            user_id: &user_id,
            client_id,
            parent_grant_id,
            kind: PendingStepUpKind::OneOffRead,
            streams: &names,
            tool_name: name,
        };
        let in_app = self.record_in_app(&ask).await;
        Some(Challenge { scope, in_app })
    }

    /// Record `ask` where the athlete can approve it in the Dravr app
    /// ([`step_up_ask::record_in_app`]): the Account pane it waits on, or
    /// `None` when none was recorded.
    pub(super) async fn record_in_app(&self, ask: &PendingAsk<'_>) -> Option<String> {
        step_up_ask::record_in_app(
            &self.resources.common.repos,
            &self.resources.common.config,
            ask,
            Timestamp::now(),
        )
        .await
        .into_url()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_links_the_app_only_when_an_ask_waits_there() {
        let reauthorize = Challenge {
            scope: "fitness:read".to_owned(),
            in_app: None,
        };
        assert_eq!(
            reauthorize.reason(),
            REAUTHORIZE_REASON,
            "bug: a challenge with no ask waiting changed its reason"
        );
        let url = "https://app.dravr.test/#settings/account";
        let in_app = Challenge {
            scope: "fitness:read".to_owned(),
            in_app: Some(url.to_owned()),
        };
        let reason = in_app.reason();
        assert!(
            reason.starts_with(REAUTHORIZE_REASON) && reason.contains(url),
            "bug: the reason does not link the waiting ask: {reason}"
        );
    }
}
