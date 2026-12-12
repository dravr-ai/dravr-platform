// ABOUTME: An authorization request's RFC 9396 details, resolved against the resource its tokens are for
// ABOUTME: A preset grant reads from the platform's own MCP or A2A resource; the details a grant stored are what its tokens echo
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::models::OAuthClientGrant;
use tracing::error;

use super::OAuth2AuthorizationServer;
use crate::oauth2_server::authorization_details::{
    parse_authorization_details, resolve, GrantDocument, ResolvedAgentWrite, ResolvedDetails,
    Stream,
};
use crate::oauth2_server::models::{AuthorizeRequest, OAuth2Error};
use crate::oauth2_server::step_up_scope::{agent_write_details, one_off_details, StepUpScope};

/// The refusal of a step-up preset while the step-up screen is not offered.
const STEP_UP_NOT_OFFERED: &str = "step-up is not offered yet";

/// What a request's RFC 9396 details ask for, resolved and bound.
#[derive(Debug, Default)]
pub struct RequestDetails {
    /// The preset read grant; `None` when the request asks none
    pub details: Option<ResolvedDetails>,
    /// The records the client asks to propose; `None` when it asks none
    pub agent_write: Option<ResolvedAgentWrite>,
}

impl OAuth2AuthorizationServer {
    /// The resources a preset grant on a request bound to `resource` may read
    /// from: that resource when it is the platform's own MCP or A2A resource,
    /// every MCP origin when the request names none, nothing for a satellite.
    pub(super) fn preset_sources<'a>(&'a self, resource: Option<&'a str>) -> Vec<&'a str> {
        match resource {
            Some(resource) if self.is_platform_resource(Some(resource)) => vec![resource],
            Some(_) => Vec::new(),
            None => self.resources.iter().map(String::as_str).collect(),
        }
    }

    /// What a request asks for in RFC 9396 details, resolved for tokens bound
    /// to `resource`: its step-up scope's when it names one, else its own
    /// `authorization_details` ([`Self::resolve_request_details`]).
    ///
    /// A read step-up is the one-off question over its streams
    /// ([`Self::one_off_request`]), read from the first source a preset on
    /// `resource` reads; a write step-up is the agent-write detail over its
    /// streams.
    ///
    /// # Errors
    /// `invalid_request` for a request naming both a step-up scope and its
    /// own details; `invalid_scope` for a step-up on a resource no preset
    /// reads (a satellite's); `invalid_target` for a read bound to the
    /// agent-write resource; and as the details' own resolution refuses them.
    pub(super) fn requested_details(
        &self,
        step_up: Option<&StepUpScope>,
        request: &AuthorizeRequest,
        resource: Option<&str>,
    ) -> Result<RequestDetails, OAuth2Error> {
        let dpop_jkt = request.dpop_jkt.as_deref();
        let Some(step_up) = step_up else {
            return self.resolve_request_details(
                request.authorization_details.as_deref(),
                resource,
                dpop_jkt,
            );
        };
        if request
            .authorization_details
            .as_deref()
            .is_some_and(|raw| !raw.is_empty())
        {
            return Err(OAuth2Error::invalid_request(
                "a step-up scope and authorization_details cannot be asked together",
            ));
        }
        if let Some(write) = agent_write_details(step_up)? {
            return self.resolve_request_details(Some(&write), resource, dpop_jkt);
        }
        let source = self
            .preset_sources(resource)
            .first()
            .copied()
            .ok_or_else(|| {
                OAuth2Error::invalid_scope("a step-up is asked of the platform's own resource only")
            })?;
        // A read is never granted on the agent-write resource, as for any
        // request with details.
        self.bind_agent_write(None, true, resource, dpop_jkt)?;
        Ok(RequestDetails {
            details: Some(self.one_off_request(&step_up.streams, source)?),
            agent_write: None,
        })
    }

    /// The one-off question over `streams` read from `source`, resolved: what
    /// a read step-up asks, on the hosted consent screen and in the Dravr
    /// app (carnet#1833) alike.
    ///
    /// # Errors
    /// `invalid_authorization_details` while the step-up screen is not
    /// offered (its words are not in the catalogue), or as [`resolve`]
    /// refuses the question.
    pub fn one_off_request(
        &self,
        streams: &[Stream],
        source: &str,
    ) -> Result<ResolvedDetails, OAuth2Error> {
        let step_up = StepUpScope {
            scope: String::new(),
            streams: streams.to_vec(),
            writes: Vec::new(),
        };
        let requested = parse_authorization_details(&one_off_details(&step_up, source))?
            .data_access
            .ok_or_else(|| {
                OAuth2Error::server_error("Failed to build the one-off question's details")
            })?;
        // A step-up preset is granted only as a child of a live grant, after
        // a passkey confirmation (carnet#1544 slice 4b, carnet#1849); while
        // the step-up screen is not offered it is never resolved.
        if !self.step_up_offered {
            return Err(OAuth2Error::invalid_authorization_details(
                STEP_UP_NOT_OFFERED,
            ));
        }
        resolve(&requested, &[source])
    }

    /// The request's `authorization_details`, parsed and resolved for tokens bound to
    /// `resource`, an agent-write detail checked against the binding it asks for
    /// ([`Self::bind_agent_write`]).
    ///
    /// Empty when it asks for none.
    ///
    /// # Errors
    /// `invalid_authorization_details` as
    /// [`parse_authorization_details`] and [`resolve`] refuse them, and for
    /// a request bound to a satellite, whose tokens no preset governs;
    /// `invalid_target` as [`Self::bind_agent_write`] refuses the resource.
    fn resolve_request_details(
        &self,
        raw: Option<&str>,
        resource: Option<&str>,
        dpop_jkt: Option<&str>,
    ) -> Result<RequestDetails, OAuth2Error> {
        let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
            self.bind_agent_write(None, false, resource, dpop_jkt)?;
            return Ok(RequestDetails::default());
        };
        let parsed = parse_authorization_details(raw)?;
        let agent_write = self.bind_agent_write(
            parsed.agent_write,
            parsed.data_access.is_some(),
            resource,
            dpop_jkt,
        )?;
        let Some(requested) = parsed.data_access else {
            return Ok(RequestDetails {
                details: None,
                agent_write,
            });
        };
        // A step-up preset is granted only as a child of a live grant, after
        // a passkey confirmation (carnet#1544 slice 4b, carnet#1849); while the step-up screen is
        // not offered (its words are not in the catalogue) it is never
        // resolved here, so no consent grants it.
        if requested.requires_step_up() && !self.step_up_offered {
            return Err(OAuth2Error::invalid_authorization_details(
                STEP_UP_NOT_OFFERED,
            ));
        }
        let details = resolve(&requested, &self.preset_sources(resource))?;
        Ok(RequestDetails {
            details: Some(details),
            agent_write,
        })
    }
}

/// The details `grant` was approved for, as its tokens echo them; `None` for
/// a plain grant, or when no grant governs the token. A read grant echoes
/// its resolved preset, an agent-write grant its detail.
///
/// # Errors
/// `server_error` when a stored document does not read: a grant whose terms
/// are unknown mints nothing.
pub(super) fn granted_details(
    grant: Option<&OAuthClientGrant>,
) -> Result<Option<GrantDocument>, OAuth2Error> {
    grant
        .and_then(|grant| grant.authorization_details.as_deref())
        .map(|document| {
            GrantDocument::from_document(document).map_err(|e| {
                error!(error = %e, "A consent grant's authorization details do not read");
                OAuth2Error::server_error("Failed to read the consent grant")
            })
        })
        .transpose()
}
