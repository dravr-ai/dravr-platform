// ABOUTME: End-to-end locale tests for messaging command handlers and the registry
// ABOUTME: Validates FR/EN/ES/DE/PT rendering + user.locale/channel_link override resolution
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! Locale plumbing tests.
//!
//! Covers the chain from `MessagingStringsRegistry` lookups through the
//! messaging ingress resolver up to a single slash-command handler (`/status`)
//! so a regression anywhere in that path fails here.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::common;

use std::sync::Arc;

use dravr_tronc::dates::Timestamp;
use std::collections::HashMap;

use pierre_chat_pipeline::language::resolve_turn_locale;
use pierre_commands::status::StatusHandler;
use pierre_commands::{CommandHandler, ConversationRotation, PlatformCommandContext};
use pierre_contremaitre::messaging_strings::{
    MessagingStringsRegistry, DEFAULT_LOCALE, KEY_AGENT_ASSIGN_FORBIDDEN,
    KEY_AGENT_SCOPE_CARVE_OUT_NUTRITION, KEY_AGENT_SCOPE_CARVE_OUT_RECIPES, KEY_CAPABILITY_REFUSAL,
    KEY_GROUP_LIST_EMPTY, KEY_HELP_FOOTER, KEY_SCOPE_REFUSAL, KEY_SLASH_ANSWERED_PRIVATELY,
    KEY_STATUS_GROUPS_NONE, KEY_STATUS_HEADER, KEY_STATUS_PROVIDERS_NONE, KEY_STATUS_WRITING_FROM,
};
use pierre_core::errors::ErrorCode;
use pierre_core::models::{Tenant, TenantId, User, UserStatus};
use pierre_database::backends::CreateChannelLinkParams;
use pierre_mcp_server::mcp::resources::ServerContext;
use pierre_services::locale::{resolve_channel_locale, resolve_user_locale};
use tokio::task::spawn_blocking;
use uuid::Uuid;

/// Registry smoke test: every compiled-in locale resolves to a non-empty
/// string for the hot-path keys used by the user-visible surface. Guards
/// against an accidental drop when editing the `COMPILED_IN` table.
/// The room note that a command was answered privately exists in every locale
/// and never carries the answer itself.
///
/// It is posted into a shared room, which is exactly why it must say only where
/// the answer went: the room is bound to a group that can hold several athletes,
/// and the reply was redirected to a DM for that reason.
///
/// Distinctness is the real assertion. A key present in four locales is not a
/// compile error — `get` silently falls back to French — so a missing
/// translation would show up as two locales returning the same sentence, and an
/// athlete reading Portuguese would be handed French.
#[test]
fn the_answered_privately_note_speaks_every_locale() {
    let reg = MessagingStringsRegistry::new();
    let mut seen: HashMap<String, &str> = HashMap::new();

    for locale in ["fr", "en", "es", "de", "pt"] {
        let value = reg.get(KEY_SLASH_ANSWERED_PRIVATELY, locale);
        assert!(
            !value.trim().is_empty(),
            "no answered-privately note for {locale}; the room would stay silent \
             on a command it was asked to acknowledge"
        );
        if let Some(other) = seen.insert(value, locale) {
            panic!("{locale} and {other} return the same text — {locale} is missing and fell back");
        }
    }
}

#[test]
fn registry_has_five_compiled_locales_for_hot_keys() {
    let reg = MessagingStringsRegistry::new();
    let hot_keys = [
        KEY_STATUS_HEADER,
        KEY_STATUS_PROVIDERS_NONE,
        KEY_STATUS_GROUPS_NONE,
        KEY_STATUS_WRITING_FROM,
        KEY_HELP_FOOTER,
        KEY_GROUP_LIST_EMPTY,
        KEY_AGENT_ASSIGN_FORBIDDEN,
    ];
    for locale in ["fr", "en", "es", "de", "pt"] {
        for key in hot_keys {
            let value = reg.get(key, locale);
            assert!(
                !value.trim().is_empty(),
                "registry missing {key} for {locale}"
            );
        }
    }
}

/// Scope + capability refusal strings must exist in all 5 compiled-in
/// locales. Off-topic and missing-capability asks route through these keys
/// so the LLM emits a deterministic localized refusal instead of
/// translating on the fly.
#[test]
fn registry_exposes_refusal_strings_for_every_locale() {
    let reg = MessagingStringsRegistry::new();
    for locale in ["fr", "en", "es", "de", "pt"] {
        let scope = reg.get(KEY_SCOPE_REFUSAL, locale);
        let capability = reg.get(KEY_CAPABILITY_REFUSAL, locale);
        assert!(
            !scope.trim().is_empty(),
            "missing scope refusal for {locale}"
        );
        assert!(
            !capability.trim().is_empty(),
            "missing capability refusal for {locale}"
        );
    }
    // Canonical French + English anchors so drift from the agreed wording
    // fails loudly instead of silently translating per-build.
    assert!(reg
        .get(KEY_SCOPE_REFUSAL, "fr")
        .contains("assistant fitness"));
    assert!(reg
        .get(KEY_SCOPE_REFUSAL, "en")
        .contains("fitness assistant"));
}

/// Per-agent scope carve-outs exist in every locale for the two categories
/// whose core purpose (answering meal/dinner/snack/recipe questions) would
/// otherwise collide with the generic "food/meal finders" out-of-scope rule
/// in `pierre_system.md`. Drift here means Nutrition or Recipes agents
/// start refusing core questions again.
#[test]
fn registry_exposes_agent_scope_carve_outs_for_every_locale() {
    let reg = MessagingStringsRegistry::new();
    for locale in ["fr", "en", "es", "de", "pt"] {
        let nutrition = reg.get(KEY_AGENT_SCOPE_CARVE_OUT_NUTRITION, locale);
        let recipes = reg.get(KEY_AGENT_SCOPE_CARVE_OUT_RECIPES, locale);
        assert!(
            !nutrition.trim().is_empty(),
            "missing nutrition carve-out for {locale}"
        );
        assert!(
            !recipes.trim().is_empty(),
            "missing recipes carve-out for {locale}"
        );
    }
    // Canonical anchor words that must survive any re-translation so the
    // carve-out keeps counteracting the exact phrase in the scope list. The
    // role sentence names the speciality, never a self-noun: a prompt that
    // says "as a nutrition coach" or "as an agent" primes the identity leak
    // the anchor suppresses.
    let fr_nutrition = reg.get(KEY_AGENT_SCOPE_CARVE_OUT_NUTRITION, "fr");
    assert!(
        fr_nutrition.contains("spécialisé en nutrition") && fr_nutrition.contains("dîners"),
        "FR nutrition carve-out lost its anchor terms"
    );
    let en_nutrition = reg.get(KEY_AGENT_SCOPE_CARVE_OUT_NUTRITION, "en");
    assert!(
        en_nutrition.contains("specialise in nutrition") && en_nutrition.contains("dinner"),
        "EN nutrition carve-out lost its anchor terms"
    );
    for locale in ["fr", "en", "es", "de", "pt"] {
        for key in [
            KEY_AGENT_SCOPE_CARVE_OUT_NUTRITION,
            KEY_AGENT_SCOPE_CARVE_OUT_RECIPES,
        ] {
            let text = reg.get(key, locale).to_lowercase();
            assert!(
                !text.contains("coach") && !text.contains("agent"),
                "{locale} {key} names the model's role with a noun"
            );
        }
    }
}

/// The turn service's `resolve_turn_locale` picks the message-content language
/// over the stored fallback, so every platform string a turn renders matches
/// the language the model will reply in even when the athlete is writing in a
/// language different from their saved preference. One implementation for
/// every surface — web chat used to import this from the messaging ingress,
/// which is the plainest evidence it never belonged to a channel.
#[tokio::test]
async fn resolve_turn_locale_matches_message_language_over_fallback() {
    // English sentence, user.locale = "fr" → detected "en".
    let l = resolve_turn_locale(
        None,
        "Are my latest workouts making me on track for the race on May 29?",
        "fr",
    )
    .await;
    assert_eq!(l, "en", "English message must override French fallback");

    // French sentence, user.locale = "en" → detected "fr".
    let l = resolve_turn_locale(
        None,
        "Peux-tu analyser ma dernière sortie et me dire si je suis sur la bonne voie?",
        "en",
    )
    .await;
    assert_eq!(l, "fr", "French message must override English fallback");

    // Short message (<12 chars) → fallback regardless of content.
    assert_eq!(resolve_turn_locale(None, "ok", "fr").await, "fr");
    assert_eq!(resolve_turn_locale(None, "oui", "en").await, "en");

    // Message in an unsupported locale → fallback.
    // Japanese text is clearly detected but not in our locale set.
    assert_eq!(
        resolve_turn_locale(
            None,
            "これは日本語のテストメッセージです。トレーニングについて質問があります。",
            "fr"
        )
        .await,
        "fr"
    );
}

/// Requested locale matches → exact string. Requested unknown locale (`"xx"`)
/// falls back to the French default. Sanity check that EN is distinct so the
/// test is catching fallback behavior, not coincidental equality.
#[test]
fn registry_falls_back_to_default_locale_on_unknown() {
    let reg = MessagingStringsRegistry::new();
    let fr = reg.get(KEY_STATUS_HEADER, "fr");
    assert_eq!(reg.get(KEY_STATUS_HEADER, "xx"), fr);
    assert_ne!(reg.get(KEY_STATUS_HEADER, "en"), fr);
}

/// Create a minimal active user + tenant pair with both rows linked via the
/// `tenants.owner_user_id` column. Returns `(user_id, tenant_id)`.
async fn seed_user_and_tenant(resources: &ServerContext) -> (Uuid, TenantId) {
    let password_hash = spawn_blocking(|| bcrypt::hash("Pass123!", bcrypt::DEFAULT_COST).unwrap())
        .await
        .unwrap();

    let mut user = User::new(
        format!("locale-{}@test.com", Uuid::new_v4()),
        password_hash,
        Some("Locale Test User".to_owned()),
    );
    user.user_status = UserStatus::Active;
    user.approved_by = Some(user.id);
    user.approved_at = Some(Timestamp::now());

    let user_id = user.id;
    resources.common.repos.users.create(&user).await.unwrap();

    let tenant_id = TenantId::generate();
    let tenant = Tenant {
        id: tenant_id,
        name: "Locale Test Tenant".to_owned(),
        slug: format!("locale-{tenant_id}"),
        domain: None,
        plan: "professional".to_owned(),
        owner_user_id: user_id,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    };
    resources
        .common
        .repos
        .tenants
        .create(&tenant)
        .await
        .unwrap();

    (user_id, tenant_id)
}

/// `/status` emits French by default (`users.locale = 'fr'` from migration).
#[tokio::test]
async fn status_handler_renders_french_by_default() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, tenant_id) = seed_user_and_tenant(&resources).await;

    let ctx = PlatformCommandContext {
        user_id,
        tenant_id,
        channel_type: "telegram".to_owned(),
        args: vec![],
        raw_text: "/status".to_owned(),
        ctx: Arc::<ServerContext>::clone(&resources),
        locale: "fr".to_owned(),
        is_direct_message: false,
        ambient_group_fallback: true,
        conversation_id: None,
        conversation_tenant_id: tenant_id,
        sender_id: None,
        rotation: ConversationRotation::default(),
        tool_runtime: Arc::<ServerContext>::clone(&resources),
    };

    let response = StatusHandler.execute(&ctx).await.expect("status FR");
    assert!(
        response.text.starts_with("Ton statut Dravr"),
        "expected FR header, got: {}",
        response.text
    );
    assert_status_in_words(&resources, "fr", &response.text);
}

/// What `/status` says to an athlete with nothing connected, in no group,
/// writing from Telegram: each line in `locale`'s words, the chat app by the
/// name its own descriptor gives it, and never the stored wire word.
///
/// The lines are read from the catalogue, whose wording is contremaitre's to
/// change; they prove the locale only while it words them apart from another
/// locale, which the helper checks first.
fn assert_status_in_words(resources: &ServerContext, locale: &str, text: &str) {
    let reg = &resources.mcp.messaging_strings_registry;
    let other = if locale == DEFAULT_LOCALE {
        "en"
    } else {
        DEFAULT_LOCALE
    };
    assert_ne!(
        reg.render(KEY_STATUS_PROVIDERS_NONE, locale, &[]),
        reg.render(KEY_STATUS_PROVIDERS_NONE, other, &[]),
        "bug: the catalogue gives {locale} and {other} the same no-provider line, so this test \
         cannot tell them apart"
    );
    for line in [
        reg.render(KEY_STATUS_PROVIDERS_NONE, locale, &[]),
        reg.render(KEY_STATUS_GROUPS_NONE, locale, &[]),
        reg.render(KEY_STATUS_WRITING_FROM, locale, &["Telegram"]),
    ] {
        assert!(
            !line.trim().is_empty() && text.contains(&line),
            "bug: /status in {locale} lacks {line:?}: {text}"
        );
    }
    assert!(
        !text.contains("telegram"),
        "bug: /status in {locale} printed the channel's wire word: {text}"
    );
}

/// `/status` switches to English when `ctx.locale == "en"`.
#[tokio::test]
async fn status_handler_switches_to_english_when_locale_set() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, tenant_id) = seed_user_and_tenant(&resources).await;

    let ctx = PlatformCommandContext {
        user_id,
        tenant_id,
        channel_type: "telegram".to_owned(),
        args: vec![],
        raw_text: "/status".to_owned(),
        ctx: Arc::<ServerContext>::clone(&resources),
        locale: "en".to_owned(),
        is_direct_message: false,
        ambient_group_fallback: true,
        conversation_id: None,
        conversation_tenant_id: tenant_id,
        sender_id: None,
        rotation: ConversationRotation::default(),
        tool_runtime: Arc::<ServerContext>::clone(&resources),
    };

    let response = StatusHandler.execute(&ctx).await.expect("status EN");
    assert!(
        response.text.starts_with("Your Dravr status"),
        "expected EN header, got: {}",
        response.text
    );
    assert_status_in_words(&resources, "en", &response.text);
}

/// `users.locale` round-trip: `update_locale` persists and `get_global` returns it.
#[tokio::test]
async fn user_repository_persists_locale_round_trip() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, _tenant_id) = seed_user_and_tenant(&resources).await;

    let u = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .expect("get_global ok")
        .expect("user exists");
    assert_eq!(u.locale, "fr", "default locale should be 'fr'");

    resources
        .common
        .repos
        .users
        .update_locale(user_id, "en")
        .await
        .expect("update_locale ok");

    let u = resources
        .common
        .repos
        .users
        .get_global(user_id)
        .await
        .expect("get_global ok")
        .expect("user exists");
    assert_eq!(u.locale, "en");
}

/// Channel-link locale override wins over `users.locale`; clearing it falls
/// back to the user preference; missing-everything falls back to default.
#[tokio::test]
async fn resolve_locale_prefers_channel_link_override() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, tenant_id) = seed_user_and_tenant(&resources).await;

    resources
        .common
        .repos
        .users
        .update_locale(user_id, "es")
        .await
        .expect("user locale es");

    let link_id = Uuid::new_v4().to_string();
    resources
        .common
        .repos
        .messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &link_id,
            tenant_id,
            user_id: &user_id.to_string(),
            channel_type: "telegram",
            channel_user_id: "tg-42",
            display_name: Some("Jean"),
        })
        .await
        .expect("create_channel_link");

    resources
        .common
        .repos
        .messaging
        .set_channel_link_locale(tenant_id, &user_id.to_string(), "telegram", Some("de"))
        .await
        .expect("set_channel_link_locale");

    let resolved = resolve_channel_locale(
        resources.common.repos.messaging.as_ref(),
        resources.common.repos.users.as_ref(),
        tenant_id,
        "telegram",
        "tg-42",
        Some(user_id),
    )
    .await;
    assert_eq!(
        resolved, "de",
        "channel-link override must beat users.locale"
    );

    resources
        .common
        .repos
        .messaging
        .set_channel_link_locale(tenant_id, &user_id.to_string(), "telegram", None)
        .await
        .expect("clear channel_link_locale");

    let resolved = resolve_channel_locale(
        resources.common.repos.messaging.as_ref(),
        resources.common.repos.users.as_ref(),
        tenant_id,
        "telegram",
        "tg-42",
        Some(user_id),
    )
    .await;
    assert_eq!(
        resolved, "es",
        "cleared override must fall through to users.locale"
    );
}

/// Setting a locale on a channel the user never linked updates no row, and that
/// is reported as a `NotFound` naming the user and the channel rather than as a
/// silent success.
#[tokio::test]
async fn set_channel_link_locale_without_link_is_not_found() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, tenant_id) = seed_user_and_tenant(&resources).await;

    let error = resources
        .common
        .repos
        .messaging
        .set_channel_link_locale(tenant_id, &user_id.to_string(), "telegram", Some("de"))
        .await
        .expect_err("no channel link exists, so no row is updated");

    assert_eq!(error.code, ErrorCode::ResourceNotFound);
    assert_eq!(
        error.message,
        format!("Channel link for user {user_id} on telegram not found")
    );
}

/// When no channel link exists and the user still has the migration default,
/// the resolver returns `"fr"`.
#[tokio::test]
async fn resolve_locale_returns_default_when_nothing_set() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, tenant_id) = seed_user_and_tenant(&resources).await;

    let resolved = resolve_channel_locale(
        resources.common.repos.messaging.as_ref(),
        resources.common.repos.users.as_ref(),
        tenant_id,
        "telegram",
        "never-linked",
        Some(user_id),
    )
    .await;
    assert_eq!(resolved, "fr");
}

/// A channel identity the platform cannot yet tie to a user (an unlinked
/// sender being refused, a link attempt that failed) still reads its channel
/// override, and otherwise the default — never a profile it does not have.
#[tokio::test]
async fn channel_locale_without_a_user_reads_the_override_then_the_default() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, tenant_id) = seed_user_and_tenant(&resources).await;
    resources
        .common
        .repos
        .messaging
        .create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id,
            user_id: &user_id.to_string(),
            channel_type: "telegram",
            channel_user_id: "tg-77",
            display_name: None,
        })
        .await
        .expect("create_channel_link");
    resources
        .common
        .repos
        .messaging
        .set_channel_link_locale(tenant_id, &user_id.to_string(), "telegram", Some("pt"))
        .await
        .expect("set_channel_link_locale");

    let messaging = resources.common.repos.messaging.as_ref();
    let users = resources.common.repos.users.as_ref();
    assert_eq!(
        resolve_channel_locale(messaging, users, tenant_id, "telegram", "tg-77", None).await,
        "pt"
    );
    assert_eq!(
        resolve_channel_locale(messaging, users, tenant_id, "telegram", "unknown", None).await,
        "fr"
    );
}

/// The shared resolver answers "what language does this athlete read" for every
/// surface — REST handlers, chat routes, store and memory tools, persona cards.
///
/// Ten call sites asked it by hand and only one of them treated a stored empty
/// string as "no preference"; the other nine would have handed `""` to the
/// string registry as though it were a locale. That case is the reason this
/// lives in one place, so it is the case pinned here.
#[tokio::test]
async fn resolve_user_locale_reads_the_stored_preference_or_the_default() {
    let resources = common::create_test_server_resources().await.unwrap();
    let (user_id, _tenant_id) = seed_user_and_tenant(&resources).await;
    let users = resources.common.repos.users.as_ref();

    resources
        .common
        .repos
        .users
        .update_locale(user_id, "en")
        .await
        .expect("update_locale ok");
    assert_eq!(
        resolve_user_locale(users, user_id).await,
        "en",
        "a stored preference is what the athlete reads"
    );

    resources
        .common
        .repos
        .users
        .update_locale(user_id, "   ")
        .await
        .expect("update_locale ok");
    assert_eq!(
        resolve_user_locale(users, user_id).await,
        DEFAULT_LOCALE,
        "a blank stored locale means 'we do not know', not a locale named \"   \""
    );

    assert_eq!(
        resolve_user_locale(users, Uuid::new_v4()).await,
        DEFAULT_LOCALE,
        "an unknown user reads the platform default rather than failing the caller"
    );
}
