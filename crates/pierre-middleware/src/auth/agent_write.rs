// ABOUTME: Admission at the agent-write endpoint: an agent_write token bound to that resource, proven by DPoP, under a live grant
// ABOUTME: Its grant's hour metered by the token's own grant; every other credential refused before anything is spent

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The agent-write endpoint's door.
//!
//! Owl PDPP §5.1, §5.3; carnet#1544, plan revision 21 §21.6.
//!
//! It takes one credential: an `agent_write` access token, audience-bound
//! to the agent-write resource exactly, presented under `DPoP` with a proof
//! of its key, naming a live agent-write grant. A session, an API key, a
//! personal MCP token, a read token and a Bearer agent-write token are all
//! refused before the request reads or spends anything.

use dravr_tronc::dates::{CivilDate, Timestamp, Zone};
use pierre_auth::auth::{Claims, AGENT_WRITE_TOKEN_KIND};
use pierre_auth::dpop::{DpopContext, PresentedScheme};
use pierre_auth::oauth2_server::authorization_details::{
    athlete_zone, GrantDocument, ResolvedAgentWrite,
};
use pierre_auth::rate_limiting::{
    admit_agent_write_request, calculate_grant_budget, grant_window_start, RequestBudget,
};
use pierre_auth::user_status::Credential;
use pierre_core::errors::{AppError, ErrorCode};
use pierre_core::models::AGENT_WRITE_SCOPE;
use tracing::warn;
use uuid::Uuid;

use super::dpop_binding::{jwt_credential, Presented};
use super::outcome::{refusal, Refused};
use super::{record_jwt_usage_for_request, token_user_id, AuthRefusal, McpAuthMiddleware};
use crate::rate_limiting::{enforce_request_budget, log_budget_refusal};

/// What a request to the agent-write endpoint was admitted under.
#[derive(Debug, Clone)]
pub struct AgentWriteAdmission {
    /// The athlete the records are proposed to.
    pub user_id: Uuid,
    /// The athlete's tenant the grant was given in.
    pub tenant_id: String,
    /// The registered client that holds the grant.
    pub client_id: String,
    /// The agent-write grant the token names.
    pub client_grant_id: String,
    /// The grant's terms: its targets, rate and lifetime.
    pub detail: ResolvedAgentWrite,
    /// The athlete's time zone, which their civil dates are read in.
    pub zone: Zone,
}

impl AgentWriteAdmission {
    /// The athlete's civil date at `now`: the latest date a record may carry.
    #[must_use]
    pub fn today(&self, now: Timestamp) -> CivilDate {
        self.zone.date_at(now)
    }
}

/// The `jwt_usage` endpoint an agent-write endpoint request is counted under.
const AGENT_WRITE_ENDPOINT: &str = "http:agent_write";

/// The refusal of a credential that is not an agent-write token.
fn kind_refused() -> AppError {
    AppError::new(
        ErrorCode::PermissionDenied,
        "token_kind_unauthorized: the agent-write endpoint takes only an agent_write token",
    )
}

impl McpAuthMiddleware {
    /// Admit a request to the agent-write endpoint, known by `resources`.
    ///
    /// The token must be a JWT audience-bound to one of `resources`, of kind
    /// `agent_write`, presented as `DPoP` with a valid proof (`dpop`), its
    /// athlete in good standing and the grant it names live and unexpired.
    /// The grant's `requests_per_hour`, when it names one, is metered on the
    /// token's own grant, and the request is counted against it.
    ///
    /// # Errors
    ///
    /// - `AuthInvalid` (401) for a missing, malformed, foreign-audience or
    ///   expired token, a proof that fails, or a grant revoked or expired;
    /// - `PermissionDenied` (403) `token_kind_unauthorized` for any other
    ///   kind of credential;
    /// - 429 when the grant's hour is spent;
    /// - a database error when the grant cannot be read.
    pub async fn authenticate_agent_write_request(
        &self,
        auth_header: Option<&str>,
        resources: &[&str],
        dpop: Option<&DpopContext<'_>>,
    ) -> Result<AgentWriteAdmission, AuthRefusal> {
        let Some(header) = auth_header else {
            return Err(AuthRefusal::from(AppError::auth_invalid(
                "The agent-write endpoint needs an Authorization header",
            )));
        };
        let Some((token, scheme)) = jwt_credential(header) else {
            return Err(AuthRefusal::from(kind_refused()));
        };
        let claims = self
            .auth_manager
            .validate_audience_token_detailed(token, &self.jwks_manager, resources)
            .map_err(|e| {
                AuthRefusal::from(AppError::auth_invalid(format!(
                    "JWT validation failed: {e}"
                )))
            })?;
        let user_id = token_user_id(&claims).map_err(AuthRefusal::from)?;
        // The kind before the proof: a read token or a session never reaches
        // the binding rules here.
        if claims.pdpp_token_kind() != Some(AGENT_WRITE_TOKEN_KIND) {
            warn!(user_id = %user_id, "Agent-write endpoint refused a token of another kind");
            return Err(AuthRefusal::from(kind_refused()));
        }
        // An agent-write token is always key-bound (PDPP §5.1): one carrying
        // no key, or presented as Bearer, is refused.
        if claims.cnf.is_none() || scheme != PresentedScheme::Dpop {
            return Err(AuthRefusal {
                caller: Some(user_id),
                error: AppError::auth_invalid("An agent_write token is presented under DPoP"),
                dpop_error: Some("invalid_token"),
            });
        }
        self.require_dpop_binding(&claims, token, Presented { scheme, dpop })
            .await
            .map_err(refusal)?;
        self.admit_agent_write(&claims, user_id)
            .await
            .map_err(|refused| refusal(refused.of_caller(user_id)))
    }

    /// The live grant `claims` names, its hour unspent: what a verified
    /// agent-write token is admitted under.
    async fn admit_agent_write(
        &self,
        claims: &Claims,
        user_id: Uuid,
    ) -> Result<AgentWriteAdmission, Refused> {
        let user = self
            .standing_account(user_id, Credential::AgentWrite)
            .await?;
        let (Some(client_id), Some(client_grant_id)) =
            (claims.client_id.clone(), claims.client_grant_id.clone())
        else {
            return Err(Refused::from(AppError::auth_invalid(
                "This agent_write token names no grant; authorize the application again",
            )));
        };
        let tenant_id = match claims.active_tenant_id.clone() {
            Some(tenant_id) => tenant_id,
            None => self
                .repos
                .tenants
                .first_for_user(user_id)
                .await?
                .map(|tenant| tenant.to_string())
                .ok_or_else(|| AppError::auth_invalid("The athlete belongs to no tenant"))?,
        };
        let now = Timestamp::now();
        let standing = self
            .repos
            .oauth2_server
            .client_grant_standing(&user_id.to_string(), &tenant_id, client_id.as_str())
            .await?;
        let grant = standing
            .grants
            .iter()
            .filter(|grant| grant.expires_at.is_none_or(|expires_at| now < expires_at))
            .find(|grant| grant.id == client_grant_id && grant.scope == AGENT_WRITE_SCOPE)
            .ok_or_else(|| {
                warn!(
                    user_id = %user_id,
                    client_id = %client_id,
                    client_grant_id = %client_grant_id,
                    "Agent-write token refused: its grant was revoked or expired"
                );
                AppError::auth_invalid(
                    "grant_revoked: the athlete withdrew this application's write access, or it expired",
                )
            })?;
        let detail = grant
            .authorization_details
            .as_deref()
            .map(GrantDocument::from_document)
            .transpose()?
            .and_then(GrantDocument::agent_write)
            .ok_or_else(|| {
                AppError::auth_invalid("This grant carries no agent-write terms; authorize again")
            })?;
        match detail.rate().requests_per_hour {
            Some(limit) => {
                self.admit_grant_hour(user_id, &client_grant_id, limit, now)
                    .await?;
            }
            // No hour to meter: the request is counted as any other is.
            None => {
                record_jwt_usage_for_request(
                    &self.repos,
                    user.id,
                    Some(&client_grant_id),
                    AGENT_WRITE_ENDPOINT,
                    "AGENT_WRITE",
                )
                .await;
            }
        }
        Ok(AgentWriteAdmission {
            user_id,
            tenant_id,
            client_id,
            client_grant_id,
            detail,
            zone: athlete_zone(user.timezone.as_deref()),
        })
    }

    /// Admit this request under agent-write grant `client_grant_id`'s hourly
    /// `limit`, counted as it is admitted: the meter binding B shares
    /// ([`admit_agent_write_request`]).
    ///
    /// # Errors
    /// `Refused::OverBudget` when the hour is spent, the 429 its
    /// `Retry-After` comes from; a database error when the hour cannot be
    /// read or the request counted, which refuses it.
    async fn admit_grant_hour(
        &self,
        user_id: Uuid,
        client_grant_id: &str,
        limit: u32,
        now: Timestamp,
    ) -> Result<(), Refused> {
        let budget = admit_agent_write_request(
            self.repos.usage.as_ref(),
            user_id,
            client_grant_id,
            AGENT_WRITE_ENDPOINT,
            limit,
            now,
        )
        .await?;
        enforce_request_budget(budget, now).map_err(|error| {
            log_budget_refusal(
                budget,
                &user_id.to_string(),
                "grant_requests_per_hour",
                "http",
            );
            Refused::OverBudget {
                budget,
                error,
                caller: user_id,
            }
        })
    }

    /// The hourly request budget `limit` of grant `client_grant_id`, refused
    /// when spent: the 429 its `Retry-After` comes from.
    ///
    /// # Errors
    /// `Refused::OverBudget` when the hour is spent; a database error when
    /// its usage cannot be read, which refuses the request.
    pub(super) async fn enforce_grant_hour(
        &self,
        user_id: Uuid,
        client_grant_id: &str,
        limit: u32,
        now: Timestamp,
    ) -> Result<RequestBudget, Refused> {
        let usage = self
            .repos
            .usage
            .get_grant_window_usage(user_id, client_grant_id, grant_window_start(now))
            .await?;
        let budget = calculate_grant_budget(limit, &usage, now);
        enforce_request_budget(budget, now).map_err(|error| {
            log_budget_refusal(
                budget,
                &user_id.to_string(),
                "grant_requests_per_hour",
                "http",
            );
            Refused::OverBudget {
                budget,
                error,
                caller: user_id,
            }
        })?;
        Ok(budget)
    }
}
