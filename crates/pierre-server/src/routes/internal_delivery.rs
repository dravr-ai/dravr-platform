// ABOUTME: The gate every /internal/* Cloud Tasks delivery passes: the runner that expects it and its OIDC token
// ABOUTME: Answers 404 where work runs in-process, 401 for a missing or refused token, and the runner otherwise
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Verifying a Cloud Tasks delivery.
//!
//! Work a request starts and does not finish before it answers is queued on
//! the turn runner's Cloud Tasks queue and delivered back to an `/internal/*`
//! route of this service, so it runs inside a request of its own (carnet#1352).
//! Those routes have no other gate — the backend runs with invoker IAM off —
//! so the delivery's OIDC token is the whole authentication. Every
//! `/internal/*` route checks it here: the turn runner's deliveries through
//! [`verified_runner`], the archive import's steps, queued by their own
//! runner, through [`bearer_token`] and that runner's verifier.

use std::sync::Arc;

use axum::http::HeaderMap;
use pierre_core::errors::{AppError, AppResult};
use tracing::warn;

use crate::mcp::resources::ServerContext;
use crate::services::turn_runner::CloudTasksRunner;

/// The Cloud Tasks runner, once the delivery's bearer token is verified as
/// minted by Google for this service on behalf of the runner's identity.
///
/// `what` names the delivery in the refusal line.
///
/// # Errors
///
/// 404 where work runs in-process, so no delivery is expected; 401 for a
/// missing bearer token or one [`CloudTasksRunner::verify_delivery`] refuses;
/// an internal error when Google's signing keys could not be fetched, which
/// Cloud Tasks retries.
pub(crate) async fn verified_runner<'a>(
    resources: &'a ServerContext,
    headers: &HeaderMap,
    what: &'static str,
) -> AppResult<&'a Arc<CloudTasksRunner>> {
    let Some(runner) = resources.common.turn_runner.cloud_tasks() else {
        return Err(AppError::not_found(what));
    };
    runner.verify_delivery(bearer_token(headers, what)?).await?;
    Ok(runner)
}

/// The bearer token a delivery carries, for the verifier of the runner that
/// queued it.
///
/// `what` names the delivery in the refusal line.
///
/// # Errors
///
/// 401 when the request carries no `Authorization: Bearer` header.
pub(crate) fn bearer_token<'h>(headers: &'h HeaderMap, what: &'static str) -> AppResult<&'h str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| {
            warn!(delivery = what, "internal delivery carried no bearer token");
            AppError::auth_required()
        })
}
