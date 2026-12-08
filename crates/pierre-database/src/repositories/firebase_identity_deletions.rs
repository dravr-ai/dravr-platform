// ABOUTME: Repository trait, statements and shared body for the outbox of identities a deleted account left at providers
// ABOUTME: A Firebase uid still to delete at Google, or an Apple refresh token still to revoke; written once, emitted per backend

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Firebase identities still to delete (carnet#798).
//!
//! The account delete writes the account's Firebase uid here in its own
//! transaction (see `clear_user_in_transaction`), so the identity is never lost
//! between the commit and the call to Google. The post-commit attempt and the
//! sweep remove the row once Firebase confirms, and record each failure with
//! the time of the next attempt.
//!
//! The table carries neither `tenant_id` nor `user_id` by design: it outlives
//! the account and must not keep a pointer to it. Its key is the Firebase uid.
//!
//! The same outbox holds the Sign in with Apple revocations an account's
//! deletion could not confirm ([`IdentityCleanupKind::AppleRevocation`]):
//! the key column holds Apple's account id, `firebase_project` the Services
//! ID, and `sealed_token` the refresh token, sealed under an AAD naming the
//! row's kind and key ([`pending_revocation_token_aad`]). The deletion's own
//! transaction copies the token there from the account's link before the
//! link goes with the account.
use std::fmt::Display;

use async_trait::async_trait;
use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use secrecy::SecretString;

#[cfg(doc)]
use crate::backends::shared::key_material::pending_revocation_token_aad;

/// What one outbox row asks of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityCleanupKind {
    /// Delete the Firebase Authentication user at Google
    FirebaseIdentity,
    /// Revoke the Sign in with Apple refresh token at Apple
    AppleRevocation,
}

impl IdentityCleanupKind {
    /// The `kind` column value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FirebaseIdentity => "firebase",
            Self::AppleRevocation => "apple_revocation",
        }
    }
}

/// The Sign in with Apple revocations an account's deletion queues for retry.
///
/// The links whose revocation Apple did not confirm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedAppleRevocations {
    /// The Services ID the tokens were issued to.
    pub services_id: String,
    /// Apple's account id of each link to retry, with Apple's answer.
    pub subjects: Vec<(String, String)>,
    /// When the sweep first retries them.
    pub retry_at: Timestamp,
}

/// One Firebase identity still to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFirebaseDeletion {
    /// The Firebase Authentication uid; Apple's account id on an Apple row.
    pub firebase_uid: String,
    /// The Firebase project the uid belongs to; the Services ID on an Apple row.
    pub firebase_project: String,
    /// What the row asks of its provider.
    pub kind: IdentityCleanupKind,
    /// Failed attempts so far.
    pub attempts: i64,
    /// When the sweep may try again.
    pub next_attempt_at: Timestamp,
    /// The last attempt's failure.
    pub last_error: Option<String>,
}

/// The Firebase identity deletion outbox.
#[async_trait]
pub trait FirebaseIdentityDeletionRepository: Send + Sync {
    /// The rows of `kind` due at `now`, oldest attempt first, at most
    /// `limit`; an identity a live account holds again is never due.
    async fn due(
        &self,
        now: Timestamp,
        kind: IdentityCleanupKind,
        limit: i64,
    ) -> AppResult<Vec<PendingFirebaseDeletion>>;

    /// The refresh token a queued Apple revocation holds, opened; `None`
    /// when no Apple row exists for `subject`.
    async fn apple_revocation_token(&self, subject: &str) -> AppResult<Option<SecretString>>;

    /// Remove the row for `firebase_uid`: Firebase confirmed the identity is
    /// gone. Returns whether a row was removed.
    async fn complete(&self, firebase_uid: &str) -> AppResult<bool>;

    /// Record a failed attempt: bump the count, keep `error`, and hold the
    /// row until `next_attempt_at`. Returns the attempt count now recorded,
    /// or `None` when no row exists for the uid.
    async fn record_failure(
        &self,
        firebase_uid: &str,
        error: &str,
        next_attempt_at: Timestamp,
    ) -> AppResult<Option<i64>>;
}

/// Queue the Firebase identity of the user being deleted, inside the account
/// delete's transaction. `$1` is the user id (bound through the backend's
/// uuid codec), `$2` the Firebase project, `$3` now. Inserts nothing for an
/// account without a Firebase uid; a uid already queued stays as it is.
pub(crate) const QUEUE_FIREBASE_DELETION_SQL: &str = r"
            INSERT INTO firebase_identity_deletions
                (firebase_uid, firebase_project, attempts, next_attempt_at, last_error, created_at)
            SELECT firebase_uid, $2, 0, $3, NULL, $3
            FROM users
            WHERE id = $1 AND firebase_uid IS NOT NULL
            ON CONFLICT (firebase_uid) DO NOTHING
            ";

/// Queue one Sign in with Apple revocation in the account delete's transaction.
///
/// `$1` Apple's account id, `$2` the Services ID, `$3` the
/// time of the first retry, `$4` the sealed refresh token, `$5` Apple's
/// answer to the attempt that failed, `$6` now. A row already queued for
/// the same Apple account takes the newer token and starts over.
pub(crate) const QUEUE_APPLE_REVOCATION_SQL: &str = r"
            INSERT INTO firebase_identity_deletions
                (firebase_uid, firebase_project, attempts, next_attempt_at, last_error,
                 created_at, kind, sealed_token)
            VALUES ($1, $2, 1, $3, $5, $6, 'apple_revocation', $4)
            ON CONFLICT (firebase_uid) DO UPDATE
            SET firebase_project = excluded.firebase_project,
                attempts = excluded.attempts,
                next_attempt_at = excluded.next_attempt_at,
                last_error = excluded.last_error,
                sealed_token = excluded.sealed_token
            WHERE firebase_identity_deletions.kind = 'apple_revocation'
            ";

/// The sealed refresh token of the account's Apple link.
///
/// Read in the account delete's transaction before the link goes: `$1`
/// Apple's account id, `$2` the account (bound through the backend's uuid
/// codec).
pub(crate) const APPLE_LINK_TOKEN_SQL: &str = r"
            SELECT refresh_token FROM user_federated_identities
            WHERE provider = 'apple.com' AND subject = $1 AND user_id = $2
              AND refresh_token IS NOT NULL
            ";

/// The rows of kind `$2` due at `$1`, oldest first, capped at `$3`.
///
/// An identity a live account holds again is not due: the athlete signed in
/// with the same Google or Apple account before it was cleared, so it now
/// backs the new account (revoking at Apple would end that account's
/// authorization too). Its row waits, and becomes due again once that
/// account is deleted in turn.
pub(crate) const DUE_FIREBASE_DELETIONS_SQL: &str = r"
            SELECT firebase_uid, firebase_project, kind, attempts, next_attempt_at, last_error
            FROM firebase_identity_deletions
            WHERE next_attempt_at <= $1
              AND kind = $2
              AND NOT EXISTS (
                  SELECT 1 FROM users
                  WHERE firebase_identity_deletions.kind = 'firebase'
                    AND users.firebase_uid = firebase_identity_deletions.firebase_uid
              )
              AND NOT EXISTS (
                  SELECT 1 FROM user_federated_identities
                  WHERE firebase_identity_deletions.kind = 'apple_revocation'
                    AND user_federated_identities.provider = 'apple.com'
                    AND user_federated_identities.subject = firebase_identity_deletions.firebase_uid
              )
            ORDER BY next_attempt_at
            LIMIT $3
            ";

/// The sealed token of the Apple row for `$1`.
pub(crate) const APPLE_REVOCATION_TOKEN_SQL: &str = r"
            SELECT sealed_token FROM firebase_identity_deletions
            WHERE firebase_uid = $1 AND kind = 'apple_revocation' AND sealed_token IS NOT NULL
            ";

/// Remove the row for a uid Firebase no longer holds.
pub(crate) const COMPLETE_FIREBASE_DELETION_SQL: &str =
    "DELETE FROM firebase_identity_deletions WHERE firebase_uid = $1";

/// Count a failed attempt and hold the row until the next one.
pub(crate) const RECORD_FIREBASE_DELETION_FAILURE_SQL: &str = r"
            UPDATE firebase_identity_deletions
            SET attempts = attempts + 1, last_error = $2, next_attempt_at = $3
            WHERE firebase_uid = $1
            RETURNING attempts
            ";

/// The error for a column of this table that would not decode.
pub(crate) fn firebase_deletion_column_error(name: &str, e: impl Display) -> AppError {
    AppError::database(format!(
        "Failed to read firebase_identity_deletions.{name}: {e}"
    ))
}

/// The kind a `kind` column value names.
pub(crate) fn cleanup_kind(value: &str) -> AppResult<IdentityCleanupKind> {
    match value {
        "firebase" => Ok(IdentityCleanupKind::FirebaseIdentity),
        "apple_revocation" => Ok(IdentityCleanupKind::AppleRevocation),
        other => Err(firebase_deletion_column_error(
            "kind",
            format!("unknown kind {other}"),
        )),
    }
}

/// Copy the sealed refresh tokens of the queued Apple links into the outbox.
///
/// Inside the account delete's transaction (`$guard`) and before the account
/// row goes (its links cascade with it): each is opened under its link's
/// AAD and sealed again under the outbox row's. A link that holds no token
/// queues nothing. `$self` seals; `$ids` binds the account's uuid.
macro_rules! queue_apple_revocations_in_transaction {
    ($self:ident, $guard:ident, $ids:ident, $user_id:expr, $queued:expr) => {{
        let user_id: Uuid = $user_id;
        let queued: &QueuedAppleRevocations = $queued;
        let owner = user_id.to_string();
        for (subject, outcome) in &queued.subjects {
            let row = sqlx::query(APPLE_LINK_TOKEN_SQL)
                .bind(subject)
                .bind($ids::bind(user_id))
                .fetch_optional($guard.executor()?)
                .await
                .map_err(|e| {
                    AppError::database(format!("Failed to read an Apple link's refresh token: {e}"))
                })?;
            let Some(row) = row else { continue };
            let sealed: String = row.try_get("refresh_token").map_err(|e| {
                AppError::database(format!("user_federated_identities refresh_token: {e}"))
            })?;
            let token = decrypt_stored_secret(
                $self,
                StoredSecretKind::FederatedRefreshToken,
                &sealed,
                &federated_refresh_token_aad("apple.com", subject, &owner),
            )?;
            let resealed = $self.encrypt_data_with_aad(
                SealDomain::Stored(StoredSecretKind::PendingRevocationToken),
                &token,
                &pending_revocation_token_aad(
                    IdentityCleanupKind::AppleRevocation.as_str(),
                    subject,
                ),
            )?;
            sqlx::query(QUEUE_APPLE_REVOCATION_SQL)
                .bind(subject)
                .bind(&queued.services_id)
                .bind(queued.retry_at)
                .bind(&resealed)
                .bind(outcome)
                .bind(Timestamp::now())
                .execute($guard.executor()?)
                .await
                .map_err(|e| {
                    AppError::database(format!("Failed to queue an Apple revocation: {e}"))
                })?;
        }
    }};
}
pub(crate) use queue_apple_revocations_in_transaction;

/// Emit the whole [`FirebaseIdentityDeletionRepository`] implementation for
/// one backend type; sqlx resolves the driver from `self.pool()`.
macro_rules! impl_firebase_identity_deletion_repository {
    ($ty:ty) => {
        #[async_trait::async_trait]
        impl FirebaseIdentityDeletionRepository for $ty {
            async fn due(
                &self,
                now: Timestamp,
                kind: IdentityCleanupKind,
                limit: i64,
            ) -> AppResult<Vec<PendingFirebaseDeletion>> {
                let rows = sqlx::query(DUE_FIREBASE_DELETIONS_SQL)
                    .bind(now)
                    .bind(kind.as_str())
                    .bind(limit)
                    .fetch_all(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to list pending Firebase identity deletions: {e}"
                        ))
                    })?;
                rows.iter()
                    .map(|row| {
                        Ok(PendingFirebaseDeletion {
                            firebase_uid: row
                                .try_get("firebase_uid")
                                .map_err(|e| firebase_deletion_column_error("firebase_uid", e))?,
                            firebase_project: row.try_get("firebase_project").map_err(|e| {
                                firebase_deletion_column_error("firebase_project", e)
                            })?,
                            kind: cleanup_kind(
                                &row.try_get::<String, _>("kind")
                                    .map_err(|e| firebase_deletion_column_error("kind", e))?,
                            )?,
                            attempts: row
                                .try_get("attempts")
                                .map_err(|e| firebase_deletion_column_error("attempts", e))?,
                            next_attempt_at: row.try_get("next_attempt_at").map_err(|e| {
                                firebase_deletion_column_error("next_attempt_at", e)
                            })?,
                            last_error: row
                                .try_get("last_error")
                                .map_err(|e| firebase_deletion_column_error("last_error", e))?,
                        })
                    })
                    .collect()
            }

            async fn apple_revocation_token(
                &self,
                subject: &str,
            ) -> AppResult<Option<SecretString>> {
                let row = sqlx::query(APPLE_REVOCATION_TOKEN_SQL)
                    .bind(subject)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!("Failed to read a queued Apple revocation: {e}"))
                    })?;
                row.map(|row| {
                    let sealed: String = row
                        .try_get("sealed_token")
                        .map_err(|e| firebase_deletion_column_error("sealed_token", e))?;
                    decrypt_stored_secret(
                        self,
                        StoredSecretKind::PendingRevocationToken,
                        &sealed,
                        &pending_revocation_token_aad(
                            IdentityCleanupKind::AppleRevocation.as_str(),
                            subject,
                        ),
                    )
                    .map(SecretString::from)
                })
                .transpose()
            }

            async fn complete(&self, firebase_uid: &str) -> AppResult<bool> {
                let done = sqlx::query(COMPLETE_FIREBASE_DELETION_SQL)
                    .bind(firebase_uid)
                    .execute(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to remove a Firebase identity deletion: {e}"
                        ))
                    })?;
                Ok(done.rows_affected() > 0)
            }

            async fn record_failure(
                &self,
                firebase_uid: &str,
                error: &str,
                next_attempt_at: Timestamp,
            ) -> AppResult<Option<i64>> {
                let row = sqlx::query(RECORD_FIREBASE_DELETION_FAILURE_SQL)
                    .bind(firebase_uid)
                    .bind(error)
                    .bind(next_attempt_at)
                    .fetch_optional(self.pool())
                    .await
                    .map_err(|e| {
                        AppError::database(format!(
                            "Failed to record a Firebase identity deletion failure: {e}"
                        ))
                    })?;
                row.map(|row| {
                    row.try_get("attempts")
                        .map_err(|e| firebase_deletion_column_error("attempts", e))
                })
                .transpose()
            }
        }
    };
}
pub(crate) use impl_firebase_identity_deletion_repository;
