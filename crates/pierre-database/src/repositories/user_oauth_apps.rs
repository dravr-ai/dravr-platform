// ABOUTME: A user's own OAuth app: its statements, its row decoder, and its client secret sealed under the keyset
// ABOUTME: The secret seals with an AAD naming the user and provider; a row written before carnet#1371 reads as plaintext

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! `user_oauth_app_credentials`: the OAuth app a user registers for a
//! provider in place of the server's own.
//!
//! Its `client_secret` is sealed under the data key with an AAD naming the
//! user and the provider ([`user_oauth_app_aad`]) since carnet#1371. A row
//! written before that holds the raw secret: a read returns it as it is,
//! and the rotation sweep seals it in place.

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::UserOAuthApp;
use secrecy::SecretString;
use uuid::Uuid;

use crate::backends::shared::encryption::HasEncryption;
use crate::backends::shared::key_material::{
    decrypt_stored_secret, user_oauth_app_aad, StoredSecretKind,
};
use crate::backends::shared::keyring::SealDomain;

/// Register or replace a user's own OAuth app for a provider.
pub(crate) const STORE_USER_OAUTH_APP_SQL: &str = r"
            INSERT INTO user_oauth_app_credentials (id, user_id, provider, client_id, client_secret, redirect_uri, created_at, updated_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
            ON CONFLICT (user_id, provider) DO UPDATE SET
                client_id = EXCLUDED.client_id,
                client_secret = EXCLUDED.client_secret,
                redirect_uri = EXCLUDED.redirect_uri,
                updated_at = EXCLUDED.updated_at
            ";

/// A user's own OAuth app for one provider.
pub(crate) const GET_USER_OAUTH_APP_SQL: &str = r"
            SELECT id, user_id, provider, client_id, client_secret, redirect_uri, created_at, updated_at
            FROM user_oauth_app_credentials
            WHERE user_id = $1 AND provider = $2
            ";

/// Every OAuth app a user registered, by provider.
pub(crate) const LIST_USER_OAUTH_APPS_SQL: &str = r"
            SELECT id, user_id, provider, client_id, client_secret, redirect_uri, created_at, updated_at
            FROM user_oauth_app_credentials
            WHERE user_id = $1
            ORDER BY provider
            ";

/// The error a column that will not decode surfaces as.
fn column_error(column: &str, e: &sqlx::Error) -> AppError {
    AppError::database(format!("user_oauth_app_credentials column {column}: {e}"))
}

/// `client_secret` sealed for `user_id`'s app on `provider`.
///
/// # Errors
/// When the keyring cannot seal.
pub(crate) fn seal_user_oauth_app_secret(
    keys: &dyn HasEncryption,
    user_id: Uuid,
    provider: &str,
    client_secret: &str,
) -> AppResult<String> {
    keys.encrypt_data_with_aad(
        SealDomain::Stored(StoredSecretKind::UserOAuthAppClientSecret),
        client_secret,
        &user_oauth_app_aad(&user_id.to_string(), provider),
    )
}

/// Decode one `user_oauth_app_credentials` row, its secret opened. `user_id`
/// is read by the caller through its backend's codec.
///
/// # Errors
/// Returns a database error naming the first column that cannot be decoded,
/// or the key-material failure of a secret that does not open.
pub(crate) fn user_oauth_app_from_row<R>(
    keys: &dyn HasEncryption,
    row: &R,
    user_id: Uuid,
) -> AppResult<UserOAuthApp>
where
    R: sqlx::Row,
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    String: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
    Timestamp: sqlx::Type<R::Database> + for<'a> sqlx::Decode<'a, R::Database>,
{
    let kind = StoredSecretKind::UserOAuthAppClientSecret;
    let provider: String = row
        .try_get("provider")
        .map_err(|e| column_error("provider", &e))?;
    let stored: String = row
        .try_get("client_secret")
        .map_err(|e| column_error("client_secret", &e))?;
    let client_secret = if kind.holds_legacy_plaintext(&stored) {
        stored
    } else {
        decrypt_stored_secret(
            keys,
            kind,
            &stored,
            &user_oauth_app_aad(&user_id.to_string(), &provider),
        )?
    };
    Ok(UserOAuthApp {
        id: row.try_get("id").map_err(|e| column_error("id", &e))?,
        user_id,
        provider,
        client_id: row
            .try_get("client_id")
            .map_err(|e| column_error("client_id", &e))?,
        client_secret: SecretString::from(client_secret),
        redirect_uri: row
            .try_get("redirect_uri")
            .map_err(|e| column_error("redirect_uri", &e))?,
        created_at: row
            .try_get("created_at")
            .map_err(|e| column_error("created_at", &e))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|e| column_error("updated_at", &e))?,
    })
}
