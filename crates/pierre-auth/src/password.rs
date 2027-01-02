// ABOUTME: Checks a sign-in password against a stored bcrypt hash, off the async executor
// ABOUTME: A federated-only account matches no password; a sign-in with no account to check costs the same bcrypt work
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::LazyLock;

use bcrypt::{BcryptError, DEFAULT_COST};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::FEDERATED_ONLY_PASSWORD_HASH;
use secrecy::{ExposeSecret, SecretString};
use tokio::task::spawn_blocking;
use tracing::error;
use uuid::Uuid;

/// A hash of a password nobody holds, at the cost every stored password is
/// hashed at: what a sign-in with no password to check is checked against.
static UNMATCHED_HASH: LazyLock<Result<String, BcryptError>> =
    LazyLock::new(|| bcrypt::hash(Uuid::new_v4().to_string(), DEFAULT_COST));

/// Whether `password` matches the stored `hash`.
///
/// bcrypt is CPU-bound, so it runs on a blocking thread. A federated-only
/// account's [`FEDERATED_ONLY_PASSWORD_HASH`] matches no password and is
/// answered `false` before bcrypt, which would refuse the marker as malformed:
/// a password tried on a Google or Apple account is the caller's mistake.
///
/// # Errors
/// Returns an internal error, already logged at ERROR, when the blocking task
/// fails or bcrypt cannot read the stored hash: a corrupt row, not a wrong
/// password. bcrypt's own message quotes the hash, so it is never logged.
pub async fn verify_password(password: SecretString, hash: String) -> AppResult<bool> {
    if hash == FEDERATED_ONLY_PASSWORD_HASH {
        return Ok(false);
    }
    spawn_blocking(move || bcrypt::verify(password.expose_secret(), &hash))
        .await
        .map_err(|e| {
            error!("Password verification task failed: {e}");
            AppError::internal("Password verification failed")
        })?
        .map_err(|_| {
            error!("bcrypt could not read a stored password hash");
            AppError::internal("Password verification failed")
        })
}

/// Whether `password` matches the `stored` hash, at one bcrypt verification
/// whatever `stored` is.
///
/// `None` is an address no account holds. It and a federated-only account
/// match no password, and are checked against a hash nobody's password
/// matches, so how long a refusal takes says nothing about the account.
///
/// # Errors
/// As [`verify_password`], and when that hash could not be made.
pub async fn verify_password_at_constant_cost(
    password: SecretString,
    stored: Option<String>,
) -> AppResult<bool> {
    let stored = stored.filter(|hash| hash != FEDERATED_ONLY_PASSWORD_HASH);
    let has_password = stored.is_some();
    // Made before the branch, so the first sign-in of the process pays for it
    // whichever account it names.
    let unmatched = spawn_blocking(|| UNMATCHED_HASH.as_ref().ok().cloned())
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            error!("the hash a sign-in without a password is checked against could not be made");
            AppError::internal("Password verification failed")
        })?;
    let matches = verify_password(password, stored.unwrap_or(unmatched)).await?;
    Ok(matches && has_password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bcrypt::HashParts;

    /// The one password that verifies is an account's own: no account and a
    /// federated-only account run the check and match nothing.
    #[tokio::test]
    async fn only_a_stored_password_matches_at_constant_cost() {
        let hash = bcrypt::hash("right", 4).unwrap();
        let check = |password: &str, stored: Option<String>| {
            verify_password_at_constant_cost(SecretString::from(password), stored)
        };
        assert!(
            check("right", Some(hash.clone())).await.unwrap(),
            "the stored password matches"
        );
        assert!(
            !check("wrong", Some(hash)).await.unwrap(),
            "another password does not"
        );
        assert!(
            !check("right", None).await.unwrap(),
            "no account matches nothing"
        );
        assert!(
            !check("right", Some(FEDERATED_ONLY_PASSWORD_HASH.to_owned()))
                .await
                .unwrap(),
            "a federated-only account matches nothing"
        );
    }

    /// The hash a missing password is checked against costs what a stored
    /// one does.
    #[test]
    fn the_unmatched_hash_has_the_cost_of_a_stored_one() {
        let hash = UNMATCHED_HASH.as_ref().unwrap();
        let parts: HashParts = hash.parse().unwrap();
        assert_eq!(parts.get_cost(), DEFAULT_COST, "one cost for every check");
    }
}
