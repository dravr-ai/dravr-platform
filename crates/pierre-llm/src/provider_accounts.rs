// ABOUTME: What a ChatProvider's callers ask of its account ledger: load it at boot, report the head's refusals and answers
// ABOUTME: Split from provider.rs; the ledger itself is account_ledger.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use crate::account_ledger::{AccountLedger, AccountOutageStore};
use crate::errors::{AppError, ErrorCode};
use crate::provider::ChatProvider;

impl ChatProvider {
    /// The account ledger this chain shares, when it is one.
    pub(crate) const fn account_ledger(&self) -> Option<&AccountLedger> {
        match self {
            Self::Embacle(p) => p.account_ledger(),
            Self::Custom(_) => None,
        }
    }

    /// Keep this chain's account outages in `store`, and pass over from now
    /// the accounts it says are out. Returns how many are; zero for a custom
    /// provider. Belongs before the boot probe, which skips them.
    ///
    /// # Errors
    ///
    /// The store's error. The store is kept for later outages all the same.
    pub async fn load_account_outages(
        &self,
        store: Arc<dyn AccountOutageStore>,
    ) -> Result<usize, AppError> {
        match self.account_ledger() {
            Some(ledger) => ledger.load(store).await,
            None => Ok(0),
        }
    }

    /// The head, conversed with outside the chain, refused on quota: pass it
    /// over for the cooldown, longer when its account is out.
    pub fn note_head_quota_refusal(&self, error: &AppError) {
        if let Some(book) = self.quota_cooldowns() {
            book.start(self.name());
        }
        if let Some(ledger) = self.account_ledger() {
            ledger.note_refused(self.name(), &error.message);
        }
    }

    /// What a call to a provider with no tier behind it says of its account.
    /// A lone tier, and the last one of every chain, is called without the
    /// chain's observer, which reports every other tier's refusals and
    /// answers.
    pub(crate) fn note_lone_tier<T>(&self, outcome: &Result<T, AppError>) {
        if self.fallback_tail().is_some() {
            return;
        }
        let Some(ledger) = self.account_ledger() else {
            return;
        };
        match outcome {
            Ok(_) => ledger.note_answered(self.name()),
            Err(error) if error.code == ErrorCode::ExternalRateLimited => {
                ledger.note_refused(self.name(), &error.message);
            }
            Err(_) => {}
        }
    }

    /// The head, conversed with outside the chain, answered: an outage its
    /// account had is over.
    pub fn note_head_answered(&self) {
        if let Some(ledger) = self.account_ledger() {
            ledger.note_answered(self.name());
        }
    }
}
