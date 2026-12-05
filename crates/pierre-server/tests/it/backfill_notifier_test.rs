// ABOUTME: Integration tests for ServerBackfillNotifier route + staleness + tenant isolation
// ABOUTME: Asserts the backfill-ready notice routes to the exact channel chat_id and never broadcasts
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai
#![cfg(feature = "client-messaging")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::similar_names,
    clippy::uninlined_format_args
)]

use pierre_core::transport::TransportPolicy;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dravr_tronc::dates::{Elapsed, Timestamp};
use pierre_chat_pipeline::stages::activity_fold::shape_for_fold;
use pierre_chat_pipeline::{AssistantTurn, ReplyBlock};
use pierre_core::models::messaging::{ChannelType, MessageContent};
use pierre_core::models::{AddMessageParams, ConnectionType, MessageRecord};
use pierre_database::RepositoryRegistry;
use pierre_mcp_server::services::backfill_notifier::ServerBackfillNotifier;
use pierre_mcp_server::services::platform_post::{
    PlatformPost, PlatformPostRequest, PostSurface, PostedReply, Unposted,
};
use pierre_middleware::provider_link_token::{verify_link_token, HOSTED_SIGNIN_PATH};
use pierre_tool_runtime::runtime::{BackfillCompletion, BackfillNotifier};

// Shared messaging fixtures + channel fakes live in a helpers subdir (not a
// top-level test binary), pulled in via `#[path]` so this test and the upcoming
// notifier matrix/render/contract tests reuse one copy.
use crate::messaging_fixtures;
use messaging_fixtures::{
    cached_activity, create_test_db, seed_activity_cache, seed_channel_link, seed_conversation,
    seed_session, seed_user, strings, CapturingChannel, FakeResolver,
};

/// The secret the notifier under test signs reconnect-link tokens with.
const LINK_SECRET: &str = "notifier-link-secret-915";
/// The server root the notifier under test builds its links on.
const BASE_URL: &str = "https://notifier.example";

/// A chat-triggered backfill push resolves the originating channel + `chat_id`
/// and routes the notice to that exact channel conversation (never a user
/// broadcast), with the activity count interpolated into the body.
#[tokio::test]
async fn push_routes_to_originating_chat() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            1_700_000_000,
            42,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "exactly one notice should be sent");
    let msg = &sent[0];
    assert_eq!(msg.channel_type, ChannelType::Telegram);
    // Routed to the channel-native chat id, NOT the user id / a broadcast.
    assert_eq!(msg.recipient_id, "tg_chat_888");
    assert_ne!(
        msg.recipient_id, "tg_user_777",
        "must route to the chat conversation, not the channel user"
    );
    let MessageContent::Text { body } = &msg.content else {
        panic!("expected a text notice");
    };
    assert!(body.contains("42"), "count should be interpolated: {body}");

    // Resolver was asked for the owning tenant's telegram channel.
    let resolved = resolver.resolved.lock().unwrap();
    assert_eq!(resolved.as_slice(), &[(tenant_id, "telegram".to_owned())]);
}

/// DM regression: a direct-message session has a NULL `channel_conversation_id`
/// (the group/DM split keys it — one DM per user). The completion push must then
/// route to the channel-native `channel_user_id` (e.g. the `WhatsApp` phone),
/// exactly as the synchronous reply addresses a private reply. Before the
/// fallback, requiring the conversation id dropped EVERY DM notice SILENTLY in
/// `resolve_route` (a `?` on the NULL value) — the backfill completed and the
/// direct-message user got nothing (the exact dev outage on jf's `WhatsApp`).
#[tokio::test]
async fn push_routes_dm_to_channel_user_id_when_no_conversation_id() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    // DM: no channel_conversation_id (NULL), as WhatsApp/Telegram direct chats store it.
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "whatsapp",
        "14502244753",
        None,
        &conversation_id,
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "sciotte_garmin",
            1_700_000_000,
            7,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(
        sent.len(),
        1,
        "a DM notice must still send — a NULL conversation id must not drop it"
    );
    // Routed to the channel-native user id (the DM recipient), never dropped.
    assert_eq!(sent[0].recipient_id, "14502244753");
}

/// Provider-reauth nudge: a chat-triggered backfill that hits a lapsed provider
/// session pushes a localized reconnect message (with a hosted-login short link)
/// to the originating DM channel — and RE-SENDS on every expired-session turn
/// (no dedup), so a user whose first link was broken/never-clicked keeps getting
/// it until they actually reconnect.
#[tokio::test]
async fn push_provider_reauth_nudges_dm_and_resends_until_reconnect() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    // DM session — NULL channel_conversation_id → routes to channel_user_id.
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "whatsapp",
        "14502244753",
        None,
        &conversation_id,
    )
    .await;
    // A connected Garmin (session-read mirror), the connection the nudge names.
    repos
        .provider_connections
        .register_connection(
            user_uuid,
            tenant_id,
            "sciotte_garmin",
            &ConnectionType::OAuth,
            None,
        )
        .await
        .unwrap();

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_provider_reauth(user_uuid, tenant_id, &conversation_id, "sciotte_garmin")
        .await;

    // Extract the short code inside the lock scope, then drop the guard before
    // the async resolve below — holding a std `MutexGuard` across an `await` trips
    // clippy::await_holding_lock.
    let code: String = {
        let sent = channel.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "a reauth nudge must send once");
        assert_eq!(
            sent[0].recipient_id, "14502244753",
            "DM nudge routes to the channel-native user id"
        );
        let MessageContent::Text { body } = &sent[0].content else {
            panic!("expected a text nudge");
        };
        assert!(body.contains("Garmin"), "names the provider: {body}");
        // The nudge now carries a short, dot-free `<base>/r/<code>` link (the raw
        // JWT's dots break WhatsApp linkification) — not the full hosted-login URL.
        assert!(
            body.contains(&format!("{BASE_URL}/r/")),
            "carries the short reconnect link: {body}"
        );
        assert!(
            !body.contains(&format!("{HOSTED_SIGNIN_PATH}?token=")),
            "the dotty hosted-login URL must be hidden behind the short link: {body}"
        );
        assert!(
            !body.to_lowercase().contains("sciotte"),
            "the nudge names no backend: {body}"
        );
        body.split_whitespace()
            .find(|t| t.contains("/r/"))
            .and_then(|t| t.rsplit("/r/").next())
            .expect("nudge body carries a /r/ short link")
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect()
    };
    // …and that short code resolves back to the hosted reconnect URL.
    let target = repos
        .short_links
        .resolve_short_link(&code)
        .await
        .expect("resolve query succeeds")
        .expect("short code resolves to a stored target");
    assert!(
        target.contains(&format!("{HOSTED_SIGNIN_PATH}?token=")),
        "short link resolves to the hosted reconnect URL: {target}"
    );
    assert!(
        !target.to_lowercase().contains("sciotte"),
        "the address bar the link opens names no backend: {target}"
    );

    // Second call while still expired → RESENDS (no dedup). A user whose first
    // reconnect link was broken/never-clicked must keep getting the link on every
    // failed turn until they actually reconnect (which clears needs_reauth).
    notifier
        .push_provider_reauth(user_uuid, tenant_id, &conversation_id, "sciotte_garmin")
        .await;
    assert_eq!(
        channel.sent.lock().unwrap().len(),
        2,
        "reauth nudge re-sends the reconnect link until the user reconnects"
    );
}

/// The reauth nudge for a TrainingPeaks session: the body names the brand,
/// never the backend slug, and the link opens the TrainingPeaks sign-in. The
/// token's target is where a Strava default would hide — the body and the
/// short link read the same either way.
#[tokio::test]
async fn push_provider_reauth_for_trainingpeaks_links_the_trainingpeaks_login() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "whatsapp",
        "14502244753",
        None,
        &conversation_id,
    )
    .await;
    repos
        .provider_connections
        .register_connection(
            user_uuid,
            tenant_id,
            "sciotte_trainingpeaks",
            &ConnectionType::Manual,
            None,
        )
        .await
        .unwrap();

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );
    notifier
        .push_provider_reauth(
            user_uuid,
            tenant_id,
            &conversation_id,
            "sciotte_trainingpeaks",
        )
        .await;

    let code: String = {
        let sent = channel.sent.lock().unwrap();
        assert_eq!(sent.len(), 1, "a reauth nudge must send once");
        let MessageContent::Text { body } = &sent[0].content else {
            panic!("expected a text nudge");
        };
        assert!(body.contains("TrainingPeaks"), "names the provider: {body}");
        assert!(
            !body.contains("sciotte"),
            "the backend slug never reaches the athlete: {body}"
        );
        body.split_whitespace()
            .find(|t| t.contains("/r/"))
            .and_then(|t| t.rsplit("/r/").next())
            .expect("nudge body carries a /r/ short link")
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect()
    };
    let target = repos
        .short_links
        .resolve_short_link(&code)
        .await
        .expect("resolve query succeeds")
        .expect("short code resolves to a stored target");
    let token = target
        .split_once(&format!("{HOSTED_SIGNIN_PATH}?token="))
        .map_or_else(
            || panic!("short link resolves to the hosted login: {target}"),
            |(_, token)| urlencoding::decode(token).unwrap().into_owned(),
        );
    let claims = verify_link_token(&token, LINK_SECRET, "sciotte")
        .expect("the nudge's token verifies under the secret the notifier was given");
    assert_eq!(
        claims.sub,
        user_uuid.to_string(),
        "the link is the athlete's"
    );
    assert!(
        target.starts_with(BASE_URL),
        "the link opens on the server root the notifier was given: {target}"
    );
    assert_eq!(
        claims.tgt, "trainingpeaks",
        "the reconnect link must open the TrainingPeaks login, not Strava's"
    );
}

/// A slug with no hosted login gets no link at all: a Strava login offered to
/// reconnect some other provider is worse than silence.
#[tokio::test]
async fn push_provider_reauth_sends_nothing_for_a_provider_with_no_hosted_login() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "whatsapp",
        "14502244753",
        None,
        &conversation_id,
    )
    .await;
    repos
        .provider_connections
        .register_connection(user_uuid, tenant_id, "whoop", &ConnectionType::OAuth, None)
        .await
        .unwrap();

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );
    notifier
        .push_provider_reauth(user_uuid, tenant_id, &conversation_id, "whoop")
        .await;

    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "no reconnect link may be minted for a provider the hosted login cannot serve"
    );
}

/// Cross-tenant bot regression: the DM session lives under the USER's own tenant
/// (post the one-tenant-per-DM-unit fix) while the Telegram bot — and thus the
/// channel config — is owned by a SEPARATE bot tenant. The completion push must
/// load the channel config/adapter against the BOT tenant (resolved from the
/// channel link), not the user tenant; otherwise it dies with "No channel config
/// for backfill-ready notice" and the user never receives the push. This is the
/// exact outage observed on dev: the session was found (under the user tenant)
/// but the notice could not be sent.
#[tokio::test]
async fn push_resolves_channel_config_under_bot_tenant_for_cross_tenant_bot() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());

    // The user and their OWN tenant (where the session + activity cache live).
    let (user_uuid, user_tenant) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    // A separate bot/channel-owner tenant (the admin-owned Telegram bot).
    let (_bot_owner, bot_tenant) = seed_user(&db).await;
    assert_ne!(
        user_tenant, bot_tenant,
        "test requires distinct user and bot tenants"
    );

    let conversation_id = seed_conversation(&db, &user_id, user_tenant).await;
    // Session stored under the USER tenant (the DM relocation).
    seed_session(
        &db,
        &user_id,
        user_tenant,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;
    // Channel link binding the Telegram identity to the BOT tenant — the row the
    // notifier reverse-looks-up to find the channel-config owner.
    seed_channel_link(&db, &user_id, bot_tenant, "telegram", "tg_user_777").await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    // Push runs under the USER tenant — exactly what the backfill job carries.
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            user_tenant,
            &conversation_id,
            "strava",
            1_700_000_000,
            12,
        ))
        .await;

    // The notice was delivered (it could NOT be before the fix) to the chat.
    let sent = channel.sent.lock().unwrap();
    assert_eq!(
        sent.len(),
        1,
        "the cross-tenant push must deliver one notice"
    );
    assert_eq!(sent[0].recipient_id, "tg_chat_888");

    // ...and the channel config was resolved against the BOT tenant, not the
    // user tenant. Resolving under the user tenant is the precise bug: that
    // tenant has no telegram config, so the send is dropped.
    let resolved = resolver.resolved.lock().unwrap();
    assert_eq!(
        resolved.as_slice(),
        &[(bot_tenant, "telegram".to_owned())],
        "config must resolve under the bot tenant, not the user tenant"
    );
}

/// Fake platform post that returns a canned agent answer and records the
/// prompt and surface it was handed, so the test can assert the notifier (a)
/// re-asked the user's own question and (b) delivered the agent's reply rather
/// than the list. Mocked rather than run: the pipeline's own rule for when a
/// reply is posted is pinned in `platform_post_test` against a real turn.
struct FakePost {
    /// The reply exactly as the pipeline would have shaped it for the
    /// surface — on a messaging surface the activity list is already folded
    /// into the prose, because the surface has no panel to draw it in.
    body: String,
    /// The charts the pipeline minted for the channel, in reply order — what
    /// the scene publisher returns once the assistant row is durable.
    charts: Vec<ReplyBlock>,
    /// Whether the post grounded in the athlete's data and was stored; a
    /// withheld post answers `None`, as the pipeline does.
    posted: bool,
    seen_prompt: Mutex<Option<String>>,
    seen_surface: Mutex<Option<PostSurface>>,
}

impl FakePost {
    fn prose(body: &str, posted: bool) -> Self {
        Self {
            body: body.to_owned(),
            charts: Vec::new(),
            posted,
            seen_prompt: Mutex::new(None),
            seen_surface: Mutex::new(None),
        }
    }
}

#[async_trait]
impl PlatformPost for FakePost {
    async fn post(&self, req: PlatformPostRequest<'_>) -> Result<PostedReply, Unposted> {
        *self.seen_prompt.lock().unwrap() = Some(req.prompt.to_owned());
        *self.seen_surface.lock().unwrap() = Some(req.surface);
        if !self.posted {
            return Err(Unposted::Withheld);
        }
        let mut blocks = vec![ReplyBlock::Prose {
            text: self.body.clone(),
        }];
        blocks.extend(self.charts.iter().cloned());
        Ok(PostedReply {
            answered_by: None,
            assistant: AssistantTurn {
                message: MessageRecord {
                    id: "msg-asst".to_owned(),
                    conversation_id: req.conversation_id.to_owned(),
                    role: "assistant".to_owned(),
                    content: self.body.clone(),
                    token_count: Some(42),
                    prompt_tokens: Some(120),
                    model: Some("opus".to_owned()),
                    finish_reason: Some("stop".to_owned()),
                    content_blocks: None,
                    created_at: "2026-09-22T20:22:00Z".to_owned(),
                    transport_policy: TransportPolicy::AnyTransport,
                    channel_type: None,
                    about_user_id: None,
                    turn_attempted_write: None,
                    answered_by: None,
                    ai_consent_sources: Vec::new(),
                },
                blocks,
                finish_reason: Some("stop".to_owned()),
            },
        })
    }
}

/// The regression of 2026-09-22: an athlete on Telegram asked for a month-on-
/// month comparison "avec un graph", the deep history warmed, and the push
/// delivered the agent's prose with `⟦viz:0⟧` in it as literal text — and no
/// chart at all, because the re-entry ran with no scene publisher and the push
/// read the prose off the envelope instead of laying the blocks out. The push
/// must go through the same egress as a live reply: the marker is stripped,
/// the prose lands first, and the chart follows as its own media message,
/// under the same turn id.
#[tokio::test]
async fn push_sends_the_chart_and_never_its_marker() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;
    db.repositories()
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: "Peux tu comparer mon mois de septembre 2026 avec celui de septembre 2023 avec un graph, par sport, et distance",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a1", "Le Massif", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let chart_url = "https://dev.dravr.ai/api/viz/signed-token.png";
    let post = Arc::new(FakePost {
        body: "Voici la comparaison.\n\n⟦viz:0⟧\n\nLe vrai contraste : en 2023 t'étais un pur coureur de trail."
            .to_owned(),
        charts: vec![ReplyBlock::SceneImage {
            url: chart_url.to_owned(),
            mime_type: "image/png".to_owned(),
            caption: Some("Septembre 2023 vs 2026".to_owned()),
        }],
        posted: true,
        seen_prompt: Mutex::new(None),
        seen_surface: Mutex::new(None),
    });
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos,
        strings(),
        resolver,
        post,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            1_700_000_000,
            38,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(
        sent.len(),
        2,
        "the prose and then the chart, as two messages: {sent:?}"
    );
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("the prose goes first, as text: {:?}", sent[0].content);
    };
    assert!(
        !body.contains("viz:"),
        "the chart marker must never reach the athlete: {body}"
    );
    assert_eq!(
        body,
        "Voici la comparaison.\n\nLe vrai contraste : en 2023 t'étais un pur coureur de trail.",
        "the marker's blank run collapses like a live reply's"
    );
    let MessageContent::Media {
        url,
        mime_type,
        caption,
    } = &sent[1].content
    else {
        panic!(
            "the chart follows the prose as media: {:?}",
            sent[1].content
        );
    };
    assert_eq!(url, chart_url);
    assert_eq!(mime_type, "image/png");
    assert_eq!(caption.as_deref(), Some("Septembre 2023 vs 2026"));
    assert_eq!(
        sent[0].turn_id, sent[1].turn_id,
        "a split notice is one turn in the transcript"
    );
    assert_eq!(sent[1].recipient_id, "tg_chat_888");
}

/// Decoupling guarantee: when the re-entry's reply does NOT carry an activity
/// list — the model refused ("Ça sort de ce que je peux t'aider…") or otherwise
/// skipped `get_activities` — the completion push DROPS that reply and renders
/// the deterministic list from the warmed cache. The user always gets the data
/// they asked for; a refusal never lands in place of their own activities.
#[tokio::test]
async fn push_renders_deterministic_list_when_reentry_produces_no_list() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;

    // The question that triggered the backfill — the re-entry must re-ask it.
    let question = "Donne moi mes courses en 2022";
    db.repositories()
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: question,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    // Warm the durable cache so the push takes the synthesize branch (a cold
    // read would fall through to the "ask me again" nudge instead).
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a1", "Trail run", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    // The model refused without ever calling `get_activities`.
    let post = Arc::new(FakePost::prose(
        "Ça sort de ce que je peux t'aider à faire — je suis ton assistant fitness.",
        false,
    ));
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos,
        strings(),
        resolver,
        post.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            1_700_000_000,
            1,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "exactly one notice should be sent");
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("expected a text notice");
    };
    // The deterministic list (rendered from the warmed cache) is delivered…
    assert!(
        body.contains("Trail run"),
        "renders the deterministic list from the warmed cache: {body}"
    );
    // …and the list-free refusal is dropped, never shown to the user.
    assert!(
        !body.contains("Ça sort de ce que je peux"),
        "the list-free refusal must NOT be sent in place of the data: {body}"
    );
    // The post was still attempted with the user's own question.
    assert_eq!(post.seen_prompt.lock().unwrap().as_deref(), Some(question));
}

/// The push re-asks the question that triggered the backfill, not an older one.
///
/// Observed 2026-09-21: the athlete asked the coach in the morning whether to
/// ride, got an answer, and six hours later asked for monthly elevation totals
/// from March — which spawned a backfill. The completion push re-entered the
/// pipeline with the MORNING question and produced "Oui, vas-y — 30 min de vélo
/// de montagne ce matin". `get_recent_messages` returns the newest rows in
/// chronological order, and the scan read them from the front. Every other test
/// here seeds a single question, where front and back are the same row.
#[tokio::test]
async fn push_re_asks_the_newest_question_in_the_conversation() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;

    let morning = "Est-ce que je peux faire 30 min de vélo de montagne ce matin?";
    let triggering = "Compare mon dénivelé mensuel de mars à septembre";
    for (role, content) in [
        ("user", morning),
        ("assistant", "Oui, vas-y — c'est exactement le bon dosage."),
        ("user", triggering),
        (
            "assistant",
            "Ton historique de mars à aujourd'hui est en cours de récupération.",
        ),
    ] {
        db.repositories()
            .chat
            .add_message(&AddMessageParams {
                tenant_id,
                conversation_id: &conversation_id,
                user_id: &user_id,
                role,
                content,
                token_count: None,
                finish_reason: None,
                prompt_tokens: None,
                model: None,
                content_blocks: None,
                transport_policy: TransportPolicy::AnyTransport,
                channel_type: None,
                about_user_id: None,
                turn_attempted_write: None,
                answered_by: None,
                ai_consent_sources: &[],
            })
            .await
            .unwrap();
    }

    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a1", "Montagne sacrée!", 5)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    // Written in markdown, as the fallback chain does when the persona rewrite
    // cannot run; the channel must receive the words without the markers.
    let post = Arc::new(FakePost::prose("## Septembre\n\n**5 918 m** de D+.", true));
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos,
        strings(),
        resolver,
        post.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            1_700_000_000,
            1,
        ))
        .await;

    assert_eq!(
        post.seen_prompt.lock().unwrap().as_deref(),
        Some(triggering),
        "the push answers the question the athlete is waiting on, not the first one \
         in the lookback"
    );

    let sent = channel.sent.lock().unwrap();
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("expected a text notice");
    };
    assert_eq!(
        body, "Septembre\n\n5 918 m de D+.",
        "the pushed answer goes through the same plain-prose egress as a live reply"
    );
}

/// When the re-entry produces an activity list (the user asked to see/sort their
/// activities), the push PREPENDS that list to the agent analysis — exactly like
/// a live messaging turn — so the user SEES the list, not only a summary.
#[tokio::test]
async fn push_prepends_activity_list_to_agent_reply() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;

    let question = "Donne moi mes courses en 2023, de la plus longue à la plus courte";
    db.repositories()
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: question,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();

    // Warm the cache so the push takes the synthesize branch.
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a1", "Trail run", 400)],
    )
    .await;

    // The list the re-entry's get_activities produced, longest-first (sort_by).
    let activity_list = "Your Activities:\n\n1. [TrailRun] Ultra X - 2023-06-12 - 42.20 km - 4:30:00\n2. [Run] Tempo - 2023-03-01 - 10.00 km - 0:45:00";
    // The pipeline folds the list into the prose for a surface with no activity
    // panel, and this is that fold — the push delivers the shaped body verbatim
    // rather than composing it a second time.
    let folded = shape_for_fold(Some(activity_list), &strings(), "fr")
        .expect("a non-empty list must shape into prose");
    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let post = Arc::new(FakePost::prose(
        &format!("{folded}\n\nAnalyse: belle progression sur tes longues sorties."),
        true,
    ));
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos,
        strings(),
        resolver,
        post,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            1_700_000_000,
            2,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "exactly one notice should be sent");
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("expected a text notice");
    };
    // The list (longest race first) AND the agent analysis both appear, with the
    // list BEFORE the analysis — the user sees the activities, not just a summary.
    let list_pos = body
        .find("Ultra X")
        .expect("activity list should be present");
    let analysis_pos = body
        .find("Analyse:")
        .expect("coach analysis should be present");
    assert!(
        list_pos < analysis_pos,
        "the list must come before the analysis: {body}"
    );
    assert!(
        body.contains("42.20 km"),
        "distance should be shown: {body}"
    );
}

/// A long activity list collapses to the top entries + a "…and N more" footer
/// so a deep history (e.g. 25 rows) doesn't overflow a small messaging screen.
#[tokio::test]
async fn push_caps_long_activity_list_for_small_screens() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;
    db.repositories()
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: "liste mes courses",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a1", "Trail run", 400)],
    )
    .await;

    // 25 numbered entries — above the 20-entry full-list threshold.
    let mut list = String::from("Your Activities:\n");
    for i in 1..=25 {
        let _ = write!(
            list,
            "\n{i}. [Run] Run {i} - 2023-01-01 - {i}.00 km - 0:30:00"
        );
    }
    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let folded =
        shape_for_fold(Some(&list), &strings(), "fr").expect("a long list must shape into prose");
    let post = Arc::new(FakePost::prose(&format!("{folded}\n\nAnalyse."), true));
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos,
        strings(),
        resolver,
        post,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            1_700_000_000,
            25,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("expected a text notice");
    };
    // Only the top 12 numbered entries survive; the rest collapse into a footer
    // that names the 13 remaining.
    let entry_count = body
        .lines()
        .filter(|l| {
            l.split_once(". [")
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .count();
    assert_eq!(entry_count, 12, "long list should cap to top 12: {body}");
    assert!(
        body.contains("13"),
        "footer should name the 13 remaining: {body}"
    );
}

/// Staleness guard: after the session is repointed at a different conversation
/// (the `/reset` self-heal), a push for the OLD conversation id resolves no
/// session and sends nothing.
#[tokio::test]
async fn push_for_moved_session_sends_nothing() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_c = seed_conversation(&db, &user_id, tenant_id).await;
    let conversation_d = seed_conversation(&db, &user_id, tenant_id).await;
    let session_id = seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_c,
    )
    .await;

    // Repoint the session at conversation D (simulates /reset rotating onto a
    // fresh conversation).
    db.repositories()
        .messaging
        .set_session_conversation(&session_id, &conversation_d)
        .await
        .unwrap();

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    // Push for the OLD conversation C — the session no longer points at it.
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_c,
            "strava",
            1_700_000_000,
            7,
        ))
        .await;

    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "a stale conversation id must not deliver a notice"
    );
}

/// Multi-tenant isolation: tenant B with the same channel user id never resolves
/// tenant A's conversation — a push for tenant A's conversation under tenant B
/// sends nothing.
#[tokio::test]
async fn push_is_tenant_scoped() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_a, tenant_a) = seed_user(&db).await;
    let (user_b, tenant_b) = seed_user(&db).await;
    let user_a_id = user_a.to_string();
    let user_b_id = user_b.to_string();

    let conversation_a = seed_conversation(&db, &user_a_id, tenant_a).await;
    seed_session(
        &db,
        &user_a_id,
        tenant_a,
        "telegram",
        "tg_shared_user",
        Some("tg_chat_a"),
        &conversation_a,
    )
    .await;

    // Tenant B has a session with the SAME channel_user_id but its own chat +
    // conversation.
    let conversation_b = seed_conversation(&db, &user_b_id, tenant_b).await;
    seed_session(
        &db,
        &user_b_id,
        tenant_b,
        "telegram",
        "tg_shared_user",
        Some("tg_chat_b"),
        &conversation_b,
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    // Push tenant A's conversation under tenant B — must resolve nothing.
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_b,
            tenant_b,
            &conversation_a,
            "strava",
            1_700_000_000,
            5,
        ))
        .await;
    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "tenant B must not deliver against tenant A's conversation"
    );

    // Sanity: under tenant A the same conversation resolves and routes to A's chat.
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_a,
            tenant_a,
            &conversation_a,
            "strava",
            1_700_000_000,
            5,
        ))
        .await;
    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "owning tenant should deliver exactly once");
    assert_eq!(sent[0].recipient_id, "tg_chat_a");
}

/// PR4: once the backfill has warmed the durable cache, the completion push
/// reads that window back and sends the ACTUAL activity list (header with the
/// count + at least one activity name), not just a templated "ask again" nudge.
#[tokio::test]
async fn push_sends_warmed_activity_list() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;

    // Warm the cache exactly like the backfill does, with two distinctly-named
    // activities inside the read window.
    let acts = vec![
        cached_activity("a1", "Morning Trail Run", 2),
        cached_activity("a2", "Tempo Intervals", 5),
    ];
    seed_activity_cache(&db, user_uuid, tenant_id, &acts).await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    // `after_ts` = 30 days ago, so the 2- and 5-day-old activities fall inside
    // the `[after_ts, now]` window the notifier reads. `activity_count` here is
    // the warmed count the backfill reported.
    let after_ts = (Timestamp::now() - Elapsed::days(30)).epoch_seconds();
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            after_ts,
            2,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "exactly one notice should be sent");
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("expected a text notice");
    };
    // The list push carries the count in the header AND the real activity names
    // read from the warmed cache — proving it pushed the LIST, not the nudge.
    assert!(body.contains('2'), "header count should be present: {body}");
    assert!(
        body.contains("Morning Trail Run"),
        "warmed activity name should be in the body: {body}"
    );
    assert!(
        body.contains("Tempo Intervals"),
        "second warmed activity name should be in the body: {body}"
    );
    // Distinguishes the list path from the templated nudge, which ends with the
    // "ask me again" sentence rather than rendering activity lines.
    assert!(
        !body.contains("Ask me again") && !body.contains("Redemande"),
        "list push must not be the templated nudge: {body}"
    );
}

/// PR4 fallback: when the warmed window reads back empty (it shouldn't,
/// post-backfill), the push degrades to the templated "your history is ready,
/// ask again" nudge rather than sending nothing or an empty list.
#[tokio::test]
async fn push_falls_back_to_nudge_on_empty_cache() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_777",
        Some("tg_chat_888"),
        &conversation_id,
    )
    .await;

    // No cache rows seeded — the warmed-window read returns empty.
    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos,
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    let after_ts = (Timestamp::now() - Elapsed::days(30)).epoch_seconds();
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            after_ts,
            9,
        ))
        .await;

    let sent = channel.sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "the fallback nudge should still be sent");
    let MessageContent::Text { body } = &sent[0].content else {
        panic!("expected a text notice");
    };
    // The templated nudge interpolates the reported count and is the "ask me
    // again" phrasing (default locale is French → "Redemande").
    assert!(
        body.contains('9'),
        "nudge should interpolate the count: {body}"
    );
    assert!(
        body.contains("Redemande") || body.contains("Ask me again"),
        "empty cache must fall back to the templated nudge: {body}"
    );
}

/// The web and mobile clients create no `messaging_sessions` row and no
/// `ChannelType` names them, so every completion notice for an in-app
/// conversation used to die in the session reverse-lookup: the athlete asked
/// for a deep window, was told "ask me again shortly", and nothing ever came
/// back. Delivery for those surfaces is a persisted assistant turn — that is
/// how both clients read a thread — so this asserts the turn lands, carries
/// the athlete's actual activities, and that no channel send was attempted.
#[tokio::test]
async fn push_delivers_into_an_in_app_conversation_with_no_channel_session() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    // `create_conversation` leaves `channel_type` at the column default,
    // `web` — exactly the row `POST /api/chat/conversations` produces.
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[
            cached_activity("a-1", "Sortie longue", 400),
            cached_activity("a-2", "Fractionné", 380),
        ],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    let after_ts = (Timestamp::now() - Elapsed::days(500)).epoch_seconds();
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            after_ts,
            2,
        ))
        .await;

    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "an in-app conversation has no outbound channel; nothing may be sent on one"
    );

    let messages = repos
        .chat
        .get_recent_messages(
            &conversation_id,
            &user_id,
            tenant_id,
            10,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();
    let assistant: Vec<_> = messages.iter().filter(|m| m.role == "assistant").collect();
    assert_eq!(
        assistant.len(),
        1,
        "the completion notice must land as exactly one assistant turn: {messages:?}"
    );
    let body = &assistant[0].content;
    assert!(
        body.contains("Sortie longue") && body.contains("Fractionné"),
        "the turn must carry the athlete's warmed activities, not a nudge: {body}"
    );
    assert!(
        messages.iter().all(|m| m.role != "user"),
        "the push must not fabricate a question the athlete never asked: {messages:?}"
    );
}

/// The in-app arm answers in the agent's own words too: the athlete's question
/// is re-asked as a platform post into their own thread, which stores the
/// answer itself, so the notifier writes no list turn of its own and nothing
/// goes out on a channel.
#[tokio::test]
async fn push_into_an_in_app_conversation_delivers_the_agents_answer() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    let question = "Montre-moi mes sorties de 2022";
    repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: question,
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a-1", "Sortie longue", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let post = Arc::new(FakePost::prose(
        "En 2022 tu as surtout couru en montagne.",
        true,
    ));
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos.clone(),
        strings(),
        resolver,
        post.clone(),
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            (Timestamp::now() - Elapsed::days(500)).epoch_seconds(),
            1,
        ))
        .await;

    assert_eq!(
        post.seen_prompt.lock().unwrap().as_deref(),
        Some(question),
        "the athlete's own question is re-asked"
    );
    assert_eq!(
        *post.seen_surface.lock().unwrap(),
        Some(PostSurface::InApp),
        "laid out for the app, which reads the thread"
    );
    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "an in-app conversation has no outbound channel"
    );
    let messages = repos
        .chat
        .get_messages(&conversation_id, &user_id, tenant_id)
        .await
        .unwrap();
    assert_eq!(
        messages.iter().filter(|m| m.role == "assistant").count(),
        0,
        "the post stores its own answer; the notifier must not add the list beside it: {messages:?}"
    );
}

/// A post the pipeline withheld — the answer did not ground in the history,
/// or refused — leaves the in-app thread to the deterministic list, so the
/// athlete still receives the activities they asked for.
#[tokio::test]
async fn a_withheld_in_app_post_falls_back_to_the_list() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: "Montre-moi mes sorties de 2022",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: None,
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a-1", "Sortie longue", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let post = Arc::new(FakePost::prose("unused", false));
    let notifier = ServerBackfillNotifier::with_resolver_and_platform_post(
        repos.clone(),
        strings(),
        resolver,
        post,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            (Timestamp::now() - Elapsed::days(500)).epoch_seconds(),
            1,
        ))
        .await;

    let messages = repos
        .chat
        .get_messages(&conversation_id, &user_id, tenant_id)
        .await
        .unwrap();
    let assistant: Vec<_> = messages.iter().filter(|m| m.role == "assistant").collect();
    assert_eq!(assistant.len(), 1, "exactly the list turn: {messages:?}");
    assert!(
        assistant[0].content.contains("Sortie longue"),
        "the list carries the warmed activities: {}",
        assistant[0].content
    );
}

/// The staleness guard still holds. A messaging thread the athlete `/reset`
/// leaves the session pointing at a NEW conversation, so the old id resolves no
/// session either — the same shape an in-app conversation has. The
/// conversation's own `channel_type` is what separates them, and a notice
/// against the archived messaging thread is noise that must stay dropped.
#[tokio::test]
async fn push_still_drops_a_reset_messaging_thread() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    // The conversation came in over Telegram; its session has since been
    // repointed at a fresh conversation by `/reset`.
    repos
        .chat
        .set_conversation_channel(&conversation_id, &user_id, tenant_id, "telegram")
        .await
        .unwrap();
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a-1", "Sortie longue", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    let after_ts = (Timestamp::now() - Elapsed::days(500)).epoch_seconds();
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            after_ts,
            1,
        ))
        .await;

    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "no session means no channel to send on"
    );
    let messages = repos
        .chat
        .get_recent_messages(
            &conversation_id,
            &user_id,
            tenant_id,
            10,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();
    assert!(
        messages.is_empty(),
        "an archived messaging thread must not be written into: {messages:?}"
    );
}

/// A personal thread adopted from the athlete's Telegram DM keeps the channel
/// that opened it, yet the app shows it (carnet#840). Asked in the app, the
/// notice answers in that thread: the DM's session still points at it, but
/// the athlete is reading the app, and the thread's own channel is no sign of
/// a `/reset` that left it.
#[tokio::test]
async fn push_answers_in_an_adopted_personal_thread_when_asked_in_the_app() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    repos
        .chat
        .set_conversation_channel(&conversation_id, &user_id, tenant_id, "telegram")
        .await
        .unwrap();
    assert!(repos
        .chat
        .designate_personal_conversation(&conversation_id, &user_id, tenant_id)
        .await
        .unwrap());
    seed_session(
        &db,
        &user_id,
        tenant_id,
        "telegram",
        "tg_user_840",
        None,
        &conversation_id,
    )
    .await;
    repos
        .chat
        .add_message(&AddMessageParams {
            tenant_id,
            conversation_id: &conversation_id,
            user_id: &user_id,
            role: "user",
            content: "Compare my Septembers",
            token_count: None,
            finish_reason: None,
            prompt_tokens: None,
            model: None,
            content_blocks: None,
            transport_policy: TransportPolicy::AnyTransport,
            channel_type: Some("web"),
            about_user_id: None,
            turn_attempted_write: None,
            answered_by: None,
            ai_consent_sources: &[],
        })
        .await
        .unwrap();
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a-1", "Sortie longue", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    let after_ts = (Timestamp::now() - Elapsed::days(500)).epoch_seconds();
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            after_ts,
            1,
        ))
        .await;

    assert!(
        channel.sent.lock().unwrap().is_empty(),
        "asked in the app, the notice is not sent on Telegram"
    );
    let messages = repos
        .chat
        .get_recent_messages(
            &conversation_id,
            &user_id,
            tenant_id,
            10,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();
    let assistant: Vec<_> = messages.iter().filter(|m| m.role == "assistant").collect();
    assert_eq!(
        assistant.len(),
        1,
        "the notice lands once in the personal thread: {messages:?}"
    );
    assert!(
        assistant[0].content.contains("Sortie longue"),
        "the turn carries the athlete's warmed activities: {}",
        assistant[0].content
    );
}

/// The notice is rendered in the athlete's own locale.
///
/// It used to be rendered in `DEFAULT_LOCALE` for everyone: the locale was read
/// as `session.get("locale")`, and neither backend's `messaging_sessions`
/// `SELECT` returns that column, so the read was always `None`. An English
/// athlete got French. Resolution now walks the repositories — channel-link
/// override, then `users.locale` — the same chain the commitment sweep walks.
#[tokio::test]
async fn push_body_is_rendered_in_the_users_locale() {
    let db = create_test_db().await;
    let repos: Arc<RepositoryRegistry> = Arc::clone(db.repositories());
    let (user_uuid, tenant_id) = seed_user(&db).await;
    let user_id = user_uuid.to_string();
    repos.users.update_locale(user_uuid, "en").await.unwrap();
    let conversation_id = seed_conversation(&db, &user_id, tenant_id).await;
    seed_activity_cache(
        &db,
        user_uuid,
        tenant_id,
        &[cached_activity("a-1", "Long run", 400)],
    )
    .await;

    let channel = Arc::new(CapturingChannel::default());
    let resolver = Arc::new(FakeResolver::new(channel.clone()));
    let notifier = ServerBackfillNotifier::with_resolver(
        repos.clone(),
        strings(),
        resolver,
        Arc::from(LINK_SECRET),
        BASE_URL.to_owned(),
    );

    let after_ts = (Timestamp::now() - Elapsed::days(500)).epoch_seconds();
    notifier
        .push_backfill_complete(BackfillCompletion::backfill(
            user_uuid,
            tenant_id,
            &conversation_id,
            "strava",
            after_ts,
            1,
        ))
        .await;

    let messages = repos
        .chat
        .get_recent_messages(
            &conversation_id,
            &user_id,
            tenant_id,
            10,
            TransportPolicy::FirstPartyOnly,
        )
        .await
        .unwrap();
    let body = &messages
        .iter()
        .find(|m| m.role == "assistant")
        .expect("the completion turn should have landed")
        .content;
    assert!(
        body.contains("Your history is ready"),
        "an `en` athlete must read the English header: {body}"
    );
    assert!(
        !body.contains("Ton historique"),
        "the French default must not be forced on them: {body}"
    );
}
