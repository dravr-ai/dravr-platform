// ABOUTME: PostgreSQL-backed ProviderConnectionRepository, emitted from the shared implementation in repositories/provider_connections.rs
// ABOUTME: user_id is TEXT and every timestamp TIMESTAMPTZ here, so the shared statements need no engine argument
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{
    ConnectionType, ProviderAccountRole, ProviderConnection, ReauthMark, TenantId, UserOAuthToken,
    API_KEY_TOKEN_TYPE,
};
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::keyed_lock::{self, KeyedLock};
use crate::repositories::provider_connections::{
    connection_from_row, impl_provider_connection_repository, notice_state_from_row, reauth_mark,
    reauth_retry_bounds, CLAIM_REAUTH_NOTICE_SQL, CLAIM_REAUTH_NOTIFICATION_SQL,
    CLAIM_REAUTH_RETRY_SQL, CLAIM_SYNC_FAILURE_NOTIFICATION_SQL, CONNECTION_STATUS_SQL,
    COUNT_SERVER_LEVEL_GRANTS_SQL, GET_FOR_USER_IN_TENANT_SQL, GET_FOR_USER_SQL,
    GET_PROVIDER_GRANTS_SQL, LIST_ACTIVE_CONNECTION_USERS_SQL, LIST_REAUTH_RETRY_DUE_SQL,
    MARK_ACTIVE_IF_FLAGGED_FOR_SQL, MARK_ACTIVE_IF_NEEDS_REAUTH_SQL, MARK_ACTIVE_SQL,
    MARK_ACTIVE_UNLESS_FLAGGED_FOR_SQL, MARK_NEEDS_REAUTH_IF_TOKEN_CURRENT_SQL,
    MARK_NEEDS_REAUTH_SQL, RANK_FOR_ELECTION_IN_TENANT_SQL, RANK_FOR_ELECTION_SQL,
    REARM_SYNC_FAILURE_NOTIFICATION_SQL, REAUTH_NOTICE_STATE_SQL, REGISTER_CONNECTION_SQL,
    RELEASE_REAUTH_NOTICE_SQL, REMOVE_CONNECTION_SQL, REMOVE_DELEGATED_CONNECTION_SQL,
    RESTAMP_REAUTH_NOTICE_SQL, SET_ACCOUNT_ROLE_SQL, SET_PROVIDER_GRANTS_SQL, TOUCH_LAST_USED_SQL,
};
use crate::repositories::{ProviderConnectionRepository, ReauthNoticeState};

impl_provider_connection_repository!(PostgresDatabase);
