// ABOUTME: PostgreSQL-backed LlmAccountOutageRepository, emitted from the shared implementation in repositories/llm_account_outages.rs
// ABOUTME: One row per outage of an LLM account; the open one is unique per account

// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::llm_account::LlmAccountOutage;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::llm_account_outages::{
    impl_llm_account_outage_repository, outage_from_row, LlmAccountOutageRepository,
    NOTE_EMPTY_SQL, NOTE_RECOVERED_SQL, OPEN_OUTAGES_SQL,
};

impl_llm_account_outage_repository!(PostgresDatabase);
