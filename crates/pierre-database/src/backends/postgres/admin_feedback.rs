// ABOUTME: PostgreSQL-backed AdminFeedbackRepository, emitted from the shared body in repositories/admin_feedback.rs
// ABOUTME: The admin Feedback screen's reads, each in one admin scope
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::admin::scope::AdminScope;
use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::TenantId;
use pierre_core::uuid_utils::parse_uuid;
use sqlx::postgres::PgRow;
use sqlx::Row;

use crate::backends::postgres::PostgresDatabase;
use crate::repositories::admin_feedback::{
    athlete_pattern, impl_admin_feedback_repository, kept_rating, message_cursor, newest_first,
    reads, AdminFeedbackDetail, AdminFeedbackItem, AdminFeedbackKind, AdminFeedbackPage,
    AdminFeedbackReply, AdminFeedbackRepository, GET_MESSAGE_SQL, GET_RATING_SQL,
    LIST_MESSAGES_SQL, LIST_RATINGS_SQL, MESSAGE_REPLIES_SQL, RATING_REPLIES_SQL, REPLIES_MAX,
};
use crate::repositories::feedback_messages::{
    about_from_columns, image_from_columns, instant_from_millis, FeedbackAbout, FeedbackAuthor,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_admin_feedback_repository!(PostgresDatabase, NativeUuid, PgRow);
