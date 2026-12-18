// ABOUTME: Handlers for /status and /me commands showing account overview
// ABOUTME: Data sources and groups by the names a person knows them by, and where they are writing from
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

use async_trait::async_trait;
use dravr_canot::commands::CommandResponse;
use pierre_core::errors::AppError;
use pierre_core::models::messaging::channel_display_name;
use pierre_core::models::{CHANNEL_TYPE_MOBILE, CHANNEL_TYPE_WEB};
use pierre_providers::backend_resolver;
use pierre_providers::registry::{global_registry, ProviderRegistry};

use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, KEY_STATUS_HEADER, KEY_STATUS_PROVIDERS_LABEL,
    KEY_STATUS_PROVIDERS_NONE, KEY_STATUS_WRITING_FROM, KEY_STATUS_WRITING_FROM_APP,
    KEY_STATUS_WRITING_FROM_WEB,
};
#[cfg(feature = "tools-groups")]
use pierre_contremaitre::messaging_strings::{KEY_STATUS_GROUPS_LABEL, KEY_STATUS_GROUPS_NONE};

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
            let names = groups.iter().map(|group| group.name.as_str());
            text.push_str(&groups_line(reg, locale, names));
        }

        if let Some(line) = writing_from_line(reg, locale, &ctx.channel_type) {
            text.push_str(&line);
        }

        Ok(CommandResponse::text(text))
    }
}

/// The groups line: the names of the groups the person is in, in the order
/// the store lists them, or the line saying they are in none. Names rather
/// than a count, which tells a person nothing they can act on and reads as a
/// fault at "0". The reply is delivered privately even when typed in a room
/// (the command is `personal`), so the names reach no one but their owner.
#[cfg(feature = "tools-groups")]
fn groups_line<'name>(
    reg: &MessagingStringsRegistry,
    locale: &str,
    names: impl Iterator<Item = &'name str>,
) -> String {
    let joined: String = names
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        reg.render(KEY_STATUS_GROUPS_NONE, locale, &[])
    } else {
        reg.render(KEY_STATUS_GROUPS_LABEL, locale, &[&joined])
    }
}

/// Where the person is writing from, in words: the Dravr app, Dravr on the
/// web, or a messaging app by the name its own canot descriptor gives it
/// ("Telegram"). `None` for a surface with no name a person would know (an
/// API key's thread, or a channel this build did not compile): the line is
/// left out rather than printing the stored `channel_type`, which is a wire
/// word and never copy.
fn writing_from_line(
    reg: &MessagingStringsRegistry,
    locale: &str,
    channel_type: &str,
) -> Option<String> {
    match channel_type {
        CHANNEL_TYPE_MOBILE => Some(reg.render(KEY_STATUS_WRITING_FROM_APP, locale, &[])),
        CHANNEL_TYPE_WEB => Some(reg.render(KEY_STATUS_WRITING_FROM_WEB, locale, &[])),
        slug => channel_display_name(slug)
            .map(|name| reg.render(KEY_STATUS_WRITING_FROM, locale, &[name])),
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
    use pierre_contremaitre::messaging_strings::{
        MessagingStringsRegistry, KEY_STATUS_WRITING_FROM, KEY_STATUS_WRITING_FROM_APP,
        KEY_STATUS_WRITING_FROM_WEB,
    };
    use pierre_core::constants::oauth::providers::{
        GARMIN, SCIOTTE, SCIOTTE_GARMIN, SCIOTTE_TRAININGPEAKS, STRAVA,
    };
    use pierre_core::models::{
        CHANNEL_TYPE_API, CHANNEL_TYPE_MOBILE, CHANNEL_TYPE_WEB, SUPPORTED_LOCALES,
    };
    use pierre_providers::registry::ProviderRegistry;

    use super::{provider_names, writing_from_line};

    #[test]
    fn the_app_and_the_web_are_named_in_words_in_every_locale() {
        let reg = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            let app = writing_from_line(&reg, locale, CHANNEL_TYPE_MOBILE)
                .expect("bug: the app is a surface a person knows");
            let web = writing_from_line(&reg, locale, CHANNEL_TYPE_WEB)
                .expect("bug: the web is a surface a person knows");
            // The wording is contremaitre's to change: the line is checked
            // against the surface's own key, never against a literal of it.
            for (line, slug, key) in [
                (&app, CHANNEL_TYPE_MOBILE, KEY_STATUS_WRITING_FROM_APP),
                (&web, CHANNEL_TYPE_WEB, KEY_STATUS_WRITING_FROM_WEB),
            ] {
                assert!(
                    !line.trim().is_empty(),
                    "bug: {locale} has no words for the {slug} surface"
                );
                assert_eq!(
                    *line,
                    reg.render(key, locale, &[]),
                    "bug: {locale} words the {slug} surface with another surface's line"
                );
                assert_ne!(
                    *line,
                    reg.render(KEY_STATUS_WRITING_FROM, locale, &[slug]),
                    "bug: {locale} prints the wire word {slug} as the surface"
                );
            }
            assert_ne!(app, web, "bug: {locale} words the app and the web alike");
        }
    }

    #[test]
    fn a_surface_with_no_name_a_person_knows_gets_no_line() {
        let reg = MessagingStringsRegistry::new();
        for slug in [CHANNEL_TYPE_API, "mystery"] {
            assert_eq!(
                writing_from_line(&reg, "en", slug),
                None,
                "bug: /status printed the wire word {slug}"
            );
        }
    }

    #[cfg(feature = "tools-groups")]
    #[test]
    fn the_groups_line_names_each_group_and_skips_a_blank_name() {
        use pierre_contremaitre::messaging_strings::KEY_STATUS_GROUPS_LABEL;

        let reg = MessagingStringsRegistry::new();
        let line = super::groups_line(&reg, "en", ["Trail Club", "  ", "Ultra Squad"].into_iter());
        assert!(
            line.contains("Trail Club, Ultra Squad"),
            "bug: the groups line does not name the groups: {line:?}"
        );
        assert_eq!(
            line,
            reg.render(KEY_STATUS_GROUPS_LABEL, "en", &["Trail Club, Ultra Squad"]),
            "bug: the groups line is not the catalogue's"
        );
    }

    #[cfg(feature = "tools-groups")]
    #[test]
    fn no_group_reads_as_words_rather_than_a_zero() {
        use std::iter;

        use pierre_contremaitre::messaging_strings::KEY_STATUS_GROUPS_NONE;

        let reg = MessagingStringsRegistry::new();
        for locale in SUPPORTED_LOCALES {
            let line = super::groups_line(&reg, locale, iter::empty());
            assert_eq!(
                line,
                reg.render(KEY_STATUS_GROUPS_NONE, locale, &[]),
                "bug: {locale} has no line for a person in no group"
            );
            assert!(
                !line.trim().is_empty() && !line.contains('0'),
                "bug: {locale} words no group as a count: {line:?}"
            );
        }
    }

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
