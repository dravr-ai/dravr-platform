// ABOUTME: SQLite-backed ActivityConversationRepository, emitted from the shared implementation in repositories/activity_conversations.rs
// ABOUTME: Every id column is TEXT here, so the binds carry no cast
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_core::transport::TransportPolicy;
use sqlx::Row;
use uuid::Uuid;

use crate::database::Database;
use crate::repositories::activity_conversations::{
    impl_activity_conversation_repository, ActivityConversationRepository,
    CONVERSATION_FIRST_PARTY_ONLY_SQL, GET_ACTIVITY_CONVERSATION_SQL,
    LINK_ACTIVITY_CONVERSATION_SQL, MARK_ACTIVITY_CONVERSATION_SQL,
    UNLINK_ACTIVITY_CONVERSATION_SQL,
};

impl_activity_conversation_repository!(Database);
