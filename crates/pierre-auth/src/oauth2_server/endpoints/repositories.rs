// ABOUTME: The repositories the OAuth2 authorization server reads: clients and tokens, tenants, users, legal acceptances
// ABOUTME: One required constructor argument, so a server is never built without the legal gate's read (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;
use std::sync::Arc;

use pierre_database::backends::{OAuth2ServerRepository, TenantRepository, UserRepository};
use pierre_database::repositories::LegalAcceptanceRepository;
use pierre_database::RepositoryRegistry;

/// The stores an [`super::OAuth2AuthorizationServer`] reads and writes.
///
/// Every field is required: a server built without `legal_acceptances`
/// would refresh for an account the legal gate refuses.
#[derive(Clone)]
pub struct OAuth2Repositories {
    /// Clients, codes, refresh tokens and consent grants.
    pub oauth2_server: Arc<dyn OAuth2ServerRepository>,
    /// The tenants a grant names.
    pub tenants: Arc<dyn TenantRepository>,
    /// The accounts tokens are minted for.
    pub users: Arc<dyn UserRepository>,
    /// The accounts' acceptances of the Terms and the Privacy Policy.
    pub legal_acceptances: Arc<dyn LegalAcceptanceRepository>,
}

impl OAuth2Repositories {
    /// The stores `repos` holds, each shared with it.
    #[must_use]
    pub fn from_registry(repos: &RepositoryRegistry) -> Self {
        Self {
            oauth2_server: Arc::clone(&repos.oauth2_server),
            tenants: Arc::clone(&repos.tenants),
            users: Arc::clone(&repos.users),
            legal_acceptances: Arc::clone(&repos.legal_acceptances),
        }
    }
}

impl From<&RepositoryRegistry> for OAuth2Repositories {
    fn from(repos: &RepositoryRegistry) -> Self {
        Self::from_registry(repos)
    }
}

impl fmt::Debug for OAuth2Repositories {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuth2Repositories").finish_non_exhaustive()
    }
}
