// ABOUTME: Records that an account is using Dravr: users.last_active, written at most once per window
// ABOUTME: Shared by the auth middleware and the OAuth refresh paths, so a refused-but-present athlete never reads as one who left
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::models::User;
use pierre_database::backends::UserRepository;
use tracing::warn;

/// How stale `users.last_active` may grow before a request writes it again,
/// in minutes.
///
/// The seat-reclaim sweeper counts idle time in days and the admin views show
/// "last seen", so five minutes is fine-grained for both while an athlete
/// whose client calls every second costs one write per window rather than one
/// per request.
pub const LAST_ACTIVE_REFRESH_MINUTES: i64 = 5;

/// Record that `user` is using Dravr.
///
/// `users.last_active` is how the admin "last seen" views and the Strava seat
/// reclaimer tell an athlete who uses Dravr from one who left. An athlete who
/// only reaches it through an MCP client (a Claude or `ChatGPT` connector's
/// `OAuth2` token, or an API key) never logs in again, so every authenticated
/// request is activity, and so is a client refused because its account owes
/// the legal acceptance: the person is in the accept loop, not gone. The row
/// is written only once the value `user` was read with is older than
/// [`LAST_ACTIVE_REFRESH_MINUTES`]. Best-effort: a failed write is logged and
/// the caller proceeds.
pub async fn note_activity(users: &dyn UserRepository, user: &User) {
    if Timestamp::now() - user.last_active < Elapsed::minutes(LAST_ACTIVE_REFRESH_MINUTES) {
        return;
    }
    if let Err(e) = users.update_last_active(user.id).await {
        warn!(
            user_id = %user.id,
            error = %e,
            "Failed to update last_active (activity tracking impacted)"
        );
    }
}
