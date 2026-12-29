// ABOUTME: A messaging turn that ends on a plain sentence writes it into the "thinking…" placeholder
// ABOUTME: A tapped command's answer and a quota refusal, on a Telegram stand-in whose placeholder opens
//
// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) 2026 dravr.ai

//! The placeholder is only ever replaced, never timed out, so a turn that
//! answers beside it leaves the athlete reading "thinking…" for good. A
//! command's answer and a refusal must replace it, as a coaching reply does.

#[cfg(feature = "client-messaging")]
mod closing_line {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use pierre_contremaitre::messaging_strings::{
        DEFAULT_LOCALE, KEY_ERROR_GENERIC, KEY_QUOTA_EXCEEDED, KEY_SLASH_ANSWERED_PRIVATELY,
    };
    use pierre_core::models::groups::GroupRespondMode;
    use pierre_core::models::messaging::MessageContent;
    use pierre_services::usage_counter::increment_counter;
    use serial_test::serial;
    use tokio::time::sleep;

    use crate::common::create_test_server_resources_with_chat_provider;
    use crate::helpers::agent_fixtures::publish_catalogue_agent;
    use crate::helpers::command_e2e::{CommandE2e, Member, RoomE2e, RouterLlm};
    use crate::helpers::offline_channel::{
        telegram_status_api, Egress, OfflineSendAdapters, TELEGRAM_PLACEHOLDER_ID,
    };

    type Edits = Arc<Mutex<Vec<String>>>;

    /// A bot whose status placeholder opens on a stand-in, a member with a
    /// DM session, that session's id, and the edits made on the placeholder.
    async fn start() -> (Arc<CommandE2e>, Member, String, Edits) {
        let (api_base, edits) = telegram_status_api().await;
        let e2e = start_bot(OfflineSendAdapters::on_api_base(&api_base)).await;
        let member = e2e.linked_member(false).await;
        e2e.send_dm(&member, "/status").await;
        let session = e2e
            .session_id(&member, member.home_tenant, &member.channel_user_id)
            .await
            .expect("the prime forges a DM session");
        e2e.wait_outbound_for_session(&session, 1).await;
        (e2e, member, session, edits)
    }

    /// A bot sending through `adapters`.
    async fn start_bot(adapters: OfflineSendAdapters) -> Arc<CommandE2e> {
        let llm = RouterLlm::new();
        let resources =
            create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
                .await
                .unwrap();
        CommandE2e::start_on(resources, llm, Arc::new(adapters)).await
    }

    const CHAT_ROOM_TAP: i64 = -100_735_003;
    const CHAT_ROOM_TAP_REFUSED: i64 = -100_735_004;
    const CHAT_ROOM_TAP_UNKNOWN: i64 = -100_735_005;

    /// The room bound to `chat_id` hears its owner tap `tapped`. Returns the
    /// owner.
    async fn tap_in_room(e2e: &Arc<CommandE2e>, chat_id: i64, tapped: &str) -> Member {
        let owner = e2e.linked_member(false).await;
        let room =
            RoomE2e::bind_room(Arc::clone(e2e), chat_id, GroupRespondMode::Mentions, &owner).await;
        room.send_room_reply_to_bot(&owner, tapped).await;
        owner
    }

    /// The placeholder's last text once it carries `needle` (~10 s), or as it
    /// stands.
    async fn placeholder_once(edits: &Edits, needle: &str) -> String {
        let last = || edits.lock().unwrap().last().cloned().unwrap_or_default();
        for _ in 0..100 {
            if last().contains(needle) {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        last()
    }

    /// Whether any plain message the bot sent on its own carries `needle`.
    fn sent_beside(e2e: &CommandE2e, needle: &str) -> bool {
        e2e.adapters.sends().iter().any(|message| {
            matches!(&message.content, MessageContent::Text { body } if body.contains(needle))
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_command_answers_in_the_placeholder() {
        let (e2e, member, session, edits) = start().await;
        let repos = &e2e.resources.common.repos;
        let publish = |title| {
            publish_catalogue_agent(
                repos,
                member.user_id,
                member.home_tenant,
                title,
                "You coach athletes.",
            )
        };
        let lead = publish("Mobility Agent").await;
        publish("Road Running Agent").await;
        repos
            .tenants
            .set_selected_agent(member.home_tenant, member.user_id, Some(&lead.to_string()))
            .await
            .unwrap();
        let baseline = e2e.outbound_count_for_session(&session).await;

        e2e.send_dm(&member, "lo:yes:road-running-agent").await;

        let last = placeholder_once(&edits, "Road Running Agent").await;
        assert!(
            last.contains("Road Running Agent"),
            "bug: the placeholder was left standing beside the answer: {last:?}"
        );
        // The confirmation the placeholder became, then the welcome.
        e2e.wait_outbound_for_session(&session, baseline + 2).await;
        let types = e2e.outbound_types_for_session(&session).await;
        assert_eq!(types.last().map(String::as_str), Some("card"), "{types:?}");
        assert!(
            !sent_beside(&e2e, "Road Running Agent"),
            "bug: the confirmation went out twice, in the placeholder and as a message"
        );
    }

    /// Only text can replace the placeholder, so a command answered with a
    /// card sends the card, then deletes the placeholder.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_command_card_takes_the_placeholder_down() {
        let (e2e, member, _, edits) = start().await;

        e2e.send_dm(&member, "qr:0:Change agent").await;

        for _ in 0..100 {
            if !e2e.adapters.deletes().is_empty() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            e2e.adapters.deletes(),
            [(
                member.channel_user_id.clone(),
                TELEGRAM_PLACEHOLDER_ID.to_string()
            )],
            "bug: the placeholder was left standing beside the card; edits: {:?}",
            edits.lock().unwrap()
        );
        let egress = e2e.adapters.egress();
        let card_at = egress
            .iter()
            .position(|call| {
                matches!(call, Egress::Send(message) if matches!(
                    &message.content,
                    MessageContent::Card { actions, .. }
                        if actions.iter().any(|action| action.value == "/discover")
                ))
            })
            .unwrap_or_else(|| panic!("bug: the agents' card was never sent: {egress:?}"));
        let delete_at = egress
            .iter()
            .position(|call| matches!(call, Egress::Delete { .. }))
            .unwrap();
        assert!(
            card_at < delete_at,
            "bug: the placeholder went before the card was out: {egress:?}"
        );
    }

    /// Regression: a private command run by a tap was answered in the room,
    /// where the same command typed is answered to its caller alone.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_command_tapped_in_a_room_answers_its_caller_alone() {
        let (api_base, edits) = telegram_status_api().await;
        let e2e = start_bot(OfflineSendAdapters::on_api_base(&api_base)).await;
        let told = e2e
            .resources
            .mcp
            .messaging_strings_registry
            .get(KEY_SLASH_ANSWERED_PRIVATELY, DEFAULT_LOCALE);

        let owner = tap_in_room(&e2e, CHAT_ROOM_TAP, "qr:0:/agent").await;

        // The room's line closes the turn's answer, so every send is in.
        assert_eq!(
            placeholder_once(&edits, &told).await,
            told,
            "bug: the room was not told where the answer went"
        );
        let readers: Vec<String> = e2e
            .adapters
            .sends()
            .into_iter()
            .filter(|message| matches!(message.content, MessageContent::Card { .. }))
            .map(|message| message.recipient_id)
            .collect();
        // The new athlete's agent proposal is a second card of theirs.
        assert!(
            !readers.is_empty() && readers.iter().all(|to| *to == owner.channel_user_id),
            "bug: the caller's own agents were shown to the room: {readers:?}"
        );
    }

    /// An answer that names no command can still be about the caller.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_line_naming_no_command_stays_private_in_a_room() {
        let (api_base, edits) = telegram_status_api().await;
        let e2e = start_bot(OfflineSendAdapters::on_api_base(&api_base)).await;
        let told = e2e
            .resources
            .mcp
            .messaging_strings_registry
            .get(KEY_SLASH_ANSWERED_PRIVATELY, DEFAULT_LOCALE);

        tap_in_room(&e2e, CHAT_ROOM_TAP_UNKNOWN, "qr:0:/nope").await;

        assert_eq!(
            placeholder_once(&edits, &told).await,
            told,
            "bug: the answer was written in the room"
        );
    }

    /// A private answer the channel refused is not called delivered.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_refused_private_answer_says_so_in_the_room() {
        let (api_base, edits) = telegram_status_api().await;
        let e2e = start_bot(OfflineSendAdapters::refusing_sends_on(&api_base)).await;
        let template = e2e
            .resources
            .mcp
            .messaging_strings_registry
            .get(KEY_ERROR_GENERIC, DEFAULT_LOCALE);
        let (apology, _) = template.split_once("{0}").unwrap();

        tap_in_room(&e2e, CHAT_ROOM_TAP_REFUSED, "qr:0:/agent").await;

        let last = placeholder_once(&edits, apology).await;
        assert!(
            last.starts_with(apology),
            "bug: the room was not told the answer failed: {last:?}"
        );
    }

    /// The placeholder shows text as typed, so markup would be read out loud.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_tapped_rich_text_answer_loses_its_markup() {
        let (e2e, member, _, edits) = start().await;

        e2e.send_dm(&member, "qr:0:/language xx").await;

        let last = placeholder_once(&edits, "/language fr").await;
        assert!(
            last.contains("/language fr") && !last.contains('`'),
            "bug: the answer reached the athlete as markup: {last:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_quota_refusal_answers_in_the_placeholder() {
        let (e2e, member, _, edits) = start().await;
        // Past the day's 50 replies and the reserve above them.
        increment_counter(
            e2e.resources.common.repos.usage_counters.as_ref(),
            &member.home_tenant.to_string(),
            &member.user_id.to_string(),
            "daily_messages",
            100,
        )
        .await
        .unwrap();
        let refusal = e2e
            .resources
            .mcp
            .messaging_strings_registry
            .get(KEY_QUOTA_EXCEEDED, DEFAULT_LOCALE);

        e2e.send_dm(&member, "How was my week?").await;

        assert_eq!(
            placeholder_once(&edits, &refusal).await,
            refusal,
            "bug: the placeholder was left standing beside the refusal"
        );
        assert!(
            !sent_beside(&e2e, &refusal),
            "bug: the refusal went out twice, in the placeholder and as a message"
        );
    }
}
