// ABOUTME: PostgreSQL-backed AgentDraftsRepository, emitted from the shared implementation
// ABOUTME: Guarded single-winner UPDATE for the single-use claim; expiry filtered at resolution time
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_core::errors::{AppError, AppResult};

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::agent_drafts::{
    action_from_row, impl_agent_drafts_repository, AgentDraftsRepository, ClaimOutcome,
    PendingAgentDraft, CLAIM_PENDING_ACTION_SQL, EXPIRE_PENDING_ACTION_SQL,
    INSERT_PENDING_ACTION_SQL, PENDING_ACTIONS_OF_SQL, READ_CLAIMED_ACTION_SQL,
    READ_PENDING_ACTION_SQL, ROUTINE_BASELINE_DRAFT_ACTION, ROUTINE_CHANGE_OFFER_ACTION,
    ROUTINE_COACH_DRAFT_ACTION, ROUTINE_DRAFT_ACTION, ROUTINE_DRAFT_LAPSE_DAYS,
    SWEEP_PENDING_ACTIONS_SQL,
};

impl_agent_drafts_repository!(PostgresDatabase);
