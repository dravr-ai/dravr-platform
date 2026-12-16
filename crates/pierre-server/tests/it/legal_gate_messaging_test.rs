// ABOUTME: The legal gate in messaging: an owing athlete's chat turn is answered with the Terms card, never the agent
// ABOUTME: A DM's card links to the hosted accept page; a group gets a line naming no link; the page records messaging_page (carnet#1081)
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(missing_docs)]

//! # The legal gate on a channel link (stage 2)
//!
//! A linked athlete whose account owes the Terms is refused their turn at
//! the channel link: the agent never runs and the message is not stored. In a
//! direct message the reply is a card whose button opens the hosted accept
//! page, minted for that athlete; in a group the reply names no link; an
//! ambient group stays silent. Opening the page spends nothing, so a chat's
//! link preview cannot burn it; agreeing records a `messaging_page` receipt,
//! and the next turn reaches the agent.

#[cfg(feature = "client-messaging")]
mod legal_gate_messaging_tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::StatusCode;
    use dravr_tronc::dates::Timestamp;
    use pierre_contremaitre::hosted_strings::{
        KEY_HOSTED_ERROR_INVALID_LINK, KEY_HOSTED_LEGAL_ACCEPT_INTRO,
        KEY_HOSTED_LEGAL_ACCEPT_REQUIRED, KEY_HOSTED_LEGAL_ACCEPT_TITLE,
    };
    use pierre_contremaitre::legal_strings::{
        KEY_HOSTED_LEGAL_ACCEPT_ASK_INTRO, KEY_HOSTED_LEGAL_ACCEPT_ASK_TITLE,
        KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE, KEY_LEGAL_CARD_BUTTON, KEY_LEGAL_CARD_GROUP,
        KEY_LEGAL_CARD_TITLE,
    };
    use pierre_contremaitre::messaging_strings::{KEY_ACCOUNT_PENDING, KEY_ACCOUNT_SUSPENDED};
    use pierre_core::constants::legal::{PRIVACY_ACCEPTANCE_VERSION, TERMS_ACCEPTANCE_VERSION};
    use pierre_core::errors::ErrorCode;
    use pierre_core::html::escape_html_attribute;
    use pierre_core::models::groups::{GroupRespondMode, GroupRole};
    use pierre_core::models::messaging::{MessageContent, OutgoingMessage};
    use pierre_core::models::{
        LegalAcceptanceSource, LegalAcceptanceSurface, UserStatus, SUPPORTED_LOCALES,
    };
    use pierre_database::backends::{CreateChannelLinkParams, MessagingRepository};
    use pierre_mcp_server::routes::messaging::MessagingRoutes;
    use pierre_middleware::provider_link_token::{
        mint_legal_accept_link_token, LEGAL_ACCEPT_PATH, LEGAL_REFUSAL_LINK_LIFETIME,
    };
    use serial_test::serial;
    use tokio::time::sleep;
    use uuid::Uuid;

    use crate::common::create_test_server_resources_with_chat_provider;
    use crate::helpers::axum_test::AxumTestRequest;
    use crate::helpers::command_e2e::{CommandE2e, Member, RoomE2e, RouterLlm};
    use crate::legal_acceptance_test::{current_receipt, receipts};
    use crate::legal_gate::{
        accepting_athlete, existing_owing_athlete, gate_under, owing_athlete, NOTICE_OPEN,
        NOTICE_OVER,
    };

    async fn start() -> Arc<CommandE2e> {
        let llm = RouterLlm::new();
        let resources =
            create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
                .await
                .unwrap();
        CommandE2e::start(resources, llm).await
    }

    /// A linked member who never accepted the Terms.
    async fn owing_member(e2e: &CommandE2e, channel_user_id: &str) -> Member {
        let athlete = owing_athlete(&e2e.resources, "messaging").await;
        let db: &dyn MessagingRepository = &*e2e.resources.common.repos.messaging;
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: e2e.bot_tenant,
            user_id: &athlete.user.id.to_string(),
            channel_type: "telegram",
            channel_user_id,
            display_name: Some("Owing Member"),
        })
        .await
        .unwrap();
        Member {
            user_id: athlete.user.id,
            home_tenant: athlete.tenant_id,
            channel_user_id: channel_user_id.to_owned(),
        }
    }

    /// The sends addressed to `recipient` so far.
    fn sends_to(e2e: &CommandE2e, recipient: &str) -> Vec<OutgoingMessage> {
        e2e.adapters
            .sends()
            .into_iter()
            .filter(|send| send.recipient_id == recipient)
            .collect()
    }

    /// Wait for a send to `recipient`, or give up.
    async fn first_send_to(e2e: &CommandE2e, recipient: &str) -> Option<OutgoingMessage> {
        for _ in 0..50 {
            if let Some(send) = sends_to(e2e, recipient).into_iter().next() {
                return Some(send);
            }
            sleep(Duration::from_millis(100)).await;
        }
        None
    }

    /// Every text a send carries: a card's title, body and actions, or a body.
    fn words(send: &OutgoingMessage) -> String {
        match &send.content {
            MessageContent::Card {
                title,
                body,
                actions,
            } => {
                let actions: Vec<String> = actions
                    .iter()
                    .map(|a| format!("{} {}", a.label, a.value))
                    .collect();
                format!("{title}\n{body}\n{}", actions.join("\n"))
            }
            MessageContent::Text { body } => body.clone(),
            other => format!("{other:?}"),
        }
    }

    fn catalogue(e2e: &CommandE2e, key: &str) -> String {
        e2e.resources.mcp.messaging_strings_registry.get(key, "fr")
    }

    /// A catalogue string as the hosted page renders it: escaped, so a French
    /// apostrophe reads `&#x27;` in the HTML.
    fn on_page(e2e: &CommandE2e, key: &str) -> String {
        escape_html_attribute(&catalogue(e2e, key))
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_owing_athletes_dm_gets_the_terms_card_and_never_the_agent() {
        let e2e = start().await;
        let member = owing_member(&e2e, "91001").await;

        let outcome = e2e.send_dm(&member, "How was my ride?").await;
        assert_eq!(
            outcome.status,
            StatusCode::OK,
            "bug: the webhook refused an owing athlete's DM"
        );

        let reply = first_send_to(&e2e, "91001")
            .await
            .expect("bug: an owing athlete's DM is answered");
        let MessageContent::Card { title, actions, .. } = &reply.content else {
            panic!("bug: a DM gets the Terms card: {reply:?}");
        };
        assert_eq!(
            *title,
            catalogue(&e2e, KEY_LEGAL_CARD_TITLE),
            "bug: the card is titled in the athlete's language"
        );
        assert_eq!(
            actions.len(),
            1,
            "bug: the card has one button: {actions:?}"
        );
        assert_eq!(
            actions[0].label,
            catalogue(&e2e, KEY_LEGAL_CARD_BUTTON),
            "bug: the button reads the catalogue label"
        );
        assert_eq!(
            actions[0].action_type, "url",
            "bug: the button opens a link"
        );
        assert!(
            actions[0].value.contains("/r/"),
            "bug: the button opens the shortened accept link: {}",
            actions[0].value
        );
        assert_eq!(
            e2e.llm.turn_calls.load(Ordering::SeqCst),
            0,
            "bug: the agent ran for an athlete who owes the Terms"
        );
        assert_eq!(
            e2e.count_inbound_with_body("How was my ride?").await,
            0,
            "bug: an owing athlete's message was stored"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_group_names_no_link_and_an_ambient_group_says_nothing() {
        let e2e = start().await;
        let owner = e2e.linked_member(false).await;
        let member = owing_member(&e2e, "91002").await;

        // Addressed in a group that answers mentions: the line, no link.
        let room = RoomE2e::bind_room(
            Arc::clone(&e2e),
            -1_009_100,
            GroupRespondMode::Mentions,
            &owner,
        )
        .await;
        room.add_member(&member, GroupRole::Member).await;
        room.send_room_addressed(&member, "how was my ride?").await;
        let mut group_reply = None;
        for _ in 0..50 {
            group_reply = e2e
                .adapters
                .sends()
                .into_iter()
                .find(|send| words(send).contains(&catalogue(&e2e, KEY_LEGAL_CARD_GROUP)));
            if group_reply.is_some() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        let group_reply = group_reply.expect("bug: an addressed owing member is answered");
        assert!(
            matches!(group_reply.content, MessageContent::Text { .. }),
            "bug: a group gets a plain line, never the card: {group_reply:?}"
        );
        let sent = words(&group_reply);
        assert!(
            !sent.contains("/r/") && !sent.contains(LEGAL_ACCEPT_PATH),
            "bug: a user-scoped accept link was posted in a group: {sent}"
        );

        // Unaddressed in that group: ambient, nothing answers.
        let before = e2e.adapters.sends().len();
        room.send_room(&member, "nice weather").await;
        sleep(Duration::from_millis(500)).await;
        assert!(
            e2e.adapters.sends()[before..]
                .iter()
                .all(|send| !words(send).contains(&catalogue(&e2e, KEY_LEGAL_CARD_GROUP))),
            "bug: ambient chatter drew the Terms line"
        );
    }

    async fn page(e2e: &CommandE2e, token: &str) -> (StatusCode, String) {
        let router = MessagingRoutes::routes(Arc::clone(&e2e.resources));
        let response = AxumTestRequest::get(&format!(
            "{LEGAL_ACCEPT_PATH}?token={}",
            urlencoding::encode(token)
        ))
        .send(router)
        .await;
        (response.status_code(), response.text())
    }

    async fn agree(e2e: &CommandE2e, token: &str, ticked: bool) -> (StatusCode, String) {
        let router = MessagingRoutes::routes(Arc::clone(&e2e.resources));
        let mut form = vec![
            ("token", token.to_owned()),
            ("terms_version", TERMS_ACCEPTANCE_VERSION.to_owned()),
            ("privacy_version", PRIVACY_ACCEPTANCE_VERSION.to_owned()),
        ];
        if ticked {
            form.push(("legal_accept", "yes".to_owned()));
        }
        let response = AxumTestRequest::post(LEGAL_ACCEPT_PATH)
            .form(&form)
            .send(router)
            .await;
        (response.status_code(), response.text())
    }

    fn token_for(e2e: &CommandE2e, member: &Member) -> String {
        mint_legal_accept_link_token(
            member.user_id,
            member.home_tenant.as_uuid(),
            "telegram",
            None,
            LEGAL_REFUSAL_LINK_LIFETIME,
            &e2e.resources.auth.admin_jwt_secret,
        )
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_preview_spends_nothing_and_the_agreement_records_messaging_page() {
        let e2e = start().await;
        let member = owing_member(&e2e, "91003").await;
        let token = token_for(&e2e, &member);

        // A chat's link preview, then the athlete's own open: both the form.
        for open in ["preview", "athlete"] {
            let (status, html) = page(&e2e, &token).await;
            assert_eq!(status, StatusCode::OK, "bug: the {open} open failed");
            assert!(
                html.contains(r#"name="legal_accept""#),
                "bug: the {open} open shows the box: {html}"
            );
            // The box's label is the checkbox and one element: the flex row
            // keeps its sentence and two links together on a phone.
            assert!(
                html.contains(r#"value="yes" required><span>"#),
                "bug: the {open} open wraps the label's text and links in one span: {html}"
            );
        }

        // An unticked box is asked again and records nothing.
        let (_, html) = agree(&e2e, &token, false).await;
        assert!(
            html.contains(&on_page(&e2e, KEY_HOSTED_LEGAL_ACCEPT_REQUIRED)),
            "bug: an unticked box is asked again: {html}"
        );
        assert!(
            receipts(&e2e.resources, member.user_id).await.is_empty(),
            "bug: an unticked box recorded a receipt"
        );

        // The ticked box records one receipt from the messaging page.
        let (status, html) = agree(&e2e, &token, true).await;
        assert_eq!(status, StatusCode::OK, "bug: the agreement page failed");
        assert!(
            html.contains(&on_page(&e2e, KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE)),
            "bug: the agreement shows the done page: {html}"
        );
        let user = e2e
            .resources
            .common
            .repos
            .users
            .get_global(member.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            receipts(&e2e.resources, member.user_id).await,
            vec![current_receipt(
                LegalAcceptanceSource::MessagingPage,
                LegalAcceptanceSurface::Messaging,
                Some(&user.locale),
            )],
            "bug: the page records one messaging_page receipt"
        );

        // The same page posted again records nothing more and says done.
        let (_, html) = agree(&e2e, &token, true).await;
        assert!(
            html.contains(&on_page(&e2e, KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE)),
            "bug: a second post of an agreed page says done: {html}"
        );
        assert_eq!(
            receipts(&e2e.resources, member.user_id).await.len(),
            1,
            "bug: a second post of the same page recorded again"
        );

        // Nor does another link of theirs, which no burn has spent.
        let (_, html) = agree(&e2e, &token_for(&e2e, &member), true).await;
        assert!(
            html.contains(&on_page(&e2e, KEY_HOSTED_LEGAL_ACCEPT_DONE_TITLE)),
            "bug: an agreed account's unspent link does not say done: {html}"
        );
        assert_eq!(
            receipts(&e2e.resources, member.user_id).await.len(),
            1,
            "bug: an unspent link recorded a second agreement"
        );

        // The next turn reaches the agent.
        e2e.llm.set_turn_replies(&["Nice ride."]);
        e2e.send_dm(&member, "How was my ride?").await;
        assert!(
            e2e.wait_llm_turns(1).await,
            "bug: the agent does not answer once the Terms are accepted"
        );
    }

    /// An account that is never refused reads an ask on the page, never that
    /// it must agree before it can use Dravr.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn the_page_asks_an_existing_account_and_does_not_hold_it() {
        let e2e = start().await;
        let athlete = existing_owing_athlete(&e2e.resources, "messaging-page").await;
        let strings = &e2e.resources.mcp.messaging_strings_registry;
        for locale in SUPPORTED_LOCALES {
            for (key, words) in [
                (KEY_HOSTED_LEGAL_ACCEPT_ASK_TITLE, "Test ask heading"),
                (KEY_HOSTED_LEGAL_ACCEPT_ASK_INTRO, "Test ask opening line"),
                (KEY_HOSTED_LEGAL_ACCEPT_TITLE, "Test hold heading"),
                (KEY_HOSTED_LEGAL_ACCEPT_INTRO, "Test hold opening line"),
            ] {
                strings.update(key, locale, words.to_owned(), String::new());
            }
        }
        let member = Member {
            user_id: athlete.user.id,
            home_tenant: athlete.tenant_id,
            channel_user_id: "91030".to_owned(),
        };

        let (status, html) = page(&e2e, &token_for(&e2e, &member)).await;
        assert_eq!(status, StatusCode::OK, "bug: the page failed to open");
        assert!(
            html.contains("<h1>Test ask heading</h1>")
                && html.contains("Test ask opening line")
                && html.contains(r#"name="legal_accept""#),
            "bug: an existing account is not asked with the box: {html}"
        );
        assert!(
            !html.contains("Test hold"),
            "bug: an existing account is told it must agree to continue: {html}"
        );
    }

    #[tokio::test]
    async fn a_token_that_is_not_a_terms_link_opens_nothing() {
        let e2e = start().await;
        let (status, html) = page(&e2e, "not-a-token").await;
        assert_eq!(
            status,
            StatusCode::OK,
            "bug: an invalid link renders the error page"
        );
        assert!(
            html.contains(&on_page(&e2e, KEY_HOSTED_ERROR_INVALID_LINK)),
            "bug: an invalid link says so: {html}"
        );
        assert!(
            !html.contains(r#"name="legal_accept""#),
            "bug: an invalid link showed the box: {html}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_suspended_or_pending_account_is_told_its_status_and_records_nothing() {
        let e2e = start().await;
        for (index, (status, key)) in [
            (UserStatus::Suspended, KEY_ACCOUNT_SUSPENDED),
            (UserStatus::Pending, KEY_ACCOUNT_PENDING),
        ]
        .into_iter()
        .enumerate()
        {
            let member = owing_member(&e2e, &format!("9101{index}")).await;
            e2e.resources
                .common
                .repos
                .users
                .update_status(member.user_id, status, None)
                .await
                .unwrap();
            let token = token_for(&e2e, &member);

            let (status_code, html) = page(&e2e, &token).await;
            assert_eq!(
                status_code,
                StatusCode::OK,
                "bug: the {status:?} page failed"
            );
            assert!(
                html.contains(&on_page(&e2e, key)),
                "bug: a {status:?} account is told its status: {html}"
            );
            assert!(
                !html.contains(r#"name="legal_accept""#),
                "bug: a {status:?} account was offered the box: {html}"
            );

            let (_, html) = agree(&e2e, &token, true).await;
            assert!(
                html.contains(&on_page(&e2e, key)),
                "bug: a {status:?} account's agreement is answered with its status: {html}"
            );
            assert!(
                receipts(&e2e.resources, member.user_id).await.is_empty(),
                "bug: a {status:?} account's agreement was recorded"
            );
        }
    }

    /// An account that owes the new Terms inside their notice window still
    /// holds an acceptance in force: its channel link admits its turn. Only
    /// once the notice runs out is it refused for the Terms.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_account_owing_inside_the_notice_window_keeps_its_chat_turn() {
        let e2e = start().await;
        // Accepted the versions in force today, which the bump makes the
        // previous pair.
        let athlete = accepting_athlete(&e2e.resources, "messaging-window").await;
        let db: &dyn MessagingRepository = &*e2e.resources.common.repos.messaging;
        db.create_channel_link(&CreateChannelLinkParams {
            id: &Uuid::new_v4().to_string(),
            tenant_id: e2e.bot_tenant,
            user_id: &athlete.user.id.to_string(),
            channel_type: "telegram",
            channel_user_id: "91020",
            display_name: Some("Window Member"),
        })
        .await
        .unwrap();

        let open = e2e
            .resources
            .common
            .repos
            .legal_acceptances
            .legal_status_under(athlete.user.id, NOTICE_OPEN, Timestamp::now())
            .await
            .unwrap();
        assert!(
            open.outstanding && !open.blocking,
            "test setup: inside the notice the account owes but is not blocked: {open:?}"
        );
        let admitted = gate_under(&e2e.resources, NOTICE_OPEN)
            .authenticate_channel(e2e.bot_tenant, "telegram", "91020")
            .await
            .expect("bug: inside the notice window the chat turn is admitted");
        assert_eq!(admitted.user_id, athlete.user.id);

        let refused = gate_under(&e2e.resources, NOTICE_OVER)
            .authenticate_channel(e2e.bot_tenant, "telegram", "91020")
            .await
            .expect_err("past the notice the chat turn is refused");
        assert_eq!(
            refused.code,
            ErrorCode::LegalAcceptanceRequired,
            "bug: past the notice the turn is refused for the Terms: {refused}"
        );
    }
}
