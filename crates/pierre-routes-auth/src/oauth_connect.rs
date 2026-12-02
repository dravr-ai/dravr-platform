// ABOUTME: What a provider's OAuth callback owes once its grant is stored: one queued connect follow-up
// ABOUTME: The follow-up runs the backfill or the first read, then the connection's report, inside a request of its own

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The follow-ups of an OAuth connect (carnet#1155, carnet#1482, carnet#1352).
//!
//! A grant whose provider pushes its data (Garmin's Developer Program API)
//! has nothing to pull; any other grant is backfilled by the health sync, or
//! read on demand when the sync does not manage it. The connection's report,
//! which starts the grant's history walk, follows once those let go of the
//! connection. All of it is one [`ConnectFollowUp`], queued here and run by
//! [`crate::connect_follow_up::ConnectFollowUpRunner`].

use uuid::Uuid;

use crate::connect_follow_up::{queue_connect_follow_up, ConnectFollowUp, ConnectedBy};
use crate::AuthRoutesContext;

/// Queue what the OAuth connect of `provider` for `user_id` owes, now that
/// its grant is stored. A user id that is not one queues nothing.
pub(crate) async fn queue_connect_follow_ups(
    resources: &AuthRoutesContext,
    user_id: &str,
    provider: &str,
) {
    let Ok(user_id) = Uuid::parse_str(user_id) else {
        return;
    };
    queue_connect_follow_up(
        resources.connect_follow_ups.as_ref(),
        ConnectFollowUp::now(user_id, provider, ConnectedBy::OAuth),
    )
    .await;
}
