// ABOUTME: How many client metadata documents this server fetches: per caller, per document host, and in all
// ABOUTME: A host that served a valid document has a wide budget of its own, apart from the one strangers share
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The budgets a metadata document fetch is counted in, right before it.
//!
//! A document already read, or that just failed, costs nothing: only a request
//! about to leave this server is counted, in the store the endpoint limiter
//! counts in, so every replica shares a budget when that store is shared.
//!
//! | the document's host | per client address | for everyone |
//! |---|---|---|
//! | never served a valid document | `STRANGER_DOCUMENT_FETCHES` | `STRANGER_DOCUMENT_FETCHES_IN_ALL` |
//! | served one before | `KNOWN_HOST_DOCUMENT_FETCHES` | `DOCUMENT_FETCHES_PER_HOST`, per host |
//!
//! The address is counted first and refuses alone, so a caller past its own
//! allowance spends nothing of the one others share.

use std::net::IpAddr;

use pierre_core::errors::AppResult;
use sha2::{Digest, Sha256};
use tracing::{error, warn};
use uuid::Uuid;

use super::CimdError;
use crate::oauth2_server::rate_limiting::OAuth2RateLimiter;
use crate::rate_limiting::{OAuth2Endpoint, OAuth2RateLimitStatus};

/// Whose budget a fetch is counted in.
#[derive(Debug, Clone, Copy)]
pub(super) struct FetchBudget<'a> {
    pub(super) limiter: &'a OAuth2RateLimiter,
    /// The client the request came from
    pub(super) client: IpAddr,
}

impl FetchBudget<'_> {
    /// Count one fetch from `host`, which served a valid document before when
    /// `is_known_host`.
    ///
    /// # Errors
    /// [`CimdError::OverBudget`] when a budget is spent, and
    /// [`CimdError::BudgetUnavailable`] when it cannot be counted.
    pub(super) async fn spend(&self, host: &str, is_known_host: bool) -> Result<(), CimdError> {
        let (per_address, shared, subject) = if is_known_host {
            (
                OAuth2Endpoint::KnownHostDocument,
                OAuth2Endpoint::DocumentHost,
                host_subject(host),
            )
        } else {
            (
                OAuth2Endpoint::StrangerDocument,
                OAuth2Endpoint::StrangerDocumentInAll,
                Uuid::nil(),
            )
        };
        decide(
            per_address,
            self.limiter
                .check_rate_limit(per_address, self.client)
                .await,
        )?;
        decide(
            shared,
            self.limiter.check_account_rate_limit(shared, subject).await,
        )
    }
}

/// Whether the window `counted` reports had room for the fetch.
fn decide(
    endpoint: OAuth2Endpoint,
    counted: AppResult<OAuth2RateLimitStatus>,
) -> Result<(), CimdError> {
    match counted {
        Ok(status) if status.is_limited => {
            warn!(
                budget = endpoint.as_str(),
                "client metadata document not fetched: the budget is spent"
            );
            Err(CimdError::OverBudget {
                retry_after: status.retry_after_seconds.unwrap_or(1),
            })
        }
        Ok(_) => Ok(()),
        Err(failure) => {
            error!(
                budget = endpoint.as_str(),
                error = %failure,
                "client metadata document fetch could not be counted"
            );
            Err(CimdError::BudgetUnavailable)
        }
    }
}

/// The subject a host's window is counted under.
fn host_subject(host: &str) -> Uuid {
    let digest = Sha256::digest(host.as_bytes());
    Uuid::from_u128(
        digest
            .iter()
            .take(16)
            .fold(0, |id, byte| (id << 8) | u128::from(*byte)),
    )
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use pierre_core::constants::oauth_rate_limiting::{
        KNOWN_HOST_DOCUMENT_FETCHES, STRANGER_DOCUMENT_FETCHES, STRANGER_DOCUMENT_FETCHES_IN_ALL,
    };

    use super::*;
    use crate::config::rate_limit::RateLimitConfig;

    fn limiter() -> OAuth2RateLimiter {
        OAuth2RateLimiter::new(
            None,
            OAuth2RateLimiter::local_window_store(),
            &RateLimitConfig::default(),
        )
    }

    fn from(limiter: &OAuth2RateLimiter, last: u8) -> FetchBudget<'_> {
        FetchBudget {
            limiter,
            client: IpAddr::V4(Ipv4Addr::new(203, 0, 113, last)),
        }
    }

    #[tokio::test]
    async fn an_address_past_its_allowance_spends_nothing_of_the_shared_one() {
        let limiter = limiter();
        for n in 0..STRANGER_DOCUMENT_FETCHES {
            from(&limiter, 1)
                .spend("new.example", false)
                .await
                .unwrap_or_else(|e| panic!("bug: fetch {n} refused: {e}"));
        }
        for _ in 0..STRANGER_DOCUMENT_FETCHES_IN_ALL {
            let refused = from(&limiter, 1).spend("new.example", false).await;
            assert!(
                matches!(refused, Err(CimdError::OverBudget { retry_after }) if retry_after >= 1),
                "bug: an address past its allowance was not refused with a wait: {refused:?}"
            );
        }
        assert_eq!(
            from(&limiter, 2).spend("other.example", false).await,
            Ok(()),
            "bug: one address spent what the others share"
        );
    }

    #[tokio::test]
    async fn strangers_together_reach_the_shared_allowance_and_known_hosts_do_not_notice() {
        let limiter = limiter();
        for n in 0..STRANGER_DOCUMENT_FETCHES_IN_ALL {
            let last = u8::try_from(n / STRANGER_DOCUMENT_FETCHES).unwrap();
            assert_eq!(
                from(&limiter, last).spend("new.example", false).await,
                Ok(()),
                "bug: fetch {n} was refused inside the shared allowance"
            );
        }
        assert!(
            matches!(
                from(&limiter, 200).spend("new.example", false).await,
                Err(CimdError::OverBudget { .. })
            ),
            "bug: the shared allowance is not enforced"
        );
        for n in 0..KNOWN_HOST_DOCUMENT_FETCHES {
            assert_eq!(
                from(&limiter, 200).spend("known.example", true).await,
                Ok(()),
                "bug: fetch {n} from a known host paid for the strangers"
            );
        }
        assert!(
            matches!(
                from(&limiter, 200).spend("known.example", true).await,
                Err(CimdError::OverBudget { .. })
            ),
            "bug: one address has no allowance on a known host"
        );
        assert_eq!(
            from(&limiter, 201).spend("known.example", true).await,
            Ok(()),
            "bug: one address spent a known host's whole allowance"
        );
    }
}
