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

    use pierre_contremaitre::messaging_strings::{DEFAULT_LOCALE, KEY_QUOTA_EXCEEDED};
    use pierre_core::models::messaging::MessageContent;
    use pierre_services::usage_counter::increment_counter;
    use serial_test::serial;
    use tokio::time::sleep;

    use crate::common::create_test_server_resources_with_chat_provider;
    use crate::helpers::agent_fixtures::publish_catalogue_agent;
    use crate::helpers::command_e2e::{CommandE2e, Member, RouterLlm};
    use crate::helpers::offline_channel::{telegram_status_api, OfflineSendAdapters};

    type Edits = Arc<Mutex<Vec<String>>>;

    /// A bot whose status placeholder opens on a stand-in, a member with a
    /// DM session, that session's id, and the edits made on the placeholder.
    async fn start() -> (Arc<CommandE2e>, Member, String, Edits) {
        let llm = RouterLlm::new();
        let resources =
            create_test_server_resources_with_chat_provider(Arc::<RouterLlm>::clone(&llm))
                .await
                .unwrap();
        let (api_base, edits) = telegram_status_api().await;
        let adapters = Arc::new(OfflineSendAdapters::on_api_base(&api_base));
        let e2e = CommandE2e::start_on(resources, llm, adapters).await;
        let member = e2e.linked_member(false).await;
        e2e.send_dm(&member, "/status").await;
        let session = e2e
            .session_id(&member, member.home_tenant, &member.channel_user_id)
            .await
            .expect("the prime forges a DM session");
        e2e.wait_outbound_for_session(&session, 1).await;
        (e2e, member, session, edits)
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
