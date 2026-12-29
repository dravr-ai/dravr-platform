// ABOUTME: The AgentsRepository shell on PostgresDatabase — the shared body over the shared statements
// ABOUTME: Supplies the PgRow row type and the native uuid codec; no SQL of its own
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use std::collections::HashMap;

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::agents::{
    first_athlete_facing, Agent, AgentAssignment, AgentCategory, AgentFieldOverlay, AgentHandle,
    AgentListItem, AgentPrerequisites, AgentUserState, AgentVersion, AgentVisibility,
    CreateAgentRequest, CreateSystemAgentRequest, ListAgentsFilter, UpdateAgentRequest,
};
use pierre_core::models::TenantId;
use pierre_core::models::{split_visuals, AgentRuntimeContext};
use pierre_core::tokens::estimate_prompt_tokens;
use sqlx::postgres::PgRow;
use sqlx::Row;
use uuid::Uuid;

use super::PostgresDatabase;
use crate::database::agents::{compute_content_hash, compute_request_hash};
use crate::repositories::agent_rows::postgres::{
    row_to_agent, row_to_agent_list_item, row_to_agent_version,
};
use crate::repositories::agent_rows::{column, instant, token_count_bind};
use crate::repositories::agents::fork_sql::{
    COUNT_FORK_AS_INSTALL_SQL, FORK_AGENT_SQL, FORK_TRANSLATIONS_SQL, MOVE_MEMBERSHIP_SQL,
    OWNED_COPY_OF_SQL, RESELECT_FORK_SQL, RESTATE_TRANSLATIONS_SQL,
};
use crate::repositories::agents::reference::{agent_reference_error, agent_write_error};
use crate::repositories::agents::release::{
    agent_answers_a_group, agent_cannot_answer_a_group, agent_delete_error, agent_row_lock_sql,
    agent_runs_a_group, coach_facing, AgentRelease, StrandedGroups, AGENT_GROUPS_LEFT_SQL,
    DETACH_ROOM_CONVERSATIONS_SQL, FOLLOW_GROUP_AGENT_SQL, HAND_ON_AGENT_CONVERSATIONS_SQL,
    OWNED_AGENT_LINEAGE_SQL, REPOINT_AGENT_GROUPS_SQL,
};
use crate::repositories::agents::{
    translation_overlays_sql, AgentsRepository, AGENT_ASSIGNED_IN_TENANT_SQL, AGENT_BY_ID_SQL,
    AGENT_DATA_REQUIREMENTS_SQL, AGENT_IN_TENANT_EXISTS_SQL, AGENT_IS_SYSTEM_SQL,
    AGENT_OF_TENANT_SQL, AGENT_OWNED_SQL, AGENT_REACHABLE_SQL, AGENT_READABLE_SQL,
    AGENT_STARTUP_QUERY_SQL, AGENT_USE_TOTALS_SQL, ASSIGN_AGENT_SQL,
    CLEAR_UNREADABLE_SELECTIONS_SQL, COUNT_AGENTS_SQL, DELETE_AGENT_SQL, DELETE_SYSTEM_AGENT_SQL,
    DESELECT_AGENT_SQL, DETACH_UNREADABLE_CONVERSATIONS_SQL, ENSURE_ASSIGNMENT_SQL,
    FAVORITE_STATUS_SQL, FIND_INSTALLED_BY_HANDLE_SQL, GET_ACTIVE_AGENT_SQL,
    GET_AGENT_IN_TENANT_SQL, GET_AGENT_SQL, GET_SYSTEM_AGENT_SQL, GET_VERSION_SQL, HIDE_AGENT_SQL,
    INSERT_AGENT_IF_ABSENT_SQL, INSERT_AGENT_SQL, INSERT_SYSTEM_AGENT_SQL, INSERT_VERSION_SQL,
    LIST_AGENTS_SQL, LIST_ASSIGNMENTS_FOR_TENANT_SQL, LIST_ASSIGNMENTS_SQL,
    LIST_CATALOGUE_SYSTEM_AGENTS_SQL, LIST_HIDDEN_AGENTS_SQL, LIST_SYSTEM_AGENTS_SQL,
    LIST_VERSIONS_SQL, MAX_VERSION_SQL, RECORD_USAGE_SQL, REPOINT_GROUP_SQL, REVERT_AGENT_SQL,
    RUNTIME_CONTEXT_SQL, SEARCH_AGENTS_SQL, SELECT_AGENT_SQL, SELF_JOINED_GROUPS_SQL,
    SET_FAVORITE_SQL, SHOW_AGENT_SQL, UNASSIGN_AGENT_SQL, UPDATE_AGENT_SQL,
    UPDATE_SYSTEM_AGENT_SQL, USER_PREFERENCES_SQL,
};
use crate::repositories::agents_backend::{impl_agents_repository, GROUP_AGENT_SQL};
use crate::repositories::agents_helpers_backend::impl_agents_helpers;
use crate::repositories::agents_lifecycle_backend::impl_agent_lifecycle;
use crate::repositories::coaching_groups::MOVE_GROUP_CONVERSATIONS_SQL;
use crate::repositories::store_listings::{DECREMENT_INSTALLS_SQL, INCREMENT_INSTALLS_SQL};
use crate::repositories::uuid_columns::NativeUuid;

impl_agents_helpers!(PostgresDatabase, PgRow, NativeUuid);
impl_agents_repository!(PostgresDatabase, PgRow, NativeUuid);
impl_agent_lifecycle!(
    PostgresDatabase,
    PgRow,
    NativeUuid,
    "BEGIN",
    "FOR UPDATE",
    "FOR KEY SHARE"
);
