// ABOUTME: The 2FA step of a provider sign-in: a method choice, or a look at a phone prompt
// ABOUTME: Held one at a time per sign-in, so a look sent while a choice waits on the phone ends nothing
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use dravr_sciotte::wire::LoginOutcome;
use pierre_core::errors::AppError;
use pierre_providers::sciotte_error::to_app_error;
use serde::Deserialize;
use tracing::info;

use crate::sciotte::{continuation_failure, remote_login_to_response, LoginStep};
use crate::sciotte_caller::authenticate;
use crate::sciotte_cancel::{refuse_cancelled_attempt, refuse_cancelled_outcome, StepAttempt};
use crate::sciotte_step_hold::{end_step, hold_flow, HeldFlow, StepEnd};
use crate::AuthRoutesContext;

#[derive(Debug, Deserialize)]
pub(crate) struct SciotteSelectTwoFactorRequest {
    pub option_id: String,
    /// The sign-in window's attempt id, which a cancel names
    /// (`POST /api/providers/sciotte/cancel`); see [`crate::sciotte_cancel`].
    #[serde(default)]
    pub attempt_id: Option<String>,
}

/// Select a 2FA method for a pending login
pub(crate) async fn handle_sciotte_select_2fa(
    State(resources): State<AuthRoutesContext>,
    headers: HeaderMap,
    Json(request): Json<SciotteSelectTwoFactorRequest>,
) -> Result<Response, AppError> {
    let (user_id, tenant_id, link_context) = authenticate(
        &resources,
        &headers,
        Some("choose a provider sign-in's second factor"),
    )
    .await?;
    let attempt = StepAttempt::of_step(tenant_id, user_id, request.attempt_id.as_deref())?;
    refuse_cancelled_attempt(&resources.cache, attempt.as_ref()).await?;

    // ADR-021: the parked browser lives on the dedicated service; resume the
    // flow by its server-minted flow_id, which is also the only thing tying
    // that browser to this caller (see `require_remote_flow`). The remembered
    // provider names the platform for a *system* failure alert.
    //
    // One step at a time on the flow: a poll sent while this one waits on the
    // athlete's phone is told to look again, never sent to the service. The
    // flow is asked for first: a caller with none is told how their sign-in
    // ended (connected, turned down, still being checked, or lapsed) whatever
    // else is wrong.
    let (flow_id, provider) = match hold_flow(&resources.cache, tenant_id, user_id).await? {
        HeldFlow::Held { flow_id, provider } => (flow_id, provider),
        HeldFlow::AlreadyEnded(answer) => return Ok(answer),
    };
    let remote = match resources.provider_registry.require_sciotte_login_client() {
        Ok(remote) => remote,
        Err(unconfigured) => {
            end_step(
                &resources.cache,
                tenant_id,
                user_id,
                &flow_id,
                StepEnd::Open,
            )
            .await;
            return Err(unconfigured);
        }
    };
    info!(user_id = %user_id, option = %request.option_id, "Selecting session sign-in 2FA method (remote service)");
    let result = remote
        .select_2fa_keyed(
            &request.option_id,
            &flow_id,
            attempt.as_ref().map(StepAttempt::cancel_key),
        )
        .await;
    let cancelled =
        refuse_cancelled_outcome(&resources.cache, remote, attempt.as_ref(), Some(&flow_id)).await;
    let outcome = match (cancelled, result) {
        (Ok(()), Ok(outcome)) => outcome,
        (Err(cancelled), _) => {
            end_step(
                &resources.cache,
                tenant_id,
                user_id,
                &flow_id,
                StepEnd::Open,
            )
            .await;
            return Err(cancelled);
        }
        (Ok(()), Err(e)) => {
            end_step(
                &resources.cache,
                tenant_id,
                user_id,
                &flow_id,
                StepEnd::Open,
            )
            .await;
            return continuation_failure(
                &resources,
                user_id,
                tenant_id,
                &provider,
                "two_factor",
                &to_app_error(e),
            )
            .await;
        }
    };
    let authenticated = matches!(outcome, LoginOutcome::Authenticated { .. });
    let refused = match &outcome {
        LoginOutcome::Failed { reason } => Some(reason.clone()),
        _ => None,
    };
    let answer = remote_login_to_response(
        outcome,
        remote,
        &resources,
        user_id,
        tenant_id,
        LoginStep::Continuation {
            provider: &provider,
            attempt: attempt.as_ref(),
            flow_id: &flow_id,
        },
        link_context.as_ref(),
    )
    .await;
    // A phone that dropped this request looks again on its return: it is
    // told the account connected, or what the provider said, not that the
    // sign-in lapsed.
    let end = match (&refused, authenticated && answer.is_ok()) {
        (_, true) => StepEnd::Connected(&provider),
        (Some(reason), false) => StepEnd::Refused(reason),
        (None, false) => StepEnd::Open,
    };
    end_step(&resources.cache, tenant_id, user_id, &flow_id, end).await;
    answer
}
