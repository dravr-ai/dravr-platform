// ABOUTME: The authorization server's side of client metadata documents: who a fetch is counted for, and enrolment
// ABOUTME: Builds the resolver one request reads a URL client_id through, and stores the client once an athlete signed in
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::net::IpAddr;
use std::sync::Arc;

use tracing::warn;

use super::{CheckedAuthorization, OAuth2AuthorizationServer};
use crate::oauth2_server::cimd::{
    DocumentSource, MetadataFetcher, MetadataResolver, UNKNOWN_ADDRESS,
};
use crate::oauth2_server::models::OAuth2Error;

impl OAuth2AuthorizationServer {
    /// Read client metadata documents through `fetcher` instead of the SSRF
    /// guarded client; for a test that serves them itself.
    #[must_use]
    pub fn with_metadata_fetcher(mut self, fetcher: Arc<dyn MetadataFetcher>) -> Self {
        self.documents = Arc::new(DocumentSource::new(fetcher));
        self
    }

    /// Answer a request that came from `client`, which the metadata documents
    /// fetched for it are counted for. Requests of unknown origin (`None`, or
    /// a server never told) share one address's allowance.
    #[must_use]
    pub fn for_client(mut self, client: Option<IpAddr>) -> Self {
        self.client_address = client.unwrap_or(UNKNOWN_ADDRESS);
        self
    }

    /// The resolver a URL `client_id` is read through for this request.
    pub(super) fn metadata_resolver(&self) -> MetadataResolver<'_> {
        MetadataResolver::new(
            &self.documents,
            self.oauth2_server.as_ref(),
            self.token_limiter.as_deref(),
            self.client_address,
            self.max_pending_registrations,
        )
    }

    /// Store the metadata-document client a checked request found no row for.
    /// The caller has a signed-in athlete; nothing before that writes a row.
    ///
    /// # Errors
    /// Returns the error to send the client when the row cannot be stored.
    pub async fn enroll_checked_client(
        &self,
        checked: &CheckedAuthorization,
    ) -> Result<(), OAuth2Error> {
        let Some(client) = &checked.unstored_client else {
            return Ok(());
        };
        self.metadata_resolver()
            .enroll(client, checked.client_host_profile.as_deref())
            .await
            .map_err(|error| {
                warn!(error = %error, "metadata document client could not be stored");
                error.into_oauth2_error()
            })
    }
}
