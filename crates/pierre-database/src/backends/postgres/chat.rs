// ABOUTME: PostgreSQL-backed ChatRepository, emitted from the shared implementation in repositories/chat.rs
// ABOUTME: user_id, group_id and added_by are uuid columns and the timestamps TIMESTAMPTZ: the codec parses and renders
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::admin::scope::AdminScope;
use pierre_core::constants::oauth_providers::{
    consent_sources_column, consent_sources_from_column,
};
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::a2a::user_task_key;
use pierre_core::models::roster_display_name;
use pierre_core::models::{
    AddMessageParams, AnsweredBy, AnsweringAgent, ConversationLastMessage, ConversationPage,
    ConversationParticipant, ConversationRecord, ConversationSummary, MessageFeedbackRecord,
    MessagePage, MessageRecord, ParticipantRole, TenantId, ThreadTopic,
    UpsertMessageFeedbackParams, CHANNEL_TYPE_WEB, COMMAND_FINISH_REASON, DIVIDER_FINISH_REASON,
    NOTICE_FINISH_REASON, STOPPED_TURN_FINISH_REASON,
};
use pierre_core::models::{CarriedReads, RowPlace};
use pierre_core::transport::TransportPolicy;
use sqlx::postgres::PgRow;
use sqlx::Row;
use uuid::Uuid;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::agents::reference::agent_reference_error;
use crate::repositories::chat::personal_sql::{
    DESIGNATE_PERSONAL_SQL, LATEST_PERSONAL_CONVERSATION_SQL, PERSONAL_CONVERSATION_SQL,
    PLAN_THREAD_CONVERSATION_SQL,
};
use crate::repositories::chat::{
    owner_slot_lock_sql, AssistantMessage, ChatRepository, GroupRoomClaim, NewConversation,
    Reactivation, SlotClaim, ADD_MESSAGE_SQL, ADVANCE_READ_MARKER_SQL,
    ASSISTANT_MESSAGES_AFTER_SQL, BUMP_CONVERSATION_TOKENS_SQL, CAS_ONBOARDING_STATE_SQL,
    CLEAR_READ_MARKER_SQL, CONTENT_HEAD_CHARS, COUNT_ACTIVE_SINCE_SQL, COUNT_CONVERSATIONS_SQL,
    CREATE_CONVERSATION_SQL, CREATE_OWNER_PARTICIPANT_SQL, FIND_GROUP_CONVERSATION_SQL,
    GET_CONVERSATION_SQL, GET_MESSAGES_SQL, GET_RECENT_MESSAGES_SQL, HAS_AGENT_INTRODUCTION_SQL,
    LATEST_CHANNEL_THREAD_SQL, LIST_ONBOARDING_STATES_SQL, MESSAGE_READ_SQL, READ_TARGET_SQL,
    RECENT_CONVERSATIONS_ADMIN_SQL, RECORD_AGENT_INTRODUCTION_SQL, SET_AGENT_ID_SQL,
    SET_CHANNEL_SQL, SET_GROUP_ID_SQL, SET_ONBOARDING_STATE_SQL, SET_SESSION_ID_SQL,
    TOUCH_CONVERSATION_SQL, UPDATE_TITLE_SQL,
};
use crate::repositories::chat_archive::{
    ARCHIVED_SLOT_SQL, ARCHIVE_CONVERSATION_SQL, IS_ARCHIVED_SQL, REACTIVATE_CONVERSATION_SQL,
};
use crate::repositories::chat_backend::impl_chat_repository;
use crate::repositories::chat_delete::{
    conversation_row_lock_sql, DELETE_CONVERSATION_SQL, DELETE_CONVERSATION_TASKS_SQL,
    DELETE_EMPTY_CONVERSATION_SQL,
};
use crate::repositories::chat_feedback::{
    CONVERSATION_FEEDBACK_SQL, DELETE_FEEDBACK_SQL, FEEDBACK_BY_ID_SQL, GET_FEEDBACK_SQL,
    UPSERT_FEEDBACK_SQL,
};
use crate::repositories::chat_list::{
    COUNT_PARTICIPATING_SQL, LIST_CONVERSATIONS_SQL, ROOM_THREAD_GROUPS_SQL,
    SHARES_PRIVATE_THREAD_SQL, SUBJECT_THREAD_ATHLETES_SQL,
};
use crate::repositories::chat_member_rows::{
    recent_prompt_messages_sql, row_places_sql, DurableRows, MemberReplay, ReadableReads, RowRead,
    WindowCount, DURABLE_MESSAGES_SQL, MEMBER_READS_SQL, MESSAGE_CONVERSATION_SQL,
    MESSAGE_READS_SQL, OFFERING_ROWS_SQL, PROMPT_WINDOW_FLOOR_SQL, RECORD_MESSAGE_MEMBER_SQL,
    THREAD_READ_KEYS_SQL,
};
use crate::repositories::chat_participants::{
    ADD_PARTICIPANT_SQL, GET_PARTICIPANT_SQL, LIST_PARTICIPANTS_SQL, REMOVE_PARTICIPANT_SQL,
};
use crate::repositories::chat_rows::{
    chat_column_error, instant_from_rfc3339, row_place, stamp_column,
};
use crate::repositories::chat_stop_notice::SET_STOPPED_NOTICE_BLOCKS_SQL;
use crate::repositories::chat_subject::{
    NewSubjectConversation, OpenedSubjectThread, SubjectBinding, SubjectThreads,
    BIND_SUBJECT_CONVERSATION_SQL, CREATE_SUBJECT_CONVERSATION_SQL,
    REOPEN_SUBJECT_CONVERSATION_SQL, SUBJECT_CONVERSATION_SQL,
};
use crate::repositories::memory::consent_sources_column_of;
use crate::repositories::uuid_columns::NativeUuid;

impl_chat_repository!(
    PostgresDatabase,
    PgRow,
    NativeUuid,
    "FOR NO KEY UPDATE",
    "BEGIN",
    "FOR UPDATE"
);
