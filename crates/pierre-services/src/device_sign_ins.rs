// ABOUTME: Whether the sign-in a phone registered for push under is still live: its session refresh family
// ABOUTME: The DeviceSignIns SPI every APNs push consults before it sends to a device (carnet#1857)

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The sign-ins behind the phones a push goes to (carnet#1857).
//!
//! The native app registers its device under the session it is signed in
//! with: the `session_refresh_tokens` family its JWT names
//! (`session_family`), which every refresh keeps. That family ends however
//! the sign-in does — the app signs out (`/api/auth/logout` revokes it), a
//! rotated-out token is replayed, the password changes or is reset (every
//! family of the user is revoked), or it lapses unused — so
//! one read at send time covers every path, expiry included, with no hook on
//! any of them. A device whose family is not live is deactivated by the push
//! and never sent to. An account that is suspended or pending is not pushed
//! at all, its devices kept, so lifting the suspension restores the push.
//! So is an account refused for the Terms it owes ([`send_held`],
//! carnet#1081): accepting them restores the push.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_auth::user_status;
use pierre_core::errors::AppResult;
use pierre_database::RepositoryRegistry;
use pierre_notifications::DeviceSignIns;
use uuid::Uuid;

use crate::legal_acceptance::send_held;

/// [`DeviceSignIns`] over the first-party session refresh families.
pub struct SessionFamilies {
    /// The server's one registry, shared with every other service; the
    /// notification service holds this reader across concurrent dispatches.
    repos: Arc<RepositoryRegistry>,
}

impl SessionFamilies {
    /// Read the families through `repos`.
    #[must_use]
    pub const fn new(repos: Arc<RepositoryRegistry>) -> Self {
        Self { repos }
    }
}

impl fmt::Debug for SessionFamilies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionFamilies").finish_non_exhaustive()
    }
}

#[async_trait]
impl DeviceSignIns for SessionFamilies {
    async fn sign_in_live(&self, user_id: Uuid, grant_id: &str) -> AppResult<bool> {
        self.repos
            .session_refresh_tokens
            .family_live(grant_id, user_id, Timestamp::now())
            .await
    }

    /// Open when the account exists, is active and passes the account-status
    /// gate every authenticated request passes: a suspended or pending
    /// account is not pushed, nor one refused for the Terms it owes
    /// ([`send_held`], which fails open as every proactive send does).
    async fn account_open(&self, user_id: Uuid) -> AppResult<bool> {
        let active = self
            .repos
            .users
            .get_global(user_id)
            .await?
            .is_some_and(|user| {
                user.is_active && user_status::enforce_user_status(user.user_status).is_ok()
            });
        Ok(active && !send_held(&self.repos, user_id).await)
    }
}
