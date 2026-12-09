// ABOUTME: PostgreSQL-backed passkey, ceremony and enrolment-link repositories, emitted from the shared bodies in repositories/passkeys.rs
// ABOUTME: user_id is a native uuid column here, bound as a uuid
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use dravr_tronc::dates::Timestamp;
use pierre_core::errors::{AppError, AppResult};
use secrecy::ExposeSecret;
use sqlx::Row;
use uuid::Uuid;

use super::PostgresDatabase;
use crate::repositories::link_token_consume::{check_link_token, consume_link_token};
use crate::repositories::passkeys::{
    ceremony_from_row, enrolment_link_from_row, impl_passkey_repositories, passkey_error,
    passkey_from_row, NewPasskeyEnrolmentLink, PasskeyCeremony, PasskeyCeremonyRepository,
    PasskeyEnrolmentLink, PasskeyEnrolmentLinkRepository, UserPasskey, UserPasskeyRepository,
    CHECK_ENROLMENT_LINK_SQL, COUNT_RECENT_ENROLMENT_LINKS_SQL, DELETE_EXPIRED_CEREMONIES_SQL,
    DELETE_EXPIRED_ENROLMENT_LINKS_SQL, DELETE_OTHER_PASSKEYS_SQL, DELETE_PASSKEY_SQL,
    ENROLMENT_LINK_TOKEN, GET_PASSKEY_SQL, INSERT_CEREMONY_SQL, INSERT_ENROLMENT_LINK_SQL,
    INSERT_PASSKEY_SQL, LIST_PASSKEYS_SQL, TAKE_CEREMONY_SQL, UPDATE_PASSKEY_AFTER_USE_SQL,
};
use crate::repositories::uuid_columns::NativeUuid;

impl_passkey_repositories!(PostgresDatabase, NativeUuid);
