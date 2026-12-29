// ABOUTME: Which workspace's bot a stored channel config names, read off the config itself
// ABOUTME: Platform scope, credential equality and the bot a socket receives as, for every ingress path to agree on
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use hex::FromHex;
use pierre_core::constant_time::matches_configured_secret;
use pierre_core::models::messaging::ChannelType;
use pierre_core::models::TenantId;
use pierre_database::repositories::MessagingRepository;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use tracing::warn;

/// Whether a channel config is the deployment's own bot, which answers every
/// athlete whatever workspace they live in, rather than one workspace's.
pub(crate) fn is_platform_scope(config: &Value) -> bool {
    config
        .get("platform_scope")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The Ed25519 key a Discord config's `webhook_secret` spells: 32 bytes of
/// hex. `None` for any other text, which verifies nothing.
///
/// Two configs hold the same key when these bytes are equal, whatever the
/// letter case each was typed in.
pub(crate) fn discord_public_key(text: &str) -> Option<[u8; 32]> {
    <[u8; 32]>::from_hex(text).ok()
}

/// The Discord key a stored `config` verifies with, when it holds a valid one.
pub(crate) fn config_discord_key(config: &Value) -> Option<[u8; 32]> {
    config
        .get("webhook_secret")
        .and_then(Value::as_str)
        .and_then(discord_public_key)
}

/// The workspace that owns a stored `config`.
pub(crate) fn config_tenant(config: &Value) -> Option<TenantId> {
    config
        .get("tenant_id")
        .and_then(Value::as_str)
        .and_then(|raw| TenantId::parse_str(raw).ok())
}

/// The first of `configs` whose `field` holds `secret`. Whitespace around
/// either is not part of it; a blank secret is held by none.
pub(crate) fn config_holding<'config>(
    configs: &'config [Value],
    field: &str,
    secret: &SecretString,
) -> Option<&'config Value> {
    let secret = secret.expose_secret().trim().as_bytes();
    configs.iter().find(|config| {
        config
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|stored| matches_configured_secret(secret, stored.trim().as_bytes()))
    })
}

/// The bot a socket receives as: Slack Socket Mode or the Discord Gateway.
///
/// A socket frame carries no signature to match against the stored configs.
/// The connection was opened with the deployment's own credentials, so what
/// arrives on it belongs to the config those credentials are stored in.
#[derive(Debug, Clone)]
pub struct SocketBot {
    channel: ChannelType,
    token: Option<SecretString>,
}

impl SocketBot {
    /// The bot `channel`'s socket runs for, sending with `token`, the
    /// deployment's bot token for it.
    #[must_use]
    pub const fn new(channel: ChannelType, token: Option<SecretString>) -> Self {
        Self { channel, token }
    }

    /// The workspace and config of this bot, or `None`, logged, when none is
    /// stored: a frame no config claims is dropped, never handed to a
    /// workspace that only happens to use the same channel.
    pub(crate) async fn config(
        &self,
        messaging: &dyn MessagingRepository,
    ) -> Option<(TenantId, Value)> {
        let configs = match messaging
            .get_configs_by_channel_type(&self.channel.to_string())
            .await
        {
            Ok(configs) => configs,
            Err(e) => {
                warn!(channel = %self.channel, error = %e, "Socket ingress: the stored configs could not be read");
                return None;
            }
        };
        let found = self
            .pick(&configs)
            .and_then(|config| Some((config_tenant(config)?, config.clone())));
        if found.is_none() {
            warn!(
                channel = %self.channel,
                config_count = configs.len(),
                "Socket ingress: no stored config is this socket's bot; dropped"
            );
        }
        found
    }

    /// This bot's config among `configs`, which the repository ranks
    /// platform scope first: the deployment's own, else the one holding the
    /// token the socket's bot sends with.
    fn pick<'config>(&self, configs: &'config [Value]) -> Option<&'config Value> {
        configs
            .iter()
            .find(|config| is_platform_scope(config))
            .or_else(|| config_holding(configs, self.token_field(), self.token.as_ref()?))
    }

    /// The config field the channel's bot token is stored in.
    const fn token_field(&self) -> &'static str {
        match self.channel {
            ChannelType::Slack => "api_key",
            _ => "bot_token",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_discord_key_is_compared_by_its_bytes() {
        let lower = "ab".repeat(32);
        let key = discord_public_key(&lower);
        assert_eq!(
            key,
            Some([0xab; 32]),
            "bug: 64 hex characters are the 32-byte key they spell"
        );
        assert_eq!(
            config_discord_key(&json!({ "webhook_secret": lower.to_uppercase() })),
            key,
            "bug: letter case makes one key two"
        );
    }

    #[test]
    fn text_that_is_not_32_bytes_of_hex_is_no_discord_key() {
        for text in [
            String::new(),
            "ab".repeat(31),
            "ab".repeat(33),
            "zz".repeat(32),
            format!(" {}", "ab".repeat(32)),
        ] {
            assert_eq!(
                discord_public_key(&text),
                None,
                "bug: {text:?} was read as a key"
            );
        }
    }

    /// The deployment's bot on `channel`, sending with `token`.
    fn socket(channel: ChannelType, token: &str) -> SocketBot {
        SocketBot::new(channel, Some(SecretString::from(token.to_owned())))
    }

    #[test]
    fn a_socket_runs_for_the_platform_config_first() {
        let configs = [
            json!({ "id": "workspace", "bot_token": "deployment-token" }),
            json!({ "id": "platform", "platform_scope": true, "bot_token": "rotated" }),
        ];
        let picked = socket(ChannelType::Discord, "deployment-token").pick(&configs);
        assert_eq!(
            picked.map(|config| &config["id"]),
            Some(&json!("platform")),
            "bug: the deployment's own config is not the socket's"
        );
    }

    #[test]
    fn without_a_platform_config_a_socket_runs_for_the_one_holding_its_token() {
        let slack = [
            json!({ "id": "other", "api_key": "xoxb-other" }),
            json!({ "id": "own", "api_key": "xoxb-deployment\n" }),
        ];
        assert_eq!(
            socket(ChannelType::Slack, "xoxb-deployment")
                .pick(&slack)
                .map(|config| &config["id"]),
            Some(&json!("own")),
            "bug: Slack's token is read from the API key"
        );
        let discord = [
            json!({ "id": "other", "bot_token": "other-token" }),
            json!({ "id": "own", "bot_token": "deployment-token" }),
        ];
        assert_eq!(
            socket(ChannelType::Discord, "deployment-token")
                .pick(&discord)
                .map(|config| &config["id"]),
            Some(&json!("own")),
            "bug: Discord's token is read from the bot token"
        );
    }

    #[test]
    fn a_socket_runs_for_no_other_workspaces_config() {
        let configs = [
            json!({ "bot_token": "other-token" }),
            json!({ "bot_token": "" }),
            json!({}),
        ];
        for bot in [
            socket(ChannelType::Discord, "deployment-token"),
            socket(ChannelType::Discord, " "),
            SocketBot::new(ChannelType::Discord, None),
        ] {
            assert_eq!(
                bot.pick(&configs),
                None,
                "bug: a config the deployment does not hold was picked"
            );
        }
    }

    #[test]
    fn only_a_marked_config_is_platform_scope() {
        assert!(
            is_platform_scope(&json!({ "platform_scope": true })),
            "bug: the deployment's own config is not recognised"
        );
        assert!(
            !is_platform_scope(&json!({ "platform_scope": false })),
            "bug: a workspace's config passes for the deployment's"
        );
        assert!(
            !is_platform_scope(&json!({})),
            "bug: a config that names no scope passes for the deployment's"
        );
    }
}
