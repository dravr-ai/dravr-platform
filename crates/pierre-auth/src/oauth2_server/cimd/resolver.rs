// ABOUTME: Resolves a URL client_id to the public client its metadata document describes, fetching as rarely as it can
// ABOUTME: Reads the stored row, then what this process remembers, then spends a fetch budget and reads the document
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use dravr_tronc::dates::{Elapsed, Timestamp};
use dravr_tronc::http_client::guard::url_digest;
use pierre_core::errors::AppError;
use pierre_core::models::{OAuth2Client, PendingClientLimits, PendingClientStore};
use pierre_database::backends::OAuth2ServerRepository;
use tracing::{info, warn};
use url::Url;

use super::budget::FetchBudget;
use super::memory::{DescribedClient, DocumentMemory, Remembered};
use super::{
    check_document_url, client_from_document, host_profile_from_document, production_fetcher,
    CimdError, MetadataFetcher,
};
use crate::config::rate_limit::RateLimitConfig;
use crate::oauth2_server::client_registration::{
    INACTIVITY_EXPIRY_DAYS, PUBLIC_CLIENT_SECRET_HASH,
};
use crate::oauth2_server::rate_limiting::OAuth2RateLimiter;

/// The client address of a request whose own is not known: all of them share
/// one address's allowance.
pub(in crate::oauth2_server) const UNKNOWN_ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

/// A fetcher with what its documents were last seen to say. The two go
/// together: what one fetcher read says nothing of another's.
pub(in crate::oauth2_server) struct DocumentSource {
    fetcher: Arc<dyn MetadataFetcher>,
    memory: DocumentMemory,
    /// Counts the fetches of a server given no limiter, so none is unmetered
    own_limiter: OAuth2RateLimiter,
}

impl DocumentSource {
    pub(in crate::oauth2_server) fn new(fetcher: Arc<dyn MetadataFetcher>) -> Self {
        Self {
            fetcher,
            memory: DocumentMemory::new(),
            own_limiter: OAuth2RateLimiter::new(
                None,
                OAuth2RateLimiter::local_window_store(),
                &RateLimitConfig::default(),
            ),
        }
    }

    /// The source production reads: the SSRF-guarded fetcher, one per process.
    pub(in crate::oauth2_server) fn production() -> Arc<Self> {
        static PRODUCTION: LazyLock<Arc<DocumentSource>> =
            LazyLock::new(|| Arc::new(DocumentSource::new(production_fetcher())));
        Arc::clone(&PRODUCTION)
    }
}

/// What [`MetadataResolver::resolve`] found.
#[derive(Debug, Clone)]
pub(in crate::oauth2_server) struct ResolvedClient {
    /// The client the document describes.
    pub(in crate::oauth2_server) client: OAuth2Client,
    /// Whether it has a row yet; one without waits for an athlete to sign in.
    pub(in crate::oauth2_server) is_stored: bool,
    /// The Host Profile the document declares, when it was read for a client
    /// with no row or read now; a stored row keeps the one it was last written
    /// with
    pub(in crate::oauth2_server) host_profile: Option<String>,
}

impl ResolvedClient {
    /// The row as it stands.
    const fn from_row(client: OAuth2Client) -> Self {
        Self {
            client,
            is_stored: true,
            host_profile: None,
        }
    }

    /// The client of a document with no row, as if it was read now: its life
    /// starts when it is used, not when it was fetched.
    fn from_document(described: DescribedClient, now: Timestamp) -> Self {
        Self {
            client: OAuth2Client {
                created_at: now,
                expires_at: Some(now + Elapsed::days(INACTIVITY_EXPIRY_DAYS)),
                ..described.client
            },
            is_stored: false,
            host_profile: described.host_profile,
        }
    }
}

/// Resolves a metadata document `client_id` to the public client it describes.
pub(in crate::oauth2_server) struct MetadataResolver<'a> {
    source: &'a DocumentSource,
    oauth2: &'a dyn OAuth2ServerRepository,
    budget: FetchBudget<'a>,
    max_pending_registrations: u64,
}

impl fmt::Debug for MetadataResolver<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataResolver").finish_non_exhaustive()
    }
}

impl<'a> MetadataResolver<'a> {
    /// A resolver that stores through `oauth2` and reads from `source`, its
    /// fetches counted for `client` in `limiter`, or in the source's own when
    /// there is none. New rows count against the same pending-registration
    /// ceiling dynamic registration does.
    #[must_use]
    pub(in crate::oauth2_server) fn new(
        source: &'a DocumentSource,
        oauth2: &'a dyn OAuth2ServerRepository,
        limiter: Option<&'a OAuth2RateLimiter>,
        client: IpAddr,
        max_pending_registrations: u64,
    ) -> Self {
        Self {
            source,
            oauth2,
            budget: FetchBudget {
                limiter: limiter.unwrap_or(&source.own_limiter),
                client,
            },
            max_pending_registrations,
        }
    }

    /// The public client `client_id` names: the stored row while it is fresh,
    /// what its document said within the last minutes, otherwise the document
    /// fetched again.
    ///
    /// This runs before anyone has signed in, so a client not seen before is
    /// fetched and checked but not stored: anyone can send an authorize
    /// request, and a row per request would fill the registration ceiling every
    /// real connection shares. [`Self::enroll`] stores it once an athlete is
    /// signed in. A stored row is refreshed from the document; when the
    /// document's host is down, or the fetch is over its budget, the row keeps
    /// serving, and a document that is gone or no longer valid is refused.
    ///
    /// # Errors
    /// Returns the reason the document was refused or could not be stored.
    pub(in crate::oauth2_server) async fn resolve(
        &self,
        client_id: &str,
    ) -> Result<ResolvedClient, CimdError> {
        let url = check_document_url(client_id)?;
        let stored = self
            .oauth2
            .get_client(client_id)
            .await
            .map_err(|e| CimdError::Store(e.to_string()))?;
        if let Some(stored) = &stored {
            if stored.client_secret_hash != PUBLIC_CLIENT_SECRET_HASH {
                // Never rewrite a confidential registration from a URL.
                return Err(CimdError::Invalid(
                    "client_id belongs to a registered client".to_owned(),
                ));
            }
            if self.source.memory.is_fresh(client_id, Instant::now()) {
                return Ok(ResolvedClient::from_row(stored.clone()));
            }
        }

        let read = match self.source.memory.recall(client_id, Instant::now()) {
            // A row this process has not read yet is written again from the
            // document, so a remembered document only serves a client without.
            Some(Remembered::Document(described)) if stored.is_none() => {
                return Ok(ResolvedClient::from_document(*described, Timestamp::now()));
            }
            Some(Remembered::Failure(error)) => Err(error),
            Some(Remembered::Document(_)) | None => {
                self.read_document(client_id, &url, stored.is_some()).await
            }
        };
        match (read, stored) {
            (Ok(described), _) => self.keep(client_id, described).await,
            (Err(error), Some(stored)) if error.is_transient() => {
                warn!(url_digest = %url_digest(client_id), error = %error, "client metadata document not read; using the stored client");
                Ok(ResolvedClient::from_row(stored))
            }
            (Err(error), _) => {
                warn!(url_digest = %url_digest(client_id), error = %error, "client metadata document refused");
                Err(error)
            }
        }
    }

    /// Fetch and check the document `client_id` names, within the budget, and
    /// remember its host when it is valid, or the failure when it is not.
    async fn read_document(
        &self,
        client_id: &str,
        url: &Url,
        has_row: bool,
    ) -> Result<DescribedClient, CimdError> {
        let memory = &self.source.memory;
        let host = url.host_str().unwrap_or_default();
        let is_known_host = has_row || self.is_known_host(host).await?;
        self.budget.spend(host, is_known_host).await?;
        let described = self.source.fetcher.fetch(client_id).await.and_then(|body| {
            Ok(DescribedClient {
                client: client_from_document(client_id, &body, Timestamp::now())?,
                host_profile: host_profile_from_document(&body),
            })
        });
        match &described {
            Ok(_) => memory.host_served(host, Instant::now()),
            // This server's own fault says nothing of the document.
            Err(CimdError::FetcherUnavailable(_)) => {}
            Err(error) => memory.failed(client_id, error.clone(), Instant::now()),
        }
        described
    }

    /// Whether `host` served a valid document before: to this process, or as
    /// a client stored since, which outlives a restart.
    async fn is_known_host(&self, host: &str) -> Result<bool, CimdError> {
        let now = Instant::now();
        if self.source.memory.is_known_host(host, now) {
            return Ok(true);
        }
        let has_client = self
            .oauth2
            .has_metadata_document_client(host)
            .await
            .map_err(|e| CimdError::Store(e.to_string()))?;
        if has_client {
            self.source.memory.host_served(host, now);
        }
        Ok(has_client)
    }

    /// Write the client just read over its row when it has one, and remember
    /// it either way.
    async fn keep(
        &self,
        client_id: &str,
        described: DescribedClient,
    ) -> Result<ResolvedClient, CimdError> {
        let store_error = |e: AppError| CimdError::Store(e.to_string());
        let is_stored = self
            .oauth2
            .update_public_client_metadata(&described.client)
            .await
            .map_err(store_error)?;
        let memory = &self.source.memory;
        if is_stored {
            self.oauth2
                .set_client_host_profile(client_id, described.host_profile.as_deref())
                .await
                .map_err(store_error)?;
            memory.stored(client_id, Instant::now());
            info!(url_digest = %url_digest(client_id), "client metadata document refreshed");
        } else {
            memory.unstored(client_id, described.clone(), Instant::now());
        }
        Ok(ResolvedClient {
            client: described.client,
            is_stored,
            host_profile: described.host_profile,
        })
    }

    /// Store a client [`Self::resolve`] read but did not store, counted against
    /// the pending-registration ceiling. Reached only once an athlete is signed
    /// in, so the row belongs to no address's daily allowance.
    ///
    /// # Errors
    /// Returns [`CimdError::Store`] when the ceiling is reached or the row
    /// cannot be written.
    pub(in crate::oauth2_server) async fn enroll(
        &self,
        client: &OAuth2Client,
        host_profile: Option<&str>,
    ) -> Result<(), CimdError> {
        let store_error = |e: AppError| CimdError::Store(e.to_string());
        let limits = PendingClientLimits::ceiling(self.max_pending_registrations);
        match self.oauth2.store_pending_client(client, &limits).await {
            Ok(PendingClientStore::Stored { .. }) => {}
            Ok(PendingClientStore::CeilingReached | PendingClientStore::DailyLimitReached) => {
                return Err(CimdError::Store(
                    "too many clients are awaiting authorization".to_owned(),
                ));
            }
            Err(error) => {
                // A second sign-in through the same new client got there first.
                let present = self
                    .oauth2
                    .get_client(&client.client_id)
                    .await
                    .map_err(store_error)?;
                if present.is_none() {
                    return Err(store_error(error));
                }
            }
        }
        self.oauth2
            .set_client_host_profile(&client.client_id, host_profile)
            .await
            .map_err(store_error)?;
        self.source.memory.stored(&client.client_id, Instant::now());
        info!(url_digest = %url_digest(&client.client_id), "client metadata document stored");
        Ok(())
    }
}
