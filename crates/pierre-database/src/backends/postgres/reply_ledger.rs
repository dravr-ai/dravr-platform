// ABOUTME: PostgreSQL-backed ReplyLedgerRepository, emitted from the shared body in repositories/reply_ledger.rs
// ABOUTME: Takes a transaction-scoped advisory lock per payer, so two counts against one allowance run one after the other
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{AddMessageParams, CarriedReads};
use sqlx::Postgres;
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::reply_ledger::{
    impl_reply_ledger_repository, ledger_error, payer_lock_key, CountedReply, ReplyCount,
    ReplyKind, ReplyLedgerRepository, ReplyMetering, ReplyVoid, StoredReply, COUNTED_REPLIES_SQL,
    COUNT_REPLY_SQL, TURN_IS_COUNTED_SQL, VOID_DEAD_LETTERED_REPLY_SQL, VOID_REPLY_SQL,
};
use crate::repositories::resumable_turns::ReplyFence;
use crate::repositories::uuid_columns::NativeUuid;

impl_reply_ledger_repository!(
    PostgresDatabase,
    Postgres,
    NativeUuid,
    payer_lock = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))"
);
