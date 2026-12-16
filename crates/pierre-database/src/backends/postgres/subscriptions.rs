// ABOUTME: PostgreSQL-backed SubscriptionsRepository, emitted from the shared implementation in repositories/subscriptions.rs
// ABOUTME: Ids bind as native uuid, timestamps as TIMESTAMPTZ and metadata as jsonb, through the same binds SQLite uses
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{Subscription, UserId};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::keyed_lock::{self, KeyedLock};
use crate::repositories::subscriptions::{
    impl_subscriptions_repository, subscription_from_row, SubscriptionsRepository,
    COUNT_BILLING_EVENT_SQL, GET_SUBSCRIPTION_BY_PROVIDER_CUSTOMER_ID_SQL,
    GET_SUBSCRIPTION_BY_PROVIDER_SUBSCRIPTION_ID_SQL, GET_SUBSCRIPTION_BY_USER_SQL,
    MARK_BILLING_EVENT_SQL, UPSERT_SUBSCRIPTION_SQL,
};
use crate::uuid_column::UuidColumn;

impl_subscriptions_repository!(PostgresDatabase);
