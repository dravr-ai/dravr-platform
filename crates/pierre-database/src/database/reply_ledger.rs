// ABOUTME: SQLite-backed ReplyLedgerRepository, emitted from the shared body in repositories/reply_ledger.rs
// ABOUTME: SQLite takes no payer lock: the message write begins IMMEDIATE, so it already holds the only write lock
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{AddMessageParams, CarriedReads};
use sqlx::Sqlite;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::reply_ledger::{
    impl_reply_ledger_repository, ledger_error, CountedReply, ReplyCount, ReplyKind,
    ReplyLedgerRepository, ReplyMetering, ReplyVoid, StoredReply, COUNTED_REPLIES_SQL,
    COUNT_REPLY_SQL, TURN_IS_COUNTED_SQL, VOID_DEAD_LETTERED_REPLY_SQL, VOID_REPLY_SQL,
};
use crate::repositories::resumable_turns::ReplyFence;
use crate::repositories::uuid_columns::TextUuid;

impl_reply_ledger_repository!(Database, Sqlite, TextUuid);
