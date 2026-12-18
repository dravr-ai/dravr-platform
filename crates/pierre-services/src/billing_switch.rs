// ABOUTME: Whether billing is open for an account: billing_launch.open, the account's own override first
// ABOUTME: Read by checkout, the plan catalogue, the monthly reply allowance and the free plan's tool-call cap
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The billing switch, read in one place for everything it gates.

use pierre_config::cohorts::BILLING_OPEN_KEY;
use pierre_core::errors::{AppError, AppResult, ErrorCode};
use pierre_runtime_context::{AdminConfigLookup, ConfigLookupScope};
use serde_json::{json, Value};
use tracing::{error, warn};
use uuid::Uuid;

/// Whether billing is open for `user_id`: `billing_launch.open`, the account's
/// own override first, then the system-wide value. `None` is a visitor who is
/// not signed in, who has only the system-wide one.
///
/// Only a stored `true` opens it. With no configuration service, no such
/// parameter or a value that is not a boolean, billing stays closed.
///
/// # Errors
///
/// Returns the configuration read's own error.
pub async fn billing_open(
    config: Option<&dyn AdminConfigLookup>,
    user_id: Option<Uuid>,
) -> AppResult<bool> {
    let Some(config) = config else {
        error!("admin configuration is unavailable; billing stays closed");
        return Ok(false);
    };
    let user = user_id.map(|id| id.to_string());
    let scope = ConfigLookupScope {
        user_id: user.as_deref(),
        tenant_id: None,
    };
    match config.get_value(BILLING_OPEN_KEY, scope).await? {
        Some(Value::Bool(open)) => Ok(open),
        other => {
            error!(value = ?other, "{BILLING_OPEN_KEY} is not a boolean; billing stays closed");
            Ok(false)
        }
    }
}

/// The refusal of a purchase, or of a plan choice, while billing is closed to
/// the account.
///
/// `details.reason` is `billing_closed`, which tells it apart from the other
/// 403s a checkout answers.
#[must_use]
pub fn closed_refusal() -> AppError {
    let mut refusal = AppError::new(
        ErrorCode::PermissionDenied,
        "Paid plans are not open for this account",
    );
    refusal.details = Some(Box::new(json!({ "reason": "billing_closed" })));
    refusal
}

/// [`billing_open`] for a limit, which a failed read must not turn on: an
/// unreadable switch is logged and read as closed.
pub(crate) async fn limits_apply(config: Option<&dyn AdminConfigLookup>, user_id: Uuid) -> bool {
    match billing_open(config, Some(user_id)).await {
        Ok(open) => open,
        Err(error) => {
            warn!(
                user_id = %user_id,
                error = %error,
                "the billing switch could not be read; the account's plan limits nothing this time"
            );
            false
        }
    }
}
