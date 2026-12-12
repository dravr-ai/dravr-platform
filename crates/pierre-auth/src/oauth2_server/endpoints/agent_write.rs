// ABOUTME: An authorization request's agent-write detail checked against the binding it asks for (owl PDPP §4.5, §5.1, §7.3)
// ABOUTME: DPoP: its own profile grant; none: a child of the MCP package, a write step-up resolved over the live child it replaces
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::OAuthClientGrant;
use tracing::{error, warn};
use uuid::Uuid;

use super::{CheckedAuthorization, OAuth2AuthorizationServer};
use crate::oauth2_server::authorization_details::{
    GrantDocument, ResolvedAgentWrite, ResolvedDetails, SenderConstraint, AGENT_WRITE_SCOPE,
};
use crate::oauth2_server::models::{AuthorizeRequest, OAuth2Error};
use crate::oauth2_server::step_up_scope;

/// The refusal of an agent-write request while the consent screen cannot
/// word one: the catalogue lacks its strings.
const AGENT_WRITE_NOT_OFFERED: &str = "agent writes are not offered yet";

impl OAuth2AuthorizationServer {
    /// Offer agent-write grants: an agent-write detail is resolved rather
    /// than refused `AGENT_WRITE_NOT_OFFERED`.
    #[must_use]
    pub const fn with_agent_write_offered(mut self, offered: bool) -> Self {
        self.agent_write_offered = offered;
        self
    }

    /// Whether agent-write grants are offered here.
    #[must_use]
    pub const fn agent_write_offered(&self) -> bool {
        self.agent_write_offered
    }

    /// `write`, the agent-write detail a request bound to `resource` asks for beside a read
    /// grant or not (`with_read`), checked against its binding.
    ///
    /// - `dpop` (binding A) is its own profile grant: bound to the
    ///   agent-write resource, and the request carries `dpop_jkt`, so its
    ///   code is redeemed with a proof only;
    /// - `none` (binding B) is a child of the MCP package: bound to the
    ///   platform's MCP or A2A resource, never the agent-write one.
    ///
    /// Every other request bound to the agent-write resource is refused, a
    /// plain one (`write` `None`) included.
    ///
    /// # Errors
    /// `invalid_authorization_details` while agent writes are not offered or
    /// for a `dpop` request without `dpop_jkt`; `invalid_target` for a
    /// resource the binding does not allow.
    pub(super) fn bind_agent_write(
        &self,
        write: Option<ResolvedAgentWrite>,
        with_read: bool,
        resource: Option<&str>,
        dpop_jkt: Option<&str>,
    ) -> Result<Option<ResolvedAgentWrite>, OAuth2Error> {
        let to_write_resource = self.is_agent_write_resource(resource);
        let Some(write) = write else {
            if to_write_resource {
                return Err(OAuth2Error::invalid_target(
                    "the agent-write resource is granted only to an agent-write detail bound by DPoP",
                ));
            }
            return Ok(None);
        };
        if !self.agent_write_offered {
            return Err(OAuth2Error::invalid_authorization_details(
                AGENT_WRITE_NOT_OFFERED,
            ));
        }
        match write.sender_constraint() {
            SenderConstraint::Dpop => {
                if with_read || !to_write_resource {
                    warn!("agent-write refused: a DPoP-bound detail not bound to the agent-write resource alone");
                    return Err(OAuth2Error::invalid_target(
                        "an agent-write grant bound by DPoP is for the agent-write resource, requested alone",
                    ));
                }
                if dpop_jkt.is_none() {
                    return Err(OAuth2Error::invalid_authorization_details(
                        "an agent-write grant bound by DPoP needs dpop_jkt on the request",
                    ));
                }
            }
            SenderConstraint::None => {
                if !self.is_platform_resource(resource) {
                    warn!("agent-write refused: sender_constraint none outside the MCP package");
                    return Err(OAuth2Error::invalid_target(
                        "an agent-write grant with sender_constraint none is a child of the MCP or A2A grant; bind it to that resource",
                    ));
                }
            }
        }
        Ok(Some(write))
    }

    /// `checked`, the request `request` checked, with a write step-up's
    /// detail resolved over the client's live write child of `user_id` in
    /// `tenant_id`, once the athlete is known: the detail the consent screen
    /// shows and the new child is minted with.
    ///
    /// The step-up's scope names only streams, and the child it approves
    /// replaces the live one, so the live child's targets, fields and rate
    /// are kept as approved and only a stream it does not name is asked at
    /// the defaults ([`ResolvedAgentWrite::for_write_scope`]). A request that
    /// is no write step-up, or a client with no live write child, is left as
    /// checked.
    ///
    /// # Errors
    /// `server_error` when the client's grants cannot be read;
    /// `invalid_scope`, `invalid_authorization_details` or `invalid_target`
    /// as the scope's own resolution refuses the detail.
    pub async fn over_live_write_child(
        &self,
        mut checked: CheckedAuthorization,
        request: &AuthorizeRequest,
        user_id: Uuid,
        tenant_id: &str,
    ) -> Result<CheckedAuthorization, OAuth2Error> {
        let Some(step_up) = step_up_scope::split(request.scope.as_deref())? else {
            return Ok(checked);
        };
        if step_up.writes.is_empty() {
            return Ok(checked);
        }
        let live = self
            .live_write_child(&user_id.to_string(), tenant_id, &request.client_id)
            .await
            .map_err(|e| {
                error!(user_id = %user_id, error = %e, "The live write child could not be read for a write step-up");
                OAuth2Error::server_error("Failed to read the app's agent-write grant")
            })?;
        let Some(live) = live else {
            return Ok(checked);
        };
        let write = ResolvedAgentWrite::for_write_scope(&step_up.writes, Some(&live))?;
        checked.agent_write = self.bind_agent_write(
            Some(write),
            checked.details.is_some(),
            checked.resource.as_deref(),
            request.dpop_jkt.as_deref(),
        )?;
        Ok(checked)
    }

    /// The agent-write detail of the live write child under the client's
    /// live read grant, `None` when it holds none.
    async fn live_write_child(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
    ) -> AppResult<Option<ResolvedAgentWrite>> {
        let now = Timestamp::now();
        let Some(parent) = self
            .live_read_parent(user_id, tenant_id, client_id, now)
            .await?
        else {
            return Ok(None);
        };
        self.live_write_child_of(user_id, tenant_id, &parent.id, now)
            .await
    }

    /// The agent-write detail of the write child under parent grant
    /// `parent_id` of `user_id` in `tenant_id` when it is live at `now`;
    /// `None` when the parent holds none, or only a revoked or expired one.
    ///
    /// # Errors
    /// A database error when the child cannot be read, an internal one when
    /// its stored detail does not read.
    pub async fn live_write_child_of(
        &self,
        user_id: &str,
        tenant_id: &str,
        parent_id: &str,
        now: Timestamp,
    ) -> AppResult<Option<ResolvedAgentWrite>> {
        let child = self
            .oauth2_server
            .find_write_child_grant(user_id, tenant_id, parent_id)
            .await?
            .filter(|child| child.is_live_at(now));
        Ok(child
            .and_then(|child| child.authorization_details)
            .as_deref()
            .map(GrantDocument::from_document)
            .transpose()?
            .and_then(GrantDocument::agent_write))
    }

    /// The client's live read grant the athlete gave in `tenant_id`, most
    /// recent first: the parent a step-up or a write child sits under. An
    /// agent-write profile grant is never one.
    ///
    /// # Errors
    /// A database error when the grants cannot be read.
    pub async fn live_read_parent(
        &self,
        user_id: &str,
        tenant_id: &str,
        client_id: &str,
        now: Timestamp,
    ) -> AppResult<Option<OAuthClientGrant>> {
        Ok(self
            .oauth2_server
            .list_client_grants(user_id, tenant_id)
            .await?
            .into_iter()
            .filter(|grant| {
                grant.client_id == client_id
                    && grant.scope != AGENT_WRITE_SCOPE
                    && grant.is_live_at(now)
            })
            .max_by_key(|grant| grant.granted_at))
    }

    /// The scope an authorization asking `details` and `write` carries.
    ///
    /// [`AGENT_WRITE_SCOPE`] for a profile grant (binding A), which reads nothing and opens no
    /// tool; `scope` otherwise, a package child's code naming its parent's.
    pub(super) fn agent_write_scope(
        scope: String,
        details: Option<&ResolvedDetails>,
        write: Option<&ResolvedAgentWrite>,
    ) -> String {
        match (details, write) {
            (None, Some(write)) if write.sender_constraint() == SenderConstraint::Dpop => {
                AGENT_WRITE_SCOPE.to_owned()
            }
            _ => scope,
        }
    }
}
