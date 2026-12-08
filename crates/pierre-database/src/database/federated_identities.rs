// ABOUTME: SQLite-backed FederatedIdentityRepository, emitted from the shared implementation in repositories/federated_identities.rs
// ABOUTME: user_id is a TEXT column here, so the uuid binds as hyphenated text and reads back with no cast

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use secrecy::{ExposeSecret, SecretString};
use sqlx::Row;
use uuid::Uuid;

use crate::backends::shared::encryption::HasEncryption;
use crate::backends::shared::key_material::{
    decrypt_stored_secret, federated_refresh_token_aad, StoredSecretKind,
};
use crate::backends::shared::keyring::SealDomain;

use crate::database::Database;
use crate::repositories::federated_identities::{
    impl_federated_identity_repository, unlink_subject_sql, user_for_subject_sql,
    HeldProviderToken, LINK_SUBJECT_SQL, REFRESH_TOKENS_FOR_USER_SQL, SET_REFRESH_TOKEN_SQL,
    SUBJECT_FOR_USER_SQL,
};
use crate::repositories::uuid_columns::TextUuid;
use crate::repositories::FederatedIdentityRepository;

impl_federated_identity_repository!(Database, TextUuid::bind, "");
