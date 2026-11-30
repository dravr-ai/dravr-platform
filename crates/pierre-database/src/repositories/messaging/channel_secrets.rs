// ABOUTME: Seals a messaging channel config's secrets on write and opens them on read, legacy plaintext passing through
// ABOUTME: The bot token also gets a keyed digest beside its ciphertext, which the claimed-identity check looks up by
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The secrets of `messaging_channel_configs` (carnet#1371).
//!
//! `api_key`, `api_secret`, `webhook_secret`, `verify_token` and `bot_token`
//! are Slack and Discord tokens, Telegram bot tokens, Meta app secrets and
//! webhook signing secrets: a database read used to hand them out. Each is
//! sealed under the data key with an AAD naming the row's tenant, its
//! channel type and the column ([`messaging_channel_secret_aad`]), so a
//! value never opens in another tenant's row, another channel's or another
//! column.
//!
//! A row written before this sealing holds the raw secret. A read returns it
//! as it is, and the rotation sweep seals it in place
//! ([`StoredSecretKind::holds_legacy_plaintext`]).
//!
//! The bot token is compared across tenants (a token one tenant's bot uses
//! cannot be claimed by another), so it is also stored as a keyed digest,
//! `bot_token_index`, and looked up by it.

use pierre_core::errors::AppResult;

use crate::backends::shared::encryption::HasEncryption;
use crate::backends::shared::key_material::{
    decrypt_stored_secret, messaging_channel_secret_aad, StoredSecretKind,
};
use crate::backends::shared::keyring::SealDomain;
use crate::keyed::{index_lookup, index_mac, KeyedDomain};

use super::UpsertChannelConfigParams;

/// A channel config's secrets as they are stored.
pub(crate) struct SealedChannelSecrets {
    pub(crate) api_key: Option<String>,
    pub(crate) api_secret: Option<String>,
    pub(crate) webhook_secret: Option<String>,
    pub(crate) verify_token: Option<String>,
    pub(crate) bot_token: Option<String>,
    /// The bot token's keyed digest, for the claimed-identity lookup.
    pub(crate) bot_token_index: Option<String>,
}

/// Seal every secret `params` carries for its tenant and channel.
///
/// # Errors
/// When the keyring cannot seal (a stale keyring once the keyset is adopted,
/// or a key it cannot use) or the digest cannot be made.
pub(crate) fn seal_channel_secrets(
    keys: &dyn HasEncryption,
    params: &UpsertChannelConfigParams<'_>,
) -> AppResult<SealedChannelSecrets> {
    let tenant_id = params.tenant_id.to_string();
    let seal = |kind: StoredSecretKind, value: Option<&str>| {
        value
            .map(|value| {
                keys.encrypt_data_with_aad(
                    SealDomain::Stored(kind),
                    value,
                    &messaging_channel_secret_aad(kind, &tenant_id, params.channel_type),
                )
            })
            .transpose()
    };
    Ok(SealedChannelSecrets {
        api_key: seal(StoredSecretKind::MessagingApiKey, params.api_key)?,
        api_secret: seal(StoredSecretKind::MessagingApiSecret, params.api_secret)?,
        webhook_secret: seal(
            StoredSecretKind::MessagingWebhookSecret,
            params.webhook_secret,
        )?,
        verify_token: seal(StoredSecretKind::MessagingVerifyToken, params.verify_token)?,
        bot_token: seal(StoredSecretKind::MessagingBotToken, params.bot_token)?,
        bot_token_index: params
            .bot_token
            .map(|token| bot_token_index(keys, token))
            .transpose()?,
    })
}

/// The stored secret `stored` of `kind`, opened: a legacy plaintext value as
/// it is, a sealed one under the row's tenant and channel.
///
/// # Errors
/// When a sealed value does not open, reported as a key-material failure.
pub(crate) fn open_channel_secret(
    keys: &dyn HasEncryption,
    kind: StoredSecretKind,
    tenant_id: &str,
    channel_type: &str,
    stored: Option<String>,
) -> AppResult<Option<String>> {
    stored
        .map(|stored| {
            if kind.holds_legacy_plaintext(&stored) {
                Ok(stored)
            } else {
                decrypt_stored_secret(
                    keys,
                    kind,
                    &stored,
                    &messaging_channel_secret_aad(kind, tenant_id, channel_type),
                )
            }
        })
        .transpose()
}

/// The keyed digest a bot token is stored under.
///
/// # Errors
/// When the digest cannot be made under the Index primary.
pub(crate) fn bot_token_index(keys: &dyn HasEncryption, token: &str) -> AppResult<String> {
    index_mac(keys, KeyedDomain::MessagingBotToken, token.as_bytes())
}

/// The two digests a lookup of `token` binds: one per live Index version.
///
/// # Errors
/// Never in practice: see [`index_lookup`].
pub(crate) fn bot_token_lookup(keys: &dyn HasEncryption, token: &str) -> AppResult<[String; 2]> {
    index_lookup(keys, KeyedDomain::MessagingBotToken, token.as_bytes())
}

/// Configs [`crate::repositories::messaging::MessagingRepository::key_unindexed_bot_tokens`]
/// gives their bot token's digest per call.
pub(crate) const BOT_TOKEN_INDEX_PAGE: i64 = 500;
