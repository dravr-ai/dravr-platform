// ABOUTME: The LLM account ledger's store over the platform database, read once at boot before the probe
// ABOUTME: What one instance learns about an account — empty, until when, back — every instance knows
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::sync::Arc;

use async_trait::async_trait;
use pierre_core::errors::AppError;
use pierre_core::models::llm_account::LlmAccountOutage;
use pierre_database::repositories::LlmAccountOutageRepository;
use pierre_llm::account_ledger::AccountOutageStore;
use pierre_llm::ChatProvider;
use tracing::{info, warn};

/// The `llm_account_outages` table as the ledger's store. The repository is
/// shared with the server's registry, which holds it for the whole process.
struct OutageTable(Arc<dyn LlmAccountOutageRepository>);

#[async_trait]
impl AccountOutageStore for OutageTable {
    async fn open_outages(&self) -> Result<Vec<LlmAccountOutage>, AppError> {
        self.0.open_llm_account_outages().await
    }

    async fn note_empty(&self, outage: &LlmAccountOutage) -> Result<bool, AppError> {
        self.0.note_llm_account_empty(outage).await
    }

    async fn note_recovered(
        &self,
        account: &str,
        recovered_at_ms: i64,
        asked_at_ms: i64,
    ) -> Result<Option<LlmAccountOutage>, AppError> {
        self.0
            .note_llm_account_recovered(account, recovered_at_ms, asked_at_ms)
            .await
    }
}

/// Keep `provider`'s account outages in `repo` and pass over from now the
/// accounts it says are out.
///
/// Runs before the boot probe, which then leaves those accounts alone. A
/// failed read is logged and the boot goes on: each empty account is asked
/// once more and found out again.
pub async fn load_account_outages(
    provider: &ChatProvider,
    repo: Arc<dyn LlmAccountOutageRepository>,
) {
    match provider
        .load_account_outages(Arc::new(OutageTable(repo)))
        .await
    {
        Ok(known) => info!(known, "Empty LLM accounts read from the database"),
        Err(error) => warn!(
            error = %error,
            "Empty LLM accounts could not be read; the boot probe asks every account"
        ),
    }
}
