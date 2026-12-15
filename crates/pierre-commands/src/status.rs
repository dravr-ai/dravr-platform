// ABOUTME: Handlers for /status and /me commands showing account overview
// ABOUTME: Returns connected providers, active agent, and group membership
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use pierre_core::errors::AppError;
use pierre_providers::backend_resolver;
use pierre_providers::registry::{global_registry, ProviderRegistry};

#[cfg(feature = "tools-groups")]
use pierre_contremaitre::messaging_strings::KEY_STATUS_GROUPS_LABEL;
use pierre_contremaitre::messaging_strings::{
    KEY_STATUS_CHANNEL_LABEL, KEY_STATUS_HEADER, KEY_STATUS_PROVIDERS_LABEL,
    KEY_STATUS_PROVIDERS_NONE,
};

use crate::{CommandHandler, PlatformCommandContext};

/// Handler for `/status` — account summary
#[derive(Debug)]
pub struct StatusHandler;

#[async_trait]
impl CommandHandler for StatusHandler {
    async fn execute(&self, ctx: &PlatformCommandContext) -> Result<CommandResponse, AppError> {
        let reg = ctx.ctx.messaging_strings_registry();
        let locale = ctx.locale.as_str();
        let mut text = String::with_capacity(256);
        text.push_str(&reg.render(KEY_STATUS_HEADER, locale, &[]));

        // Connected providers
        let connections = ctx
            .ctx
            .repos()
            .provider_connections
            .get_for_user(ctx.user_id, None)
            .await
            .unwrap_or_default();

        if connections.is_empty() {
            text.push_str(&reg.render(KEY_STATUS_PROVIDERS_NONE, locale, &[]));
        } else {
            let registry = global_registry();
            let joined = provider_names(&registry, connections.iter().map(|c| c.provider.as_str()));
            text.push_str(&reg.render(KEY_STATUS_PROVIDERS_LABEL, locale, &[&joined]));
        }

        // Groups
        #[cfg(feature = "tools-groups")]
        {
            let groups = ctx
                .ctx
                .repos()
                .groups
                .list_groups_for_user(ctx.user_id)
                .await
                .unwrap_or_default();
            let count = groups.len().to_string();
            text.push_str(&reg.render(KEY_STATUS_GROUPS_LABEL, locale, &[&count]));
        }

        text.push_str(&reg.render(KEY_STATUS_CHANNEL_LABEL, locale, &[&ctx.channel_type]));

        Ok(CommandResponse::text(text))
    }
}

/// The athlete-facing names of the connected providers, in connection order: each storage key
/// (`sciotte_trainingpeaks`) as its brand name (`TrainingPeaks`), read through
/// [`backend_resolver::brand_name`] so both halves of a mirror pair (`garmin` and
/// `sciotte_garmin`) read as one brand, as every other athlete-facing label does. A key the
/// registry does not know is shown as stored rather than dropped, and a brand two backends
/// share appears once.
fn provider_names<'key>(
    registry: &ProviderRegistry,
    keys: impl Iterator<Item = &'key str>,
) -> String {
    let mut names: Vec<&str> = Vec::new();
    for key in keys {
        let name = backend_resolver::brand_name(registry, key).unwrap_or(key);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use pierre_core::constants::oauth::providers::{
        GARMIN, SCIOTTE, SCIOTTE_GARMIN, SCIOTTE_TRAININGPEAKS, STRAVA,
    };
    use pierre_providers::registry::ProviderRegistry;

    use super::provider_names;

    #[test]
    fn a_storage_key_is_shown_by_its_brand_name() {
        let registry = ProviderRegistry::new();
        let shown = provider_names(&registry, [SCIOTTE_TRAININGPEAKS].into_iter());
        assert_eq!(
            shown, "TrainingPeaks",
            "bug: /status leaked a storage key to the athlete"
        );
    }

    #[test]
    fn no_registered_key_is_shown_as_stored() {
        let registry = ProviderRegistry::new();
        let keys = registry.supported_providers();
        assert!(
            !keys.is_empty(),
            "bug: the default build registers no provider to check"
        );
        for key in keys {
            let shown = provider_names(&registry, [key].into_iter());
            assert_ne!(
                shown, key,
                "bug: registered key {key} has no brand name in /status"
            );
        }
    }

    #[test]
    fn both_halves_of_a_mirror_pair_read_as_one_brand() {
        let registry = ProviderRegistry::new();
        let shown = provider_names(
            &registry,
            [STRAVA, SCIOTTE, GARMIN, SCIOTTE_GARMIN].into_iter(),
        );
        assert_eq!(
            shown, "Strava, Garmin",
            "bug: a mirror pair listed one brand twice"
        );
    }

    #[test]
    fn an_unknown_key_is_shown_as_stored_and_a_repeated_name_once() {
        let registry = ProviderRegistry::new();
        let shown = provider_names(&registry, ["mystery", "mystery", "other"].into_iter());
        assert_eq!(
            shown, "mystery, other",
            "bug: an unknown key was dropped or repeated"
        );
    }
}
