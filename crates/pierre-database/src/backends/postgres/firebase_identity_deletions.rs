// ABOUTME: PostgreSQL-backed FirebaseIdentityDeletionRepository, emitted from the shared body in repositories/
// ABOUTME: The outbox of Firebase identities still to delete at Google after their account went
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use sqlx::Row;

use super::PostgresDatabase;
use crate::backends::shared::key_material::{
    decrypt_stored_secret, pending_revocation_token_aad, StoredSecretKind,
};
use crate::repositories::firebase_identity_deletions::{
    cleanup_kind, firebase_deletion_column_error, impl_firebase_identity_deletion_repository,
    FirebaseIdentityDeletionRepository, IdentityCleanupKind, PendingFirebaseDeletion,
    APPLE_REVOCATION_TOKEN_SQL, COMPLETE_FIREBASE_DELETION_SQL, DUE_FIREBASE_DELETIONS_SQL,
    RECORD_FIREBASE_DELETION_FAILURE_SQL,
};
use secrecy::SecretString;

impl_firebase_identity_deletion_repository!(PostgresDatabase);
