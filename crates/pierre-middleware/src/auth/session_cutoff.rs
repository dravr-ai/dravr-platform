// ABOUTME: Refuses a first-party session issued before the instant its account's sessions were ended
// ABOUTME: One check for the API middleware, the hosted OAuth pages and the routes a waiting account reaches

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_auth::auth::Claims;
use pierre_core::errors::{AppError, AppResult};
use pierre_database::RepositoryRegistry;
use tracing::info;
use uuid::Uuid;

/// Refuse the session `claims` carry when `user_id`'s sessions were ended
/// after it was issued.
///
/// A session is a signed token the server keeps no record of, so ending the
/// account's sessions is a date on the account that each one is held to.
///
/// # Errors
///
/// An authentication error for an ended session, and the repository error
/// when the date cannot be read.
pub async fn refuse_ended_session(
    repos: &RepositoryRegistry,
    claims: &Claims,
    user_id: Uuid,
) -> AppResult<()> {
    let ended_before = repos.account_access.sessions_end_before(user_id).await?;
    if ended_before.is_some_and(|instant| claims.iat < instant) {
        info!(user_id = %user_id, "Session refused: issued before the account's sessions were ended");
        return Err(AppError::auth_invalid("This session has ended"));
    }
    Ok(())
}
