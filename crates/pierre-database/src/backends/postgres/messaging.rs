// ABOUTME: PostgreSQL-backed MessagingRepository, emitted from the shared implementation in repositories/messaging_backend.rs
// ABOUTME: tenant_id and user_id are uuid columns on sessions, links, link states and the push log: a user id binds and reads through the native uuid codec
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::messaging::MessagingError;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::messaging::is_routable_sender_id;
use pierre_core::models::TenantId;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::Row;

use super::messaging_link_states as link_states;
use super::messaging_reactions as reactions;
use super::PostgresDatabase;
use crate::backends::shared::encryption::HasEncryption;
use crate::backends::shared::key_material::StoredSecretKind;
use crate::repositories::messaging::channel_secrets::{
    bot_token_index, bot_token_lookup, open_channel_secret, seal_channel_secrets,
    BOT_TOKEN_INDEX_PAGE,
};
use crate::repositories::messaging::sql::{
    ACTIVE_OTP_LINK_STATE_SQL, AGENT_PROPOSAL_SENT_SQL, CHANNEL_IDENTITY_CLAIMED_SQL,
    CHANNEL_LINK_LOCALE_SQL, CLAIM_BACKFILL_PUSH_SQL, CLAIM_DUE_OUTBOUND_SQL,
    CLEAR_PROPOSED_AGENT_IDS_SQL, COMPETING_CHANNEL_CONFIGS_SQL, CONFIGS_BY_CHANNEL_TYPE_SQL,
    CREATE_CHANNEL_LINK_SQL, CREATE_SESSION_SQL, DELETE_CHANNEL_CONFIG_SQL,
    DELETE_CHANNEL_LINK_SQL, DIRECT_MESSAGE_SESSION_SQL, ENQUEUE_OUTBOUND_SQL,
    GET_CHANNEL_CONFIG_SQL, GET_CHANNEL_LINK_SQL, INCREMENT_OTP_ATTEMPTS_SQL, INSERT_MESSAGE_SQL,
    INVALIDATE_OTP_LINK_STATES_SQL, LIST_CHANNEL_CONFIGS_SQL, LIST_CHANNEL_LINKS_FOR_USER_SQL,
    LIST_USER_CHANNEL_LINKS_SQL, LOGOUT_DELETE_LINK_SQL, LOGOUT_INVALIDATE_STATES_SQL,
    MARK_AGENT_PROPOSAL_SENT_SQL, MARK_CHANNEL_CONFIG_PLATFORM_SCOPE_SQL, PROPOSED_AGENT_IDS_SQL,
    REKEY_CHANNEL_LINK_SQL, REKEY_CHANNEL_SESSIONS_SQL, REKEY_RESUMABLE_TURNS_SQL,
    RESOLVE_CHANNEL_CONFIG_SQL, SESSION_BY_CHANNEL_IDENTITY_SQL, SESSION_BY_CONVERSATION_SQL,
    SESSION_BY_ID_SQL, SESSION_MESSAGES_SQL, SET_BOT_TOKEN_INDEX_SQL, SET_CHANNEL_LINK_LOCALE_SQL,
    SET_OTP_ON_LINK_STATE_SQL, SET_SESSION_CONVERSATION_SQL, SET_SIGNUP_PENDING_SQL,
    TOUCH_SESSION_SQL, UNINDEXED_BOT_TOKENS_SQL, UPDATE_OUTBOUND_STATUS_SQL,
    UPSERT_CHANNEL_CONFIG_SQL, USER_CHANNEL_LINK_LOCALE_SQL,
};
use crate::repositories::messaging::{
    CreateChannelLinkParams, CreateLinkStateParams, CreateSessionParams, EnqueueOutboundParams,
    InsertMessageParams, MessagingRepository, ReactionFeedbackTarget, RekeyChannelIdentityParams,
    SessionChat, UpsertChannelConfigParams,
};
use crate::repositories::messaging_backend::{
    impl_messaging_repository, instant_from_rfc3339, messaging_column_error,
};
use crate::repositories::messaging_proactive::{
    ProactiveNotice, ProactiveNoticePart, PROACTIVE_NOTICE_SQL, STAMP_NOTICE_CHAT_MESSAGE_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_messaging_repository!(PostgresDatabase, PgRow, NativeUuid);
