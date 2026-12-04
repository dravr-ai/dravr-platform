// ABOUTME: Publishes the slash-command catalogue to the channels that show a bot's menu, at startup
// ABOUTME: Telegram's / menu and bot description, and Messenger's persistent menu, for the bot and page the binary names
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The startup menu publish.
//!
//! This is a step of the server binary's boot, not of building a
//! [`ServerContext`]: it talks to the deployment's real bot. It used to run
//! inside the context constructor with a token the publishers read from the
//! process environment, so every test that built a context on a developer's
//! machine republished the real bot's menu (carnet#1600). Now the binary
//! awaits [`publish_channel_menus`] once, before it binds, with the
//! [`ChannelMenuTargets`] its configuration names, and nothing else does.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use dravr_canot::commands::{CommandDefinition, CommandRegistry};
use futures_util::FutureExt;
use pierre_commands::requires_argument;
use pierre_config::environment::ChannelCredentials;
use pierre_core::models::SUPPORTED_LOCALES;
use pierre_services::messenger_persistent_menu::{publish_messenger_menu, MessengerPage};
use pierre_services::telegram_bot_commands::{
    publish_telegram_commands, publish_telegram_descriptions, telegram_description_calls,
    CommandScope, TelegramBot, PERSONAL_MARKER,
};
use tokio::time;
use tracing::{error, info, warn};

use crate::mcp::resources::ServerContext;

/// One `setMyCommands` call: the entries, the scope and the `language_code` they are for.
type TelegramMenuList = (Vec<(String, String)>, CommandScope, Option<&'static str>);

/// The bot and the page a deployment's menus are published to.
///
/// `None` is a channel the deployment does not run: nothing is sent for it
/// and nothing is logged.
///
/// LIMITATION(registre#1674): `ChannelMenuTargets` has no `WhatsApp` target, so nothing
/// publishes the `/` command list `WhatsApp` shows (`conversational_automation`).
#[derive(Debug, Clone, Default)]
pub struct ChannelMenuTargets {
    /// The Telegram bot whose `/` menu and description are published.
    pub telegram: Option<TelegramBot>,
    /// The Messenger page whose persistent menu is published.
    pub messenger: Option<MessengerPage>,
}

impl ChannelMenuTargets {
    /// The bot and the page `channels` names, on each channel's own API.
    #[must_use]
    pub fn from_config(channels: &ChannelCredentials) -> Self {
        Self {
            telegram: channels.telegram_bot_token.clone().map(TelegramBot::new),
            messenger: channels
                .messenger_page_access_token
                .clone()
                .map(MessengerPage::new),
        }
    }
}

/// How long the boot waits for the menu publish before binding without it.
///
/// A full publish is about a dozen sequential calls to the Bot API and one to
/// the Graph API, a few seconds when both answer; twenty seconds leaves room
/// for a slow channel API without letting an unreachable one hold the boot
/// near Cloud Run's startup deadline.
const BOOT_MENU_PUBLISH_BUDGET: Duration = Duration::from_secs(20);

/// Publish the catalogue `resources` dispatches to `targets`, awaited within
/// [`BOOT_MENU_PUBLISH_BUDGET`].
///
/// The server binary awaits this before it binds: startup is the one time
/// Cloud Run guarantees the instance CPU under `cpu_idle` (ADR-037), so a
/// publish detached past it would only progress while later requests are
/// served, and die with an instance reaped first. A publish past its budget is
/// dropped with a warning and the boot continues on the menus the channels
/// already show; each call that fails is logged by its publisher. Does
/// nothing when there is nothing to publish (see [`channel_menu_publish`]).
pub async fn publish_channel_menus(resources: &ServerContext, targets: ChannelMenuTargets) {
    let Some(publish) = channel_menu_publish(resources, targets) else {
        return;
    };
    if publish_within(publish, BOOT_MENU_PUBLISH_BUDGET).await {
        info!("Channel command menus published");
    }
}

/// Run `publish` to completion within `budget`; `false`, logged, when it ran
/// out or panicked.
///
/// A panic is caught: the menus are not worth a boot, and the server binds
/// whatever a channel API answered.
async fn publish_within(publish: impl Future<Output = ()>, budget: Duration) -> bool {
    match time::timeout(budget, AssertUnwindSafe(publish).catch_unwind()).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => {
            error!("Channel command-menu publish panicked; booting without it");
            false
        }
        Err(_) => {
            warn!(
                budget_secs = budget.as_secs(),
                "Channel command-menu publish ran past its boot budget; booting without it"
            );
            false
        }
    }
}

/// The entries of Messenger's persistent menu: the plain DM list less every
/// command that needs a value typed after it.
///
/// A menu row sends the bare command, which such a command cannot complete
/// (`/timezone` answers with its usage, `/deleteaccount` asks for the email
/// to type back), while each row costs one of the twenty Meta allows.
/// `/help` lists every command, those included, with its arguments. `arg_specs` maps a command's name to its argument
/// signature (`CommandCatalog::arg_specs`); `None`, a build with no
/// catalogue, keeps every entry.
#[must_use]
fn messenger_menu_commands(
    registry: &CommandRegistry,
    arg_specs: Option<&HashMap<String, String>>,
) -> Vec<(String, String)> {
    let needs_argument = |name: &str| {
        arg_specs
            .and_then(|specs| specs.get(name))
            .is_some_and(|signature| requires_argument(signature))
    };
    // The rows come from the menu's own build (one token per command, an
    // alias standing in for a multi-word one); this only removes some. Each
    // row's token is matched to its command through the same build.
    let untappable: HashSet<String> = registry
        .bot_command_list_described(|definition| definition.name.clone())
        .into_iter()
        .filter(|(_, name)| needs_argument(name))
        .map(|(token, _)| token)
        .collect();
    registry
        .bot_command_list()
        .into_iter()
        .filter(|(token, _)| !untappable.contains(token))
        .collect()
}

/// The publish of the catalogue `resources` dispatches to `targets`: every
/// call, in order, made when the future returned is run.
///
/// Telegram's `/` menu goes out per locale and as two lists each: the default
/// scope every chat falls back to, and a group list carrying the SAME
/// commands with the personal ones marked, so a shared room can tell which
/// entries act on one member alone without losing the ability to discover
/// them. Descriptions come from the five-locale strings registry, so the menu
/// reads in the athlete's language; a list with no `language_code` is the
/// fallback for a locale the registry does not speak.
///
/// `None` when there is nothing to publish: no target, or a host built
/// without the command catalogue.
#[must_use]
pub fn channel_menu_publish(
    resources: &ServerContext,
    targets: ChannelMenuTargets,
) -> Option<impl Future<Output = ()> + Send + 'static> {
    if targets.telegram.is_none() && targets.messenger.is_none() {
        return None;
    }
    let registry = resources.common.command_registry.as_ref()?;
    let personal = &resources.common.personal_commands;
    let strings = Arc::clone(&resources.mcp.messaging_strings_registry);

    let mut lists: Vec<TelegramMenuList> = Vec::new();
    // The `/` menu is published in every locale the platform speaks —
    // the one list, not a copy of it.
    for locale in SUPPORTED_LOCALES {
        let describe =
            |d: &CommandDefinition| strings.command_description(&d.name, &d.description, locale);
        let all_commands = registry.bot_command_list_described(describe);
        let group_commands = registry.bot_command_list_described(|d| {
            if personal.contains(&d.name) {
                format!("{PERSONAL_MARKER}{}", describe(d))
            } else {
                describe(d)
            }
        });
        lists.push((all_commands, CommandScope::Default, Some(locale)));
        lists.push((group_commands, CommandScope::AllGroupChats, Some(locale)));
    }
    // The frontmatter's own English line is the fallback list.
    lists.push((registry.bot_command_list(), CommandScope::Default, None));
    lists.push((
        registry.bot_command_list_described(|d| {
            if personal.contains(&d.name) {
                format!("{PERSONAL_MARKER}{}", d.description)
            } else {
                d.description.clone()
            }
        }),
        CommandScope::AllGroupChats,
        None,
    ));
    // Messenger's menu is the plain DM list in the frontmatter's language,
    // less the commands a tap cannot run.
    let messenger_commands =
        messenger_menu_commands(registry, resources.common.command_arg_specs.as_deref());
    // The bot's description — the empty chat's text and the profile's
    // one-line pitch — in the same languages as the menu (carnet#829).
    let descriptions = telegram_description_calls(&strings, &SUPPORTED_LOCALES);

    Some(async move {
        if let Some(bot) = &targets.telegram {
            for (commands, scope, language_code) in &lists {
                publish_telegram_commands(bot, commands, *scope, *language_code).await;
            }
            publish_telegram_descriptions(bot, &descriptions).await;
        }
        // Messenger has no group thread, so its menu is the DM list —
        // the same one, unmarked.
        // `publish_messenger_menu` and `publish_telegram_commands` are
        // the only always-on menu publishers, by decision: elsewhere
        // `/help` is the menu. WhatsApp is a registered gap, not a
        // decision: see `ChannelMenuTargets`. Slack's
        // only programmatic path replaces the whole app config
        // app-globally behind a 12h human-bootstrapped token, and its
        // slash commands cannot be invoked in threads, where the
        // agent conversation lives. Discord has a bulk-register
        // endpoint (`PUT /applications/{app_id}/commands`), but a
        // registered name moves `/name` off the Gateway text path it
        // arrives on today and onto the Interactions webhook, which
        // cannot serve it: dravr-canot keeps an APPLICATION_COMMAND's
        // first option value and drops `data.name`, and the webhook
        // answers `{"status":"ok"}` where Discord requires an
        // interaction response. Publishing a menu there would turn
        // working typed commands into failed ones.
        if let Some(page) = &targets.messenger {
            publish_messenger_menu(page, &messenger_commands).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::path::Path;

    use pierre_commands::load_command_catalog;

    use super::*;

    /// The repository's `commands/` catalogue: its registry and the argument
    /// signature of each command that takes arguments.
    fn catalogue() -> (CommandRegistry, HashMap<String, String>) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../commands");
        let catalog = load_command_catalog(&root);
        assert!(
            catalog.definitions.len() > 10,
            "the commands/ catalogue should have loaded from {}",
            root.display()
        );
        let mut registry = CommandRegistry::new();
        for definition in catalog.definitions {
            registry.register(definition);
        }
        (registry, catalog.arg_specs)
    }

    #[test]
    fn the_messenger_menu_is_every_command_a_tap_can_run() {
        let (registry, arg_specs) = catalogue();
        let tokens: Vec<String> = messenger_menu_commands(&registry, Some(&arg_specs))
            .into_iter()
            .map(|(token, _)| token)
            .collect();

        for left_out in ["timezone", "language", "confirm", "deny", "deleteaccount"] {
            assert!(
                !tokens.iter().any(|t| t == left_out),
                "/{left_out} needs a value after it, so a bare tap cannot complete it: {tokens:?}"
            );
        }
        for kept in ["help", "plan", "discover", "pillars", "gs"] {
            assert!(
                tokens.iter().any(|t| t == kept),
                "/{kept} takes only optional arguments or none, so it belongs in the menu: {tokens:?}"
            );
        }
        // Every row of the plain list that is left out is a command whose
        // signature requires a value.
        for (token, _) in registry.bot_command_list() {
            if tokens.contains(&token) {
                continue;
            }
            let trigger = format!("/{token}");
            assert!(
                registry.all_commands().iter().any(|d| {
                    (d.command == trigger || d.aliases.contains(&trigger))
                        && arg_specs.get(&d.name).is_some_and(|s| requires_argument(s))
                }),
                "{trigger} is missing from the menu but takes no required argument: {tokens:?}"
            );
        }
        assert!(
            tokens.len() <= 20,
            "every command a tap can run fits Meta's 20 rows, so none is lost to the cap: {tokens:?}"
        );
    }

    #[test]
    fn a_build_with_no_argument_signatures_keeps_every_row() {
        let (registry, _) = catalogue();
        assert_eq!(
            messenger_menu_commands(&registry, None),
            registry.bot_command_list(),
            "with no signatures nothing is known to need a value, so nothing is dropped"
        );
    }

    #[tokio::test]
    async fn a_publish_that_finishes_within_its_budget_is_reported_done() {
        assert!(
            publish_within(async {}, Duration::from_secs(5)).await,
            "a publish that completes is reported done"
        );
    }

    /// What a publisher that panics does; returning `()` gives the publish
    /// future its output type.
    fn publisher_panics() {
        panic!("fixture: a publisher panics");
    }

    #[tokio::test]
    async fn a_publish_that_panics_lets_the_boot_continue() {
        assert!(
            !publish_within(async { publisher_panics() }, Duration::from_secs(5)).await,
            "bug: a panicking publish took the boot down or was reported done"
        );
    }

    #[tokio::test]
    async fn a_publish_that_never_answers_lets_the_boot_continue() {
        assert!(
            !publish_within(future::pending(), Duration::from_millis(20)).await,
            "a publish past its budget is dropped, not awaited forever"
        );
    }
}
