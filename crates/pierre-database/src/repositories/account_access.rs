// ABOUTME: What lets a holder into an account besides its tokens: the browser that chose its password, and its session cut-off
// ABOUTME: One SQL body for both backends; each shell supplies the uuid codec the users table needs

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use pierre_core::errors::AppResult;
use uuid::Uuid;

/// The sign-in facts of one account that its [`User`](pierre_core::models::User)
/// row does not carry to callers.
///
/// Every statement is keyed by the account alone: `users` has no `tenant_id`,
/// and a code opens the account from whichever workspace it was issued in, so
/// spending one workspace's would leave the others live.
#[async_trait]
pub trait AccountAccessRepository: Send + Sync {
    /// Record which browser chose the account's password: the hash of the
    /// secret it keeps, or a word when none is known.
    async fn set_password_browser(&self, user_id: Uuid, browser: &str) -> AppResult<()>;

    /// What [`Self::set_password_browser`] recorded; `None` for an account
    /// no stranger's sign-up opened, or a deleted one.
    async fn password_browser(&self, user_id: Uuid) -> AppResult<Option<String>>;

    /// Replace the account's password by `password_marker`, which no password
    /// verifies against, drop its Firebase link, and record `browser` in
    /// place of the one that chose it.
    async fn discard_password(
        &self,
        user_id: Uuid,
        password_marker: &str,
        browser: Option<&str>,
    ) -> AppResult<()>;

    /// Refuse the account's first-party sessions issued before `epoch_seconds`.
    /// A later instant already recorded stays.
    async fn end_sessions_before(&self, user_id: Uuid, epoch_seconds: i64) -> AppResult<()>;

    /// The instant [`Self::end_sessions_before`] recorded, if any.
    async fn sessions_end_before(&self, user_id: Uuid) -> AppResult<Option<i64>>;

    /// Spend every authorization code issued for the account and not yet
    /// redeemed, whatever client it was for. Returns how many there were.
    async fn spend_auth_codes(&self, user_id: Uuid) -> AppResult<u64>;

    /// Spend every code minted on the account to pair a chat with it and not
    /// yet used, whatever channel it was for.
    async fn spend_pairing_codes(&self, user_id: Uuid) -> AppResult<()>;
}

pub(crate) const SET_PASSWORD_BROWSER_SQL: &str =
    "UPDATE users SET password_browser_hash = $2 WHERE id = $1";

pub(crate) const PASSWORD_BROWSER_SQL: &str =
    "SELECT password_browser_hash FROM users WHERE id = $1";

pub(crate) const DISCARD_PASSWORD_SQL: &str = "UPDATE users SET password_hash = $2, \
     firebase_uid = NULL, password_browser_hash = $3 WHERE id = $1";

pub(crate) const END_SESSIONS_BEFORE_SQL: &str = "UPDATE users SET sessions_end_before = $2 \
     WHERE id = $1 AND (sessions_end_before IS NULL OR sessions_end_before < $2)";

pub(crate) const SESSIONS_END_BEFORE_SQL: &str =
    "SELECT sessions_end_before FROM users WHERE id = $1";

/// `oauth2_auth_codes.user_id` is text on both backends.
pub(crate) const SPEND_AUTH_CODES_SQL: &str =
    "UPDATE oauth2_auth_codes SET used = TRUE WHERE user_id = $1 AND used = FALSE";

pub(crate) const SPEND_PAIRING_CODES_SQL: &str =
    "UPDATE messaging_link_states SET used = TRUE WHERE user_id = $1 AND used = FALSE";

/// Emit the whole [`AccountAccessRepository`] implementation for one backend
/// type, `$ids` being its [`uuid_columns`](super::uuid_columns) codec. The
/// body names its statements and types unqualified, so the invoking shell
/// must `use` every one of them.
macro_rules! impl_account_access_repository {
    ($ty:ty, $ids:ident) => {
        #[async_trait::async_trait]
        impl AccountAccessRepository for $ty {
            async fn set_password_browser(&self, user_id: Uuid, browser: &str) -> AppResult<()> {
                sqlx::query(SET_PASSWORD_BROWSER_SQL)
                    .bind($ids::bind(user_id))
                    .bind(browser)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to record a password's browser: {e}"))
                    })?;
                Ok(())
            }

            async fn password_browser(&self, user_id: Uuid) -> AppResult<Option<String>> {
                let row = sqlx::query(PASSWORD_BROWSER_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a password's browser: {e}"))
                    })?;
                let Some(row) = row else {
                    return Ok(None);
                };
                row.try_get("password_browser_hash")
                    .map_err(|e| AppError::database(format!("users password_browser_hash: {e}")))
            }

            async fn discard_password(
                &self,
                user_id: Uuid,
                password_marker: &str,
                browser: Option<&str>,
            ) -> AppResult<()> {
                sqlx::query(DISCARD_PASSWORD_SQL)
                    .bind($ids::bind(user_id))
                    .bind(password_marker)
                    .bind(browser)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to discard a password: {e}"))
                    })?;
                Ok(())
            }

            async fn end_sessions_before(
                &self,
                user_id: Uuid,
                epoch_seconds: i64,
            ) -> AppResult<()> {
                sqlx::query(END_SESSIONS_BEFORE_SQL)
                    .bind($ids::bind(user_id))
                    .bind(epoch_seconds)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to end an account's sessions: {e}"))
                    })?;
                Ok(())
            }

            async fn sessions_end_before(&self, user_id: Uuid) -> AppResult<Option<i64>> {
                let row = sqlx::query(SESSIONS_END_BEFORE_SQL)
                    .bind($ids::bind(user_id))
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a session cut-off: {e}"))
                    })?;
                let Some(row) = row else {
                    return Ok(None);
                };
                row.try_get("sessions_end_before")
                    .map_err(|e| AppError::database(format!("users sessions_end_before: {e}")))
            }

            async fn spend_auth_codes(&self, user_id: Uuid) -> AppResult<u64> {
                let spent = sqlx::query(SPEND_AUTH_CODES_SQL)
                    .bind(user_id.to_string())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to spend authorization codes: {e}"))
                    })?;
                Ok(spent.rows_affected())
            }

            async fn spend_pairing_codes(&self, user_id: Uuid) -> AppResult<()> {
                sqlx::query(SPEND_PAIRING_CODES_SQL)
                    .bind($ids::bind(user_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to spend chat pairing codes: {e}"))
                    })?;
                Ok(())
            }
        }
    };
}
pub(crate) use impl_account_access_repository;
