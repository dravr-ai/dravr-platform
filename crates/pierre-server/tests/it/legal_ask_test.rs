// ABOUTME: An existing account that owes the Terms is asked from its chat: after the answer, once a week, never in a group
// ABOUTME: And by the one-time announcement, which tells each such account once and skips one its chat asked this week (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # Asking an existing account (carnet#1081, phase C)
//!
//! An account created before the Terms were required is asked to accept them
//! and never refused. Its direct message is answered by the agent, then
//! followed by a card linking to the accept page, at most once a week. The
//! `legal-terms` announcement tells the same accounts once. The catalogue's
//! words are registered here, so a test reads which message went out whatever
//! the pinned catalogue says.

#[cfg(all(feature = "client-messaging", feature = "client-admin-api"))]
mod legal_ask_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use dravr_tronc::dates::{Elapsed, Timestamp};
    use pierre_contremaitre::legal_strings::{
        KEY_LEGAL_ASK_PROMPT, KEY_LEGAL_ASK_TITLE, KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS,
        KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS_CHAT,
    };
    use pierre_core::models::groups::GroupRespondMode;
    use pierre_core::models::messaging::MessageContent;
    use pierre_core::models::{PostPurpose, SUPPORTED_LOCALES};
    use pierre_core::transport::TransportPolicy;
    use pierre_database::backends::{CreateChannelLinkParams, MessagingRepository};
    use pierre_mcp_server::mcp::resources::ServerContext;
    use pierre_mcp_server::routes::announcements::admin_routes;
    use pierre_middleware::provider_link_token::verify_legal_accept_link_token;
    use pierre_routes_admin::auth::service::AdminAuthService;
    use pierre_services::personal_thread::find_personal_thread;
    use pierre_test_support::account::accept_current_terms;
    use serde_json::Value;
    use serial_test::serial;
    use uuid::Uuid;

    use crate::admin_config_device_token_test::admin_token;
    use crate::common::{
        create_test_server_resources, create_test_server_resources_with_chat_provider_on_adapters,
    };
    use crate::helpers::axum_test::{AxumTestRequest, AxumTestResponse};
    use crate::helpers::command_e2e::{CommandE2e, Member, RoomE2e, RouterLlm};
    use crate::helpers::drained_turn::wait_for_turns_to_finish;
    use crate::helpers::offline_channel::OfflineSendAdapters;
    use crate::legal_gate::{accepting_athlete, existing_owing_athlete, owing_athlete, Athlete};

    /// What the agent answers every turn with.
    const REPLY: &str = "Bien reçu.";
    const ASK: &str = "Test ask: read and agree when you can.";
    const APP_WORDS: &str = "Test notice, in the app.";
    const DM_WORDS: &str = "Test notice, in a chat.";
    /// The Telegram supergroup the group test binds.
    const ROOM_CHAT_ID: i64 = -100_108_100;

    /// Register this phase's words in every language.
    fn register_words(resources: &ServerContext) {
        for locale in SUPPORTED_LOCALES {
            for (key, words) in [
                (KEY_LEGAL_ASK_TITLE, "Test Terms"),
                (KEY_LEGAL_ASK_PROMPT, ASK),
                (KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS, APP_WORDS),
                (KEY_PLATFORM_POST_ANNOUNCEMENT_LEGAL_TERMS_CHAT, DM_WORDS),
            ] {
                resources.mcp.messaging_strings_registry.update(
                    key,
                    locale,
                    words.to_owned(),
                    String::new(),
                );
            }
        }
    }

    /// A bot whose announcements land in the same captured adapters as the
    /// webhook's replies.
    async fn start() -> Arc<CommandE2e> {
        let llm = RouterLlm::new();
        let adapters = Arc::new(OfflineSendAdapters::default());
        let resources = create_test_server_resources_with_chat_provider_on_adapters(
            Arc::<RouterLlm>::clone(&llm),
            Arc::<OfflineSendAdapters>::clone(&adapters),
        )
        .await
        .unwrap();
        register_words(&resources);
        let e2e = CommandE2e::start_on(resources, llm, adapters).await;
        e2e.llm.set_turn_replies(&[REPLY]);
        e2e
    }

    /// Link `athlete` on Telegram as `channel_user_id`.
    async fn linked(e2e: &CommandE2e, athlete: &Athlete, channel_user_id: &str) -> Member {
        let db: &dyn MessagingRepository = &*e2e.resources.common.repos.messaging;
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: e2e.bot_tenant,
            user_id: &athlete.user.id.to_string(),
            channel_type: "telegram",
            channel_user_id,
            display_name: Some("Existing Member"),
        })
        .await
        .unwrap();
        Member {
            user_id: athlete.user.id,
            home_tenant: athlete.tenant_id,
            channel_user_id: channel_user_id.to_owned(),
        }
    }

    /// Wait (≤30 s) until every turn the webhooks spawned has finished.
    async fn settle(e2e: &CommandE2e) {
        assert!(
            wait_for_turns_to_finish(&e2e.resources, Duration::from_secs(30)).await,
            "{} spawned turns still running after 30 s",
            e2e.resources.common.turns.len()
        );
    }

    /// Send `text` as `member`'s direct message and wait for its turn.
    async fn dm(e2e: &CommandE2e, member: &Member, text: &str) {
        e2e.send_dm(member, text).await;
        settle(e2e).await;
    }

    /// The text of every message the bot was asked to send, in order.
    fn sent(e2e: &CommandE2e) -> Vec<String> {
        e2e.adapters
            .sends()
            .into_iter()
            .filter_map(|message| match message.content {
                MessageContent::Text { body }
                | MessageContent::RichText { body }
                | MessageContent::Card { body, .. } => Some(body),
                MessageContent::Media { .. } | MessageContent::Location { .. } => None,
            })
            .collect()
    }

    /// Where in `bodies` the ask went, every time it did.
    fn asks(bodies: &[String]) -> Vec<usize> {
        bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.contains(ASK))
            .map(|(at, _)| at)
            .collect()
    }

    /// How many of `bodies` are the agent's answer.
    fn answers(bodies: &[String]) -> usize {
        bodies.iter().filter(|body| body.contains(REPLY)).count()
    }

    /// Record an ask made to `athlete` at `when`.
    async fn asked_at(resources: &ServerContext, athlete: &Athlete, when: Timestamp) {
        let claims = &resources.common.repos.platform_post_claims;
        let (purpose, subject) = (PostPurpose::LegalAsk.as_str(), PostPurpose::NO_SUBJECT);
        let token = claims
            .claim_platform_post_since(
                athlete.tenant_id,
                athlete.user.id,
                purpose,
                subject,
                when,
                when,
            )
            .await
            .unwrap()
            .expect("test setup: nothing holds the ask yet");
        assert!(
            claims
                .mark_platform_post_posted(
                    athlete.tenant_id,
                    athlete.user.id,
                    purpose,
                    subject,
                    &token,
                    when
                )
                .await
                .unwrap(),
            "test setup: the ask is recorded as sent"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_existing_accounts_dm_is_answered_then_asked_once() {
        let e2e = start().await;
        let athlete = existing_owing_athlete(&e2e.resources, "ask-dm").await;
        let member = linked(&e2e, &athlete, "91101").await;

        dm(&e2e, &member, "Salut, petite question").await;
        let bodies = sent(&e2e);
        let asked = asks(&bodies);
        assert_eq!(
            asked.len(),
            1,
            "bug: the account was not asked once: {bodies:?}"
        );
        let reply = bodies
            .iter()
            .position(|body| body.contains(REPLY))
            .expect("bug: an account that is only asked lost its answer");
        assert!(
            reply < asked[0],
            "bug: the ask went out in front of the answer: {bodies:?}"
        );
        let link = e2e
            .adapters
            .sends()
            .into_iter()
            .find_map(|message| match message.content {
                MessageContent::Card { body, actions, .. } if body.contains(ASK) => {
                    actions.into_iter().next()
                }
                _ => None,
            })
            .expect("bug: the ask is a card with a button");
        assert!(
            link.value.contains("/r/"),
            "bug: the button opens the shortened accept link: {}",
            link.value
        );
        let code = link.value.rsplit('/').next().unwrap();
        let target = e2e
            .resources
            .common
            .repos
            .short_links
            .resolve_short_link(code)
            .await
            .unwrap()
            .expect("the short link resolves");
        let token = target.split_once("token=").unwrap().1;
        let claims =
            verify_legal_accept_link_token(token, &e2e.resources.auth.admin_jwt_secret).unwrap();
        assert_eq!(
            claims.exp - claims.iat,
            Elapsed::days(7).num_seconds(),
            "bug: the link dies before the next ask may come"
        );

        dm(&e2e, &member, "Et encore une").await;
        let bodies = sent(&e2e);
        assert_eq!(
            answers(&bodies),
            2,
            "test setup: the second message is answered, so an ask could follow: {bodies:?}"
        );
        assert_eq!(
            asks(&bodies).len(),
            1,
            "bug: the account was asked twice the same week: {bodies:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_ask_older_than_a_week_is_made_again_until_the_account_accepts() {
        let e2e = start().await;
        let athlete = existing_owing_athlete(&e2e.resources, "ask-again").await;
        let member = linked(&e2e, &athlete, "91102").await;
        asked_at(
            &e2e.resources,
            &athlete,
            Timestamp::now() - Elapsed::days(8),
        )
        .await;

        dm(&e2e, &member, "Salut").await;
        let bodies = sent(&e2e);
        assert_eq!(
            asks(&bodies).len(),
            1,
            "bug: an account last asked 8 days ago was not asked again: {bodies:?}"
        );

        let accepted = existing_owing_athlete(&e2e.resources, "ask-accepted").await;
        accept_current_terms(&e2e.resources.common.repos, accepted.user.id)
            .await
            .unwrap();
        let member = linked(&e2e, &accepted, "91103").await;
        dm(&e2e, &member, "Salut").await;
        let bodies = sent(&e2e);
        assert_eq!(
            answers(&bodies),
            2,
            "test setup: the accepted account is answered, so an ask could follow: {bodies:?}"
        );
        assert_eq!(
            asks(&bodies).len(),
            1,
            "bug: an account that accepted was asked: {bodies:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_group_is_never_asked_and_does_not_spend_the_dms_ask() {
        let e2e = start().await;
        let athlete = existing_owing_athlete(&e2e.resources, "ask-group").await;
        let member = linked(&e2e, &athlete, "91104").await;
        let room = RoomE2e::bind_room(
            Arc::clone(&e2e),
            ROOM_CHAT_ID,
            GroupRespondMode::All,
            &member,
        )
        .await;

        room.send_room_addressed(&member, "Salut le groupe").await;
        settle(&e2e).await;
        let bodies = sent(&e2e);
        assert!(
            bodies.iter().any(|body| body.contains(REPLY)),
            "the room's turn was served: {bodies:?}"
        );
        assert!(
            asks(&bodies).is_empty(),
            "bug: a link that agrees in one person's name was posted in a group: {bodies:?}"
        );

        dm(&e2e, &member, "Salut").await;
        let bodies = sent(&e2e);
        assert_eq!(
            asks(&bodies).len(),
            1,
            "bug: the group's turn spent the ask the DM was owed: {bodies:?}"
        );
    }

    /// Ask for the `legal-terms` sweep with a token that is a super admin's or
    /// not.
    async fn sweep_as(resources: &Arc<ServerContext>, super_admin: bool) -> AxumTestResponse {
        let auth = admin_token(resources, "legal-terms-test", super_admin, None).await;
        let service = AdminAuthService::new(
            Arc::clone(&resources.common.repos.admin),
            Arc::clone(&resources.common.repos.users),
            Arc::clone(&resources.auth.jwks_manager),
        );
        AxumTestRequest::post("/admin/announcements/legal-terms")
            .header("authorization", &auth)
            .send(admin_routes(Arc::clone(resources), service))
            .await
    }

    /// Run the sweep as a super admin and read its report.
    async fn sweep(resources: &Arc<ServerContext>) -> Value {
        let response = sweep_as(resources, true).await;
        assert_eq!(
            response.status(),
            200,
            "the super admin's sweep must run: {}",
            response.body_text()
        );
        response.json()
    }

    /// What Dravr wrote into `athlete`'s own app thread.
    async fn told(resources: &Arc<ServerContext>, athlete: &Athlete) -> Vec<String> {
        let repos = &resources.common.repos;
        let user = athlete.user.id.to_string();
        let Some(thread) = find_personal_thread(repos, &user, athlete.tenant_id)
            .await
            .unwrap()
        else {
            return Vec::new();
        };
        repos
            .chat
            .get_recent_messages(
                &thread.id,
                &user,
                athlete.tenant_id,
                50,
                TransportPolicy::FirstPartyOnly,
            )
            .await
            .unwrap()
            .into_iter()
            .filter(|message| message.role == "assistant")
            .map(|message| message.content)
            .collect()
    }

    #[tokio::test]
    async fn the_announcement_tells_each_existing_account_that_owes_the_terms_once() {
        let resources = create_test_server_resources().await.unwrap();
        register_words(&resources);
        let owing = existing_owing_athlete(&resources, "sweep-owing").await;
        let asked = existing_owing_athlete(&resources, "sweep-asked").await;
        asked_at(&resources, &asked, Timestamp::now() - Elapsed::days(1)).await;
        let refused = owing_athlete(&resources, "sweep-refused").await;
        let accepted = accepting_athlete(&resources, "sweep-accepted").await;

        let first = sweep(&resources).await;
        assert_eq!(
            (&first["accounts_sent"], &first["failed"]),
            (&Value::from(1), &Value::from(0)),
            "bug: only the owing account nobody asked this week is told: {first}"
        );
        assert_eq!(
            told(&resources, &owing).await,
            [APP_WORDS],
            "bug: the account did not read the app's words once"
        );
        for (who, label) in [
            (&asked, "asked by its chat yesterday"),
            (&refused, "refused for the Terms"),
            (&accepted, "that accepted"),
        ] {
            assert!(
                told(&resources, who).await.is_empty(),
                "bug: an account {label} was told to accept"
            );
        }

        let second = sweep(&resources).await;
        assert_eq!(
            (&second["accounts_sent"], &second["already_sent"]),
            (&Value::from(0), &Value::from(1)),
            "bug: the second sweep told the account again: {second}"
        );
        assert_eq!(
            told(&resources, &owing).await,
            [APP_WORDS],
            "bug: a second sweep wrote to the account again"
        );
    }

    #[tokio::test]
    async fn an_admin_who_is_no_super_admin_cannot_start_the_announcement() {
        let resources = create_test_server_resources().await.unwrap();
        register_words(&resources);
        let owing = existing_owing_athlete(&resources, "sweep-scoped").await;

        let response = sweep_as(&resources, false).await;
        assert_eq!(
            response.status(),
            403,
            "bug: an admin token without the super-admin flag started the sweep: {}",
            response.body_text()
        );
        assert!(
            told(&resources, &owing).await.is_empty(),
            "bug: a refused caller's request wrote to an account"
        );
    }

    /// An ask the channel refused is not one the account read: the sweep that
    /// follows still tells it, in the chat's words, and the card those words
    /// promise follows its next message.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_ask_that_failed_is_owed_still_and_the_announcement_keeps_it_owed() {
        let e2e = start().await;
        let athlete = existing_owing_athlete(&e2e.resources, "sweep-dm").await;
        let member = linked(&e2e, &athlete, "91105").await;
        e2e.send_dm_to_a_bot_that_cannot_send(&member, "Salut")
            .await;
        settle(&e2e).await;
        assert!(
            sent(&e2e).is_empty(),
            "test setup: nothing reached the chat"
        );

        let report = sweep(&e2e.resources).await;
        assert_eq!(
            report["accounts_sent"], 1,
            "bug: an ask nobody received counted as this week's: {report}"
        );
        let bodies = sent(&e2e);
        assert!(
            bodies.iter().any(|body| body.contains(DM_WORDS))
                && !bodies.iter().any(|body| body.contains(APP_WORDS)),
            "bug: the chat did not get the chat's words: {bodies:?}"
        );

        dm(&e2e, &member, "Oui").await;
        let bodies = sent(&e2e);
        assert_eq!(
            asks(&bodies).len(),
            1,
            "bug: the card the announcement promised did not follow: {bodies:?}"
        );
    }

    /// Nobody is asked twice in a row: an announcement no chat could take is
    /// told in the app and stays there, and a chat written on the same day
    /// gets the card alone.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_announcement_told_in_the_app_does_not_follow_to_the_chat() {
        let e2e = start().await;
        let athlete = existing_owing_athlete(&e2e.resources, "sweep-unwritten").await;
        let member = linked(&e2e, &athlete, "91106").await;

        let report = sweep(&e2e.resources).await;
        assert_eq!(
            report["accounts_sent"], 1,
            "test setup: the account is told: {report}"
        );
        assert_eq!(
            told(&e2e.resources, &athlete).await,
            [APP_WORDS],
            "test setup: a chat never written on takes no post, so the app does"
        );

        dm(&e2e, &member, "Salut").await;
        let bodies = sent(&e2e);
        assert_eq!(
            asks(&bodies).len(),
            1,
            "test setup: the card follows the answer: {bodies:?}"
        );
        assert!(
            !bodies.iter().any(|body| body.contains(APP_WORDS)),
            "bug: the app's words followed to the chat, which asks twice in a row: {bodies:?}"
        );
    }
}
