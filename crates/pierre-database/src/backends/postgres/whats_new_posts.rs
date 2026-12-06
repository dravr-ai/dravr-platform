// ABOUTME: PostgreSQL-backed WhatsNewPostsRepository, emitted from the shared body in repositories/whats_new_posts.rs
// ABOUTME: ids are native uuid columns here, bound as uuids
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use pierre_core::errors::{AppError, AppResult};
use pierre_core::models::{WhatsNewBroadcast, WhatsNewPost};
use pierre_core::pagination::{Cursor, CursorPage};
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::uuid_columns::NativeUuid;
use crate::repositories::whats_new_posts::{
    impl_whats_new_posts_repository, page_of, post_from_row, posts_error, published_now,
    NewWhatsNewPost, WhatsNewPostsRepository, INSERT_WHATS_NEW_POST_SQL,
    LIST_WHATS_NEW_POSTS_AFTER_SQL, LIST_WHATS_NEW_POSTS_SQL, RECORD_EMAIL_BROADCASTS_SQL,
    WHATS_NEW_POST_BY_SLUG_SQL,
};

impl_whats_new_posts_repository!(PostgresDatabase, NativeUuid);
