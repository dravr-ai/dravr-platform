// ABOUTME: The row projections of the one MessagingRepository body: each table's row as the JSON the wire carries
// ABOUTME: Expanded inside impl_messaging_repository!, so they read that body's column helpers for the backend row type
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Messaging row projections, written once for both backends.
//!
//! Split out of [`crate::repositories::messaging_backend`] when the channel
//! config's secrets were sealed (carnet#1371). The macro expands inside
//! `impl_messaging_repository!`, before its `MessagingRepository` impl, so it
//! names that body's column helpers (`text_column`, `text_column_opt`,
//! `stamp_column`, `stamp_column_opt`) and every type its shells `use`,
//! unqualified.

/// The row projections, for the backend row type `$row` and its uuid codec
/// `$ids`.
macro_rules! row_projections {
    ($row:ty, $ids:ident) => {
        /// The full channel config, secrets included and opened
        /// ([`open_channel_secret`]).
        fn channel_config_json(keys: &dyn HasEncryption, row: &$row) -> AppResult<Value> {
            let is_active: bool = row
                .try_get("is_active")
                .map_err(|e| messaging_column_error("is_active", &e))?;
            let platform_scope: bool = row
                .try_get("platform_scope")
                .map_err(|e| messaging_column_error("platform_scope", &e))?;
            let tenant_id = text_column(row, "tenant_id")?;
            let channel_type = text_column(row, "channel_type")?;
            let secret = |kind: StoredSecretKind| {
                open_channel_secret(
                    keys,
                    kind,
                    &tenant_id,
                    &channel_type,
                    text_column_opt(row, kind.column())?,
                )
            };
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "api_key": secret(StoredSecretKind::MessagingApiKey)?,
                "api_secret": secret(StoredSecretKind::MessagingApiSecret)?,
                "webhook_secret": secret(StoredSecretKind::MessagingWebhookSecret)?,
                "verify_token": secret(StoredSecretKind::MessagingVerifyToken)?,
                "account_id": text_column_opt(row, "account_id")?,
                "phone_number": text_column_opt(row, "phone_number")?,
                "bot_token": secret(StoredSecretKind::MessagingBotToken)?,
                "tenant_id": tenant_id,
                "channel_type": channel_type,
                "is_active": is_active,
                "platform_scope": platform_scope,
                "created_at": stamp_column(row, "created_at")?,
                "updated_at": stamp_column(row, "updated_at")?,
            }))
        }

        /// A channel config as the tenant's listing shows it: no secrets.
        fn channel_config_summary_json(row: &$row) -> AppResult<Value> {
            let is_active: bool = row
                .try_get("is_active")
                .map_err(|e| messaging_column_error("is_active", &e))?;
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "tenant_id": text_column(row, "tenant_id")?,
                "channel_type": text_column(row, "channel_type")?,
                "is_active": is_active,
                "created_at": stamp_column(row, "created_at")?,
                "updated_at": stamp_column(row, "updated_at")?,
            }))
        }

        /// A messaging session. `user_id` and `tenant_id` are uuid columns
        /// on Postgres, surfaced as text for the wire.
        fn session_json(row: &$row) -> AppResult<Value> {
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "user_id": $ids::read_text(row, "user_id")?,
                "tenant_id": $ids::read_text(row, "tenant_id")?,
                "channel_type": text_column(row, "channel_type")?,
                "channel_user_id": text_column(row, "channel_user_id")?,
                "channel_conversation_id": text_column_opt(row, "channel_conversation_id")?,
                "pierre_conversation_id": text_column_opt(row, "pierre_conversation_id")?,
                "is_direct_message": row.try_get::<Option<bool>, _>("is_direct_message")
                    .map_err(|e| messaging_column_error("is_direct_message", &e))?,
                "last_message_at": stamp_column(row, "last_message_at")?,
                "created_at": stamp_column(row, "created_at")?,
            }))
        }

        /// A message log row, without its raw webhook payload.
        fn message_json(row: &$row) -> AppResult<Value> {
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "tenant_id": text_column(row, "tenant_id")?,
                "session_id": text_column(row, "session_id")?,
                "direction": text_column(row, "direction")?,
                "channel_type": text_column(row, "channel_type")?,
                "channel_message_id": text_column(row, "channel_message_id")?,
                "sender_id": text_column(row, "sender_id")?,
                "content_type": text_column(row, "content_type")?,
                "content_body": text_column_opt(row, "content_body")?,
                "correlation_id": text_column(row, "correlation_id")?,
                "created_at": stamp_column(row, "created_at")?,
            }))
        }

        /// An outbound queue entry. `user_id` is a uuid column on Postgres,
        /// nullable on both.
        fn outbound_json(row: &$row) -> AppResult<Value> {
            let attempt_count: i32 = row
                .try_get("attempt_count")
                .map_err(|e| messaging_column_error("attempt_count", &e))?;
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "message_id": text_column_opt(row, "message_id")?,
                "tenant_id": text_column(row, "tenant_id")?,
                "user_id": $ids::read_text_opt(row, "user_id")?,
                "channel_type": text_column(row, "channel_type")?,
                "payload": text_column(row, "payload")?,
                "status": text_column(row, "status")?,
                "attempt_count": attempt_count,
                "next_retry_at": stamp_column_opt(row, "next_retry_at")?,
                "created_at": stamp_column(row, "created_at")?,
                "updated_at": stamp_column(row, "updated_at")?,
                "expires_at": stamp_column_opt(row, "expires_at")?,
                "reauth_tenant_id": text_column_opt(row, "reauth_tenant_id")?,
                "reauth_provider": text_column_opt(row, "reauth_provider")?,
                "turn_id": text_column_opt(row, "turn_id")?,
            }))
        }

        /// A channel link as the identity lookup returns it.
        fn channel_link_json(row: &$row) -> AppResult<Value> {
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "tenant_id": $ids::read_text(row, "tenant_id")?,
                "user_id": $ids::read_text(row, "user_id")?,
                "channel_type": text_column(row, "channel_type")?,
                "channel_user_id": text_column(row, "channel_user_id")?,
                "display_name": text_column_opt(row, "display_name")?,
                "linked_at": stamp_column(row, "linked_at")?,
            }))
        }

        /// A channel link as the user's listing returns it: the identity
        /// projection plus the link's own locale. Callers read
        /// `link["locale"]` to address proactive messages; without it every
        /// one went out in the default locale.
        fn user_channel_link_json(row: &$row) -> AppResult<Value> {
            let mut link = channel_link_json(row)?;
            if let Value::Object(map) = &mut link {
                map.insert(
                    "locale".to_owned(),
                    text_column_opt(row, "locale")?.map_or(Value::Null, Value::String),
                );
            }
            Ok(link)
        }

        /// A live in-chat OTP link state. `user_id` is NULL until the flow
        /// completes; the optional columns arrived by later migrations.
        fn otp_link_state_json(row: &$row) -> AppResult<Value> {
            let otp_attempts: i32 = row
                .try_get("otp_attempts")
                .map_err(|e| messaging_column_error("otp_attempts", &e))?;
            Ok(serde_json::json!({
                "id": text_column(row, "id")?,
                "tenant_id": $ids::read_text(row, "tenant_id")?,
                "user_id": $ids::read_text_opt(row, "user_id")?,
                "channel_type": text_column(row, "channel_type")?,
                "code": text_column(row, "code")?,
                "method": text_column(row, "method")?,
                "channel_user_id": text_column_opt(row, "channel_user_id")?,
                "sender_name": text_column_opt(row, "sender_name")?,
                "otp_step": text_column_opt(row, "otp_step")?,
                "email": text_column_opt(row, "email")?,
                "otp_hash": text_column_opt(row, "otp_hash")?,
                "otp_attempts": otp_attempts,
                "locale": text_column_opt(row, "locale")?,
                "expires_at": stamp_column(row, "expires_at")?,
                "created_at": stamp_column(row, "created_at")?,
            }))
        }
    };
}

pub(crate) use row_projections;
