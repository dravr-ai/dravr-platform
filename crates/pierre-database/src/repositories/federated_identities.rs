// ABOUTME: The external sign-in identities (a Google or Apple account id) each account is reached by — trait, statements and body
// ABOUTME: One SQL text per operation; each backend shell supplies how it binds a uuid and reads one back as text

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Federated identities, written once.
//!
//! A row links `(provider, subject)` — `("google.com", <Google sub>)` — to
//! the account it signs in to. The primary key makes one identity reach one
//! account; a repeat link is a no-op. `user_id` is a `uuid` on Postgres and
//! `TEXT` on `SQLite`, so it binds through the macro's `$bind_id` and reads
//! back through `$text` (`::text` on Postgres, empty on `SQLite`).
//!
//! A row may also hold the provider's refresh token (Apple's), sealed under
//! the data key with an AAD naming the row ([`federated_refresh_token_aad`]),
//! so the account's deletion can revoke the authorization at the provider.
//! It is sealed from its first write; no plaintext was ever stored there.

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use secrecy::SecretString;
use uuid::Uuid;

#[cfg(doc)]
use crate::backends::shared::key_material::federated_refresh_token_aad;

/// A provider refresh token an account holds, opened.
#[derive(Debug, Clone)]
pub struct HeldProviderToken {
    /// The provider (`apple.com`)
    pub provider: String,
    /// The account id at the provider the token belongs to
    pub subject: String,
    /// The refresh token itself
    pub token: SecretString,
}

/// The external sign-in identities an account is reached by.
///
/// Distinct from `users.firebase_uid`, which holds the Firebase UID Firebase
/// mints: the subject here is the identity provider's own account id, the
/// same whichever path (Firebase in the web app, or the authorization
/// server's direct Google sign-in) proved it.
#[async_trait]
pub trait FederatedIdentityRepository: Send + Sync {
    /// The account `(provider, subject)` is linked to, if any.
    async fn user_for_subject(&self, provider: &str, subject: &str) -> AppResult<Option<Uuid>>;
    /// The subject `user_id` is linked to at `provider`, if any.
    async fn subject_for_user(&self, user_id: Uuid, provider: &str) -> AppResult<Option<String>>;
    /// Link `(provider, subject)` to `user_id`. Returns `false`, changing
    /// nothing, when that identity is already linked (to any account).
    async fn link_subject(&self, user_id: Uuid, provider: &str, subject: &str) -> AppResult<bool>;
    /// Record `token`, sealed, on the link of `(provider, subject)` to
    /// `user_id`, replacing any earlier one. Returns `false`, changing
    /// nothing, when that identity is not linked to `user_id`.
    async fn set_refresh_token(
        &self,
        user_id: Uuid,
        provider: &str,
        subject: &str,
        token: &SecretString,
    ) -> AppResult<bool>;
    /// Every provider refresh token `user_id`'s links hold, opened, by
    /// provider and subject.
    async fn refresh_tokens_for_user(&self, user_id: Uuid) -> AppResult<Vec<HeldProviderToken>>;
    /// Remove the link of `(provider, subject)` and the refresh token it
    /// holds, when that link was made before `linked_before`.
    ///
    /// The account it reached stays. Returns that account, or `None` when no
    /// such link exists (a repeat is a no-op) or it was made at or after
    /// `linked_before`: a provider's word about an authorization says
    /// nothing about a link made after it was issued. The check and the
    /// delete are one statement, so a re-link cannot slip between them.
    async fn unlink_subject(
        &self,
        provider: &str,
        subject: &str,
        linked_before: Timestamp,
    ) -> AppResult<Option<Uuid>>;
}

/// Record a sealed refresh token on one link of one account.
pub(crate) const SET_REFRESH_TOKEN_SQL: &str = r"
            UPDATE user_federated_identities SET refresh_token = $1
            WHERE provider = $2 AND subject = $3 AND user_id = $4
            ";

/// The links of one account that hold a refresh token.
pub(crate) const REFRESH_TOKENS_FOR_USER_SQL: &str = r"
            SELECT provider, subject, refresh_token FROM user_federated_identities
            WHERE user_id = $1 AND refresh_token IS NOT NULL
            ORDER BY provider, subject
            ";

/// Link an identity; a repeat affects zero rows.
pub(crate) const LINK_SUBJECT_SQL: &str = r"
            INSERT INTO user_federated_identities (provider, subject, user_id, created_at)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (provider, subject) DO NOTHING
            ";

/// The account an identity is linked to.
macro_rules! user_for_subject_sql {
    ($text:literal) => {
        concat!(
            "SELECT user_id",
            $text,
            " AS user_id FROM user_federated_identities WHERE provider = $1 AND subject = $2"
        )
    };
}
pub(crate) use user_for_subject_sql;

/// Remove one identity's link made before a time, naming the account it
/// reached. `created_at` is a `TIMESTAMPTZ` on Postgres and, on `SQLite`,
/// the UTC RFC 3339 text a bound `Timestamp` writes, which sorts as text
/// in time order, as the bound cut-off compares.
macro_rules! unlink_subject_sql {
    ($text:literal) => {
        concat!(
            "DELETE FROM user_federated_identities",
            " WHERE provider = $1 AND subject = $2 AND created_at < $3",
            " RETURNING user_id",
            $text,
            " AS user_id"
        )
    };
}
pub(crate) use unlink_subject_sql;

/// The identity an account holds at one provider; the oldest when there are several.
pub(crate) const SUBJECT_FOR_USER_SQL: &str = r"
            SELECT subject FROM user_federated_identities
            WHERE user_id = $1 AND provider = $2
            ORDER BY created_at ASC
            LIMIT 1
            ";

/// Emit the whole [`FederatedIdentityRepository`] implementation for one
/// backend type. `$bind_id` turns a `Uuid` into what that backend's
/// `user_id` column accepts; `$text` reads it back as text. The invoking
/// shell must `use` every const, macro and type the body names.
macro_rules! impl_federated_identity_repository {
    ($ty:ty, $bind_id:path, $text:literal) => {
        #[async_trait::async_trait]
        impl FederatedIdentityRepository for $ty {
            async fn user_for_subject(
                &self,
                provider: &str,
                subject: &str,
            ) -> AppResult<Option<Uuid>> {
                let row = sqlx::query(user_for_subject_sql!($text))
                    .bind(provider)
                    .bind(subject)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to look up federated identity: {e}"))
                    })?;
                row.map(|row| {
                    let text: String = row.try_get("user_id").map_err(|e| {
                        AppError::database(format!("user_federated_identities user_id: {e}"))
                    })?;
                    Uuid::parse_str(&text).map_err(|e| {
                        AppError::database(format!("Invalid federated identity user_id: {e}"))
                    })
                })
                .transpose()
            }

            async fn subject_for_user(
                &self,
                user_id: Uuid,
                provider: &str,
            ) -> AppResult<Option<String>> {
                let row = sqlx::query(SUBJECT_FOR_USER_SQL)
                    .bind($bind_id(user_id))
                    .bind(provider)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read federated identity: {e}"))
                    })?;
                row.map(|row| {
                    row.try_get("subject").map_err(|e| {
                        AppError::database(format!("user_federated_identities subject: {e}"))
                    })
                })
                .transpose()
            }

            async fn link_subject(
                &self,
                user_id: Uuid,
                provider: &str,
                subject: &str,
            ) -> AppResult<bool> {
                let result = sqlx::query(LINK_SUBJECT_SQL)
                    .bind(provider)
                    .bind(subject)
                    .bind($bind_id(user_id))
                    .bind(Timestamp::now())
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to link federated identity: {e}"))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn set_refresh_token(
                &self,
                user_id: Uuid,
                provider: &str,
                subject: &str,
                token: &SecretString,
            ) -> AppResult<bool> {
                let sealed = self.encrypt_data_with_aad(
                    SealDomain::Stored(StoredSecretKind::FederatedRefreshToken),
                    token.expose_secret(),
                    &federated_refresh_token_aad(provider, subject, &user_id.to_string()),
                )?;
                let result = sqlx::query(SET_REFRESH_TOKEN_SQL)
                    .bind(&sealed)
                    .bind(provider)
                    .bind(subject)
                    .bind($bind_id(user_id))
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to record a federated identity's refresh token: {e}"
                        ))
                    })?;
                Ok(result.rows_affected() > 0)
            }

            async fn unlink_subject(
                &self,
                provider: &str,
                subject: &str,
                linked_before: Timestamp,
            ) -> AppResult<Option<Uuid>> {
                let row = sqlx::query(unlink_subject_sql!($text))
                    .bind(provider)
                    .bind(subject)
                    .bind(linked_before)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to unlink federated identity: {e}"))
                    })?;
                row.map(|row| {
                    let text: String = row.try_get("user_id").map_err(|e| {
                        AppError::database(format!("user_federated_identities user_id: {e}"))
                    })?;
                    Uuid::parse_str(&text).map_err(|e| {
                        AppError::database(format!("Invalid federated identity user_id: {e}"))
                    })
                })
                .transpose()
            }

            async fn refresh_tokens_for_user(
                &self,
                user_id: Uuid,
            ) -> AppResult<Vec<HeldProviderToken>> {
                let rows = sqlx::query(REFRESH_TOKENS_FOR_USER_SQL)
                    .bind($bind_id(user_id))
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to read federated identity refresh tokens: {e}"
                        ))
                    })?;
                let column = |name: &str, e: sqlx::Error| {
                    AppError::database(format!("user_federated_identities {name}: {e}"))
                };
                rows.iter()
                    .map(|row| {
                        let provider: String =
                            row.try_get("provider").map_err(|e| column("provider", e))?;
                        let subject: String =
                            row.try_get("subject").map_err(|e| column("subject", e))?;
                        let sealed: String = row
                            .try_get("refresh_token")
                            .map_err(|e| column("refresh_token", e))?;
                        let token = decrypt_stored_secret(
                            self,
                            StoredSecretKind::FederatedRefreshToken,
                            &sealed,
                            &federated_refresh_token_aad(&provider, &subject, &user_id.to_string()),
                        )?;
                        Ok(HeldProviderToken {
                            provider,
                            subject,
                            token: SecretString::from(token),
                        })
                    })
                    .collect()
            }
        }
    };
}
pub(crate) use impl_federated_identity_repository;
