// ABOUTME: PostgreSQL-backed ReplyLedgerRepository, emitted from the shared body in repositories/reply_ledger.rs
// ABOUTME: Takes a transaction-scoped advisory lock per payer, so two counts against one allowance run one after the other
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::AppResult;
use pierre_core::models::{AddMessageParams, CarriedReads, UserId};
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::reply_ledger::{
    impl_reply_ledger_repository, ledger_error, payer_lock_key, turns_of, ClaimedExtra,
    CountedReply, ExtrasOffer, FailedOutcome, PendingExtras, ReplyCount, ReplyKind,
    ReplyLedgerRepository, ReplyMetering, ReplyVoid, StoredReply, VoidOutcome,
    CLAIM_EXTRA_REPLY_SQL, COUNTED_REPLIES_SQL, COUNT_REPLY_SQL, DROP_UNBILLABLE_SQL,
    DUE_EXTRA_REPLIES_SQL, EXTRAS_SENT_BETWEEN_SQL, EXTRA_REPLY_DUE_AT_SQL, EXTRA_REPLY_FAILED_SQL,
    EXTRA_REPLY_SENT_SQL, GIVEN_UP_ERROR, GIVE_UP_EXTRA_REPLIES_SQL, MAX_DUE_BATCH,
    OVERAGE_REPLIES_SQL, PENDING_EXTRAS_SQL, TURN_IS_COUNTED_SQL, VOID_DEAD_LETTERED_REPLY_SQL,
    VOID_REPLY_SQL,
};
use crate::repositories::reply_overage_sale::{
    extra_reply_due, extras_sale, retry_or_give_up, void_outcome,
};
use crate::repositories::reply_overage_settings::{
    extras_settings_from_row, GET_EXTRAS_SETTINGS_SQL,
};
use crate::repositories::resumable_turns::ReplyFence;
use crate::repositories::subscriptions::{subscription_from_row, GET_SUBSCRIPTION_BY_USER_SQL};
use crate::repositories::uuid_columns::NativeUuid;

impl_reply_ledger_repository!(
    PostgresDatabase,
    Postgres,
    NativeUuid,
    payer_lock = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))"
);
