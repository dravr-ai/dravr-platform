// ABOUTME: Delete an account the way production does, and record its acceptance of the current legal versions
// ABOUTME: The one-transaction account deletion with nothing to purge upstream; the seeding write a server-made account's acceptance goes through
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::AppResult;
use pierre_database::repositories::{AccountDeletion, AccountDeletionPlan, DeletionActor};
use pierre_database::RepositoryRegistry;
#[cfg(feature = "legal")]
use pierre_services::legal_acceptance::seed_legal_acceptance;
use uuid::Uuid;

/// Record `user_id`'s acceptance of the current Terms of Service and Privacy
/// Policy, as the server does for an account it seeds
/// ([`seed_legal_acceptance`]): what a test
/// whose account presents an API key, a personal MCP token or an OAuth grant
/// needs, since the legal gate refuses those for an account that never
/// accepted (carnet#1081).
///
/// # Errors
///
/// Returns the store's error.
#[cfg(feature = "legal")]
pub async fn accept_current_terms(repos: &RepositoryRegistry, user_id: Uuid) -> AppResult<()> {
    seed_legal_acceptance(repos, user_id).await
}

/// Delete `user_id` through the account deletion, as an admin.
///
/// No provider backend is purged and no upstream grant reported: what a test
/// whose account holds no provider needs. `firebase_project` queues the
/// account's Firebase identity, as a server with Firebase configured does.
///
/// # Errors
///
/// Returns the deletion's error: not found, a row still referencing the
/// account (`ResourceLocked`), or a database failure.
pub async fn delete_account(
    repos: &RepositoryRegistry,
    user_id: Uuid,
    firebase_project: Option<&str>,
) -> AppResult<AccountDeletion> {
    repos
        .account_deletion
        .delete_account(&AccountDeletionPlan {
            user_id,
            actor: DeletionActor::Admin,
            firebase_project: firebase_project.map(str::to_owned),
            apple_revocations: None,
            backends: Vec::new(),
            revocations: "[]".to_owned(),
            not_deleted: Vec::new(),
        })
        .await
}
